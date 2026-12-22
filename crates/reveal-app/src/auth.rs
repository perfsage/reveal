//! Authentication: bearer tokens, the admin login cookie, a trusted SSO header and the
//! Origin check for state-changing requests.

use crate::config::{is_loopback, Settings};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::tokens::{self, hex, Scope};
use crate::web;
use axum::extract::{Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

const COOKIE: &str = "reveal_session";
const SESSION_SECS: u64 = 12 * 60 * 60;
/// Slows down password guessing.
const FAILED_LOGIN_DELAY: Duration = Duration::from_millis(500);

/// Whether requests must authenticate. Any token ever created counts, so revoking the
/// last one never re-opens the server.
async fn enforced(st: &AppState) -> AppResult<bool> {
    let s = &st.settings;
    Ok(s.admin_password.is_some()
        || s.trusted_user_header.is_some()
        || (!is_loopback(&s.host) && !s.insecure_no_auth)
        || tokens::any_token_ever(&st.db).await?)
}

fn is_open(path: &str) -> bool {
    matches!(path, "/healthz" | "/login" | "/logout") || path.starts_with("/static/")
}

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

/// The scope a request needs; anything not listed needs `admin`.
fn required_scope(method: &Method, path: &str) -> Scope {
    if is_safe(method) {
        Scope::Read
    } else if path.starts_with("/api/uploads/")
        || (*method == Method::POST && path.starts_with("/api/jobs/") && path.ends_with("/cancel"))
    {
        Scope::Ingest
    } else if (*method == Method::PATCH && path.starts_with("/api/reports/"))
        || (*method == Method::POST && path.starts_with("/api/ai/"))
    {
        Scope::Write
    } else {
        Scope::Admin
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = header_str(headers, "authorization")?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Browsers send `Origin` on cross-site posts; it must name the host being addressed.
fn same_origin(headers: &HeaderMap, uri: &Uri) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else { return true };
    let authority =
        origin.to_str().ok().and_then(|o| o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")));
    let host = header_str(headers, "host").or_else(|| uri.authority().map(|a| a.as_str()));
    matches!((authority, host), (Some(a), Some(h)) if a.eq_ignore_ascii_case(h))
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// MAC over the expiry and the password digest, so a new password ends old sessions.
fn session_mac(settings: &Settings, password: &str, expires: u64) -> AppResult<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(settings.secret.as_bytes())
        .map_err(|e| AppError::Internal(format!("keying the session MAC: {e}")))?;
    mac.update(
        format!("reveal-session:v1|{expires}|{}", hex(&Sha256::digest(password.as_bytes()))).as_bytes(),
    );
    Ok(hex(&mac.finalize().into_bytes()))
}

fn has_session(settings: &Settings, headers: &HeaderMap) -> AppResult<bool> {
    let Some(password) = &settings.admin_password else { return Ok(false) };
    let values = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .filter(|(name, _)| *name == COOKIE);
    for (_, value) in values {
        let Some((expires, mac)) = value.split_once('.') else { continue };
        let Ok(expires) = expires.parse::<u64>() else { continue };
        let expected = session_mac(settings, password, expires)?;
        if bool::from(expected.as_bytes().ct_eq(mac.as_bytes())) && expires > now_secs() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The scope the request's credentials grant. A bearer token, when sent, is the only
/// credential considered. Sessions and the SSO header act as the single admin.
async fn principal(st: &AppState, headers: &HeaderMap) -> AppResult<Option<Scope>> {
    if let Some(token) = bearer_token(headers) {
        return tokens::verify(&st.db, token).await;
    }
    let via_proxy = st
        .settings
        .trusted_user_header
        .as_deref()
        .and_then(|name| header_str(headers, name))
        .is_some_and(|user| !user.trim().is_empty());
    Ok((via_proxy || has_session(&st.settings, headers)?).then_some(Scope::Admin))
}

fn detail(status: StatusCode, message: String) -> Response {
    (status, Json(json!({"detail": message}))).into_response()
}

fn login_url(uri: &Uri) -> AppResult<String> {
    let next = uri.path_and_query().map_or("/", |p| p.as_str());
    let query = serde_urlencoded::to_string([("next", next)])
        .map_err(|e| AppError::Internal(format!("encoding the login redirect to {next:?}: {e}")))?;
    Ok(format!("/login?{query}"))
}

fn unauthenticated(st: &AppState, headers: &HeaderMap, uri: &Uri) -> AppResult<Response> {
    let can_login = st.settings.admin_password.is_some();
    let message = "authentication required: send 'Authorization: Bearer <token>' or sign in";
    let mut res = if uri.path().starts_with("/api/") || headers.contains_key("hx-request") {
        detail(StatusCode::UNAUTHORIZED, message.into())
    } else if can_login {
        return Ok(Redirect::to(&login_url(uri)?).into_response());
    } else {
        let page = web::render(
            "error.html",
            json!({
                "title": "Sign-in required",
                "message": "This server requires authentication. Set PERFSAGE_ADMIN_PASSWORD to sign in from a browser, or open it through your SSO proxy.",
                "active": "",
            }),
        )?;
        (StatusCode::UNAUTHORIZED, Html(page)).into_response()
    };
    res.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    if can_login && headers.contains_key("hx-request") {
        res.headers_mut().insert("hx-redirect", HeaderValue::from_static("/login"));
    }
    Ok(res)
}

async fn authorize(st: &AppState, req: &Parts) -> AppResult<Option<Response>> {
    let (method, uri, headers) = (&req.method, &req.uri, &req.headers);
    if !is_safe(method) && bearer_token(headers).is_none() && !same_origin(headers, uri) {
        return Ok(Some(detail(
            StatusCode::FORBIDDEN,
            format!(
                "cross-origin request refused: Origin {:?} does not match Host {:?} (a reverse proxy must preserve Host)",
                header_str(headers, "origin").unwrap_or_default(),
                header_str(headers, "host").unwrap_or_default()
            ),
        )));
    }
    if is_open(uri.path()) || !enforced(st).await? {
        return Ok(None);
    }
    let Some(scope) = principal(st, headers).await? else {
        return unauthenticated(st, headers, uri).map(Some);
    };
    let needed = required_scope(method, uri.path());
    Ok((!scope.allows(needed)).then(|| {
        detail(
            StatusCode::FORBIDDEN,
            format!(
                "token scope {:?} cannot {method} {}; it needs {:?}",
                scope.as_str(),
                uri.path(),
                needed.as_str()
            ),
        )
    }))
}

/// Middleware in front of every route.
pub async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    // Split so that only the (`Sync`) head is borrowed across the lookups.
    let (parts, body) = req.into_parts();
    match authorize(&st, &parts).await {
        Ok(None) => next.run(Request::from_parts(parts, body)).await,
        Ok(Some(refusal)) => refusal,
        Err(e) => e.into_response(),
    }
}

/// Only same-site paths may follow a login.
fn safe_next(next: &str) -> &str {
    let local = next.starts_with('/')
        && !next.starts_with("//")
        && !next.chars().any(|c| c == '\\' || c.is_control());
    if local {
        next
    } else {
        "/"
    }
}

#[derive(Deserialize)]
struct LoginParams {
    #[serde(default)]
    next: String,
    #[serde(default)]
    password: String,
}

fn login_page(next: &str, error: Option<&str>) -> AppResult<Html<String>> {
    web::render("login.html", json!({"active": "", "next": safe_next(next), "error": error})).map(Html)
}

fn password(st: &AppState) -> AppResult<&str> {
    st.settings.admin_password.as_deref().ok_or_else(|| {
        AppError::NotFound("password login is off; set PERFSAGE_ADMIN_PASSWORD to enable it".into())
    })
}

fn session_cookie(value: &str, max_age: u64, headers: &HeaderMap) -> AppResult<HeaderValue> {
    let secure = if header_str(headers, "x-forwarded-proto") == Some("https") { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}"
    ))
    .map_err(|e| AppError::Internal(format!("building the session cookie: {e}")))
}

async fn login_form(State(st): State<AppState>, Query(p): Query<LoginParams>) -> AppResult<Html<String>> {
    password(&st)?;
    login_page(&p.next, None)
}

async fn login(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LoginParams>,
) -> AppResult<Response> {
    let expected = password(&st)?;
    let matches = Sha256::digest(form.password.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes()));
    if !bool::from(matches) {
        tracing::warn!("failed admin login");
        tokio::time::sleep(FAILED_LOGIN_DELAY).await;
        return Ok(
            (StatusCode::UNAUTHORIZED, login_page(&form.next, Some("Wrong password."))?).into_response()
        );
    }
    let expires = now_secs() + SESSION_SECS;
    let value = format!("{expires}.{}", session_mac(&st.settings, expected, expires)?);
    let mut res = Redirect::to(safe_next(&form.next)).into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie(&value, SESSION_SECS, &headers)?);
    Ok(res)
}

async fn logout(headers: HeaderMap) -> AppResult<Response> {
    let mut res = Redirect::to("/login").into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie("", 0, &headers)?);
    Ok(res)
}

pub fn router() -> Router<AppState> {
    Router::new().route("/login", get(login_form).post(login)).route("/logout", post(logout))
}
