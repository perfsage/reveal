//! One-pass, mergeable aggregates from which every chart and KPI is derived.

pub mod hist;
pub mod sample;
pub mod series;
pub mod sketch;
pub mod stats;

use crate::model::{FormatKind, SampleRef, Tool};
use hist::{FxMap, Hist, SortedHist};
use sample::{Reservoir, TopN};
use serde::{Deserialize, Serialize};
use series::{Cell, Series};
use sketch::{bin_of, Sketch};
use stats::{CorrMatrix, Moments, CORR_VARS};
use std::collections::HashMap;

/// Ladder index of the global time series (5 s).
pub const GLOBAL_WIDTH_IDX: u8 = 1;
/// Ladder index of the per-label time series (5 s).
pub const LABEL_WIDTH_IDX: u8 = 1;
/// The global series coarsens once it holds more buckets than this.
pub const MAX_GLOBAL_CELLS: usize = 20_000;
/// Total per-label buckets (across labels) before all label series coarsen.
pub const LABEL_CELL_BUDGET: usize = 60_000;
/// Size of the uniform scatter reservoir.
pub const SCATTER_SAMPLES: usize = 50_000;
/// Slowest requests kept per label (feeds the outlier chart).
pub const TOP_PER_LABEL: usize = 64;
/// Slowest requests kept overall (feeds the slowest-transactions table).
pub const TOP_GLOBAL: usize = 20;
/// Lower edges (ms) of the heatmap latency classes; 7 classes in total.
pub const RT_CLASS_EDGES: [i64; 6] = [100, 250, 500, 1000, 2000, 5000];
const URL_KEEP: usize = 200;

/// A request start too far from the others for the time series to hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "request start {ts_ms} ms is too far from the other requests ({first_ms}..{last_ms} ms): \
     even daily buckets would need more than {MAX_GLOBAL_CELLS}"
)]
pub struct SpanError {
    pub ts_ms: i64,
    pub first_ms: i64,
    pub last_ms: i64,
}

#[inline]
fn rt_class(elapsed: i64) -> usize {
    RT_CLASS_EDGES.iter().position(|&e| elapsed < e).unwrap_or(RT_CLASS_EDGES.len())
}

/// Per-bucket aggregate over all labels.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct GlobalCell {
    pub n: u64,
    pub err: u64,
    pub sum_el: u64,
    pub sum_bytes: u64,
    pub sum_sent: u64,
    pub lat_n: u64,
    pub lat_sum: u64,
    pub conn_n: u64,
    pub conn_sum: u64,
    pub idle_n: u64,
    pub idle_sum: u64,
    pub transfer_sum: u64,
    pub thr_n: u64,
    pub thr_sum: u64,
    pub max_grp: i32,
    pub max_all: i32,
    pub rt_class: [u32; 7],
    pub sketch: Sketch,
    /// Failed requests per response-code id.
    pub codes: Vec<(u32, u32)>,
}

impl Cell for GlobalCell {
    fn merge(&mut self, o: &Self) {
        self.n += o.n;
        self.err += o.err;
        self.sum_el += o.sum_el;
        self.sum_bytes += o.sum_bytes;
        self.sum_sent += o.sum_sent;
        self.lat_n += o.lat_n;
        self.lat_sum += o.lat_sum;
        self.conn_n += o.conn_n;
        self.conn_sum += o.conn_sum;
        self.idle_n += o.idle_n;
        self.idle_sum += o.idle_sum;
        self.transfer_sum += o.transfer_sum;
        self.thr_n += o.thr_n;
        self.thr_sum += o.thr_sum;
        self.max_grp = self.max_grp.max(o.max_grp);
        self.max_all = self.max_all.max(o.max_all);
        for (a, b) in self.rt_class.iter_mut().zip(&o.rt_class) {
            *a += b;
        }
        self.sketch.merge(&o.sketch);
        for &(code, n) in &o.codes {
            match self.codes.iter_mut().find(|c| c.0 == code) {
                Some(c) => c.1 += n,
                None => self.codes.push((code, n)),
            }
        }
    }
    fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// Per-bucket aggregate of one label.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub struct LabelCell {
    pub n: u64,
    pub err: u64,
    pub sum_el: u64,
    pub sketch: Sketch,
}

impl Cell for LabelCell {
    fn merge(&mut self, o: &Self) {
        self.n += o.n;
        self.err += o.err;
        self.sum_el += o.sum_el;
        self.sketch.merge(&o.sketch);
    }
    fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// A sampled point for scatter charts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScatterPt {
    pub ts_ms: i64,
    pub elapsed: i64,
    pub label: u32,
    /// 0 = success, 1 = client error (4xx), 2 = server/other error.
    pub class: u8,
}

/// One of the slowest requests.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SlowRow {
    pub ts_ms: i64,
    pub elapsed: i64,
    pub label: u32,
    pub code: u32,
    pub url: String,
}

/// An outlier candidate kept per label.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopPt {
    pub ts_ms: i64,
    pub code: u32,
}

/// Everything known about one label.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelAgg<H> {
    pub count: u64,
    pub errors: u64,
    pub moments: Moments,
    pub min: i64,
    pub max: i64,
    pub hist: H,
    pub sum_bytes: u64,
    pub n_bytes: u64,
    pub sum_lat: u64,
    pub n_lat: u64,
    pub sum_conn: u64,
    pub n_conn: u64,
    pub series: Series<LabelCell>,
    pub top: TopN<TopPt>,
}

impl<H: Default> LabelAgg<H> {
    fn new(width_idx: u8) -> Self {
        LabelAgg {
            count: 0,
            errors: 0,
            moments: Moments::default(),
            min: i64::MAX,
            max: i64::MIN,
            hist: H::default(),
            sum_bytes: 0,
            n_bytes: 0,
            sum_lat: 0,
            n_lat: 0,
            sum_conn: 0,
            n_conn: 0,
            series: Series::new(width_idx),
            top: TopN::new(TOP_PER_LABEL),
        }
    }
}

pub type LabelStats = LabelAgg<SortedHist>;

/// String interner with stable ids.
#[derive(Debug, Clone, Default)]
pub struct Interner {
    names: Vec<String>,
    map: HashMap<Box<str>, u32>,
}

impl Interner {
    #[inline]
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(s.to_string());
        self.map.insert(s.into(), id);
        id
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// Row-level totals and which optional columns the source actually provided.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Totals {
    pub rows: u64,
    pub min_ts: i64,
    pub max_ts: i64,
    pub max_elapsed: i64,
    /// When the last request finished: `max(ts + elapsed)`.
    pub max_end_ts: i64,
    pub n_success: u64,
    pub n_bytes: u64,
    pub n_sent: u64,
    pub n_grp: u64,
    pub n_all: u64,
    pub n_latency: u64,
    pub n_connect: u64,
    pub n_idle: u64,
}

impl Totals {
    fn merge(&mut self, o: &Totals) {
        if self.rows == 0 {
            self.min_ts = o.min_ts;
            self.max_ts = o.max_ts;
            self.max_end_ts = o.max_end_ts;
        } else if o.rows > 0 {
            self.min_ts = self.min_ts.min(o.min_ts);
            self.max_ts = self.max_ts.max(o.max_ts);
            self.max_end_ts = self.max_end_ts.max(o.max_end_ts);
        }
        self.rows += o.rows;
        self.max_elapsed = self.max_elapsed.max(o.max_elapsed);
        self.n_success += o.n_success;
        self.n_bytes += o.n_bytes;
        self.n_sent += o.n_sent;
        self.n_grp += o.n_grp;
        self.n_all += o.n_all;
        self.n_latency += o.n_latency;
        self.n_connect += o.n_connect;
        self.n_idle += o.n_idle;
    }
}

/// Mutable ingest-time accumulator. One per worker thread; merge at the end.
pub struct Rollup {
    pub labels: Interner,
    pub codes: Interner,
    pub per_label: Vec<LabelAgg<Hist>>,
    pub global: Series<GlobalCell>,
    pub corr: CorrMatrix,
    pub reservoir: Reservoir<ScatterPt>,
    pub slowest: TopN<SlowRow>,
    pub err_pairs: FxMap<(u32, u32), u64>,
    pub totals: Totals,
    label_width_idx: u8,
    rng: u64,
    since_check: u32,
}

impl Rollup {
    pub fn new(seed: u64) -> Self {
        Rollup {
            labels: Interner::default(),
            codes: Interner::default(),
            per_label: Vec::new(),
            global: Series::new(GLOBAL_WIDTH_IDX),
            corr: CorrMatrix::default(),
            reservoir: Reservoir::new(SCATTER_SAMPLES),
            slowest: TopN::new(TOP_GLOBAL),
            err_pairs: FxMap::default(),
            totals: Totals::default(),
            label_width_idx: LABEL_WIDTH_IDX,
            rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            since_check: 0,
        }
    }

    #[inline]
    fn next_key(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn label_id(&mut self, label: &str) -> usize {
        let id = self.labels.intern(label) as usize;
        if id == self.per_label.len() {
            self.per_label.push(LabelAgg::new(self.label_width_idx));
        }
        id
    }

    /// Coarsens the label series until each can cover `lo_ms..=hi_ms` within the budget.
    fn fit_labels(&mut self, lo_ms: i64, hi_ms: i64) {
        let coarsest = (series::LADDER_S.len() - 1) as u8;
        let before = self.label_width_idx;
        while self.label_width_idx < coarsest
            && Series::<LabelCell>::new(self.label_width_idx).span_with(lo_ms, hi_ms)
                > LABEL_CELL_BUDGET as u64
        {
            self.label_width_idx += 1;
        }
        if self.label_width_idx != before {
            for l in &mut self.per_label {
                l.series.coarsen_to(self.label_width_idx);
            }
        }
    }

    fn span_error(&self, ts_ms: i64) -> SpanError {
        SpanError { ts_ms, first_ms: self.totals.min_ts, last_ms: self.totals.max_ts }
    }

    /// Adds one sample. A start so far from the others that even daily buckets would
    /// exceed [`MAX_GLOBAL_CELLS`] is an error, and the sample is not counted.
    pub fn add(&mut self, s: &SampleRef<'_>) -> Result<(), SpanError> {
        let el = s.elapsed;
        let failed = s.success == Some(false);
        let (lo, hi) = if self.totals.rows == 0 {
            (s.ts_ms, s.ts_ms)
        } else {
            (self.totals.min_ts.min(s.ts_ms), self.totals.max_ts.max(s.ts_ms))
        };
        if !self.global.fit(s.ts_ms, s.ts_ms, MAX_GLOBAL_CELLS) {
            return Err(self.span_error(s.ts_ms));
        }
        self.fit_labels(lo, hi);
        let li = self.label_id(s.label);
        let bin = bin_of(el);

        let t = &mut self.totals;
        if t.rows == 0 {
            t.min_ts = s.ts_ms;
            t.max_ts = s.ts_ms;
            t.max_end_ts = s.ts_ms.saturating_add(el);
        } else {
            t.min_ts = t.min_ts.min(s.ts_ms);
            t.max_ts = t.max_ts.max(s.ts_ms);
            t.max_end_ts = t.max_end_ts.max(s.ts_ms.saturating_add(el));
        }
        t.rows += 1;
        t.max_elapsed = t.max_elapsed.max(el);
        t.n_success += u64::from(s.success.is_some());
        t.n_bytes += u64::from(s.bytes.is_some());
        t.n_sent += u64::from(s.sent_bytes.is_some());
        t.n_grp += u64::from(s.grp_threads.is_some());
        t.n_all += u64::from(s.all_threads.is_some());
        t.n_latency += u64::from(s.latency.is_some());
        t.n_connect += u64::from(s.connect.is_some());
        t.n_idle += u64::from(s.idle_time.is_some());

        let mut code_id: Option<u32> = None;

        // Per-label aggregates.
        let a = &mut self.per_label[li];
        a.count += 1;
        a.errors += u64::from(failed);
        a.moments.add(el as f64);
        a.min = a.min.min(el);
        a.max = a.max.max(el);
        a.hist.add(el);
        if let Some(b) = s.bytes {
            a.sum_bytes += b.max(0) as u64;
            a.n_bytes += 1;
        }
        if let Some(l) = s.latency {
            a.sum_lat += l.max(0) as u64;
            a.n_lat += 1;
        }
        if let Some(c) = s.connect {
            a.sum_conn += c.max(0) as u64;
            a.n_conn += 1;
        }
        {
            let cell = a.series.cell_mut(s.ts_ms);
            cell.n += 1;
            cell.err += u64::from(failed);
            cell.sum_el += el as u64;
            cell.sketch.add_bin(bin);
        }
        if a.top.would_accept(el) {
            let id = *code_id.get_or_insert_with(|| self.codes.intern(s.response_code));
            a.top.push(el, TopPt { ts_ms: s.ts_ms, code: id });
        }

        // Global time series.
        {
            let c = self.global.cell_mut(s.ts_ms);
            c.n += 1;
            c.err += u64::from(failed);
            c.sum_el += el as u64;
            c.rt_class[rt_class(el)] += 1;
            c.sketch.add_bin(bin);
            if let Some(b) = s.bytes {
                c.sum_bytes += b.max(0) as u64;
            }
            if let Some(b) = s.sent_bytes {
                c.sum_sent += b.max(0) as u64;
            }
            if let Some(v) = s.latency {
                c.lat_n += 1;
                c.lat_sum += v.max(0) as u64;
            }
            if let Some(v) = s.connect {
                c.conn_n += 1;
                c.conn_sum += v.max(0) as u64;
            }
            if let Some(v) = s.idle_time {
                c.idle_n += 1;
                c.idle_sum += v.max(0) as u64;
            }
            let transfer = el
                - s.latency.unwrap_or(0).max(0)
                - s.connect.unwrap_or(0).max(0)
                - s.idle_time.unwrap_or(0).max(0);
            c.transfer_sum += transfer.max(0) as u64;
            if let Some(v) = s.all_threads {
                c.thr_n += 1;
                c.thr_sum += v.max(0) as u64;
                c.max_all = c.max_all.max(v.clamp(0, i64::from(i32::MAX)) as i32);
            }
            if let Some(v) = s.grp_threads {
                c.max_grp = c.max_grp.max(v.clamp(0, i64::from(i32::MAX)) as i32);
            }
            if failed {
                let id = *code_id.get_or_insert_with(|| self.codes.intern(s.response_code));
                match c.codes.iter_mut().find(|e| e.0 == id) {
                    Some(e) => e.1 += 1,
                    None => c.codes.push((id, 1)),
                }
            }
        }

        if failed {
            let id = *code_id.get_or_insert_with(|| self.codes.intern(s.response_code));
            *self.err_pairs.entry((id, li as u32)).or_insert(0) += 1;
        }

        if self.slowest.would_accept(el) {
            let id = *code_id.get_or_insert_with(|| self.codes.intern(s.response_code));
            let url: String = s.url.chars().take(URL_KEEP).collect();
            self.slowest.push(el, SlowRow { ts_ms: s.ts_ms, elapsed: el, label: li as u32, code: id, url });
        }

        // Correlation inputs.
        let f = |v: Option<i64>| v.map(|x| x as f64);
        self.corr.add(&[
            Some(el as f64),
            f(s.bytes),
            f(s.latency),
            f(s.connect),
            f(s.grp_threads),
            f(s.all_threads),
        ]);

        // Uniform scatter sample.
        let key = self.next_key();
        if key < self.reservoir.threshold() {
            let class = if !failed {
                0
            } else if s.response_code.starts_with('4') {
                1
            } else {
                2
            };
            self.reservoir.offer(key, || ScatterPt { ts_ms: s.ts_ms, elapsed: el, label: li as u32, class });
        }

        self.since_check += 1;
        if self.since_check >= 1 << 16 {
            self.since_check = 0;
            self.enforce_budgets();
        }
        Ok(())
    }

    /// Coarsens time series that outgrew their cell budgets.
    pub fn enforce_budgets(&mut self) {
        while self.global.len() > MAX_GLOBAL_CELLS {
            self.global.coarsen();
        }
        let mut total: usize = self.per_label.iter().map(|l| l.series.len()).sum();
        while total > LABEL_CELL_BUDGET && self.label_width_idx < 11 {
            self.label_width_idx += 1;
            for l in &mut self.per_label {
                l.series.coarsen_to(self.label_width_idx);
            }
            total = self.per_label.iter().map(|l| l.series.len()).sum();
        }
    }

    /// Folds another rollup into this one; an error when the two are too far apart in
    /// time for even daily buckets (see [`Rollup::add`]).
    pub fn merge(&mut self, mut other: Rollup) -> Result<(), SpanError> {
        if other.totals.rows > 0 {
            let (lo, hi) = (other.totals.min_ts, other.totals.max_ts);
            if !self.global.fit(lo, hi, MAX_GLOBAL_CELLS) {
                return Err(self.span_error(if self.totals.rows > 0 && lo >= self.totals.min_ts {
                    hi
                } else {
                    lo
                }));
            }
            let (lo, hi) = if self.totals.rows > 0 {
                (lo.min(self.totals.min_ts), hi.max(self.totals.max_ts))
            } else {
                (lo, hi)
            };
            self.fit_labels(lo, hi);
        }
        // Align label series widths first so every label shares one width.
        let target = self.label_width_idx.max(other.label_width_idx);
        self.label_width_idx = target;
        for l in &mut self.per_label {
            l.series.coarsen_to(target);
        }
        for l in &mut other.per_label {
            l.series.coarsen_to(target);
        }

        let code_map: Vec<u32> = other.codes.names().iter().map(|c| self.codes.intern(c)).collect();
        let label_map: Vec<usize> = other.labels.names().iter().map(|l| self.label_id(l)).collect();

        for (oi, ol) in other.per_label.into_iter().enumerate() {
            let a = &mut self.per_label[label_map[oi]];
            a.count += ol.count;
            a.errors += ol.errors;
            a.moments.merge(&ol.moments);
            a.min = a.min.min(ol.min);
            a.max = a.max.max(ol.max);
            a.hist.merge(&ol.hist);
            a.sum_bytes += ol.sum_bytes;
            a.n_bytes += ol.n_bytes;
            a.sum_lat += ol.sum_lat;
            a.n_lat += ol.n_lat;
            a.sum_conn += ol.sum_conn;
            a.n_conn += ol.n_conn;
            a.series.merge(&ol.series);
            let mut top = ol.top;
            remap_top(&mut top, &code_map);
            a.top.merge(top);
        }

        let mut g = other.global;
        remap_global_codes(&mut g, &code_map);
        self.global.merge(&g);
        self.corr.merge(&other.corr);

        let mut res = other.reservoir.into_sorted();
        for (key, pt) in &mut res {
            pt.label = label_map[pt.label as usize] as u32;
            let (k, p) = (*key, *pt);
            self.reservoir.offer(k, || p);
        }
        for (score, mut row) in other.slowest.into_sorted_desc() {
            row.label = label_map[row.label as usize] as u32;
            row.code = code_map[row.code as usize];
            if self.slowest.would_accept(score) {
                self.slowest.push(score, row);
            }
        }
        for ((c, l), n) in other.err_pairs {
            *self.err_pairs.entry((code_map[c as usize], label_map[l as usize] as u32)).or_insert(0) += n;
        }
        self.totals.merge(&other.totals);
        self.enforce_budgets();
        Ok(())
    }

    /// Freezes the accumulator into a queryable [`Report`].
    pub fn finish(self, meta: Meta) -> Report {
        let mut overall = SortedHist::default();
        let mut overall_moments = Moments::default();
        let per_label: Vec<LabelStats> = self
            .per_label
            .into_iter()
            .map(|l| {
                let hist = l.hist.into_sorted();
                overall = overall.merged(&hist);
                overall_moments.merge(&l.moments);
                LabelAgg {
                    count: l.count,
                    errors: l.errors,
                    moments: l.moments,
                    min: l.min,
                    max: l.max,
                    hist,
                    sum_bytes: l.sum_bytes,
                    n_bytes: l.n_bytes,
                    sum_lat: l.sum_lat,
                    n_lat: l.n_lat,
                    sum_conn: l.sum_conn,
                    n_conn: l.n_conn,
                    series: l.series,
                    top: l.top,
                }
            })
            .collect();
        let mut err_pairs: Vec<(u32, u32, u64)> =
            self.err_pairs.into_iter().map(|((c, l), n)| (c, l, n)).collect();
        err_pairs.sort_unstable();
        Report {
            meta,
            labels: self.labels.names().to_vec(),
            codes: self.codes.names().to_vec(),
            per_label,
            overall_hist: overall,
            overall_moments,
            global: self.global,
            corr: self.corr,
            scatter: self.reservoir.into_sorted().into_iter().map(|(_, p)| p).collect(),
            slowest: self.slowest.into_sorted_desc().into_iter().map(|(_, r)| r).collect(),
            err_pairs,
            totals: self.totals,
        }
    }
}

fn remap_top(top: &mut TopN<TopPt>, code_map: &[u32]) {
    let items: Vec<(i64, TopPt)> = std::mem::replace(top, TopN::new(TOP_PER_LABEL)).into_sorted_desc();
    for (score, mut p) in items {
        p.code = code_map[p.code as usize];
        top.push(score, p);
    }
}

fn remap_global_codes(g: &mut Series<GlobalCell>, code_map: &[u32]) {
    let old = std::mem::replace(g, Series::new(g.width_idx()));
    let w = old.width_ms();
    for (start, cell) in old.iter() {
        let mut c = cell.clone();
        for e in &mut c.codes {
            e.0 = code_map[e.0 as usize];
        }
        g.cell_mut(start).merge(&c);
    }
    let _ = w;
}

/// Run-level facts stored next to the aggregates.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    pub tool: Tool,
    pub format: FormatKind,
    pub source_name: String,
    pub size_bytes: u64,
    pub rejected: u64,
    pub reject_reasons: Vec<(String, u64)>,
    pub ingest_secs: f64,
    pub engine_version: String,
}

/// Frozen aggregates for one analysed file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub meta: Meta,
    pub labels: Vec<String>,
    pub codes: Vec<String>,
    pub per_label: Vec<LabelStats>,
    pub overall_hist: SortedHist,
    pub overall_moments: Moments,
    pub global: Series<GlobalCell>,
    pub corr: CorrMatrix,
    pub scatter: Vec<ScatterPt>,
    pub slowest: Vec<SlowRow>,
    pub err_pairs: Vec<(u32, u32, u64)>,
    pub totals: Totals,
}

impl Report {
    /// Rebuilds derived indexes after deserialisation.
    pub fn prepare(&mut self) {
        self.overall_hist.prepare();
        for l in &mut self.per_label {
            l.hist.prepare();
        }
    }

    pub fn label_id(&self, name: &str) -> Option<usize> {
        self.labels.iter().position(|l| l == name)
    }

    /// Labels ordered by request count, busiest first.
    pub fn labels_by_count(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = (0..self.labels.len()).collect();
        ids.sort_by(|&a, &b| self.per_label[b].count.cmp(&self.per_label[a].count).then(a.cmp(&b)));
        ids
    }

    pub fn code(&self, id: u32) -> &str {
        self.codes.get(id as usize).map_or("", String::as_str)
    }

    /// Wall-clock span of the test in milliseconds (first request start to last request end).
    pub fn span_ms(&self) -> i64 {
        (self.totals.max_end_ts - self.totals.min_ts).max(0)
    }
}

/// Number of correlation variables, re-exported for chart code.
pub const CORR_DIM: usize = CORR_VARS;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{block, GenSpec};
    use crate::model::RowSink;
    use crate::parse::detect;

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
            source_name: "test".into(),
            size_bytes: 0,
            rejected: 0,
            reject_reasons: vec![],
            ingest_secs: 0.0,
            engine_version: "test".into(),
        }
    }

    fn data(rows: u64) -> Vec<u8> {
        let spec = GenSpec::new(FormatKind::JmeterCsv, rows);
        let mut v = block(&spec, 0, rows);
        let mut full = crate::gen::header(&spec);
        full.append(&mut v);
        full
    }

    fn rollup_of(bytes: &[u8], seed: u64) -> Rollup {
        let det = detect(&bytes[..bytes.len().min(65_536)], None, None).unwrap();
        let mut r = Rollup::new(seed);
        let body = if bytes.starts_with(b"timeStamp") { &bytes[det.header_len..] } else { bytes };
        det.parser.parse_block(body, &mut Feed(&mut r));
        r
    }

    #[test]
    fn merging_split_input_equals_single_pass() {
        let bytes = data(60_000);
        let det = detect(&bytes[..4096], None, None).unwrap();
        let body = &bytes[det.header_len..];
        let cut =
            crate::parse::complete_prefix(&body[..body.len() / 3], crate::parse::SplitKind::CsvLines, false);
        let cut2 = cut
            + crate::parse::complete_prefix(
                &body[cut..cut + body.len() / 3],
                crate::parse::SplitKind::CsvLines,
                false,
            );

        let single = rollup_of(&bytes, 1).finish(meta());
        let (mut a, b, c) = (Rollup::new(2), Rollup::new(3), Rollup::new(4));
        let (mut b, mut c) = (b, c);
        det.parser.parse_block(&body[..cut], &mut Feed(&mut a));
        det.parser.parse_block(&body[cut..cut2], &mut Feed(&mut b));
        det.parser.parse_block(&body[cut2..], &mut Feed(&mut c));
        a.merge(b).unwrap();
        a.merge(c).unwrap();
        let merged = a.finish(meta());

        assert_eq!(merged.totals, single.totals);
        assert_eq!(merged.labels.len(), single.labels.len());
        assert_eq!(merged.overall_hist, single.overall_hist);
        for name in &single.labels {
            let (i, j) = (single.label_id(name).unwrap(), merged.label_id(name).unwrap());
            let (s, m) = (&single.per_label[i], &merged.per_label[j]);
            assert_eq!((s.count, s.errors, s.min, s.max), (m.count, m.errors, m.min, m.max), "{name}");
            assert_eq!(s.hist, m.hist, "{name}");
            assert!((s.moments.mean - m.moments.mean).abs() < 1e-6, "{name}");
            assert_eq!(s.series.iter().count(), m.series.iter().count(), "{name}");
        }
        let cells = |r: &Report| -> Vec<(i64, u64, u64, u64, Sketch)> {
            r.global.iter().map(|(t, c)| (t, c.n, c.err, c.sum_el, c.sketch.clone())).collect()
        };
        assert_eq!(cells(&merged), cells(&single));
        assert_eq!(merged.scatter.len(), single.scatter.len());
        assert_eq!(
            single.slowest.iter().map(|r| r.elapsed).collect::<Vec<_>>(),
            merged.slowest.iter().map(|r| r.elapsed).collect::<Vec<_>>()
        );
        let sum_err: u64 = single.err_pairs.iter().map(|e| e.2).sum();
        assert_eq!(sum_err, merged.err_pairs.iter().map(|e| e.2).sum::<u64>());
        let (c1, c2) = (single.corr.get(0, 2).unwrap(), merged.corr.get(0, 2).unwrap());
        assert!((c1 - c2).abs() < 1e-9);
    }

    #[test]
    fn global_series_totals_match_row_count_and_errors() {
        let r = rollup_of(&data(30_000), 1).finish(meta());
        let n: u64 = r.global.iter().map(|(_, c)| c.n).sum();
        let e: u64 = r.global.iter().map(|(_, c)| c.err).sum();
        assert_eq!(n, 30_000);
        assert_eq!(e, r.per_label.iter().map(|l| l.errors).sum::<u64>());
        assert_eq!(r.overall_hist.total(), 30_000);
        assert_eq!(r.scatter.len(), 30_000.min(SCATTER_SAMPLES));
        assert!(r.slowest.windows(2).all(|w| w[0].elapsed >= w[1].elapsed));
        assert_eq!(r.slowest.len(), TOP_GLOBAL);
    }

    #[test]
    fn budgets_coarsen_global_series() {
        let mut r = Rollup::new(1);
        // 1 sample every 5 s for ~2 days => far more than MAX_GLOBAL_CELLS buckets.
        for i in 0..40_000i64 {
            let mut s = SampleRef::new(1_700_000_000_000 + i * 5_000, 10, "a");
            s.success = Some(true);
            r.add(&s).unwrap();
        }
        r.enforce_budgets();
        assert!(r.global.len() <= MAX_GLOBAL_CELLS);
        assert!(r.global.width_idx() > GLOBAL_WIDTH_IDX);
        assert_eq!(r.global.iter().map(|(_, c)| c.n).sum::<u64>(), 40_000);
    }

    fn at(ts_ms: i64, label: &str) -> SampleRef<'_> {
        let mut s = SampleRef::new(ts_ms, 10, label);
        s.success = Some(true);
        s
    }

    #[test]
    fn a_far_off_sample_coarsens_the_series_instead_of_allocating_buckets() {
        let mut r = Rollup::new(1);
        r.add(&at(1_700_000_000_000, "a")).unwrap();
        // 2000-01-01: ~24 years earlier, 150 million 5-second buckets.
        r.add(&at(946_684_800_000, "a")).unwrap();
        r.add(&at(946_684_800_000, "b")).unwrap();
        assert!(r.global.len() <= MAX_GLOBAL_CELLS, "{} global buckets", r.global.len());
        let label_cells: usize = r.per_label.iter().map(|l| l.series.len()).sum();
        assert!(label_cells <= LABEL_CELL_BUDGET, "{label_cells} label buckets");
        let rep = r.finish(meta());
        assert_eq!(rep.global.iter().map(|(_, c)| c.n).sum::<u64>(), 3);
    }

    #[test]
    fn a_sample_beyond_the_coarsest_buckets_is_an_error_not_an_allocation() {
        let mut r = Rollup::new(1);
        r.add(&at(1_700_000_000_000, "a")).unwrap();
        for far in [-200_000_000_000, i64::MIN, i64::MAX, 1_700_000_000_000 + 100 * 365 * 86_400_000] {
            let e = r.add(&at(far, "a")).unwrap_err();
            assert_eq!(e.ts_ms, far);
            assert!(e.to_string().contains(&far.to_string()), "{e}");
        }
        assert_eq!(r.totals.rows, 1, "rejected samples are not counted");
        assert_eq!(r.labels.len(), 1);
    }

    #[test]
    fn merging_runs_years_apart_stays_within_the_bucket_budgets() {
        let (mut a, mut b) = (Rollup::new(1), Rollup::new(2));
        a.add(&at(946_684_800_000, "a")).unwrap();
        b.add(&at(1_700_000_000_000, "a")).unwrap();
        a.merge(b).unwrap();
        assert!(a.global.len() <= MAX_GLOBAL_CELLS, "{} global buckets", a.global.len());
        assert!(a.per_label[0].series.len() <= LABEL_CELL_BUDGET);
        assert_eq!(a.totals.rows, 2);

        let (mut a, mut b) = (Rollup::new(1), Rollup::new(2));
        a.add(&at(0, "a")).unwrap();
        b.add(&at(1_700_000_000_000 + 100 * 365 * 86_400_000, "a")).unwrap();
        assert!(a.merge(b).is_err());
    }

    #[test]
    fn report_round_trips_through_bincode() {
        let r = rollup_of(&data(5_000), 1).finish(meta());
        let bytes = bincode::serialize(&r).unwrap();
        let mut back: Report = bincode::deserialize(&bytes).unwrap();
        back.prepare();
        assert_eq!(back.overall_hist.quantile(0.9), r.overall_hist.quantile(0.9));
        assert_eq!(back.global.len(), r.global.len());
        assert_eq!(back.labels, r.labels);
    }
}
