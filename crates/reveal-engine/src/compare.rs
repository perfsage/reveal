//! Baseline against candidate: what regressed, what improved, and by how much.
//!
//! Rules: latency up more than 10 % and at least 5 ms, error rate up 0.5 points or more,
//! throughput down more than 10 %. The same rules serve the compare page, the baseline
//! of a report and the CI gate output.

use crate::analysis::Analysis;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Regressed,
    Improved,
    Same,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Milliseconds; lower is better; changes under 5 ms are noise.
    Latency,
    /// Percent of requests; lower is better; compared in percentage points.
    ErrorRate,
    /// Requests per second; higher is better.
    Throughput,
}

/// The change from `a` (baseline) to `b` (candidate).
pub fn judge(kind: Kind, a: f64, b: f64) -> Change {
    let pct = if a.abs() > f64::EPSILON { (b - a) / a * 100.0 } else { 0.0 };
    match kind {
        Kind::Latency if pct > 10.0 && b - a >= 5.0 => Change::Regressed,
        Kind::Latency if pct < -10.0 && a - b >= 5.0 => Change::Improved,
        Kind::ErrorRate if b - a >= 0.5 => Change::Regressed,
        Kind::ErrorRate if a - b >= 0.5 => Change::Improved,
        Kind::Throughput if pct < -10.0 => Change::Regressed,
        Kind::Throughput if pct > 10.0 => Change::Improved,
        _ => Change::Same,
    }
}

/// Percentage change rounded to one decimal; `None` when the baseline is zero.
pub fn delta_pct(a: f64, b: f64) -> Option<f64> {
    (a.abs() > f64::EPSILON).then(|| ((b - a) / a * 1000.0).round() / 10.0)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Metric {
    pub key: String,
    pub label: String,
    pub unit: String,
    pub a: f64,
    pub b: f64,
    pub delta_pct: Option<f64>,
    pub status: Change,
}

fn metric(key: &str, label: &str, unit: &str, kind: Kind, a: f64, b: f64) -> Metric {
    Metric {
        key: key.into(),
        label: label.into(),
        unit: unit.into(),
        a,
        b,
        delta_pct: delta_pct(a, b),
        status: judge(kind, a, b),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LabelDelta {
    pub label: String,
    pub count_a: u64,
    pub count_b: u64,
    pub p90: Metric,
    pub p99: Metric,
    pub error_rate: Metric,
    pub status: Change,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub regressions: usize,
    pub improvements: usize,
    pub label_regressions: usize,
    pub label_improvements: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub overall: Vec<Metric>,
    /// Regressions first, then unchanged, then improvements; each by p99 change, largest first.
    pub labels: Vec<LabelDelta>,
    pub only_a: Vec<String>,
    pub only_b: Vec<String>,
    pub summary: Summary,
}

fn worst(changes: &[Change]) -> Change {
    if changes.contains(&Change::Regressed) {
        Change::Regressed
    } else if changes.contains(&Change::Improved) {
        Change::Improved
    } else {
        Change::Same
    }
}

/// Compares the candidate `b` with the baseline `a`.
pub fn compare(a: &Analysis, b: &Analysis) -> Comparison {
    let (oa, ob) = (&a.overall, &b.overall);
    let overall = vec![
        metric("p50", "p50", "ms", Kind::Latency, oa.p50, ob.p50),
        metric("p90", "p90", "ms", Kind::Latency, oa.p90, ob.p90),
        metric("p95", "p95", "ms", Kind::Latency, oa.p95, ob.p95),
        metric("p99", "p99", "ms", Kind::Latency, oa.p99, ob.p99),
        metric("mean", "Mean", "ms", Kind::Latency, oa.mean, ob.mean),
        metric("error_rate", "Error rate", "%", Kind::ErrorRate, oa.error_rate_pct, ob.error_rate_pct),
        metric("throughput", "Throughput", "req/s", Kind::Throughput, oa.throughput_rps, ob.throughput_rps),
    ];
    let mut labels = Vec::new();
    let mut only_a = Vec::new();
    for x in &a.labels {
        match b.labels.iter().find(|y| y.label == x.label) {
            Some(y) => {
                let p99 = metric("p99", "p99", "ms", Kind::Latency, x.p99, y.p99);
                let p90 = metric("p90", "p90", "ms", Kind::Latency, x.p90, y.p90);
                let error_rate = metric(
                    "error_rate",
                    "Error rate",
                    "%",
                    Kind::ErrorRate,
                    x.error_rate * 100.0,
                    y.error_rate * 100.0,
                );
                let status = worst(&[p99.status, p90.status, error_rate.status]);
                labels.push(LabelDelta {
                    label: x.label.clone(),
                    count_a: x.count,
                    count_b: y.count,
                    p90,
                    p99,
                    error_rate,
                    status,
                });
            }
            None => only_a.push(x.label.clone()),
        }
    }
    let only_b = b
        .labels
        .iter()
        .filter(|y| !a.labels.iter().any(|x| x.label == y.label))
        .map(|y| y.label.clone())
        .collect();
    let rank = |c: Change| match c {
        Change::Regressed => 0,
        Change::Same => 1,
        Change::Improved => 2,
    };
    labels.sort_by(|x, y| {
        rank(x.status).cmp(&rank(y.status)).then_with(|| {
            let d = |l: &LabelDelta| l.p99.delta_pct.unwrap_or(0.0);
            d(y).total_cmp(&d(x))
        })
    });
    let count = |items: &mut dyn Iterator<Item = Change>, c: Change| items.filter(|s| *s == c).count();
    let summary = Summary {
        regressions: count(&mut overall.iter().map(|m| m.status), Change::Regressed),
        improvements: count(&mut overall.iter().map(|m| m.status), Change::Improved),
        label_regressions: count(&mut labels.iter().map(|l| l.status), Change::Regressed),
        label_improvements: count(&mut labels.iter().map(|l| l.status), Change::Improved),
    };
    Comparison { overall, labels, only_a, only_b, summary }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{analyze, SloConfig};
    use crate::gen::{write_to, GenSpec, Limit};
    use crate::ingest::{ingest_reader, IngestOptions};
    use crate::model::FormatKind;

    #[test]
    fn judge_applies_noise_floors_and_directions() {
        assert_eq!(judge(Kind::Latency, 100.0, 125.0), Change::Regressed);
        assert_eq!(judge(Kind::Latency, 100.0, 105.0), Change::Same, "under 10%");
        assert_eq!(judge(Kind::Latency, 2.0, 4.0), Change::Same, "under the 5 ms floor");
        assert_eq!(judge(Kind::Latency, 100.0, 70.0), Change::Improved);
        assert_eq!(judge(Kind::ErrorRate, 0.1, 0.8), Change::Regressed);
        assert_eq!(judge(Kind::ErrorRate, 2.0, 0.5), Change::Improved);
        assert_eq!(judge(Kind::Throughput, 100.0, 80.0), Change::Regressed);
        assert_eq!(judge(Kind::Throughput, 100.0, 130.0), Change::Improved);
        assert_eq!(judge(Kind::Latency, 0.0, 50.0), Change::Same, "no baseline to compare against");
        assert_eq!(delta_pct(0.0, 5.0), None);
        assert_eq!(delta_pct(200.0, 250.0), Some(25.0));
    }

    fn analysis_of(spec: GenSpec) -> Analysis {
        let mut bytes = Vec::new();
        write_to(&spec, &mut bytes, Limit::Rows(spec.rows)).unwrap();
        let out =
            ingest_reader(Box::new(std::io::Cursor::new(bytes)), IngestOptions::default(), &|_| {}).unwrap();
        analyze(&out.report, &SloConfig::default())
    }

    #[test]
    fn a_slower_candidate_regresses_and_the_same_run_does_not() {
        let base = analysis_of(GenSpec::new(FormatKind::JmeterCsv, 6_000));
        let same = compare(&base, &base);
        assert_eq!(
            same.summary,
            Summary { regressions: 0, improvements: 0, label_regressions: 0, label_improvements: 0 }
        );
        assert!(same.only_a.is_empty() && same.only_b.is_empty());

        let mut slow = base.clone();
        slow.overall.p99 *= 2.0;
        slow.labels[0].p99 *= 3.0;
        let c = compare(&base, &slow);
        let p99 = c.overall.iter().find(|m| m.key == "p99").unwrap();
        assert_eq!((p99.status, p99.delta_pct), (Change::Regressed, Some(100.0)));
        assert_eq!(c.summary.regressions, 1);
        assert_eq!(c.labels[0].label, base.labels[0].label, "regressions sort first");
        assert_eq!(c.labels[0].status, Change::Regressed);

        let mut fewer = slow.clone();
        let dropped = fewer.labels.remove(1).label;
        assert_eq!(compare(&base, &fewer).only_a, vec![dropped]);
        let json = serde_json::to_value(&c).unwrap();
        assert_eq!(json["overall"][3]["status"], "regressed");
    }
}
