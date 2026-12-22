//! On-disk report bundle (`report.rvl`).
//!
//! `RVL2 | schema u16 LE | payload length u64 LE | zstd(bincode(Report))`.
//! `RVL1` bundles (written by 2.0) are `RVL1 | zstd(bincode(Report))` with the schema 1 layout.
//!
//! bincode is positional: changing `Report` means bumping [`SCHEMA_VERSION`] and keeping a
//! frozen copy of the previous layout that maps to the new one in [`decode`].

use crate::rollup::hist::SortedHist;
use crate::rollup::series::Series;
use crate::rollup::stats::{CorrMatrix, Moments};
use crate::rollup::{GlobalCell, LabelStats, Meta, Report, ScatterPt, SlowRow, Totals};
use bincode::Options;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC_V1: &[u8; 4] = b"RVL1";
const MAGIC_V2: &[u8; 4] = b"RVL2";

/// Layout of `Report` written by this build.
pub const SCHEMA_VERSION: u16 = 2;

/// Decoded bytes allowed per byte of bundle file, between [`DECODE_FLOOR`] and [`DECODE_CAP`].
/// Bundles compress well, so the factor is generous.
const DECODE_FACTOR: u64 = 1024;
const DECODE_FLOOR: u64 = 64 << 20;
const DECODE_CAP: u64 = 2 << 30;

fn decode_limit(file_size: u64) -> u64 {
    file_size.saturating_mul(DECODE_FACTOR).clamp(DECODE_FLOOR, DECODE_CAP)
}

#[derive(Debug, thiserror::Error)]
pub enum BundleError {
    #[error("bundle {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not a Reveal bundle (bad magic {found:?}); was it produced by another version?")]
    BadMagic { path: String, found: [u8; 4] },
    #[error("bundle {path} has schema version {found}, but this build reads up to {supported}; upgrade Reveal to open it")]
    UnsupportedVersion { path: String, found: u16, supported: u16 },
    #[error(
        "bundle {path} is truncated or corrupt: header declares {declared} payload bytes, found {found}"
    )]
    Length { path: String, declared: u64, found: u64 },
    #[error("bundle {path} is corrupt: decoding it would need more than {limit} bytes")]
    TooLarge { path: String, limit: u64 },
    #[error("encoding or decoding bundle {path}: {source}")]
    Decode {
        path: String,
        #[source]
        source: Box<bincode::ErrorKind>,
    },
}

pub fn save(report: &Report, path: &Path) -> Result<u64, BundleError> {
    let p = path.display().to_string();
    let io = |source| BundleError::Io { path: p.clone(), source };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let tmp = path.with_extension("rvl.tmp");
    let file = File::create(&tmp).map_err(io)?;
    let mut w = BufWriter::new(file);
    w.write_all(MAGIC_V2).map_err(io)?;
    w.write_all(&SCHEMA_VERSION.to_le_bytes()).map_err(io)?;
    let len_at = w.stream_position().map_err(io)?;
    w.write_all(&0u64.to_le_bytes()).map_err(io)?;
    let start = w.stream_position().map_err(io)?;
    let mut enc = zstd::stream::write::Encoder::new(w, 3).map_err(io)?;
    bincode::serialize_into(&mut enc, report)
        .map_err(|source| BundleError::Decode { path: p.clone(), source })?;
    let mut w = enc.finish().map_err(io)?;
    let len = w.stream_position().map_err(io)? - start;
    w.seek(SeekFrom::Start(len_at)).map_err(io)?;
    w.write_all(&len.to_le_bytes()).map_err(io)?;
    w.flush().map_err(io)?;
    drop(w);
    std::fs::rename(&tmp, path).map_err(io)?;
    Ok(std::fs::metadata(path).map_err(io)?.len())
}

/// Schema 1 layout of [`Totals`]: no record of when the last request finished.
#[derive(Deserialize)]
struct TotalsV1 {
    rows: u64,
    min_ts: i64,
    max_ts: i64,
    max_elapsed: i64,
    n_success: u64,
    n_bytes: u64,
    n_sent: u64,
    n_grp: u64,
    n_all: u64,
    n_latency: u64,
    n_connect: u64,
    n_idle: u64,
}

impl From<TotalsV1> for Totals {
    fn from(t: TotalsV1) -> Totals {
        Totals {
            rows: t.rows,
            min_ts: t.min_ts,
            max_ts: t.max_ts,
            max_elapsed: t.max_elapsed,
            max_end_ts: t.max_ts + t.max_elapsed,
            n_success: t.n_success,
            n_bytes: t.n_bytes,
            n_sent: t.n_sent,
            n_grp: t.n_grp,
            n_all: t.n_all,
            n_latency: t.n_latency,
            n_connect: t.n_connect,
            n_idle: t.n_idle,
        }
    }
}

/// Schema 1 layout of [`Report`], written by 2.0.
#[derive(Deserialize)]
struct ReportV1 {
    meta: Meta,
    labels: Vec<String>,
    codes: Vec<String>,
    per_label: Vec<LabelStats>,
    overall_hist: SortedHist,
    overall_moments: Moments,
    global: Series<GlobalCell>,
    corr: CorrMatrix,
    scatter: Vec<ScatterPt>,
    slowest: Vec<SlowRow>,
    err_pairs: Vec<(u32, u32, u64)>,
    totals: TotalsV1,
}

impl From<ReportV1> for Report {
    fn from(r: ReportV1) -> Report {
        Report {
            meta: r.meta,
            labels: r.labels,
            codes: r.codes,
            per_label: r.per_label,
            overall_hist: r.overall_hist,
            overall_moments: r.overall_moments,
            global: r.global,
            corr: r.corr,
            scatter: r.scatter,
            slowest: r.slowest,
            err_pairs: r.err_pairs,
            totals: r.totals.into(),
        }
    }
}

fn read_report<T: DeserializeOwned>(dec: impl Read, limit: u64, path: &str) -> Result<T, BundleError> {
    // The options of `bincode::serialize_into` (fixint, little endian), plus a size limit
    // so that a corrupt length cannot trigger a huge allocation.
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .allow_trailing_bytes()
        .with_limit(limit)
        .deserialize_from(dec)
        .map_err(|source| match *source {
            bincode::ErrorKind::SizeLimit => BundleError::TooLarge { path: path.to_string(), limit },
            _ => BundleError::Decode { path: path.to_string(), source },
        })
}

/// Decodes a compressed payload of the given schema version into the current `Report`.
fn decode(payload: impl Read, version: u16, limit: u64, path: &str) -> Result<Report, BundleError> {
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(BundleError::UnsupportedVersion {
            path: path.to_string(),
            found: version,
            supported: SCHEMA_VERSION,
        });
    }
    let dec = zstd::stream::read::Decoder::new(payload)
        .map_err(|source| BundleError::Io { path: path.to_string(), source })?;
    if version == 1 {
        read_report::<ReportV1>(dec, limit, path).map(Report::from)
    } else {
        read_report(dec, limit, path)
    }
}

pub fn load(path: &Path) -> Result<Report, BundleError> {
    let p = path.display().to_string();
    let io = |source| BundleError::Io { path: p.clone(), source };
    let file = File::open(path).map_err(io)?;
    let size = file.metadata().map_err(io)?.len();
    let mut r = BufReader::new(file);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic).map_err(io)?;
    let mut report = match &magic {
        MAGIC_V1 => decode(r, 1, decode_limit(size), &p)?,
        MAGIC_V2 => {
            let mut version = [0u8; 2];
            r.read_exact(&mut version).map_err(io)?;
            let mut len = [0u8; 8];
            r.read_exact(&mut len).map_err(io)?;
            let declared = u64::from_le_bytes(len);
            let found = size - r.stream_position().map_err(io)?;
            let version = u16::from_le_bytes(version);
            if version <= SCHEMA_VERSION && declared != found {
                return Err(BundleError::Length { path: p, declared, found });
            }
            decode(r, version, decode_limit(size), &p)?
        }
        _ => return Err(BundleError::BadMagic { path: p, found: magic }),
    };
    report.prepare();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{write_to, GenSpec, Limit};
    use crate::ingest::{ingest_reader, IngestOptions};
    use crate::model::FormatKind;
    use std::io::Cursor;

    fn report() -> Report {
        let mut data = Vec::new();
        write_to(&GenSpec::new(FormatKind::JmeterCsv, 20_000), &mut data, Limit::Rows(20_000)).unwrap();
        ingest_reader(Box::new(Cursor::new(data)), IngestOptions::default(), &|_| {}).unwrap().report
    }

    #[test]
    fn save_load_round_trip_preserves_queries() {
        let r = report();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r/report.rvl");
        let size = save(&r, &path).unwrap();
        assert!(size > 0 && !dir.path().join("r/report.rvl.tmp").exists());
        let back = load(&path).unwrap();
        assert_eq!(back.totals, r.totals);
        assert_eq!(back.labels, r.labels);
        assert_eq!(back.overall_hist.quantile(0.99), r.overall_hist.quantile(0.99));
        assert_eq!(back.scatter, r.scatter);
    }

    #[test]
    fn foreign_files_are_rejected_with_a_clear_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.rvl");
        std::fs::write(&path, b"PAR1....").unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("not a Reveal bundle"), "{err}");
        assert!(load(&dir.path().join("missing.rvl")).is_err());
    }

    fn fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rvl1-sample.rvl")
    }

    #[test]
    fn rvl1_bundles_written_by_2_0_still_load() {
        assert_eq!(&std::fs::read(fixture()).unwrap()[..4], b"RVL1");
        let r = load(&fixture()).unwrap();
        assert_eq!(r.totals.rows, 400);
        assert_eq!(r.labels.len(), 4);
        assert_eq!(r.meta.format, FormatKind::JmeterCsv);
        assert_eq!(r.overall_hist.quantile(1.0), Some(8500.0));
        // Schema 1 did not record when the last request finished, so old reports keep the upper bound.
        assert_eq!(r.totals.max_end_ts, r.totals.max_ts + r.totals.max_elapsed);
    }

    #[test]
    fn saved_bundles_carry_an_rvl2_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        let r = load(&fixture()).unwrap();
        save(&r, &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"RVL2");
        assert_eq!(u16::from_le_bytes([bytes[4], bytes[5]]), SCHEMA_VERSION);
        let len = u64::from_le_bytes(bytes[6..14].try_into().unwrap());
        assert_eq!(len, bytes.len() as u64 - 14);
        assert_eq!(load(&path).unwrap().totals, r.totals);
    }

    #[test]
    fn a_future_schema_version_is_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        save(&load(&fixture()).unwrap(), &path).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[4..6].copy_from_slice(&7u16.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        let err = load(&path).unwrap_err().to_string();
        assert!(err.contains("schema version 7") && err.contains("up to 2"), "{err}");
    }

    #[test]
    fn a_truncated_payload_fails_with_both_lengths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("r.rvl");
        save(&load(&fixture()).unwrap(), &path).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 5]).unwrap();
        let err = load(&path).unwrap_err().to_string();
        let declared = bytes.len() - 14;
        assert!(err.contains("truncated") && err.contains(&declared.to_string()), "{err}");
    }

    #[test]
    fn a_corrupt_huge_string_length_is_refused_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = load(&fixture()).unwrap();
        r.meta.source_name = "MARKER-NAME".into();
        let mut raw = bincode::serialize(&r).unwrap();
        let at = raw.windows(11).position(|w| w == b"MARKER-NAME").unwrap();
        raw[at - 8..at].copy_from_slice(&(1u64 << 30).to_le_bytes());
        let payload = zstd::encode_all(Cursor::new(raw), 3).unwrap();
        for (name, header) in [
            ("v1.rvl", b"RVL1".to_vec()),
            (
                "v2.rvl",
                [b"RVL2".as_slice(), &SCHEMA_VERSION.to_le_bytes(), &(payload.len() as u64).to_le_bytes()]
                    .concat(),
            ),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, [header, payload.clone()].concat()).unwrap();
            let err = load(&path).unwrap_err().to_string();
            assert!(err.contains("corrupt") && err.contains(&DECODE_FLOOR.to_string()), "{name}: {err}");
        }
    }

    #[test]
    fn the_decode_limit_scales_with_the_file_between_a_floor_and_a_cap() {
        assert_eq!(decode_limit(10), DECODE_FLOOR);
        assert_eq!(decode_limit(1 << 20), DECODE_FACTOR << 20);
        assert_eq!(decode_limit(u64::MAX), DECODE_CAP);
    }
}
