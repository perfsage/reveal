//! Each tool's real-world output shape goes through the whole pipeline: detection, ingest, analysis
//! and every chart builder.

use reveal_engine::analysis::{analyze, SloConfig};
use reveal_engine::charts::{build, catalog, ChartQuery, Status};
use reveal_engine::ingest::{ingest_reader, IngestOptions, IngestOutput};
use reveal_engine::model::{FormatKind, Tool};
use std::io::Cursor;

fn ingest(text: &str) -> IngestOutput {
    ingest_reader(Box::new(Cursor::new(text.as_bytes().to_vec())), IngestOptions::default(), &|_| {})
        .unwrap_or_else(|e| panic!("ingest failed: {e}"))
}

/// Builds every chart the report says is available; none may error, and unavailable ones must say why.
fn exercise_every_chart(out: &IngestOutput) -> Vec<(String, Status)> {
    let analysis = analyze(&out.report, &SloConfig::default());
    catalog(&out.report)
        .into_iter()
        .map(|entry| {
            let chart = build(&out.report, &analysis, entry.id, &ChartQuery::default())
                .unwrap_or_else(|e| panic!("chart {} failed: {e}", entry.id));
            if chart.status == Status::Unavailable {
                assert!(chart.note.is_some(), "{} is unavailable without a reason", entry.id);
                assert!(!entry.available, "{} built as unavailable but the catalog lists it", entry.id);
            }
            (entry.id.to_string(), chart.status)
        })
        .collect()
}

fn status_of(charts: &[(String, Status)], id: &str) -> Status {
    charts.iter().find(|(c, _)| c == id).unwrap_or_else(|| panic!("no chart {id}")).1
}

const K6_JSON: &str = r#"{"type":"Metric","data":{"name":"http_reqs","type":"counter","contains":"default","thresholds":[],"submetrics":null},"metric":"http_reqs"}
{"type":"Metric","data":{"name":"http_req_duration","type":"trend","contains":"time","thresholds":[],"submetrics":null},"metric":"http_req_duration"}
{"type":"Point","data":{"time":"2026-03-01T10:00:00.100000000+00:00","value":1,"tags":{"method":"GET","name":"https://shop.test/products","status":"200","expected_response":"true","scenario":"default"}},"metric":"http_reqs"}
{"type":"Point","data":{"time":"2026-03-01T10:00:00.100000000+00:00","value":120.5,"tags":{"method":"GET","name":"https://shop.test/products","status":"200","expected_response":"true","scenario":"default"}},"metric":"http_req_duration"}
{"type":"Point","data":{"time":"2026-03-01T10:00:00.900000000+00:00","value":1,"tags":{"method":"POST","name":"https://shop.test/cart","status":"500","expected_response":"false","scenario":"default"}},"metric":"http_reqs"}
{"type":"Point","data":{"time":"2026-03-01T10:00:00.900000000+00:00","value":842.25,"tags":{"method":"POST","name":"https://shop.test/cart","status":"500","expected_response":"false","scenario":"default"}},"metric":"http_req_duration"}
{"type":"Point","data":{"time":"2026-03-01T10:00:01.500000000+00:00","value":1,"tags":{"method":"GET","name":"https://shop.test/products","status":"200","expected_response":"true","scenario":"default"}},"metric":"http_reqs"}
{"type":"Point","data":{"time":"2026-03-01T10:00:01.500000000+00:00","value":98.0,"tags":{"method":"GET","name":"https://shop.test/products","status":"200","expected_response":"true","scenario":"default"}},"metric":"http_req_duration"}
"#;

const K6_CSV: &str = "metric_name,timestamp,metric_value,check,error,error_code,expected_response,group,method,name,proto,scenario,service,status,subproto,tls_version,url,extra_tags,metadata
http_reqs,1772359200,1,,,,true,,GET,https://shop.test/products,HTTP/2.0,default,,200,,tls1.3,https://shop.test/products,,
http_req_duration,1772359200,120.5,,,,true,,GET,https://shop.test/products,HTTP/2.0,default,,200,,tls1.3,https://shop.test/products,,
http_reqs,1772359201,1,,,,false,,POST,https://shop.test/cart,HTTP/2.0,default,,500,,tls1.3,https://shop.test/cart,,
http_req_duration,1772359201,842.25,,,,false,,POST,https://shop.test/cart,HTTP/2.0,default,,500,,tls1.3,https://shop.test/cart,,
";

const LOCUST_REQUESTS: &str =
    "timestamp,name,response_time,response_length,success,exception,request_type,user_count
1772359200.101,/products,120.4,5120,True,,GET,5
1772359200.502,/cart,843.9,0,False,HTTPError('500 Server Error'),POST,5
1772359201.250,/products,97.6,5120,True,,GET,6
";

const LOCUST_HISTORY: &str = "Timestamp,User Count,Type,Name,Requests/s,Failures/s,50%,66%,75%,80%,90%,95%,98%,99%,99.9%,99.99%,100%,Total Request Count,Total Failure Count,Total Median Response Time,Total Average Response Time,Total Min Response Time,Total Max Response Time,Total Average Content Size
1772359200,5,GET,/products,2,0,100,110,120,125,140,150,160,170,180,180,180,2,0,100,105.3,90,180,5120
1772359200,5,POST,/cart,1,1,800,810,820,820,830,840,840,850,850,850,850,1,1,800,843.1,843,843,0
1772359200,5,,Aggregated,3,1,110,120,130,130,800,820,840,850,850,850,850,3,1,110,351.2,90,843,3413
1772359205,10,GET,/products,3,0,100,110,120,125,140,150,160,170,180,180,180,17,0,100,105.3,90,180,5120
1772359205,10,POST,/cart,2,1,800,810,820,820,830,840,840,850,850,850,850,6,2,800,843.1,843,900,0
1772359205,10,,Aggregated,5,1,110,120,130,130,800,820,840,850,850,850,850,23,2,110,351.2,90,900,3413
";

const GATLING_LOG: &str = "RUN\tcom.shop.CheckoutSimulation\tcheckoutsimulation\t1772359200000\t \t3.9.5
USER\tCheckout\t1\tSTART\t1772359200000
REQUEST\t\tGET /products\t1772359200100\t1772359200220\tOK\t 
REQUEST\t\tPOST /cart\t1772359200500\t1772359201342\tKO\tstatus.find.is(200), but actually found 500
USER\tCheckout\t1\tEND\t1772359201400
";

#[test]
fn k6_json_joins_metric_points_into_requests() {
    let out = ingest(K6_JSON);
    assert_eq!(out.report.meta.format, FormatKind::K6Json);
    assert_eq!(out.report.meta.tool, Tool::K6);
    assert_eq!(out.report.totals.rows, 3);
    let analysis = analyze(&out.report, &SloConfig::default());
    assert!(
        analysis.overall.error_rate_pct > 30.0 && analysis.overall.error_rate_pct < 35.0,
        "{}",
        analysis.overall.error_rate_pct
    );
    exercise_every_chart(&out);
}

#[test]
fn k6_csv_joins_rows_by_timestamp() {
    let out = ingest(K6_CSV);
    assert_eq!(out.report.meta.format, FormatKind::K6Csv);
    assert_eq!(out.report.totals.rows, 2);
    exercise_every_chart(&out);
}

#[test]
fn locust_request_log_keeps_failures_and_fractional_seconds() {
    let out = ingest(LOCUST_REQUESTS);
    assert_eq!(out.report.meta.format, FormatKind::LocustRequests);
    assert_eq!(out.report.totals.rows, 3);
    let analysis = analyze(&out.report, &SloConfig::default());
    assert!(analysis.overall.error_rate_pct > 30.0 && analysis.overall.error_rate_pct < 35.0);
    let charts = exercise_every_chart(&out);
    assert_ne!(status_of(&charts, "fig-rt-time"), Status::Unavailable);
}

#[test]
fn locust_stats_history_is_expanded_from_interval_aggregates() {
    let out = ingest(LOCUST_HISTORY);
    assert_eq!(out.report.meta.format, FormatKind::LocustStatsHistory);
    assert_eq!(out.report.meta.tool, Tool::Locust);
    assert!(out.report.totals.rows >= 2, "rows: {}", out.report.totals.rows);
    let charts = exercise_every_chart(&out);
    assert_eq!(
        status_of(&charts, "fig-rt-scatter"),
        Status::Unavailable,
        "aggregated input has no individual requests to scatter"
    );
    assert_ne!(status_of(&charts, "fig-throughput"), Status::Unavailable);
}

#[test]
fn gatling_simulation_log_reads_both_statuses() {
    let out = ingest(GATLING_LOG);
    assert_eq!(out.report.meta.format, FormatKind::GatlingLog);
    assert_eq!(out.report.meta.tool, Tool::Gatling);
    assert_eq!(out.report.totals.rows, 2);
    let analysis = analyze(&out.report, &SloConfig::default());
    assert!(analysis.overall.error_rate_pct > 49.0 && analysis.overall.error_rate_pct < 51.0);
    exercise_every_chart(&out);
}

#[test]
fn locust_listener_writes_the_columns_the_parser_expects() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../integrations/locust/reveal_locust.py");
    let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));
    let header = LOCUST_REQUESTS.lines().next().unwrap();
    let start = src.find("COLUMNS = (").expect("COLUMNS tuple in listener");
    let block = &src[start..start + src[start..].find(')').unwrap()];
    let cols: Vec<&str> = block.split('"').skip(1).step_by(2).collect();
    assert_eq!(cols.join(","), header);
}

const PERFSAGE_INGEST: &str = r#"{"schema":"perfsage.ingest/0","run":{"schema":"perfsage.run-context/1.0","run_id":"01J","project":"shop"}}
{"t":1772359200100,"e":120,"l":"GET /products","s":true,"c":"200","b":5120,"sb":310,"u":5,"tid":"vu-1","g":"inj-1","lat":80,"con":12}
{"t":1772359200500,"e":843,"l":"POST /cart","s":false,"c":"500","m":"Internal Server Error","u":5}
{"t":1772359201250,"e":98,"l":"GET /products","s":true,"future_field":{"x":1}}
{"schema":"perfsage.ingest/0"}
{"t":1772359201300.5,"e":10,"l":"GET /products","s":true}
{"t":1772359201400,"e":10,"l":"GET /products"}
{"t":1772359201400,"e":-4,"l":"GET /products","s":true}
not json
"#;

#[test]
fn perfsage_ingest_records_are_detected_and_parsed() {
    let out = ingest(PERFSAGE_INGEST);
    assert_eq!(out.report.meta.format, FormatKind::PerfsageIngest);
    assert_eq!(out.report.meta.tool, Tool::Perfsage);
    assert_eq!(out.report.totals.rows, 3, "headers are never requests");
    assert_eq!(out.report.meta.rejected, 4, "{:?}", out.report.meta.reject_reasons);
    let reasons: Vec<&str> = out.report.meta.reject_reasons.iter().map(|(r, _)| r.as_str()).collect();
    assert!(reasons.iter().any(|r| r.contains("invalid perfsage.ingest/0 record")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("missing required field s")), "{reasons:?}");
    assert!(reasons.iter().any(|r| r.contains("negative")), "{reasons:?}");
    assert_eq!(out.report.totals.min_ts, 1_772_359_200_100, "t is the request start");
    assert_eq!(out.report.totals.max_end_ts, 1_772_359_201_250 + 98, "the last request to finish");
    let analysis = analyze(&out.report, &SloConfig::default());
    assert!((analysis.overall.error_rate_pct - 100.0 / 3.0).abs() < 0.01);
    assert_eq!(out.report.totals.n_latency, 1);
    assert_eq!(out.report.totals.n_connect, 1);
    assert_eq!(out.report.totals.n_all, 2, "u is the active user count");
    exercise_every_chart(&out);
}

#[test]
fn perfsage_ingest_without_a_header_is_detected_from_the_record_keys() {
    let out = ingest("{\"l\":\"a\",\"s\":true,\"t\":1772359200000,\"e\":5}\n{\"t\":1772359200001,\"e\":7,\"l\":\"a\",\"s\":true}\n");
    assert_eq!(out.report.meta.format, FormatKind::PerfsageIngest);
    assert_eq!(out.report.totals.rows, 2);
}

#[test]
fn perfsage_ingest_files_may_be_gzip_or_zstd_compressed() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let gz = dir.path().join("run.ndjson.gz");
    let mut enc =
        flate2::write::GzEncoder::new(std::fs::File::create(&gz).unwrap(), flate2::Compression::fast());
    enc.write_all(PERFSAGE_INGEST.as_bytes()).unwrap();
    enc.finish().unwrap();
    let zst = dir.path().join("run.ndjson.zst");
    std::fs::write(&zst, zstd::encode_all(PERFSAGE_INGEST.as_bytes(), 3).unwrap()).unwrap();
    for path in [gz, zst] {
        let out = reveal_engine::ingest::ingest_path(&path, IngestOptions::default(), &|_| {})
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert_eq!(out.report.meta.format, FormatKind::PerfsageIngest, "{}", path.display());
        assert_eq!(out.report.totals.rows, 3, "{}", path.display());
    }
}

/// `spec-valid.ndjson` passes `perfsage-spec/tools/conform.py ingest`; `receiver-lenient.ndjson`
/// does not (BOM, integral floats, a `schema: null` line, negative optional values) but a
/// receiver must still read it.
#[test]
fn perfsage_ingest_fixtures_are_read_as_the_schema_requires() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/perfsage-ingest");
    let read = |name: &str| {
        reveal_engine::ingest::ingest_path(&dir.join(name), IngestOptions::default(), &|_| {})
            .unwrap_or_else(|e| panic!("{name}: {e}"))
    };
    let valid = read("spec-valid.ndjson");
    assert_eq!((valid.report.totals.rows, valid.report.meta.rejected), (3, 0));
    assert!(valid.warnings.is_empty(), "{:?}", valid.warnings);
    assert!(valid.run_context.as_deref().is_some_and(|c| c.contains("\"project\":\"shop\"")));

    let lenient = read("receiver-lenient.ndjson");
    assert_eq!(lenient.report.meta.format, FormatKind::PerfsageIngest);
    assert_eq!((lenient.report.totals.rows, lenient.report.meta.rejected), (3, 0), "{:?}", lenient.warnings);
    assert_eq!(lenient.report.totals.min_ts, 1_772_359_200_100);
    assert_eq!(lenient.report.totals.n_bytes, 1, "the negative b is dropped, the 5120.0 kept");
    assert_eq!(lenient.report.totals.n_latency, 0);
    assert_eq!(lenient.report.totals.n_connect, 0);
    assert_eq!(
        lenient.warnings,
        vec!["5 values dropped: negative value dropped: b is negative: -1".to_string()]
    );
    assert!(lenient.run_context.is_some(), "the header after a BOM still carries the Run Context");
}

#[test]
fn perfsage_ingest_header_carries_the_run_context() {
    let ctx = reveal_engine::parse::ingest0::header_run_context(PERFSAGE_INGEST.as_bytes()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&ctx.unwrap()).unwrap();
    assert_eq!(v["project"], "shop");
    assert_eq!(
        reveal_engine::parse::ingest0::header_run_context(b"{\"t\":1,\"e\":1,\"l\":\"a\",\"s\":true}\n")
            .unwrap(),
        None
    );
    let err =
        reveal_engine::parse::ingest0::header_run_context(b"{\"schema\":\"perfsage.ingest/0\",\"run\":7}\n")
            .unwrap_err();
    assert!(err.contains("run") && err.contains('7'), "{err}");
}
