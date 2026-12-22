//! `perfsage.yaml`: the contract's fixtures, defaults and the rules that keep secrets out.

use reveal_engine::project::{self, Comparison, PercentileMethod, SloMetric, SloWindow};
use std::path::{Path, PathBuf};

fn fixtures(kind: &str) -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/perfsage-yaml").join(kind);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    files.sort();
    assert!(!files.is_empty(), "no fixtures in {}", dir.display());
    files
}

#[test]
fn every_valid_contract_fixture_parses() {
    for path in fixtures("valid") {
        let text = std::fs::read_to_string(&path).unwrap();
        let p = project::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(p.project, "checkout", "{}", path.display());
    }
}

#[test]
fn every_invalid_contract_fixture_is_rejected_with_its_path() {
    let expected = [
        ("notify-inline-url.yaml", "integrations.notify[0].url"),
        ("notify-url-in-url-env.yaml", "integrations.notify[0].url_env"),
        ("percentile-without-method.yaml", "slos[0].percentile_method"),
        ("unknown-slo-metric.yaml", "slos[0].metric"),
        ("unsupported-version.yaml", "version"),
    ];
    let files = fixtures("invalid");
    assert_eq!(files.len(), expected.len());
    for path in files {
        let name = path.file_name().unwrap().to_str().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let e = project::parse(&text).expect_err(name);
        let (_, at) =
            expected.iter().find(|(f, _)| *f == name).unwrap_or_else(|| panic!("unexpected {name}"));
        assert_eq!(e.path, *at, "{name}: {e}");
    }
}

#[test]
fn the_full_fixture_maps_every_field() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/perfsage-yaml/valid/full.yaml");
    let text = std::fs::read_to_string(dir).unwrap();
    let p = project::parse(&text).unwrap();
    assert_eq!(p.scenarios.len(), 1);
    assert_eq!(p.scenarios[0].name, "peak-500u");
    assert_eq!(p.scenarios[0].tool.as_deref(), Some("jmeter"));
    assert_eq!(p.scenarios[0].load_profile.as_ref().unwrap()["target_users"], 500);
    let env = &p.environments[0];
    assert_eq!(env.name, "perf-lab-2");
    assert_eq!(env.base_url.as_deref(), Some("https://checkout.perf.example.com"));
    assert_eq!(env.k8s.as_ref().unwrap()["namespace"], "shop");
    let probe = env.version_probe.as_ref().unwrap();
    assert_eq!(
        (probe.url.as_str(), probe.json_path.as_str()),
        ("https://checkout.perf.example.com/actuator/info", "$.build.version")
    );
    assert_eq!(p.slos.len(), 5);
    let s = &p.slos[0];
    assert_eq!((s.name.as_str(), s.label.as_str()), ("checkout-p95", "POST /checkout"));
    assert_eq!((s.metric, s.threshold, s.comparison), (SloMetric::P95, 800.0, Comparison::Lte));
    assert_eq!(
        (s.percentile_method, s.window),
        (Some(PercentileMethod::NearestRank), SloWindow::SteadyState)
    );
    assert_eq!(p.slos[1].window, SloWindow::Full);
    assert_eq!(p.slos[2].window, SloWindow::SteadyState, "window defaults to steady-state");
    assert_eq!(p.slos[3].comparison, Comparison::Gte);
    assert_eq!(p.reveal.as_ref().unwrap().url, "https://reveal.example.com");
    assert!(p.slo_ref.starts_with("perfsage.yaml#sha256:") && p.slo_ref.len() == 21 + 64, "{}", p.slo_ref);
    assert!(p.unknown_keys.is_empty(), "{:?}", p.unknown_keys);
}

#[test]
fn unknown_keys_are_reported_except_extensions() {
    let p = project::parse("version: 0.1\nproject: p\nslo:\n  - name: x\nx_mine: 1\nenvironments:\n  - name: e\n    baseurl: http://x\n").unwrap();
    assert_eq!(p.unknown_keys, ["slo", "environments[0].baseurl"]);
}

#[test]
fn secret_looking_values_are_warned_about_since_the_contract_allows_them() {
    for (yaml, at, needle) in [
        ("integrations:\n  reveal:\n    url: https://r\n    token: rvl_abc_def\n", "integrations.reveal.token", "token_env"),
        ("environments:\n  - name: e\n    version_probe:\n      url: https://x/info\n      json_path: v\n      password: hunter2\n", "environments[0].version_probe.password", "environment variable"),
        ("environments:\n  - name: e\n    base_url: https://user:pw@shop.example.com\n", "environments[0].base_url", "credentials"),
        ("integrations:\n  reveal:\n    url: https://r/?access_token=abc\n", "integrations.reveal.url", "credentials"),
        ("x_extra:\n  api_key: k\n", "x_extra.api_key", "environment variable"),
        ("environments:\n  - name: e\n    k8s:\n      namespace: shop\n      secret: shop-tls\n", "environments[0].k8s.secret", "environment variable"),
        ("x_jira:\n  issue_token: abc\n", "x_jira.issue_token", "environment variable"),
        ("x_jira:\n  issue_token_env: not a name\n", "x_jira.issue_token_env", "environment variable name"),
    ] {
        let text = format!("version: \"0.1\"\nproject: p\n{yaml}");
        let p = project::parse(&text).unwrap_or_else(|e| panic!("{yaml}: {e}"));
        let w = p.warnings.join("\n");
        assert!(w.contains(&format!("{at}: ")) && w.contains(needle), "{yaml}: {w}");
    }
    assert!(project::parse("version: 0.1\nproject: p\n").unwrap().warnings.is_empty());
}

#[test]
fn token_env_must_be_a_plain_variable_and_never_a_ci_credential() {
    let ok = project::parse(
        "version: 0.1\nproject: p\nintegrations:\n  reveal:\n    url: https://r\n    token_env: CI_REVEAL_TOKEN\n",
    )
    .unwrap();
    assert_eq!(ok.reveal.unwrap().token_env.as_deref(), Some("CI_REVEAL_TOKEN"));
    let reveal = |v: &str| format!("integrations:\n  reveal:\n    url: https://r\n    token_env: {v}\n");
    let probe = |v: &str| {
        format!("environments:\n  - name: e\n    version_probe:\n      url: https://x\n      json_path: v\n      token_env: {v}\n")
    };
    for (yaml, at, needle) in [
        (reveal("rvl_abc_def-1"), "integrations.reveal.token_env", "environment variable name"),
        (reveal("GITHUB_TOKEN"), "integrations.reveal.token_env", "GITHUB_TOKEN"),
        (reveal("gh_token"), "integrations.reveal.token_env", "CI"),
        (probe("GITHUB_TOKEN"), "environments[0].version_probe.token_env", "CI"),
        (probe("GH_TOKEN"), "environments[0].version_probe.token_env", "CI"),
        (probe("ACTIONS_RUNTIME_TOKEN"), "environments[0].version_probe.token_env", "CI"),
        (probe("ACTIONS_ID_TOKEN_REQUEST_TOKEN"), "environments[0].version_probe.token_env", "CI"),
        (probe("CI_JOB_TOKEN"), "environments[0].version_probe.token_env", "CI"),
    ] {
        let text = format!("version: \"0.1\"\nproject: p\n{yaml}");
        let e = project::parse(&text).expect_err(&yaml);
        assert_eq!(e.path, at, "{e}");
        assert!(e.to_string().contains(needle), "{e}");
    }
}

#[test]
fn values_are_checked_with_paths() {
    for (yaml, at) in [
        ("project: ''\n", "project"),
        ("project: p\nslos:\n  - {name: e, label: '*', metric: error_rate_pct, threshold: 101, comparison: lte}\n", "slos[0].threshold"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: apdex, threshold: 1.5, comparison: gte}\n", "slos[0].threshold"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: p95, threshold: -1, comparison: lte, percentile_method: linear}\n", "slos[0].threshold"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: p95, threshold: 1, comparison: eq, percentile_method: linear}\n", "slos[0].comparison"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: p95, threshold: 1, comparison: lte, percentile_method: linear, window: warm}\n", "slos[0].window"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: p95, threshold: 1, comparison: lte, percentile_method: linear, window: null}\n", "slos[0].window"),
        ("project: p\nslos:\n  - {name: a, label: '*', metric: error_rate_pct, threshold: 1, comparison: lte, percentile_method: null}\n", "slos[0].percentile_method"),
        ("project: p\nslos:\n  - {label: '*', metric: p95, threshold: 1, comparison: lte, percentile_method: linear}\n", "slos[0].name"),
        ("project: p\nscenarios:\n  - name: a\n  - name: a\n", "scenarios[1].name"),
        ("project: p\nscenarios:\n  - name: a\n    tool: wrk\n", "scenarios[0].tool"),
        ("project: p\nenvironments:\n  - name: e\n    version_probe:\n      url: https://x\n", "environments[0].version_probe.json_path"),
        ("project: p\nscenarios: {name: a}\n", "scenarios"),
    ] {
        let text = format!("version: 0.1\n{yaml}");
        let e = project::parse(&text).expect_err(yaml);
        assert_eq!(e.path, at, "{yaml}: {e}");
    }
    assert_eq!(project::parse("project: p\n").unwrap_err().path, "version");
    assert_eq!(project::parse("version: 0.10\nproject: p\n").unwrap().project, "p", "YAML reads 0.10 as 0.1");
    assert_eq!(project::parse("version: '0.10'\nproject: p\n").unwrap_err().path, "version");
    assert!(project::parse("version: [").unwrap_err().to_string().contains("not valid YAML"));
    assert_eq!(project::parse("- 1\n").unwrap_err().path, "(document)");
}

#[test]
fn json_paths_follow_dots_and_indexes() {
    let doc = serde_json::json!({"build": {"version": "1.4.3", "parts": [{"n": 7}]}, "v": 2});
    assert_eq!(project::json_path_text(&doc, "$.build.version").unwrap(), "1.4.3");
    assert_eq!(project::json_path_text(&doc, "build.parts[0].n").unwrap(), "7");
    assert_eq!(project::json_path_text(&doc, "$['build']['version']").unwrap(), "1.4.3");
    assert_eq!(project::json_path_text(&doc, "v").unwrap(), "2");
    let e = project::json_path_text(&doc, "$.build.missing").unwrap_err();
    assert!(e.contains("missing") && e.contains("$.build.missing"), "{e}");
    assert!(project::json_path_text(&doc, "$.build").unwrap_err().contains("object"));
    assert!(project::json_path_text(&doc, "$.build.parts[5]").unwrap_err().contains("5"));
}
