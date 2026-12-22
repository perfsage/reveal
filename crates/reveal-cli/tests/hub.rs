//! `reveal analyze --reveal-url`: upload with a Run Context and the gate, version probe,
//! and the baseline the hub picks. Runs a real `reveal serve`.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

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

struct Server {
    child: Child,
    url: String,
    token: String,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn server_env(cmd: &mut Command, dir: &Path) {
    cmd.current_dir(dir)
        .env("PERFSAGE_SECRET", "a-test-secret-of-sufficient-length-123")
        .env("DATABASE_URL", dir.join("reveal.db"))
        .env("DATA_DIR", dir.join("data"))
        .env_remove("PERFSAGE_ADMIN_PASSWORD")
        .env_remove("REVEAL_TRUSTED_USER_HEADER")
        .env_remove("REVEAL_INSECURE_NO_AUTH")
        .env_remove("HOST")
        .env_remove("PORT");
}

/// A server that requires a token; returns an ingest token for it.
fn start() -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut create = Command::new(env!("CARGO_BIN_EXE_reveal"));
    server_env(&mut create, dir.path());
    let made = create.args(["token", "create", "--name", "ci", "--scope", "ingest"]).output().unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let token = String::from_utf8(made.stdout).unwrap().trim().to_string();
    let port = free_port();
    let mut serve = Command::new(env!("CARGO_BIN_EXE_reveal"));
    server_env(&mut serve, dir.path());
    let child = serve
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{port}");
    let server = Server { child, url, token, _dir: dir };
    let deadline = Instant::now() + Duration::from_secs(30);
    while reqwest::blocking::get(format!("{}/healthz", server.url))
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(Instant::now() < deadline, "server did not start on {}", server.url);
        std::thread::sleep(Duration::from_millis(100));
    }
    server
}

fn reveal(dir: &Path, envs: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_reveal"));
    for var in CI_VARS.iter().chain(&["REVEAL_TOKEN"]) {
        cmd.env_remove(var);
    }
    cmd.current_dir(dir).envs(envs.iter().copied()).args(args).output().unwrap()
}

fn sample(dir: &Path, name: &str, seed: &str) -> PathBuf {
    let path = dir.join(name);
    let out = reveal(dir, &[], &["gen", "--rows", "4000", "--seed", seed, "-o", path.to_str().unwrap()]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    path
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", stderr(o)))
}

fn get(s: &Server, path: &str) -> Value {
    let r = reqwest::blocking::Client::new()
        .get(format!("{}{path}", s.url))
        .bearer_auth(&s.token)
        .send()
        .unwrap();
    assert!(r.status().is_success(), "GET {path}: {}", r.status());
    r.json().unwrap()
}

#[test]
fn uploads_carry_the_run_context_and_gate_and_the_next_run_gets_a_baseline() {
    let s = start();
    let dir = tempfile::tempdir().unwrap();
    let yaml = format!(
        "version: 0.1\nproject: shop\nscenarios:\n  - name: peak\n    load_profile: {{declared_model: open, target_rps: 80}}\n\
         environments:\n  - name: staging\n    base_url: https://staging.example.com\n    k8s: {{namespace: shop}}\n\
         \x20   version_probe:\n      url: {}/healthz\n      json_path: $.version\n\
         slos:\n  - name: errors\n    label: \"*\"\n    metric: error_rate_pct\n    threshold: 100\n    comparison: lte\n\
         integrations:\n  reveal:\n    url: {}\n",
        s.url, s.url
    );
    std::fs::write(dir.path().join("perfsage.yaml"), yaml).unwrap();
    let first_input = sample(dir.path(), "first.jtl", "1");
    let env = [("REVEAL_TOKEN", s.token.as_str())];

    let first = reveal(
        dir.path(),
        &env,
        &["analyze", first_input.to_str().unwrap(), "--upload", "--json", "--markdown", "first.md"],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    let j = json(&first);
    assert_eq!(j["run"]["release_version"], env!("CARGO_PKG_VERSION"), "filled by the version probe");
    assert_eq!(j["run"]["field_sources"]["release.version"], "probe");
    let up = &j["upload"];
    let first_id = up["report_id"].as_str().unwrap().to_string();
    assert_eq!(up["report_url"], format!("{}/reports/{first_id}", s.url));
    assert_eq!(up["baseline"], Value::Null);
    assert!(up["baseline_reason"].as_str().unwrap().contains("no earlier passing run"), "{up}");

    let rep = get(&s, &format!("/api/reports/{first_id}"));
    assert_eq!(rep["status"], "ready");
    assert_eq!(
        (rep["project"].as_str(), rep["scenario"].as_str(), rep["environment"].as_str()),
        (Some("shop"), Some("peak"), Some("staging"))
    );
    assert_eq!(rep["release_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(rep["gate"]["passed"], true);
    assert_eq!(rep["gate"]["source"], "perfsage.yaml");
    let meta = get(&s, &format!("/api/reports/{first_id}/metadata"));
    let ctx: Value = serde_json::from_str(meta["run_context_json"].as_str().unwrap()).unwrap();
    assert_eq!(ctx["schema"], "perfsage.run-context/1.0");
    assert_eq!(ctx["run_id"].as_str().unwrap().len(), 26, "a ULID");
    assert_eq!(ctx["generator"]["tool"], "jmeter");
    assert_eq!(ctx["sut"]["base_urls"][0], "https://staging.example.com");
    assert_eq!(ctx["sut"]["k8s"]["namespace"], "shop");
    assert_eq!(ctx["load_profile"]["declared_model"], "open");
    assert!(ctx["slo_ref"].as_str().unwrap().starts_with("perfsage.yaml#sha256:"));
    assert!(ctx["window"]["start"].as_str().unwrap().ends_with('Z'), "{ctx}");
    assert_eq!(ctx["field_sources"]["window.start"], "derived");
    assert_eq!(meta["field_sources"]["release.version"], "probe");

    let second_input = sample(dir.path(), "second.jtl", "2");
    let second = reveal(
        dir.path(),
        &env,
        &[
            "analyze",
            second_input.to_str().unwrap(),
            "--reveal-url",
            &s.url,
            "--json",
            "--markdown",
            "second.md",
        ],
    );
    assert!(second.status.success(), "{}", stderr(&second));
    let j = json(&second);
    assert_eq!(j["upload"]["baseline"]["id"], first_id.as_str(), "{}", j["upload"]);
    assert_eq!(j["baseline"]["source"], "hub");
    assert_eq!(j["baseline"]["comparison"]["overall"].as_array().unwrap().len(), 7);
    let md = std::fs::read_to_string(dir.path().join("second.md")).unwrap();
    let second_id = j["upload"]["report_id"].as_str().unwrap();
    assert!(md.contains(&format!("{}/compare?a={first_id}&b={second_id}", s.url)), "{md}");
    assert!(md.contains(&format!("{}/reports/{second_id}", s.url)), "{md}");
}

#[test]
fn upload_errors_name_the_server_the_status_and_the_fix() {
    let s = start();
    let dir = tempfile::tempdir().unwrap();
    let input = sample(dir.path(), "run.jtl", "4");
    let anonymous = reveal(
        dir.path(),
        &[],
        &["analyze", input.to_str().unwrap(), "--reveal-url", &s.url, "--project", "p"],
    );
    assert_eq!(anonymous.status.code(), Some(1));
    let err = stderr(&anonymous);
    assert!(err.contains("401") && err.contains("REVEAL_TOKEN") && err.contains(&s.url), "{err}");

    let no_project = reveal(
        dir.path(),
        &[("REVEAL_TOKEN", &s.token)],
        &["analyze", input.to_str().unwrap(), "--reveal-url", &s.url],
    );
    assert_eq!(no_project.status.code(), Some(1));
    assert!(stderr(&no_project).contains("project"), "{}", stderr(&no_project));

    let no_url = reveal(dir.path(), &[], &["analyze", input.to_str().unwrap(), "--upload", "--project", "p"]);
    assert_eq!(no_url.status.code(), Some(1));
    assert!(
        stderr(&no_url).contains("--reveal-url") && stderr(&no_url).contains("integrations.reveal.url"),
        "{}",
        stderr(&no_url)
    );

    let closed = format!("http://127.0.0.1:{}", free_port());
    let down = reveal(
        dir.path(),
        &[("REVEAL_TOKEN", &s.token)],
        &["analyze", input.to_str().unwrap(), "--reveal-url", &closed, "--project", "p"],
    );
    assert_eq!(down.status.code(), Some(1));
    assert!(stderr(&down).contains(&closed), "{}", stderr(&down));
}

#[test]
fn a_failing_version_probe_warns_and_the_run_continues() {
    let dir = tempfile::tempdir().unwrap();
    let closed = format!("http://127.0.0.1:{}/info", free_port());
    std::fs::write(
        dir.path().join("perfsage.yaml"),
        format!("version: 0.1\nproject: p\nenvironments:\n  - name: e\n    version_probe:\n      url: {closed}\n      json_path: build.version\n"),
    )
    .unwrap();
    let input = sample(dir.path(), "run.jtl", "5");
    let out = reveal(dir.path(), &[], &["analyze", input.to_str().unwrap(), "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("version probe") && stderr(&out).contains(&closed), "{}", stderr(&out));
    assert_eq!(json(&out)["run"]["release_version"], Value::Null);
    let flagged =
        reveal(dir.path(), &[], &["analyze", input.to_str().unwrap(), "--json", "--release", "9.9"]);
    assert!(
        !stderr(&flagged).contains("version probe"),
        "an explicit release skips the probe: {}",
        stderr(&flagged)
    );
    assert_eq!(json(&flagged)["run"]["release_version"], "9.9");
}

#[test]
fn an_ingest_header_supplies_the_run_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.ndjson");
    std::fs::write(
        &path,
        concat!(
            r#"{"schema":"perfsage.ingest/0","run":{"schema":"perfsage.run-context/1.0","run_id":"01JH0000000000000000000001","project":"from-header","scenario":"s1","release":{"version":"3.1","source":"ci"}}}"#,
            "\n",
            r#"{"t":1772359200000,"e":120,"l":"GET /a","s":true}"#,
            "\n",
            r#"{"t":1772359200500,"e":80,"l":"GET /a","s":true}"#,
            "\n"
        ),
    )
    .unwrap();
    let out = reveal(dir.path(), &[], &["analyze", path.to_str().unwrap(), "--json", "--scenario", "s2"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let run = &json(&out)["run"];
    assert_eq!(run["project"], "from-header");
    assert_eq!(run["scenario"], "s2", "flags beat the header");
    assert_eq!(run["release_version"], "3.1");
    assert_eq!(run["field_sources"]["release.version"], "ci");
    assert_eq!(run["run_id"], "01JH0000000000000000000001");
}

/// A Reveal 2.0-like hub: uploads work, `/baseline` answers `status`.
fn old_hub(status: u16) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut size = 0usize;
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            let session = |offset: usize, complete: bool| {
                format!(
                    r#"{{"session_id":"s1","report_id":"r1","job_id":"j1","offset":{offset},"complete":{complete},"chunk_size":1073741824}}"#
                )
            };
            let (code, text) = if request.starts_with("POST /api/uploads/sessions ") {
                size = serde_json::from_slice::<Value>(&body).unwrap()["size"].as_u64().unwrap() as usize;
                (201, session(0, false))
            } else if request.starts_with("PUT /api/uploads/sessions/s1") {
                (200, session(size, true))
            } else if request.starts_with("GET /api/jobs/j1 ") {
                (200, r#"{"status":"done","progress_pct":100}"#.to_string())
            } else if request.starts_with("GET /api/reports/r1/baseline ") {
                (status, r#"{"detail":"No such API route: /api/reports/r1/baseline"}"#.to_string())
            } else if request.starts_with("GET /stop ") {
                return;
            } else {
                (404, r#"{"detail":"unexpected"}"#.to_string())
            };
            let reply = format!(
                "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                text.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
    });
    (url, handle)
}

#[test]
fn a_hub_without_baselines_warns_and_the_gate_still_decides() {
    for status in [404, 500] {
        let (url, handle) = old_hub(status);
        let dir = tempfile::tempdir().unwrap();
        let input = sample(dir.path(), "run.jtl", "6");
        let out = reveal(
            dir.path(),
            &[("REVEAL_TOKEN", "t")],
            &[
                "analyze",
                input.to_str().unwrap(),
                "--reveal-url",
                &url,
                "--project",
                "p",
                "--fail-on-breach",
                "--p90-ms",
                "1e9",
                "--p99-ms",
                "1e9",
                "--error-rate-pct",
                "100",
                "--json",
            ],
        );
        let _ = reqwest::blocking::get(format!("{url}/stop"));
        handle.join().unwrap();
        assert_eq!(out.status.code(), Some(0), "{status}: {}", stderr(&out));
        let err = stderr(&out);
        assert!(
            err.contains("warning") && err.contains("baseline") && err.contains(&status.to_string()),
            "{err}"
        );
        let j = json(&out);
        assert_eq!(j["upload"]["report_id"], "r1");
        assert_eq!(j["upload"]["baseline"], Value::Null);
        assert!(
            j["upload"]["baseline_reason"].as_str().unwrap().contains(&status.to_string()),
            "{}",
            j["upload"]
        );
        assert!(j.get("baseline").is_none(), "{j}");
    }
}
