//! Chart data for the report page: compact ECharts options built from the
//! frozen rollups. Every builder honours an optional time range and label
//! filter where the stored aggregates allow it, and says so in the result.

pub mod dist;
mod rel;
mod shape;
mod summary;
mod time;

use crate::analysis::Analysis;
use crate::rollup::hist::SortedHist;
use crate::rollup::series::LADDER_S;
use crate::rollup::sketch::Sketch;
use crate::rollup::{GlobalCell, Report};
use dist::Dist;
use serde::Serialize;
use serde_json::{json, Value};

pub const PRIMARY: &str = "#4c6ef5";
pub const AMBER: &str = "#d4a857";
pub const RED: &str = "#e53e3e";
pub const GREEN: &str = "#38a169";
pub const YELLOW: &str = "#ecc94b";
pub const GREY: &str = "#718096";
/// Colour-blind-safe palette for per-label series.
pub const LABEL_COLORS: [&str; 12] = [
    "#4c6ef5", "#e69f00", "#009e73", "#cc79a7", "#56b4e9", "#d55e00", "#d4a857", "#38a169", "#0072b2",
    "#e53e3e", "#718096", "#8e6bbf",
];

/// Largest number of labels drawn as individual series or bars.
pub const MAX_LABEL_SERIES: usize = 12;

/// What a chart needs from the source data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    Nothing,
    /// Individual requests (not available from pre-aggregated sources).
    Requests,
    Bytes,
    Threads,
    Components,
}

pub struct ChartDef {
    pub id: &'static str,
    pub title: &'static str,
    pub blurb: &'static str,
    pub section: &'static str,
    pub needs: Need,
}

macro_rules! def {
    ($id:literal, $title:literal, $section:literal, $needs:ident, $blurb:literal) => {
        ChartDef { id: $id, title: $title, blurb: $blurb, section: $section, needs: Need::$needs }
    };
}

/// All charts, in report order.
pub const CHARTS: [ChartDef; 29] = [
    def!(
        "fig-rt-time",
        "Response Time Percentile Bands",
        "response",
        Nothing,
        "p50 to p99 over time; red marks are z-score anomalies."
    ),
    def!(
        "fig-percentile-fan",
        "Percentile Fan Over Time",
        "response",
        Nothing,
        "Nested latency bands from p50 to p99."
    ),
    def!(
        "fig-rt-scatter",
        "Response Time Scatter by Transaction",
        "response",
        Requests,
        "A uniform sample of individual requests, coloured by transaction."
    ),
    def!(
        "fig-steady-compare",
        "Warmup vs Steady State",
        "response",
        Nothing,
        "Latency in the detected warmup window against the steady state."
    ),
    def!("fig-throughput", "Throughput Over Time", "load", Nothing, "Requests per second."),
    def!(
        "fig-threads",
        "Active Threads vs Response Time",
        "load",
        Threads,
        "Virtual users against p90 latency."
    ),
    def!(
        "fig-transaction-mix",
        "Transaction Mix Over Time",
        "load",
        Nothing,
        "Share of requests per transaction."
    ),
    def!("fig-bytes", "Bytes Over Time", "load", Bytes, "Received and sent bytes per bucket."),
    def!(
        "fig-throughput-efficiency",
        "Throughput Efficiency",
        "load",
        Bytes,
        "Bytes moved per millisecond of response time."
    ),
    def!(
        "fig-errors",
        "Errors Over Time",
        "errors",
        Nothing,
        "Failures by response code with the error rate."
    ),
    def!(
        "fig-sli-burn",
        "SLI Burn Rate Timeline",
        "errors",
        Nothing,
        "Error rate and p99 against their objectives."
    ),
    def!("fig-sunburst", "Error Sunburst", "errors", Nothing, "Failures by response code and transaction."),
    def!("fig-rt-status", "RT by Status", "errors", Requests, "Sampled requests coloured by outcome."),
    def!(
        "fig-histogram",
        "Latency Histogram",
        "distribution",
        Nothing,
        "Overall response time distribution."
    ),
    def!("fig-cdf", "Latency CDF", "distribution", Nothing, "Cumulative probability of response times."),
    def!(
        "fig-boxplots",
        "Boxplots per Label",
        "distribution",
        Nothing,
        "Per-transaction spread and outliers."
    ),
    def!(
        "fig-heatmap",
        "Response Time Heatmap",
        "distribution",
        Nothing,
        "Request density by time and latency class."
    ),
    def!(
        "fig-outlier-scatter",
        "Outlier Scatter (IQR)",
        "distribution",
        Requests,
        "Samples beyond 1.5x IQR fences."
    ),
    def!("fig-variability", "Variability", "distribution", Nothing, "Coefficient of variation by label."),
    def!(
        "fig-rt-throughput",
        "RT vs Throughput",
        "saturation",
        Nothing,
        "Find the knee where latency spikes."
    ),
    def!("fig-rt-concurrency", "RT vs Concurrency", "saturation", Threads, "Latency under increasing load."),
    def!("fig-correlation", "Correlation Matrix", "saturation", Nothing, "Metric interdependencies."),
    def!(
        "fig-threads-error-heatmap",
        "Threads vs Errors",
        "saturation",
        Threads,
        "Failure density under load."
    ),
    def!(
        "fig-components",
        "Latency Components",
        "breakdown",
        Components,
        "Connect, time to first byte and transfer time."
    ),
    def!(
        "fig-connect-breakdown",
        "Latency Component Breakdown",
        "breakdown",
        Components,
        "Mean connect, latency and idle time."
    ),
    def!(
        "fig-multiples",
        "Per-Label Small Multiples",
        "breakdown",
        Nothing,
        "p90 over time for the busiest transactions."
    ),
    def!("fig-slo-gauges", "SLO KPI Gauges", "slo", Nothing, "Apdex, error rate and p99 against objectives."),
    def!("fig-apdex", "Apdex by Label", "slo", Nothing, "User satisfaction per transaction."),
    def!("fig-slowest", "Slowest Transactions", "slo", Nothing, "The slowest individual requests."),
];

pub fn chart_def(id: &str) -> Option<&'static ChartDef> {
    CHARTS.iter().find(|c| c.id == id)
}

#[derive(Debug, thiserror::Error)]
pub enum ChartError {
    #[error("unknown chart id {0:?}")]
    UnknownChart(String),
    #[error("unknown label {0:?} in label filter")]
    UnknownLabel(String),
}

/// Zoom and filter selection shared by every chart request.
#[derive(Debug, Clone)]
pub struct ChartQuery {
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub labels: Vec<String>,
    pub max_points: usize,
}

impl Default for ChartQuery {
    fn default() -> Self {
        ChartQuery { from_ms: None, to_ms: None, labels: vec![], max_points: 1000 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Empty,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct Chart {
    pub id: &'static str,
    pub title: &'static str,
    pub section: &'static str,
    pub status: Status,
    /// `echarts` renders `option`; `table` renders `table`.
    pub kind: &'static str,
    pub note: Option<String>,
    /// True when the label filter changed this chart's data.
    pub label_filter_applied: bool,
    /// True when the time range changed this chart's data.
    pub range_applied: bool,
    pub height: u32,
    pub option: Value,
    pub table: Option<Value>,
}

/// What a builder returns before the registry stamps metadata on it.
pub(crate) struct Built {
    pub option: Value,
    pub table: Option<Value>,
    pub labels: bool,
    pub range: bool,
    pub height: u32,
    pub note: Option<String>,
    pub empty: bool,
}

impl Built {
    pub fn new(option: Value) -> Built {
        Built { option, table: None, labels: true, range: true, height: 380, note: None, empty: false }
    }
    pub fn table(table: Value) -> Built {
        Built { table: Some(table), ..Built::new(Value::Null) }
    }
    pub fn empty(msg: &str) -> Built {
        Built { empty: true, note: Some(msg.to_string()), ..Built::new(Value::Null) }
    }
    pub fn no_labels(mut self) -> Built {
        self.labels = false;
        self
    }
    pub fn no_range(mut self) -> Built {
        self.range = false;
        self
    }
    pub fn height(mut self, h: u32) -> Built {
        self.height = h;
        self
    }
    pub fn note(mut self, n: impl Into<String>) -> Built {
        self.note = Some(n.into());
        self
    }
}

/// One merged time bucket (common to the global and per-label series).
pub(crate) struct Bk {
    pub t: i64,
    pub n: u64,
    pub err: u64,
    pub sum_el: u64,
    pub sketch: Sketch,
}

/// Resolved selection and shared state for a chart request.
pub(crate) struct Ctx<'a> {
    pub r: &'a Report,
    pub a: &'a Analysis,
    pub q: &'a ChartQuery,
    pub sel: Vec<usize>,
    pub filtered: bool,
    pub from: i64,
    pub to: i64,
    pub ranged: bool,
}

impl<'a> Ctx<'a> {
    fn new(r: &'a Report, a: &'a Analysis, q: &'a ChartQuery) -> Result<Ctx<'a>, ChartError> {
        let mut sel: Vec<usize> = Vec::new();
        for name in &q.labels {
            let id = r.label_id(name).ok_or_else(|| ChartError::UnknownLabel(name.clone()))?;
            if !sel.contains(&id) {
                sel.push(id);
            }
        }
        let filtered = !sel.is_empty() && sel.len() < r.labels.len();
        if !filtered {
            sel = (0..r.labels.len()).collect();
        }
        let full_from = r.totals.min_ts;
        let full_to = r.totals.max_ts + r.totals.max_elapsed + 1;
        let from = q.from_ms.unwrap_or(full_from).max(full_from);
        let to = q.to_ms.unwrap_or(full_to).min(full_to).max(from + 1);
        let ranged = from > full_from || to < full_to;
        Ok(Ctx { r, a, q, sel, filtered, from, to, ranged })
    }

    pub fn max_points(&self) -> usize {
        self.q.max_points.clamp(50, 5000)
    }

    /// Display bucket width: the finest ladder width that keeps the range
    /// under `max_points`, never finer than `min_s` or any stored width.
    pub fn width_s(&self, min_s: i64, stored_s: &[i64]) -> i64 {
        let span_s = ((self.to - self.from) as f64 / 1000.0).max(1.0);
        let want = (span_s / self.max_points() as f64).ceil() as i64;
        let floor = stored_s.iter().copied().fold(min_s, i64::max);
        let w = want.max(floor);
        LADDER_S.iter().copied().find(|&l| l >= w).unwrap_or(LADDER_S[LADDER_S.len() - 1])
    }

    fn in_range(&self, t: i64, w_ms: i64) -> bool {
        t + w_ms > self.from && t < self.to
    }

    /// Global cells (all labels) for the range, merged to a display width.
    pub fn global_cells(&self, min_s: i64) -> (i64, Vec<(i64, GlobalCell)>) {
        let w = self.width_s(min_s, &[self.r.global.width_ms() / 1000]);
        let (eff, cells) = self.r.global.resample(w);
        let cells = cells.into_iter().filter(|(t, _)| self.in_range(*t, eff * 1000)).collect();
        (eff, cells)
    }

    /// Buckets for the selected labels (or all) over the range.
    pub fn buckets(&self, min_s: i64) -> (i64, Vec<Bk>) {
        if !self.filtered {
            let (eff, cells) = self.global_cells(min_s);
            let bks = cells
                .into_iter()
                .map(|(t, c)| Bk { t, n: c.n, err: c.err, sum_el: c.sum_el, sketch: c.sketch })
                .collect();
            return (eff, bks);
        }
        let stored: Vec<i64> =
            self.sel.iter().map(|&i| self.r.per_label[i].series.width_ms() / 1000).collect();
        let w = self.width_s(min_s, &stored);
        let mut map: std::collections::BTreeMap<i64, Bk> = std::collections::BTreeMap::new();
        for &id in &self.sel {
            let (eff, cells) = self.r.per_label[id].series.resample(w);
            for (t, c) in cells.into_iter().filter(|(t, _)| self.in_range(*t, w * 1000)) {
                let _ = eff;
                let b = map.entry(t).or_insert_with(|| Bk {
                    t,
                    n: 0,
                    err: 0,
                    sum_el: 0,
                    sketch: Sketch::default(),
                });
                b.n += c.n;
                b.err += c.err;
                b.sum_el += c.sum_el;
                b.sketch.merge(&c.sketch);
            }
        }
        (w, map.into_values().collect())
    }

    /// Distribution of the given labels: exact over the whole run, otherwise
    /// merged from the sketches of the buckets in range.
    pub fn dist(&self, ids: &[usize]) -> Dist {
        if !self.ranged {
            if ids.len() == self.r.labels.len() {
                return Dist::from_hist(&self.r.overall_hist);
            }
            let mut h = SortedHist::default();
            for &i in ids {
                h = h.merged(&self.r.per_label[i].hist);
            }
            return Dist::from_hist(&h);
        }
        let mut s = Sketch::default();
        for &i in ids {
            let l = &self.r.per_label[i];
            let w = l.series.width_ms();
            for (t, c) in l.series.iter() {
                if self.in_range(t, w) {
                    s.merge(&c.sketch);
                }
            }
        }
        Dist::from_sketch(&s)
    }

    /// The same selection over the whole run (ignores the time range).
    pub fn whole_run(&self) -> Ctx<'a> {
        Ctx {
            r: self.r,
            a: self.a,
            q: self.q,
            sel: self.sel.clone(),
            filtered: self.filtered,
            from: self.r.totals.min_ts,
            to: self.r.totals.max_ts + self.r.totals.max_elapsed + 1,
            ranged: false,
        }
    }

    /// Sampled requests inside the selection (the reservoir is in random order).
    pub fn scatter(&self, limit: usize) -> Vec<&'a crate::rollup::ScatterPt> {
        self.r
            .scatter
            .iter()
            .filter(|p| {
                p.ts_ms >= self.from
                    && p.ts_ms < self.to
                    && (!self.filtered || self.sel.contains(&(p.label as usize)))
            })
            .take(limit)
            .collect()
    }

    /// Selected labels, busiest first.
    pub fn sel_by_count(&self) -> Vec<usize> {
        let mut v = self.sel.clone();
        v.sort_by(|&a, &b| self.r.per_label[b].count.cmp(&self.r.per_label[a].count).then(a.cmp(&b)));
        v
    }

    pub fn label_color(&self, id: usize) -> &'static str {
        LABEL_COLORS[id % LABEL_COLORS.len()]
    }
}

/// Rounds to `d` decimals; non-finite values become 0 so output stays valid JSON.
pub(crate) fn rnd(x: f64, d: i32) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let m = 10f64.powi(d);
    (x * m).round() / m
}

pub(crate) fn pt(t: i64, v: f64) -> Value {
    json!([t, rnd(v, 2)])
}

/// Largest-Triangle-Three-Buckets downsampling to at most `threshold` points.
pub fn lttb(points: &[(f64, f64)], threshold: usize) -> Vec<(f64, f64)> {
    let n = points.len();
    if threshold < 3 || n <= threshold {
        return points.to_vec();
    }
    let every = (n - 2) as f64 / (threshold - 2) as f64;
    let mut out = Vec::with_capacity(threshold);
    out.push(points[0]);
    let mut a = 0usize;
    for i in 0..threshold - 2 {
        let avg_lo = (((i + 1) as f64 * every) as usize + 1).min(n - 1);
        let avg_hi = (((i + 2) as f64 * every) as usize + 1).clamp(avg_lo + 1, n);
        let next = &points[avg_lo..avg_hi];
        let avg_x = next.iter().map(|p| p.0).sum::<f64>() / next.len() as f64;
        let avg_y = next.iter().map(|p| p.1).sum::<f64>() / next.len() as f64;
        let lo = ((i as f64 * every) as usize + 1).min(n - 1);
        let hi = (((i + 1) as f64 * every) as usize + 1).clamp(lo + 1, n - 1);
        let (ax, ay) = points[a];
        let mut best = (-1.0f64, lo);
        for (j, p) in points.iter().enumerate().take(hi).skip(lo) {
            let area = ((ax - avg_x) * (p.1 - ay) - (ax - p.0) * (avg_y - ay)).abs() * 0.5;
            if area > best.0 {
                best = (area, j);
            }
        }
        out.push(points[best.1]);
        a = best.1;
    }
    out.push(points[n - 1]);
    out
}

/// `YYYY-MM-DD HH:MM:SS` (UTC).
pub(crate) fn fmt_ts(ms: i64) -> String {
    let mut buf = Vec::with_capacity(24);
    crate::timeutil::push_iso_ms(&mut buf, ms);
    let s = String::from_utf8_lossy(&buf).into_owned();
    format!("{} {}", &s[..10], &s[11..19])
}

/// Integer with thousands separators.
pub(crate) fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// One catalog entry: a chart and whether this report can show it.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub blurb: &'static str,
    pub section: &'static str,
    pub available: bool,
    pub reason: Option<String>,
}

/// Every chart with its availability for `report`.
pub fn catalog(report: &Report) -> Vec<CatalogEntry> {
    CHARTS
        .iter()
        .map(|c| {
            let reason = if report.totals.rows == 0 {
                Some("The report has no samples.".to_string())
            } else {
                missing(c.needs, report).map(|r| format!("Not available for this source: {r}."))
            };
            CatalogEntry {
                id: c.id,
                title: c.title,
                blurb: c.blurb,
                section: c.section,
                available: reason.is_none(),
                reason,
            }
        })
        .collect()
}

/// Builds one chart.
pub fn build(
    report: &Report,
    analysis: &Analysis,
    id: &str,
    query: &ChartQuery,
) -> Result<Chart, ChartError> {
    let def = chart_def(id).ok_or_else(|| ChartError::UnknownChart(id.to_string()))?;
    let ctx = Ctx::new(report, analysis, query)?;
    let height_default = 380;
    let unavailable = |reason: &str| Chart {
        id: def.id,
        title: def.title,
        section: def.section,
        status: Status::Unavailable,
        kind: "echarts",
        note: Some(reason.to_string()),
        label_filter_applied: false,
        range_applied: false,
        height: height_default,
        option: Value::Null,
        table: None,
    };
    if report.totals.rows == 0 {
        return Ok(Chart { status: Status::Empty, ..unavailable("The report has no samples.") });
    }
    if let Some(reason) = missing(def.needs, report) {
        return Ok(unavailable(&format!("Not available for this source: {reason}.")));
    }
    let built = match def.id {
        "fig-rt-time" => time::rt_time(&ctx),
        "fig-percentile-fan" => time::percentile_fan(&ctx),
        "fig-throughput" => time::throughput(&ctx),
        "fig-errors" => time::errors(&ctx),
        "fig-threads" => time::threads(&ctx),
        "fig-bytes" => time::bytes(&ctx),
        "fig-sli-burn" => time::sli_burn(&ctx),
        "fig-transaction-mix" => time::transaction_mix(&ctx),
        "fig-connect-breakdown" => time::connect_breakdown(&ctx),
        "fig-throughput-efficiency" => time::efficiency(&ctx),
        "fig-steady-compare" => time::steady_compare(&ctx),
        "fig-components" => time::components(&ctx),
        "fig-multiples" => time::multiples(&ctx),
        "fig-histogram" => shape::histogram(&ctx),
        "fig-cdf" => shape::cdf(&ctx),
        "fig-boxplots" => shape::boxplots(&ctx),
        "fig-heatmap" => shape::heatmap(&ctx),
        "fig-outlier-scatter" => shape::outlier_scatter(&ctx),
        "fig-variability" => shape::variability(&ctx),
        "fig-rt-scatter" => rel::rt_scatter(&ctx),
        "fig-rt-status" => rel::rt_status(&ctx),
        "fig-rt-throughput" => rel::rt_throughput(&ctx),
        "fig-rt-concurrency" => rel::rt_concurrency(&ctx),
        "fig-threads-error-heatmap" => rel::threads_error_heatmap(&ctx),
        "fig-correlation" => rel::correlation(&ctx),
        "fig-slo-gauges" => summary::gauges(&ctx),
        "fig-apdex" => summary::apdex(&ctx),
        "fig-slowest" => summary::slowest(&ctx),
        "fig-sunburst" => summary::sunburst(&ctx),
        other => return Err(ChartError::UnknownChart(other.to_string())),
    };
    let status = if built.empty { Status::Empty } else { Status::Ok };
    Ok(Chart {
        id: def.id,
        title: def.title,
        section: def.section,
        status,
        kind: if built.table.is_some() { "table" } else { "echarts" },
        note: built.note,
        label_filter_applied: built.labels && ctx.filtered,
        range_applied: built.range && ctx.ranged,
        height: built.height,
        option: built.option,
        table: built.table,
    })
}

fn missing(need: Need, r: &Report) -> Option<&'static str> {
    let t = &r.totals;
    match need {
        Need::Nothing => None,
        Need::Requests => (!r.meta.format.per_request())
            .then_some("the source is pre-aggregated and has no individual requests"),
        Need::Bytes => (t.n_bytes == 0 && t.n_sent == 0).then_some("the source has no byte counts"),
        Need::Threads => {
            (t.n_all == 0 && t.n_grp == 0).then_some("the source has no active thread / user counts")
        }
        Need::Components => (t.n_connect == 0 && t.n_latency == 0 && t.n_idle == 0)
            .then_some("the source has no connect or latency breakdown"),
    }
}

#[cfg(test)]
mod tests;
