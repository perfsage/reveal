//! JSON/SSE API: reports, charts, jobs, settings and AI.

use crate::ai;
use crate::cache::Loaded;
use crate::crypto::encrypt_key;
use crate::db::{iso_opt, JobRow, ListQuery, ReportRow, ReportStatus, SortKey};
use crate::error::{AppError, AppResult};
use crate::jobs::Snapshot;
use crate::metadata;
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use axum_extra::extract::Query;
use futures_util::stream::{self, Stream};
use reveal_engine::analysis::SloConfig;
use reveal_engine::charts::{self, ChartError, ChartQuery};
use serde::Deserialize;
use serde_json::{json, Value};
use std::convert::Infallible;
use std::io::{BufRead, BufReader};
use std::sync::Arc;

const MAX_REJECTED_SAMPLES: usize = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/reports", get(list_reports))
        .route("/reports/flush", post(flush))
        .route("/reports/{id}", get(get_report).patch(patch_report).delete(delete_report))
        .route("/reports/{id}/metadata", get(metadata::get_metadata).patch(metadata::patch_metadata))
        .route("/reports/{id}/analysis", get(analysis))
        .route("/reports/{id}/labels", get(labels))
        .route("/reports/{id}/rejected", get(rejected))
        .route("/reports/{id}/charts", get(chart_catalog))
        .route("/reports/{id}/charts/{chart}", get(chart))
        .route("/compare", get(compare))
        .merge(crate::export::router())
        .route("/jobs/{id}", get(get_job))
        .route("/jobs/{id}/events", get(job_events))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route("/settings", get(get_settings))
        .route("/settings/ai-key", post(save_ai_key))
        .route("/settings/slo", post(save_slo))
        .route("/ai/{id}/generate", post(generate_ai))
}

// ---- SLO configuration ---------------------------------------------------

/// Applies the fields present in `v` over `base`, validating each.
pub fn overlay_slo(v: &Value, base: SloConfig) -> Result<SloConfig, String> {
    let obj = v.as_object().ok_or_else(|| format!("SLO config must be a JSON object, got {v}"))?;
    let mut c = base;
    for (key, slot, lo, hi) in [
        ("p90_ms", &mut c.p90_ms, f64::MIN_POSITIVE, f64::MAX),
        ("p99_ms", &mut c.p99_ms, f64::MIN_POSITIVE, f64::MAX),
        ("error_rate_pct", &mut c.error_rate_pct, 0.0, 100.0),
        ("apdex_t", &mut c.apdex_t, f64::MIN_POSITIVE, f64::MAX),
    ] {
        if let Some(raw) = obj.get(key) {
            let n = raw.as_f64().ok_or_else(|| format!("SLO field {key} must be a number, got {raw}"))?;
            if !n.is_finite() || n < lo || n > hi {
                return Err(format!("SLO field {key} out of range: {n}"));
            }
            *slot = n;
        }
    }
    Ok(c)
}

/// App-wide SLO defaults (saved in Settings), else the built-ins.
pub async fn default_slo(st: &AppState) -> AppResult<SloConfig> {
    match st.db.setting("slo_defaults").await? {
        Some(raw) => match serde_json::from_str::<Value>(&raw)
            .map_err(|e| e.to_string())
            .and_then(|v| overlay_slo(&v, SloConfig::default()))
        {
            Ok(c) => Ok(c),
            Err(e) => {
                tracing::warn!(error = %e, "malformed slo_defaults setting; using built-in defaults");
                Ok(SloConfig::default())
            }
        },
        None => Ok(SloConfig::default()),
    }
}

/// Report override → app defaults → built-ins.
pub async fn effective_slo(st: &AppState, row: &ReportRow) -> AppResult<SloConfig> {
    let base = default_slo(st).await?;
    match &row.slo_config_json {
        Some(raw) => {
            let v: Value = serde_json::from_str(raw).map_err(|e| {
                AppError::Internal(format!("report {} has a malformed SLO override {raw:?}: {e}", row.id))
            })?;
            overlay_slo(&v, base).map_err(|e| AppError::Internal(format!("report {}: {e}", row.id)))
        }
        None => Ok(base),
    }
}

fn slo_json(c: &SloConfig) -> Value {
    json!({"p90_ms": c.p90_ms, "p99_ms": c.p99_ms, "error_rate_pct": c.error_rate_pct, "apdex_t": c.apdex_t})
}

// ---- loading helpers -----------------------------------------------------

pub async fn row(st: &AppState, id: &str) -> AppResult<ReportRow> {
    st.db.report(id).await?.ok_or_else(|| AppError::NotFound(format!("Report {id:?} not found")))
}

/// Row + loaded bundle; fails with 409 if the report is not ready yet.
pub async fn ready(st: &AppState, id: &str) -> AppResult<(ReportRow, Arc<Loaded>)> {
    let r = row(st, id).await?;
    match r.status_kind() {
        Some(ReportStatus::Ready) => {}
        _ => {
            return Err(AppError::Conflict(format!(
                "Report {id:?} is {}; data is available once it is ready",
                r.status.to_lowercase()
            )))
        }
    }
    let loaded = st.cache.get(&st.files, id).await?;
    Ok((r, loaded))
}

fn tags_json(r: &ReportRow) -> Value {
    match r.run_metadata() {
        Ok(m) => json!(m.tags),
        Err(e) => {
            tracing::warn!(error = %e, "unreadable run metadata; listing the report without tags");
            json!({})
        }
    }
}

pub fn report_json(r: &ReportRow) -> Value {
    let format_display = r
        .format
        .as_deref()
        .and_then(reveal_engine::model::FormatKind::parse)
        .map(|f| f.display().to_string());
    json!({
        "id": r.id,
        "name": r.name,
        "source_filename": r.source_filename,
        "status": r.status.to_lowercase(),
        "created_at": r.created_iso(),
        "size_bytes": r.size_bytes,
        "row_count": r.row_count,
        "parsed_row_count": r.parsed_row_count,
        "error_row_count": r.error_row_count,
        "duration_seconds": r.duration_seconds,
        "tool": r.tool.clone().unwrap_or_else(|| "jmeter".into()),
        "format": r.format,
        "format_display": format_display,
        "engine_version": r.engine_version,
        "has_ai_insights": r.has_ai_insights,
        "has_slo_override": r.slo_config_json.is_some(),
        "project": r.project,
        "scenario": r.scenario,
        "run_id": r.run_id,
        "release_version": r.release_version,
        "git_sha": r.git_sha,
        "environment": r.environment,
        "testbed_fingerprint": r.testbed_fingerprint,
        "ci_provider": r.ci_provider,
        "ci_build_url": r.ci_build_url,
        "branch": r.branch,
        "tags": tags_json(r),
    })
}

// ---- reports -------------------------------------------------------------

#[derive(Default, Deserialize)]
pub struct ListParams {
    pub q: Option<String>,
    pub status: Option<String>,
    pub sort: Option<String>,
    pub order: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
    pub project: Option<String>,
    pub scenario: Option<String>,
    pub environment: Option<String>,
}

fn exact(v: &Option<String>) -> Option<String> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn list_query(p: &ListParams) -> AppResult<(ListQuery, i64, i64)> {
    let status = match p.status.as_deref().filter(|s| !s.is_empty() && *s != "all") {
        Some(s) => Some(
            ReportStatus::parse(s)
                .ok_or_else(|| AppError::BadRequest(format!("Unknown status filter {s:?}")))?,
        ),
        None => None,
    };
    let sort = match p.sort.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => SortKey::parse(s).ok_or_else(|| {
            AppError::BadRequest(format!("Unknown sort key {s:?}; use created_at, name, size or rows"))
        })?,
        None => SortKey::Created,
    };
    let descending = match p.order.as_deref() {
        None | Some("") | Some("desc") => true,
        Some("asc") => false,
        Some(o) => return Err(AppError::BadRequest(format!("Unknown order {o:?}; use asc or desc"))),
    };
    let page = p.page.unwrap_or(1).max(1);
    let per_page = p.per_page.unwrap_or(25).clamp(1, 200);
    let search = p.q.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    Ok((
        ListQuery {
            search,
            status,
            project: exact(&p.project),
            scenario: exact(&p.scenario),
            environment: exact(&p.environment),
            sort,
            descending,
            offset: (page - 1) * per_page,
            limit: per_page,
        },
        page,
        per_page,
    ))
}

async fn list_reports(State(st): State<AppState>, Query(p): Query<ListParams>) -> AppResult<Json<Value>> {
    let (q, page, per_page) = list_query(&p)?;
    let (rows, total) = st.db.list_reports(&q).await?;
    let counts: serde_json::Map<String, Value> =
        st.db.count_by_status().await?.into_iter().map(|(s, n)| (s.to_lowercase(), json!(n))).collect();
    Ok(Json(json!({
        "items": rows.iter().map(report_json).collect::<Vec<_>>(),
        "total": total,
        "page": page,
        "per_page": per_page,
        "pages": (total + per_page - 1) / per_page,
        "counts": counts,
    })))
}

async fn get_report(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let r = row(&st, &id).await?;
    let mut v = report_json(&r);
    v["slo"] = slo_json(&effective_slo(&st, &r).await?);
    v["job"] = match st.db.job_for_report(&id).await? {
        Some(j) => job_json(&j),
        None => Value::Null,
    };
    Ok(Json(v))
}

#[derive(Deserialize)]
struct PatchBody {
    name: Option<String>,
    /// `Some(null)` clears the override; absent leaves it alone.
    #[serde(default, deserialize_with = "double_option")]
    slo: Option<Option<Value>>,
}

fn double_option<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<Value>>, D::Error> {
    Ok(Some(Option::<Value>::deserialize(d)?))
}

async fn patch_report(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<PatchBody>,
) -> AppResult<Json<Value>> {
    let r = row(&st, &id).await?;
    if let Some(name) = body.name {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::BadRequest("name must not be empty".into()));
        }
        st.db.rename_report(&id, name).await?;
    }
    match body.slo {
        Some(Some(v)) => {
            let cfg = overlay_slo(&v, default_slo(&st).await?).map_err(AppError::BadRequest)?;
            st.db.set_report_slo(&id, Some(&slo_json(&cfg).to_string())).await?;
        }
        Some(None) => {
            st.db.set_report_slo(&id, None).await?;
        }
        None => {}
    }
    let _ = r;
    get_report(State(st), Path(id)).await
}

pub(crate) async fn remove_report(st: &AppState, id: &str) -> AppResult<()> {
    if let Some(j) = st.db.job_for_report(id).await? {
        st.jobs.cancel(&j.id);
    }
    st.cache.invalidate(id);
    st.db.delete_report(id).await?;
    let (files, rid) = (st.files.clone(), id.to_string());
    tokio::task::spawn_blocking(move || files.remove_report(&rid))
        .await
        .map_err(|e| AppError::Internal(format!("removing files for report {id}: task failed: {e}")))?
        .map_err(|e| AppError::Internal(format!("removing files for report {id}: {e}")))
}

async fn delete_report(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<axum::http::StatusCode> {
    row(&st, &id).await?;
    remove_report(&st, &id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct FlushParams {
    keep_recent: Option<usize>,
    force: Option<bool>,
}

/// Deletes all but the `keep_recent` newest reports.
pub async fn flush_reports(st: &AppState, keep_recent: usize, force: bool) -> AppResult<usize> {
    let busy: i64 = st
        .db
        .count_by_status()
        .await?
        .iter()
        .filter(|(s, _)| s == "PENDING" || s == "PROCESSING")
        .map(|(_, n)| *n)
        .sum();
    if busy > 0 && !force {
        return Err(AppError::Conflict(format!(
            "Cannot flush while {busy} report(s) are still processing; wait for them to finish or pass force=true"
        )));
    }
    let ids = st.db.report_ids_newest_first().await?;
    let doomed: Vec<String> = ids.into_iter().skip(keep_recent).collect();
    for id in &doomed {
        remove_report(st, id).await?;
    }
    Ok(doomed.len())
}

async fn flush(State(st): State<AppState>, Query(p): Query<FlushParams>) -> AppResult<Json<Value>> {
    let keep = p.keep_recent.unwrap_or(0);
    let deleted = flush_reports(&st, keep, p.force.unwrap_or(false)).await?;
    Ok(Json(json!({"deleted": deleted, "keep_recent": keep})))
}

// ---- analysis & charts ---------------------------------------------------

#[derive(Deserialize)]
struct SloParams {
    p90_ms: Option<f64>,
    p99_ms: Option<f64>,
    error_rate_pct: Option<f64>,
    apdex_t: Option<f64>,
}

async fn analysis(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(p): Query<SloParams>,
) -> AppResult<Json<Value>> {
    let (r, loaded) = ready(&st, &id).await?;
    let mut cfg = effective_slo(&st, &r).await?;
    let ov = json!({"p90_ms": p.p90_ms, "p99_ms": p.p99_ms, "error_rate_pct": p.error_rate_pct, "apdex_t": p.apdex_t});
    let present: serde_json::Map<String, Value> = ov
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !present.is_empty() {
        cfg = overlay_slo(&Value::Object(present), cfg).map_err(AppError::BadRequest)?;
    }
    let a = loaded.analysis(&cfg);
    let mut v = serde_json::to_value(&*a)
        .map_err(|e| AppError::Internal(format!("serialising analysis for {id}: {e}")))?;
    v["meta"] = serde_json::to_value(&loaded.report.meta)
        .map_err(|e| AppError::Internal(format!("serialising meta for {id}: {e}")))?;
    Ok(Json(v))
}

async fn labels(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let (_, loaded) = ready(&st, &id).await?;
    let rep = &loaded.report;
    let items: Vec<Value> = rep
        .labels_by_count()
        .into_iter()
        .map(|i| json!({"label": rep.labels[i], "count": rep.per_label[i].count, "errors": rep.per_label[i].errors}))
        .collect();
    Ok(Json(
        json!({"labels": items, "start_ms": rep.totals.min_ts, "end_ms": rep.totals.min_ts + rep.span_ms()}),
    ))
}

async fn chart_catalog(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let (_, loaded) = ready(&st, &id).await?;
    Ok(Json(json!({"charts": charts::catalog(&loaded.report)})))
}

#[derive(Deserialize)]
struct ChartParams {
    from: Option<i64>,
    to: Option<i64>,
    #[serde(default)]
    label: Vec<String>,
    max_points: Option<usize>,
}

async fn chart(
    State(st): State<AppState>,
    Path((id, chart_id)): Path<(String, String)>,
    Query(p): Query<ChartParams>,
) -> AppResult<Response> {
    let (r, loaded) = ready(&st, &id).await?;
    let cfg = effective_slo(&st, &r).await?;
    let q = ChartQuery {
        from_ms: p.from,
        to_ms: p.to,
        labels: p.label,
        max_points: p.max_points.unwrap_or(1000).clamp(50, 20_000),
    };
    let built = tokio::task::spawn_blocking(move || {
        let a = loaded.analysis(&cfg);
        charts::build(&loaded.report, &a, &chart_id, &q)
    })
    .await
    .map_err(|e| AppError::Internal(format!("building chart for report {id}: task failed: {e}")))?;
    match built {
        Ok(c) => Ok(Json(c).into_response()),
        Err(e @ ChartError::UnknownChart(_)) => Err(AppError::NotFound(e.to_string())),
        Err(e @ ChartError::UnknownLabel(_)) => Err(AppError::BadRequest(e.to_string())),
    }
}

async fn rejected(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let (r, loaded) = ready(&st, &id).await?;
    let reasons: Vec<Value> =
        loaded.report.meta.reject_reasons.iter().map(|(k, n)| json!({"reason": k, "count": n})).collect();
    let path = st.files.quarantine(&id);
    let samples: Vec<Value> = if path.exists() {
        let shown = path.display().to_string();
        tokio::task::spawn_blocking(move || -> Result<Vec<Value>, String> {
            let f = std::fs::File::open(&path).map_err(|e| format!("opening {shown}: {e}"))?;
            let dec = zstd::stream::read::Decoder::new(f).map_err(|e| format!("decoding {shown}: {e}"))?;
            let mut out = Vec::new();
            for line in BufReader::new(dec).lines().take(MAX_REJECTED_SAMPLES) {
                let line = line.map_err(|e| format!("reading {shown}: {e}"))?;
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    out.push(v);
                }
            }
            Ok(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("reading rejected rows for {id}: task failed: {e}")))?
        .map_err(AppError::Internal)?
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "rejected_total": r.error_row_count,
        "reasons": reasons,
        "samples": samples,
        "samples_cap": MAX_REJECTED_SAMPLES,
    })))
}

// ---- run comparison ------------------------------------------------------

#[derive(Clone, Copy)]
enum Kind {
    /// Milliseconds; lower is better; changes under 5 ms are noise.
    Latency,
    /// Percent of requests; lower is better; compared in percentage points.
    ErrorRate,
    /// Requests per second; higher is better.
    Throughput,
}

/// `regressed`, `improved` or `same` for the change from `a` (baseline) to `b`.
fn judge(kind: Kind, a: f64, b: f64) -> &'static str {
    let pct = if a.abs() > f64::EPSILON { (b - a) / a * 100.0 } else { 0.0 };
    match kind {
        Kind::Latency if pct > 10.0 && b - a >= 5.0 => "regressed",
        Kind::Latency if pct < -10.0 && a - b >= 5.0 => "improved",
        Kind::ErrorRate if b - a >= 0.5 => "regressed",
        Kind::ErrorRate if a - b >= 0.5 => "improved",
        Kind::Throughput if pct < -10.0 => "regressed",
        Kind::Throughput if pct > 10.0 => "improved",
        _ => "same",
    }
}

fn delta_pct(a: f64, b: f64) -> Value {
    if a.abs() > f64::EPSILON {
        json!(((b - a) / a * 1000.0).round() / 10.0)
    } else {
        Value::Null
    }
}

fn metric(key: &str, label: &str, unit: &str, kind: Kind, a: f64, b: f64) -> Value {
    json!({"key": key, "label": label, "unit": unit, "a": a, "b": b, "delta_pct": delta_pct(a, b), "status": judge(kind, a, b)})
}

#[derive(Deserialize)]
struct CompareParams {
    a: String,
    b: String,
}

/// `a` is the baseline, `b` the candidate run.
async fn compare(State(st): State<AppState>, Query(p): Query<CompareParams>) -> AppResult<Json<Value>> {
    if p.a == p.b {
        return Err(AppError::BadRequest("Pick two different reports to compare".into()));
    }
    let (ra, la) = ready(&st, &p.a).await?;
    let (rb, lb) = ready(&st, &p.b).await?;
    let (aa, ab) =
        (la.analysis(&effective_slo(&st, &ra).await?), lb.analysis(&effective_slo(&st, &rb).await?));
    let (oa, ob) = (&aa.overall, &ab.overall);
    let overall: Vec<Value> = vec![
        metric("p50", "p50", "ms", Kind::Latency, oa.p50, ob.p50),
        metric("p90", "p90", "ms", Kind::Latency, oa.p90, ob.p90),
        metric("p95", "p95", "ms", Kind::Latency, oa.p95, ob.p95),
        metric("p99", "p99", "ms", Kind::Latency, oa.p99, ob.p99),
        metric("mean", "Mean", "ms", Kind::Latency, oa.mean, ob.mean),
        metric("error_rate", "Error rate", "%", Kind::ErrorRate, oa.error_rate_pct, ob.error_rate_pct),
        metric("throughput", "Throughput", "req/s", Kind::Throughput, oa.throughput_rps, ob.throughput_rps),
    ];
    let mut labels: Vec<Value> = Vec::new();
    let mut only_a: Vec<&str> = Vec::new();
    for x in &aa.labels {
        match ab.labels.iter().find(|y| y.label == x.label) {
            Some(y) => {
                let p99 = metric("p99", "p99", "ms", Kind::Latency, x.p99, y.p99);
                let p90 = metric("p90", "p90", "ms", Kind::Latency, x.p90, y.p90);
                let err = metric(
                    "error_rate",
                    "Error rate",
                    "%",
                    Kind::ErrorRate,
                    x.error_rate * 100.0,
                    y.error_rate * 100.0,
                );
                let status = [&p99, &p90, &err].iter().map(|m| m["status"].as_str().unwrap_or("same")).fold(
                    "same",
                    |acc, s| match (acc, s) {
                        ("regressed", _) | (_, "regressed") => "regressed",
                        ("improved", _) | (_, "improved") => "improved",
                        _ => "same",
                    },
                );
                labels.push(json!({"label": x.label, "count_a": x.count, "count_b": y.count, "p90": p90, "p99": p99, "error_rate": err, "status": status}));
            }
            None => only_a.push(&x.label),
        }
    }
    let only_b: Vec<&str> = ab
        .labels
        .iter()
        .filter(|y| !aa.labels.iter().any(|x| x.label == y.label))
        .map(|y| y.label.as_str())
        .collect();
    let rank = |v: &Value| match v["status"].as_str() {
        Some("regressed") => 0,
        Some("improved") => 2,
        _ => 1,
    };
    labels.sort_by(|x, y| {
        rank(x).cmp(&rank(y)).then_with(|| {
            let d = |v: &Value| v["p99"]["delta_pct"].as_f64().unwrap_or(0.0);
            d(y).partial_cmp(&d(x)).unwrap_or(std::cmp::Ordering::Equal)
        })
    });
    let regressions = overall.iter().filter(|m| m["status"] == "regressed").count();
    let improvements = overall.iter().filter(|m| m["status"] == "improved").count();
    Ok(Json(json!({
        "a": {"report": report_json(&ra), "verdict": aa.verdict, "slo_pass": aa.slo_pass},
        "b": {"report": report_json(&rb), "verdict": ab.verdict, "slo_pass": ab.slo_pass},
        "overall": overall,
        "labels": labels,
        "only_a": only_a,
        "only_b": only_b,
        "summary": {
            "regressions": regressions,
            "improvements": improvements,
            "label_regressions": labels.iter().filter(|l| l["status"] == "regressed").count(),
            "label_improvements": labels.iter().filter(|l| l["status"] == "improved").count(),
        },
    })))
}

// ---- jobs ----------------------------------------------------------------

pub fn job_json(j: &JobRow) -> Value {
    json!({
        "id": j.id,
        "report_id": j.report_id,
        "status": j.status.to_lowercase(),
        "progress_pct": j.progress_pct,
        "phase": j.phase,
        "message": j.message,
        "started_at": iso_opt(&j.started_at),
        "ended_at": iso_opt(&j.ended_at),
        "error_text": j.error_text,
    })
}

async fn get_job(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    let j = st.db.job(&id).await?.ok_or_else(|| AppError::NotFound(format!("Job {id:?} not found")))?;
    Ok(Json(job_json(&j)))
}

async fn cancel_job(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    st.db.job(&id).await?.ok_or_else(|| AppError::NotFound(format!("Job {id:?} not found")))?;
    Ok(Json(json!({"cancelled": st.jobs.cancel(&id)})))
}

fn sse_event(s: &Snapshot) -> Result<Event, Infallible> {
    Ok(Event::default().data(serde_json::to_string(s).expect("snapshot serialises")))
}

fn snapshot_of(j: &JobRow) -> Snapshot {
    Snapshot { pct: j.progress_pct, phase: j.phase.clone(), message: j.message.clone() }
}

async fn job_events(
    State(st): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let j = st.db.job(&id).await?.ok_or_else(|| AppError::NotFound(format!("Job {id:?} not found")))?;
    let live = st.jobs.get(&id).map(|h| h.tx.subscribe());
    let events: std::pin::Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>> = match live {
        Some(rx) => Box::pin(stream::unfold((rx, true, false), |(mut rx, first, done)| async move {
            if done {
                return None;
            }
            if !first && rx.changed().await.is_err() {
                return None;
            }
            let snap = rx.borrow_and_update().clone();
            let terminal = snap.is_terminal();
            Some((sse_event(&snap), (rx, false, terminal)))
        })),
        None => Box::pin(stream::once(async move { sse_event(&snapshot_of(&j)) })),
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

// ---- settings ------------------------------------------------------------

async fn get_settings(State(st): State<AppState>) -> AppResult<Json<Value>> {
    let mut providers = serde_json::Map::new();
    for p in ai::PROVIDERS {
        providers.insert(p.to_string(), json!(st.db.setting(&format!("{p}_key")).await?.is_some()));
    }
    Ok(Json(json!({
        "ai_providers": providers,
        "slo_defaults": slo_json(&default_slo(&st).await?),
        "max_upload_bytes": st.settings.max_upload_bytes,
        "version": env!("CARGO_PKG_VERSION"),
    })))
}

#[derive(Deserialize)]
struct AiKeyForm {
    provider: String,
    #[serde(default)]
    api_key: String,
}

fn frag(color: &str, weight: &str, text: &str) -> Html<String> {
    Html(format!("<div style=\"color:{color}{weight}\">{text}</div>"))
}

async fn save_ai_key(State(st): State<AppState>, Form(f): Form<AiKeyForm>) -> AppResult<Html<String>> {
    if !ai::PROVIDERS.contains(&f.provider.as_str()) {
        return Ok(frag("#E53E3E", "", "Invalid provider."));
    }
    if f.api_key.trim().is_empty() {
        return Ok(frag("#E53E3E", "", "API key cannot be empty."));
    }
    let enc = encrypt_key(f.api_key.trim(), &st.settings.secret);
    st.db.set_setting(&format!("{}_key", f.provider), &enc).await?;
    let mut name = f.provider.clone();
    name[..1].make_ascii_uppercase();
    Ok(frag("#38A169", ";font-weight:500", &format!("✓ {name} key saved successfully.")))
}

fn d_p90() -> f64 {
    1000.0
}
fn d_p99() -> f64 {
    3000.0
}
fn d_err() -> f64 {
    1.0
}
fn d_apdex() -> f64 {
    0.5
}

#[derive(Deserialize)]
struct SloForm {
    #[serde(default = "d_p90")]
    p90_ms: f64,
    #[serde(default = "d_p99")]
    p99_ms: f64,
    #[serde(default = "d_err")]
    error_rate_pct: f64,
    #[serde(default = "d_apdex")]
    apdex_t: f64,
}

async fn save_slo(State(st): State<AppState>, Form(f): Form<SloForm>) -> AppResult<Html<String>> {
    let v = json!({"p90_ms": f.p90_ms, "p99_ms": f.p99_ms, "error_rate_pct": f.error_rate_pct, "apdex_t": f.apdex_t});
    match overlay_slo(&v, SloConfig::default()) {
        Ok(c) => {
            st.db.set_setting("slo_defaults", &slo_json(&c).to_string()).await?;
            Ok(frag("#38A169", ";font-weight:500", "✓ SLO defaults saved."))
        }
        Err(e) => Ok(frag("#E53E3E", "", &e)),
    }
}

// ---- AI ------------------------------------------------------------------

async fn generate_ai(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match generate_ai_inner(&st, &id).await {
        Ok(html) => Html(html).into_response(),
        Err((status, html)) => (status, Html(html)).into_response(),
    }
}

async fn generate_ai_inner(st: &AppState, id: &str) -> Result<String, (axum::http::StatusCode, String)> {
    use axum::http::StatusCode as S;
    let err = |code: S, msg: &str| (code, format!("<div style=\"color:#E53E3E\">{msg}</div>"));
    let internal = |e: AppError| {
        tracing::error!(report_id = id, error = %e, "AI insights failed");
        err(S::OK, "AI analysis failed. Check API key in <a href=\"/settings\">Settings</a>.")
    };
    let Some(r) = st.db.report(id).await.map_err(internal)? else {
        return Err(err(S::NOT_FOUND, "Report not found."));
    };
    if let Some(existing) =
        st.db.insights(id).await.map_err(internal)?.into_iter().find(|i| i.kind == "ai_narrative")
    {
        return Ok(ai::insights_fragment(&existing.message));
    }
    let Some((provider, key)) = ai::configured_provider(st).await.map_err(internal)? else {
        return Err(err(
            S::OK,
            "No AI provider configured. Go to <a href=\"/settings\">Settings</a> to add an API key.",
        ));
    };
    let (_, loaded) = match ready(st, id).await {
        Ok(v) => v,
        Err(_) => return Err(err(S::OK, "Report data not found. Re-upload the file to regenerate.")),
    };
    let cfg = effective_slo(st, &r).await.map_err(internal)?;
    let a = loaded.analysis(&cfg);
    let prompt = ai::build_prompt(&loaded.report, &a);
    let narrative = match ai::complete(&st.http, provider, &key, ai::SYSTEM_PROMPT, &prompt).await {
        Ok(n) => n,
        Err(AppError::Internal(m)) if m.contains("timed out") => {
            return Err(err(S::OK, "AI analysis timed out (90s). Try again."))
        }
        Err(e) => return Err(internal(e)),
    };
    st.db.add_insight(id, "ai_narrative", "INFO", &narrative).await.map_err(internal)?;
    st.db.set_has_ai(id, true).await.map_err(internal)?;
    Ok(ai::insights_fragment(&narrative))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judge_applies_noise_floors_and_directions() {
        assert_eq!(judge(Kind::Latency, 100.0, 125.0), "regressed");
        assert_eq!(judge(Kind::Latency, 100.0, 105.0), "same", "under 10%");
        assert_eq!(judge(Kind::Latency, 2.0, 4.0), "same", "under the 5 ms floor");
        assert_eq!(judge(Kind::Latency, 100.0, 70.0), "improved");
        assert_eq!(judge(Kind::ErrorRate, 0.1, 0.8), "regressed");
        assert_eq!(judge(Kind::ErrorRate, 2.0, 0.5), "improved");
        assert_eq!(judge(Kind::Throughput, 100.0, 80.0), "regressed");
        assert_eq!(judge(Kind::Throughput, 100.0, 130.0), "improved");
        assert_eq!(judge(Kind::Latency, 0.0, 50.0), "same", "no baseline to compare against");
    }

    #[test]
    fn overlay_validates_and_merges() {
        let base = SloConfig::default();
        let c = overlay_slo(&json!({"p99_ms": 500}), base).unwrap();
        assert_eq!((c.p99_ms, c.p90_ms), (500.0, 1000.0));
        assert!(overlay_slo(&json!({"p90_ms": -1}), base).unwrap_err().contains("p90_ms"));
        assert!(overlay_slo(&json!({"error_rate_pct": 101}), base).is_err());
        assert!(overlay_slo(&json!({"apdex_t": "x"}), base).unwrap_err().contains("must be a number"));
        assert!(overlay_slo(&json!([1]), base).is_err());
    }
}
