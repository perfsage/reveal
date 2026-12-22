//! Authentication: bearer tokens, the admin login cookie, a trusted SSO header and the
//! Origin check for state-changing requests.

use crate::config::{is_loopback, Settings};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use crate::tokens::{self, hex, Scope};
use crate::web;
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{header, Extensions, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

const COOKIE: &str = "reveal_session";
const SESSION_SECS: u64 = 12 * 60 * 60;
const TOKEN_PREFIX: &str = "rvl_";
/// Delay after a failed login; doubles once `FREE_FAILURES` fall inside `FAILURE_WINDOW`.
const FAILED_LOGIN_DELAY: Duration = Duration::from_millis(500);
const MAX_LOGIN_DELAY: Duration = Duration::from_secs(8);
const FREE_FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Attempts one address may have in progress or queued.
const MAX_PENDING_PER_CLIENT: usize = 4;
/// The same across all addresses.
const MAX_PENDING_LOGINS: usize = 32;
const FORWARDED_WARNING_INTERVAL: Duration = Duration::from_secs(60);

fn failure_delay(recent_failures: usize) -> Duration {
    let doublings = recent_failures.saturating_sub(FREE_FAILURES).min(16) as u32;
    FAILED_LOGIN_DELAY.saturating_mul(1 << doublings).min(MAX_LOGIN_DELAY)
}

/// Login rate limit per client address: attempts from one address are checked one at a
/// time and a failure holds that address's gate for its delay. Other addresses do not wait,
/// so a flood of guesses cannot lock out the administrator. A global ceiling bounds the
/// attempts in progress across all addresses.
pub struct LoginThrottle {
    pending: Arc<Semaphore>,
    clients: std::sync::Mutex<HashMap<IpAddr, Client>>,
    warned: std::sync::Mutex<Option<Instant>>,
}

/// The unit an address is limited by. An IPv6 client usually holds a whole /64, so that
/// is one client; IPv4-mapped addresses are their IPv4 address.
fn rate_key(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        v4 => v4,
    }
}

#[derive(Clone)]
struct Client {
    pending: Arc<Semaphore>,
    failures: Arc<Mutex<VecDeque<Instant>>>,
}

impl Client {
    fn new() -> Client {
        Client { pending: Arc::new(Semaphore::new(MAX_PENDING_PER_CLIENT)), failures: Arc::default() }
    }

    /// Whether forgetting this address would loosen its limit.
    fn is_tracked(&self, now: Instant) -> bool {
        self.pending.available_permits() < MAX_PENDING_PER_CLIENT
            || self
                .failures
                .try_lock()
                .map_or(true, |f| f.back().is_some_and(|t| now.duration_since(*t) < FAILURE_WINDOW))
    }
}

impl Default for LoginThrottle {
    fn default() -> Self {
        LoginThrottle {
            pending: Arc::new(Semaphore::new(MAX_PENDING_LOGINS)),
            clients: Default::default(),
            warned: Default::default(),
        }
    }
}

/// The turn to check one password.
pub struct Attempt {
    failures: OwnedMutexGuard<VecDeque<Instant>>,
    _client: OwnedSemaphorePermit,
    _global: OwnedSemaphorePermit,
}

impl LoginThrottle {
    /// Waits for `address`'s turn; `None` when it, or the server, has too many waiting.
    pub async fn enter(&self, address: IpAddr) -> Option<Attempt> {
        let (failures, client, global) = {
            let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            clients.retain(|_, c| c.is_tracked(now));
            let state = clients.entry(rate_key(address)).or_insert_with(Client::new).clone();
            let client = state.pending.try_acquire_owned().ok()?;
            let global = self.pending.clone().try_acquire_owned().ok()?;
            (state.failures, client, global)
        };
        Some(Attempt { failures: failures.lock_owned().await, _client: client, _global: global })
    }

    /// Whether to log an unusable `X-Forwarded-For` now (clients can send any number).
    fn may_warn(&self, now: Instant) -> bool {
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        let due = warned.is_none_or(|t| now.duration_since(t) >= FORWARDED_WARNING_INTERVAL);
        if due {
            *warned = Some(now);
        }
        due
    }
}

/// An `X-Forwarded-For` entry: `ip`, `ip:port` or `[v6]:port`.
fn parse_forwarded(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    entry.parse::<IpAddr>().ok().or_else(|| entry.parse::<SocketAddr>().ok().map(|a| a.ip()))
}

impl Attempt {
    /// Records the failure and serves its delay before the address's next attempt.
    async fn failed(mut self) {
        let now = Instant::now();
        self.failures.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
        self.failures.push_back(now);
        tokio::time::sleep(failure_delay(self.failures.len())).await;
    }
}

/// The address a login is rate-limited by: the peer, or behind a trusted proxy the last
/// `X-Forwarded-For` entry (the one that proxy appended; earlier ones are client-supplied).
fn client_address(st: &AppState, headers: &HeaderMap, extensions: &Extensions) -> IpAddr {
    let peer =
        extensions.get::<ConnectInfo<SocketAddr>>().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip());
    if !st.settings.trusted_proxy {
        return peer;
    }
    let Some(value) = headers.get_all("x-forwarded-for").iter().next_back() else { return peer };
    let forwarded = value.to_str().ok().and_then(|v| v.rsplit(',').next()).and_then(parse_forwarded);
    forwarded.unwrap_or_else(|| {
        if st.logins.may_warn(Instant::now()) {
            tracing::warn!(
                ?value,
                %peer,
                "unreadable X-Forwarded-For from the trusted proxy; rate-limiting by the peer address"
            );
        }
        peer
    })
}

/// Whether requests must authenticate. Any token ever created counts, so revoking the
/// last one never re-opens the server.
async fn enforced(st: &AppState) -> AppResult<bool> {
    let s = &st.settings;
    Ok(s.admin_password.is_some()
        || s.trusted_user_header.is_some()
        || (!is_loopback(&s.host) && !s.insecure_no_auth)
        || tokens::any_token_ever(&st.db).await?)
}

/// Paths served without credentials. A share link (`/s/…`) is its own credential for one report.
fn is_open(path: &str) -> bool {
    matches!(path, "/healthz" | "/login" | "/logout")
        || path.starts_with("/static/")
        || path.starts_with("/s/")
}

/// `POST /api/reports/{id}/shares` and `DELETE /api/reports/{id}/shares/{share_id}`.
fn is_share_change(method: &Method, path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    match (method, parts.as_slice()) {
        (&Method::POST, ["", "api", "reports", id, "shares"]) => !id.is_empty(),
        (&Method::DELETE, ["", "api", "reports", id, "shares", share]) => !id.is_empty() && !share.is_empty(),
        _ => false,
    }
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
        || is_share_change(method, path)
    {
        Scope::Write
    } else {
        Scope::Admin
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// A bearer credential meant for Reveal. Other bearer tokens (an SSO proxy's ID token)
/// are not ours to judge and are ignored.
fn reveal_token(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = header_str(headers, "authorization")?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && token.starts_with(TOKEN_PREFIX)).then_some(token)
}

/// Splits `host[:port]`; `None` if it is not of that shape.
fn split_host(host: &str) -> Option<(&str, Option<&str>)> {
    let (name, port) = match host.find(']') {
        Some(end) if host.starts_with('[') => host.split_at(end + 1),
        _ => host.split_at(host.find(':').unwrap_or(host.len())),
    };
    if port.is_empty() {
        return Some((name, None));
    }
    let digits = port.strip_prefix(':')?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some((name, Some(digits)))
}

/// This machine's names, plus the allow-list (an entry without a port matches any port).
fn host_allowed(host: &str, allowed: &[String]) -> bool {
    let Some((name, _)) = split_host(host) else { return false };
    ["localhost", "127.0.0.1", "[::1]"].iter().any(|local| name.eq_ignore_ascii_case(local))
        || allowed.iter().any(|a| a.eq_ignore_ascii_case(host) || a.eq_ignore_ascii_case(name))
}

/// The host the request addresses (`Host`, or the authority under HTTP/2).
fn request_host<'a>(headers: &'a HeaderMap, uri: &'a Uri) -> Option<&'a str> {
    header_str(headers, "host").or_else(|| uri.authority().map(|a| a.as_str()))
}

/// Browsers send `Origin` on cross-site posts; it must name the host being addressed.
fn same_origin(headers: &HeaderMap, uri: &Uri) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else { return true };
    let authority =
        origin.to_str().ok().and_then(|o| o.strip_prefix("http://").or_else(|| o.strip_prefix("https://")));
    let host = request_host(headers, uri);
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
    if let Some(token) = reveal_token(headers) {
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
    // Probes and load balancers address the server by IP. The response holds only the
    // status and version, so it needs neither an allowed Host nor credentials.
    if uri.path() == "/healthz" && matches!(*method, Method::GET | Method::HEAD) {
        return Ok(None);
    }
    let enforced = enforced(st).await?;
    // A DNS-rebinding page's Origin matches its Host. Without credentials it would have full
    // access, and it can send the SSO header itself, so in both cases only names that cannot
    // be rebound are served.
    let settings = &st.settings;
    let open = !enforced && (is_loopback(&settings.host) || !settings.allowed_hosts.is_empty());
    if open || settings.trusted_user_header.is_some() {
        let host = request_host(headers, uri).unwrap_or_default();
        if !host_allowed(host, &settings.allowed_hosts) {
            return Ok(Some(detail(
                StatusCode::MISDIRECTED_REQUEST,
                format!(
                    "Host {host:?} refused: without authentication, or with an SSO header configured, Reveal answers \
                     only to localhost, 127.0.0.1, [::1] and the names in REVEAL_ALLOWED_HOSTS"
                ),
            )));
        }
    }
    if !is_safe(method) && reveal_token(headers).is_none() && !same_origin(headers, uri) {
        return Ok(Some(detail(
            StatusCode::FORBIDDEN,
            format!(
                "cross-origin request refused: Origin {:?} does not match Host {:?} (a reverse proxy must preserve Host)",
                header_str(headers, "origin").unwrap_or_default(),
                header_str(headers, "host").unwrap_or_default()
            ),
        )));
    }
    if is_open(uri.path()) || !enforced {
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
    let https = header_str(headers, "x-forwarded-proto")
        .and_then(|v| v.split(',').next())
        .is_some_and(|first| first.trim().eq_ignore_ascii_case("https"));
    let secure = if https { "; Secure" } else { "" };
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
    extensions: Extensions,
    Form(form): Form<LoginParams>,
) -> AppResult<Response> {
    let expected = password(&st)?;
    let address = client_address(&st, &headers, &extensions);
    let Some(attempt) = st.logins.enter(address).await else {
        let page = login_page(&form.next, Some("Too many sign-in attempts. Try again in a moment."))?;
        return Ok((StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "5")], page).into_response());
    };
    let matches = Sha256::digest(form.password.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes()));
    if !bool::from(matches) {
        tracing::warn!(%address, "failed admin login");
        // Spawned so that hanging up does not release the gate early.
        tokio::spawn(attempt.failed())
            .await
            .map_err(|e| AppError::Internal(format!("delaying a failed login from {address}: {e}")))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_logins_back_off_exponentially_up_to_a_cap() {
        for (failures, ms) in [(1, 500), (5, 500), (6, 1000), (7, 2000), (9, 8000), (500, 8000)] {
            assert_eq!(failure_delay(failures), Duration::from_millis(ms), "{failures}");
        }
    }

    #[test]
    fn forwarded_entries_parse_with_or_without_a_port() {
        for (entry, ip) in [
            ("192.0.2.1", "192.0.2.1"),
            (" 192.0.2.1:5000 ", "192.0.2.1"),
            ("2001:db8::1", "2001:db8::1"),
            ("[2001:db8::1]:443", "2001:db8::1"),
        ] {
            assert_eq!(parse_forwarded(entry), Some(ip.parse().unwrap()), "{entry}");
        }
        for bad in ["", "unknown", "_hidden", "192.0.2.1:x", "host.example:80"] {
            assert_eq!(parse_forwarded(bad), None, "{bad}");
        }
    }

    #[test]
    fn unparseable_forwarded_values_are_warned_about_once_a_minute() {
        let throttle = LoginThrottle::default();
        let start = Instant::now();
        assert!(throttle.may_warn(start));
        assert!(!throttle.may_warn(start + Duration::from_secs(59)));
        assert!(throttle.may_warn(start + Duration::from_secs(60)));
    }

    #[tokio::test]
    async fn ipv6_clients_share_a_limit_per_64() {
        let throttle = LoginThrottle::default();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let current = throttle.enter(ip("2001:db8:0:1::1")).await.unwrap();
        let mut waiting: Vec<_> = (2..=MAX_PENDING_PER_CLIENT)
            .map(|n| Box::pin(throttle.enter(ip(&format!("2001:db8:0:1:{n}::{n}")))))
            .collect();
        for w in &mut waiting {
            assert!(futures_util::poll!(w.as_mut()).is_pending(), "same /64, same queue");
        }
        assert!(throttle.enter(ip("2001:db8:0:1:ffff::1")).await.is_none());
        assert!(throttle.enter(ip("2001:db8:0:2::1")).await.is_some(), "another /64");
        // IPv4-mapped addresses (dual-stack listeners) stay separate clients.
        let _first = throttle.enter(ip("::ffff:192.0.2.1")).await.unwrap();
        let second = tokio::time::timeout(Duration::from_millis(50), throttle.enter(ip("::ffff:192.0.2.2")));
        assert!(second.await.unwrap().is_some());
        drop(current);
    }

    #[tokio::test]
    async fn attempts_are_bounded_per_address_and_overall() {
        let throttle = LoginThrottle::default();
        let address = |n: usize| IpAddr::V4(Ipv4Addr::new(10, 0, 0, n as u8));
        let current = throttle.enter(address(0)).await.unwrap();
        let mut waiting: Vec<_> =
            (1..MAX_PENDING_PER_CLIENT).map(|_| Box::pin(throttle.enter(address(0)))).collect();
        for w in &mut waiting {
            assert!(futures_util::poll!(w.as_mut()).is_pending(), "one attempt per address at a time");
        }
        assert!(throttle.enter(address(0)).await.is_none(), "this address's queue is full");
        let mut others = Vec::new();
        for n in MAX_PENDING_PER_CLIENT..MAX_PENDING_LOGINS {
            others.push(throttle.enter(address(n)).await.expect("other addresses do not wait"));
        }
        assert!(throttle.enter(address(200)).await.is_none(), "global ceiling");
        drop((current, waiting, others));
        assert!(throttle.enter(address(200)).await.is_some());
    }
}
