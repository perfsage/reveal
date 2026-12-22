//! Run metadata flags of `reveal analyze`.

use clap::Args;
use reveal_engine::run::{parse_tag, RunMetadata};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Args)]
pub struct RunArgs {
    /// Project the run belongs to.
    #[arg(long)]
    project: Option<String>,
    /// Scenario name.
    #[arg(long)]
    scenario: Option<String>,
    /// Release or version under test.
    #[arg(long)]
    release: Option<String>,
    /// Environment the test ran against.
    #[arg(long = "env")]
    environment: Option<String>,
    /// Tag as key=value (repeatable).
    #[arg(long = "tag")]
    tags: Vec<String>,
    /// PerfSage Run Context JSON file.
    #[arg(long)]
    run_context: Option<PathBuf>,
}

impl RunArgs {
    /// CI variables, then the Run Context file, then flags (later wins).
    pub fn resolve(&self) -> Result<RunMetadata, String> {
        let mut m = RunMetadata::default();
        for skipped in m.apply_ci(|k| std::env::var(k).ok()) {
            eprintln!("warning: skipping a CI variable: {skipped}");
        }
        if let Some(path) = &self.run_context {
            let raw = std::fs::read_to_string(path)
                .map_err(|e| format!("reading run context {}: {e}", path.display()))?;
            m.apply_context(&raw, None).map_err(|e| format!("run context {}: {e}", path.display()))?;
        }
        for (flag, field, value) in [
            ("--project", "project", &self.project),
            ("--scenario", "scenario", &self.scenario),
            ("--release", "release_version", &self.release),
            ("--env", "environment", &self.environment),
        ] {
            if let Some(v) = value {
                m.set(field, v, "flag").map_err(|e| format!("{flag}: {e}"))?;
            }
        }
        if !self.tags.is_empty() {
            let mut tags: BTreeMap<String, String> = m.tags.clone();
            for arg in &self.tags {
                let (k, v) = parse_tag(arg).map_err(|e| format!("--tag: {e}"))?;
                tags.insert(k, v);
            }
            m.set_tags(tags, "flag").map_err(|e| format!("--tag: {e}"))?;
        }
        Ok(m)
    }
}
