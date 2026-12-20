//! Loaded report bundles with memoised analyses.

use crate::error::{AppError, AppResult};
use crate::files::FileStore;
use reveal_engine::analysis::{analyze, Analysis, SloConfig};
use reveal_engine::bundle;
use reveal_engine::rollup::Report;
use std::sync::{Arc, Mutex};

const CAPACITY: usize = 6;
const ANALYSES_PER_REPORT: usize = 4;

type SloKey = [u64; 4];

fn key(c: &SloConfig) -> SloKey {
    [c.p90_ms.to_bits(), c.p99_ms.to_bits(), c.error_rate_pct.to_bits(), c.apdex_t.to_bits()]
}

pub struct Loaded {
    pub report: Report,
    analyses: Mutex<Vec<(SloKey, Arc<Analysis>)>>,
}

impl Loaded {
    pub fn new(report: Report) -> Loaded {
        Loaded { report, analyses: Mutex::new(Vec::new()) }
    }

    /// Analysis under `cfg`, computed once per distinct configuration.
    pub fn analysis(&self, cfg: &SloConfig) -> Arc<Analysis> {
        let k = key(cfg);
        {
            let guard = self.analyses.lock().expect("analysis cache poisoned");
            if let Some((_, a)) = guard.iter().find(|(kk, _)| *kk == k) {
                return a.clone();
            }
        }
        let a = Arc::new(analyze(&self.report, cfg));
        let mut guard = self.analyses.lock().expect("analysis cache poisoned");
        if guard.len() >= ANALYSES_PER_REPORT {
            guard.remove(0);
        }
        guard.push((k, a.clone()));
        a
    }
}

#[derive(Default)]
pub struct ReportCache {
    entries: Mutex<Vec<(String, Arc<Loaded>)>>,
}

impl ReportCache {
    pub async fn get(&self, files: &FileStore, id: &str) -> AppResult<Arc<Loaded>> {
        {
            let mut guard = self.entries.lock().expect("report cache poisoned");
            if let Some(pos) = guard.iter().position(|(i, _)| i == id) {
                let entry = guard.remove(pos);
                let hit = entry.1.clone();
                guard.push(entry);
                return Ok(hit);
            }
        }
        let path = files.bundle(id);
        if !path.exists() {
            return Err(AppError::NotFound(format!(
                "Report data for {id:?} not found; re-upload the file to regenerate it"
            )));
        }
        let shown = path.display().to_string();
        let report = tokio::task::spawn_blocking(move || bundle::load(&path))
            .await
            .map_err(|e| AppError::Internal(format!("loading {shown}: task failed: {e}")))?
            .map_err(|e| AppError::Internal(format!("loading {shown}: {e}")))?;
        let loaded = Arc::new(Loaded::new(report));
        let mut guard = self.entries.lock().expect("report cache poisoned");
        guard.retain(|(i, _)| i != id);
        guard.push((id.to_string(), loaded.clone()));
        while guard.len() > CAPACITY {
            guard.remove(0);
        }
        Ok(loaded)
    }

    pub fn invalidate(&self, id: &str) {
        self.entries.lock().expect("report cache poisoned").retain(|(i, _)| i != id);
    }

    pub fn clear(&self) {
        self.entries.lock().expect("report cache poisoned").clear();
    }
}
