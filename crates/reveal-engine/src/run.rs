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

/// Where each text field lives in a Run Context document.
const CONTEXT_PATHS: [(&str, &str); 10] = [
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
        return Err(invalid(field, format!("at most {max} characters, got {n}")));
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
        let value = value.trim();
        check_text(field, value, max_chars(field))?;
        if field == "ci_build_url"
            && !value.is_empty()
            && !(value.starts_with("http://") || value.starts_with("https://"))
        {
            return Err(invalid(field, format!("must be an http(s) URL, got {value:?}")));
        }
        let slot = self.slot(field).ok_or_else(|| invalid(field, "unknown metadata field"))?;
        *slot = (!value.is_empty()).then(|| value.to_string());
        self.field_sources.insert(field.to_string(), source.to_string());
        Ok(())
    }

    /// Replaces the tags.
    pub fn set_tags(&mut self, tags: BTreeMap<String, String>, source: &str) -> Result<(), RunError> {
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
        self.field_sources.insert("tags".into(), source.to_string());
        Ok(())
    }

    pub fn set_tags_json(&mut self, raw: &str, source: &str) -> Result<(), RunError> {
        let v: Value = serde_json::from_str(raw)
            .map_err(|e| invalid("tags", format!("not valid JSON ({e}): {raw:?}")))?;
        self.set_tags(tags_from_value(&v)?, source)
    }

    /// Stores a Run Context document and fills the fields it names. Unless `source` is
    /// given, each field keeps the document's own `field_sources` entry, else `run_context`.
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
        if let Some(schema) = lookup(doc, "schema")? {
            let major_one =
                schema.strip_prefix(SCHEMA_PREFIX).is_some_and(|v| v == "1" || v.starts_with("1."));
            if !major_one {
                return Err(invalid(
                    "run_context",
                    format!("unsupported schema {schema:?}; this build reads {SCHEMA_PREFIX}1.x"),
                ));
            }
        }
        let declared = |path: &str| {
            source.unwrap_or_else(|| {
                doc.get("field_sources")
                    .and_then(|s| s.get(path))
                    .and_then(Value::as_str)
                    .unwrap_or("run_context")
            })
        };
        let mut next = self.clone();
        for (field, path) in CONTEXT_PATHS {
            if let Some(v) = lookup(doc, path)?.filter(|v| !v.trim().is_empty()) {
                next.set(field, v, declared(path))?;
            }
        }
        match doc.get("tags") {
            None | Some(Value::Null) => {}
            Some(v) => {
                let tags = tags_from_value(v)?;
                if !tags.is_empty() {
                    next.set_tags(tags, declared("tags"))?;
                }
            }
        }
        next.run_context_json = Some(raw.to_string());
        next.field_sources.insert("run_context_json".into(), source.unwrap_or("run_context").into());
        *self = next;
        Ok(())
    }

    /// Fills fields from GitHub Actions, GitLab CI or Jenkins variables.
    pub fn apply_ci(&mut self, var: impl Fn(&str) -> Option<String>) -> Result<(), RunError> {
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
            ("jenkins", var("GIT_COMMIT"), var("BUILD_URL"), None)
        } else {
            return Ok(());
        };
        for (field, value) in [
            ("ci_provider", Some(provider.to_string())),
            ("git_sha", sha),
            ("ci_build_url", url),
            ("branch", branch),
        ] {
            if let Some(v) = value {
                self.set(field, &v, "ci")?;
            }
        }
        Ok(())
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
        m.set("project", "", "manual").unwrap();
        assert_eq!(m.get("project"), None);
        assert_eq!(m.field_sources["project"], "manual");
        assert!(m.set("nope", "x", "flag").unwrap_err().to_string().contains("nope"));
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
            "environment":{"name":"lab","testbed_fingerprint":"sha256:aa"},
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
            ("testbed_fingerprint", "sha256:aa"),
            ("ci_provider", "github"),
            ("ci_build_url", "https://ci/1"),
            ("branch", "main"),
        ] {
            assert_eq!(m.get(field), Some(value), "{field}");
        }
        assert_eq!(m.tags["nightly"], "yes");
        assert_eq!(m.field_sources["release_version"], "probe");
        assert_eq!(m.field_sources["project"], "run_context");
    }

    #[test]
    fn bad_run_context_documents_are_rejected() {
        let huge = format!(r#"{{"x":"{}"}}"#, "y".repeat(70_000));
        for (raw, needle) in [
            ("[1]", "object"),
            ("{", "JSON"),
            (r#"{"schema":"perfsage.run-context/2.0"}"#, "2.0"),
            (r#"{"release":{"version":7}}"#, "release.version"),
            (r#"{"environment":"prod"}"#, "environment"),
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
        let mut m = RunMetadata::default();
        m.apply_ci(env(&[
            ("GITHUB_SHA", "s1"),
            ("GITHUB_REF_NAME", "main"),
            ("GITHUB_SERVER_URL", "https://github.com"),
            ("GITHUB_REPOSITORY", "o/r"),
            ("GITHUB_RUN_ID", "9"),
        ]))
        .unwrap();
        assert_eq!(m.get("ci_provider"), Some("github"));
        assert_eq!(m.get("git_sha"), Some("s1"));
        assert_eq!(m.get("branch"), Some("main"));
        assert_eq!(m.get("ci_build_url"), Some("https://github.com/o/r/actions/runs/9"));
        assert_eq!(m.field_sources["git_sha"], "ci");

        let mut m = RunMetadata::default();
        m.apply_ci(env(&[
            ("CI_COMMIT_SHA", "s2"),
            ("CI_PIPELINE_URL", "https://gl/p/1"),
            ("CI_COMMIT_REF_NAME", "dev"),
        ]))
        .unwrap();
        assert_eq!((m.get("ci_provider"), m.get("git_sha")), (Some("gitlab"), Some("s2")));
        assert_eq!((m.get("ci_build_url"), m.get("branch")), (Some("https://gl/p/1"), Some("dev")));

        let mut m = RunMetadata::default();
        m.apply_ci(env(&[("BUILD_NUMBER", "4"), ("BUILD_URL", "http://j/4/"), ("GIT_COMMIT", "s3")]))
            .unwrap();
        assert_eq!((m.get("ci_provider"), m.get("git_sha")), (Some("jenkins"), Some("s3")));

        let mut m = RunMetadata::default();
        m.apply_ci(env(&[("GIT_COMMIT", "local-only")])).unwrap();
        assert_eq!(m, RunMetadata::default(), "a commit variable alone is not a CI run");
    }
}
