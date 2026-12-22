use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use reveal_app::app::{build_state, router};
use reveal_app::config::Settings;
use reveal_engine::gen::{write_to, GenSpec, Limit};
use reveal_engine::model::FormatKind;
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

struct Harness {
    app: Router,
    _dir: tempfile::TempDir,
}

async fn harness_with(max_upload: u64) -> Harness {
    harness_chrome(max_upload, None).await
}

async fn harness_chrome(max_upload: u64, chrome_bin: Option<&str>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings {
        debug: false,
        database_url: dir.path().join("t.db").display().to_string(),
        data_dir: dir.path().join("data"),
        secret: "test-secret".into(),
        max_upload_bytes: max_upload,
        host: "127.0.0.1".into(),
        port: 0,
        chrome_bin: chrome_bin.map(Into::into),
        admin_password: None,
        trusted_user_header: None,
        insecure_no_auth: false,
        allowed_hosts: Vec::new(),
        trusted_proxy: false,
    };
    let st = build_state(settings).await.unwrap();
    Harness { app: router(st), _dir: dir }
}

async fn harness() -> Harness {
    harness_with(1 << 30).await
}

fn jtl(rows: u64) -> Vec<u8> {
    let mut out = Vec::new();
    write_to(&GenSpec::new(FormatKind::JmeterCsv, rows), &mut out, Limit::Rows(rows)).unwrap();
    out
}

struct Resp {
    status: StatusCode,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Harness {
    async fn send(&self, mut req: Request<Body>) -> Resp {
        req.headers_mut().entry("host").or_insert_with(|| "localhost".parse().unwrap());
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Resp { status, body }
    }
    async fn get(&self, uri: &str) -> Resp {
        self.send(Request::get(uri).body(Body::empty()).unwrap()).await
    }
    async fn json_req(&self, method: Method, uri: &str, body: Value) -> Resp {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(req).await
    }
    async fn form(&self, uri: &str, body: &str) -> Resp {
        let req = Request::post(uri)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(req).await
    }
    async fn upload(&self, filename: &str, content: &[u8], fields: &[(&str, &str)]) -> Resp {
        self.upload_to("/api/uploads/upload", filename, content, fields).await
    }
    async fn upload_to(&self, uri: &str, filename: &str, content: &[u8], fields: &[(&str, &str)]) -> Resp {
        self.multipart(uri, filename, content, fields, &[]).await
    }
    /// Like `upload`, with the text fields after the file part.
    async fn upload_to_trailing(&self, filename: &str, content: &[u8], fields: &[(&str, &str)]) -> Resp {
        self.multipart("/api/uploads/upload", filename, content, &[], fields).await
    }
    async fn multipart(
        &self,
        uri: &str,
        filename: &str,
        content: &[u8],
        before: &[(&str, &str)],
        after: &[(&str, &str)],
    ) -> Resp {
        let boundary = "XBOUNDARYX";
        let part = |k: &str, v: &str| {
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
        };
        let mut body: Vec<u8> = Vec::new();
        for (k, v) in before {
            body.extend_from_slice(part(k, v).as_bytes());
        }
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n")
                .as_bytes(),
        );
        body.extend_from_slice(content);
        body.extend_from_slice(b"\r\n");
        for (k, v) in after {
            body.extend_from_slice(part(k, v).as_bytes());
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let req = Request::post(uri)
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .body(Body::from(body))
            .unwrap();
        self.send(req).await
    }
    /// Polls the job until it reaches a terminal status.
    async fn finish(&self, job_id: &str) -> Value {
        for _ in 0..400 {
            let j = self.get(&format!("/api/jobs/{job_id}")).await.json();
            if matches!(j["status"].as_str(), Some("done" | "failed" | "cancelled")) {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("job {job_id} did not finish");
    }
    async fn ready_report(&self, rows: u64) -> String {
        let up = self.upload("run.jtl", &jtl(rows), &[("name", "My run")]).await;
        assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
        let ids = up.json();
        let job = self.finish(ids["job_id"].as_str().unwrap()).await;
        assert_eq!(job["status"], "done", "{job}");
        ids["report_id"].as_str().unwrap().to_string()
    }
}

#[tokio::test]
async fn healthz_reports_ok() {
    let h = harness().await;
    let r = h.get("/healthz").await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["status"], "ok");
}

#[tokio::test]
async fn upload_ingests_and_serves_report_analysis_and_charts() {
    let h = harness().await;
    let id = h.ready_report(20_000).await;

    let rep = h.get(&format!("/api/reports/{id}")).await.json();
    assert_eq!(rep["status"], "ready");
    assert_eq!(rep["name"], "My run");
    assert_eq!(rep["parsed_row_count"], 20_000);
    assert_eq!(rep["tool"], "jmeter");
    assert_eq!(rep["format_display"], "JMeter CSV (JTL)");
    assert_eq!(rep["slo"]["p99_ms"], 3000.0);

    let a = h.get(&format!("/api/reports/{id}/analysis")).await.json();
    assert_eq!(a["overall"]["rows"], 20_000);
    assert!(a["verdict"].is_string());
    let strict = h.get(&format!("/api/reports/{id}/analysis?p99_ms=1")).await.json();
    assert_eq!(strict["config"]["p99_ms"], 1.0);
    assert_eq!(strict["slo_pass"], false);

    let cat = h.get(&format!("/api/reports/{id}/charts")).await.json();
    assert_eq!(cat["charts"].as_array().unwrap().len(), 29);

    let c = h.get(&format!("/api/reports/{id}/charts/fig-rt-time")).await;
    assert_eq!(c.status, StatusCode::OK, "{}", c.text());
    let c = c.json();
    assert_eq!(c["status"], "ok");
    assert!(c["option"]["series"].is_array());

    let labels = h.get(&format!("/api/reports/{id}/labels")).await.json();
    let first = labels["labels"][0]["label"].as_str().unwrap().to_string();
    let uri = format!(
        "/api/reports/{id}/charts/fig-throughput?label={}&from={}&to={}",
        first.replace(' ', "%20"),
        labels["start_ms"],
        labels["end_ms"]
    );
    assert_eq!(h.get(&uri).await.status, StatusCode::OK);

    assert_eq!(h.get(&format!("/api/reports/{id}/charts/nope")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        h.get(&format!("/api/reports/{id}/charts/fig-throughput?label=__missing__")).await.status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn report_list_search_sort_rename_slo_and_delete() {
    let h = harness().await;
    let a = h.ready_report(2_000).await;
    let b = h.ready_report(3_000).await;

    let list = h.get("/api/reports?sort=rows&order=asc").await.json();
    assert_eq!(list["total"], 2);
    assert_eq!(list["items"][0]["id"], a.as_str());
    assert_eq!(list["counts"]["ready"], 2);
    assert_eq!(h.get("/api/reports?q=nothing-matches").await.json()["total"], 0);
    assert_eq!(h.get("/api/reports?sort=bogus").await.status, StatusCode::BAD_REQUEST);

    let p = h
        .json_req(
            Method::PATCH,
            &format!("/api/reports/{b}"),
            json!({"name": "Renamed", "slo": {"p99_ms": 77}}),
        )
        .await;
    assert_eq!(p.status, StatusCode::OK, "{}", p.text());
    assert_eq!(p.json()["name"], "Renamed");
    assert_eq!(p.json()["slo"]["p99_ms"], 77.0);
    assert_eq!(h.get(&format!("/api/reports/{b}/analysis")).await.json()["config"]["p99_ms"], 77.0);
    assert_eq!(h.get(&format!("/api/reports/{a}/analysis")).await.json()["config"]["p99_ms"], 3000.0);
    let cleared = h.json_req(Method::PATCH, &format!("/api/reports/{b}"), json!({"slo": null})).await.json();
    assert_eq!(cleared["slo"]["p99_ms"], 3000.0);
    let bad = h.json_req(Method::PATCH, &format!("/api/reports/{b}"), json!({"slo": {"p90_ms": -5}})).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);

    let del = h.send(Request::delete(format!("/api/reports/{a}")).body(Body::empty()).unwrap()).await;
    assert_eq!(del.status, StatusCode::NO_CONTENT);
    assert_eq!(h.get(&format!("/api/reports/{a}")).await.status, StatusCode::NOT_FOUND);
    assert_eq!(h.get(&format!("/api/reports/{a}/analysis")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn flush_keeps_recent_reports() {
    let h = harness().await;
    for _ in 0..3 {
        h.ready_report(1_500).await;
    }
    let r = h.send(Request::post("/api/reports/flush?keep_recent=1").body(Body::empty()).unwrap()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json(), json!({"deleted": 2, "keep_recent": 1}));
    assert_eq!(h.get("/api/reports").await.json()["total"], 1);
}

#[tokio::test]
async fn upload_rejects_binary_oversized_and_unparseable_files() {
    let h = harness_with(2_000).await;
    let bin = h.upload("x.png", &[0x89, b'P', b'N', b'G', 0, 1, 2, 3, 0, 0], &[]).await;
    assert_eq!(bin.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", bin.text());
    let big = h.upload("big.jtl", &jtl(500), &[]).await;
    assert_eq!(big.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", big.text());

    let h = harness().await;
    let junk = h.upload("junk.csv", b"foo,bar,baz\n1,2,3\n4,5,6\n", &[]).await;
    assert_eq!(junk.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", junk.text());
    assert!(
        junk.json()["detail"].as_str().unwrap().contains("junk.csv")
            || junk.json()["detail"].as_str().unwrap().len() > 10
    );
}

#[tokio::test]
async fn gzip_uploads_are_decoded_on_the_fly() {
    use std::io::Write;
    let h = harness().await;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&jtl(5_000)).unwrap();
    let up = h.upload("run.jtl.gz", &gz.finish().unwrap(), &[]).await;
    assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
    let ids = up.json();
    assert_eq!(h.finish(ids["job_id"].as_str().unwrap()).await["status"], "done");
    let rep = h.get(&format!("/api/reports/{}", ids["report_id"].as_str().unwrap())).await.json();
    assert_eq!(rep["parsed_row_count"], 5_000);
}

#[tokio::test]
async fn paste_endpoint_validates_and_ingests() {
    let h = harness().await;
    assert_eq!(h.form("/api/uploads/paste", "content=short").await.status, StatusCode::BAD_REQUEST);
    let csv = String::from_utf8(jtl(300)).unwrap();
    let enc: String = csv.bytes().map(|b| format!("%{b:02X}")).collect();
    let r = h.form("/api/uploads/paste", &format!("content={enc}&name=pasted")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(h.finish(r.json()["job_id"].as_str().unwrap()).await["status"], "done");
}

#[tokio::test]
async fn chunked_session_resumes_and_reports_offset_gaps() {
    let h = harness().await;
    let data = jtl(10_000);
    let s = h
        .json_req(
            Method::POST,
            "/api/uploads/sessions",
            json!({"filename": "big.jtl", "size": data.len(), "name": "chunked"}),
        )
        .await;
    assert_eq!(s.status, StatusCode::CREATED, "{}", s.text());
    let s = s.json();
    let sid = s["session_id"].as_str().unwrap().to_string();
    let third = data.len() / 3;

    let put = |offset: usize, slice: &[u8]| {
        Request::put(format!("/api/uploads/sessions/{sid}?offset={offset}"))
            .body(Body::from(slice.to_vec()))
            .unwrap()
    };
    let r = h.send(put(0, &data[..third])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["offset"], third);

    let gap = h.send(put(third + 100, &data[third + 100..2 * third])).await;
    assert_eq!(gap.status, StatusCode::CONFLICT);
    assert_eq!(gap.json()["offset"], third);

    // Overlapping retry: the first 50 bytes were already received.
    let r = h.send(put(third - 50, &data[third - 50..2 * third])).await;
    assert_eq!(r.json()["offset"], 2 * third);
    let status = h.get(&format!("/api/uploads/sessions/{sid}")).await.json();
    assert_eq!(status["offset"], 2 * third);

    let r = h.send(put(2 * third, &data[2 * third..])).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["complete"], true);
    assert_eq!(h.finish(s["job_id"].as_str().unwrap()).await["status"], "done");
    let rep = h.get(&format!("/api/reports/{}", s["report_id"].as_str().unwrap())).await.json();
    assert_eq!(rep["parsed_row_count"], 10_000);
    assert_eq!(rep["size_bytes"], data.len());
    assert_eq!(h.get(&format!("/api/uploads/sessions/{sid}")).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleted_session_cancels_the_job_instead_of_saving_partial_data() {
    let h = harness().await;
    let data = jtl(5_000);
    let s = h
        .json_req(Method::POST, "/api/uploads/sessions", json!({"filename": "p.jtl", "size": data.len()}))
        .await
        .json();
    let sid = s["session_id"].as_str().unwrap();
    let r = h
        .send(
            Request::put(format!("/api/uploads/sessions/{sid}?offset=0"))
                .body(Body::from(data[..data.len() / 2].to_vec()))
                .unwrap(),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let del =
        h.send(Request::delete(format!("/api/uploads/sessions/{sid}")).body(Body::empty()).unwrap()).await;
    assert_eq!(del.status, StatusCode::NO_CONTENT);
    let job = h.finish(s["job_id"].as_str().unwrap()).await;
    assert!(matches!(job["status"].as_str(), Some("cancelled" | "failed")), "{job}");
    let rep = h.get(&format!("/api/reports/{}", s["report_id"].as_str().unwrap())).await.json();
    assert_eq!(rep["status"], "failed");
}

#[tokio::test]
async fn job_events_stream_ends_with_done() {
    let h = harness().await;
    let up = h.upload("run.jtl", &jtl(30_000), &[]).await.json();
    let job_id = up["job_id"].as_str().unwrap();
    let events = h.get(&format!("/api/jobs/{job_id}/events")).await;
    assert_eq!(events.status, StatusCode::OK);
    let text = events.text();
    let last = text.lines().rfind(|l| l.starts_with("data:")).expect("at least one event");
    let v: Value = serde_json::from_str(last.trim_start_matches("data:").trim()).unwrap();
    assert_eq!(v["phase"], "done", "{text}");
    assert_eq!(v["pct"], 100.0);
    // After completion the same endpoint still answers from the database.
    assert_eq!(h.get("/api/jobs/missing/events").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn settings_save_keys_and_defaults() {
    let h = harness().await;
    let s = h.get("/api/settings").await.json();
    assert_eq!(s["ai_providers"]["openai"], false);
    let r = h.form("/api/settings/ai-key", "provider=openai&api_key=sk-test").await;
    assert!(r.text().contains("Openai key saved"), "{}", r.text());
    assert!(h
        .form("/api/settings/ai-key", "provider=bogus&api_key=x")
        .await
        .text()
        .contains("Invalid provider"));
    assert!(h
        .form("/api/settings/ai-key", "provider=openai&api_key=")
        .await
        .text()
        .contains("cannot be empty"));
    assert_eq!(h.get("/api/settings").await.json()["ai_providers"]["openai"], true);

    assert!(h
        .form("/api/settings/slo", "p90_ms=200&p99_ms=900&error_rate_pct=2&apdex_t=0.3")
        .await
        .text()
        .contains("SLO defaults saved"));
    let id = h.ready_report(2_000).await;
    let a = h.get(&format!("/api/reports/{id}/analysis")).await.json();
    assert_eq!(a["config"]["p90_ms"], 200.0);
    assert_eq!(a["config"]["apdex_t"], 0.3);
}

#[tokio::test]
async fn ai_generate_without_a_key_explains_how_to_configure() {
    let h = harness().await;
    let id = h.ready_report(1_500).await;
    let r = h.send(Request::post(format!("/api/ai/{id}/generate")).body(Body::empty()).unwrap()).await;
    assert!(r.text().contains("No AI provider configured"), "{}", r.text());
    assert_eq!(
        h.send(Request::post("/api/ai/nope/generate").body(Body::empty()).unwrap()).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn rejected_rows_are_listed_with_reasons() {
    let h = harness().await;
    let mut data = jtl(1_000);
    data.extend_from_slice(b"garbage,line\nnot,a,sample\n");
    let up = h.upload("mixed.jtl", &data, &[]).await.json();
    assert_eq!(h.finish(up["job_id"].as_str().unwrap()).await["status"], "done");
    let id = up["report_id"].as_str().unwrap();
    let rep = h.get(&format!("/api/reports/{id}")).await.json();
    assert!(rep["error_row_count"].as_u64().unwrap() >= 2, "{rep}");
    let rej = h.get(&format!("/api/reports/{id}/rejected")).await.json();
    assert!(!rej["reasons"].as_array().unwrap().is_empty());
    assert!(!rej["samples"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn data_not_ready_is_a_conflict() {
    let h = harness().await;
    let data = jtl(1_000);
    let s = h
        .json_req(Method::POST, "/api/uploads/sessions", json!({"filename": "w.jtl", "size": data.len()}))
        .await
        .json();
    let rid = s["report_id"].as_str().unwrap();
    assert_eq!(h.get(&format!("/api/reports/{rid}/analysis")).await.status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn pages_render_for_every_report_state() {
    let h = harness().await;
    for path in ["/", "/reports", "/compare", "/settings"] {
        let r = h.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
        assert!(r.text().contains("<!doctype html>") || r.text().contains("<!DOCTYPE html>"), "{path}");
    }
    let id = h.ready_report(3_000).await;
    let page = h.get(&format!("/reports/{id}")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    assert!(page.text().contains("My run"));
    assert!(page.text().contains("report.js"));
    assert!(h.get("/").await.text().contains("My run"), "dashboard lists recent report");
    assert!(h.get("/reports?q=My").await.text().contains("My run"));

    let data = jtl(500);
    let s = h
        .json_req(Method::POST, "/api/uploads/sessions", json!({"filename": "w.jtl", "size": data.len()}))
        .await
        .json();
    let pending = h.get(&format!("/reports/{}", s["report_id"].as_str().unwrap())).await;
    assert_eq!(pending.status, StatusCode::OK, "{}", pending.text());
    assert!(!pending.text().contains("report.js"), "unfinished reports show progress, not charts");

    let hx =
        Request::get("/reports?q=nothing-matches").header("HX-Request", "true").body(Body::empty()).unwrap();
    let frag = h.send(hx).await;
    assert_eq!(frag.status, StatusCode::OK);
    assert!(!frag.text().contains("<html"), "HTMX requests get the table fragment only");
}

#[tokio::test]
async fn static_assets_are_cached_and_unknown_routes_are_404() {
    let h = harness().await;
    let request = Request::get("/static/app.js").header("host", "localhost").body(Body::empty()).unwrap();
    let first = h.app.clone().oneshot(request).await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert!(first.headers()["content-type"].to_str().unwrap().contains("javascript"));
    let etag = first.headers()["etag"].to_str().unwrap().to_string();
    let again = Request::get("/static/app.js").header("if-none-match", etag).body(Body::empty()).unwrap();
    assert_eq!(h.send(again).await.status, StatusCode::NOT_MODIFIED);
    assert_eq!(h.get("/static/nope.js").await.status, StatusCode::NOT_FOUND);

    let page = h.get("/no-such-page").await;
    assert_eq!(page.status, StatusCode::NOT_FOUND);
    assert!(page.text().contains("<html"));
    let api = h.get("/api/no-such").await;
    assert_eq!(api.status, StatusCode::NOT_FOUND);
    assert!(api.json()["detail"].is_string());
    assert_eq!(h.get("/reports/does-not-exist").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn compare_flags_regressions_between_two_runs() {
    let h = harness().await;
    let a = h.ready_report(4_000).await;
    let b = h.ready_report(4_000).await;
    let r = h.get(&format!("/api/compare?a={a}&b={b}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["a"]["report"]["id"], a.as_str());
    assert!(j["overall"].as_array().unwrap().len() >= 4, "{j}");
    assert!(j["labels"].is_array() && j["only_a"].is_array() && j["only_b"].is_array());
    assert!(j["summary"]["regressions"].is_u64());

    assert_eq!(h.get(&format!("/api/compare?a={a}&b={a}")).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(h.get(&format!("/api/compare?a={a}&b=missing")).await.status, StatusCode::NOT_FOUND);
    let data = jtl(100);
    let s = h
        .json_req(Method::POST, "/api/uploads/sessions", json!({"filename": "w.jtl", "size": data.len()}))
        .await
        .json();
    let pending = s["report_id"].as_str().unwrap();
    assert_eq!(h.get(&format!("/api/compare?a={a}&b={pending}")).await.status, StatusCode::CONFLICT);
    assert_eq!(h.get(&format!("/compare?a={a}&b={b}")).await.status, StatusCode::OK);
}

#[tokio::test]
async fn htmx_upload_and_paste_return_a_progress_fragment() {
    let h = harness().await;
    let csv = String::from_utf8(jtl(300)).unwrap();
    let enc: String = csv.bytes().map(|b| format!("%{b:02X}")).collect();
    let req = Request::post("/api/uploads/paste")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("HX-Request", "true")
        .body(Body::from(format!("content={enc}&name=pasted")))
        .unwrap();
    let r = h.send(req).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.text().contains("data-job-progress"), "{}", r.text());
}

#[tokio::test]
async fn html_export_is_self_contained_cached_and_follows_edits() {
    let h = harness().await;
    let id = h.ready_report(5_000).await;
    let first = h.get(&format!("/api/exports/{id}/html")).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    let html = first.text();
    assert!(html.contains("class=\"export-footer\""));
    assert!(html.contains("My run"));
    assert!(html.contains("fig-rt-time"), "charts are embedded");
    assert!(html.contains("echarts"), "the chart library is inlined");
    assert!(!html.contains("src=\"/static") && !html.contains("https://cdn"), "no external assets");

    let path = h._dir.path().join("data/exports").join(format!("{id}.html"));
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.get(&format!("/api/exports/{id}/html")).await;
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp, "served from cache");

    let patched = h
        .json_req(
            Method::PATCH,
            &format!("/api/reports/{id}"),
            json!({"name": "Renamed run", "slo": {"p90_ms": 50}}),
        )
        .await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.text());
    let again = h.get(&format!("/api/exports/{id}/html")).await.text();
    assert!(again.contains("Renamed run"), "rename invalidates the cached export");
    assert!(again.contains("FAIL"), "a p90 target of 50 ms is breached");

    tokio::time::sleep(Duration::from_millis(20)).await;
    h.get(&format!("/api/exports/{id}/html?force=1")).await;
    assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > stamp, "force regenerates");
}

#[tokio::test]
async fn exports_require_a_ready_report_and_a_browser_for_pdf() {
    let h = harness_chrome(1 << 30, Some("/definitely/not/chrome")).await;
    assert_eq!(h.get("/api/exports/nope/html").await.status, StatusCode::NOT_FOUND);
    let id = h.ready_report(1_000).await;
    let r = h.get(&format!("/api/exports/{id}/pdf")).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    let detail = r.json()["detail"].as_str().unwrap().to_string();
    assert!(detail.contains("/definitely/not/chrome") && detail.contains("CHROME_BIN"), "{detail}");
}

#[tokio::test]
async fn pdf_export_renders_with_a_real_browser_when_one_is_installed() {
    let Some(chrome) = reveal_app::export::find_chrome(None) else {
        eprintln!("no Chrome/Chromium on this machine; skipping the PDF render check");
        return;
    };
    let h = harness_chrome(1 << 30, Some(chrome.to_str().unwrap())).await;
    let id = h.ready_report(3_000).await;
    let r = h.get(&format!("/api/exports/{id}/pdf")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.body.starts_with(b"%PDF-"), "not a PDF: {:?}", &r.body[..r.body.len().min(16)]);
    assert!(r.body.len() > 20_000, "suspiciously small PDF: {} bytes", r.body.len());
}

const CONTEXT: &str = r#"{"schema":"perfsage.run-context/1.0","run_id":"ctx-1","project":"checkout","scenario":"from-context",  "release":{"version":"1.4.3","source":"probe"},"environment":{"name":"lab"},"x_unknown":[1]}"#;

#[tokio::test]
async fn upload_accepts_metadata_fields_query_parameters_and_run_context() {
    let h = harness().await;
    let up = h
        .upload_to(
            "/api/uploads/upload?environment=perf-2&branch=from-query",
            "run.jtl",
            &jtl(800),
            &[
                ("run_context", CONTEXT),
                ("scenario", "peak"),
                ("tags", r#"{"nightly":"yes"}"#),
                ("git_sha", ""),
            ],
        )
        .await;
    assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
    let id = up.json()["report_id"].as_str().unwrap().to_string();
    h.finish(up.json()["job_id"].as_str().unwrap()).await;
    let m = h.get(&format!("/api/reports/{id}/metadata")).await.json();
    assert_eq!(m["project"], "checkout");
    assert_eq!(m["scenario"], "peak", "explicit fields beat the run context");
    assert_eq!(m["environment"], "perf-2", "query parameters beat the run context");
    assert_eq!(m["branch"], "from-query");
    assert_eq!(m["release_version"], "1.4.3");
    assert_eq!(m["run_id"], "ctx-1");
    assert_eq!(m["git_sha"], Value::Null);
    assert_eq!(m["tags"], json!({"nightly": "yes"}));
    assert_eq!(m["run_context_json"], CONTEXT, "stored verbatim");
    assert_eq!(m["field_sources"]["scenario"], "flag");
    assert_eq!(m["field_sources"]["release.version"], "probe");
    assert_eq!(m["field_sources"]["ci.branch"], "flag");
    assert_eq!(m["field_sources"].get("project"), None, "the document does not say");
    let rep = h.get(&format!("/api/reports/{id}")).await.json();
    assert_eq!((rep["project"].as_str(), rep["release_version"].as_str()), (Some("checkout"), Some("1.4.3")));
}

#[tokio::test]
async fn metadata_after_the_file_part_is_applied_and_validated() {
    let h = harness().await;
    let up = h.upload_to_trailing("run.jtl", &jtl(500), &[("project", "late")]).await;
    assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
    let id = up.json()["report_id"].as_str().unwrap().to_string();
    assert_eq!(h.get(&format!("/api/reports/{id}/metadata")).await.json()["project"], "late");

    let bad = h.upload_to_trailing("run.jtl", &jtl(500), &[("tags", "[1]")]).await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.text());
    assert_eq!(h.get("/api/reports").await.json()["total"], 1, "the rejected upload leaves no report");
}

#[tokio::test]
async fn invalid_metadata_is_422_and_duplicate_run_ids_are_409() {
    let h = harness().await;
    let long = "x".repeat(300);
    for fields in [
        [("project", long.as_str())],
        [("tags", r#"{"a":1}"#)],
        [("run_context", "[]")],
        [("ci_build_url", "javascript:x")],
    ] {
        let r = h.upload("run.jtl", &jtl(300), &fields).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{fields:?}: {}", r.text());
        assert!(r.json()["detail"].as_str().unwrap().starts_with("invalid "), "{}", r.text());
    }
    assert_eq!(h.get("/api/reports").await.json()["total"], 0);

    let first = h.upload("run.jtl", &jtl(300), &[("run_id", "same")]).await;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.text());
    let second = h.upload("run.jtl", &jtl(300), &[("run_id", "same")]).await;
    assert_eq!(second.status, StatusCode::CONFLICT, "{}", second.text());
    assert!(second.text().contains("same"));
    assert_eq!(h.get("/api/reports").await.json()["total"], 1);

    let junk = h.upload("junk.csv", b"foo,bar,baz\n1,2,3\n", &[("run_id", "retry")]).await;
    assert_eq!(junk.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", junk.text());
    let retry = h.upload("run.jtl", &jtl(300), &[("run_id", "retry")]).await;
    assert_eq!(retry.status, StatusCode::ACCEPTED, "a failed report releases its run_id: {}", retry.text());
}

#[tokio::test]
async fn paste_and_chunked_sessions_accept_metadata() {
    let h = harness().await;
    let csv = String::from_utf8(jtl(300)).unwrap();
    let enc: String = csv.bytes().map(|b| format!("%{b:02X}")).collect();
    let r = h.form("/api/uploads/paste?environment=lab", &format!("content={enc}&project=pasted")).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let id = r.json()["report_id"].as_str().unwrap().to_string();
    let m = h.get(&format!("/api/reports/{id}/metadata")).await.json();
    assert_eq!((m["project"].as_str(), m["environment"].as_str()), (Some("pasted"), Some("lab")));

    let s = h
        .json_req(
            Method::POST,
            "/api/uploads/sessions?branch=main",
            json!({"filename": "w.jtl", "size": 10, "scenario": "soak", "tags": {"a": "b"},
                   "run_context": {"schema": "perfsage.run-context/1.0", "run_id": "s-1", "project": "chunked"}}),
        )
        .await;
    assert_eq!(s.status, StatusCode::CREATED, "{}", s.text());
    let id = s.json()["report_id"].as_str().unwrap().to_string();
    let m = h.get(&format!("/api/reports/{id}/metadata")).await.json();
    assert_eq!((m["project"].as_str(), m["scenario"].as_str()), (Some("chunked"), Some("soak")));
    assert_eq!((m["branch"].as_str(), &m["tags"]), (Some("main"), &json!({"a": "b"})));
    let bad = h
        .json_req(
            Method::POST,
            "/api/uploads/sessions",
            json!({"filename": "w.jtl", "size": 10, "tags": [1]}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.text());
}

#[tokio::test]
async fn metadata_patch_is_partial_and_marked_manual() {
    let h = harness().await;
    let up = h.upload("run.jtl", &jtl(400), &[("project", "p"), ("release_version", "1")]).await.json();
    let id = up["report_id"].as_str().unwrap().to_string();
    h.finish(up["job_id"].as_str().unwrap()).await;
    let uri = format!("/api/reports/{id}/metadata");

    let r = h
        .json_req(
            Method::PATCH,
            &uri,
            json!({"release_version": "2", "environment": "lab", "tags": {"t": "1"}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = r.json();
    assert_eq!((m["project"].as_str(), m["release_version"].as_str()), (Some("p"), Some("2")));
    assert_eq!(m["field_sources"]["release.version"], "manual");
    assert_eq!(m["field_sources"]["project"], "flag", "untouched fields keep their source");

    let cleared = h.json_req(Method::PATCH, &uri, json!({"project": null, "tags": null})).await.json();
    assert_eq!(cleared["project"], Value::Null);
    assert_eq!(cleared["tags"], json!({}));
    assert_eq!(cleared["release_version"], "2");

    for bad in [json!({"colour": "red"}), json!({"project": 5}), json!({"tags": {"a": 1}}), json!([1])] {
        let r = h.json_req(Method::PATCH, &uri, bad.clone()).await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {}", r.text());
    }
    assert_eq!(
        h.json_req(Method::PATCH, "/api/reports/nope/metadata", json!({})).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(h.get("/api/reports/nope/metadata").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn report_list_filters_by_project_scenario_and_environment() {
    let h = harness().await;
    for (p, s, e) in [("a", "s1", "lab"), ("a", "s2", "prod"), ("b", "s1", "lab")] {
        let r = h.upload("run.jtl", &jtl(300), &[("project", p), ("scenario", s), ("environment", e)]).await;
        assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    }
    for (query, total) in [
        ("project=a", 2),
        ("project=a&scenario=s1", 1),
        ("environment=lab", 2),
        ("project=b&environment=prod", 0),
        ("project=", 3),
    ] {
        let v = h.get(&format!("/api/reports?{query}")).await.json();
        assert_eq!(v["total"], total, "{query}");
    }
}

#[tokio::test]
async fn pages_show_run_metadata_and_the_edit_form_patches_it() {
    let h = harness().await;
    let up = h
        .upload(
            "run.jtl",
            &jtl(600),
            &[
                ("project", "check<out"),
                ("scenario", "peak"),
                ("release_version", "1.4.3"),
                ("environment", "perf-lab"),
                ("ci_build_url", "https://ci.example/7"),
                ("tags", r#"{"nightly":"yes"}"#),
            ],
        )
        .await
        .json();
    let id = up["report_id"].as_str().unwrap().to_string();
    h.finish(up["job_id"].as_str().unwrap()).await;

    let page = h.get(&format!("/reports/{id}")).await.text();
    for needle in
        ["check&lt;out", "peak", "1.4.3", "perf-lab", "nightly", "https:&#x2f;&#x2f;ci.example&#x2f;7"]
    {
        assert!(page.contains(needle), "report page lacks {needle}");
    }
    assert!(page.contains(&format!("hx-patch=\"/api/reports/{id}/metadata\"")));

    let list = h.get("/reports?environment=perf-lab").await.text();
    for needle in ["Project / scenario", "Release / env", "check&lt;out", "1.4.3", "perf-lab"] {
        assert!(list.contains(needle), "list lacks {needle}");
    }
    assert!(list.contains("environment=perf-lab&sort=name"), "sort links keep the filters: {list}");

    let hx = |body: &str| {
        Request::builder()
            .method(Method::PATCH)
            .uri(format!("/api/reports/{id}/metadata"))
            .header("content-type", "application/x-www-form-urlencoded")
            .header("HX-Request", "true")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let ok = h
        .send(hx("project=check%3Cout&release_version=2.0.0&scenario=&tags=%7B%22nightly%22%3A%22yes%22%7D"))
        .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert!(ok.text().starts_with("<div id=\"run-meta\""), "{}", ok.text());
    assert!(ok.text().contains("2.0.0") && ok.text().contains("Saved"));
    let m = h.get(&format!("/api/reports/{id}/metadata")).await.json();
    assert_eq!(m["field_sources"]["release.version"], "manual");
    assert_eq!(m["field_sources"]["project"], "flag", "unchanged form fields keep their source");
    assert_eq!(m["field_sources"]["tags"], "flag");
    assert_eq!(m["scenario"], Value::Null);

    let rejected = h.send(hx("project=NOT-SAVED&release_version=9.9.9&tags=oops")).await.text();
    let chips = rejected.split("<details").next().unwrap();
    assert!(chips.contains("check&lt;out") && chips.contains("2.0.0"), "chips show saved values: {chips}");
    assert!(!chips.contains("NOT-SAVED") && !chips.contains("9.9.9"), "{chips}");
    assert!(rejected.contains("value=\"NOT-SAVED\""), "the form keeps what was typed");

    let bad = h.send(hx("tags=oops")).await;
    assert_eq!(bad.status, StatusCode::OK, "htmx needs a 200 to swap: {}", bad.text());
    assert!(bad.text().contains("invalid tags") && bad.text().contains("oops"), "{}", bad.text());
}

/// Stored metadata re-expressed as a Run Context must satisfy the contract's `field_sources`.
#[tokio::test]
async fn stored_metadata_maps_back_to_a_conforming_run_context() {
    let h = harness().await;
    let up = h
        .upload_to(
            "/api/uploads/upload?environment=lab",
            "run.jtl",
            &jtl(400),
            &[("run_context", CONTEXT), ("git_sha", "abc"), ("tags", r#"{"a":"b"}"#)],
        )
        .await
        .json();
    let id = up["report_id"].as_str().unwrap().to_string();
    h.finish(up["job_id"].as_str().unwrap()).await;
    let uri = format!("/api/reports/{id}/metadata");
    h.json_req(Method::PATCH, &uri, json!({"ci_build_url": "https://ci/9", "branch": "main"})).await;
    let stored = h.get(&uri).await.json();

    let mut doc = json!({"schema": "perfsage.run-context/1.0"});
    for (column, path) in reveal_engine::run::CONTEXT_PATHS {
        if !stored[column].is_null() {
            let pointer = path.split('.').fold(&mut doc, |node, key| &mut node[key]);
            *pointer = stored[column].clone();
        }
    }
    doc["tags"] = stored["tags"].clone();
    doc["field_sources"] = stored["field_sources"].clone();

    let allowed = ["probe", "ci", "signalpilot", "manual", "flag", "derived"];
    let sources = doc["field_sources"].as_object().unwrap();
    assert!(sources.len() >= 5, "{sources:?}");
    for (path, source) in sources {
        assert!(allowed.contains(&source.as_str().unwrap()), "{path}: {source}");
        let pointer = format!("/{}", path.replace('.', "/"));
        assert!(doc.pointer(&pointer).is_some(), "{path} does not name a field of {doc}");
    }
    assert_eq!(sources["environment.name"], "flag");
    assert_eq!(sources["ci.url"], "manual");
    assert_eq!(sources["release.git_sha"], "flag");
}

impl Harness {
    /// A ready report of `project`/`scenario`/`environment`, with an optional CI gate.
    async fn run_of(&self, name: &str, triple: (&str, &str, &str), gate: Option<&str>) -> String {
        let mut fields =
            vec![("name", name), ("project", triple.0), ("scenario", triple.1), ("environment", triple.2)];
        if let Some(g) = gate {
            fields.push(("gate", g));
        }
        let up = self.upload("run.jtl", &jtl(3_000), &fields).await;
        assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
        let job = self.finish(up.json()["job_id"].as_str().unwrap()).await;
        assert_eq!(job["status"], "done", "{job}");
        up.json()["report_id"].as_str().unwrap().to_string()
    }
}

const PASSED: &str = r#"{"passed": true, "source": "perfsage.yaml", "slos": []}"#;
const FAILED: &str =
    r#"{"passed": false, "source": "perfsage.yaml", "slos": [{"name": "p95", "passed": false}]}"#;

#[tokio::test]
async fn baseline_is_the_last_passing_run_of_the_same_project_scenario_and_environment() {
    let h = harness().await;
    let triple = ("shop", "peak", "staging");
    let first = h.run_of("first", triple, Some(PASSED)).await;
    let _failed = h.run_of("failed", triple, Some(FAILED)).await;
    let _other_env = h.run_of("other env", ("shop", "peak", "prod"), Some(PASSED)).await;
    let _other_scenario = h.run_of("other scenario", ("shop", "soak", "staging"), Some(PASSED)).await;
    let strict = h.run_of("strict slo", triple, None).await;
    let r = h.json_req(Method::PATCH, &format!("/api/reports/{strict}"), json!({"slo": {"p99_ms": 1}})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let latest = h.run_of("latest", triple, Some(PASSED)).await;

    let b = h.get(&format!("/api/reports/{latest}/baseline")).await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.text());
    let b = b.json();
    assert_eq!(b["baseline"]["id"], first.as_str(), "{b}");
    assert_eq!(b["baseline"]["passed_by"], "gate");
    assert_eq!(b["criteria"], json!({"project": "shop", "scenario": "peak", "environment": "staging"}));
    assert_eq!(b["comparison"]["overall"].as_array().unwrap().len(), 7);
    assert!(b["comparison"]["summary"]["regressions"].is_u64());
    assert_eq!(b["reason"], Value::Null);

    // Without a recorded gate, the server's own SLO check decides.
    let plain = h.run_of("plain", triple, None).await;
    let lenient = json!({"slo": {"p90_ms": 1e6, "p99_ms": 1e6, "error_rate_pct": 50}});
    let r = h.json_req(Method::PATCH, &format!("/api/reports/{plain}"), lenient).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let b = h.get(&format!("/api/reports/{plain}/baseline")).await.json();
    assert_eq!(b["baseline"]["id"], latest.as_str());
    let after_plain = h.run_of("after plain", triple, Some(FAILED)).await;
    let b = h.get(&format!("/api/reports/{after_plain}/baseline")).await.json();
    assert_eq!(b["baseline"]["id"], plain.as_str(), "{b}");
    assert_eq!(b["baseline"]["passed_by"], "slo");

    let none = h.get(&format!("/api/reports/{first}/baseline")).await.json();
    assert_eq!(none["baseline"], Value::Null);
    assert_eq!(none["comparison"], Value::Null);
    let reason = none["reason"].as_str().unwrap();
    assert!(reason.contains("no earlier passing run") && reason.contains("shop"), "{reason}");

    let bare = h.ready_report(500).await;
    let none = h.get(&format!("/api/reports/{bare}/baseline")).await.json();
    assert!(none["reason"].as_str().unwrap().contains("project"), "{none}");
    assert_eq!(h.get("/api/reports/missing/baseline").await.status, StatusCode::NOT_FOUND);

    // The recorded gate is part of the report.
    let rep = h.get(&format!("/api/reports/{first}")).await.json();
    assert_eq!(rep["gate"]["passed"], true, "{rep}");

    // UI: the report page loads the baseline panel, the compare page preselects it.
    let page = h.get(&format!("/reports/{latest}")).await.text();
    assert!(page.contains(&format!("/reports/{latest}/baseline")), "report page links the baseline panel");
    let panel = h.get(&format!("/reports/{latest}/baseline")).await;
    assert_eq!(panel.status, StatusCode::OK);
    let panel = panel.text();
    assert!(
        panel.contains("first") && panel.contains(&format!("/compare?a={first}&amp;b={latest}")),
        "{panel}"
    );
    let none_panel = h.get(&format!("/reports/{first}/baseline")).await.text();
    assert!(none_panel.contains("no earlier passing run"), "{none_panel}");
    let cmp = h.get(&format!("/compare?b={latest}")).await.text();
    assert!(cmp.contains(&format!("<option value=\"{first}\" selected>")), "baseline preselected as A");
}

#[tokio::test]
async fn gate_must_be_a_json_object_with_a_boolean_passed() {
    let h = harness().await;
    for bad in ["[1]", r#"{"passed": "yes"}"#, "{}", "not json"] {
        let up = h.upload("run.jtl", &jtl(300), &[("gate", bad)]).await;
        assert_eq!(up.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}: {}", up.text());
        assert!(up.json()["detail"].as_str().unwrap().contains("gate"), "{}", up.text());
    }
    let late = h.upload_to_trailing("run.jtl", &jtl(300), &[("gate", PASSED)]).await;
    assert_eq!(late.status, StatusCode::ACCEPTED, "{}", late.text());
    let id = late.json()["report_id"].as_str().unwrap().to_string();
    assert_eq!(h.get(&format!("/api/reports/{id}")).await.json()["gate"]["source"], "perfsage.yaml");

    let data = jtl(300);
    let s = h
        .json_req(
            Method::POST,
            "/api/uploads/sessions",
            json!({"filename": "s.jtl", "size": data.len(), "gate": {"passed": false, "source": "flags"}}),
        )
        .await;
    assert_eq!(s.status, StatusCode::CREATED, "{}", s.text());
    let id = s.json()["report_id"].as_str().unwrap().to_string();
    assert_eq!(h.get(&format!("/api/reports/{id}")).await.json()["gate"]["passed"], false);
    let bad = h
        .json_req(
            Method::POST,
            "/api/uploads/sessions",
            json!({"filename": "s.jtl", "size": 10, "gate": true}),
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", bad.text());
}

#[tokio::test]
async fn the_report_page_creates_lists_and_revokes_share_links() {
    let h = harness().await;
    let id = h.ready_report(1_000).await;
    let page = h.get(&format!("/reports/{id}")).await.text();
    assert!(page.contains(&format!("hx-get=\"/reports/{id}/shares\"")), "share panel is loaded");
    let panel = h.get(&format!("/reports/{id}/shares")).await;
    assert_eq!(panel.status, StatusCode::OK);
    assert!(panel.text().contains("No share links yet"), "{}", panel.text());

    let req = Request::post(format!("/api/reports/{id}/shares"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("HX-Request", "true")
        .body(Body::from("expires_in_hours=24"))
        .unwrap();
    let made = h.send(req).await;
    assert_eq!(made.status, StatusCode::OK, "htmx swaps a 200: {}", made.text());
    let html = made.text().replace("&#x2f;", "/");
    assert!(html.contains("data-share-path=\"/s/rvs_") && html.contains("shown once"), "{html}");
    let list = h.get(&format!("/api/reports/{id}/shares")).await.json();
    let share_id = list["items"][0]["id"].as_str().unwrap().to_string();
    assert!(html.contains(&format!("hx-delete=\"/api/reports/{id}/shares/{share_id}\"")), "{html}");

    let req = Request::delete(format!("/api/reports/{id}/shares/{share_id}"))
        .header("HX-Request", "true")
        .body(Body::empty())
        .unwrap();
    let revoked = h.send(req).await;
    assert_eq!(revoked.status, StatusCode::OK);
    assert!(revoked.text().contains("Revoked") && !revoked.text().contains("/s/rvs_"), "{}", revoked.text());

    let bad = Request::post(format!("/api/reports/{id}/shares"))
        .header("content-type", "application/x-www-form-urlencoded")
        .header("HX-Request", "true")
        .body(Body::from("expires_in_hours=99999"))
        .unwrap();
    let bad = h.send(bad).await;
    assert_eq!(bad.status, StatusCode::OK, "htmx needs a 200 to show the error");
    assert!(bad.text().contains("expires_in_hours"), "{}", bad.text());
    assert_eq!(h.get("/api/reports/missing/shares").await.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_report_page_shows_the_uploaded_ci_gate_next_to_the_server_verdict() {
    let h = harness().await;
    let triple = ("shop", "peak", "staging");
    let breached = r#"{"passed": false, "source": "perfsage.yaml", "slos": [{"name": "p95", "passed": false}, {"name": "errors", "passed": true}], "breaches": ["p95: p95 of all requests is 1702 ms, objective <= 100 ms"]}"#;
    let failed = h.run_of("failed", triple, Some(breached)).await;
    let page = h.get(&format!("/reports/{failed}")).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.text());
    let html = page.text();
    assert!(html.contains("CI gate breached"), "{html}");
    assert!(html.contains("1 of 2 SLOs met"), "{html}");
    assert!(html.contains("objective &lt;= 100 ms"), "breaches are listed, escaped: {html}");

    let passed =
        h.run_of("passed", triple, Some(r#"{"passed": true, "slos": "not a list", "breaches": 3}"#)).await;
    let html = h.get(&format!("/reports/{passed}")).await.text();
    assert!(html.contains("CI gate passed"), "{html}");
    assert!(!html.contains("SLOs met"), "a malformed slos value is not counted: {html}");

    let none = h.run_of("no gate", triple, None).await;
    assert!(!h.get(&format!("/reports/{none}")).await.text().contains("CI gate"));
}

fn ingest_lines(header: Option<&str>, extra: &[&str]) -> Vec<u8> {
    let mut out = String::new();
    if let Some(h) = header {
        out.push_str(h);
        out.push('\n');
    }
    for i in 0..2_000i64 {
        let ok = if i % 50 == 0 { "false" } else { "true" };
        out.push_str(&format!(
            "{{\"t\":{},\"e\":{},\"l\":\"GET /{}\",\"s\":{ok}}}\n",
            1_700_000_000_000 + i * 50,
            20 + i % 300,
            i % 4
        ));
    }
    for line in extra {
        out.push_str(line);
        out.push('\n');
    }
    out.into_bytes()
}

#[tokio::test]
async fn an_ingest_line_far_from_the_rest_is_rejected_instead_of_exhausting_memory() {
    let h = harness().await;
    let far = [
        r#"{"t":0,"e":5,"l":"Z","s":true}"#,
        r#"{"t":-5,"e":5,"l":"Z","s":true}"#,
        r#"{"t":9223372036854775807,"e":9223372036854775807,"l":"Z","s":true}"#,
    ];
    let up = h.upload("run.ndjson", &ingest_lines(None, &far), &[]).await;
    assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
    let ids = up.json();
    let job = h.finish(ids["job_id"].as_str().unwrap()).await;
    assert_eq!(job["status"], "done", "{job}");
    let rep = h.get(&format!("/api/reports/{}", ids["report_id"].as_str().unwrap())).await.json();
    assert_eq!(
        (rep["parsed_row_count"].as_i64(), rep["error_row_count"].as_i64()),
        (Some(2_000), Some(3)),
        "{rep}"
    );

    let up = h.upload("bad.ndjson", far[0].as_bytes(), &[]).await;
    assert_eq!(up.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", up.text());
    let detail = up.json()["detail"].as_str().unwrap().to_string();
    assert!(detail.contains("start time out of range") && detail.contains("1970-01-01"), "{detail}");
}

#[tokio::test]
async fn an_uploaded_ingest_file_takes_its_run_details_from_the_header_at_lowest_precedence() {
    let h = harness().await;
    let header = r#"{"schema":"perfsage.ingest/0","run":{"schema":"perfsage.run-context/1.0","run_id":"RUN-HEADER-1","project":"shop","scenario":"peak","environment":{"name":"staging"},"release":{"version":"1.4.0","source":"flag"}}}"#;
    let upload = |gate: &'static str, fields: Vec<(&'static str, &'static str)>, run_id: &'static str| {
        let body = ingest_lines(Some(&header.replace("RUN-HEADER-1", run_id)), &[]);
        let h = &h;
        async move {
            let mut fields = fields;
            fields.push(("gate", gate));
            let up = h.upload("run.ndjson", &body, &fields).await;
            assert_eq!(up.status, StatusCode::ACCEPTED, "{}", up.text());
            let job = h.finish(up.json()["job_id"].as_str().unwrap()).await;
            assert_eq!(job["status"], "done", "{job}");
            up.json()["report_id"].as_str().unwrap().to_string()
        }
    };
    let first = upload(PASSED, vec![], "RUN-HEADER-1").await;
    let rep = h.get(&format!("/api/reports/{first}")).await.json();
    assert_eq!(
        (&rep["project"], &rep["scenario"], &rep["environment"], &rep["release_version"], &rep["run_id"]),
        (&json!("shop"), &json!("peak"), &json!("staging"), &json!("1.4.0"), &json!("RUN-HEADER-1")),
        "{rep}"
    );
    let second = upload(PASSED, vec![("release_version", "1.5.0")], "RUN-HEADER-2").await;
    let rep = h.get(&format!("/api/reports/{second}")).await.json();
    assert_eq!(rep["release_version"], "1.5.0", "an upload field wins over the header: {rep}");
    assert_eq!(rep["project"], "shop");
    let b = h.get(&format!("/api/reports/{second}/baseline")).await.json();
    assert_eq!(b["baseline"]["id"], first.as_str(), "{b}");
}

#[tokio::test]
async fn an_unreadable_earlier_run_is_skipped_and_errors_never_show_server_paths() {
    let h = harness().await;
    let triple = ("shop", "peak", "staging");
    let first = h.run_of("first", triple, Some(PASSED)).await;
    let broken = h.run_of("broken", triple, Some(PASSED)).await;
    let data = h._dir.path().join("data");
    std::fs::write(data.join("reports").join(&broken).join("report.rvl"), b"not a bundle").unwrap();
    let latest = h.run_of("latest", triple, Some(PASSED)).await;

    let b = h.get(&format!("/api/reports/{latest}/baseline")).await;
    assert_eq!(b.status, StatusCode::OK, "{}", b.text());
    assert_eq!(b.json()["baseline"]["id"], first.as_str(), "{}", b.text());
    assert_eq!(h.get(&format!("/reports/{latest}/baseline")).await.status, StatusCode::OK);

    let dir = h._dir.path().display().to_string();
    for uri in [format!("/api/reports/{broken}/analysis"), format!("/api/reports/{broken}/baseline")] {
        let r = h.get(&uri).await;
        assert_eq!(r.status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}: {}", r.text());
        let text = r.text();
        assert!(!text.contains(&dir) && !text.contains("report.rvl"), "{uri} leaks a path: {text}");
        assert!(text.contains("server log"), "{uri}: {text}");
    }
}

#[tokio::test]
async fn report_lists_leave_out_the_gate_and_the_card_counts_only_slos_that_passed() {
    let h = harness().await;
    let gate = r#"{"passed": false, "slos": [{"name": "a", "passed": "yes"}, {"name": "b", "passed": true}, {"name": "c", "passed": 1}]}"#;
    let id = h.run_of("gated", ("shop", "peak", "staging"), Some(gate)).await;
    let list = h.get("/api/reports").await.json();
    let item = list["items"].as_array().unwrap().iter().find(|i| i["id"] == id.as_str()).unwrap().clone();
    assert!(item.get("gate").is_none(), "{item}");
    assert_eq!(h.get(&format!("/api/reports/{id}")).await.json()["gate"]["passed"], false);
    let html = h.get(&format!("/reports/{id}")).await.text();
    assert!(html.contains("1 of 3 SLOs met"), "{html}");
}
