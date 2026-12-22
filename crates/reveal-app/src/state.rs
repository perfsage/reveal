//! Shared application state.

use crate::auth::LoginThrottle;
use crate::cache::ReportCache;
use crate::config::Settings;
use crate::db::Db;
use crate::files::FileStore;
use crate::jobs::Jobs;
use crate::upload::Sessions;
use std::ops::Deref;
use std::sync::Arc;

pub struct Inner {
    pub settings: Settings,
    pub db: Db,
    pub files: FileStore,
    pub jobs: Jobs,
    pub sessions: Sessions,
    pub cache: ReportCache,
    pub logins: LoginThrottle,
    pub http: reqwest::Client,
}

#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl AppState {
    pub fn new(settings: Settings, db: Db) -> std::io::Result<AppState> {
        let files = FileStore::new(settings.data_dir.clone());
        files.ensure_dirs()?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("perfsage-reveal/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| std::io::Error::other(format!("building the HTTP client: {e}")))?;
        Ok(AppState(Arc::new(Inner {
            settings,
            db,
            files,
            jobs: Jobs::default(),
            sessions: Sessions::default(),
            cache: ReportCache::default(),
            logins: LoginThrottle::default(),
            http,
        })))
    }
}

impl Deref for AppState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}
