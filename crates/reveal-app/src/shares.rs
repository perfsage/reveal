//! Expiring, read-only share links. `/s/rvs_<id>_<secret>` serves the self-contained HTML
//! report of one report to anyone holding the link, until it expires or is revoked. Only the
//! secret's SHA-256 is stored, and the link grants nothing else.

use crate::api;
use crate::db::{iso, now};
use crate::error::{AppError, AppResult};
use crate::export;
use crate::metadata::is_form;
use crate::state::AppState;
use crate::tokens::{hex, random_hex};
use crate::web;
use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, Row};
use subtle::ConstantTimeEq;

pub const PREFIX: &str = "rvs_";
pub const DEFAULT_HOURS: i64 = 7 * 24;
pub const MAX_HOURS: i64 = 90 * 24;

/// Served with every `/s/` response: no caching, no referrer, no indexing, no framing,
/// and nothing loaded from elsewhere (the report is self-contained).
const VIEW_HEADERS: [(&str, &str); 6] = [
    ("cache-control", "no-store"),
    ("referrer-policy", "no-referrer"),
    ("x-robots-tag", "noindex, nofollow"),
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "DENY"),
    (
        "content-security-policy",
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; \
         font-src data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    ),
];

#[derive(Debug, Clone, FromRow)]
pub struct ShareRow {
    pub id: String,
    pub report_id: String,
    pub created_at: String,
    pub expires_at: String,
    pub revoked_at: Option<String>,
}

impl ShareRow {
    /// `active`, `expired` or `revoked` at `at` (database time format).
    pub fn status(&self, at: &str) -> &'static str {
        if self.revoked_at.is_some() {
            "revoked"
        } else if self.expires_at.as_str() <= at {
            "expired"
        } else {
            "active"
        }
    }
}

#[derive(Serialize)]
struct ShareView {
    id: String,
    report_id: String,
    created_at: String,
    expires_at: String,
    revoked_at: Option<String>,
    status: &'static str,
}

fn view(s: &ShareRow, at: &str) -> ShareView {
    ShareView {
        id: s.id.clone(),
        report_id: s.report_id.clone(),
        created_at: iso(&s.created_at),
        expires_at: iso(&s.expires_at),
        revoked_at: s.revoked_at.as_deref().map(iso),
        status: s.status(at),
    }
}

/// Splits a share token into id and secret.
fn parse(token: &str) -> Option<(&str, &str)> {
    let (id, secret) = token.strip_prefix(PREFIX)?.split_once('_')?;
    (!id.is_empty() && !secret.is_empty()).then_some((id, secret))
}

/// Database time `hours` from now.
fn hours_from_now(hours: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::hours(hours)).format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

/// Creates a link to a report; the returned token is the only copy of the secret.
pub async fn create(st: &AppState, report_id: &str, hours: i64) -> AppResult<(ShareRow, String)> {
    if !(1..=MAX_HOURS).contains(&hours) {
        return Err(AppError::BadRequest(format!(
            "expires_in_hours must be between 1 and {MAX_HOURS} (90 days), got {hours}"
        )));
    }
    let row = ShareRow {
        id: random_hex::<8>()?,
        report_id: report_id.to_string(),
        created_at: now(),
        expires_at: hours_from_now(hours),
        revoked_at: None,
    };
    let secret = random_hex::<32>()?;
    sqlx::query(
        "INSERT INTO share_link (id, report_id, secret_hash, created_at, expires_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&row.id)
    .bind(&row.report_id)
    .bind(hex(&Sha256::digest(secret.as_bytes())))
    .bind(&row.created_at)
    .bind(&row.expires_at)
    .execute(st.db.pool())
    .await?;
    Ok((row.clone(), format!("{PREFIX}{}_{secret}", row.id)))
}

pub async fn list(st: &AppState, report_id: &str) -> AppResult<Vec<ShareRow>> {
    Ok(sqlx::query_as::<_, ShareRow>(
        "SELECT id, report_id, created_at, expires_at, revoked_at FROM share_link WHERE report_id = ? \
         ORDER BY created_at DESC, id",
    )
    .bind(report_id)
    .fetch_all(st.db.pool())
    .await?)
}

/// `false` if the report has no unrevoked link with this id.
pub async fn revoke(st: &AppState, report_id: &str, id: &str) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE share_link SET revoked_at = ? WHERE id = ? AND report_id = ? AND revoked_at IS NULL",
    )
    .bind(now())
    .bind(id)
    .bind(report_id)
    .execute(st.db.pool())
    .await?
    .rows_affected()
        > 0)
}

pub enum Resolved {
    /// Not a link we issued (or its report was deleted).
    Unknown,
    /// Issued but no longer valid: `expired` or `revoked`.
    Gone(&'static str),
    Active(ShareRow),
}

/// What a token opens at time `at` (database time format).
pub async fn resolve(st: &AppState, token: &str, at: &str) -> AppResult<Resolved> {
    let Some((id, secret)) = parse(token) else { return Ok(Resolved::Unknown) };
    let Some(row) = sqlx::query(
        "SELECT id, report_id, secret_hash, created_at, expires_at, revoked_at FROM share_link WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(st.db.pool())
    .await?
    else {
        return Ok(Resolved::Unknown);
    };
    let expected: String = row.get("secret_hash");
    let given = hex(&Sha256::digest(secret.as_bytes()));
    if !bool::from(expected.as_bytes().ct_eq(given.as_bytes())) {
        return Ok(Resolved::Unknown);
    }
    let share = ShareRow::from_row(&row)?;
    Ok(match share.status(at) {
        "active" => Resolved::Active(share),
        other => Resolved::Gone(other),
    })
}

// ---- HTTP -------------------------------------------------------------------

pub fn api_router() -> Router<AppState> {
    Router::new()
        .route("/reports/{id}/shares", get(list_shares).post(create_share))
        .route("/reports/{id}/shares/{share_id}", delete(revoke_share))
}

pub fn web_router() -> Router<AppState> {
    Router::new().route("/s/{token}", get(open)).route("/reports/{id}/shares", get(panel))
}

/// The absolute URL of `path` as the client addressed this server.
fn absolute(st: &AppState, headers: &HeaderMap, path: &str) -> String {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("localhost");
    let forwarded = st
        .settings
        .trusted_proxy
        .then(|| headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()))
        .flatten()
        .and_then(|v| v.split(',').next())
        .map(str::trim);
    let scheme = if forwarded.is_some_and(|p| p.eq_ignore_ascii_case("https")) { "https" } else { "http" };
    format!("{scheme}://{host}{path}")
}

fn hours_of(v: &Value) -> AppResult<i64> {
    let invalid = || {
        AppError::BadRequest(format!(
            "expires_in_hours must be a whole number of hours (1 to {MAX_HOURS}), got {v}"
        ))
    };
    match v {
        Value::Null => Ok(DEFAULT_HOURS),
        Value::Number(n) => n.as_i64().ok_or_else(invalid),
        Value::String(s) if s.trim().is_empty() => Ok(DEFAULT_HOURS),
        Value::String(s) => s.trim().parse().map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

fn requested_hours(headers: &HeaderMap, body: &Bytes) -> AppResult<i64> {
    let fields: Value = if is_form(headers) {
        let form: std::collections::HashMap<String, String> = serde_urlencoded::from_bytes(body)
            .map_err(|e| AppError::BadRequest(format!("unreadable form body ({e})")))?;
        json!(form)
    } else if body.iter().all(u8::is_ascii_whitespace) {
        json!({})
    } else {
        serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("share link request must be a JSON object ({e})")))?
    };
    if !fields.is_object() {
        return Err(AppError::BadRequest(format!("share link request must be a JSON object, got {fields}")));
    }
    hours_of(&fields["expires_in_hours"])
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers.contains_key("hx-request")
}

/// The share panel of a report page, with a just-created link or an error.
async fn panel_html(
    st: &AppState,
    report_id: &str,
    created: Option<Value>,
    error: Option<String>,
) -> AppResult<Response> {
    let at = now();
    let links: Vec<ShareView> = list(st, report_id).await?.iter().map(|s| view(s, &at)).collect();
    let html = web::render(
        "partials/shares.html",
        json!({
            "report_id": report_id,
            "links": links,
            "created": created,
            "error": error,
            "max_days": MAX_HOURS / 24,
        }),
    )?;
    Ok(axum::response::Html(html).into_response())
}

async fn panel(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Response> {
    api::row(&st, &id).await?;
    panel_html(&st, &id, None, None).await
}

async fn list_shares(State(st): State<AppState>, Path(id): Path<String>) -> AppResult<Json<Value>> {
    api::row(&st, &id).await?;
    let at = now();
    Ok(Json(json!({"items": list(&st, &id).await?.iter().map(|s| view(s, &at)).collect::<Vec<_>>()})))
}

async fn create_share(
    State(st): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    api::ready(&st, &id).await?;
    let made = match requested_hours(&headers, &body) {
        Ok(hours) => create(&st, &id, hours).await.map(|made| (made, hours)),
        Err(e) => Err(e),
    };
    let ((row, token), hours) = match made {
        Ok(made) => made,
        // htmx only swaps successful responses, so the panel carries the error.
        Err(e @ AppError::BadRequest(_)) if is_htmx(&headers) => {
            return panel_html(&st, &id, None, Some(e.to_string())).await
        }
        Err(e) => return Err(e),
    };
    let path = format!("/s/{token}");
    let mut out = serde_json::to_value(view(&row, &now()))
        .map_err(|e| AppError::Internal(format!("serialising share link {}: {e}", row.id)))?;
    out["token"] = json!(token);
    out["path"] = json!(path);
    out["url"] = json!(absolute(&st, &headers, &path));
    out["expires_in_hours"] = json!(hours);
    if is_htmx(&headers) {
        return panel_html(&st, &id, Some(out), None).await;
    }
    Ok((StatusCode::CREATED, Json(out)).into_response())
}

async fn revoke_share(
    State(st): State<AppState>,
    Path((id, share_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> AppResult<Response> {
    api::row(&st, &id).await?;
    if !revoke(&st, &id, &share_id).await? {
        return Err(AppError::NotFound(format!("Report {id:?} has no active share link {share_id:?}")));
    }
    if is_htmx(&headers) {
        return panel_html(&st, &id, None, None).await;
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn with_view_headers(mut res: Response) -> Response {
    for (name, value) in VIEW_HEADERS {
        res.headers_mut().insert(name, HeaderValue::from_static(value));
    }
    res
}

/// A standalone page (no app chrome, nothing loaded from the server) saying why a link fails.
fn unavailable(status: StatusCode, title: &str, message: &str) -> Response {
    match web::render("share_unavailable.html", json!({"title": title, "message": message})) {
        Ok(html) => (status, axum::response::Html(html)).into_response(),
        Err(e) => e.into_response(),
    }
}

/// `GET /s/{token}`: the shared report, or why it cannot be shown.
async fn open(State(st): State<AppState>, Path(token): Path<String>) -> Response {
    let shown = async {
        match resolve(&st, &token, &now()).await? {
            Resolved::Active(share) => {
                let (_, bytes) = export::html_bytes(&st, &share.report_id).await?;
                let mut res = Response::new(Body::from(bytes));
                res.headers_mut()
                    .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
                Ok::<Response, AppError>(res)
            }
            Resolved::Gone(why) => Ok(unavailable(
                StatusCode::GONE,
                "Link no longer valid",
                &format!("This share link has been {why}. Ask the person who sent it for a new one."),
            )),
            Resolved::Unknown => Ok(unavailable(
                StatusCode::NOT_FOUND,
                "Not found",
                "This share link does not exist, or the report it pointed to was deleted.",
            )),
        }
    };
    with_view_headers(shown.await.unwrap_or_else(IntoResponse::into_response))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_split_into_id_and_secret() {
        assert_eq!(parse("rvs_ab12_cd34"), Some(("ab12", "cd34")));
        for bad in ["rvl_ab_cd", "rvs_", "rvs_ab", "rvs__cd", "rvs_ab_", "ab_cd"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn status_follows_revocation_then_expiry() {
        let mut s = ShareRow {
            id: "a".into(),
            report_id: "r".into(),
            created_at: "2026-01-01 00:00:00.000000".into(),
            expires_at: "2026-01-08 00:00:00.000000".into(),
            revoked_at: None,
        };
        assert_eq!(s.status("2026-01-07 23:59:59.999999"), "active");
        assert_eq!(s.status("2026-01-08 00:00:00.000000"), "expired");
        s.revoked_at = Some("2026-01-02 00:00:00.000000".into());
        assert_eq!(s.status("2026-01-03 00:00:00.000000"), "revoked");
    }

    #[test]
    fn expiry_hours_default_and_validate() {
        assert_eq!(hours_of(&Value::Null).unwrap(), DEFAULT_HOURS);
        assert_eq!(hours_of(&json!("24")).unwrap(), 24);
        assert_eq!(hours_of(&json!(48)).unwrap(), 48);
        for bad in [json!(1.5), json!("x"), json!(true)] {
            assert!(hours_of(&bad).unwrap_err().to_string().contains("expires_in_hours"), "{bad}");
        }
    }
}
