//! Server-rendered pages (minijinja), embedded static assets and the HTMX partials.

use crate::ai;
use crate::api::{self, ListParams};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use axum_extra::extract::Query;
use minijinja::Environment;
use reveal_engine::model::FormatKind;
use reveal_engine::run::RunMetadata;
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Embed)]
#[folder = "assets/templates/"]
struct Templates;

#[derive(Embed)]
#[folder = "assets/static/"]
struct Static;

const FORMATS: [FormatKind; 9] = [
    FormatKind::JmeterCsv,
    FormatKind::JmeterXml,
    FormatKind::K6Json,
    FormatKind::K6Csv,
    FormatKind::LocustRequests,
    FormatKind::LocustStatsHistory,
    FormatKind::GatlingLog,
    FormatKind::GenericCsv,
    FormatKind::PerfsageIngest,
];

fn thousands(v: i64) -> String {
    let digits = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn bytes_h(v: f64) -> String {
    crate::jobs::human_bytes(v.max(0.0) as u64)
}

fn duration_h(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    match (s / 3600, (s % 3600) / 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, _) => format!("{h}h {m:02}m"),
    }
}

fn datetime_h(iso: String) -> String {
    iso.get(..16).map_or(iso.clone(), |s| s.replace('T', " "))
}

fn env() -> &'static Environment<'static> {
    static ENV: OnceLock<Environment<'static>> = OnceLock::new();
    ENV.get_or_init(|| {
        let mut e = Environment::new();
        for name in Templates::iter() {
            let file = Templates::get(&name).unwrap_or_else(|| panic!("embedded template {name} vanished"));
            let src = String::from_utf8(file.data.into_owned())
                .unwrap_or_else(|e| panic!("template {name} is not UTF-8: {e}"));
            e.add_template_owned(name.to_string(), src)
                .unwrap_or_else(|err| panic!("template {name} failed to compile: {err:#}"));
        }
        e.add_filter("thousands", thousands);
        e.add_filter("bytes_h", bytes_h);
        e.add_filter("duration_h", duration_h);
        e.add_filter("datetime_h", datetime_h);
        e
    })
}

/// Renders `template` with `ctx` (a JSON object); `version` is always available.
pub fn render(template: &str, mut ctx: Value) -> AppResult<String> {
    if let Some(o) = ctx.as_object_mut() {
        o.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    }
    let t = env()
        .get_template(template)
        .map_err(|e| AppError::Internal(format!("loading template {template}: {e:#}")))?;
    t.render(minijinja::Value::from(minijinja::value::Serde(&ctx)))
        .map_err(|e| AppError::Internal(format!("rendering template {template}: {e:#}")))
}

/// An embedded static asset as text (used to inline scripts into exports).
pub fn static_text(path: &str) -> AppResult<String> {
    let file =
        Static::get(path).ok_or_else(|| AppError::Internal(format!("embedded asset {path} is missing")))?;
    String::from_utf8(file.data.into_owned())
        .map_err(|e| AppError::Internal(format!("embedded asset {path} is not UTF-8: {e}")))
}

/// An embedded static asset as bytes.
pub fn static_bytes(path: &str) -> AppResult<Vec<u8>> {
    Static::get(path)
        .map(|f| f.data.into_owned())
        .ok_or_else(|| AppError::Internal(format!("embedded asset {path} is missing")))
}

fn page(template: &str, ctx: Value) -> AppResult<Html<String>> {
    render(template, ctx).map(Html)
}

/// `saved` is what is stored; `form` is what the edit form shows.
fn run_view(m: &RunMetadata) -> AppResult<Value> {
    let saved =
        serde_json::to_value(m).map_err(|e| AppError::Internal(format!("serialising run metadata: {e}")))?;
    let mut form = saved.clone();
    form["tags"] = json!(if m.tags.is_empty() { String::new() } else { saved["tags"].to_string() });
    Ok(json!({"saved": saved, "form": form}))
}

/// The run metadata panel after an edit: the stored values, or the rejected submission.
pub fn run_meta_fragment(
    report_id: &str,
    stored: &RunMetadata,
    rejected: Option<(&HashMap<String, String>, &str)>,
) -> AppResult<Html<String>> {
    let mut view = run_view(stored)?;
    let mut error = None;
    if let Some((submitted, reason)) = rejected {
        for (k, v) in submitted {
            view["form"][k] = json!(v);
        }
        error = Some(reason);
    }
    page(
        "partials/run_meta.html",
        json!({
            "report_id": report_id,
            "saved": view["saved"],
            "form": view["form"],
            "error": error,
            "message": error.is_none().then_some("Saved run details."),
        }),
    )
}

/// The progress card (live via SSE) for a job.
pub fn progress_fragment(job_id: &str, report_id: &str) -> AppResult<Html<String>> {
    page("partials/progress.html", json!({"job_id": job_id, "report_id": report_id}))
}

fn formats_json() -> Value {
    json!(FORMATS
        .iter()
        .map(|f| json!({"id": f.as_str(), "label": f.display(), "tool": f.tool().display()}))
        .collect::<Vec<_>>())
}

fn is_htmx(h: &HeaderMap) -> bool {
    h.contains_key("hx-request")
}

fn not_found_page(what: &str) -> Response {
    match render("error.html", json!({"title": "Not found", "message": what, "active": ""})) {
        Ok(html) => (StatusCode::NOT_FOUND, Html(html)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn dashboard(State(st): State<AppState>) -> AppResult<Html<String>> {
    let counts = st.db.count_by_status().await?;
    let n = |s: &str| counts.iter().find(|(k, _)| k == s).map_or(0, |(_, v)| *v);
    let total: i64 = counts.iter().map(|(_, v)| *v).sum();
    let q = ListParams { page: Some(1), per_page: Some(5), ..ListParams::default() };
    let (lq, _, _) = api::list_query(&q)?;
    let (recent, _) = st.db.list_reports(&lq).await?;
    page(
        "index.html",
        json!({
            "active": "dashboard",
            "can_logout": st.settings.admin_password.is_some(),
            "total": total,
            "ready": n("READY"),
            "processing": n("PROCESSING") + n("PENDING"),
            "failed": n("FAILED"),
            "recent": recent.iter().map(api::report_list_json).collect::<Vec<_>>(),
            "formats": formats_json(),
            "max_upload_bytes": st.settings.max_upload_bytes,
        }),
    )
}

async fn reports_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(p): Query<ListParams>,
) -> AppResult<Html<String>> {
    let (lq, page_no, per_page) = api::list_query(&p)?;
    let (rows, total) = st.db.list_reports(&lq).await?;
    let counts: serde_json::Map<String, Value> =
        st.db.count_by_status().await?.into_iter().map(|(s, n)| (s.to_lowercase(), json!(n))).collect();
    let items: Vec<Value> = rows.iter().map(api::report_list_json).collect();
    let any_active = rows.iter().any(|r| matches!(r.status.as_str(), "PENDING" | "PROCESSING"));
    let filters = [
        ("q", p.q.clone().unwrap_or_default()),
        ("status", p.status.clone().unwrap_or_default()),
        ("project", p.project.clone().unwrap_or_default()),
        ("scenario", p.scenario.clone().unwrap_or_default()),
        ("environment", p.environment.clone().unwrap_or_default()),
    ];
    let filter_qs = serde_urlencoded::to_string(&filters)
        .map_err(|e| AppError::Internal(format!("encoding report filters {filters:?}: {e}")))?;
    let mut ctx = json!({
        "active": "reports",
        "can_logout": st.settings.admin_password.is_some(),
        "items": items,
        "total": total,
        "page": page_no,
        "per_page": per_page,
        "pages": ((total + per_page - 1) / per_page).max(1),
        "filter_qs": filter_qs,
        "sort": p.sort.clone().unwrap_or_else(|| "created_at".into()),
        "order": p.order.clone().unwrap_or_else(|| "desc".into()),
        "counts": counts,
        "any_active": any_active,
    });
    for (key, value) in filters {
        ctx[key] = json!(value);
    }
    let tpl = if is_htmx(&headers) { "partials/reports_table.html" } else { "reports.html" };
    page(tpl, ctx)
}

async fn report_page(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match report_ctx(&st, &id).await {
        Ok(Some(ctx)) => match page("report.html", ctx) {
            Ok(h) => h.into_response(),
            Err(e) => e.into_response(),
        },
        Ok(None) => not_found_page(&format!("No report with id {id}.")),
        Err(e) => e.into_response(),
    }
}

async fn report_ctx(st: &AppState, id: &str) -> AppResult<Option<Value>> {
    let Some(r) = st.db.report(id).await? else { return Ok(None) };
    let job = st.db.job_for_report(id).await?;
    let ai_key = ai::configured_provider(st).await.map(|p| p.is_some()).unwrap_or(false);
    Ok(Some(json!({
        "active": "reports",
        "can_logout": st.settings.admin_password.is_some(),
        "report": api::report_json(&r),
        "run": run_view(&r.run_metadata()?)?,
        "ready": r.status == "READY",
        "job": job.as_ref().map(api::job_json),
        "ai_key_configured": ai_key,
    })))
}

#[derive(Deserialize)]
struct CompareParams {
    a: Option<String>,
    b: Option<String>,
}

/// The baseline card of a report page (HTMX).
async fn baseline_panel(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Html<String>> {
    let mut ctx = crate::baseline::baseline_json(&st, &id).await?;
    ctx["report_id"] = json!(id);
    page("partials/baseline.html", ctx)
}

async fn compare_page(State(st): State<AppState>, Query(p): Query<CompareParams>) -> AppResult<Html<String>> {
    let (lq, _, _) = api::list_query(&ListParams {
        status: Some("ready".into()),
        page: Some(1),
        per_page: Some(200),
        ..ListParams::default()
    })?;
    let (rows, _) = st.db.list_reports(&lq).await?;
    let b = p.b.unwrap_or_default();
    let mut a = p.a.unwrap_or_default();
    // With only a candidate, the baseline is preselected as A.
    if a.is_empty() && !b.is_empty() {
        if let Some(r) = st.db.report(&b).await?.filter(|r| r.status == "READY") {
            if let Ok((base, _)) = crate::baseline::find(&st, &r).await? {
                a = base.id;
            }
        }
    }
    page(
        "compare.html",
        json!({
            "active": "compare",
            "can_logout": st.settings.admin_password.is_some(),
            "reports": rows.iter().map(api::report_list_json).collect::<Vec<_>>(),
            "a": a,
            "b": b,
        }),
    )
}

#[derive(Serialize)]
struct ProviderView {
    id: &'static str,
    label: &'static str,
    configured: bool,
}

async fn settings_page(State(st): State<AppState>) -> AppResult<Html<String>> {
    let mut providers = Vec::new();
    for (id, label) in
        [("openai", "OpenAI (GPT-4o)"), ("anthropic", "Anthropic (Claude)"), ("gemini", "Google Gemini")]
    {
        providers.push(ProviderView {
            id,
            label,
            configured: st.db.setting(&format!("{id}_key")).await?.is_some(),
        });
    }
    let slo = api::default_slo(&st).await?;
    page(
        "settings.html",
        json!({
            "active": "settings",
            "can_logout": st.settings.admin_password.is_some(),
            "providers": providers,
            "slo": {"p90_ms": slo.p90_ms, "p99_ms": slo.p99_ms, "error_rate_pct": slo.error_rate_pct, "apdex_t": slo.apdex_t},
            "max_upload_bytes": st.settings.max_upload_bytes,
            "data_dir": st.settings.data_dir.display().to_string(),
        }),
    )
}

async fn static_file(Path(path): Path<String>, headers: HeaderMap) -> Response {
    let Some(file) = Static::get(&path) else {
        return (StatusCode::NOT_FOUND, format!("static file {path:?} not found")).into_response();
    };
    let hash = file.metadata.sha256_hash();
    let etag = format!("\"{}\"", hash.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>());
    if headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) == Some(etag.as_str()) {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, file.metadata.mimetype().to_string()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, "public, max-age=3600, must-revalidate".to_string()),
        ],
        file.data.into_owned(),
    )
        .into_response()
}

/// Fallback: HTML for browsers, JSON for API clients.
pub async fn fallback(uri: Uri) -> Response {
    if uri.path().starts_with("/api/") {
        return AppError::NotFound(format!("No such API route: {}", uri.path())).into_response();
    }
    not_found_page(&format!("The page {} does not exist.", uri.path()))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(dashboard))
        .route("/reports", get(reports_page))
        .route("/reports/{id}", get(report_page))
        .route("/reports/{id}/baseline", get(baseline_panel))
        .merge(crate::shares::web_router())
        .route("/compare", get(compare_page))
        .route("/settings", get(settings_page))
        .route("/static/{*path}", get(static_file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_format_numbers_sizes_and_durations() {
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(-999), "-999");
        assert_eq!(thousands(1000), "1,000");
        assert_eq!(bytes_h(1536.0), "1.5 KB");
        assert_eq!(duration_h(42.0), "42s");
        assert_eq!(duration_h(125.0), "2m 05s");
        assert_eq!(duration_h(7500.0), "2h 05m");
        assert_eq!(datetime_h("2026-05-26T16:42:49.8Z".into()), "2026-05-26 16:42");
    }

    #[test]
    fn every_template_compiles() {
        let _ = env();
    }
}
