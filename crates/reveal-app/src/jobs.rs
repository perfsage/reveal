//! Background ingest jobs: progress hub, cancellation and the ingest runner.

use crate::db::{JobStatus, ReportStats, ReportStatus};
use crate::state::AppState;
use bytes::Bytes;
use reveal_engine::bundle;
use reveal_engine::ingest::{auto_decode, ingest_reader, IngestError, IngestOptions, Progress};
use reveal_engine::model::FormatKind;
use reveal_engine::parse::mapped::GenericMapping;
use reveal_engine::run::RunMetadata;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// Progress as sent to clients.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    pub pct: f64,
    pub phase: String,
    pub message: String,
}

impl Snapshot {
    pub fn is_terminal(&self) -> bool {
        self.phase == "done" || self.phase == "error"
    }
}

pub struct JobHandle {
    pub tx: watch::Sender<Snapshot>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct Jobs {
    map: Mutex<HashMap<String, Arc<JobHandle>>>,
}

impl Jobs {
    pub fn register(&self, job_id: &str) -> Arc<JobHandle> {
        let (tx, _) = watch::channel(Snapshot { pct: 0.0, phase: "queued".into(), message: "Queued".into() });
        let h = Arc::new(JobHandle { tx, cancel: Arc::new(AtomicBool::new(false)) });
        self.map.lock().expect("jobs poisoned").insert(job_id.to_string(), h.clone());
        h
    }

    pub fn get(&self, job_id: &str) -> Option<Arc<JobHandle>> {
        self.map.lock().expect("jobs poisoned").get(job_id).cloned()
    }

    pub fn remove(&self, job_id: &str) {
        self.map.lock().expect("jobs poisoned").remove(job_id);
    }

    /// Asks a running job to stop; `false` if it is not running in this process.
    pub fn cancel(&self, job_id: &str) -> bool {
        match self.get(job_id) {
            Some(h) => {
                h.cancel.store(true, Ordering::Relaxed);
                true
            }
            None => false,
        }
    }
}

/// Everything the runner needs to know about one upload.
pub struct IngestSpec {
    pub report_id: String,
    pub job_id: String,
    pub source_name: String,
    /// Expected raw bytes, when known (drives the percentage).
    pub total: Option<u64>,
    pub forced: Option<FormatKind>,
    pub mapping: Option<GenericMapping>,
}

/// The ingest stopped reading before the upload ended.
#[derive(Debug)]
pub struct IngestStopped;

/// Sending half of an upload. The ingest treats the stream as truncated (and
/// fails) unless [`UploadTx::finish`] is called before the sender goes away.
pub struct UploadTx {
    tx: mpsc::Sender<Bytes>,
    complete: Arc<AtomicBool>,
}

impl UploadTx {
    /// `Err` means the ingest has stopped consuming (it failed or was cancelled).
    pub async fn send(&self, chunk: Bytes) -> Result<(), IngestStopped> {
        self.tx.send(chunk).await.map_err(|_| IngestStopped)
    }

    /// Marks the stream as complete and closes it.
    pub fn finish(self) {
        self.complete.store(true, Ordering::Release);
    }
}

/// Adapts an async byte channel to a blocking [`Read`], counting raw bytes.
pub struct ChannelReader {
    rx: mpsc::Receiver<Bytes>,
    cur: Bytes,
    counter: Arc<AtomicU64>,
    complete: Arc<AtomicBool>,
}

impl ChannelReader {
    pub fn new(rx: mpsc::Receiver<Bytes>, counter: Arc<AtomicU64>, complete: Arc<AtomicBool>) -> Self {
        ChannelReader { rx, cur: Bytes::new(), counter, complete }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        while self.cur.is_empty() {
            match self.rx.blocking_recv() {
                Some(b) => {
                    self.counter.fetch_add(b.len() as u64, Ordering::Relaxed);
                    self.cur = b;
                }
                None if self.complete.load(Ordering::Acquire) => return Ok(0),
                None => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!(
                            "upload ended early after {} bytes (connection lost or cancelled)",
                            self.counter.load(Ordering::Relaxed)
                        ),
                    ))
                }
            }
        }
        let n = out.len().min(self.cur.len());
        out[..n].copy_from_slice(&self.cur[..n]);
        self.cur = self.cur.slice(n..);
        Ok(n)
    }
}

pub fn human_bytes(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn percent(raw: u64, total: Option<u64>) -> f64 {
    let frac = match total {
        Some(t) if t > 0 => (raw as f64 / t as f64).min(1.0),
        _ => 1.0 - (-(raw as f64) / (2.0 * 1024.0 * 1024.0 * 1024.0)).exp(),
    };
    5.0 + 90.0 * frac
}

fn publish(handle: &JobHandle, pct: f64, phase: &str, message: &str) {
    handle.tx.send_replace(Snapshot { pct, phase: phase.into(), message: message.into() });
}

/// Starts the ingest for an upload; returns the sender the upload body is pushed into.
pub fn spawn_ingest(state: &AppState, spec: IngestSpec) -> UploadTx {
    let (tx, rx) = mpsc::channel::<Bytes>(16);
    let complete = Arc::new(AtomicBool::new(false));
    let handle = state.jobs.register(&spec.job_id);
    let st = state.clone();
    let reader_complete = complete.clone();
    tokio::spawn(async move { run(st, spec, rx, reader_complete, handle).await });
    UploadTx { tx, complete }
}

async fn run(
    st: AppState,
    spec: IngestSpec,
    rx: mpsc::Receiver<Bytes>,
    complete: Arc<AtomicBool>,
    handle: Arc<JobHandle>,
) {
    let IngestSpec { report_id, job_id, source_name, total, forced, mapping } = spec;
    if let Err(e) = st.db.set_report_status(&report_id, ReportStatus::Processing).await {
        tracing::error!(%report_id, error = %e, "marking report processing failed");
    }
    publish(&handle, 5.0, "parse", "Receiving and parsing…");
    if let Err(e) = st.db.update_job_progress(&job_id, 5.0, "parse", "Receiving and parsing…").await {
        tracing::error!(%job_id, error = %e, "recording job start failed");
    }

    let raw = Arc::new(AtomicU64::new(0));
    let opts = IngestOptions {
        forced,
        mapping,
        quarantine_path: Some(st.files.quarantine(&report_id)),
        source_name: source_name.clone(),
        total_bytes: total,
        cancel: Some(handle.cancel.clone()),
        ..IngestOptions::default()
    };
    let bundle_path = st.files.bundle(&report_id);
    let raw_out = raw.clone();
    let rt = tokio::runtime::Handle::current();
    let (db, jid, h2, raw2) = (st.db.clone(), job_id.clone(), handle.clone(), raw.clone());
    let src = source_name.clone();
    let worker =
        tokio::task::spawn_blocking(move || -> Result<reveal_engine::ingest::IngestOutput, String> {
            let last_db = Mutex::new(Instant::now() - Duration::from_secs(1));
            let progress = |p: Progress| {
                let got = raw2.load(Ordering::Relaxed);
                let pct = percent(got, total);
                let rate = if p.elapsed_secs > 0.0 { got as f64 / p.elapsed_secs / 1e6 } else { 0.0 };
                let msg = format!("{} read · {} rows · {rate:.0} MB/s", human_bytes(got), p.rows);
                publish(&h2, pct, "parse", &msg);
                let mut last = last_db.lock().expect("progress throttle poisoned");
                if last.elapsed() >= Duration::from_secs(1) {
                    *last = Instant::now();
                    let (db, jid) = (db.clone(), jid.clone());
                    rt.spawn(async move {
                        if let Err(e) = db.update_job_progress(&jid, pct, "parse", &msg).await {
                            tracing::warn!(job_id = %jid, error = %e, "progress write failed");
                        }
                    });
                }
            };
            let reader = auto_decode(Box::new(ChannelReader::new(rx, raw.clone(), complete)))
                .map_err(|e| IngestError::Io { what: src.clone(), source: e }.to_string())?;
            let out = ingest_reader(reader, opts, &progress).map_err(|e| e.to_string())?;
            publish(&h2, 96.0, "aggregate", "Saving report…");
            bundle::save(&out.report, &bundle_path).map_err(|e| {
                tracing::error!(path = %bundle_path.display(), error = %e, "saving the report bundle failed");
                format!("saving the report: {e}")
            })?;
            Ok(out)
        });

    let outcome = match worker.await {
        Ok(r) => r,
        Err(e) => Err(format!("internal error while ingesting {source_name:?}: {e}")),
    };
    let uploaded = raw_out.load(Ordering::Relaxed);
    match outcome {
        Ok(out) => {
            for w in &out.warnings {
                tracing::warn!(%report_id, "{w}");
            }
            if let Some(doc) = &out.run_context {
                apply_header_context(&st, &report_id, doc).await;
            }
            let report = out.report;
            let stats = ReportStats {
                size_bytes: if uploaded > 0 { uploaded } else { report.meta.size_bytes } as i64,
                row_count: (report.totals.rows + report.meta.rejected) as i64,
                parsed_row_count: report.totals.rows as i64,
                error_row_count: report.meta.rejected as i64,
                duration_seconds: report.span_ms() as f64 / 1000.0,
                tool: report.meta.tool.as_str().to_string(),
                format: report.meta.format.as_str().to_string(),
                engine_version: report.meta.engine_version.clone(),
            };
            st.cache.invalidate(&report_id);
            let saved = st.db.finish_report(&report_id, &stats).await;
            let finished = match saved {
                Ok(()) => st.db.finish_job(&job_id, JobStatus::Done, "done", "Report ready", None).await,
                Err(e) => Err(e),
            };
            match finished {
                Ok(()) => publish(&handle, 100.0, "done", "Report ready"),
                Err(e) => {
                    fail(&st, &handle, &report_id, &job_id, &format!("recording the finished report: {e}"))
                        .await
                }
            }
        }
        Err(message) => {
            let cancelled = handle.cancel.load(Ordering::Relaxed);
            let text = if cancelled { "Cancelled".to_string() } else { message };
            fail(&st, &handle, &report_id, &job_id, &text).await;
        }
    }
    let jobs_st = st.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(120)).await;
        jobs_st.jobs.remove(&jid);
    });
}

/// Fills the run details an upload left unset from the `perfsage.ingest/0` header's Run
/// Context; upload fields and metadata already stored win. A rejected header is logged.
async fn apply_header_context(st: &AppState, report_id: &str, doc: &str) {
    let stored = match st.db.report(report_id).await {
        Ok(Some(row)) => row.run_metadata(),
        Ok(None) => return,
        Err(e) => Err(e),
    };
    let merged = stored.and_then(|stored| {
        let mut m = RunMetadata::default();
        m.apply_context(doc, None)?;
        m.overlay(&stored)?;
        Ok(m)
    });
    let saved = match merged {
        Ok(m) => st.db.set_run_metadata(report_id, &m).await,
        Err(e) => Err(e),
    };
    if let Err(e) = saved {
        tracing::warn!(%report_id, error = %e, "ignoring the Run Context in the perfsage.ingest/0 header");
    }
}

async fn fail(st: &AppState, handle: &JobHandle, report_id: &str, job_id: &str, message: &str) {
    tracing::warn!(%report_id, %job_id, error = message, "ingest failed");
    if let Err(e) = st.db.set_report_status(report_id, ReportStatus::Failed).await {
        tracing::error!(%report_id, error = %e, "marking report failed");
    }
    let status = if handle.cancel.load(Ordering::Relaxed) { JobStatus::Cancelled } else { JobStatus::Failed };
    if let Err(e) = st.db.finish_job(job_id, status, "error", message, Some(message)).await {
        tracing::error!(%job_id, error = %e, "recording job failure failed");
    }
    publish(handle, 100.0, "error", message);
}

/// Marks jobs left running by a previous process as failed.
pub async fn recover_interrupted(st: &AppState) -> crate::error::AppResult<usize> {
    let stale = st.db.interrupted_jobs().await?;
    let msg = "Interrupted by server restart; re-upload the file";
    for (job_id, report_id) in &stale {
        st.db.set_report_status(report_id, ReportStatus::Failed).await?;
        st.db.finish_job(job_id, JobStatus::Failed, "error", msg, Some(msg)).await?;
    }
    Ok(stale.len())
}
