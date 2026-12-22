//! `perfsage.ingest/0`: one request per NDJSON line (see the PerfSage wire protocols, section 1).
//!
//! `t` is the request start in Unix epoch milliseconds and `e` the elapsed milliseconds. A line
//! with a `schema` key is a header, never a request; the first one may carry a Run Context.

use crate::model::{RowSink, SampleRef};
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde_json::value::RawValue;
use std::borrow::Cow;

pub const SCHEMA: &str = "perfsage.ingest/0";
const SCHEMA_PREFIX: &str = "perfsage.ingest/";

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(default)]
    schema: Option<IgnoredAny>,
    t: Option<i64>,
    e: Option<i64>,
    #[serde(borrow)]
    l: Option<Cow<'a, str>>,
    s: Option<bool>,
    #[serde(borrow, default)]
    c: Option<Cow<'a, str>>,
    b: Option<i64>,
    sb: Option<i64>,
    u: Option<i64>,
    lat: Option<i64>,
    con: Option<i64>,
}

#[derive(Deserialize)]
struct Header<'a> {
    schema: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    run: Option<&'a RawValue>,
}

fn trim_line(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn first_line(head: &[u8]) -> Option<&[u8]> {
    head.split(|&b| b == b'\n').map(trim_line).find(|l| l.iter().any(|b| !b.is_ascii_whitespace()))
}

/// What the first line of an input says about this format.
#[derive(Debug, PartialEq, Eq)]
pub enum Sniff {
    /// `perfsage.ingest/0` records (with or without a header).
    Records,
    /// A header naming a version this build cannot read.
    Unsupported(String),
    NotIngest,
}

/// Recognises a header (`schema` = `perfsage.ingest/…`) or a record (`t`, `e`, `l` and `s`).
pub fn sniff(head: &[u8]) -> Sniff {
    let Some(line) = first_line(head) else { return Sniff::NotIngest };
    match serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(line) {
        Ok(obj) => match obj.get("schema").and_then(|v| v.as_str()) {
            Some(SCHEMA) => Sniff::Records,
            Some(s) if s.starts_with(SCHEMA_PREFIX) => Sniff::Unsupported(s.to_string()),
            Some(_) => Sniff::NotIngest,
            None if ["t", "e", "l", "s"].iter().all(|k| obj.contains_key(*k)) => Sniff::Records,
            None => Sniff::NotIngest,
        },
        // A header longer than the sniffed head is cut off; its schema is near the start.
        Err(_) if memchr::memmem::find(line, b"\"perfsage.ingest/0\"").is_some() => Sniff::Records,
        Err(_) => Sniff::NotIngest,
    }
}

/// The Run Context in the header line, as written; `None` without a header or `run`.
pub fn header_run_context(head: &[u8]) -> Result<Option<String>, String> {
    let Some(line) = first_line(head) else { return Ok(None) };
    let Ok(header) = serde_json::from_slice::<Header<'_>>(line) else { return Ok(None) };
    if header.schema.as_deref() != Some(SCHEMA) {
        return Ok(None);
    }
    match header.run {
        None => Ok(None),
        Some(raw) if raw.get().trim_start().starts_with('{') => Ok(Some(raw.get().to_string())),
        Some(raw) if raw.get() == "null" => Ok(None),
        Some(raw) => Err(format!("{SCHEMA} header: run must be a Run Context object, got {}", raw.get())),
    }
}

/// Parses a block of complete lines.
pub fn parse_block<S: RowSink>(block: &[u8], sink: &mut S) {
    for raw in block.split(|&b| b == b'\n') {
        let line = trim_line(raw);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let r: Record<'_> = match serde_json::from_slice(line) {
            Ok(r) => r,
            Err(e) => {
                sink.reject(&format!("invalid {SCHEMA} record: {e}"), line);
                continue;
            }
        };
        if r.schema.is_some() {
            continue;
        }
        let missing =
            [("t", r.t.is_none()), ("e", r.e.is_none()), ("l", r.l.is_none()), ("s", r.s.is_none())]
                .into_iter()
                .find(|(_, absent)| *absent);
        if let Some((field, _)) = missing {
            sink.reject(&format!("missing required field {field}"), line);
            continue;
        }
        let (Some(t), Some(e), Some(label), Some(success)) = (r.t, r.e, r.l.as_deref(), r.s) else {
            continue;
        };
        if e < 0 {
            sink.reject(&format!("elapsed is negative: {e}"), line);
            continue;
        }
        if label.is_empty() {
            sink.reject("empty label l", line);
            continue;
        }
        let mut s = SampleRef::new(t, e, label);
        s.success = Some(success);
        s.response_code = r.c.as_deref().unwrap_or("");
        s.bytes = r.b;
        s.sent_bytes = r.sb;
        s.all_threads = r.u;
        s.grp_threads = r.u;
        s.latency = r.lat;
        s.connect = r.con;
        sink.sample(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_records_and_other_json_are_told_apart() {
        assert_eq!(sniff(b"\n{\"schema\":\"perfsage.ingest/0\"}\n"), Sniff::Records);
        assert_eq!(sniff(b"{\"t\":1,\"e\":2,\"l\":\"a\",\"s\":true}"), Sniff::Records);
        assert_eq!(
            sniff(b"{\"schema\":\"perfsage.ingest/1\"}"),
            Sniff::Unsupported("perfsage.ingest/1".into())
        );
        assert_eq!(sniff(b"{\"type\":\"Point\"}"), Sniff::NotIngest);
        assert_eq!(sniff(b"{\"t\":1,\"e\":2}"), Sniff::NotIngest);
        let long = format!("{{\"schema\":\"perfsage.ingest/0\",\"run\":{{\"x\":\"{}", "y".repeat(100));
        assert_eq!(sniff(long.as_bytes()), Sniff::Records, "a header cut off by the sniff window");
    }
}
