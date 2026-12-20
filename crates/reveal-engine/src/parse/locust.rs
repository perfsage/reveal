//! Locust `*_stats_history.csv` (pre-aggregated) support.
//!
//! The history file has no per-request rows. Each row carries the cumulative
//! request/failure counts and the rolling-window latency percentiles of one
//! endpoint. Each interval is expanded into a quantile staircase of weighted
//! samples, which keeps counts, error counts and the percentile shape intact
//! while being an approximation of the true distribution.

use super::csvline::{split_record, Records};
use super::mapped::header_names;
use crate::model::{RowSink, SampleRef};
use crate::timeutil::{parse_f64, parse_i64};
use std::collections::HashMap;

/// Quantile levels of the percentile columns (in file order).
const LEVELS: [(&str, f64); 11] = [
    ("50%", 0.50),
    ("66%", 0.66),
    ("75%", 0.75),
    ("80%", 0.80),
    ("90%", 0.90),
    ("95%", 0.95),
    ("98%", 0.98),
    ("99%", 0.99),
    ("99.9%", 0.999),
    ("99.99%", 0.9999),
    ("100%", 1.0),
];

#[derive(Debug, Clone)]
pub struct StatsCols {
    ts: usize,
    users: Option<usize>,
    name: usize,
    total_count: usize,
    total_fail: usize,
    avg_size: Option<usize>,
    pcts: Vec<(usize, f64)>,
}

impl StatsCols {
    pub fn from_header(header: &[String]) -> Option<Self> {
        let pos = |n: &str| header.iter().position(|h| h.eq_ignore_ascii_case(n));
        let pcts: Vec<(usize, f64)> = LEVELS.iter().filter_map(|(n, q)| pos(n).map(|i| (i, *q))).collect();
        if pcts.is_empty() {
            return None;
        }
        Some(StatsCols {
            ts: pos("Timestamp")?,
            users: pos("User Count"),
            name: pos("Name")?,
            total_count: pos("Total Request Count")?,
            total_fail: pos("Total Failure Count")?,
            avg_size: pos("Total Average Content Size"),
            pcts,
        })
    }
}

/// Parses the whole (small) file as one block; row order matters.
pub fn parse_stats_history<S: RowSink>(cols: &StatsCols, delim: u8, block: &[u8], sink: &mut S) {
    let mut prev: HashMap<Vec<u8>, (f64, f64)> = HashMap::new();
    let mut fields: Vec<&[u8]> = Vec::new();
    for rec in Records::new(block) {
        split_record(rec, delim, &mut fields);
        let get = |i: usize| fields.get(i).copied();
        let (Some(name_raw), Some(ts_raw), Some(cnt_raw), Some(fail_raw)) =
            (get(cols.name), get(cols.ts), get(cols.total_count), get(cols.total_fail))
        else {
            sink.reject("missing required field in Locust stats history row", rec);
            continue;
        };
        if name_raw == b"Aggregated" {
            continue;
        }
        let (Some(ts), Some(count), Some(fails)) =
            (parse_f64(ts_raw), parse_f64(cnt_raw), parse_f64(fail_raw))
        else {
            sink.reject("non-numeric Timestamp/Total Request Count/Total Failure Count", rec);
            continue;
        };
        let Ok(name) = std::str::from_utf8(name_raw) else {
            sink.reject("label is not valid UTF-8", rec);
            continue;
        };
        let (pc, pf) = prev.get(name_raw).copied().unwrap_or((0.0, 0.0));
        prev.insert(name_raw.to_vec(), (count, fails));
        let n = (count - pc).round() as i64;
        if n <= 0 {
            continue;
        }
        let nf = ((fails - pf).round() as i64).clamp(0, n);
        let ts_ms = (ts * 1000.0).round() as i64;
        let users = cols.users.and_then(get).and_then(parse_i64);
        let size = cols.avg_size.and_then(get).and_then(parse_f64).map(|v| v as i64);

        let ok = n - nf;
        let mut assigned = 0i64;
        let bands: Vec<(f64, f64)> =
            cols.pcts.iter().filter_map(|&(i, q)| get(i).and_then(parse_f64).map(|v| (q, v))).collect();
        for (k, &(q, value)) in bands.iter().enumerate() {
            let target = if k + 1 == bands.len() { ok } else { (ok as f64 * q).floor() as i64 };
            let w = target - assigned;
            if w > 0 {
                emit(sink, ts_ms, value, name, true, w, users, size);
                assigned = target;
            }
        }
        if nf > 0 {
            let median = bands.first().map_or(0.0, |b| b.1);
            emit(sink, ts_ms, median, name, false, nf, users, size);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit<S: RowSink>(
    sink: &mut S,
    ts_ms: i64,
    elapsed_ms: f64,
    name: &str,
    success: bool,
    weight: i64,
    users: Option<i64>,
    size: Option<i64>,
) {
    let mut s = SampleRef::new(ts_ms, elapsed_ms.max(0.0).round() as i64, name);
    s.success = Some(success);
    s.response_code = if success { "200" } else { "ERR" };
    s.weight = weight as u32;
    s.grp_threads = users;
    s.all_threads = users;
    s.bytes = size;
    sink.sample(&s);
}

/// Header helper used by detection.
pub fn history_header(rec: &[u8], delim: u8) -> Vec<String> {
    header_names(rec, delim)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collect {
        rows: Vec<(i64, i64, bool, u32)>,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.rows.push((s.ts_ms, s.elapsed, s.success.unwrap(), s.weight));
        }
        fn reject(&mut self, _r: &str, _raw: &[u8]) {}
    }

    #[test]
    fn expands_intervals_into_weighted_staircase() {
        let hdr = "Timestamp,User Count,Type,Name,Requests/s,Failures/s,50%,66%,75%,80%,90%,95%,98%,99%,99.9%,99.99%,100%,Total Request Count,Total Failure Count,Total Median Response Time,Total Average Response Time,Total Min Response Time,Total Max Response Time,Total Average Content Size";
        let names = header_names(hdr.as_bytes(), b',');
        let cols = StatsCols::from_header(&names).unwrap();
        let data = "1700000000,5,GET,/a,10,0,100,120,130,140,200,300,400,500,600,700,800,10,0,100,110,50,800,512\n\
                    1700000001,5,GET,/a,10,1,100,120,130,140,200,300,400,500,600,700,800,30,2,100,110,50,800,512\n\
                    1700000001,5,,Aggregated,10,1,100,120,130,140,200,300,400,500,600,700,800,30,2,100,110,50,800,512\n";
        let mut sink = Collect::default();
        parse_stats_history(&cols, b',', data.as_bytes(), &mut sink);
        let total: u32 = sink.rows.iter().map(|r| r.3).sum();
        assert_eq!(total, 30, "aggregated row must not double count");
        let failed: u32 = sink.rows.iter().filter(|r| !r.2).map(|r| r.3).sum();
        assert_eq!(failed, 2);
        assert!(sink.rows.iter().any(|r| r.1 == 800));
    }
}
