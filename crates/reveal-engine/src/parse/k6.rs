//! k6 `--out json` (NDJSON) and `--out csv` parsers.
//!
//! k6 emits one point per metric per request. Points of a single request are
//! consecutive and share a timestamp: `http_req_duration` carries the elapsed
//! time and the tags, the remaining points enrich it (TTFB, connect, bytes,
//! failure). A request is emitted when the next `http_req_duration` arrives,
//! the timestamp changes, or the block ends.

use super::csvline::{split_record, unquote, Records};
use crate::model::{RowSink, SampleRef};
use crate::timeutil::{parse_datetime_ms, parse_f64, parse_i64};
use serde::Deserialize;
use std::borrow::Cow;

#[derive(Default)]
struct Group<'a> {
    open: bool,
    time_key: Vec<u8>,
    start_ms: i64,
    elapsed: f64,
    name: Cow<'a, str>,
    url: Cow<'a, str>,
    status: Cow<'a, str>,
    expected: Option<bool>,
    failed: Option<bool>,
    waiting: Option<f64>,
    connecting: Option<f64>,
    sent: Option<f64>,
    received: Option<f64>,
}

impl<'a> Group<'a> {
    fn flush<S: RowSink>(&mut self, vus: Option<i64>, sink: &mut S) {
        if !self.open {
            return;
        }
        self.open = false;
        let label: &str = if self.name.is_empty() { &self.url } else { &self.name };
        let mut s = SampleRef::new(self.start_ms, self.elapsed.round() as i64, label);
        s.response_code = &self.status;
        s.url = &self.url;
        s.success = match (self.failed, self.expected) {
            (Some(f), _) => Some(!f),
            (None, Some(e)) => Some(e),
            _ => None,
        };
        s.latency = self.waiting.map(|v| v.round() as i64);
        s.connect = self.connecting.map(|v| v.round() as i64);
        s.sent_bytes = self.sent.map(|v| v as i64);
        s.bytes = self.received.map(|v| v as i64);
        s.grp_threads = vus;
        s.all_threads = vus;
        sink.sample(&s);
        *self = Group { time_key: std::mem::take(&mut self.time_key), ..Default::default() };
    }
}

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow)]
    metric: Cow<'a, str>,
    data: Data<'a>,
}

#[derive(Deserialize)]
struct Data<'a> {
    #[serde(borrow)]
    time: Cow<'a, str>,
    value: f64,
    #[serde(borrow, default)]
    tags: Option<Tags<'a>>,
}

#[derive(Deserialize, Default)]
struct Tags<'a> {
    #[serde(borrow, default)]
    name: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    url: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    status: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    expected_response: Option<Cow<'a, str>>,
}

/// Parses an NDJSON block produced by `k6 run --out json=...`.
pub fn parse_json_block<S: RowSink>(block: &[u8], sink: &mut S) {
    let mut group = Group::default();
    let mut vus: Option<i64> = None;
    for line in block.split(|&b| b == b'\n') {
        if line.len() < 20 || memchr::memmem::find(line, b"\"Point\"").is_none() {
            continue;
        }
        let parsed: Line<'_> = match serde_json::from_slice(line) {
            Ok(l) => l,
            Err(e) => {
                sink.reject(&format!("invalid k6 JSON point: {e}"), line);
                continue;
            }
        };
        let time_bytes = parsed.data.time.as_bytes();
        let Some(end_ms) = parse_datetime_ms(time_bytes) else {
            sink.reject(&format!("unparseable timestamp: {:?}", parsed.data.time), line);
            continue;
        };
        match parsed.metric.as_ref() {
            "vus" => {
                vus = Some(parsed.data.value as i64);
                continue;
            }
            "http_req_duration" => {
                group.flush(vus, sink);
                if parsed.data.value < 0.0 {
                    sink.reject(&format!("elapsed is negative: {}", parsed.data.value), line);
                    continue;
                }
                let tags = parsed.data.tags.unwrap_or_default();
                group.open = true;
                group.elapsed = parsed.data.value;
                group.start_ms = end_ms - parsed.data.value.round() as i64;
                group.name = tags.name.unwrap_or_default();
                group.url = tags.url.unwrap_or_default();
                group.status = tags.status.unwrap_or_default();
                group.expected = tags.expected_response.as_deref().map(|e| e == "true");
                group.time_key.clear();
                group.time_key.extend_from_slice(time_bytes);
            }
            other => {
                if !group.open || group.time_key != time_bytes {
                    continue;
                }
                let v = parsed.data.value;
                match other {
                    "http_req_waiting" => group.waiting = Some(v),
                    "http_req_connecting" => group.connecting = Some(v),
                    "data_sent" => group.sent = Some(v),
                    "data_received" => group.received = Some(v),
                    "http_req_failed" => group.failed = Some(v >= 0.5),
                    _ => {}
                }
            }
        }
    }
    group.flush(vus, sink);
}

/// Column positions in a k6 CSV header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct K6CsvCols {
    pub metric: usize,
    pub ts: usize,
    pub value: usize,
    pub name: Option<usize>,
    pub url: Option<usize>,
    pub status: Option<usize>,
    pub expected: Option<usize>,
}

impl K6CsvCols {
    pub fn from_header(header: &[String]) -> Option<Self> {
        let pos = |n: &str| header.iter().position(|h| h.eq_ignore_ascii_case(n));
        Some(K6CsvCols {
            metric: pos("metric_name")?,
            ts: pos("timestamp")?,
            value: pos("metric_value")?,
            name: pos("name"),
            url: pos("url"),
            status: pos("status"),
            expected: pos("expected_response"),
        })
    }
}

/// Parses a block of k6 CSV rows (no header).
pub fn parse_csv_block<S: RowSink>(cols: &K6CsvCols, delim: u8, block: &[u8], sink: &mut S) {
    let mut fields: Vec<&[u8]> = Vec::with_capacity(24);
    let mut group = Group::default();
    for rec in Records::new(block) {
        split_record(rec, delim, &mut fields);
        let (Some(metric), Some(ts_raw), Some(val_raw)) =
            (fields.get(cols.metric), fields.get(cols.ts), fields.get(cols.value))
        else {
            sink.reject("missing required field: metric_name/timestamp/metric_value", rec);
            continue;
        };
        let Some(value) = parse_f64(val_raw) else {
            sink.reject("metric_value is not numeric", rec);
            continue;
        };
        let end_ms = match parse_i64(ts_raw) {
            Some(v) if v > 1_000_000_000_000 => v,
            Some(v) => v * 1000,
            None => match parse_f64(ts_raw) {
                Some(f) => (f * 1000.0).round() as i64,
                None => {
                    sink.reject(
                        &format!("unparseable timestamp: {:?}", String::from_utf8_lossy(ts_raw)),
                        rec,
                    );
                    continue;
                }
            },
        };
        match *metric {
            b"http_req_duration" => {
                group.flush(None, sink);
                if value < 0.0 {
                    sink.reject(&format!("elapsed is negative: {value}"), rec);
                    continue;
                }
                let text = |i: Option<usize>| -> Cow<'_, str> {
                    match i.and_then(|i| fields.get(i)) {
                        Some(f) => match unquote(f) {
                            Cow::Borrowed(b) => String::from_utf8_lossy(b),
                            Cow::Owned(o) => Cow::Owned(String::from_utf8_lossy(&o).into_owned()),
                        },
                        None => Cow::Borrowed(""),
                    }
                };
                group.open = true;
                group.elapsed = value;
                group.start_ms = end_ms - value.round() as i64;
                group.name = text(cols.name);
                group.url = text(cols.url);
                group.status = text(cols.status);
                group.expected = match text(cols.expected).as_ref() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                };
                group.time_key.clear();
                group.time_key.extend_from_slice(ts_raw);
            }
            other => {
                if !group.open || group.time_key != *ts_raw {
                    continue;
                }
                match other {
                    b"http_req_waiting" => group.waiting = Some(value),
                    b"http_req_connecting" => group.connecting = Some(value),
                    b"data_sent" => group.sent = Some(value),
                    b"data_received" => group.received = Some(value),
                    b"http_req_failed" => group.failed = Some(value >= 0.5),
                    _ => {}
                }
            }
        }
    }
    group.flush(None, sink);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    #[allow(clippy::type_complexity)]
    struct Collect {
        rows: Vec<(i64, i64, String, String, Option<bool>, Option<i64>, Option<i64>, Option<i64>)>,
        rejects: Vec<String>,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.rows.push((
                s.ts_ms,
                s.elapsed,
                s.label.into(),
                s.response_code.into(),
                s.success,
                s.latency,
                s.bytes,
                s.grp_threads,
            ));
        }
        fn reject(&mut self, reason: &str, _raw: &[u8]) {
            self.rejects.push(reason.into());
        }
    }

    const JSON: &str = r#"{"type":"Metric","data":{"type":"trend","contains":"time"},"metric":"http_req_duration"}
{"type":"Point","metric":"vus","data":{"time":"2023-11-14T22:13:20Z","value":7,"tags":null}}
{"type":"Point","metric":"http_reqs","data":{"time":"2023-11-14T22:13:20.500Z","value":1,"tags":{"name":"GET /a","status":"200"}}}
{"type":"Point","metric":"http_req_duration","data":{"time":"2023-11-14T22:13:20.500Z","value":120.4,"tags":{"method":"GET","name":"GET /a","status":"200","url":"http://h/a","expected_response":"true"}}}
{"type":"Point","metric":"http_req_waiting","data":{"time":"2023-11-14T22:13:20.500Z","value":80.2,"tags":{"name":"GET /a"}}}
{"type":"Point","metric":"data_received","data":{"time":"2023-11-14T22:13:20.500Z","value":2048,"tags":{"name":"GET /a"}}}
{"type":"Point","metric":"http_req_failed","data":{"time":"2023-11-14T22:13:20.500Z","value":0,"tags":{"name":"GET /a"}}}
{"type":"Point","metric":"http_req_duration","data":{"time":"2023-11-14T22:13:21Z","value":30,"tags":{"name":"GET /b","status":"500","url":"http://h/b","expected_response":"false"}}}
{"type":"Point","metric":"http_req_failed","data":{"time":"2023-11-14T22:13:21Z","value":1,"tags":{"name":"GET /b"}}}
"#;

    #[test]
    fn json_points_are_joined_into_samples() {
        let mut sink = Collect::default();
        parse_json_block(JSON.as_bytes(), &mut sink);
        assert_eq!(sink.rows.len(), 2);
        let a = &sink.rows[0];
        assert_eq!(a.0, 1_700_000_000_500 - 120);
        assert_eq!((a.1, a.2.as_str(), a.3.as_str()), (120, "GET /a", "200"));
        assert_eq!((a.4, a.5, a.6, a.7), (Some(true), Some(80), Some(2048), Some(7)));
        let b = &sink.rows[1];
        assert_eq!((b.1, b.4), (30, Some(false)));
        assert!(sink.rejects.is_empty(), "{:?}", sink.rejects);
    }

    #[test]
    fn csv_rows_are_joined_by_timestamp() {
        let header: Vec<String> =
            "metric_name,timestamp,metric_value,check,error,error_code,expected_response,group,method,name,proto,scenario,service,status,subproto,tls_version,url,extra_tags,metadata"
                .split(',').map(String::from).collect();
        let cols = K6CsvCols::from_header(&header).unwrap();
        let data = "http_reqs,1700000000,1,,,,true,,GET,GET /a,HTTP/1.1,default,,200,,,http://h/a,,\n\
                    http_req_duration,1700000000,55.5,,,,true,,GET,GET /a,HTTP/1.1,default,,200,,,http://h/a,,\n\
                    http_req_waiting,1700000000,40,,,,true,,GET,GET /a,HTTP/1.1,default,,200,,,http://h/a,,\n\
                    http_req_duration,1700000000,70,,,,false,,GET,GET /b,HTTP/1.1,default,,503,,,http://h/b,,\n";
        let mut sink = Collect::default();
        parse_csv_block(&cols, b',', data.as_bytes(), &mut sink);
        assert_eq!(sink.rows.len(), 2);
        assert_eq!(sink.rows[0].1, 56);
        assert_eq!(sink.rows[0].5, Some(40));
        assert_eq!((sink.rows[1].2.as_str(), sink.rows[1].4), ("GET /b", Some(false)));
    }

    #[test]
    fn bad_json_is_quarantined() {
        let mut sink = Collect::default();
        parse_json_block(b"{\"type\":\"Point\",\"metric\":\"http_req_duration\",\"data\":oops}\n", &mut sink);
        assert_eq!(sink.rejects.len(), 1);
        assert!(sink.rows.is_empty());
    }
}
