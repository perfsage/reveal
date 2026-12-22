//! `perfsage.yaml` 0.1 (contract `perfsage.perfsage-yaml/0.1`): the project file kept in
//! the application repository. It names the project, its scenarios and environments, and
//! holds the SLOs. It is committed, so credentials belong in environment variables named by
//! `*_env` keys; a secret-looking value is a warning, since the contract allows any extra key.
//!
//! Reveal also reads two optional keys the contract leaves open: `integrations.reveal.token_env`
//! and `environments[].version_probe.token_env`. Both send the variable's value to a URL the
//! file names, so they must not name a CI system's own credential.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const FILE_NAME: &str = "perfsage.yaml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SloMetric {
    P50,
    P90,
    P95,
    P99,
    ErrorRatePct,
    ThroughputRps,
    Apdex,
}

impl SloMetric {
    const ALL: [SloMetric; 7] = [
        SloMetric::P50,
        SloMetric::P90,
        SloMetric::P95,
        SloMetric::P99,
        SloMetric::ErrorRatePct,
        SloMetric::ThroughputRps,
        SloMetric::Apdex,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SloMetric::P50 => "p50",
            SloMetric::P90 => "p90",
            SloMetric::P95 => "p95",
            SloMetric::P99 => "p99",
            SloMetric::ErrorRatePct => "error_rate_pct",
            SloMetric::ThroughputRps => "throughput_rps",
            SloMetric::Apdex => "apdex",
        }
    }

    /// The quantile of a percentile metric.
    pub fn quantile(self) -> Option<f64> {
        match self {
            SloMetric::P50 => Some(0.50),
            SloMetric::P90 => Some(0.90),
            SloMetric::P95 => Some(0.95),
            SloMetric::P99 => Some(0.99),
            _ => None,
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            SloMetric::ErrorRatePct => "%",
            SloMetric::ThroughputRps => "req/s",
            SloMetric::Apdex => "",
            _ => "ms",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Comparison {
    Lte,
    Gte,
}

impl Comparison {
    pub fn as_str(self) -> &'static str {
        match self {
            Comparison::Lte => "lte",
            Comparison::Gte => "gte",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Comparison::Lte => "≤",
            Comparison::Gte => "≥",
        }
    }

    pub fn holds(self, value: f64, threshold: f64) -> bool {
        match self {
            Comparison::Lte => value <= threshold,
            Comparison::Gte => value >= threshold,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PercentileMethod {
    NearestRank,
    Linear,
    Ddsketch,
}

impl PercentileMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            PercentileMethod::NearestRank => "nearest-rank",
            PercentileMethod::Linear => "linear",
            PercentileMethod::Ddsketch => "ddsketch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SloWindow {
    SteadyState,
    Full,
}

impl SloWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            SloWindow::SteadyState => "steady-state",
            SloWindow::Full => "full",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Slo {
    pub name: String,
    /// Transaction name, or `*` for the whole run.
    pub label: String,
    pub metric: SloMetric,
    pub threshold: f64,
    pub comparison: Comparison,
    pub percentile_method: Option<PercentileMethod>,
    pub window: SloWindow,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Scenario {
    pub name: String,
    pub tool: Option<String>,
    /// The declared load profile, as written.
    pub load_profile: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VersionProbe {
    pub url: String,
    pub json_path: String,
    /// Environment variable holding a bearer token for the probe.
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Environment {
    pub name: String,
    pub base_url: Option<String>,
    /// `k8s` as written (context, namespace, workloads).
    pub k8s: Option<Value>,
    pub version_probe: Option<VersionProbe>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RevealIntegration {
    pub url: String,
    /// Environment variable holding the Reveal API token.
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectFile {
    pub project: String,
    pub scenarios: Vec<Scenario>,
    pub environments: Vec<Environment>,
    pub slos: Vec<Slo>,
    pub reveal: Option<RevealIntegration>,
    /// `perfsage.yaml#sha256:<hex>` of the file as read, for Run Context `slo_ref`.
    pub slo_ref: String,
    /// Keys Reveal does not recognise, as paths (`x_` extensions excluded). Usually typos.
    pub unknown_keys: Vec<String>,
    /// Secret-looking values, `path: why` (the file is committed to the repository).
    pub warnings: Vec<String>,
}

impl ProjectFile {
    pub fn scenario(&self, name: &str) -> Option<&Scenario> {
        self.scenarios.iter().find(|s| s.name == name)
    }
    pub fn environment(&self, name: &str) -> Option<&Environment> {
        self.environments.iter().find(|e| e.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path}: {reason}")]
pub struct ProjectError {
    /// Where in the file, e.g. `slos[0].threshold`; `(document)` for the whole file.
    pub path: String,
    pub reason: String,
}

fn err(path: &str, reason: impl Into<String>) -> ProjectError {
    ProjectError { path: path.to_string(), reason: reason.into() }
}

fn join(parent: &str, key: &str) -> String {
    if parent.is_empty() {
        key.to_string()
    } else {
        format!("{parent}.{key}")
    }
}

/// Keys whose value is a secret by name.
fn is_secret_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "token"
            | "password"
            | "passwd"
            | "secret"
            | "api_key"
            | "apikey"
            | "private_key"
            | "client_secret"
            | "authorization"
            | "webhook_url"
    ) || k.ends_with("_token")
        || k.ends_with("_password")
        || k.ends_with("_secret")
}

fn is_env_name(v: &str) -> bool {
    let mut chars = v.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Credentials carried in a URL: `user:password@` or a token-like query parameter.
fn url_credentials(url: &str) -> Option<&'static str> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Some("a user name or password before @");
    }
    let query = url.split_once('?').map(|(_, q)| q.split('#').next().unwrap_or(""))?;
    query
        .split('&')
        .filter_map(|pair| pair.split('=').next())
        .any(|name| {
            let n = name.to_ascii_lowercase();
            is_secret_key(&n) || matches!(n.as_str(), "key" | "sig" | "signature" | "code")
        })
        .then_some("a token-like query parameter")
}

/// Secret-looking keys and credentials in URLs anywhere in the document, extension keys
/// included, as `path: why`.
fn secret_warnings(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (key, child) in map {
                let at = join(path, key);
                if is_secret_key(key) && !child.is_null() {
                    out.push(format!(
                        "{at}: looks like a secret, and perfsage.yaml is committed to the repository; put the value in \
                         an environment variable and give its name in {key}_env"
                    ));
                }
                if key.ends_with("_env") && !child.as_str().is_some_and(is_env_name) {
                    out.push(format!(
                        "{at}: should be an environment variable name (letters, digits and _, not starting with a \
                         digit), got {child}"
                    ));
                }
                if key == "url" || key.ends_with("_url") {
                    if let Some(why) = child.as_str().and_then(url_credentials) {
                        out.push(format!(
                            "{at}: the URL carries credentials ({why}); keep them in an environment variable instead"
                        ));
                    }
                }
                secret_warnings(child, &at, out);
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                secret_warnings(item, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

/// Credentials a CI system gives every job; a repository-controlled file must not send them on.
fn is_ci_credential(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    matches!(n.as_str(), "GITHUB_TOKEN" | "GH_TOKEN" | "CI_JOB_TOKEN")
        || n.starts_with("ACTIONS_")
        || n.starts_with("CI_JOB_JWT")
}

/// An object node with path-aware accessors.
struct Node<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Node<'a> {
    fn of(v: &'a Value, path: &str) -> Result<Node<'a>, ProjectError> {
        match v {
            Value::Object(map) => Ok(Node { map, path: path.to_string() }),
            other => Err(err(path, format!("must be a mapping, got {other}"))),
        }
    }

    fn at(&self, key: &str) -> String {
        join(&self.path, key)
    }

    fn get(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    /// Keys outside `known`, skipping `x_` extensions.
    fn unknown(&self, known: &[&str], out: &mut Vec<String>) {
        for key in self.map.keys() {
            if !known.contains(&key.as_str()) && !key.starts_with("x_") {
                out.push(self.at(key));
            }
        }
    }

    fn string(&self, key: &str) -> Result<Option<String>, ProjectError> {
        match self.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(other) => Err(err(&self.at(key), format!("must be a string, got {other}"))),
        }
    }

    fn required(&self, key: &str) -> Result<String, ProjectError> {
        match self.string(key)? {
            Some(s) if !s.trim().is_empty() => Ok(s),
            Some(_) => Err(err(&self.at(key), "must not be empty")),
            None => Err(err(&self.at(key), "is required")),
        }
    }

    fn list(&self, key: &str) -> Result<Vec<(String, &'a Value)>, ProjectError> {
        match self.get(key) {
            None => Ok(Vec::new()),
            Some(Value::Array(items)) => {
                Ok(items.iter().enumerate().map(|(i, v)| (format!("{}[{i}]", self.at(key)), v)).collect())
            }
            Some(other) => Err(err(&self.at(key), format!("must be a list, got {other}"))),
        }
    }

    fn one_of<T: Copy>(&self, key: &str, options: &[(&str, T)]) -> Result<Option<T>, ProjectError> {
        let Some(s) = self.string(key)? else { return Ok(None) };
        options.iter().find(|(name, _)| *name == s).map(|(_, v)| Some(*v)).ok_or_else(|| {
            let names: Vec<&str> = options.iter().map(|(n, _)| *n).collect();
            err(&self.at(key), format!("must be one of {}, got {s:?}", names.join(", ")))
        })
    }

    fn object(&self, key: &str) -> Result<Option<Node<'a>>, ProjectError> {
        self.get(key).map(|v| Node::of(v, &self.at(key))).transpose()
    }

    /// Like [`one_of`](Self::one_of); an explicit `null` is an error, as the contract has no null.
    fn one_of_not_null<T: Copy>(&self, key: &str, options: &[(&str, T)]) -> Result<Option<T>, ProjectError> {
        if self.map.get(key).is_some_and(Value::is_null) {
            let names: Vec<&str> = options.iter().map(|(n, _)| *n).collect();
            return Err(err(
                &self.at(key),
                format!("must be one of {} or left out, got null", names.join(", ")),
            ));
        }
        self.one_of(key, options)
    }

    /// An environment variable name whose value Reveal sends to `purpose`.
    fn env_var(&self, key: &str, purpose: &str) -> Result<Option<String>, ProjectError> {
        let Some(name) = self.string(key)? else { return Ok(None) };
        if !is_env_name(&name) {
            return Err(err(
                &self.at(key),
                format!(
                    "must be an environment variable name (letters, digits and _, not starting with a digit), \
                     got {name:?}"
                ),
            ));
        }
        if is_ci_credential(&name) {
            return Err(err(
                &self.at(key),
                format!(
                    "names {name}, a credential the CI system gives every job; anyone who can change \
                     perfsage.yaml could send it to {purpose}. Store a token for that service in its own variable"
                ),
            ));
        }
        Ok(Some(name))
    }
}

const TOOLS: [&str; 6] = ["jmeter", "k6", "locust", "gatling", "generic", "other"];

fn check_version(v: Option<&Value>) -> Result<(), ProjectError> {
    match v {
        None => Err(err("version", "is required; this build reads version 0.1")),
        Some(Value::String(s)) if s == "0.1" => Ok(()),
        Some(Value::Number(n)) if n.as_f64() == Some(0.1) => Ok(()),
        Some(other) => Err(err("version", format!("unsupported version {other}; this build reads 0.1"))),
    }
}

fn parse_slo(v: &Value, path: &str, unknown: &mut Vec<String>) -> Result<Slo, ProjectError> {
    let n = Node::of(v, path)?;
    n.unknown(
        &["name", "label", "metric", "threshold", "comparison", "percentile_method", "window"],
        unknown,
    );
    let name = n.required("name")?;
    let label = n.required("label")?;
    let metrics: Vec<(&str, SloMetric)> = SloMetric::ALL.iter().map(|m| (m.as_str(), *m)).collect();
    let metric = n.one_of("metric", &metrics)?.ok_or_else(|| err(&n.at("metric"), "is required"))?;
    let threshold = match n.get("threshold") {
        None => return Err(err(&n.at("threshold"), "is required")),
        Some(t) => t
            .as_f64()
            .filter(|f| f.is_finite())
            .ok_or_else(|| err(&n.at("threshold"), format!("must be a number, got {t}")))?,
    };
    let max = match metric {
        SloMetric::ErrorRatePct => Some(100.0),
        SloMetric::Apdex => Some(1.0),
        _ => None,
    };
    if threshold < 0.0 || max.is_some_and(|m| threshold > m) {
        let range = max.map_or_else(|| "0 or more".to_string(), |m| format!("between 0 and {m}"));
        return Err(err(
            &n.at("threshold"),
            format!("must be {range} for {}, got {threshold}", metric.as_str()),
        ));
    }
    let comparison = n
        .one_of("comparison", &[("lte", Comparison::Lte), ("gte", Comparison::Gte)])?
        .ok_or_else(|| err(&n.at("comparison"), "is required (lte or gte)"))?;
    let percentile_method = n.one_of_not_null(
        "percentile_method",
        &[
            ("nearest-rank", PercentileMethod::NearestRank),
            ("linear", PercentileMethod::Linear),
            ("ddsketch", PercentileMethod::Ddsketch),
        ],
    )?;
    if metric.quantile().is_some() && percentile_method.is_none() {
        return Err(err(
            &n.at("percentile_method"),
            format!("is required for {} (nearest-rank, linear or ddsketch)", metric.as_str()),
        ));
    }
    let window = n
        .one_of_not_null("window", &[("steady-state", SloWindow::SteadyState), ("full", SloWindow::Full)])?
        .unwrap_or(SloWindow::SteadyState);
    Ok(Slo { name, label, metric, threshold, comparison, percentile_method, window })
}

fn parse_environment(v: &Value, path: &str, unknown: &mut Vec<String>) -> Result<Environment, ProjectError> {
    let n = Node::of(v, path)?;
    n.unknown(&["name", "base_url", "k8s", "version_probe"], unknown);
    let k8s = n.object("k8s")?;
    if let Some(k) = &k8s {
        k.unknown(&["context", "namespace", "workloads"], unknown);
    }
    let version_probe = match n.object("version_probe")? {
        None => None,
        Some(p) => {
            p.unknown(&["url", "json_path", "token_env"], unknown);
            let url = p.required("url")?;
            let token_env = p.env_var("token_env", &url)?;
            Some(VersionProbe { url, json_path: p.required("json_path")?, token_env })
        }
    };
    Ok(Environment {
        name: n.required("name")?,
        base_url: n.string("base_url")?,
        k8s: k8s.map(|k| Value::Object(k.map.clone())),
        version_probe,
    })
}

fn parse_scenario(v: &Value, path: &str, unknown: &mut Vec<String>) -> Result<Scenario, ProjectError> {
    let n = Node::of(v, path)?;
    n.unknown(&["name", "description", "tool", "plan", "load_profile"], unknown);
    let tools: Vec<(&str, &str)> = TOOLS.iter().map(|t| (*t, *t)).collect();
    let tool = n.one_of("tool", &tools)?.map(str::to_string);
    let load_profile = n.object("load_profile")?;
    if let Some(lp) = &load_profile {
        lp.unknown(
            &["declared_model", "executor", "target_users", "target_rps", "ramp_up_s", "steady_s"],
            unknown,
        );
    }
    Ok(Scenario {
        name: n.required("name")?,
        tool,
        load_profile: load_profile.map(|lp| Value::Object(lp.map.clone())),
    })
}

fn parse_integrations(
    n: &Node<'_>,
    unknown: &mut Vec<String>,
) -> Result<Option<RevealIntegration>, ProjectError> {
    n.unknown(&["reveal", "signalpilot", "notify"], unknown);
    if let Some(sp) = n.object("signalpilot")? {
        sp.unknown(&["namespace", "prometheus_url"], unknown);
    }
    for (path, item) in n.list("notify")? {
        let item = Node::of(item, &path)?;
        for literal in ["url", "webhook_url"] {
            if item.get(literal).is_some() {
                return Err(err(
                    &item.at(literal),
                    "a webhook URL is a secret; name the environment variable that holds it in url_env",
                ));
            }
        }
        item.unknown(&["kind", "url_env"], unknown);
        item.one_of("kind", &[("slack", ()), ("google_chat", ()), ("webhook", ())])?
            .ok_or_else(|| err(&item.at("kind"), "is required (slack, google_chat or webhook)"))?;
        item.required("url_env")?;
        item.env_var("url_env", "the notification webhook")?;
    }
    match n.object("reveal")? {
        None => Ok(None),
        Some(r) => {
            r.unknown(&["url", "token_env"], unknown);
            let url = r.required("url")?;
            let token_env = r.env_var("token_env", &url)?;
            Ok(Some(RevealIntegration { url, token_env }))
        }
    }
}

/// Parses and validates a `perfsage.yaml` document.
pub fn parse(text: &str) -> Result<ProjectFile, ProjectError> {
    let doc: Value =
        serde_yaml::from_str(text).map_err(|e| err("(document)", format!("not valid YAML: {e}")))?;
    let root = Node::of(&doc, "").map_err(|e| err("(document)", e.reason))?;
    let mut warnings = Vec::new();
    secret_warnings(&doc, "", &mut warnings);
    check_version(root.get("version"))?;
    let mut unknown = Vec::new();
    root.unknown(&["version", "project", "scenarios", "environments", "slos", "integrations"], &mut unknown);
    let project = root.required("project")?;

    let mut scenarios: Vec<Scenario> = Vec::new();
    for (path, v) in root.list("scenarios")? {
        let s = parse_scenario(v, &path, &mut unknown)?;
        if scenarios.iter().any(|o| o.name == s.name) {
            return Err(err(&format!("{path}.name"), format!("scenario {:?} is defined twice", s.name)));
        }
        scenarios.push(s);
    }
    let mut environments: Vec<Environment> = Vec::new();
    for (path, v) in root.list("environments")? {
        let e = parse_environment(v, &path, &mut unknown)?;
        if environments.iter().any(|o| o.name == e.name) {
            return Err(err(&format!("{path}.name"), format!("environment {:?} is defined twice", e.name)));
        }
        environments.push(e);
    }
    let slos = root
        .list("slos")?
        .into_iter()
        .map(|(path, v)| parse_slo(v, &path, &mut unknown))
        .collect::<Result<Vec<_>, _>>()?;
    let reveal = match root.object("integrations")? {
        Some(i) => parse_integrations(&i, &mut unknown)?,
        None => None,
    };
    let digest: String = Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    Ok(ProjectFile {
        project,
        scenarios,
        environments,
        slos,
        reveal,
        slo_ref: format!("{FILE_NAME}#sha256:{digest}"),
        unknown_keys: unknown,
        warnings,
    })
}

/// The value at a simple JSON path (`$.a.b[0]`, `a.b`, `$['a']`) as text. Strings are
/// returned as they are, numbers and booleans as written; anything else is an error.
pub fn json_path_text(doc: &Value, path: &str) -> Result<String, String> {
    let mut rest = path.trim().strip_prefix('$').unwrap_or(path.trim());
    let mut node = doc;
    let mut walked = String::from("$");
    while !rest.is_empty() {
        let (step, next): (Result<&str, usize>, &str) = if let Some(r) = rest.strip_prefix("['") {
            let end = r.find("']").ok_or_else(|| format!("unterminated ['…'] in JSON path {path:?}"))?;
            (Ok(&r[..end]), &r[end + 2..])
        } else if let Some(r) = rest.strip_prefix('[') {
            let end = r.find(']').ok_or_else(|| format!("unterminated […] in JSON path {path:?}"))?;
            let index = r[..end]
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("{:?} is not an array index in JSON path {path:?}", &r[..end]))?;
            (Err(index), &r[end + 1..])
        } else {
            let r = rest.strip_prefix('.').unwrap_or(rest);
            let end = r.find(['.', '[']).unwrap_or(r.len());
            if end == 0 {
                return Err(format!("empty key in JSON path {path:?}"));
            }
            (Ok(&r[..end]), &r[end..])
        };
        node = match step {
            Ok(key) => {
                walked.push_str(&format!(".{key}"));
                node.get(key).ok_or_else(|| format!("{walked} is missing (JSON path {path:?})"))?
            }
            Err(index) => {
                walked.push_str(&format!("[{index}]"));
                node.get(index).ok_or_else(|| format!("{walked} is missing (JSON path {path:?})"))?
            }
        };
        rest = next;
    }
    match node {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Err(format!("{walked} is null (JSON path {path:?})")),
        Value::Array(_) => Err(format!("{walked} is an array, not a value (JSON path {path:?})")),
        Value::Object(_) => Err(format!("{walked} is an object, not a value (JSON path {path:?})")),
    }
}
