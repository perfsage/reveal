//! Upload endpoints: streaming multipart, pasted text and resumable chunked sessions.
//!
//! No raw upload is ever written to disk — bytes flow straight into the ingest
//! pipeline, so peak disk use is the size of the (small) report bundle.

use crate::baseline::parse_gate;
use crate::error::{AppError, AppResult};
use crate::jobs::{spawn_ingest, IngestSpec, Snapshot, UploadTx};
use crate::metadata::MetadataInput;
use crate::state::AppState;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use bytes::Bytes;
use reveal_engine::model::FormatKind;
use reveal_engine::parse::mapped::GenericMapping;
use reveal_engine::run::{RunMetadata, TEXT_FIELDS};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

const MIN_PASTE_CHARS: usize = 50;
/// Largest single chunk accepted by a chunked-upload `PUT`.
const MAX_CHUNK_BYTES: usize = 64 << 20;
/// Suggested chunk size returned to clients.
const CHUNK_BYTES: usize = 8 << 20;
/// How long to wait for an early ingest failure to surface after the body ends.
const SETTLE: Duration = Duration::from_millis(1500);
const SNIFF_BYTES: usize = 512;

/// `true` if `head` looks like text a parser could handle (or a gzip/zstd stream).
pub fn sniff(head: &[u8]) -> bool {
    if head.starts_with(&[0x1f, 0x8b]) || head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        return true;
    }
    if head.contains(&0) {
        return false;
    }
    let text = String::from_utf8_lossy(head);
    let stripped = text.trim_start();
    stripped.starts_with('<') || stripped.starts_with('{') || text.contains([',', '\t', ';'])
}

#[derive(Serialize)]
pub struct Started {
    pub report_id: String,
    pub job_id: String,
}

impl Started {
    /// JSON 202 for API callers; the live progress card for HTMX requests.
    fn accepted(self, headers: &HeaderMap) -> AppResult<Response> {
        if headers.contains_key("hx-request") {
            return Ok(crate::web::progress_fragment(&self.job_id, &self.report_id)?.into_response());
        }
        Ok((StatusCode::ACCEPTED, Json(self)).into_response())
    }
}

struct Options {
    name: Option<String>,
    forced: Option<FormatKind>,
    mapping: Option<GenericMapping>,
    /// Validated CI gate document.
    gate: Option<String>,
}

/// Removes a report whose upload was rejected after it had been created.
async fn discard(st: &AppState, started: &Started) -> AppResult<()> {
    abort(st, started).await;
    crate::api::remove_report(st, &started.report_id).await
}

fn parse_format(v: &str) -> AppResult<Option<FormatKind>> {
    let v = v.trim();
    if v.is_empty() || v == "auto" {
        return Ok(None);
    }
    FormatKind::parse(v).map(Some).ok_or_else(|| {
        AppError::BadRequest(format!("Unknown format {v:?}; use 'auto' or a supported format id"))
    })
}

fn parse_mapping(v: &str) -> AppResult<Option<GenericMapping>> {
    if v.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(v)
        .map(Some)
        .map_err(|e| AppError::BadRequest(format!("Invalid column mapping JSON: {e}")))
}

fn check_size(st: &AppState, size: u64) -> AppResult<()> {
    if size > st.settings.max_upload_bytes {
        return Err(AppError::TooLarge(format!(
            "File exceeds maximum allowed size of {} bytes",
            st.settings.max_upload_bytes
        )));
    }
    Ok(())
}

/// Waits (bounded) for the job to reach a terminal state, returning its snapshot.
async fn settle(st: &AppState, job_id: &str, within: Duration) -> Option<Snapshot> {
    let handle = st.jobs.get(job_id)?;
    let mut rx = handle.tx.subscribe();
    let wait = async {
        loop {
            let snap = rx.borrow_and_update().clone();
            if snap.is_terminal() {
                return snap;
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    };
    tokio::time::timeout(within, wait).await.ok()
}

/// 422 if the ingest already failed, else the caller continues.
async fn fail_if_ingest_failed(st: &AppState, job_id: &str, within: Duration) -> AppResult<()> {
    match settle(st, job_id, within).await {
        Some(s) if s.phase == "error" => Err(AppError::Unprocessable(s.message)),
        _ => Ok(()),
    }
}

async fn begin(
    st: &AppState,
    opts: &Options,
    filename: &str,
    size_hint: u64,
    total: Option<u64>,
    meta: &RunMetadata,
) -> AppResult<(Started, UploadTx)> {
    let name = opts.name.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| filename.to_string());
    let report = st.db.create_report(&name, filename, size_hint as i64).await?;
    if let Err(e) = st.db.set_run_metadata(&report.id, meta).await {
        st.db.delete_report(&report.id).await?;
        return Err(e);
    }
    if let Some(gate) = &opts.gate {
        st.db.set_gate(&report.id, Some(gate)).await?;
    }
    let job = st.db.create_job(&report.id).await?;
    let tx = spawn_ingest(
        st,
        IngestSpec {
            report_id: report.id.clone(),
            job_id: job.id.clone(),
            source_name: filename.to_string(),
            total,
            forced: opts.forced,
            mapping: opts.mapping.clone(),
        },
    );
    Ok((Started { report_id: report.id, job_id: job.id }, tx))
}

async fn abort(st: &AppState, started: &Started) {
    st.jobs.cancel(&started.job_id);
    settle(st, &started.job_id, Duration::from_secs(5)).await;
}

/// `POST /api/uploads/upload` — multipart, streamed straight into the ingest.
/// Text fields (`name`, `format`, `mapping`) should precede the `file` part.
async fn upload_file(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    mut mp: Multipart,
) -> AppResult<Response> {
    if let Some(len) =
        headers.get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok())
    {
        check_size(&st, len)?;
    }
    let mut opts = Options { name: None, forced: None, mapping: None, gate: None };
    let mut started: Option<Started> = None;
    let mut sent: u64 = 0;
    let mut input = MetadataInput::new(query);
    let mut late_metadata = false;
    let mut late_gate: Option<String> = None;
    // Finished only after every part was read and accepted.
    let mut upload: Option<UploadTx> = None;

    while let Some(mut field) =
        mp.next_field().await.map_err(|e| AppError::BadRequest(format!("reading multipart body: {e}")))?
    {
        let fname = field.name().unwrap_or("").to_string();
        if fname != "file" {
            let text = field
                .text()
                .await
                .map_err(|e| AppError::BadRequest(format!("reading field {fname:?}: {e}")))?;
            match fname.as_str() {
                "name" => {
                    if let Some(s) = &started {
                        st.db.rename_report(&s.report_id, text.trim()).await?;
                    }
                    opts.name = Some(text.trim().to_string());
                }
                "format" => opts.forced = parse_format(&text)?,
                "mapping" => opts.mapping = parse_mapping(&text)?,
                "gate" if started.is_some() => late_gate = Some(text),
                "gate" => opts.gate = Some(parse_gate(&text)?),
                other => {
                    if MetadataInput::accepts(other) {
                        input.field(other, text);
                        late_metadata = started.is_some();
                    }
                }
            }
            continue;
        }
        if started.is_some() {
            return Err(AppError::BadRequest("Only one 'file' part is accepted per upload".into()));
        }
        let filename = field.file_name().unwrap_or("upload.log").to_string();
        let mut head: Vec<u8> = Vec::new();
        let mut pending: Vec<Bytes> = Vec::new();
        let mut tx: Option<UploadTx> = None;
        loop {
            let chunk =
                field.chunk().await.map_err(|e| AppError::BadRequest(format!("reading upload body: {e}")))?;
            let Some(chunk) = chunk else { break };
            sent += chunk.len() as u64;
            if sent > st.settings.max_upload_bytes {
                if let Some(s) = &started {
                    abort(&st, s).await;
                }
                return Err(AppError::TooLarge(format!(
                    "File exceeds maximum allowed size of {} bytes",
                    st.settings.max_upload_bytes
                )));
            }
            if tx.is_none() {
                head.extend_from_slice(&chunk[..chunk.len().min(SNIFF_BYTES)]);
                pending.push(chunk);
                if head.len() < SNIFF_BYTES {
                    continue;
                }
                if !sniff(&head) {
                    return Err(AppError::Unsupported(
                        "File does not appear to be a valid log/CSV/JSON/XML document".into(),
                    ));
                }
                let content_len = headers
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<u64>().ok());
                let (s, t) = begin(&st, &opts, &filename, 0, content_len, &input.resolve()?).await?;
                started = Some(s);
                for p in pending.drain(..) {
                    if t.send(p).await.is_err() {
                        break;
                    }
                }
                tx = Some(t);
                continue;
            }
            let t = tx.as_ref().expect("sender exists after start");
            if t.send(chunk).await.is_err() {
                let s = started.as_ref().expect("started with sender");
                fail_if_ingest_failed(&st, &s.job_id, Duration::from_secs(5)).await?;
                return Err(AppError::Internal("ingest stopped consuming the upload".into()));
            }
        }
        if tx.is_none() {
            if !sniff(&head) {
                return Err(AppError::Unsupported(
                    "File does not appear to be a valid log/CSV/JSON/XML document".into(),
                ));
            }
            let (s, t) = begin(&st, &opts, &filename, sent, Some(sent), &input.resolve()?).await?;
            started = Some(s);
            for p in pending.drain(..) {
                if t.send(p).await.is_err() {
                    break;
                }
            }
            tx = Some(t);
        }
        upload = tx;
    }

    let started = started.ok_or_else(|| AppError::BadRequest("Multipart body has no 'file' part".into()))?;
    if late_metadata || late_gate.is_some() {
        let applied = match (input.resolve(), late_gate.as_deref().map(parse_gate).transpose()) {
            (Ok(meta), Ok(gate)) => match st.db.set_run_metadata(&started.report_id, &meta).await {
                Ok(()) => match gate {
                    Some(g) => st.db.set_gate(&started.report_id, Some(&g)).await,
                    None => Ok(()),
                },
                Err(e) => Err(e),
            },
            (Err(e), _) | (_, Err(e)) => Err(e),
        };
        if let Err(e) = applied {
            drop(upload);
            discard(&st, &started).await?;
            return Err(e);
        }
    }
    if let Some(t) = upload {
        t.finish();
    }
    st.db.set_report_size(&started.report_id, sent as i64).await?;
    fail_if_ingest_failed(&st, &started.job_id, SETTLE).await?;
    started.accepted(&headers)
}

#[derive(Deserialize)]
struct PasteForm {
    content: String,
    name: Option<String>,
    #[serde(flatten)]
    rest: HashMap<String, String>,
}

/// `POST /api/uploads/paste` — pasted text.
async fn paste(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Form(form): Form<PasteForm>,
) -> AppResult<Response> {
    if form.content.chars().count() < MIN_PASTE_CHARS {
        return Err(AppError::BadRequest(format!(
            "Pasted content is too short (minimum {MIN_PASTE_CHARS} characters)"
        )));
    }
    if !sniff(form.content.as_bytes()) {
        return Err(AppError::Unsupported(
            "Pasted content does not look like a valid log/CSV/JSON/XML document".into(),
        ));
    }
    let gate = form.rest.get("gate").map(|g| parse_gate(g)).transpose()?;
    let opts = Options { name: form.name, forced: None, mapping: None, gate };
    let len = form.content.len() as u64;
    let mut input = MetadataInput::new(query);
    for (k, v) in form.rest {
        input.field(&k, v);
    }
    let (started, tx) = begin(&st, &opts, "paste.log", len, Some(len), &input.resolve()?).await?;
    // A failed send means the ingest already stopped; its error is reported below.
    if tx.send(Bytes::from(form.content)).await.is_ok() {
        tx.finish();
    }
    fail_if_ingest_failed(&st, &started.job_id, SETTLE).await?;
    started.accepted(&headers)
}

// ---- chunked, resumable sessions ----------------------------------------

struct Session {
    report_id: String,
    job_id: String,
    total: u64,
    received: u64,
    tx: Option<UploadTx>,
    touched: Instant,
}

#[derive(Default)]
pub struct Sessions {
    map: Mutex<HashMap<String, Arc<AsyncMutex<Session>>>>,
}

impl Sessions {
    fn get(&self, id: &str) -> Option<Arc<AsyncMutex<Session>>> {
        self.map.lock().expect("sessions poisoned").get(id).cloned()
    }
    fn remove(&self, id: &str) -> Option<Arc<AsyncMutex<Session>>> {
        self.map.lock().expect("sessions poisoned").remove(id)
    }

    /// Cancels and drops sessions idle for longer than `idle`; returns how many.
    pub fn reap(&self, jobs: &crate::jobs::Jobs, idle: Duration) -> usize {
        let mut map = self.map.lock().expect("sessions poisoned");
        let stale: Vec<String> = map
            .iter()
            .filter_map(|(id, s)| {
                let g = s.try_lock().ok()?;
                (g.touched.elapsed() > idle).then(|| {
                    jobs.cancel(&g.job_id);
                    id.clone()
                })
            })
            .collect();
        for id in &stale {
            map.remove(id);
        }
        stale.len()
    }
}

#[derive(Deserialize)]
struct NewSession {
    filename: String,
    size: u64,
    name: Option<String>,
    format: Option<String>,
    mapping: Option<GenericMapping>,
    tags: Option<Value>,
    run_context: Option<Box<RawValue>>,
    /// The CI gate verdict: an object (or its JSON text) with a boolean `passed`.
    gate: Option<Value>,
}

/// Metadata of a session body: text fields are strings, `tags` an object (or its JSON
/// text) and `run_context` a document (or its JSON text), kept as written.
fn session_metadata(query: HashMap<String, String>, body: &NewSession, raw: &str) -> AppResult<RunMetadata> {
    let invalid = |e: String| AppError::Unprocessable(format!("invalid metadata: {e}"));
    let all: serde_json::Map<String, Value> =
        serde_json::from_str(raw).map_err(|e| invalid(e.to_string()))?;
    let mut input = MetadataInput::new(query);
    for field in TEXT_FIELDS {
        match all.get(field) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => input.field(field, s.clone()),
            Some(other) => return Err(invalid(format!("field {field} must be a string, got {other}"))),
        }
    }
    if let Some(tags) = &body.tags {
        input.field("tags", tags.as_str().map_or_else(|| tags.to_string(), str::to_string));
    }
    if let Some(doc) = &body.run_context {
        let text = serde_json::from_str::<String>(doc.get()).unwrap_or_else(|_| doc.get().to_string());
        input.field("run_context", text);
    }
    input.resolve()
}

#[derive(Serialize)]
struct SessionInfo {
    session_id: String,
    report_id: String,
    job_id: String,
    offset: u64,
    size: u64,
    complete: bool,
    chunk_size: usize,
}

fn info(id: &str, s: &Session) -> SessionInfo {
    SessionInfo {
        session_id: id.to_string(),
        report_id: s.report_id.clone(),
        job_id: s.job_id.clone(),
        offset: s.received,
        size: s.total,
        complete: s.received >= s.total,
        chunk_size: CHUNK_BYTES,
    }
}

async fn session_create(
    State(st): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
    Json(raw): Json<Box<RawValue>>,
) -> AppResult<Response> {
    let body: NewSession = serde_json::from_str(raw.get())
        .map_err(|e| AppError::Unprocessable(format!("invalid upload session request: {e}")))?;
    let meta = session_metadata(query, &body, raw.get())?;
    if body.filename.trim().is_empty() {
        return Err(AppError::BadRequest("filename must not be empty".into()));
    }
    if body.size == 0 {
        return Err(AppError::BadRequest("size must be greater than zero".into()));
    }
    check_size(&st, body.size)?;
    let opts = Options {
        name: body.name,
        forced: match body.format.as_deref() {
            Some(f) => parse_format(f)?,
            None => None,
        },
        mapping: body.mapping,
        gate: body
            .gate
            .as_ref()
            .map(|g| parse_gate(&g.as_str().map_or_else(|| g.to_string(), str::to_string)))
            .transpose()?,
    };
    let (started, tx) = begin(&st, &opts, &body.filename, body.size, Some(body.size), &meta).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let session = Session {
        report_id: started.report_id,
        job_id: started.job_id,
        total: body.size,
        received: 0,
        tx: Some(tx),
        touched: Instant::now(),
    };
    let out = info(&id, &session);
    st.sessions.map.lock().expect("sessions poisoned").insert(id, Arc::new(AsyncMutex::new(session)));
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

fn no_session(id: &str) -> AppError {
    AppError::NotFound(format!("Upload session {id:?} not found (it may have completed or expired)"))
}

async fn session_status(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<SessionInfo>> {
    let s = st.sessions.get(&id).ok_or_else(|| no_session(&id))?;
    let guard = s.lock().await;
    Ok(Json(info(&id, &guard)))
}

#[derive(Deserialize)]
struct OffsetQuery {
    offset: u64,
}

async fn session_put(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(q): Query<OffsetQuery>,
    body: Bytes,
) -> AppResult<Response> {
    let s = st.sessions.get(&id).ok_or_else(|| no_session(&id))?;
    let mut sess = s.lock().await;
    sess.touched = Instant::now();
    if body.len() > MAX_CHUNK_BYTES {
        return Err(AppError::TooLarge(format!(
            "Chunk of {} bytes exceeds the {MAX_CHUNK_BYTES}-byte chunk limit",
            body.len()
        )));
    }
    if q.offset > sess.received {
        return Ok((
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "detail": format!("Chunk offset {} is ahead of the {} bytes received; resume from the reported offset", q.offset, sess.received),
                "offset": sess.received,
            })),
        )
            .into_response());
    }
    let skip = (sess.received - q.offset) as usize;
    if skip >= body.len() {
        return Ok(Json(info(&id, &sess)).into_response());
    }
    let fresh = body.slice(skip..);
    if sess.received + fresh.len() as u64 > sess.total {
        return Err(AppError::BadRequest(format!(
            "Chunk runs past the declared size: {} + {} > {}",
            sess.received,
            fresh.len(),
            sess.total
        )));
    }
    if sess.received == 0 && !sniff(&fresh[..fresh.len().min(SNIFF_BYTES)]) {
        let job_id = sess.job_id.clone();
        drop(sess);
        st.sessions.remove(&id);
        st.jobs.cancel(&job_id);
        return Err(AppError::Unsupported(
            "File does not appear to be a valid log/CSV/JSON/XML document".into(),
        ));
    }
    let n = fresh.len() as u64;
    let delivered = match sess.tx.as_ref() {
        Some(tx) => tx.send(fresh).await.is_ok(),
        None => return Err(AppError::Conflict("Upload session is already complete".into())),
    };
    if !delivered {
        let job_id = sess.job_id.clone();
        drop(sess);
        st.sessions.remove(&id);
        fail_if_ingest_failed(&st, &job_id, Duration::from_secs(5)).await?;
        return Err(AppError::Internal("ingest stopped consuming the upload".into()));
    }
    sess.received += n;
    if sess.received == sess.total {
        if let Some(tx) = sess.tx.take() {
            tx.finish();
        }
        let (job_id, report_id, total) = (sess.job_id.clone(), sess.report_id.clone(), sess.total);
        let out = info(&id, &sess);
        drop(sess);
        st.sessions.remove(&id);
        st.db.set_report_size(&report_id, total as i64).await?;
        fail_if_ingest_failed(&st, &job_id, SETTLE).await?;
        return Ok(Json(out).into_response());
    }
    Ok(Json(info(&id, &sess)).into_response())
}

async fn session_delete(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<StatusCode> {
    let s = st.sessions.remove(&id).ok_or_else(|| no_session(&id))?;
    let mut sess = s.lock().await;
    st.jobs.cancel(&sess.job_id);
    sess.tx = None;
    Ok(StatusCode::NO_CONTENT)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/upload", post(upload_file))
        .route("/paste", post(paste))
        .route("/sessions", post(session_create))
        .route("/sessions/{id}", get(session_status).put(session_put).delete(session_delete))
        .layer(DefaultBodyLimit::disable())
}

#[cfg(test)]
mod tests {
    use super::sniff;

    #[test]
    fn sniff_accepts_text_formats_and_compressed_streams() {
        assert!(sniff(b"timeStamp,elapsed,label\n1,2,a\n"));
        assert!(sniff(b"<?xml version=\"1.0\"?><testResults>"));
        assert!(sniff(b"{\"type\":\"Metric\"}\n"));
        assert!(sniff(b"RUN\t1\t2\n"));
        assert!(sniff(&[0x1f, 0x8b, 0x08, 0x00, 0x00]));
        assert!(sniff(&[0x28, 0xb5, 0x2f, 0xfd, 0x00]));
    }

    #[test]
    fn sniff_rejects_binary_and_prose() {
        assert!(!sniff(&[0x89, b'P', b'N', b'G', 0, 1, 2]));
        assert!(!sniff(b"just some words with no separators"));
    }
}
