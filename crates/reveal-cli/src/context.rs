//! Run metadata for `reveal analyze`: `perfsage.yaml`, the ingest header, CI variables, the
//! version probe, Run Context files and flags, and the Run Context document sent to a hub.
//!
//! Precedence, lowest first: the `perfsage.ingest/0` header, CI variables, `perfsage.yaml`
//! (project, and the scenario or environment when it defines exactly one), the version probe,
//! the `--run-context` file, flags.

use crate::gate;
use crate::run_args::RunArgs;
use reveal_engine::ingest::auto_decode;
use reveal_engine::model::Tool;
use reveal_engine::parse::ingest0;
use reveal_engine::project::{self, ProjectFile, VersionProbe};
use reveal_engine::rollup::Report;
use reveal_engine::run::RunMetadata;
use reveal_engine::timeutil::push_iso_ms;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Bytes read from the start of the input to find an ingest header.
pub const HEAD_BYTES: usize = 64 * 1024;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Config {
    pub file: ProjectFile,
    pub path: PathBuf,
}

/// `--config PATH`, else `./perfsage.yaml` when it exists, unless `--no-config`.
pub fn load_config(explicit: Option<&Path>, disabled: bool) -> Result<Option<Config>, String> {
    let path = match (explicit, disabled) {
        (Some(_), true) => return Err("--config and --no-config contradict each other; pass one".into()),
        (_, true) => return Ok(None),
        (Some(p), false) => p.to_path_buf(),
        (None, false) => {
            let p = PathBuf::from(project::FILE_NAME);
            if !p.is_file() {
                return Ok(None);
            }
            p
        }
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let file = project::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    for key in &file.unknown_keys {
        eprintln!(
            "warning: {}: unknown key {} (ignored; check the spelling)",
            path.display(),
            gate::one_line(key)
        );
    }
    for w in &file.warnings {
        eprintln!("warning: {}: {}", path.display(), gate::one_line(w));
    }
    eprintln!(
        "using {} (project {}, {} SLO{})",
        path.display(),
        file.project,
        file.slos.len(),
        if file.slos.len() == 1 { "" } else { "s" }
    );
    Ok(Some(Config { file, path }))
}

/// The first decoded bytes of a file.
pub fn read_head(path: &Path) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    let mut reader = auto_decode(Box::new(file)).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut head = Vec::with_capacity(HEAD_BYTES);
    reader
        .by_ref()
        .take(HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|e| format!("reading the start of {}: {e}", path.display()))?;
    Ok(head)
}

/// The Run Context of a `perfsage.ingest/0` header, when the input starts with one.
pub fn header_context(head: &[u8], source: &str) -> Result<Option<String>, String> {
    match ingest0::sniff(head) {
        ingest0::Sniff::Records => ingest0::header_run_context(head).map_err(|e| format!("{source}: {e}")),
        _ => Ok(None),
    }
}

/// Asks the environment's version probe for the release under test.
pub fn probe(p: &VersionProbe) -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(PROBE_TIMEOUT)
        .user_agent(concat!("reveal-cli/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("creating the HTTP client: {e}"))?;
    let mut req = client.get(&p.url).header("accept", "application/json");
    if let Some(var) = &p.token_env {
        let token = std::env::var(var)
            .ok()
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| format!("token_env names {var}, which is not set"))?;
        req = req.bearer_auth(token.trim());
    }
    let resp = req.send().map_err(|e| format!("GET {}: {e}", p.url))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("GET {} answered {status}", p.url));
    }
    let body: Value = resp.json().map_err(|e| format!("GET {} did not return JSON: {e}", p.url))?;
    let version = project::json_path_text(&body, &p.json_path).map_err(|e| format!("GET {}: {e}", p.url))?;
    if version.trim().is_empty() {
        return Err(format!("GET {}: {} is empty", p.url, p.json_path));
    }
    Ok(version)
}

fn names<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.collect::<Vec<_>>().join(", ")
}

/// Resolves the run metadata from every source, in precedence order.
pub fn resolve(run: &RunArgs, config: Option<&Config>, header: Option<&str>) -> Result<RunMetadata, String> {
    let mut m = RunMetadata::default();
    if let Some(doc) = header {
        m.apply_context(doc, None)
            .map_err(|e| format!("Run Context in the perfsage.ingest/0 header: {e}"))?;
    }
    for skipped in m.apply_ci(|k| std::env::var(k).ok()) {
        eprintln!("warning: skipping a CI variable: {}", gate::one_line(&skipped.to_string()));
    }
    let explicit = run.resolve()?;
    if let Some(c) = config {
        let f = &c.file;
        let at = |e: reveal_engine::run::RunError| format!("{}: {e}", c.path.display());
        m.set("project", &f.project, "flag").map_err(at)?;
        if let [only] = f.scenarios.as_slice() {
            if m.scenario.is_none() {
                m.set("scenario", &only.name, "flag").map_err(at)?;
            }
        }
        if let [only] = f.environments.as_slice() {
            if m.environment.is_none() {
                m.set("environment", &only.name, "flag").map_err(at)?;
            }
        }
        let env_name = explicit.environment.clone().or_else(|| m.environment.clone());
        let probe_cfg =
            env_name.as_deref().and_then(|n| f.environment(n)).and_then(|e| e.version_probe.as_ref());
        if let (Some(p), None) = (probe_cfg, &explicit.release_version) {
            match probe(p) {
                Ok(v) => {
                    eprintln!("version probe: release {} (from {})", gate::one_line(&v), p.url);
                    m.set("release_version", &v, "probe")
                        .map_err(|e| format!("version probe {}: {e}", p.url))?;
                }
                Err(e) => {
                    eprintln!("warning: version probe failed, release left unset: {}", gate::one_line(&e))
                }
            }
        }
    }
    m.overlay(&explicit).map_err(|e| e.to_string())?;
    if let Some(c) = config {
        let f = &c.file;
        if let Some(s) = &m.scenario {
            if !f.scenarios.is_empty() && f.scenario(s).is_none() {
                return Err(format!(
                    "scenario {s:?} is not defined in {} (defined: {})",
                    c.path.display(),
                    names(f.scenarios.iter().map(|x| x.name.as_str()))
                ));
            }
        }
        if let Some(e) = &m.environment {
            if !f.environments.is_empty() && f.environment(e).is_none() {
                return Err(format!(
                    "environment {e:?} is not defined in {} (defined: {})",
                    c.path.display(),
                    names(f.environments.iter().map(|x| x.name.as_str()))
                ));
            }
        }
    }
    Ok(m)
}

fn iso(ms: i64) -> String {
    let mut out = Vec::with_capacity(24);
    push_iso_ms(&mut out, ms);
    String::from_utf8(out).expect("ISO timestamps are ASCII")
}

fn tool_name(t: Tool) -> &'static str {
    match t {
        Tool::Jmeter => "jmeter",
        Tool::K6 => "k6",
        Tool::Locust => "locust",
        Tool::Gatling => "gatling",
        Tool::Generic => "generic",
        Tool::Perfsage => "other",
    }
}

fn object<'a>(doc: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let slot = doc.entry(key.to_string()).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    slot.as_object_mut().expect("just made an object")
}

/// The Run Context 1.0 document for an upload. Starts from the document supplied with the
/// run (its other fields are kept), then writes the resolved metadata, what `perfsage.yaml`
/// says about the scenario and environment, and what the results file shows.
pub fn run_context(m: &RunMetadata, config: Option<&Config>, report: &Report) -> Result<Value, String> {
    let mut doc: Map<String, Value> = match &m.run_context_json {
        Some(raw) => serde_json::from_str(raw).map_err(|e| format!("re-reading the Run Context: {e}"))?,
        None => Map::new(),
    };
    let mut sources: Map<String, Value> =
        m.field_sources.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
    doc.insert("schema".into(), json!("perfsage.run-context/1.0"));
    let project =
        m.project.as_deref().ok_or("uploading needs a project: set --project or project in perfsage.yaml")?;
    let run_id = m.run_id.as_deref().ok_or("the run has no run_id")?;
    doc.insert("run_id".into(), json!(run_id));
    doc.insert("project".into(), json!(project));
    if let Some(s) = &m.scenario {
        doc.insert("scenario".into(), json!(s));
    }
    for (value, parent, key) in [
        (&m.release_version, "release", "version"),
        (&m.git_sha, "release", "git_sha"),
        (&m.environment, "environment", "name"),
        (&m.testbed_fingerprint, "environment", "testbed_fingerprint"),
        (&m.ci_provider, "ci", "provider"),
        (&m.ci_build_url, "ci", "url"),
        (&m.branch, "ci", "branch"),
    ] {
        if let Some(v) = value {
            object(&mut doc, parent).insert(key.into(), json!(v));
        }
    }
    let release_source = m
        .field_sources
        .get("release.version")
        .filter(|s| ["probe", "ci", "signalpilot", "manual", "flag"].contains(&s.as_str()));
    if let (Some(s), Some(_)) = (release_source, &m.release_version) {
        object(&mut doc, "release").insert("source".into(), json!(s));
    }
    if !m.tags.is_empty() {
        doc.insert("tags".into(), json!(m.tags));
    }
    if let Some(c) = config {
        let f = &c.file;
        let env = m.environment.as_deref().and_then(|n| f.environment(n));
        if let Some(env) = env.filter(|_| !doc.contains_key("sut")) {
            let mut sut = Map::new();
            if let Some(url) = &env.base_url {
                sut.insert("base_urls".into(), json!([url]));
                sources.insert("sut.base_urls".into(), json!("flag"));
            }
            if let Some(k8s) = &env.k8s {
                sut.insert("k8s".into(), k8s.clone());
                sources.insert("sut.k8s".into(), json!("flag"));
            }
            if !sut.is_empty() {
                doc.insert("sut".into(), Value::Object(sut));
            }
        }
        let scenario = m.scenario.as_deref().and_then(|n| f.scenario(n));
        if let Some(lp) =
            scenario.and_then(|s| s.load_profile.as_ref()).filter(|_| !doc.contains_key("load_profile"))
        {
            let clean: Map<String, Value> = lp
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            doc.insert("load_profile".into(), Value::Object(clean));
            sources.insert("load_profile".into(), json!("flag"));
        }
        if !f.slos.is_empty() {
            doc.insert("slo_ref".into(), json!(f.slo_ref));
        }
    }
    let generator = object(&mut doc, "generator");
    if !generator.contains_key("tool") {
        generator.insert("tool".into(), json!(tool_name(report.meta.tool)));
        sources.insert("generator.tool".into(), json!("derived"));
    }
    if !doc.contains_key("window") && report.totals.rows > 0 {
        doc.insert(
            "window".into(),
            json!({"start": iso(report.totals.min_ts), "end": iso(report.totals.max_end_ts.max(report.totals.min_ts))}),
        );
        sources.insert("window.start".into(), json!("derived"));
        sources.insert("window.end".into(), json!("derived"));
    }
    let document = Value::Object(doc.clone());
    sources.retain(|path, _| document.pointer(&format!("/{}", path.replace('.', "/"))).is_some());
    if !sources.is_empty() {
        doc.insert("field_sources".into(), Value::Object(sources));
    }
    Ok(Value::Object(doc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_timestamps_are_utc_with_milliseconds() {
        assert_eq!(iso(1_772_359_200_123), "2026-03-01T10:00:00.123Z");
    }
}
