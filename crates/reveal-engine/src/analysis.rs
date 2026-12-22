//! Run-level analysis derived from a frozen [`Report`]: KPIs, warmup, SLO / Apdex
//! compliance, anomalies and rule-based recommendations.
//!
//! Rules and thresholds follow the 1.x releases. Whole-run figures
//! (overall and per-label percentiles, Apdex) are exact; figures restricted to
//! the steady-state window or to time buckets use the mergeable sketches
//! (≤ 0.5 % relative error) and snap the window to the stored bucket width.

use crate::rollup::sketch::Sketch;
use crate::rollup::{GlobalCell, LabelStats, Report};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Service-level objectives plus the Apdex threshold.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SloConfig {
    pub p90_ms: f64,
    pub p99_ms: f64,
    pub error_rate_pct: f64,
    pub apdex_t: f64,
}

impl Default for SloConfig {
    fn default() -> Self {
        SloConfig { p90_ms: 1000.0, p99_ms: 3000.0, error_rate_pct: 1.0, apdex_t: 0.5 }
    }
}

/// Test timeline: first sample, end of warmup, end of the last response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub start_ms: i64,
    pub warmup_end_ms: i64,
    pub test_end_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub kind: String,
    pub severity: Severity,
    pub message: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SloResult {
    pub label: String,
    pub samples: u64,
    pub p90_ms: f64,
    pub p99_ms: f64,
    pub error_rate_pct: f64,
    pub apdex_score: f64,
    pub p90_compliant: bool,
    pub p99_compliant: bool,
    pub error_rate_compliant: bool,
    pub overall_compliant: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApdexRow {
    pub label: String,
    pub satisfied: u64,
    pub tolerating: u64,
    pub frustrated: u64,
    pub total: u64,
    pub apdex_score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelSummary {
    pub label: String,
    pub count: u64,
    pub error_count: u64,
    pub error_rate: f64,
    pub mean: f64,
    pub std: Option<f64>,
    pub min: i64,
    pub max: i64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub mean_bytes: Option<f64>,
    pub mean_latency: Option<f64>,
    pub mean_connect: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Overall {
    pub rows: u64,
    pub duration_s: f64,
    pub throughput_rps: f64,
    /// Failed requests / all requests.
    pub error_rate_pct: f64,
    /// Mean of per-label error fractions (the 1.x headline figure).
    pub error_rate_label_mean_pct: f64,
    pub mean: f64,
    pub std: Option<f64>,
    pub min: i64,
    pub max: i64,
    pub p50: f64,
    pub p75: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RtSpike {
    pub t_ms: i64,
    pub p95: f64,
    pub z_score: f64,
    pub is_anomaly: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ErrorSpike {
    pub t_ms: i64,
    pub error_count: u64,
    pub total_count: u64,
    pub error_rate: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Knee {
    pub knee_rps: f64,
    pub knee_p90_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anomalies {
    pub rt_spikes: Vec<RtSpike>,
    pub error_spikes: Vec<ErrorSpike>,
    pub knee: Option<Knee>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Analysis {
    pub config: SloConfig,
    pub window: Window,
    pub overall: Overall,
    pub labels: Vec<LabelSummary>,
    pub slo: Vec<SloResult>,
    pub slo_pass: bool,
    pub anomalies: Anomalies,
    pub recommendations: Vec<Recommendation>,
    pub verdict: Verdict,
}

/// Runs the full analysis.
pub fn analyze(report: &Report, config: &SloConfig) -> Analysis {
    let window = detect_warmup(report);
    let overall = overall(report);
    let labels: Vec<LabelSummary> = (0..report.labels.len()).map(|i| label_summary(report, i)).collect();
    let slo = slo_compliance(report, config, &window);
    let slo_pass = slo.iter().all(|r| r.overall_compliant);
    let ten = ten_second_buckets(report);
    let anomalies = Anomalies {
        rt_spikes: rt_spikes(&ten, 3.0),
        error_spikes: error_spikes(&ten, 0.05),
        knee: knee_point(&ten),
    };
    let recommendations = recommendations(report, &window, &labels, &slo, &ten, &anomalies);
    let verdict = if !slo_pass {
        Verdict::Fail
    } else if recommendations.iter().any(|r| r.severity <= Severity::Warning) {
        Verdict::Warn
    } else {
        Verdict::Pass
    };
    Analysis { config: *config, window, overall, labels, slo, slo_pass, anomalies, recommendations, verdict }
}

/// Warmup ends at the first 5 s bucket reaching 80 % of peak RPS (capped at half
/// the test); falls back to the first 10 % of the run.
pub fn detect_warmup(report: &Report) -> Window {
    let t = &report.totals;
    if t.rows == 0 {
        return Window::default();
    }
    let test_end_ms = t.max_end_ts;
    let duration = test_end_ms - t.min_ts;
    let fallback = t.min_ts + (duration as f64 * 0.10) as i64;
    let (eff, buckets) = report.global.resample(5);
    let rps = |n: u64| n as f64 / eff as f64;
    let peak = buckets.iter().map(|(_, c)| rps(c.n)).fold(0.0_f64, f64::max);
    let threshold = peak * 0.8;
    let max_warmup = t.min_ts + (duration as f64 * 0.5) as i64;
    let warmup_end_ms = match buckets.iter().find(|(_, c)| rps(c.n) >= threshold) {
        Some(&(start, _)) => start.min(max_warmup),
        None => fallback,
    };
    Window { start_ms: t.min_ts, warmup_end_ms, test_end_ms }
}

pub fn overall(report: &Report) -> Overall {
    let h = &report.overall_hist;
    let m = &report.overall_moments;
    let q = |p: f64| h.quantile(p).unwrap_or(0.0);
    let errors: u64 = report.per_label.iter().map(|l| l.errors).sum();
    let rows = report.totals.rows;
    let duration_s = report.span_ms() as f64 / 1000.0;
    let fractions: Vec<f64> =
        report.per_label.iter().filter(|l| l.count > 0).map(|l| l.errors as f64 / l.count as f64).collect();
    let label_mean =
        if fractions.is_empty() { 0.0 } else { fractions.iter().sum::<f64>() / fractions.len() as f64 };
    Overall {
        rows,
        duration_s,
        throughput_rps: if duration_s > 0.0 { rows as f64 / duration_s } else { 0.0 },
        error_rate_pct: if rows > 0 { errors as f64 * 100.0 / rows as f64 } else { 0.0 },
        error_rate_label_mean_pct: label_mean * 100.0,
        mean: m.mean,
        std: m.std(),
        min: report.per_label.iter().filter(|l| l.count > 0).map(|l| l.min).min().unwrap_or(0),
        max: report.totals.max_elapsed,
        p50: q(0.50),
        p75: q(0.75),
        p90: q(0.90),
        p95: q(0.95),
        p99: q(0.99),
        p999: q(0.999),
    }
}

fn mean_of(sum: u64, n: u64) -> Option<f64> {
    (n > 0).then(|| sum as f64 / n as f64)
}

pub fn label_summary(report: &Report, id: usize) -> LabelSummary {
    let l = &report.per_label[id];
    let q = |p: f64| l.hist.quantile(p).unwrap_or(0.0);
    LabelSummary {
        label: report.labels[id].clone(),
        count: l.count,
        error_count: l.errors,
        error_rate: if l.count > 0 { l.errors as f64 / l.count as f64 } else { 0.0 },
        mean: l.moments.mean,
        std: l.moments.std(),
        min: l.min,
        max: l.max,
        p50: q(0.50),
        p90: q(0.90),
        p95: q(0.95),
        p99: q(0.99),
        mean_bytes: mean_of(l.sum_bytes, l.n_bytes),
        mean_latency: mean_of(l.sum_lat, l.n_lat),
        mean_connect: mean_of(l.sum_conn, l.n_conn),
    }
}

fn apdex_score(satisfied: u64, tolerating: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (satisfied as f64 + tolerating as f64 * 0.5) / total as f64
    }
}

/// Whole-run Apdex per label (exact), ordered by label name.
pub fn apdex(report: &Report, t_seconds: f64) -> Vec<ApdexRow> {
    let t_ms = t_seconds * 1000.0;
    let f_ms = 4.0 * t_ms;
    let mut rows: Vec<ApdexRow> = report
        .per_label
        .iter()
        .enumerate()
        .filter(|(_, l)| l.count > 0)
        .map(|(i, l)| {
            let satisfied = l.hist.count_le(t_ms);
            let tolerating = l.hist.count_le(f_ms) - satisfied;
            ApdexRow {
                label: report.labels[i].clone(),
                satisfied,
                tolerating,
                frustrated: l.count - satisfied - tolerating,
                total: l.count,
                apdex_score: apdex_score(satisfied, tolerating, l.count),
            }
        })
        .collect();
    rows.sort_by(|a, b| a.label.cmp(&b.label));
    rows
}

/// Steady-state aggregate of one label.
struct Steady {
    n: u64,
    err: u64,
    sketch: Sketch,
    /// True when the window includes every bucket, so exact figures apply.
    whole_run: bool,
}

fn steady_window(l: &LabelStats, win: &Window) -> Steady {
    let half = l.series.width_ms() / 2;
    let mut s = Steady { n: 0, err: 0, sketch: Sketch::default(), whole_run: true };
    for (start, cell) in l.series.iter() {
        if start + half >= win.warmup_end_ms && start <= win.test_end_ms {
            s.n += cell.n;
            s.err += cell.err;
            s.sketch.merge(&cell.sketch);
        } else {
            s.whole_run = false;
        }
    }
    s
}

/// Per-label SLO compliance over the steady-state window.
pub fn slo_compliance(report: &Report, config: &SloConfig, win: &Window) -> Vec<SloResult> {
    let t_ms = config.apdex_t * 1000.0;
    let f_ms = 4.0 * t_ms;
    let mut out: Vec<SloResult> = Vec::new();
    for (i, l) in report.per_label.iter().enumerate() {
        let s = steady_window(l, win);
        let (samples, p90, p99, err_pct, apdex) = if s.whole_run {
            let sat = l.hist.count_le(t_ms);
            let tol = l.hist.count_le(f_ms) - sat;
            (
                l.count,
                l.hist.quantile(0.90),
                l.hist.quantile(0.99),
                l.errors as f64 * 100.0 / l.count.max(1) as f64,
                apdex_score(sat, tol, l.count),
            )
        } else {
            let sat = s.sketch.count_le(t_ms);
            let tol = s.sketch.count_le(f_ms) - sat;
            (
                s.n,
                s.sketch.quantile(0.90),
                s.sketch.quantile(0.99),
                s.err as f64 * 100.0 / s.n.max(1) as f64,
                apdex_score(sat, tol, s.n),
            )
        };
        let (Some(p90), Some(p99)) = (p90, p99) else { continue };
        let (p90_ok, p99_ok, err_ok) =
            (p90 <= config.p90_ms, p99 <= config.p99_ms, err_pct <= config.error_rate_pct);
        out.push(SloResult {
            label: report.labels[i].clone(),
            samples,
            p90_ms: p90,
            p99_ms: p99,
            error_rate_pct: err_pct,
            apdex_score: apdex,
            p90_compliant: p90_ok,
            p99_compliant: p99_ok,
            error_rate_compliant: err_ok,
            overall_compliant: p90_ok && p99_ok && err_ok,
        });
    }
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

/// One 10 s bucket of the global series.
pub struct TenSecond {
    pub t_ms: i64,
    pub width_s: f64,
    pub n: u64,
    pub err: u64,
    pub p90: Option<f64>,
    pub p95: Option<f64>,
}

fn ten_second_buckets(report: &Report) -> Vec<TenSecond> {
    let (eff, cells): (i64, Vec<(i64, GlobalCell)>) = report.global.resample(10);
    cells
        .into_iter()
        .map(|(t_ms, c)| TenSecond {
            t_ms,
            width_s: eff as f64,
            n: c.n,
            err: c.err,
            p90: c.sketch.quantile(0.90),
            p95: c.sketch.quantile(0.95),
        })
        .collect()
}

fn rt_spikes(buckets: &[TenSecond], z_threshold: f64) -> Vec<RtSpike> {
    let pts: Vec<(i64, f64)> = buckets.iter().filter_map(|b| b.p95.map(|p| (b.t_ms, p))).collect();
    let n = pts.len();
    let plain = |pts: &[(i64, f64)]| {
        pts.iter().map(|&(t_ms, p95)| RtSpike { t_ms, p95, z_score: 0.0, is_anomaly: false }).collect()
    };
    if n < 2 {
        return plain(&pts);
    }
    let mean = pts.iter().map(|p| p.1).sum::<f64>() / n as f64;
    let std = (pts.iter().map(|p| (p.1 - mean).powi(2)).sum::<f64>() / (n - 1) as f64).sqrt();
    if std == 0.0 || !std.is_finite() {
        return plain(&pts);
    }
    pts.iter()
        .map(|&(t_ms, p95)| {
            let z = (p95 - mean) / std;
            RtSpike { t_ms, p95, z_score: z, is_anomaly: z.abs() > z_threshold }
        })
        .collect()
}

fn error_spikes(buckets: &[TenSecond], min_rate: f64) -> Vec<ErrorSpike> {
    let rows: Vec<ErrorSpike> = buckets
        .iter()
        .filter(|b| b.n > 0)
        .map(|b| ErrorSpike {
            t_ms: b.t_ms,
            error_count: b.err,
            total_count: b.n,
            error_rate: b.err as f64 / b.n as f64,
        })
        .collect();
    if rows.is_empty() {
        return rows;
    }
    let baseline = (rows.iter().map(|r| r.error_rate).sum::<f64>() / rows.len() as f64).max(0.001);
    rows.into_iter().filter(|r| r.error_rate > min_rate && r.error_rate > 2.0 * baseline).collect()
}

/// Saturation knee: first load level where p90 jumps beyond twice the baseline
/// slope and doubles the baseline latency (buckets ordered by RPS).
fn knee_point(buckets: &[TenSecond]) -> Option<Knee> {
    let mut pts: Vec<(f64, f64)> =
        buckets.iter().filter_map(|b| b.p90.map(|p| (b.n as f64 / b.width_s, p))).collect();
    if pts.len() < 3 {
        return None;
    }
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let n_base = (pts.len() / 4).max(1);
    let deltas: Vec<f64> = pts.windows(2).map(|w| w[1].1 - w[0].1).collect();
    let slope = (deltas[..n_base.min(deltas.len())].iter().sum::<f64>() / n_base as f64).max(0.1);
    let base_rt = pts[..n_base].iter().map(|p| p.1).sum::<f64>() / n_base as f64;
    deltas
        .iter()
        .enumerate()
        .find(|(i, &d)| d > 2.0 * slope && pts[i + 1].1 > 2.0 * base_rt)
        .map(|(i, _)| Knee { knee_rps: pts[i + 1].0, knee_p90_ms: pts[i + 1].1 })
}

fn rec(kind: &str, severity: Severity, message: String, data: Value) -> Recommendation {
    Recommendation { kind: kind.to_string(), severity, message, data }
}

fn recommendations(
    report: &Report,
    win: &Window,
    labels: &[LabelSummary],
    slo: &[SloResult],
    ten: &[TenSecond],
    anomalies: &Anomalies,
) -> Vec<Recommendation> {
    let mut recs: Vec<Recommendation> = Vec::new();

    for l in labels.iter().filter(|l| l.count > 0) {
        let p50 = if l.p50 == 0.0 { 1.0 } else { l.p50 };
        let ratio = l.p99 / p50.max(1.0);
        let data = json!({"label": l.label, "ratio": ratio, "p50": p50, "p99": l.p99});
        if ratio > 10.0 {
            let m = format!("Label '{}': p99/p50 ratio is {ratio:.1}x (threshold: 10x)", l.label);
            recs.push(rec("tail_latency_ratio", Severity::Critical, m, data));
        } else if ratio > 5.0 {
            let m = format!("Label '{}': p99/p50 ratio is {ratio:.1}x (threshold: 5x)", l.label);
            recs.push(rec("tail_latency_ratio", Severity::Warning, m, data));
        }
    }

    if let Some(k) = anomalies.knee {
        let m = format!("Saturation knee at {:.1} RPS (p90: {:.0} ms)", k.knee_rps, k.knee_p90_ms);
        recs.push(rec(
            "saturation_knee",
            Severity::Warning,
            m,
            json!({"knee_rps": k.knee_rps, "knee_p90_ms": k.knee_p90_ms}),
        ));
    }

    let max_err = ten.iter().filter(|b| b.n > 0).map(|b| b.err as f64 / b.n as f64).fold(0.0_f64, f64::max);
    if max_err > 0.10 {
        let m = format!("Error rate spike: {:.1}% in a time bucket", max_err * 100.0);
        recs.push(rec("error_spike", Severity::Critical, m, json!({"max_error_rate": max_err})));
    }

    for r in slo.iter().filter(|r| !r.overall_compliant) {
        let m = format!(
            "Label '{}' fails SLO: p90={:.0} ms, p99={:.0} ms, error={:.2}%",
            r.label, r.p90_ms, r.p99_ms, r.error_rate_pct
        );
        recs.push(rec(
            "slo_violation",
            Severity::Critical,
            m,
            json!({
                "label": r.label,
                "p90_ms": r.p90_ms,
                "p99_ms": r.p99_ms,
                "error_rate_pct": r.error_rate_pct,
            }),
        ));
    }

    if report.totals.rows > 0 {
        let secs = (win.warmup_end_ms - win.start_ms) as f64 / 1000.0;
        let m = format!("Auto-detected warmup: {secs:.1} s; steady state starts at {secs:.1} s");
        recs.push(rec(
            "warmup_window",
            Severity::Info,
            m,
            json!({"warmup_duration_s": secs, "warmup_end_ms": win.warmup_end_ms}),
        ));
    }

    for l in labels.iter().filter(|l| l.count > 0) {
        let mean = if l.mean == 0.0 { 1.0 } else { l.mean };
        let std = l.std.unwrap_or(0.0);
        let cv = std / mean.max(1.0);
        if cv > 1.0 {
            let m = format!("Label '{}': high response time variability (CV={cv:.2})", l.label);
            recs.push(rec(
                "high_variability",
                Severity::Warning,
                m,
                json!({"label": l.label, "cv": cv, "mean": mean, "std": std}),
            ));
        }
    }

    if let Some(cold) = cold_start(report, win) {
        let (first, overall) = cold;
        if first > overall * 2.0 && first > 0.01 {
            let m = format!(
                "Cold start: first 30 s error rate {:.1}% vs overall {:.1}%",
                first * 100.0,
                overall * 100.0
            );
            recs.push(rec(
                "cold_start_detected",
                Severity::Info,
                m,
                json!({"first_30s_error_rate": first, "overall_error_rate": overall}),
            ));
        }
    }

    recs.sort_by_key(|r| r.severity);
    recs
}

/// Error rate of the first 30 s versus the whole run.
fn cold_start(report: &Report, win: &Window) -> Option<(f64, f64)> {
    let (mut n, mut err) = (0u64, 0u64);
    for (start, c) in report.global.iter() {
        if start < win.start_ms + 30_000 {
            n += c.n;
            err += c.err;
        }
    }
    let total: u64 = report.totals.rows;
    let total_err: u64 = report.per_label.iter().map(|l| l.errors).sum();
    (n > 0 && total > 0).then(|| (err as f64 / n as f64, total_err as f64 / total as f64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{block, GenSpec};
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

    /// Builds a report from explicit `(ts_ms, label, elapsed, ok)` samples.
    fn report_of(rows: &[(i64, &str, i64, bool)]) -> Report {
        let mut r = Rollup::new(1);
        for &(ts, label, elapsed, ok) in rows {
            r.add(&SampleRef {
                ts_ms: ts,
                elapsed,
                label,
                response_code: if ok { "200" } else { "500" },
                success: Some(ok),
                bytes: Some(100),
                sent_bytes: None,
                grp_threads: Some(1),
                all_threads: Some(1),
                latency: None,
                idle_time: None,
                connect: None,
                url: "",
                weight: 1,
            })
            .unwrap();
        }
        let mut rep = r.finish(meta());
        rep.prepare();
        rep
    }

    const T0: i64 = 1_700_000_000_000;

    #[test]
    fn warmup_ends_at_first_bucket_reaching_80_percent_of_peak() {
        // 5 s buckets: 1 req, 2 req, then 10 req/bucket.
        let mut rows = vec![(T0 + 1_000, "a", 10, true)];
        rows.extend((0..2).map(|i| (T0 + 5_000 + i * 100, "a", 10, true)));
        rows.extend((0..40).map(|i| (T0 + 10_000 + i * 250, "a", 10, true)));
        let rep = report_of(&rows);
        let w = detect_warmup(&rep);
        assert_eq!(w.warmup_end_ms, T0 + 10_000 - (T0 + 10_000) % 5_000);
        assert_eq!(w.start_ms, T0 + 1_000);
        assert_eq!(w.test_end_ms, T0 + 10_000 + 39 * 250 + 10);
    }

    #[test]
    fn the_test_ends_when_the_last_request_finishes() {
        // A slow first request must not stretch the run: the last one starts at 100 s and takes 10 ms.
        let mut rows: Vec<(i64, &str, i64, bool)> = vec![(T0, "slow", 60_000, true)];
        rows.extend((1..=100).map(|i| (T0 + i * 1_000, "a", 10, true)));
        let rep = report_of(&rows);
        assert_eq!(detect_warmup(&rep).test_end_ms, T0 + 100_010);
        assert!((overall(&rep).duration_s - 100.01).abs() < 1e-9);
        assert!((overall(&rep).throughput_rps - 101.0 / 100.01).abs() < 1e-9);
    }

    #[test]
    fn warmup_is_capped_at_half_the_duration() {
        // Peak arrives only in the last bucket; warmup must stop at 50 %.
        let mut rows: Vec<(i64, &str, i64, bool)> = (0..10).map(|i| (T0 + i * 1_000, "a", 1, true)).collect();
        rows.extend((0..100).map(|i| (T0 + 95_000 + i * 40, "a", 1, true)));
        let rep = report_of(&rows);
        let w = detect_warmup(&rep);
        let dur = w.test_end_ms - w.start_ms;
        assert!(w.warmup_end_ms <= w.start_ms + dur / 2, "{w:?}");
    }

    #[test]
    fn apdex_uses_configured_threshold_and_exact_counts() {
        let rows: Vec<_> = [100, 400, 500, 501, 1500, 2000, 2001, 5000]
            .iter()
            .enumerate()
            .map(|(i, &e)| (T0 + i as i64 * 10, "a", e, true))
            .collect();
        let rep = report_of(&rows);
        let a = &apdex(&rep, 0.5)[0];
        assert_eq!((a.satisfied, a.tolerating, a.frustrated, a.total), (3, 3, 2, 8));
        assert!((a.apdex_score - (3.0 + 1.5) / 8.0).abs() < 1e-12);
    }

    #[test]
    fn slo_fails_when_p90_exceeds_target() {
        let rows: Vec<_> = (0..200).map(|i| (T0 + i * 100, "slow", 2_000 + i, true)).collect();
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        assert!(!a.slo_pass);
        assert_eq!(a.verdict, Verdict::Fail);
        assert!(a.recommendations.iter().any(|r| r.kind == "slo_violation"));
        assert_eq!(a.recommendations[0].severity, Severity::Critical);
    }

    #[test]
    fn healthy_run_passes_with_only_info() {
        let rows: Vec<_> = (0..600).map(|i| (T0 + i * 100, "ok", 100 + (i % 7), true)).collect();
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        assert!(a.slo_pass);
        assert_eq!(a.verdict, Verdict::Pass);
        assert!(a.recommendations.iter().all(|r| r.severity == Severity::Info), "{:?}", a.recommendations);
        assert!(a.overall.p50 > 99.0 && a.overall.p50 < 110.0);
    }

    #[test]
    fn error_spike_and_cold_start_are_reported() {
        let mut rows: Vec<(i64, &str, i64, bool)> = Vec::new();
        for i in 0..1_000 {
            let ts = T0 + i * 100;
            let in_first_30s = i < 300;
            rows.push((ts, "svc", 50, !(in_first_30s && i % 2 == 0)));
        }
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        let kinds: Vec<&str> = a.recommendations.iter().map(|r| r.kind.as_str()).collect();
        assert!(kinds.contains(&"error_spike"), "{kinds:?}");
        assert!(kinds.contains(&"cold_start_detected"), "{kinds:?}");
        assert!(!a.anomalies.error_spikes.is_empty());
    }

    #[test]
    fn tail_ratio_and_variability_rules_fire() {
        let mut rows: Vec<(i64, &str, i64, bool)> =
            (0..980).map(|i| (T0 + i * 50, "spiky", 20, true)).collect();
        rows.extend((0..20).map(|i| (T0 + 49_000 + i * 10, "spiky", 9_000, true)));
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        let kinds: Vec<&str> = a.recommendations.iter().map(|r| r.kind.as_str()).collect();
        assert!(kinds.contains(&"tail_latency_ratio"), "{kinds:?}");
        assert!(kinds.contains(&"high_variability"), "{kinds:?}");
    }

    #[test]
    fn rt_spike_detection_flags_a_single_outlier_bucket() {
        let mut rows: Vec<(i64, &str, i64, bool)> = Vec::new();
        for b in 0..40i64 {
            let el = if b == 25 { 5_000 } else { 100 + b % 3 };
            for i in 0..20 {
                rows.push((T0 + b * 10_000 + i * 400, "a", el, true));
            }
        }
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        let flagged: Vec<&RtSpike> = a.anomalies.rt_spikes.iter().filter(|s| s.is_anomaly).collect();
        assert_eq!(flagged.len(), 1);
        assert!((flagged[0].p95 - 5_000.0).abs() < 50.0);
    }

    #[test]
    fn knee_detected_when_latency_jumps_with_load() {
        // Ten-second buckets with growing RPS; latency explodes at the top.
        let mut rows: Vec<(i64, &str, i64, bool)> = Vec::new();
        for b in 0..20i64 {
            let per_bucket = 10 + b * 5;
            let el = if b >= 15 { 2_000 } else { 100 + b };
            for i in 0..per_bucket {
                rows.push((T0 + b * 10_000 + i * (10_000 / per_bucket), "a", el, true));
            }
        }
        let rep = report_of(&rows);
        let a = analyze(&rep, &SloConfig::default());
        let k = a.anomalies.knee.expect("knee");
        assert!(k.knee_p90_ms > 1_500.0, "{k:?}");
    }

    #[test]
    fn analysis_runs_on_generated_traffic() {
        let spec = GenSpec::new(FormatKind::JmeterCsv, 200_000);
        let mut buf = crate::gen::header(&spec);
        let header_len = buf.len();
        buf.extend_from_slice(&block(&spec, 0, 200_000));
        let det = crate::parse::detect(&buf[..buf.len().min(65_536)], None, None).unwrap();
        let mut r = Rollup::new(7);
        det.parser.parse_block(&buf[header_len..], &mut Feed(&mut r));
        let rep = r.finish(meta());
        let a = analyze(&rep, &SloConfig::default());
        assert_eq!(a.overall.rows, 200_000);
        assert_eq!(a.labels.len(), rep.labels.len());
        assert!(a.overall.p99 >= a.overall.p90 && a.overall.p90 >= a.overall.p50);
        assert!(serde_json::to_string(&a).is_ok());
    }
}
