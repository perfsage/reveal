//! `perfsage.yaml` on `reveal analyze`: SLOs drive the gate, defaults fill the run metadata.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const CI_VARS: [&str; 13] = [
    "GITHUB_SHA",
    "GITHUB_REF_NAME",
    "GITHUB_SERVER_URL",
    "GITHUB_REPOSITORY",
    "GITHUB_RUN_ID",
    "CI_COMMIT_SHA",
    "CI_PIPELINE_URL",
    "CI_COMMIT_REF_NAME",
    "BUILD_NUMBER",
    "BUILD_URL",
    "GIT_COMMIT",
    "BRANCH_NAME",
    "GIT_BRANCH",
];

fn reveal(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reveal"));
    for var in CI_VARS {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir).args(args).output().unwrap_or_else(|e| panic!("running reveal {args:?}: {e}"))
}

fn sample(dir: &Path) -> PathBuf {
    let path = dir.join("run.jtl");
    let out = reveal(dir, &["gen", "--rows", "6000", "--seed", "3", "-o", path.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    path
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", stderr(o)))
}

const YAML: &str = r#"version: 0.1
project: shop
scenarios:
  - name: peak
    load_profile: {declared_model: closed, target_users: 50}
environments:
  - name: staging
    base_url: https://staging.example.com
slos:
  - name: errors-under-100
    label: "*"
    metric: error_rate_pct
    threshold: 100
    comparison: lte
  - name: users-p95
    label: GET /api/users
    metric: p95
    threshold: 1
    comparison: lte
    percentile_method: nearest-rank
    window: full
"#;

#[test]
fn perfsage_yaml_slos_drive_the_gate_junit_and_markdown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("perfsage.yaml"), YAML).unwrap();
    let input = sample(dir.path());
    let out = reveal(
        dir.path(),
        &[
            "analyze",
            input.to_str().unwrap(),
            "--json",
            "--fail-on-breach",
            "--junit",
            "junit.xml",
            "--markdown",
            "summary.md",
        ],
    );
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("perfsage.yaml") && err.contains("users-p95"), "{err}");
    let j = json(&out);
    let gate = &j["gate"];
    assert_eq!(gate["source"], "perfsage.yaml");
    assert_eq!(gate["passed"], false);
    assert!(gate["slo_ref"].as_str().unwrap().starts_with("perfsage.yaml#sha256:"));
    let slos = gate["slos"].as_array().unwrap();
    assert_eq!(slos.len(), 2);
    assert_eq!(
        (slos[0]["name"].as_str(), slos[0]["passed"].as_bool()),
        (Some("errors-under-100"), Some(true))
    );
    assert_eq!((slos[1]["name"].as_str(), slos[1]["passed"].as_bool()), (Some("users-p95"), Some(false)));
    assert_eq!(slos[1]["computed_as"], "exact (nearest-rank)");
    assert!(slos[1]["value"].as_f64().unwrap() > 1.0);

    assert_eq!(j["run"]["project"], "shop");
    assert_eq!(j["run"]["scenario"], "peak", "the only scenario is the default");
    assert_eq!(j["run"]["environment"], "staging", "the only environment is the default");
    assert_eq!(j["run"]["field_sources"]["project"], "flag");

    let xml = std::fs::read_to_string(dir.path().join("junit.xml")).unwrap();
    assert!(xml.contains("tests=\"2\" failures=\"1\""), "{xml}");
    assert!(xml.contains("name=\"users-p95\"") && xml.contains("<failure"), "{xml}");
    let md = std::fs::read_to_string(dir.path().join("summary.md")).unwrap();
    assert!(md.starts_with("<!-- perfsage-reveal -->"), "{md}");
    assert!(
        md.contains("SLO breached") && md.contains("users-p95") && md.contains("errors-under-100"),
        "{md}"
    );
    assert!(md.contains("| ✅ |") && md.contains("| ❌ |"), "{md}");
}

#[test]
fn passing_slos_exit_0_and_the_markdown_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = YAML.replace("threshold: 1\n", "threshold: 600000\n");
    std::fs::write(dir.path().join("perfsage.yaml"), yaml).unwrap();
    let input = sample(dir.path());
    let out =
        reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--fail-on-breach", "--markdown", "s.md"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let md = std::fs::read_to_string(dir.path().join("s.md")).unwrap();
    assert!(md.contains("All 2 SLOs met"), "{md}");
}

#[test]
fn scenario_and_environment_must_be_ones_the_file_defines() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("perfsage.yaml"), YAML).unwrap();
    let input = sample(dir.path());
    let out = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--scenario", "soak"]);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("\"soak\"") && err.contains("peak") && err.contains("perfsage.yaml"), "{err}");
    let out = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--env", "prod"]);
    assert!(stderr(&out).contains("\"prod\"") && stderr(&out).contains("staging"), "{}", stderr(&out));
}

#[test]
fn config_flags_secrets_and_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let input = sample(dir.path());
    let missing = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--config", "nope.yaml"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("nope.yaml"), "{}", stderr(&missing));

    std::fs::write(
        dir.path().join("perfsage.yaml"),
        "version: 0.1\nproject: p\nintegrations:\n  reveal:\n    url: https://r\n    token: rvl_x_y\n",
    )
    .unwrap();
    let secret = reveal(dir.path(), &["analyze", input.to_str().unwrap()]);
    assert_eq!(secret.status.code(), Some(0), "a secret-looking value is a warning: {}", stderr(&secret));
    assert!(
        stderr(&secret).contains("warning: perfsage.yaml: integrations.reveal.token")
            && stderr(&secret).contains("token_env"),
        "{}",
        stderr(&secret)
    );
    let ignored = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--no-config", "--json"]);
    assert!(ignored.status.success(), "{}", stderr(&ignored));
    assert_eq!(json(&ignored)["gate"]["source"], "flags");

    std::fs::write(dir.path().join("other.yaml"), "version: 0.1\nproject: p\nslo:\n  - name: typo\n")
        .unwrap();
    let typo = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--config", "other.yaml", "--json"]);
    assert!(typo.status.success(), "{}", stderr(&typo));
    assert!(stderr(&typo).contains("unknown key slo"), "{}", stderr(&typo));
    assert_eq!(json(&typo)["run"]["project"], "p");
}

#[test]
fn a_local_baseline_bundle_is_compared_and_can_fail_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let input = sample(dir.path());
    let base = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "-o", "base.rvl"]);
    assert!(base.status.success(), "{}", stderr(&base));
    let slow = dir.path().join("slow.jtl");
    let text = std::fs::read_to_string(&input).unwrap();
    let mut doubled = String::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            doubled.push_str(line);
        } else {
            let mut cols: Vec<String> = line.split(',').map(str::to_string).collect();
            cols[1] = (cols[1].parse::<i64>().unwrap() * 3).to_string();
            doubled.push_str(&cols.join(","));
        }
        doubled.push('\n');
    }
    std::fs::write(&slow, doubled).unwrap();
    let out = reveal(
        dir.path(),
        &[
            "analyze",
            slow.to_str().unwrap(),
            "-o",
            "slow.rvl",
            "--baseline",
            "base.rvl",
            "--json",
            "--fail-on-regression",
            "--markdown",
            "s.md",
        ],
    );
    assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
    assert!(stderr(&out).contains("regress"), "{}", stderr(&out));
    let j = json(&out);
    assert_eq!(j["baseline"]["source"], "file");
    let p99 = j["baseline"]["comparison"]["overall"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == "p99")
        .unwrap()
        .clone();
    assert_eq!(p99["status"], "regressed", "{p99}");
    let md = std::fs::read_to_string(dir.path().join("s.md")).unwrap();
    assert!(md.contains("Baseline") && md.contains("base.rvl") && md.contains("regressed"), "{md}");

    let same = reveal(
        dir.path(),
        &["analyze", input.to_str().unwrap(), "--baseline", "base.rvl", "--fail-on-regression"],
    );
    assert_eq!(same.status.code(), Some(0), "{}", stderr(&same));
    let bad = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--baseline", "missing.rvl"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(stderr(&bad).contains("missing.rvl"), "{}", stderr(&bad));
}

#[test]
fn names_from_the_project_file_cannot_inject_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = YAML
        .replace("project: shop", "project: \"shop [docs](https://evil.example) <img src=x> @team\"")
        .replace("name: users-p95", "name: \"p95|*bold*\"");
    std::fs::write(dir.path().join("perfsage.yaml"), yaml).unwrap();
    let input = sample(dir.path());
    let out = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--markdown", "s.md"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let md = std::fs::read_to_string(dir.path().join("s.md")).unwrap();
    let body = md.strip_prefix("<!-- perfsage-reveal -->\n").unwrap();
    let unescaped = |c: char| body.match_indices(c).any(|(i, _)| !body[..i].ends_with('\\'));
    assert!(!unescaped('[') && !unescaped('<'), "{md}");
    assert!(md.contains("\\[docs\\]\\(https://evil.example\\)") && md.contains("\\<img src=x\\>"), "{md}");
    assert!(!md.contains("@team"), "no mention: {md}");
    assert!(md.contains("| p95\\|\\*bold\\* |"), "{md}");
}

#[test]
fn fail_on_regression_without_a_baseline_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let input = sample(dir.path());
    let out = reveal(dir.path(), &["analyze", input.to_str().unwrap(), "--fail-on-regression"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(
        err.contains("--fail-on-regression") && err.contains("--baseline") && err.contains("--reveal-url"),
        "{err}"
    );
}

#[test]
fn names_cannot_start_a_ci_log_command() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = YAML.replace("name: users-p95", "name: \"p95\\r\\n::add-mask::leak\"");
    std::fs::write(dir.path().join("perfsage.yaml"), yaml).unwrap();
    let input = sample(dir.path());
    let out = reveal(dir.path(), &["analyze", input.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    assert!(err.contains("p95\\r\\n::add-mask::leak"), "{err}");
    assert!(!err.contains('\r') && !err.lines().any(|l| l.starts_with("::")), "{err}");
}
