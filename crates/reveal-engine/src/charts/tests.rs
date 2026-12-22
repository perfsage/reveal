use super::*;
use crate::analysis::{analyze, SloConfig};
use crate::gen::{block, header, GenSpec};
use crate::model::{FormatKind, RowSink, SampleRef, Tool};
use crate::rollup::{Meta, Rollup};

struct Feed<'a>(&'a mut Rollup);
impl RowSink for Feed<'_> {
    fn sample(&mut self, s: &SampleRef<'_>) {
        self.0.add(s).expect("sample within the bucket budgets");
    }
    fn reject(&mut self, _r: &str, _raw: &[u8]) {}
}

fn meta() -> Meta {
    Meta {
        tool: Tool::Jmeter,
        format: FormatKind::JmeterCsv,
        source_name: "t".into(),
        size_bytes: 0,
        rejected: 0,
        reject_reasons: vec![],
        ingest_secs: 0.0,
        engine_version: "t".into(),
    }
}

fn generated(rows: u64) -> Report {
    let spec = GenSpec::new(FormatKind::JmeterCsv, rows);
    let mut buf = header(&spec);
    let header_len = buf.len();
    buf.extend_from_slice(&block(&spec, 0, rows));
    let det = crate::parse::detect(&buf[..buf.len().min(65_536)], None, None).unwrap();
    let mut r = Rollup::new(11);
    det.parser.parse_block(&buf[header_len..], &mut Feed(&mut r));
    let mut rep = r.finish(meta());
    rep.prepare();
    rep
}

fn sample<'a>(ts: i64, label: &'a str, el: i64, bytes: Option<i64>) -> SampleRef<'a> {
    SampleRef {
        ts_ms: ts,
        elapsed: el,
        label,
        response_code: "200",
        success: Some(true),
        bytes,
        sent_bytes: None,
        grp_threads: None,
        all_threads: None,
        latency: None,
        idle_time: None,
        connect: None,
        url: "",
        weight: 1,
    }
}

#[test]
fn every_chart_builds_with_a_compact_valid_payload() {
    let rep = generated(120_000);
    let a = analyze(&rep, &SloConfig::default());
    let q = ChartQuery::default();
    assert_eq!(CHARTS.len(), 29);
    for def in &CHARTS {
        let chart = build(&rep, &a, def.id, &q).unwrap_or_else(|e| panic!("{}: {e}", def.id));
        assert_eq!(chart.status, Status::Ok, "{}: {:?}", def.id, chart.note);
        let json = serde_json::to_string(&chart).unwrap();
        assert!(json.len() < 600_000, "{} payload {} bytes", def.id, json.len());
        if chart.kind == "echarts" {
            assert!(chart.option.get("series").is_some(), "{} has no series", def.id);
        } else {
            assert!(chart.table.is_some());
        }
    }
}

#[test]
fn label_filter_changes_data_and_is_reported() {
    let rep = generated(60_000);
    let a = analyze(&rep, &SloConfig::default());
    let one = rep.labels[0].clone();
    let all = build(&rep, &a, "fig-throughput", &ChartQuery::default()).unwrap();
    let q = ChartQuery { labels: vec![one], ..ChartQuery::default() };
    let some = build(&rep, &a, "fig-throughput", &q).unwrap();
    assert!(!all.label_filter_applied);
    assert!(some.label_filter_applied);
    assert_ne!(all.option["series"][0]["data"], some.option["series"][0]["data"]);
    let threads = build(&rep, &a, "fig-threads", &q).unwrap();
    assert!(!threads.label_filter_applied, "global-only charts must say the filter was ignored");
}

#[test]
fn time_range_restricts_buckets_and_is_reported() {
    let rep = generated(60_000);
    let a = analyze(&rep, &SloConfig::default());
    let (lo, hi) = (rep.totals.min_ts + 20_000, rep.totals.min_ts + 40_000);
    let q = ChartQuery { from_ms: Some(lo), to_ms: Some(hi), ..ChartQuery::default() };
    let c = build(&rep, &a, "fig-throughput", &q).unwrap();
    assert!(c.range_applied);
    let data = c.option["series"][0]["data"].as_array().unwrap();
    assert!(!data.is_empty());
    for p in data {
        let t = p[0].as_i64().unwrap();
        assert!(t + 5_000 > lo && t < hi, "bucket {t} outside [{lo}, {hi})");
    }
    let hist = build(&rep, &a, "fig-histogram", &q).unwrap();
    assert!(hist.note.as_deref().unwrap_or("").contains("approximate"));
}

#[test]
fn zoom_into_a_range_never_coarsens_beyond_the_point_budget() {
    let rep = generated(60_000);
    let a = analyze(&rep, &SloConfig::default());
    let q = ChartQuery { max_points: 50, ..ChartQuery::default() };
    let c = build(&rep, &a, "fig-rt-time", &q).unwrap();
    for s in c.option["series"].as_array().unwrap() {
        if s["type"] == "line" {
            assert!(s["data"].as_array().unwrap().len() <= 50 + 1, "{}", s["name"]);
        }
    }
}

#[test]
fn unknown_chart_and_label_are_explicit_errors() {
    let rep = generated(1_000);
    let a = analyze(&rep, &SloConfig::default());
    let e = build(&rep, &a, "fig-nope", &ChartQuery::default()).unwrap_err();
    assert!(e.to_string().contains("fig-nope"));
    let q = ChartQuery { labels: vec!["missing-label".into()], ..ChartQuery::default() };
    let e = build(&rep, &a, "fig-rt-time", &q).unwrap_err();
    assert!(e.to_string().contains("missing-label"));
}

#[test]
fn charts_needing_absent_columns_are_unavailable_not_empty() {
    let mut r = Rollup::new(1);
    for i in 0..500 {
        r.add(&sample(1_700_000_000_000 + i * 20, "a", 100 + i % 50, None)).unwrap();
    }
    let rep = r.finish(meta());
    let a = analyze(&rep, &SloConfig::default());
    for id in
        ["fig-bytes", "fig-throughput-efficiency", "fig-threads", "fig-rt-concurrency", "fig-components"]
    {
        let c = build(&rep, &a, id, &ChartQuery::default()).unwrap();
        assert_eq!(c.status, Status::Unavailable, "{id}");
        assert!(c.note.unwrap().starts_with("Not available for this source"));
    }
    let ok = build(&rep, &a, "fig-rt-time", &ChartQuery::default()).unwrap();
    assert_eq!(ok.status, Status::Ok);
}

#[test]
fn apdex_chart_uses_the_configured_threshold() {
    let mut r = Rollup::new(1);
    for i in 0..100 {
        r.add(&sample(1_700_000_000_000 + i * 10, "a", if i < 50 { 300 } else { 900 }, Some(1))).unwrap();
    }
    let mut rep = r.finish(meta());
    rep.prepare();
    let strict = analyze(&rep, &SloConfig { apdex_t: 0.25, ..SloConfig::default() });
    let lax = analyze(&rep, &SloConfig { apdex_t: 1.0, ..SloConfig::default() });
    let score = |a: &crate::analysis::Analysis| {
        build(&rep, a, "fig-apdex", &ChartQuery::default()).unwrap().option["series"][0]["data"][0]["value"]
            .as_f64()
            .unwrap()
    };
    assert!((score(&strict) - 0.5).abs() < 1e-9, "300 ms > 250 ms, 900 ms ≤ 1000 ms: half tolerating");
    assert!((score(&lax) - 1.0).abs() < 1e-9);
}

#[test]
fn lttb_keeps_endpoints_and_the_spike() {
    let mut pts: Vec<(f64, f64)> = (0..10_000).map(|i| (i as f64, (i % 7) as f64)).collect();
    pts[5_000].1 = 1_000.0;
    let out = lttb(&pts, 200);
    assert_eq!(out.len(), 200);
    assert_eq!(out[0], pts[0]);
    assert_eq!(out[199], pts[9_999]);
    assert!(out.iter().any(|p| p.1 == 1_000.0), "the spike must survive downsampling");
    assert_eq!(lttb(&pts[..50], 200).len(), 50);
}

#[test]
fn boxplot_stats_match_exact_quantiles() {
    let rep = generated(30_000);
    let a = analyze(&rep, &SloConfig::default());
    let c = build(&rep, &a, "fig-boxplots", &ChartQuery::default()).unwrap();
    let names = c.option["yAxis"]["data"].as_array().unwrap();
    let boxes = c.option["series"][0]["data"].as_array().unwrap();
    for (name, b) in names.iter().zip(boxes) {
        let id = rep.label_id(name.as_str().unwrap()).unwrap();
        let h = &rep.per_label[id].hist;
        assert!((b[2].as_f64().unwrap() - h.quantile(0.5).unwrap()).abs() < 0.06);
        assert!((b[1].as_f64().unwrap() - h.quantile(0.25).unwrap()).abs() < 0.06);
        assert!((b[3].as_f64().unwrap() - h.quantile(0.75).unwrap()).abs() < 0.06);
    }
}

#[test]
fn heatmap_counts_cover_every_request() {
    let rep = generated(30_000);
    let a = analyze(&rep, &SloConfig::default());
    let c = build(&rep, &a, "fig-heatmap", &ChartQuery::default()).unwrap();
    let total: u64 =
        c.option["series"][0]["data"].as_array().unwrap().iter().map(|p| p[2].as_u64().unwrap()).sum();
    assert_eq!(total, 30_000);
    // The label-filtered path derives classes from sketches and must still sum correctly.
    let q = ChartQuery { labels: vec![rep.labels[0].clone()], ..ChartQuery::default() };
    let f = build(&rep, &a, "fig-heatmap", &q).unwrap();
    let ft: u64 =
        f.option["series"][0]["data"].as_array().unwrap().iter().map(|p| p[2].as_u64().unwrap()).sum();
    assert_eq!(ft, rep.per_label[0].count);
}

#[test]
fn catalog_lists_every_chart_and_explains_unavailable_ones() {
    let mut rep = Rollup::new(1);
    rep.add(&sample(1_000, "a", 10, None)).unwrap();
    rep.add(&sample(2_000, "a", 20, None)).unwrap();
    let mut rep = rep.finish(meta());
    rep.prepare();
    let cat = catalog(&rep);
    assert_eq!(cat.len(), CHARTS.len());
    let bytes = cat.iter().find(|c| c.id == "fig-bytes").unwrap();
    assert!(!bytes.available);
    assert!(bytes.reason.as_deref().unwrap().starts_with("Not available for this source:"));
    assert!(cat.iter().find(|c| c.id == "fig-rt-time").unwrap().available);
}
