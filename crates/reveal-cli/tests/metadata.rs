//! Run metadata on `reveal analyze`: flags, Run Context files and CI variables.

use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Output};

const CI_VARS: [&str; 16] = [
    "BRANCH_NAME",
    "GIT_BRANCH",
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
    "CI",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
];

fn analyze(dir: &Path, ci: &[(&str, &str)], extra: &[&str]) -> Output {
    let input = dir.join("run.jtl");
    if !input.exists() {
        let out = Command::new(env!("CARGO_BIN_EXE_reveal"))
            .args(["gen", "--rows", "500", "-o", input.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(out.status.success());
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reveal"));
    for var in CI_VARS {
        cmd.env_remove(var);
    }
    cmd.envs(ci.iter().copied())
        .args(["analyze", input.to_str().unwrap(), "-o", dir.join("r.rvl").to_str().unwrap(), "--json"])
        .args(extra)
        .output()
        .unwrap()
}

fn run_of(out: &Output) -> Value {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice::<Value>(&out.stdout).expect("stdout is JSON")["run"].clone()
}

#[test]
fn flags_and_run_context_appear_under_run() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = dir.path().join("run-context.json");
    std::fs::write(
        &ctx,
        r#"{"schema":"perfsage.run-context/1.0","project":"from-file","scenario":"peak","run_id":"r-1"}"#,
    )
    .unwrap();
    let run = run_of(&analyze(
        dir.path(),
        &[],
        &[
            "--project",
            "checkout",
            "--release",
            "1.4.3",
            "--env",
            "lab",
            "--tag",
            "nightly=yes",
            "--tag",
            "team=pay",
            "--run-context",
            ctx.to_str().unwrap(),
        ],
    ));
    assert_eq!(run["project"], "checkout");
    assert_eq!(run["scenario"], "peak");
    assert_eq!(run["run_id"], "r-1");
    assert_eq!(run["release_version"], "1.4.3");
    assert_eq!(run["environment"], "lab");
    assert_eq!(run["tags"], json!({"nightly": "yes", "team": "pay"}));
    assert_eq!(run["field_sources"]["project"], "flag");
    assert_eq!(run["field_sources"].get("scenario"), None);
    assert_eq!(run["field_sources"]["release.version"], "flag");
    assert_eq!(run["git_sha"], Value::Null);
}

#[test]
fn ci_variables_are_captured_and_flags_override_them() {
    let dir = tempfile::tempdir().unwrap();
    let github = [
        ("GITHUB_SHA", "abc123"),
        ("GITHUB_REF_NAME", "main"),
        ("GITHUB_SERVER_URL", "https://github.com"),
        ("GITHUB_REPOSITORY", "o/r"),
        ("GITHUB_RUN_ID", "42"),
    ];
    let run = run_of(&analyze(dir.path(), &github, &[]));
    assert_eq!(run["ci_provider"], "github");
    assert_eq!(run["git_sha"], "abc123");
    assert_eq!(run["ci_build_url"], "https://github.com/o/r/actions/runs/42");
    assert_eq!(run["field_sources"]["release.git_sha"], "ci");

    let dir = tempfile::tempdir().unwrap();
    let ctx = dir.path().join("c.json");
    std::fs::write(
        &ctx,
        r#"{"schema":"perfsage.run-context/1.0","run_id":"r","project":"p","ci":{"branch":"release"}}"#,
    )
    .unwrap();
    let run = run_of(&analyze(dir.path(), &github, &["--run-context", ctx.to_str().unwrap()]));
    assert_eq!(run["branch"], "release", "the run context file beats CI");

    let gitlab =
        [("CI_COMMIT_SHA", "s2"), ("CI_PIPELINE_URL", "https://gl/1"), ("CI_COMMIT_REF_NAME", "dev")];
    let run = run_of(&analyze(dir.path(), &gitlab, &[]));
    assert_eq!((run["ci_provider"].as_str(), run["branch"].as_str()), (Some("gitlab"), Some("dev")));
}

#[test]
fn bad_metadata_fails_before_analysing_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    for (args, needle) in [
        (vec!["--tag", "novalue"], "novalue"),
        (vec!["--run-context", "/no/such/context.json"], "/no/such/context.json"),
    ] {
        let out = analyze(dir.path(), &[], &args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(needle),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!dir.path().join("r.rvl").exists(), "{args:?}: no bundle is written");
    }
}

#[test]
fn an_unusable_ci_value_warns_but_does_not_break_the_gate() {
    let dir = tempfile::tempdir().unwrap();
    let ci = [("BUILD_NUMBER", "4"), ("BUILD_URL", "job/4"), ("GIT_COMMIT", "s3")];
    let out = analyze(
        dir.path(),
        &ci,
        &["--fail-on-breach", "--p90-ms", "60000", "--p99-ms", "60000", "--error-rate-pct", "100"],
    );
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert!(err.contains("warning:") && err.contains("ci_build_url") && err.contains("job/4"), "{err}");
    let run = run_of(&out);
    assert_eq!(run["ci_build_url"], Value::Null);
    assert_eq!(run["git_sha"], "s3");

    let long = "x".repeat(300);
    let out = analyze(dir.path(), &ci, &["--project", &long]);
    assert_eq!(out.status.code(), Some(1), "explicit flags stay strict");
    assert!(String::from_utf8_lossy(&out.stderr).contains("--project"));
}
