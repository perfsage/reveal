//! Router assembly, startup and graceful shutdown.

use crate::config::{is_loopback, Settings};
use crate::db::Db;
use crate::jobs::recover_interrupted;
use crate::state::AppState;
use crate::tokens::{self, Scope, TokenRow};
use crate::{api, auth, upload, web};
use axum::body::Body;
use axum::http::{Request, Uri};
use axum::middleware;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::time::Duration;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

const SESSION_IDLE: Duration = Duration::from_secs(30 * 60);

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .merge(web::router())
        .merge(auth::router())
        .nest("/api/uploads", upload::router())
        .nest("/api", api::router())
        .fallback(web::fallback)
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http().make_span_with(|req: &Request<Body>| {
            tracing::debug_span!("request", method = %req.method(), uri = %redacted_uri(req.uri()), version = ?req.version())
        }))
        .with_state(state)
}

/// The request URI as logged: a share link's token is a credential, so it is replaced.
fn redacted_uri(uri: &Uri) -> String {
    match uri.path().strip_prefix("/s/") {
        Some(_) => "/s/[redacted]".to_string(),
        None => uri.to_string(),
    }
}

/// Opens the database and builds the state (running the restart-recovery pass).
pub async fn build_state(settings: Settings) -> Result<AppState, String> {
    let db_path = settings.database_path();
    let db = Db::open(&db_path).await.map_err(|e| format!("opening database {}: {e}", db_path.display()))?;
    let data_dir = settings.data_dir.clone();
    let st = AppState::new(settings, db)
        .map_err(|e| format!("preparing data directory {}: {e}", data_dir.display()))?;
    let stale = recover_interrupted(&st).await.map_err(|e| format!("recovering interrupted jobs: {e}"))?;
    if stale > 0 {
        tracing::warn!(count = stale, "marked interrupted jobs as failed");
    }
    Ok(st)
}

pub fn init_tracing(debug: bool) {
    let default = if debug { "debug,sqlx=warn,hyper=warn" } else { "info,sqlx=warn" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default));
    // Ignore the error: a subscriber may already be installed (tests, embedding).
    let _ = tracing_subscriber::fmt().json().with_env_filter(filter).try_init();
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %e, "installing Ctrl-C handler failed");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                tracing::error!(error = %e, "installing SIGTERM handler failed");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { () = ctrl_c => {}, () = term => {} }
}

/// Refuses to expose an unauthenticated server beyond this machine; returns the warnings
/// to log for an exposed configuration that is allowed but risky.
pub async fn check_bind(settings: &Settings, db: &Db) -> Result<Vec<String>, String> {
    if is_loopback(&settings.host) {
        return Ok(Vec::new());
    }
    let has_token =
        tokens::has_active_token(db).await.map_err(|e| format!("checking for API tokens: {e}"))?;
    let mut warnings = Vec::new();
    if settings.insecure_no_auth {
        warnings.push(
            "REVEAL_INSECURE_NO_AUTH is set: authentication is not required by the bind check".to_string(),
        );
    }
    if let Some(header) = &settings.trusted_user_header {
        if settings.admin_password.is_none() && !has_token {
            warnings.push(format!(
                "only the SSO header {header:?} protects {host}: the proxy must be the only network path to this \
                 port and must strip client-supplied copies of the header, or anyone can sign in as admin",
                host = settings.host
            ));
        }
    }
    if settings.insecure_no_auth
        || settings.admin_password.is_some()
        || settings.trusted_user_header.is_some()
        || has_token
    {
        return Ok(warnings);
    }
    Err(format!(
        "refusing to listen on {host}:{port} without authentication: anyone who can reach it could read and delete reports. \
         Either configure authentication (set PERFSAGE_ADMIN_PASSWORD, or create a token with `reveal token create`, \
         or set REVEAL_TRUSTED_USER_HEADER behind an SSO proxy), or accept the risk with \
         REVEAL_INSECURE_NO_AUTH=true (`reveal serve --insecure-no-auth`). To serve this machine only, use HOST=127.0.0.1.",
        host = settings.host,
        port = settings.port
    ))
}

/// Runs the server until Ctrl-C / SIGTERM.
pub async fn serve(settings: Settings) -> Result<(), String> {
    init_tracing(settings.debug);
    let addr = format!("{}:{}", settings.host, settings.port);
    // Checked before `build_state`, which marks unfinished jobs as failed.
    for warning in check_bind(&settings, &open_db(&settings.database_path()).await?).await? {
        tracing::warn!(%addr, "{warning}");
    }
    let bind = (settings.host.trim_start_matches('[').trim_end_matches(']').to_string(), settings.port);
    let st = build_state(settings).await?;
    let reaper = st.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let n = reaper.sessions.reap(&reaper.jobs, SESSION_IDLE);
            if n > 0 {
                tracing::warn!(count = n, "cancelled idle upload sessions");
            }
        }
    });
    let listener = tokio::net::TcpListener::bind(bind).await.map_err(|e| format!("binding {addr}: {e}"))?;
    tracing::info!(%addr, version = env!("CARGO_PKG_VERSION"), "PerfSage Reveal listening");
    // The peer address drives the login rate limit.
    axum::serve(listener, router(st).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("serving on {addr}: {e}"))
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("starting the async runtime: {e}"))
}

/// Blocking entry point for the CLI.
pub fn serve_blocking(settings: Settings) -> Result<(), String> {
    runtime()?.block_on(serve(settings))
}

/// Blocking entry point for `reveal migrate`.
pub fn migrate_blocking(
    data_dir: &std::path::Path,
    db_path: &std::path::Path,
) -> Result<crate::migrate::Summary, String> {
    runtime()?.block_on(crate::migrate::run(data_dir, db_path, &|m| eprintln!("{m}")))
}

async fn open_db(path: &std::path::Path) -> Result<Db, String> {
    Db::open(path).await.map_err(|e| format!("opening database {}: {e}", path.display()))
}

/// Blocking entry point for `reveal token create`; returns the token, shown only once.
pub fn create_token_blocking(db_path: &std::path::Path, name: &str, scope: Scope) -> Result<String, String> {
    runtime()?.block_on(async {
        let db = open_db(db_path).await?;
        let (_, token) =
            tokens::create(&db, name, scope).await.map_err(|e| format!("creating token {name:?}: {e}"))?;
        Ok(token)
    })
}

/// Blocking entry point for `reveal token list`.
pub fn list_tokens_blocking(db_path: &std::path::Path) -> Result<Vec<TokenRow>, String> {
    runtime()?.block_on(async {
        let db = open_db(db_path).await?;
        tokens::list(&db).await.map_err(|e| format!("listing tokens in {}: {e}", db_path.display()))
    })
}

/// Blocking entry point for `reveal token revoke`.
pub fn revoke_token_blocking(db_path: &std::path::Path, id: &str) -> Result<(), String> {
    runtime()?.block_on(async {
        let db = open_db(db_path).await?;
        match tokens::revoke(&db, id).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("no active token with id {id:?} in {}", db_path.display())),
            Err(e) => Err(format!("revoking token {id:?}: {e}")),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_tokens_are_redacted_from_logged_uris() {
        let uri = |s: &str| s.parse::<Uri>().unwrap();
        assert_eq!(redacted_uri(&uri("/s/rvs_abc_0123?x=1")), "/s/[redacted]");
        assert_eq!(redacted_uri(&uri("/reports/abc?tab=1")), "/reports/abc?tab=1");
        assert_eq!(redacted_uri(&uri("/static/s/x.css")), "/static/s/x.css");
    }
}
