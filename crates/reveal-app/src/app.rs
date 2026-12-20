//! Router assembly, startup and graceful shutdown.

use crate::config::Settings;
use crate::db::Db;
use crate::jobs::recover_interrupted;
use crate::state::AppState;
use crate::{api, upload, web};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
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
        .nest("/api/uploads", upload::router())
        .nest("/api", api::router())
        .fallback(web::fallback)
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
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

/// Runs the server until Ctrl-C / SIGTERM.
pub async fn serve(settings: Settings) -> Result<(), String> {
    init_tracing(settings.debug);
    let addr = format!("{}:{}", settings.host, settings.port);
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
    let listener = tokio::net::TcpListener::bind(&addr).await.map_err(|e| format!("binding {addr}: {e}"))?;
    tracing::info!(%addr, version = env!("CARGO_PKG_VERSION"), "PerfSage Reveal listening");
    axum::serve(listener, router(st))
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
