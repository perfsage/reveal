//! The CI gate: exit codes and JUnit output of `reveal analyze`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn reveal(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_reveal"))
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("running reveal {args:?}: {e}"))
}

fn sample(dir: &Path) -> PathBuf {
    let path = dir.join("run.jtl");
    let out = reveal(&["gen", "--rows", "8000", "--seed", "7", "-o", path.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    path
}

fn analyze(dir: &Path, extra: &[&str]) -> (Output, String) {
    let input = sample(dir);
    let junit = dir.join("junit.xml");
    let bundle = dir.join("r.rvl");
    let mut args = vec![
        "analyze",
        input.to_str().unwrap(),
        "-o",
        bundle.to_str().unwrap(),
        "--junit",
        junit.to_str().unwrap(),
    ];
    args.extend_from_slice(extra);
    let out = reveal(&args);
    let xml = std::fs::read_to_string(&junit).unwrap_or_default();
    (out, xml)
}

#[test]
fn breached_objectives_exit_2_with_the_gate_flag_and_name_the_failures() {
    let dir = tempfile::tempdir().unwrap();
    let (out, xml) = analyze(dir.path(), &["--fail-on-breach", "--p90-ms", "1", "--p99-ms", "2"]);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("SLO breached"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(xml.starts_with("<?xml"), "{xml}");
    assert!(xml.contains("<failure"), "{xml}");
    assert!(xml.contains("p90"), "{xml}");
}

#[test]
fn met_objectives_exit_0_and_the_junit_has_no_failures() {
    let dir = tempfile::tempdir().unwrap();
    let (out, xml) = analyze(
        dir.path(),
        &["--fail-on-breach", "--p90-ms", "60000", "--p99-ms", "60000", "--error-rate-pct", "100"],
    );
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(xml.contains("failures=\"0\""), "{xml}");
    assert!(!xml.contains("<failure"), "{xml}");
    assert!(xml.contains("<testcase"), "{xml}");
}

#[test]
fn without_the_gate_flag_a_breach_still_exits_0() {
    let dir = tempfile::tempdir().unwrap();
    let (out, xml) = analyze(dir.path(), &["--p90-ms", "1", "--p99-ms", "2"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(xml.contains("<failure"), "junit still reports the breach");
}

#[test]
fn json_output_is_the_only_thing_on_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let input = sample(dir.path());
    let bundle = dir.path().join("r.rvl");
    let out = reveal(&["analyze", input.to_str().unwrap(), "-o", bundle.to_str().unwrap(), "--json"]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert!(v["overall"]["p99"].is_number() && v["verdict"].is_string());
}

#[test]
fn unreadable_input_is_an_error_naming_the_file() {
    let out = reveal(&["analyze", "/no/such/file.jtl"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("/no/such/file.jtl"));
}
