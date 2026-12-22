//! Parallel streaming ingest: reader thread → block queue → parser workers.
//!
//! Memory is bounded by `block_bytes × (queue depth + workers)` plus the
//! rollups, independent of input size. Rejected rows are streamed to a
//! compressed JSONL file (capped) and counted by reason.

use crate::model::{FormatKind, RowSink, SampleRef};
use crate::parse::ingest0;
use crate::parse::mapped::GenericMapping;
use crate::parse::{complete_prefix, detect, DetectError, SplitKind};
use crate::rollup::{Meta, Report, Rollup, SpanError};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;

const HEAD_BYTES: usize = 64 * 1024;
/// Rejected rows kept verbatim in the quarantine file (the rest are only counted).
pub const QUARANTINE_ROW_CAP: u64 = 50_000;
const QUARANTINE_RAW_BYTES: usize = 512;
/// Largest input that must be held in memory at once (order-dependent formats).
const WHOLE_FILE_CAP: usize = 2 << 30;

#[derive(Debug, thiserror::Error)]
pub enum IngestError {
    #[error(transparent)]
    Detect(#[from] DetectError),
    #[error("reading {what}: {source}")]
    Io {
        what: String,
        #[source]
        source: io::Error,
    },
    #[error("No valid samples found in '{source_name}' — all {rejected} row(s) failed validation (check delimiter, headers, and timestamp/elapsed format).{hint}")]
    NoValidSamples { source_name: String, rejected: u64, hint: String },
    #[error("{format} input must be read as one block but exceeds {limit} bytes")]
    TooLargeForFormat { format: &'static str, limit: usize },
    #[error("ingest cancelled")]
    Cancelled,
    #[error(transparent)]
    Span(#[from] SpanError),
}

fn io_err(what: &str) -> impl FnOnce(io::Error) -> IngestError + '_ {
    move |source| IngestError::Io { what: what.to_string(), source }
}

#[derive(Clone)]
pub struct IngestOptions {
    pub forced: Option<FormatKind>,
    pub mapping: Option<GenericMapping>,
    pub threads: usize,
    pub block_bytes: usize,
    /// Where to write the compressed JSONL quarantine file, if anywhere.
    pub quarantine_path: Option<PathBuf>,
    pub source_name: String,
    pub total_bytes: Option<u64>,
    /// Set to stop the ingest early; it then fails with [`IngestError::Cancelled`].
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for IngestOptions {
    fn default() -> Self {
        IngestOptions {
            forced: None,
            mapping: None,
            threads: std::thread::available_parallelism().map_or(4, |n| n.get()),
            block_bytes: 8 << 20,
            quarantine_path: None,
            source_name: "input".into(),
            total_bytes: None,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
    pub rows: u64,
    pub rejected: u64,
    pub elapsed_secs: f64,
}

pub struct IngestOutput {
    pub report: Report,
    pub quarantine_file: Option<PathBuf>,
    /// One line per kind of rejected row or dropped value, with a count and the first example.
    pub warnings: Vec<String>,
    /// The Run Context in a `perfsage.ingest/0` header, as written.
    pub run_context: Option<String>,
}

/// Earliest accepted request start: 2000-01-01T00:00:00Z.
pub const EARLIEST_START_MS: i64 = 946_684_800_000;
/// How far past the current time a request may start or end.
const LATEST_AHEAD_MS: i64 = 366 * 86_400_000;

struct QuarantineFile {
    enc: zstd::stream::write::Encoder<'static, BufWriter<File>>,
}

struct Shared {
    rows: AtomicU64,
    rejected: AtomicU64,
    stored: AtomicU64,
    quarantine: Mutex<Option<QuarantineFile>>,
    /// Latest accepted request start or end (now plus [`LATEST_AHEAD_MS`]).
    latest_ms: i64,
    /// The first full message per reject or note key.
    examples: Mutex<HashMap<String, String>>,
}

#[derive(Default)]
struct QBuf {
    lines: Vec<u8>,
    reasons: HashMap<String, u64>,
    notes: HashMap<String, u64>,
}

struct WorkerSink<'a> {
    rollup: &'a mut Rollup,
    q: &'a mut QBuf,
    shared: &'a Shared,
    rows: u64,
    rejected: u64,
}

fn push_json_str(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    for c in s.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            c if (c as u32) < 0x20 => out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes()),
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
    out.push(b'"');
}

fn iso(ms: i64) -> String {
    // Years 1 to 9999; anything else has no ISO 8601 form.
    if !(-62_135_596_800_000..=253_402_300_799_999).contains(&ms) {
        return "beyond year 9999 or before year 1".into();
    }
    let mut out = Vec::with_capacity(24);
    crate::timeutil::push_iso_ms(&mut out, ms);
    String::from_utf8_lossy(&out).into_owned()
}

/// Counts `key` in `counts`; the first occurrence also records `message` as the example.
fn count(counts: &mut HashMap<String, u64>, shared: &Shared, message: &str) {
    let key = message.split(':').next().unwrap_or(message);
    match counts.get_mut(key) {
        Some(c) => *c += 1,
        None => {
            counts.insert(key.to_string(), 1);
            if let Ok(mut ex) = shared.examples.lock() {
                ex.entry(key.to_string()).or_insert_with(|| message.to_string());
            }
        }
    }
}

impl WorkerSink<'_> {
    /// Why a request cannot be placed on the timeline, if it cannot.
    fn implausible(&self, s: &SampleRef<'_>) -> Option<String> {
        let latest = self.shared.latest_ms;
        if s.ts_ms < EARLIEST_START_MS || s.ts_ms > latest {
            let range = format!("{}..{}", iso(EARLIEST_START_MS), iso(latest));
            return Some(format!(
                "start time out of range: {} ms ({}) is outside {range} (label {:?})",
                s.ts_ms,
                iso(s.ts_ms),
                s.label
            ));
        }
        match s.ts_ms.checked_add(s.elapsed) {
            Some(end) if end <= latest => None,
            _ => Some(format!(
                "end time out of range: start {} ms + elapsed {} ms ends after {} (label {:?})",
                s.ts_ms,
                s.elapsed,
                iso(latest),
                s.label
            )),
        }
    }

    fn reject_sample(&mut self, reason: &str, s: &SampleRef<'_>) {
        let raw = format!("ts={} elapsed={} label={}", s.ts_ms, s.elapsed, s.label);
        self.reject(reason, raw.as_bytes());
    }
}

impl RowSink for WorkerSink<'_> {
    #[inline]
    fn sample(&mut self, s: &SampleRef<'_>) {
        if let Some(reason) = self.implausible(s) {
            self.reject_sample(&reason, s);
            return;
        }
        for _ in 0..s.weight.max(1) {
            if let Err(e) = self.rollup.add(s) {
                self.reject_sample(&format!("start time out of range: {e}"), s);
                return;
            }
        }
        self.rows += u64::from(s.weight.max(1));
    }

    fn note(&mut self, what: &str, _raw: &[u8]) {
        count(&mut self.q.notes, self.shared, what);
    }

    fn reject(&mut self, reason: &str, raw: &[u8]) {
        self.rejected += 1;
        count(&mut self.q.reasons, self.shared, reason);
        if self.shared.stored.fetch_add(1, Ordering::Relaxed) < QUARANTINE_ROW_CAP {
            let cut = raw.len().min(QUARANTINE_RAW_BYTES);
            self.q.lines.extend_from_slice(b"{\"reason\":");
            push_json_str(&mut self.q.lines, reason);
            self.q.lines.extend_from_slice(b",\"raw\":");
            push_json_str(&mut self.q.lines, &String::from_utf8_lossy(&raw[..cut]));
            self.q.lines.extend_from_slice(b"}\n");
        }
    }
}

/// Wraps `reader` in a gzip or zstd decoder when its first bytes say so.
pub fn auto_decode(mut reader: Box<dyn Read + Send>) -> io::Result<Box<dyn Read + Send>> {
    let mut magic = Vec::with_capacity(4);
    read_up_to(&mut *reader, &mut magic, 4)?;
    let replay = io::Cursor::new(magic.clone()).chain(reader);
    Ok(if magic.len() >= 2 && magic[..2] == [0x1f, 0x8b] {
        Box::new(flate2::read::MultiGzDecoder::new(io::BufReader::with_capacity(1 << 20, replay)))
    } else if magic.len() >= 4 && magic == [0x28, 0xb5, 0x2f, 0xfd] {
        Box::new(zstd::stream::read::Decoder::new(replay)?)
    } else {
        Box::new(replay)
    })
}

fn open_decoded(path: &Path) -> Result<(Box<dyn Read + Send>, u64), IngestError> {
    let what = format!("{}", path.display());
    let file = File::open(path).map_err(io_err(&what))?;
    let size = file.metadata().map_err(io_err(&what))?.len();
    let reader = auto_decode(Box::new(file)).map_err(io_err(&what))?;
    Ok((reader, size))
}

/// Ingests a file (plain, `.gz` or `.zst`, detected by magic bytes).
pub fn ingest_path(
    path: &Path,
    mut opts: IngestOptions,
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<IngestOutput, IngestError> {
    let (reader, size) = open_decoded(path)?;
    opts.total_bytes = Some(size);
    if opts.source_name == "input" {
        opts.source_name =
            path.file_name().map_or_else(|| "input".into(), |n| n.to_string_lossy().into_owned());
    }
    ingest_reader(reader, opts, progress)
}

fn read_up_to<R: Read + ?Sized>(r: &mut R, buf: &mut Vec<u8>, n: usize) -> io::Result<usize> {
    let start = buf.len();
    buf.resize(start + n, 0);
    let mut filled = 0;
    while filled < n {
        match r.read(&mut buf[start + filled..]) {
            Ok(0) => break,
            Ok(k) => filled += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                buf.truncate(start + filled);
                return Err(e);
            }
        }
    }
    buf.truncate(start + filled);
    Ok(filled)
}

/// Core pipeline over any byte stream.
pub fn ingest_reader(
    mut reader: Box<dyn Read + Send>,
    opts: IngestOptions,
    progress: &(dyn Fn(Progress) + Sync),
) -> Result<IngestOutput, IngestError> {
    let started = Instant::now();
    let src = opts.source_name.clone();
    let mut head = Vec::with_capacity(HEAD_BYTES);
    read_up_to(&mut *reader, &mut head, HEAD_BYTES).map_err(io_err(&src))?;
    if head.is_empty() {
        return Err(DetectError::Empty.into());
    }
    let det = detect(&head, opts.forced, opts.mapping.as_ref())?;
    let kind = det.parser.split_kind();
    let parser = &det.parser;
    let mut header_warning: Option<String> = None;

    let quarantine = match &opts.quarantine_path {
        Some(p) => {
            if let Some(dir) = p.parent() {
                std::fs::create_dir_all(dir).map_err(io_err(&format!("{}", dir.display())))?;
            }
            let f = File::create(p).map_err(io_err(&format!("{}", p.display())))?;
            let enc =
                zstd::stream::write::Encoder::new(BufWriter::new(f), 3).map_err(io_err("quarantine"))?;
            Some(QuarantineFile { enc })
        }
        None => None,
    };
    let run_context = match det.kind {
        FormatKind::PerfsageIngest => ingest0::header_run_context(&head).unwrap_or_else(|e| {
            header_warning = Some(format!("{src}: ignoring the header's Run Context: {e}"));
            None
        }),
        _ => None,
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let shared = Shared {
        rows: AtomicU64::new(0),
        rejected: AtomicU64::new(0),
        stored: AtomicU64::new(0),
        quarantine: Mutex::new(quarantine),
        latest_ms: now_ms.saturating_add(LATEST_AHEAD_MS),
        examples: Mutex::new(HashMap::new()),
    };

    let workers = if kind == SplitKind::Whole { 1 } else { opts.threads.max(1) };
    let (tx, rx) = crossbeam_channel::bounded::<Vec<u8>>(workers * 2);
    let mut bytes_read: u64 = head.len() as u64;
    let mut buf: Vec<u8> = head.split_off(det.header_len.min(head.len()));
    let mut read_err: Option<IngestError> = None;

    type Counts = HashMap<String, u64>;
    let results: Vec<(Rollup, Counts, Counts)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|w| {
                let rx = rx.clone();
                let shared = &shared;
                scope.spawn(move || {
                    let mut rollup = Rollup::new(w as u64 + 1);
                    let mut reasons: HashMap<String, u64> = HashMap::new();
                    let mut notes: HashMap<String, u64> = HashMap::new();
                    while let Ok(block) = rx.recv() {
                        let mut q = QBuf::default();
                        let mut sink =
                            WorkerSink { rollup: &mut rollup, q: &mut q, shared, rows: 0, rejected: 0 };
                        parser.parse_block(&block, &mut sink);
                        let (rows, rejected) = (sink.rows, sink.rejected);
                        shared.rows.fetch_add(rows, Ordering::Relaxed);
                        shared.rejected.fetch_add(rejected, Ordering::Relaxed);
                        for (k, v) in q.reasons {
                            *reasons.entry(k).or_insert(0) += v;
                        }
                        for (k, v) in q.notes {
                            *notes.entry(k).or_insert(0) += v;
                        }
                        if !q.lines.is_empty() {
                            if let Ok(mut guard) = shared.quarantine.lock() {
                                if let Some(f) = guard.as_mut() {
                                    let _ = f.enc.write_all(&q.lines);
                                }
                            }
                        }
                    }
                    (rollup, reasons, notes)
                })
            })
            .collect();
        drop(rx);

        let report_progress = |bytes: u64| {
            progress(Progress {
                bytes,
                total: opts.total_bytes,
                rows: shared.rows.load(Ordering::Relaxed),
                rejected: shared.rejected.load(Ordering::Relaxed),
                elapsed_secs: started.elapsed().as_secs_f64(),
            });
        };
        loop {
            if opts.cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) {
                read_err = Some(IngestError::Cancelled);
                break;
            }
            let want = opts.block_bytes;
            let got = match read_up_to(&mut *reader, &mut buf, want) {
                Ok(n) => n,
                Err(e) => {
                    read_err = Some(IngestError::Io { what: src.clone(), source: e });
                    break;
                }
            };
            bytes_read += got as u64;
            let eof = got < want;
            if kind == SplitKind::Whole && buf.len() > WHOLE_FILE_CAP {
                read_err =
                    Some(IngestError::TooLargeForFormat { format: det.kind.as_str(), limit: WHOLE_FILE_CAP });
                break;
            }
            let cut = complete_prefix(&buf, kind, eof);
            if cut > 0 {
                let tail = buf.split_off(cut);
                let block = std::mem::replace(&mut buf, tail);
                if tx.send(block).is_err() {
                    break;
                }
                buf.reserve(opts.block_bytes);
            }
            report_progress(bytes_read);
            if eof {
                break;
            }
        }
        drop(tx);
        let out: Vec<_> = handles.into_iter().map(|h| h.join().expect("ingest worker panicked")).collect();
        report_progress(bytes_read);
        out
    });
    if let Some(e) = read_err {
        return Err(e);
    }

    let quarantine_file = match shared.quarantine.into_inner().ok().flatten() {
        Some(q) => {
            let mut w = q.enc.finish().map_err(io_err("quarantine"))?;
            w.flush().map_err(io_err("quarantine"))?;
            opts.quarantine_path.clone()
        }
        None => None,
    };

    let mut reasons: HashMap<String, u64> = HashMap::new();
    let mut notes: HashMap<String, u64> = HashMap::new();
    let mut acc: Option<Rollup> = None;
    for (r, rs, ns) in results {
        for (k, v) in rs {
            *reasons.entry(k).or_insert(0) += v;
        }
        for (k, v) in ns {
            *notes.entry(k).or_insert(0) += v;
        }
        match acc.as_mut() {
            Some(a) => a.merge(r)?,
            None => acc = Some(r),
        }
    }
    let rollup = acc.expect("at least one worker");
    let rejected = shared.rejected.load(Ordering::Relaxed);
    let examples = shared.examples.into_inner().unwrap_or_default();
    let example = |key: &str| examples.get(key).map_or_else(|| key.to_string(), String::clone);
    let by_count = |m: HashMap<String, u64>| {
        let mut v: Vec<(String, u64)> = m.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    };
    let reject_reasons = by_count(reasons);
    if rollup.totals.rows == 0 {
        let hint = reject_reasons
            .first()
            .map(|(r, n)| format!(" Most common reason: {r} ({n} rows), e.g. {}.", example(r)))
            .unwrap_or_default();
        return Err(IngestError::NoValidSamples { source_name: src, rejected, hint });
    }
    let plural = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut warnings: Vec<String> = header_warning.into_iter().collect();
    warnings.extend(
        reject_reasons.iter().map(|(r, n)| format!("{} rejected: {}", plural(*n, "row", "rows"), example(r))),
    );
    warnings.extend(
        by_count(notes)
            .iter()
            .map(|(k, n)| format!("{} dropped: {}", plural(*n, "value", "values"), example(k))),
    );
    let meta = Meta {
        tool: det.kind.tool(),
        format: det.kind,
        source_name: src,
        size_bytes: bytes_read,
        rejected,
        reject_reasons,
        ingest_secs: started.elapsed().as_secs_f64(),
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    Ok(IngestOutput { report: rollup.finish(meta), quarantine_file, warnings, run_context })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{write_to, GenSpec, Limit};
    use std::io::Cursor;

    fn gen_bytes(kind: FormatKind, rows: u64) -> Vec<u8> {
        let mut out = Vec::new();
        write_to(&GenSpec::new(kind, rows), &mut out, Limit::Rows(rows)).unwrap();
        out
    }

    fn run(bytes: Vec<u8>, opts: IngestOptions) -> Result<IngestOutput, IngestError> {
        ingest_reader(Box::new(Cursor::new(bytes)), opts, &|_| {})
    }

    #[test]
    fn cancel_flag_stops_the_ingest() {
        let flag = Arc::new(AtomicBool::new(true));
        let opts = IngestOptions { cancel: Some(flag), ..IngestOptions::default() };
        let err = run(gen_bytes(FormatKind::JmeterCsv, 20_000), opts).err().expect("cancelled");
        assert!(matches!(err, IngestError::Cancelled), "{err}");
    }

    #[test]
    fn auto_decode_handles_plain_gzip_and_zstd_streams() {
        let plain = gen_bytes(FormatKind::JmeterCsv, 3_000);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&plain).unwrap();
        let gz = gz.finish().unwrap();
        let zst = zstd::stream::encode_all(&plain[..], 1).unwrap();
        for bytes in [plain.clone(), gz, zst] {
            let mut out = Vec::new();
            auto_decode(Box::new(Cursor::new(bytes))).unwrap().read_to_end(&mut out).unwrap();
            assert_eq!(out, plain);
        }
        let mut tiny = Vec::new();
        auto_decode(Box::new(Cursor::new(vec![b'a']))).unwrap().read_to_end(&mut tiny).unwrap();
        assert_eq!(tiny, b"a");
    }

    #[test]
    fn every_format_ingests_to_the_expected_row_count() {
        for (kind, rows) in [
            (FormatKind::JmeterCsv, 25_000u64),
            (FormatKind::JmeterXml, 8_000),
            (FormatKind::K6Json, 5_000),
            (FormatKind::K6Csv, 5_000),
            (FormatKind::LocustRequests, 20_000),
            (FormatKind::GatlingLog, 20_000),
            (FormatKind::GenericCsv, 20_000),
            (FormatKind::PerfsageIngest, 20_000),
        ] {
            let opts = IngestOptions { block_bytes: 256 * 1024, threads: 3, ..Default::default() };
            let out = run(gen_bytes(kind, rows), opts).unwrap_or_else(|e| panic!("{kind:?}: {e}"));
            assert_eq!(out.report.meta.format, kind);
            assert_eq!(out.report.totals.rows, rows, "{kind:?}");
            assert_eq!(out.report.meta.rejected, 0, "{kind:?}");
        }
    }

    #[test]
    fn small_blocks_and_many_threads_give_identical_aggregates() {
        let bytes = gen_bytes(FormatKind::JmeterCsv, 40_000);
        let a =
            run(bytes.clone(), IngestOptions { block_bytes: 64 * 1024, threads: 7, ..Default::default() })
                .unwrap();
        let b = run(bytes, IngestOptions { block_bytes: 8 << 20, threads: 1, ..Default::default() }).unwrap();
        assert_eq!(a.report.overall_hist, b.report.overall_hist);
        assert_eq!(a.report.totals, b.report.totals);
    }

    #[test]
    fn bad_rows_are_counted_and_quarantined_to_disk() {
        let mut data = String::from("timeStamp,elapsed,label,responseCode,success\n");
        for i in 0..1000 {
            if i % 10 == 0 {
                data.push_str(&format!("1700000{i:06},-3,bad,200,true\n"));
            } else {
                data.push_str(&format!("17000000{i:05},5,ok,200,true\n"));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let q = dir.path().join("sub/quarantine.jsonl.zst");
        let out =
            run(data.into_bytes(), IngestOptions { quarantine_path: Some(q.clone()), ..Default::default() })
                .unwrap();
        assert_eq!(out.report.totals.rows, 900);
        assert_eq!(out.report.meta.rejected, 100);
        assert_eq!(out.report.meta.reject_reasons, vec![("elapsed is negative".to_string(), 100)]);
        let raw = zstd::decode_all(File::open(q).unwrap()).unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert_eq!(text.lines().count(), 100);
        assert!(text.lines().next().unwrap().contains("elapsed is negative: -3"));
    }

    #[test]
    fn all_rows_rejected_is_an_error_naming_the_cause() {
        let err = run(
            b"timeStamp,elapsed,label\nnotatime,5,a\nalso-bad,6,b\n".to_vec(),
            IngestOptions { source_name: "x.jtl".into(), ..Default::default() },
        )
        .err()
        .unwrap();
        let msg = err.to_string();
        assert!(msg.contains("No valid samples found in 'x.jtl'") && msg.contains("all 2 row(s)"), "{msg}");
        assert!(msg.contains("unparseable timestamp"), "{msg}");
    }

    fn good_records(n: i64) -> String {
        (0..n)
            .map(|i| format!("{{\"t\":{},\"e\":5,\"l\":\"a\",\"s\":true}}\n", 1_700_000_000_000 + i * 1_000))
            .collect()
    }

    #[test]
    fn implausible_start_and_end_times_are_rejected_and_reported_with_an_example() {
        for (bad, reason) in [
            (r#"{"t":0,"e":5,"l":"Z","s":true}"#, "start time out of range"),
            (r#"{"t":-5,"e":5,"l":"Z","s":true}"#, "start time out of range"),
            (r#"{"t":4102444800000,"e":5,"l":"Z","s":true}"#, "start time out of range"),
            (
                r#"{"t":9223372036854775807,"e":9223372036854775807,"l":"Z","s":true}"#,
                "end time out of range",
            ),
            (r#"{"t":1700000000000,"e":9223372036854775807,"l":"Z","s":true}"#, "end time out of range"),
            (r#"{"t":1700000000000,"e":100000000000000,"l":"Z","s":true}"#, "end time out of range"),
        ] {
            let out = run(format!("{}{bad}\n", good_records(50)).into_bytes(), IngestOptions::default())
                .unwrap_or_else(|e| panic!("{bad}: {e}"));
            assert_eq!((out.report.totals.rows, out.report.meta.rejected), (50, 1), "{bad}");
            assert_eq!(out.report.meta.reject_reasons, vec![(reason.to_string(), 1)], "{bad}");
            assert!(out.report.global.len() < 100, "{bad}: {} buckets", out.report.global.len());
            let w = out.warnings.join("\n");
            assert!(w.contains(&format!("1 row rejected: {reason}")), "{bad}: {w}");
        }
    }

    #[test]
    fn a_jtl_row_stamped_at_the_epoch_is_rejected_not_bucketed() {
        let mut data = String::from("timeStamp,elapsed,label,responseCode,success\n");
        for i in 0..100i64 {
            data.push_str(&format!("{},5,ok,200,true\n", 1_700_000_000_000 + i * 1_000));
        }
        data.push_str("0,5,epoch,200,true\n");
        let out = run(data.into_bytes(), IngestOptions::default()).unwrap();
        assert_eq!((out.report.totals.rows, out.report.meta.rejected), (100, 1));
        assert!(out.report.global.len() < 100);
        assert!(out.warnings.join("\n").contains("1970-01-01T00:00:00.000Z"), "{:?}", out.warnings);
    }

    #[test]
    fn when_every_row_is_out_of_range_the_error_gives_an_example() {
        let err = run(b"{\"t\":5,\"e\":5,\"l\":\"Z\",\"s\":true}\n".to_vec(), IngestOptions::default())
            .err()
            .unwrap();
        let msg = err.to_string();
        assert!(msg.contains("start time out of range") && msg.contains("5 ms"), "{msg}");
    }

    #[test]
    fn locust_history_is_ingested_as_one_ordered_block() {
        let out = run(gen_bytes(FormatKind::LocustStatsHistory, 5_000), IngestOptions::default()).unwrap();
        assert!(!out.report.meta.format.per_request());
        assert!(out.report.totals.rows > 3_000);
    }

    #[test]
    fn gzip_and_zstd_inputs_are_read_transparently() {
        let raw = gen_bytes(FormatKind::JmeterCsv, 3_000);
        let dir = tempfile::tempdir().unwrap();
        let gz = dir.path().join("a.csv.gz");
        let mut enc = flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::fast());
        enc.write_all(&raw).unwrap();
        enc.finish().unwrap();
        let zs = dir.path().join("a.csv.zst");
        std::fs::write(&zs, zstd::encode_all(&raw[..], 1).unwrap()).unwrap();
        for p in [gz, zs] {
            let out = ingest_path(&p, IngestOptions::default(), &|_| {}).unwrap();
            assert_eq!(out.report.totals.rows, 3_000, "{}", p.display());
        }
    }

    #[test]
    fn progress_reports_monotonic_bytes() {
        let bytes = gen_bytes(FormatKind::JmeterCsv, 30_000);
        let total = bytes.len() as u64;
        let seen = Mutex::new(Vec::<u64>::new());
        let opts = IngestOptions { block_bytes: 128 * 1024, total_bytes: Some(total), ..Default::default() };
        ingest_reader(Box::new(Cursor::new(bytes)), opts, &|p| seen.lock().unwrap().push(p.bytes)).unwrap();
        let v = seen.into_inner().unwrap();
        assert!(v.len() > 5 && v.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(*v.last().unwrap(), total);
    }
}
