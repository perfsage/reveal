//! Evaluates `perfsage.yaml` SLOs against a report.
//!
//! The whole run (`window: full`) is evaluated on the exact per-label and overall
//! histograms, with the requested percentile method. The steady-state window (from the end
//! of warmup to the last response) is assembled from the time-bucketed sketches, so
//! percentiles there are approximate (≤ 0.5 % relative error) unless the window covers every
//! bucket. Every result says which it is.

use crate::analysis::Window;
use crate::project::{Comparison, PercentileMethod, Slo, SloMetric, SloWindow};
use crate::rollup::hist::SortedHist;
use crate::rollup::sketch::Sketch;
use crate::rollup::Report;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SloOutcome {
    pub name: String,
    pub label: String,
    pub metric: SloMetric,
    pub threshold: f64,
    pub comparison: Comparison,
    pub percentile_method: Option<PercentileMethod>,
    pub window: SloWindow,
    /// The measured value; `None` when there was nothing to measure (which fails the SLO).
    pub value: Option<f64>,
    pub unit: &'static str,
    /// Requests in the evaluated window.
    pub samples: u64,
    pub passed: bool,
    /// `exact (nearest-rank)`, `exact (linear)`, `exact`, or `sketch (≤0.5 % relative error)`.
    pub computed_as: String,
    pub note: Option<String>,
}

impl SloOutcome {
    /// One line for logs and test reports.
    pub fn describe(&self) -> String {
        let target = if self.label == "*" { "all requests".to_string() } else { self.label.clone() };
        let unit = if self.unit.is_empty() { String::new() } else { format!(" {}", self.unit) };
        let value = match self.value {
            Some(v) => format!("is {}{unit}", round_for(self.metric, v)),
            None => "has no value".to_string(),
        };
        let mut s = format!(
            "{}: {} of {target} {value}, objective {} {}{unit} ({} window, {})",
            self.name,
            self.metric.as_str(),
            self.comparison.symbol(),
            round_for(self.metric, self.threshold),
            self.window.as_str(),
            self.computed_as,
        );
        if let Some(note) = &self.note {
            s.push_str(&format!("; {note}"));
        }
        s
    }
}

/// A value rounded for display: 2 decimals for rates and Apdex, 1 otherwise.
pub fn round_for(metric: SloMetric, v: f64) -> String {
    match metric {
        SloMetric::ErrorRatePct | SloMetric::Apdex => format!("{v:.2}"),
        _ => format!("{v:.1}"),
    }
    .trim_end_matches('0')
    .trim_end_matches('.')
    .to_string()
}

enum Dist<'a> {
    Exact(&'a SortedHist),
    Sketch(Sketch),
}

/// Requests of one target in one window.
struct Slice<'a> {
    n: u64,
    errors: u64,
    duration_s: f64,
    dist: Dist<'a>,
}

const SKETCH: &str = "sketch (≤0.5 % relative error)";

/// Requests of a series whose buckets fall in the steady-state window (same rule as the
/// analysis): `(n, errors, sketch, first bucket start, every bucket included)`.
fn steady<'c, I>(cells: I, width_ms: i64, win: &Window) -> (u64, u64, Sketch, Option<i64>, bool)
where
    I: Iterator<Item = (i64, u64, u64, &'c Sketch)>,
{
    let half = width_ms / 2;
    let (mut n, mut errors, mut sketch, mut first, mut whole) = (0, 0, Sketch::default(), None, true);
    for (start, cn, cerr, cs) in cells {
        if start + half >= win.warmup_end_ms && start <= win.test_end_ms {
            n += cn;
            errors += cerr;
            sketch.merge(cs);
            first = Some(first.map_or(start, |f: i64| f.min(start)));
        } else {
            whole = false;
        }
    }
    (n, errors, sketch, first, whole)
}

fn slice<'a>(report: &'a Report, label: &str, window: SloWindow, win: &Window) -> Option<Slice<'a>> {
    let span_s = report.span_ms() as f64 / 1000.0;
    let (hist, n, errors) = if label == "*" {
        let errors = report.per_label.iter().map(|l| l.errors).sum();
        (&report.overall_hist, report.totals.rows, errors)
    } else {
        let l = &report.per_label[report.label_id(label)?];
        (&l.hist, l.count, l.errors)
    };
    let exact = Slice { n, errors, duration_s: span_s, dist: Dist::Exact(hist) };
    if window == SloWindow::Full {
        return Some(exact);
    }
    let (sn, serr, sketch, first, whole) = if label == "*" {
        let g = &report.global;
        steady(g.iter().map(|(s, c)| (s, c.n, c.err, &c.sketch)), g.width_ms(), win)
    } else {
        let l = &report.per_label[report.label_id(label)?];
        steady(l.series.iter().map(|(s, c)| (s, c.n, c.err, &c.sketch)), l.series.width_ms(), win)
    };
    if whole {
        return Some(exact);
    }
    let duration_s = first.map_or(0.0, |f| (win.test_end_ms - f).max(0) as f64 / 1000.0);
    Some(Slice { n: sn, errors: serr, duration_s, dist: Dist::Sketch(sketch) })
}

/// Nearest-rank percentile: the smallest value with at least `q·n` values at or below it.
fn nearest_rank_index(n: u64, q: f64) -> u64 {
    ((q * n as f64).ceil() as u64).clamp(1, n) - 1
}

fn percentile(dist: &Dist<'_>, n: u64, q: f64, method: Option<PercentileMethod>) -> (Option<f64>, String) {
    match dist {
        Dist::Exact(h) => match method {
            Some(PercentileMethod::NearestRank) => (
                (n > 0).then(|| f64::from(h.value_at_rank(nearest_rank_index(h.total(), q)))),
                "exact (nearest-rank)".into(),
            ),
            _ => (h.quantile(q), "exact (linear)".into()),
        },
        Dist::Sketch(s) => match method {
            Some(PercentileMethod::NearestRank) => {
                ((s.total() > 0).then(|| s.value_at_rank(nearest_rank_index(s.total(), q))), SKETCH.into())
            }
            _ => (s.quantile(q), SKETCH.into()),
        },
    }
}

fn apdex(dist: &Dist<'_>, n: u64, t_seconds: f64) -> Option<f64> {
    let t_ms = t_seconds * 1000.0;
    let (sat, le_f) = match dist {
        Dist::Exact(h) => (h.count_le(t_ms), h.count_le(4.0 * t_ms)),
        Dist::Sketch(s) => (s.count_le(t_ms), s.count_le(4.0 * t_ms)),
    };
    (n > 0).then(|| (sat as f64 + (le_f - sat) as f64 * 0.5) / n as f64)
}

/// Evaluates each SLO; Apdex uses the threshold `apdex_t` (seconds).
pub fn evaluate(report: &Report, win: &Window, slos: &[Slo], apdex_t: f64) -> Vec<SloOutcome> {
    slos.iter()
        .map(|slo| {
            let mut out = SloOutcome {
                name: slo.name.clone(),
                label: slo.label.clone(),
                metric: slo.metric,
                threshold: slo.threshold,
                comparison: slo.comparison,
                percentile_method: slo.percentile_method,
                window: slo.window,
                value: None,
                unit: slo.metric.unit(),
                samples: 0,
                passed: false,
                computed_as: "exact".into(),
                note: None,
            };
            let Some(s) = slice(report, &slo.label, slo.window, win) else {
                out.note = Some(format!("label {:?} does not occur in the results", slo.label));
                return out;
            };
            out.samples = s.n;
            if s.n == 0 {
                out.note = Some(format!("no requests in the {} window", slo.window.as_str()));
                return out;
            }
            let sketched = matches!(s.dist, Dist::Sketch(_));
            out.value = match slo.metric {
                SloMetric::ErrorRatePct => Some(s.errors as f64 * 100.0 / s.n as f64),
                SloMetric::ThroughputRps => (s.duration_s > 0.0).then(|| s.n as f64 / s.duration_s),
                SloMetric::Apdex => {
                    if sketched {
                        out.computed_as = SKETCH.into();
                    }
                    apdex(&s.dist, s.n, apdex_t)
                }
                m => {
                    let q = m.quantile().expect("percentile metric");
                    let (v, how) = percentile(&s.dist, s.n, q, slo.percentile_method);
                    out.computed_as = how;
                    v
                }
            };
            if slo.metric == SloMetric::Apdex {
                out.note = Some(format!("Apdex T = {apdex_t} s"));
            }
            if out.value.is_none() && out.note.is_none() {
                out.note = Some("the window has no duration".into());
            }
            out.passed = out.value.is_some_and(|v| slo.comparison.holds(v, slo.threshold));
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::detect_warmup;
    use crate::ingest::{ingest_reader, IngestOptions};

    /// 100 requests of `a` (1..=100 ms, 10 failed) and 20 of `b`, one per 100 ms.
    fn report() -> Report {
        let mut csv = String::from("timeStamp,elapsed,label,responseCode,success\n");
        for i in 0..100 {
            let ok = if i % 10 == 0 { "false" } else { "true" };
            csv.push_str(&format!("{},{},a,200,{ok}\n", 1_700_000_000_000i64 + i * 100, i + 1));
        }
        for i in 0..20 {
            csv.push_str(&format!("{},{},b,200,true\n", 1_700_000_000_000i64 + i * 500, 2000));
        }
        ingest_reader(Box::new(std::io::Cursor::new(csv.into_bytes())), IngestOptions::default(), &|_| {})
            .unwrap()
            .report
    }

    fn slo(label: &str, metric: SloMetric, threshold: f64, method: Option<PercentileMethod>) -> Slo {
        Slo {
            name: format!("{label}-{}", metric.as_str()),
            label: label.into(),
            metric,
            threshold,
            comparison: if matches!(metric, SloMetric::ThroughputRps | SloMetric::Apdex) {
                Comparison::Gte
            } else {
                Comparison::Lte
            },
            percentile_method: method,
            window: SloWindow::Full,
        }
    }

    #[test]
    fn full_window_percentiles_are_exact_with_the_requested_method() {
        let r = report();
        let win = detect_warmup(&r);
        let out = evaluate(
            &r,
            &win,
            &[
                slo("a", SloMetric::P95, 95.0, Some(PercentileMethod::NearestRank)),
                slo("a", SloMetric::P95, 95.0, Some(PercentileMethod::Linear)),
                slo("a", SloMetric::P50, 50.0, Some(PercentileMethod::NearestRank)),
            ],
            0.5,
        );
        // Nearest rank of 1..=100: p95 is the 95th value; linear interpolates to 95.05.
        assert_eq!((out[0].value, out[0].passed), (Some(95.0), true));
        assert_eq!(out[0].computed_as, "exact (nearest-rank)");
        assert_eq!(out[1].value, Some(95.05));
        assert!(!out[1].passed, "95.05 > 95");
        assert_eq!(out[2].value, Some(50.0));
        assert_eq!(out[0].samples, 100);
    }

    #[test]
    fn rates_throughput_apdex_and_the_whole_run() {
        let r = report();
        let win = detect_warmup(&r);
        let out = evaluate(
            &r,
            &win,
            &[
                slo("a", SloMetric::ErrorRatePct, 10.0, None),
                slo("*", SloMetric::ErrorRatePct, 5.0, None),
                slo("*", SloMetric::ThroughputRps, 1.0, None),
                slo("b", SloMetric::Apdex, 0.5, None),
                slo("a", SloMetric::Apdex, 0.99, None),
            ],
            0.5,
        );
        assert_eq!((out[0].value, out[0].passed), (Some(10.0), true));
        let all = out[1].value.unwrap();
        assert!((all - 10.0 * 100.0 / 120.0).abs() < 1e-9, "{all}");
        assert!(!out[1].passed);
        let rps = out[2].value.unwrap();
        assert!((rps - 120.0 / (r.span_ms() as f64 / 1000.0)).abs() < 1e-9 && out[2].passed, "{rps}");
        // b: every request takes 2 s, between T and 4T: tolerating, Apdex 0.5.
        assert_eq!((out[3].value, out[3].passed), (Some(0.5), true));
        assert_eq!(out[4].value, Some(1.0));
        assert!(out[4].note.as_deref().unwrap().contains("T = 0.5"));
    }

    #[test]
    fn a_missing_label_fails_with_a_reason() {
        let r = report();
        let out = evaluate(
            &r,
            &detect_warmup(&r),
            &[slo("nope", SloMetric::P99, 1e9, Some(PercentileMethod::Linear))],
            0.5,
        );
        assert!(!out[0].passed);
        assert_eq!(out[0].value, None);
        assert!(out[0].note.as_deref().unwrap().contains("\"nope\" does not occur"), "{:?}", out[0].note);
        assert!(out[0].describe().contains("has no value"), "{}", out[0].describe());
    }

    #[test]
    fn steady_state_drops_warmup_and_says_it_is_approximate() {
        // 10 s of slow warmup at 10 req/s, then 60 s at 100 req/s.
        let mut csv = String::from("timeStamp,elapsed,label,success\n");
        let t0 = 1_700_000_000_000i64;
        for i in 0..100 {
            csv.push_str(&format!("{},{},x,true\n", t0 + i * 100, 5000));
        }
        for i in 0..6000 {
            csv.push_str(&format!("{},{},x,true\n", t0 + 10_000 + i * 10, 100 + i % 50));
        }
        let r = ingest_reader(
            Box::new(std::io::Cursor::new(csv.into_bytes())),
            IngestOptions::default(),
            &|_| {},
        )
        .unwrap()
        .report;
        let win = detect_warmup(&r);
        assert!(win.warmup_end_ms > win.start_ms, "{win:?}");
        let mut steady = slo("x", SloMetric::P99, 200.0, Some(PercentileMethod::NearestRank));
        steady.window = SloWindow::SteadyState;
        let mut whole = steady.clone();
        whole.window = SloWindow::Full;
        let mut all = steady.clone();
        all.label = "*".into();
        let out = evaluate(&r, &win, &[steady, whole, all], 0.5);
        assert!(out[0].passed, "{}", out[0].describe());
        assert_eq!(out[0].computed_as, SKETCH);
        assert!(out[0].samples < 6100 && out[0].samples >= 5900, "{}", out[0].samples);
        let v = out[0].value.unwrap();
        assert!((v - 149.0).abs() <= 149.0 * 0.005 + 1.0, "{v}");
        assert!(!out[1].passed, "the full window includes the 5 s warmup requests: {}", out[1].describe());
        assert_eq!(out[1].computed_as, "exact (nearest-rank)");
        assert!(out[2].passed && out[2].samples == out[0].samples, "{}", out[2].describe());
    }
}
