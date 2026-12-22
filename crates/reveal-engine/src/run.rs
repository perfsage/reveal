//! Run metadata (PerfSage Run Context): which project, scenario, release and environment a
//! load-test run belongs to. Shared by the server and the CLI.

use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The text fields, by their column / API / form name.
pub const TEXT_FIELDS: [&str; 10] = [
    "project",
    "scenario",
    "run_id",
    "release_version",
    "git_sha",
    "environment",
    "testbed_fingerprint",
    "ci_provider",
    "ci_build_url",
    "branch",
];

/// Column / API name ↔ dotted path in a Run Context document. `field_sources` is keyed by
/// the path (`tags` has the same name in both).
pub const CONTEXT_PATHS: [(&str, &str); 10] = [
    ("project", "project"),
    ("scenario", "scenario"),
    ("run_id", "run_id"),
    ("release_version", "release.version"),
    ("git_sha", "release.git_sha"),
    ("environment", "environment.name"),
    ("testbed_fingerprint", "environment.testbed_fingerprint"),
    ("ci_provider", "ci.provider"),
    ("ci_build_url", "ci.url"),
    ("branch", "ci.branch"),
];

/// The `field_sources` values the Run Context contract allows.
const CONTRACT_SOURCES: [&str; 6] = ["probe", "ci", "signalpilot", "manual", "flag", "derived"];
const FINGERPRINT_PREFIX: &str = "sha256:";

const SCHEMA_PREFIX: &str = "perfsage.run-context/";
pub const MAX_CONTEXT_BYTES: usize = 64 * 1024;
const MAX_TAGS: usize = 64;
const MAX_TAG_KEY: usize = 64;
const MAX_TAG_VALUE: usize = 256;

#[derive(Debug, Clone, thiserror::Error)]
#[error("invalid {field}: {reason}")]
pub struct RunError {
    pub field: String,
    pub reason: String,
}

fn invalid(field: &str, reason: impl Into<String>) -> RunError {
    RunError { field: field.to_string(), reason: reason.into() }
}

fn max_chars(field: &str) -> usize {
    match field {
        "run_id" | "git_sha" => 128,
        "ci_provider" => 64,
        "branch" => 255,
        "ci_build_url" => 2048,
        _ => 200,
    }
}

fn check_text(field: &str, value: &str, max: usize) -> Result<(), RunError> {
    let n = value.chars().count();
    if n > max {
        return Err(invalid(field, format!("Reveal stores at most {max} characters, got {n}")));
    }
    if value.chars().any(char::is_control) {
        return Err(invalid(field, format!("control characters are not allowed: {value:?}")));
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RunMetadata {
    pub project: Option<String>,
    pub scenario: Option<String>,
    pub run_id: Option<String>,
    pub release_version: Option<String>,
    pub git_sha: Option<String>,
    pub environment: Option<String>,
    pub testbed_fingerprint: Option<String>,
    pub ci_provider: Option<String>,
    pub ci_build_url: Option<String>,
    pub branch: Option<String>,
    pub tags: BTreeMap<String, String>,
    /// The Run Context document exactly as it was submitted.
    pub run_context_json: Option<String>,
    /// Field name → where its value came from (`ci`, `flag`, `manual`, …).
    pub field_sources: BTreeMap<String, String>,
}

/// Parses a `key=value` tag argument.
pub fn parse_tag(arg: &str) -> Result<(String, String), RunError> {
    arg.split_once('=')
        .map(|(k, v)| (k.trim().to_string(), v.to_string()))
        .ok_or_else(|| invalid("tags", format!("expected key=value, got {arg:?}")))
}

/// A JSON object whose values are all strings.
pub fn tags_from_value(v: &Value) -> Result<BTreeMap<String, String>, RunError> {
    let obj = v.as_object().ok_or_else(|| invalid("tags", format!("must be a JSON object, got {v}")))?;
    obj.iter()
        .map(|(k, v)| match v.as_str() {
            Some(s) => Ok((k.clone(), s.to_string())),
            None => Err(invalid("tags", format!("value of {k:?} must be a string, got {v}"))),
        })
        .collect()
}

/// The contract's schema pattern: `perfsage.run-context/1.(0|[1-9][0-9]*)`.
fn is_supported_schema(schema: &str) -> bool {
    schema.strip_prefix(SCHEMA_PREFIX).and_then(|v| v.strip_prefix("1.")).is_some_and(|minor| {
        !minor.is_empty()
            && minor.bytes().all(|b| b.is_ascii_digit())
            && (minor == "0" || !minor.starts_with('0'))
    })
}

fn is_fingerprint(value: &str) -> bool {
    value.strip_prefix(FINGERPRINT_PREFIX).is_some_and(|hex| {
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `v` if it is a `field_sources` value the contract allows.
fn contract_source(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| CONTRACT_SOURCES.contains(s))
}

fn lookup<'a>(doc: &'a Map<String, Value>, path: &str) -> Result<Option<&'a str>, RunError> {
    let (object, key) = match path.split_once('.') {
        Some((parent, key)) => match doc.get(parent) {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Object(o)) => (o, key),
            Some(other) => return Err(invalid(parent, format!("must be a JSON object, got {other}"))),
        },
        None => (doc, path),
    };
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(invalid(path, format!("must be a string, got {other}"))),
    }
}

impl RunMetadata {
    fn slot(&mut self, field: &str) -> Option<&mut Option<String>> {
        Some(match field {
            "project" => &mut self.project,
            "scenario" => &mut self.scenario,
            "run_id" => &mut self.run_id,
            "release_version" => &mut self.release_version,
            "git_sha" => &mut self.git_sha,
            "environment" => &mut self.environment,
            "testbed_fingerprint" => &mut self.testbed_fingerprint,
            "ci_provider" => &mut self.ci_provider,
            "ci_build_url" => &mut self.ci_build_url,
            "branch" => &mut self.branch,
            _ => return None,
        })
    }

    pub fn get(&self, field: &str) -> Option<&str> {
        match field {
            "project" => self.project.as_deref(),
            "scenario" => self.scenario.as_deref(),
            "run_id" => self.run_id.as_deref(),
            "release_version" => self.release_version.as_deref(),
            "git_sha" => self.git_sha.as_deref(),
            "environment" => self.environment.as_deref(),
            "testbed_fingerprint" => self.testbed_fingerprint.as_deref(),
            "ci_provider" => self.ci_provider.as_deref(),
            "ci_build_url" => self.ci_build_url.as_deref(),
            "branch" => self.branch.as_deref(),
            _ => None,
        }
    }

    /// Sets (or, for an empty value, clears) a text field and records `source`.
    pub fn set(&mut self, field: &str, value: &str, source: &str) -> Result<(), RunError> {
        self.put(field, value, Some(source))
    }

    fn record(&mut self, path: &str, source: Option<&str>) {
        match source {
            Some(s) => self.field_sources.insert(path.to_string(), s.to_string()),
            None => self.field_sources.remove(path),
        };
    }

    /// Like [`set`](Self::set); `None` means the origin of the value is unknown.
    fn put(&mut self, field: &str, value: &str, source: Option<&str>) -> Result<(), RunError> {
        let value = value.trim();
        check_text(field, value, max_chars(field))?;
        if field == "ci_build_url"
            && !value.is_empty()
            && !(value.starts_with("http://") || value.starts_with("https://"))
        {
            return Err(invalid(field, format!("must be an http(s) URL, got {value:?}")));
        }
        if field == "testbed_fingerprint" && !value.is_empty() && !is_fingerprint(value) {
            return Err(invalid(
                field,
                format!("must be sha256: followed by 64 lower-case hex digits, got {value:?}"),
            ));
        }
        let unknown = || invalid(field, "unknown metadata field");
        let path = CONTEXT_PATHS.iter().find(|(f, _)| *f == field).ok_or_else(unknown)?.1;
        *self.slot(field).ok_or_else(unknown)? = (!value.is_empty()).then(|| value.to_string());
        self.record(path, source);
        Ok(())
    }

    /// Replaces the tags.
    pub fn set_tags(&mut self, tags: BTreeMap<String, String>, source: &str) -> Result<(), RunError> {
        self.put_tags(tags, Some(source))
    }

    fn put_tags(&mut self, tags: BTreeMap<String, String>, source: Option<&str>) -> Result<(), RunError> {
        if tags.len() > MAX_TAGS {
            return Err(invalid("tags", format!("at most {MAX_TAGS} tags, got {}", tags.len())));
        }
        for (k, v) in &tags {
            if k.is_empty() {
                return Err(invalid("tags", "tag keys must not be empty"));
            }
            check_text("tags", k, MAX_TAG_KEY)?;
            check_text("tags", v, MAX_TAG_VALUE)?;
        }
        self.tags = tags;
        self.record("tags", source);
        Ok(())
    }

    pub fn set_tags_json(&mut self, raw: &str, source: &str) -> Result<(), RunError> {
        let v: Value = serde_json::from_str(raw)
            .map_err(|e| invalid("tags", format!("not valid JSON ({e}): {raw:?}")))?;
        self.set_tags(tags_from_value(&v)?, source)
    }

    /// Stores a Run Context document and fills the fields it names. `source`, when given,
    /// marks them all (an edit); otherwise each keeps the document's `field_sources` entry,
    /// `release.*` falls back to `release.source`, and the rest have no entry.
    /// Nothing changes when the document is rejected.
    pub fn apply_context(&mut self, raw: &str, source: Option<&str>) -> Result<(), RunError> {
        if raw.len() > MAX_CONTEXT_BYTES {
            return Err(invalid(
                "run_context",
                format!("at most {MAX_CONTEXT_BYTES} bytes, got {}", raw.len()),
            ));
        }
        let value: Value =
            serde_json::from_str(raw).map_err(|e| invalid("run_context", format!("not valid JSON: {e}")))?;
        let doc = value.as_object().ok_or_else(|| invalid("run_context", "must be a JSON object"))?;
        let required = |key: &str| {
            lookup(doc, key)?
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| invalid("run_context", format!("missing required field {key}")))
        };
        let schema = required("schema")?;
        if !is_supported_schema(schema) {
            return Err(invalid(
                "run_context",
                format!("unsupported schema {schema:?}; this build reads {SCHEMA_PREFIX}1.x"),
            ));
        }
        required("run_id")?;
        required("project")?;
        let entries = doc.get("field_sources");
        let release = contract_source(doc.get("release").and_then(|r| r.get("source")));
        let declared = |path: &str| {
            source
                .or_else(|| contract_source(entries.and_then(|s| s.get(path))))
                .or(release.filter(|_| path.starts_with("release.")))
        };
        let mut next = self.clone();
        for (field, path) in CONTEXT_PATHS {
            if let Some(v) = lookup(doc, path)?.filter(|v| !v.trim().is_empty()) {
                next.put(field, v, declared(path))?;
            }
        }
        match doc.get("tags") {
            None | Some(Value::Null) => {}
            Some(v) => {
                let tags = tags_from_value(v)?;
                if !tags.is_empty() {
                    next.put_tags(tags, declared("tags"))?;
                }
            }
        }
        next.run_context_json = Some(raw.to_string());
        *self = next;
        Ok(())
    }

    /// Applies every value `top` has over this one, keeping `top`'s sources. Tags merge,
    /// with `top` winning per key; `top`'s Run Context document replaces this one's.
    pub fn overlay(&mut self, top: &RunMetadata) -> Result<(), RunError> {
        let mut next = self.clone();
        for (field, path) in CONTEXT_PATHS {
            if let Some(v) = top.get(field) {
                next.put(field, v, top.field_sources.get(path).map(String::as_str))?;
            }
        }
        if !top.tags.is_empty() {
            let mut tags = next.tags.clone();
            tags.extend(top.tags.iter().map(|(k, v)| (k.clone(), v.clone())));
            next.put_tags(tags, top.field_sources.get("tags").map(String::as_str))?;
        }
        if top.run_context_json.is_some() {
            next.run_context_json.clone_from(&top.run_context_json);
        }
        *self = next;
        Ok(())
    }

    /// Fills fields from GitHub Actions, GitLab CI or Jenkins variables. A value Reveal
    /// cannot store is skipped and returned, so that CI detection never fails a run.
    #[must_use = "report the skipped values"]
    pub fn apply_ci(&mut self, var: impl Fn(&str) -> Option<String>) -> Vec<RunError> {
        let var = |k: &str| var(k).filter(|v| !v.trim().is_empty());
        let (provider, sha, url, branch) = if var("GITHUB_RUN_ID").is_some() || var("GITHUB_SHA").is_some() {
            let url = match (var("GITHUB_SERVER_URL"), var("GITHUB_REPOSITORY"), var("GITHUB_RUN_ID")) {
                (Some(server), Some(repo), Some(run)) => Some(format!("{server}/{repo}/actions/runs/{run}")),
                _ => None,
            };
            ("github", var("GITHUB_SHA"), url, var("GITHUB_REF_NAME"))
        } else if var("CI_COMMIT_SHA").is_some() || var("CI_PIPELINE_URL").is_some() {
            ("gitlab", var("CI_COMMIT_SHA"), var("CI_PIPELINE_URL"), var("CI_COMMIT_REF_NAME"))
        } else if var("BUILD_NUMBER").is_some() || var("BUILD_URL").is_some() {
            let branch = var("BRANCH_NAME").or_else(|| var("GIT_BRANCH"));
            ("jenkins", var("GIT_COMMIT"), var("BUILD_URL"), branch)
        } else {
            return Vec::new();
        };
        [
            ("ci_provider", Some(provider.to_string())),
            ("git_sha", sha),
            ("ci_build_url", url),
            ("branch", branch),
        ]
        .into_iter()
        .filter_map(|(field, value)| self.set(field, &value?, "ci").err())
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn set_trims_records_the_source_and_clears_on_empty() {
        let mut m = RunMetadata::default();
        m.set("project", "  checkout ", "flag").unwrap();
        assert_eq!(m.get("project"), Some("checkout"));
        assert_eq!(m.field_sources["project"], "flag");
        m.set("release_version", "1", "flag").unwrap();
        m.set("environment", "lab", "flag").unwrap();
        m.set("ci_build_url", "https://ci/1", "flag").unwrap();
        for path in ["release.version", "environment.name", "ci.url"] {
            assert_eq!(m.field_sources[path], "flag", "{path}");
        }
        m.set("project", "", "manual").unwrap();
        assert_eq!(m.get("project"), None);
        assert_eq!(m.field_sources["project"], "manual");
        assert!(m.set("nope", "x", "flag").unwrap_err().to_string().contains("nope"));
    }

    #[test]
    fn overlay_keeps_the_top_values_and_sources() {
        let mut base = RunMetadata::default();
        base.set("project", "base", "flag").unwrap();
        base.set("scenario", "keep", "ci").unwrap();
        base.set_tags_json(r#"{"a":"1","b":"1"}"#, "ci").unwrap();
        let mut top = RunMetadata::default();
        top.apply_context(r#"{"schema":"perfsage.run-context/1.0","run_id":"r","project":"top","release":{"version":"2","source":"probe"}}"#, None)
            .unwrap();
        top.set_tags_json(r#"{"b":"2"}"#, "flag").unwrap();
        base.overlay(&top).unwrap();
        assert_eq!(
            (base.get("project"), base.get("scenario"), base.get("release_version")),
            (Some("top"), Some("keep"), Some("2"))
        );
        assert_eq!(base.field_sources.get("project"), None, "the document did not say");
        assert_eq!(base.field_sources["scenario"], "ci");
        assert_eq!(base.field_sources["release.version"], "probe");
        assert_eq!((base.tags["a"].as_str(), base.tags["b"].as_str()), ("1", "2"));
        assert_eq!(base.field_sources["tags"], "flag");
        assert!(base.run_context_json.as_deref().unwrap().contains("\"run_id\":\"r\""));
    }

    #[test]
    fn values_are_validated() {
        let mut m = RunMetadata::default();
        let long = "x".repeat(201);
        let e = m.set("project", &long, "flag").unwrap_err().to_string();
        assert!(e.contains("project") && e.contains("200") && e.contains("201"), "{e}");
        assert!(m.set("branch", "a\nb", "flag").is_err());
        let e = m.set("ci_build_url", "javascript:alert(1)", "flag").unwrap_err().to_string();
        assert!(e.contains("http"), "{e}");
        assert_eq!(m, RunMetadata::default(), "rejected values leave no trace");
    }

    #[test]
    fn tags_must_be_a_string_map() {
        let mut m = RunMetadata::default();
        m.set_tags_json(r#"{"team":"pay","nightly":""}"#, "flag").unwrap();
        assert_eq!(m.tags["team"], "pay");
        assert_eq!(m.field_sources["tags"], "flag");
        for bad in [r#"{"a":1}"#, r#"["a"]"#, "nope", r#"{"":"v"}"#] {
            assert!(m.set_tags_json(bad, "flag").is_err(), "{bad}");
        }
        assert_eq!(parse_tag("k=v=w").unwrap(), ("k".to_string(), "v=w".to_string()));
        assert!(parse_tag("novalue").unwrap_err().to_string().contains("novalue"));
    }

    #[test]
    fn a_run_context_document_fills_fields_and_is_kept_verbatim() {
        let raw = r#"{"schema":"perfsage.run-context/1.0","run_id":"01J","project":"checkout","scenario":"peak",
            "release":{"version":"1.4.3","git_sha":"abc","source":"probe"},
            "environment":{"name":"lab","testbed_fingerprint":"sha256:2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae"},
            "ci":{"provider":"github","url":"https://ci/1","branch":"main"},
            "tags":{"nightly":"yes"},"field_sources":{"release.version":"probe"},"extra":{"kept":1}}"#;
        let mut m = RunMetadata::default();
        m.apply_context(raw, None).unwrap();
        assert_eq!(m.run_context_json.as_deref(), Some(raw));
        for (field, value) in [
            ("run_id", "01J"),
            ("project", "checkout"),
            ("scenario", "peak"),
            ("release_version", "1.4.3"),
            ("git_sha", "abc"),
            ("environment", "lab"),
            (
                "testbed_fingerprint",
                "sha256:2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae",
            ),
            ("ci_provider", "github"),
            ("ci_build_url", "https://ci/1"),
            ("branch", "main"),
        ] {
            assert_eq!(m.get(field), Some(value), "{field}");
        }
        assert_eq!(m.tags["nightly"], "yes");
        // The document's own entry, else `release.source` for release fields, else nothing.
        assert_eq!(m.field_sources["release.version"], "probe");
        assert_eq!(m.field_sources["release.git_sha"], "probe");
        assert_eq!(m.field_sources.len(), 2, "{:?}", m.field_sources);
    }

    #[test]
    fn a_document_value_replaces_the_source_of_what_it_overrides() {
        let mut m = RunMetadata::default();
        assert!(m.apply_ci(env(&[("GITHUB_SHA", "s1"), ("GITHUB_REF_NAME", "main")])).is_empty());
        m.apply_context(
            r#"{"schema":"perfsage.run-context/1.0","run_id":"r","project":"p","ci":{"branch":"rel"},
                "field_sources":{"project":"signalpilot","ci.branch":"guessed"}}"#,
            None,
        )
        .unwrap();
        assert_eq!(m.field_sources["project"], "signalpilot");
        assert!(!m.field_sources.contains_key("ci.branch"), "not an allowed source: {:?}", m.field_sources);
        assert_eq!(m.field_sources["release.git_sha"], "ci");
    }

    #[test]
    fn testbed_fingerprints_follow_the_contract_pattern() {
        let mut m = RunMetadata::default();
        let good = format!("sha256:{}", "0a".repeat(32));
        m.set("testbed_fingerprint", &good, "flag").unwrap();
        for bad in ["sha256:aa", &good.to_uppercase(), &format!("md5:{}", "0a".repeat(32))] {
            let e = m.set("testbed_fingerprint", bad, "flag").unwrap_err().to_string();
            assert!(e.contains("sha256:"), "{e}");
        }
    }

    #[test]
    fn bad_run_context_documents_are_rejected() {
        let huge = format!(r#"{{"x":"{}"}}"#, "y".repeat(70_000));
        let long = format!(
            r#"{{"schema":"perfsage.run-context/1.0","run_id":"r","project":"{}"}}"#,
            "p".repeat(201)
        );
        for (raw, needle) in [
            ("[1]", "object"),
            ("{", "JSON"),
            (r#"{"schema":"perfsage.run-context/2.0"}"#, "2.0"),
            (r#"{"run_id":"r","project":"p"}"#, "schema"),
            (r#"{"schema":"perfsage.run-context/1.x","run_id":"r","project":"p"}"#, "1.x"),
            (r#"{"schema":"perfsage.run-context/1.01","run_id":"r","project":"p"}"#, "1.01"),
            (r#"{"schema":"perfsage.run-context/1.0","project":"p"}"#, "run_id"),
            (r#"{"schema":"perfsage.run-context/1.0","run_id":"r","project":""}"#, "project"),
            (
                r#"{"schema":"perfsage.run-context/1.2","run_id":"r","project":"p","release":{"version":7}}"#,
                "release.version",
            ),
            (
                r#"{"schema":"perfsage.run-context/1.0","run_id":"r","project":"p","environment":"prod"}"#,
                "environment",
            ),
            (long.as_str(), "at most 200"),
            (huge.as_str(), "65536"),
        ] {
            let mut m = RunMetadata::default();
            let e = m.apply_context(raw, None).unwrap_err().to_string();
            assert!(e.contains(needle), "{needle}: {e}");
            assert_eq!(m, RunMetadata::default());
        }
    }

    #[test]
    fn ci_variables_are_captured_per_provider() {
        let captured = |vars| {
            let mut m = RunMetadata::default();
            assert!(m.apply_ci(env(vars)).is_empty());
            m
        };
        let m = captured(&[
            ("GITHUB_SHA", "s1"),
            ("GITHUB_REF_NAME", "main"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "o/r"),
            ("GITHUB_RUN_ID", "9"),
        ]);
        assert_eq!(m.get("ci_provider"), Some("github"));
        assert_eq!(m.get("git_sha"), Some("s1"));
        assert_eq!(m.get("branch"), Some("main"));
        assert_eq!(m.get("ci_build_url"), Some("https://github.com/o/r/actions/runs/9"));
        assert_eq!(m.field_sources["release.git_sha"], "ci");

        let m = captured(&[
            ("CI_COMMIT_SHA", "s2"),
            ("CI_PIPELINE_URL", "https://gl/p/1"),
            ("CI_COMMIT_REF_NAME", "dev"),
        ]);
        assert_eq!((m.get("ci_provider"), m.get("git_sha")), (Some("gitlab"), Some("s2")));
        assert_eq!((m.get("ci_build_url"), m.get("branch")), (Some("https://gl/p/1"), Some("dev")));

        let m = captured(&[("BUILD_NUMBER", "4"), ("BUILD_URL", "http://j/4/"), ("GIT_COMMIT", "s3")]);
        assert_eq!((m.get("ci_provider"), m.get("git_sha")), (Some("jenkins"), Some("s3")));

        let m = captured(&[("GIT_COMMIT", "local-only")]);
        assert_eq!(m, RunMetadata::default(), "a commit variable alone is not a CI run");
    }

    #[test]
    fn jenkins_branch_comes_from_branch_name_then_git_branch() {
        for (vars, branch) in [
            (&[("BUILD_NUMBER", "1"), ("BRANCH_NAME", "main"), ("GIT_BRANCH", "origin/x")][..], "main"),
            (&[("BUILD_NUMBER", "1"), ("GIT_BRANCH", "origin/dev")][..], "origin/dev"),
        ] {
            let mut m = RunMetadata::default();
            assert!(m.apply_ci(env(vars)).is_empty());
            assert_eq!(m.get("branch"), Some(branch));
        }
    }

    #[test]
    fn an_invalid_ci_value_is_skipped_and_reported() {
        let mut m = RunMetadata::default();
        let skipped = m.apply_ci(env(&[("BUILD_URL", "jenkins/job/4"), ("GIT_COMMIT", "s3")]));
        assert_eq!(m.get("ci_build_url"), None);
        assert_eq!((m.get("git_sha"), m.get("ci_provider")), (Some("s3"), Some("jenkins")));
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].to_string().contains("jenkins/job/4"), "{}", skipped[0]);
    }
}
