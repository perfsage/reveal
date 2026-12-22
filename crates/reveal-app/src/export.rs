//! Self-contained HTML reports and PDFs (printed by headless Chrome / Chromium).
//!
//! Exports are cached under `exports/`. A sidecar `.key` file records what an export was built
//! from (name, effective SLO, engine version), so edits regenerate it automatically.

use crate::api::{self, ready};
use crate::cache::Loaded;
use crate::db::ReportRow;
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::web;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, Response};
use axum::routing::get;
use axum::Router;
use axum_extra::extract::Query;
use base64::Engine as _;
use reveal_engine::analysis::SloConfig;
use reveal_engine::charts::{self, ChartQuery, Status};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

const SECTIONS: [(&str, &str); 7] = [
    ("response", "Response time"),
    ("load", "Throughput & load"),
    ("errors", "Errors"),
    ("distribution", "Distribution & tails"),
    ("saturation", "Saturation & correlation"),
    ("breakdown", "Latency breakdown"),
    ("slo", "SLO & quality"),
];

const PDF_TIMEOUT: Duration = Duration::from_secs(180);
const EXPORT_MAX_POINTS: usize = 1500;

pub fn router() -> Router<AppState> {
    Router::new().route("/exports/{id}/html", get(html)).route("/exports/{id}/pdf", get(pdf))
}

#[derive(Deserialize)]
struct ExportParams {
    force: Option<String>,
}

impl ExportParams {
    fn force(&self) -> bool {
        matches!(self.force.as_deref(), Some("1" | "true" | "yes"))
    }
}

/// Where Chrome, Chromium or (on Windows) Edge may be installed, most preferred first.
fn chrome_candidates(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    const FIXED: [&str; 6] = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ];
    const WINDOWS_ROOTS: [&str; 3] = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"];
    let mut out: Vec<PathBuf> = FIXED.iter().map(PathBuf::from).collect();
    let roots: Vec<PathBuf> = WINDOWS_ROOTS.iter().filter_map(|k| var(k)).map(PathBuf::from).collect();
    for (vendor, product, exe) in [("Google", "Chrome", "chrome.exe"), ("Microsoft", "Edge", "msedge.exe")] {
        out.extend(roots.iter().map(|r| r.join(vendor).join(product).join("Application").join(exe)));
    }
    if let Some(path) = var("PATH") {
        for name in ["google-chrome", "chromium", "chromium-browser", "chrome", "chrome.exe", "msedge.exe"] {
            out.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
        }
    }
    out
}

/// Chrome/Chromium: `configured` if given (it must exist), else `CHROME_BIN`-style discovery.
pub fn find_chrome(configured: Option<&FsPath>) -> Option<PathBuf> {
    if let Some(p) = configured {
        return p.is_file().then(|| p.to_path_buf());
    }
    chrome_candidates(|k| std::env::var_os(k)).into_iter().find(|p| p.is_file())
}

fn export_key(r: &ReportRow, cfg: &SloConfig) -> String {
    let mut h = Sha256::new();
    for part in [
        r.name.as_str(),
        &serde_json::to_string(cfg).unwrap_or_default(),
        r.engine_version.as_deref().unwrap_or(""),
        env!("CARGO_PKG_VERSION"),
    ] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    format!("{:x}", h.finalize())
}

fn is_fresh(file: &FsPath, key_file: &FsPath, key: &str) -> bool {
    file.is_file() && std::fs::read_to_string(key_file).map(|k| k == key).unwrap_or(false)
}

fn write_export(file: &FsPath, key_file: &FsPath, key: &str, bytes: &[u8]) -> AppResult<()> {
    let io = |what: &str, p: &FsPath, e: std::io::Error| {
        AppError::Internal(format!("{what} {}: {e}", p.display()))
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io("creating export directory", dir, e))?;
    }
    let tmp = file.with_extension("part");
    std::fs::write(&tmp, bytes).map_err(|e| io("writing export", &tmp, e))?;
    std::fs::rename(&tmp, file).map_err(|e| io("moving export into place", file, e))?;
    std::fs::write(key_file, key).map_err(|e| io("writing export key", key_file, e))
}

fn attachment(name: &str, ext: &str, mime: &'static str, bytes: Vec<u8>) -> AppResult<Response<Body>> {
    let safe: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{safe}_report.{ext}\""))
        .map_err(|e| AppError::Internal(format!("building Content-Disposition for {name:?}: {e}")))?;
    let mut res = Response::new(Body::from(bytes));
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    res.headers_mut().insert(header::CONTENT_DISPOSITION, disposition);
    Ok(res)
}

/// Makes sure the cached HTML export is current and returns its path.
async fn ensure_html(st: &AppState, id: &str, force: bool) -> AppResult<(ReportRow, PathBuf)> {
    let (r, loaded) = ready(st, id).await?;
    let cfg = api::effective_slo(st, &r).await?;
    let key = export_key(&r, &cfg);
    let file = st.files.export(id, "html");
    let key_file = st.files.export(id, "html.key");
    if force || !is_fresh(&file, &key_file, &key) {
        let row = r.clone();
        let html =
            tokio::task::spawn_blocking(move || render_html(&row, &loaded, &cfg)).await.map_err(|e| {
                AppError::Internal(format!("rendering export for report {id}: task failed: {e}"))
            })??;
        write_export(&file, &key_file, &key, html.as_bytes())?;
    }
    Ok((r, file))
}

/// The current self-contained HTML export of a ready report.
pub(crate) async fn html_bytes(st: &AppState, id: &str) -> AppResult<(ReportRow, Vec<u8>)> {
    let (r, file) = ensure_html(st, id, false).await?;
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|e| AppError::Internal(format!("reading export {}: {e}", file.display())))?;
    Ok((r, bytes))
}

async fn html(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(p): Query<ExportParams>,
) -> AppResult<Response<Body>> {
    if p.force() {
        ensure_html(&st, &id, true).await?;
    }
    let (r, bytes) = html_bytes(&st, &id).await?;
    attachment(&r.name, "html", "text/html; charset=utf-8", bytes)
}

fn pdf_slots() -> &'static Arc<Semaphore> {
    static SLOTS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(1)))
}

async fn pdf(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Query(p): Query<ExportParams>,
) -> AppResult<Response<Body>> {
    let configured = st.settings.chrome_bin.clone();
    let chrome = find_chrome(configured.as_deref()).ok_or_else(|| {
        AppError::Unavailable(match &configured {
            Some(p) => format!(
                "PDF export needs Chrome or Chromium, but CHROME_BIN points to {}, which does not exist",
                p.display()
            ),
            None => "PDF export needs Chrome or Chromium, and none was found; install one or set CHROME_BIN"
                .into(),
        })
    })?;
    // One browser at a time: Chrome is heavy and exports are rare.
    let _slot = pdf_slots()
        .acquire()
        .await
        .map_err(|e| AppError::Internal(format!("waiting for a PDF export slot: {e}")))?;

    let force = p.force();
    let (r, html_file) = ensure_html(&st, &id, force).await?;
    let cfg = api::effective_slo(&st, &r).await?;
    let key = export_key(&r, &cfg);
    let file = st.files.export(&id, "pdf");
    let key_file = st.files.export(&id, "pdf.key");
    if force || !is_fresh(&file, &key_file, &key) {
        let bytes = print_pdf(&chrome, &html_file).await?;
        write_export(&file, &key_file, &key, &bytes)?;
    }
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|e| AppError::Internal(format!("reading export {}: {e}", file.display())))?;
    attachment(&r.name, "pdf", "application/pdf", bytes)
}

async fn print_pdf(chrome: &FsPath, html_file: &FsPath) -> AppResult<Vec<u8>> {
    let work =
        tempfile::tempdir().map_err(|e| AppError::Internal(format!("creating Chrome scratch dir: {e}")))?;
    let out = work.path().join("report.pdf");
    let abs = std::fs::canonicalize(html_file)
        .map_err(|e| AppError::Internal(format!("resolving export path {}: {e}", html_file.display())))?;
    let child = tokio::process::Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-sandbox",
            "--no-first-run",
            "--hide-scrollbars",
            "--no-pdf-header-footer",
            "--virtual-time-budget=20000",
            "--window-size=1100,1400",
        ])
        .arg(format!("--user-data-dir={}", work.path().join("profile").display()))
        .arg(format!("--print-to-pdf={}", out.display()))
        .arg(format!("file://{}", abs.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| AppError::Internal(format!("starting {}: {e}", chrome.display())))?;
    let output = tokio::time::timeout(PDF_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| {
            AppError::Internal(format!("{} did not finish printing within {PDF_TIMEOUT:?}", chrome.display()))
        })?
        .map_err(|e| AppError::Internal(format!("waiting for {}: {e}", chrome.display())))?;
    let bytes = std::fs::read(&out).map_err(|e| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .lines()
            .rev()
            .take(5)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        AppError::Internal(format!(
            "{} exited with {} without writing {} ({e}); stderr: {tail}",
            chrome.display(),
            output.status,
            out.display()
        ))
    })?;
    if !bytes.starts_with(b"%PDF-") {
        return Err(AppError::Internal(format!(
            "{} produced {} bytes that are not a PDF",
            chrome.display(),
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// `</script` must not appear inside an inline script.
fn script_safe(js: String) -> String {
    js.replace("</script", "<\\/script")
}

fn render_html(r: &ReportRow, loaded: &Loaded, cfg: &SloConfig) -> AppResult<String> {
    let analysis = loaded.analysis(cfg);
    let query = ChartQuery { max_points: EXPORT_MAX_POINTS, ..ChartQuery::default() };
    let mut by_section: Vec<(&str, &str, Vec<Value>)> =
        SECTIONS.iter().map(|(id, title)| (*id, *title, Vec::new())).collect();
    let mut unavailable: Vec<Value> = Vec::new();
    let mut chart_data: Vec<Value> = Vec::new();

    for entry in charts::catalog(&loaded.report) {
        if !entry.available {
            unavailable.push(json!({"title": entry.title, "reason": entry.reason}));
            continue;
        }
        let chart = charts::build(&loaded.report, &analysis, entry.id, &query).map_err(|e| {
            AppError::Internal(format!("building chart {} for export of {}: {e}", entry.id, r.id))
        })?;
        if chart.status != Status::Ok {
            unavailable.push(json!({"title": entry.title, "reason": chart.note.unwrap_or_else(|| "No data for this chart.".into())}));
            continue;
        }
        let Some((_, _, list)) = by_section.iter_mut().find(|(id, _, _)| *id == entry.section) else {
            return Err(AppError::Internal(format!(
                "chart {} has unknown section {:?}",
                entry.id, entry.section
            )));
        };
        list.push(json!({
            "id": entry.id, "title": entry.title, "blurb": entry.blurb,
            "kind": chart.kind, "height": chart.height, "note": chart.note, "table": chart.table,
        }));
        if chart.kind == "echarts" {
            chart_data.push(json!({"id": entry.id, "option": chart.option}));
        }
    }

    let sections: Vec<Value> = by_section
        .into_iter()
        .filter(|(_, _, list)| !list.is_empty())
        .map(|(id, title, charts)| json!({"id": id, "title": title, "charts": charts}))
        .collect();

    let total: u64 = analysis.slo.iter().map(|s| s.samples).sum();
    let apdex = (total > 0)
        .then(|| analysis.slo.iter().map(|s| s.apdex_score * s.samples as f64).sum::<f64>() / total as f64);
    let mut recs = serde_json::to_value(&analysis.recommendations)
        .map_err(|e| AppError::Internal(format!("serialising recommendations for {}: {e}", r.id)))?;
    if let Some(list) = recs.as_array_mut() {
        list.sort_by_key(|v| match v["severity"].as_str() {
            Some("critical") => 0,
            Some("warning") => 1,
            _ => 2,
        });
    }
    let logo = base64::engine::general_purpose::STANDARD.encode(web::static_bytes("perfsage-logo.png")?);
    let ctx = json!({
        "report": api::report_json(r),
        "meta": serde_json::to_value(&loaded.report.meta)
            .map_err(|e| AppError::Internal(format!("serialising meta for {}: {e}", r.id)))?,
        "analysis": serde_json::to_value(&*analysis)
            .map_err(|e| AppError::Internal(format!("serialising analysis for {}: {e}", r.id)))?,
        "recommendations": recs,
        "apdex": apdex,
        "sections": sections,
        "unavailable": unavailable,
        "chart_data": chart_data,
        "echarts_js": script_safe(web::static_text("vendor/echarts.min.js")?),
        "style_js": script_safe(web::static_text("chartstyle.js")?),
        "logo": format!("data:image/png;base64,{logo}"),
        "generated_at": chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string(),
    });
    web::render("export.html", ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_candidates_cover_windows_installs_and_exe_names_on_path() {
        let env = |k: &str| -> Option<OsString> {
            match k {
                "PROGRAMFILES" => Some(OsString::from("PF")),
                "PROGRAMFILES(X86)" => Some(OsString::from("PF86")),
                "LOCALAPPDATA" => Some(OsString::from("LAD")),
                "PATH" => std::env::join_paths(["bin1", "bin2"]).ok(),
                _ => None,
            }
        };
        let found = chrome_candidates(env);
        let chrome = |root: &str| {
            FsPath::new(root).join("Google").join("Chrome").join("Application").join("chrome.exe")
        };
        let edge = |root: &str| {
            FsPath::new(root).join("Microsoft").join("Edge").join("Application").join("msedge.exe")
        };
        for want in [chrome("PF"), chrome("PF86"), chrome("LAD"), edge("PF"), edge("PF86")] {
            assert!(found.contains(&want), "{} missing from {found:?}", want.display());
        }
        for want in ["chrome.exe", "msedge.exe", "google-chrome", "chromium"] {
            assert!(found.contains(&FsPath::new("bin2").join(want)), "bin2/{want} missing from {found:?}");
        }
        assert!(found.contains(&PathBuf::from("/usr/bin/chromium")));
        let pos = |p: &PathBuf| found.iter().position(|f| f == p).unwrap();
        assert!(pos(&chrome("PF")) < pos(&edge("PF")), "Chrome is preferred over Edge");
    }
}
