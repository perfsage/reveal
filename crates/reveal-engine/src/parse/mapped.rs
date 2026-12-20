//! Header-driven CSV parsing shared by JMeter CSV, Locust and generic CSV.

use super::csvline::{split_record, unquote, Records};
use crate::model::{RowSink, SampleRef};
use crate::timeutil::{normalize_bool, normalize_timestamp, parse_datetime_ms, parse_f64, parse_i64};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Column positions for every canonical field.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cols {
    pub ts: Option<usize>,
    pub elapsed: Option<usize>,
    pub label: Option<usize>,
    pub code: Option<usize>,
    pub success: Option<usize>,
    pub bytes: Option<usize>,
    pub sent: Option<usize>,
    pub grp: Option<usize>,
    pub all: Option<usize>,
    pub url: Option<usize>,
    pub latency: Option<usize>,
    pub idle: Option<usize>,
    pub connect: Option<usize>,
    pub exception: Option<usize>,
}

/// Alias set per canonical field, all lowercase.
pub struct Aliases {
    pub ts: &'static [&'static str],
    pub elapsed: &'static [&'static str],
    pub label: &'static [&'static str],
    pub code: &'static [&'static str],
    pub success: &'static [&'static str],
    pub bytes: &'static [&'static str],
    pub sent: &'static [&'static str],
    pub grp: &'static [&'static str],
    pub all: &'static [&'static str],
    pub url: &'static [&'static str],
    pub latency: &'static [&'static str],
    pub idle: &'static [&'static str],
    pub connect: &'static [&'static str],
    pub exception: &'static [&'static str],
}

pub const JMETER_ALIASES: Aliases = Aliases {
    ts: &["timestamp", "ts"],
    elapsed: &["elapsed"],
    label: &["label", "sampler_label"],
    code: &["responsecode", "response_code"],
    success: &["success"],
    bytes: &["bytes"],
    sent: &["sentbytes", "sent_bytes"],
    grp: &["grpthreads", "grp_threads"],
    all: &["allthreads", "all_threads"],
    url: &["url"],
    latency: &["latency"],
    idle: &["idletime", "idle_time"],
    connect: &["connect"],
    exception: &[],
};

pub const GENERIC_ALIASES: Aliases = Aliases {
    ts: &[
        "timestamp",
        "timestamp_ms",
        "timestamp_s",
        "ts",
        "time",
        "datetime",
        "date",
        "start",
        "start_time",
        "starttime",
    ],
    elapsed: &[
        "elapsed",
        "elapsed_ms",
        "response_time",
        "response_time_ms",
        "responsetime",
        "duration",
        "duration_ms",
        "rt",
        "time_taken",
    ],
    label: &[
        "label",
        "name",
        "request",
        "request_name",
        "endpoint",
        "transaction",
        "sampler_label",
        "request_type_name",
    ],
    code: &["responsecode", "response_code", "status", "status_code", "code", "http_status", "statuscode"],
    success: &["success", "ok", "passed", "successful"],
    bytes: &["bytes", "response_length", "response_size", "content_length", "size", "received_bytes"],
    sent: &["sentbytes", "sent_bytes", "request_size", "request_length"],
    grp: &[
        "grpthreads",
        "grp_threads",
        "user_count",
        "users",
        "vus",
        "threads",
        "concurrency",
        "active_users",
    ],
    all: &["allthreads", "all_threads"],
    url: &["url", "uri", "path"],
    latency: &["ttfb", "time_to_first_byte", "waiting", "latency_ms"],
    idle: &["idletime", "idle_time"],
    connect: &["connect", "connect_time", "connecting"],
    exception: &["exception", "error", "failure", "failure_message", "failuremessage", "errormessage"],
};

fn find(header: &[String], names: &[&str]) -> Option<usize> {
    header.iter().position(|h| names.iter().any(|n| h.eq_ignore_ascii_case(n)))
}

/// Resolves header names against an alias set; the leftmost column wins.
pub fn build_cols(header: &[String], a: &Aliases) -> Cols {
    Cols {
        ts: find(header, a.ts),
        elapsed: find(header, a.elapsed),
        label: find(header, a.label),
        code: find(header, a.code),
        success: find(header, a.success),
        bytes: find(header, a.bytes),
        sent: find(header, a.sent),
        grp: find(header, a.grp),
        all: find(header, a.all),
        url: find(header, a.url),
        latency: find(header, a.latency),
        idle: find(header, a.idle),
        connect: find(header, a.connect),
        exception: find(header, a.exception),
    }
}

/// User-supplied column mapping (the "generic CSV" flow).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenericMapping {
    pub timestamp: Option<String>,
    pub elapsed: Option<String>,
    pub label: Option<String>,
    pub response_code: Option<String>,
    pub success: Option<String>,
    pub bytes: Option<String>,
    pub threads: Option<String>,
    pub url: Option<String>,
    /// Unit of the elapsed column: `ms` (default), `s`, `us` or `ns`.
    pub elapsed_unit: Option<String>,
    pub delimiter: Option<char>,
}

impl GenericMapping {
    pub fn elapsed_scale(&self) -> Result<f64, String> {
        match self.elapsed_unit.as_deref().unwrap_or("ms") {
            "ms" => Ok(1.0),
            "s" => Ok(1000.0),
            "us" => Ok(0.001),
            "ns" => Ok(0.000_001),
            other => Err(format!("unknown elapsed unit {other:?}; expected ms, s, us or ns")),
        }
    }

    pub fn to_cols(&self, header: &[String]) -> Result<Cols, String> {
        let pick = |name: &Option<String>, what: &str| -> Result<Option<usize>, String> {
            match name {
                None => Ok(None),
                Some(n) => header
                    .iter()
                    .position(|h| h == n)
                    .map(Some)
                    .ok_or_else(|| format!("mapped {what} column {n:?} not found in header {header:?}")),
            }
        };
        Ok(Cols {
            ts: pick(&self.timestamp, "timestamp")?,
            elapsed: pick(&self.elapsed, "elapsed")?,
            label: pick(&self.label, "label")?,
            code: pick(&self.response_code, "response code")?,
            success: pick(&self.success, "success")?,
            bytes: pick(&self.bytes, "bytes")?,
            grp: pick(&self.threads, "threads")?,
            url: pick(&self.url, "url")?,
            ..Default::default()
        })
    }
}

/// How timestamps are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TsMode {
    /// JMeter rules: truncating integer, > 1e12 is ms, otherwise seconds.
    Strict,
    /// Fractional seconds are kept to millisecond precision (Locust, generic).
    Fractional,
}

/// A fully resolved mapped-CSV parser.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MappedCsv {
    pub delim: u8,
    pub cols: Cols,
    pub elapsed_scale: f64,
    pub ts_mode: TsMode,
}

fn ts_fractional(raw: &[u8]) -> Option<i64> {
    let t = std::str::from_utf8(raw).ok()?.trim().as_bytes();
    if let Some(v) = parse_i64(t) {
        return Some(if v > 1_000_000_000_000 { v } else { v * 1000 });
    }
    if let Some(f) = parse_f64(t) {
        return Some(if f > 1e12 { f as i64 } else { (f * 1000.0).round() as i64 });
    }
    parse_datetime_ms(t)
}

fn opt_i64(f: Option<&&[u8]>) -> Option<i64> {
    let f = f?;
    if f.is_empty() {
        return None;
    }
    parse_i64(f).or_else(|| parse_f64(f).map(|v| v as i64))
}

impl MappedCsv {
    pub fn parse_block<S: RowSink>(&self, block: &[u8], sink: &mut S) {
        let mut fields: Vec<&[u8]> = Vec::with_capacity(24);
        for rec in Records::new(block) {
            split_record(rec, self.delim, &mut fields);
            self.parse_record(rec, &fields, sink);
        }
    }

    fn parse_record<S: RowSink>(&self, rec: &[u8], f: &[&[u8]], sink: &mut S) {
        let c = &self.cols;
        let get = |i: Option<usize>| i.and_then(|i| f.get(i));

        let mut reasons: Vec<String> = Vec::new();
        let elapsed = match get(c.elapsed) {
            None => {
                reasons.push("missing required field: elapsed".into());
                0
            }
            Some(raw) => {
                let parsed = if self.elapsed_scale == 1.0 && self.ts_mode == TsMode::Strict {
                    parse_i64(raw)
                } else {
                    parse_i64(raw)
                        .map(|v| (v as f64 * self.elapsed_scale).round() as i64)
                        .or_else(|| parse_f64(raw).map(|v| (v * self.elapsed_scale).round() as i64))
                };
                match parsed {
                    None => {
                        reasons.push("elapsed is null".into());
                        0
                    }
                    Some(v) if v < 0 => {
                        reasons.push(format!("elapsed is negative: {v}"));
                        0
                    }
                    Some(v) => v,
                }
            }
        };
        let ts = match get(c.ts) {
            None => {
                reasons.push("missing required field: timestamp_ms".into());
                0
            }
            Some(raw) => {
                let parsed = match self.ts_mode {
                    TsMode::Strict => normalize_timestamp(raw).ok(),
                    TsMode::Fractional => ts_fractional(raw),
                };
                match parsed {
                    Some(v) => v,
                    None => {
                        reasons.push(format!("unparseable timestamp: {:?}", String::from_utf8_lossy(raw)));
                        0
                    }
                }
            }
        };
        if !reasons.is_empty() {
            sink.reject(&reasons.join("; "), rec);
            return;
        }

        let label_raw = get(c.label).map(|l| unquote(l));
        let label = match &label_raw {
            Some(l) => match std::str::from_utf8(l) {
                Ok(s) => s,
                Err(_) => {
                    sink.reject("label is not valid UTF-8", rec);
                    return;
                }
            },
            None => "",
        };
        let code = get(c.code).and_then(|v| std::str::from_utf8(v).ok()).unwrap_or("");
        let url_raw = get(c.url).map(|u| unquote(u));
        let url = url_raw.as_ref().and_then(|u| std::str::from_utf8(u).ok()).unwrap_or("");

        let mut success = get(c.success).and_then(|v| normalize_bool(v));
        if success.is_none() {
            if let Some(exc) = get(c.exception) {
                success = Some(exc.iter().all(u8::is_ascii_whitespace));
            }
        }
        if success.is_none() && self.ts_mode == TsMode::Fractional {
            success = code.parse::<u16>().ok().filter(|c| (100..600).contains(c)).map(|c| c < 400);
        }

        let mut s = SampleRef::new(ts, elapsed, label);
        s.response_code = code;
        s.success = success;
        s.bytes = opt_i64(get(c.bytes));
        s.sent_bytes = opt_i64(get(c.sent));
        s.grp_threads = opt_i64(get(c.grp));
        s.all_threads = opt_i64(get(c.all)).or(s.grp_threads);
        s.latency = opt_i64(get(c.latency));
        s.idle_time = opt_i64(get(c.idle));
        s.connect = opt_i64(get(c.connect));
        s.url = url;
        sink.sample(&s);
    }
}

/// Parses the header record into trimmed names (BOM and quotes removed).
pub fn header_names(rec: &[u8], delim: u8) -> Vec<String> {
    let rec = rec.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(rec);
    let mut f = Vec::new();
    split_record(rec, delim, &mut f);
    f.iter().map(|n| String::from_utf8_lossy(n).trim().to_string()).collect()
}

/// Convenience: a name → index lookup for UI mapping previews.
pub fn index_by_name(header: &[String]) -> HashMap<&str, usize> {
    header.iter().enumerate().map(|(i, h)| (h.as_str(), i)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collect {
        rows: Vec<(i64, i64, String, Option<bool>, String)>,
        rejects: Vec<String>,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.rows.push((s.ts_ms, s.elapsed, s.label.to_string(), s.success, s.response_code.to_string()));
        }
        fn reject(&mut self, reason: &str, _raw: &[u8]) {
            self.rejects.push(reason.to_string());
        }
    }

    fn jmeter(header: &str) -> MappedCsv {
        let names = header_names(header.as_bytes(), b',');
        MappedCsv {
            delim: b',',
            cols: build_cols(&names, &JMETER_ALIASES),
            elapsed_scale: 1.0,
            ts_mode: TsMode::Strict,
        }
    }

    #[test]
    fn aliases_resolve_across_jmeter_versions() {
        let p = jmeter("timeStamp,elapsed,label,responseCode,success,bytes,sentBytes,grpThreads,allThreads,URL,Latency,IdleTime,Connect");
        assert_eq!(p.cols.ts, Some(0));
        assert_eq!(p.cols.sent, Some(6));
        assert_eq!(p.cols.latency, Some(10));
        assert_eq!(p.cols.connect, Some(12));
        let q = jmeter("ts,Elapsed,Label,response_code,Success");
        assert_eq!((q.cols.ts, q.cols.elapsed, q.cols.label), (Some(0), Some(1), Some(2)));
    }

    #[test]
    fn valid_rows_and_quarantine_reasons() {
        let p = jmeter("timeStamp,elapsed,label,responseCode,success");
        let data = b"1700000000000,120,GET /a,200,true\n\
                     1700000000500,-5,GET /b,200,true\n\
                     1700000001000,abc,GET /c,200,true\n\
                     notatime,10,GET /d,200,true\n\
                     1700000002,30,\"GET /e,f\",500,FALSE\n";
        let mut sink = Collect::default();
        p.parse_block(data, &mut sink);
        assert_eq!(sink.rows.len(), 2);
        assert_eq!(sink.rows[0], (1_700_000_000_000, 120, "GET /a".into(), Some(true), "200".into()));
        assert_eq!(sink.rows[1], (1_700_000_002_000, 30, "GET /e,f".into(), Some(false), "500".into()));
        assert_eq!(
            sink.rejects,
            vec![
                "elapsed is negative: -5".to_string(),
                "elapsed is null".to_string(),
                "unparseable timestamp: \"notatime\"".to_string(),
            ]
        );
    }

    #[test]
    fn ragged_rows_are_quarantined_not_fatal() {
        let p = jmeter("timeStamp,elapsed,label");
        let mut sink = Collect::default();
        p.parse_block(b"1700000000000\n1700000000000,5,x\n", &mut sink);
        assert_eq!(sink.rows.len(), 1);
        assert_eq!(sink.rejects, vec!["missing required field: elapsed".to_string()]);
    }

    #[test]
    fn unrecognised_success_is_null_not_quarantined() {
        let p = jmeter("timeStamp,elapsed,label,success");
        let mut sink = Collect::default();
        p.parse_block(b"1700000000000,5,x,maybe\n", &mut sink);
        assert_eq!(sink.rows[0].3, None);
    }

    #[test]
    fn fractional_seconds_for_locust_style_logs() {
        let names = header_names(b"timestamp,name,response_time,success", b',');
        let p = MappedCsv {
            delim: b',',
            cols: build_cols(&names, &GENERIC_ALIASES),
            elapsed_scale: 1.0,
            ts_mode: TsMode::Fractional,
        };
        let mut sink = Collect::default();
        p.parse_block(b"1700000000.250,/home,12.6,True\n", &mut sink);
        assert_eq!(sink.rows[0].0, 1_700_000_000_250);
        assert_eq!(sink.rows[0].1, 13);
    }

    #[test]
    fn generic_csv_derives_success_from_the_http_status_when_no_flag_is_mapped() {
        let header = vec!["t".to_string(), "ms".to_string(), "name".to_string(), "http".to_string()];
        let m = GenericMapping {
            timestamp: Some("t".into()),
            elapsed: Some("ms".into()),
            label: Some("name".into()),
            response_code: Some("http".into()),
            ..Default::default()
        };
        let p = MappedCsv {
            delim: b',',
            cols: m.to_cols(&header).unwrap(),
            elapsed_scale: 1.0,
            ts_mode: TsMode::Fractional,
        };
        let mut sink = Collect::default();
        p.parse_block(b"1700000000000,5,/a,200\n1700000000100,5,/a,404\n1700000000200,5,/a,500\n1700000000300,5,/a,Non HTTP\n", &mut sink);
        let ok: Vec<Option<bool>> = sink.rows.iter().map(|r| r.3).collect();
        assert_eq!(ok, vec![Some(true), Some(false), Some(false), None]);
    }

    #[test]
    fn mapping_reports_missing_columns() {
        let header = vec!["a".to_string(), "b".to_string()];
        let m = GenericMapping { timestamp: Some("zzz".into()), ..Default::default() };
        let err = m.to_cols(&header).unwrap_err();
        assert!(err.contains("zzz"), "{err}");
    }
}
