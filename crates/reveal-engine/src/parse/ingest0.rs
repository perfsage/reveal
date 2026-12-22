//! `perfsage.ingest/0`: one request per NDJSON line (see the PerfSage wire protocols, section 1).
//!
//! `t` is the request start in Unix epoch milliseconds and `e` the elapsed milliseconds. A line
//! with a `schema` key is a header, never a request; the first one may carry a Run Context.
//! Integers may be written as integral floats (`120.0`), as JSON Schema allows.

use crate::model::{RowSink, SampleRef};
use serde::de::{self, IgnoredAny, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::borrow::Cow;
use std::fmt;

pub const SCHEMA: &str = "perfsage.ingest/0";
const SCHEMA_PREFIX: &str = "perfsage.ingest/";
const BOM: &[u8] = b"\xEF\xBB\xBF";

#[derive(Deserialize)]
struct Record<'a> {
    #[serde(default, deserialize_with = "present")]
    schema: bool,
    #[serde(default, deserialize_with = "integer")]
    t: Option<i64>,
    #[serde(default, deserialize_with = "integer")]
    e: Option<i64>,
    #[serde(borrow)]
    l: Option<Cow<'a, str>>,
    s: Option<bool>,
    #[serde(borrow, default)]
    c: Option<Cow<'a, str>>,
    #[serde(default, deserialize_with = "integer")]
    b: Option<i64>,
    #[serde(default, deserialize_with = "integer")]
    sb: Option<i64>,
    #[serde(default, deserialize_with = "integer")]
    u: Option<i64>,
    #[serde(default, deserialize_with = "integer")]
    lat: Option<i64>,
    #[serde(default, deserialize_with = "integer")]
    con: Option<i64>,
}

/// `true` for any value, `null` included: the key's presence is what counts.
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(d).map(|_| true)
}

/// An `i64` written as an integer or an integral float; `null` is absent.
fn integer<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    struct Integer;
    impl Visitor<'_> for Integer {
        type Value = Option<i64>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an integer")
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            i64::try_from(v).map(Some).map_err(|_| E::custom(format!("integer {v} is above {}", i64::MAX)))
        }

        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
            // 2^63 is the first float past i64::MAX.
            if v.fract() == 0.0 && v >= i64::MIN as f64 && v < 9_223_372_036_854_775_808.0 {
                Ok(Some(v as i64))
            } else {
                Err(E::custom(format!("expected an integer, got {v}")))
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
    }
    d.deserialize_any(Integer)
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
    let head = head.strip_prefix(BOM).unwrap_or(head);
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
    let block = block.strip_prefix(BOM).unwrap_or(block);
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
        if r.schema {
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
        if t.checked_add(e).is_none() {
            sink.reject(&format!("end time out of range: t {t} + e {e} overflows a 64-bit timestamp"), line);
            continue;
        }
        if label.is_empty() {
            sink.reject("empty label l", line);
            continue;
        }
        let mut optional = |name: &str, v: Option<i64>| match v {
            Some(n) if n < 0 => {
                sink.note(&format!("negative value dropped: {name} is negative: {n}"), line);
                None
            }
            v => v,
        };
        let (b, sb, u, lat, con) = (
            optional("b", r.b),
            optional("sb", r.sb),
            optional("u", r.u),
            optional("lat", r.lat),
            optional("con", r.con),
        );
        let mut s = SampleRef::new(t, e, label);
        s.success = Some(success);
        s.response_code = r.c.as_deref().unwrap_or("");
        s.bytes = b;
        s.sent_bytes = sb;
        s.all_threads = u;
        s.grp_threads = u;
        s.latency = lat;
        s.connect = con;
        sink.sample(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `t`, `e`, `b`, `lat`, `u` of an accepted record.
    type Seen = (i64, i64, Option<i64>, Option<i64>, Option<i64>);

    #[derive(Default)]
    struct Collect {
        samples: Vec<Seen>,
        rejects: Vec<String>,
        notes: Vec<String>,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.samples.push((s.ts_ms, s.elapsed, s.bytes, s.latency, s.all_threads));
        }
        fn reject(&mut self, reason: &str, _raw: &[u8]) {
            self.rejects.push(reason.to_string());
        }
        fn note(&mut self, what: &str, _raw: &[u8]) {
            self.notes.push(what.to_string());
        }
    }

    fn parse(text: &str) -> Collect {
        let mut c = Collect::default();
        parse_block(text.as_bytes(), &mut c);
        c
    }

    #[test]
    fn integral_floats_are_integers_and_fractions_are_rejected() {
        let c = parse(r#"{"t":1700000000000.0,"e":120.0,"l":"a","s":true,"b":512.0,"u":1e1}"#);
        assert_eq!(c.samples, vec![(1_700_000_000_000, 120, Some(512), None, Some(10))]);
        assert!(c.rejects.is_empty(), "{:?}", c.rejects);
        let c = parse(r#"{"t":1700000000000,"e":1.5,"l":"a","s":true}"#);
        assert!(c.samples.is_empty());
        assert!(c.rejects[0].contains("integer") && c.rejects[0].contains("1.5"), "{:?}", c.rejects);
    }

    #[test]
    fn a_line_with_a_schema_key_is_a_header_even_when_it_is_null() {
        let c = parse("{\"schema\":null,\"t\":1700000000000,\"e\":2,\"l\":\"a\",\"s\":true}\n");
        assert!(c.samples.is_empty() && c.rejects.is_empty(), "{:?} {:?}", c.samples, c.rejects);
    }

    #[test]
    fn negative_optional_values_are_dropped_and_noted() {
        let c = parse(r#"{"t":1700000000000,"e":5,"l":"a","s":true,"b":-1,"lat":-2,"u":3,"sb":-4,"con":-5}"#);
        assert_eq!(c.samples, vec![(1_700_000_000_000, 5, None, None, Some(3))]);
        assert_eq!(c.notes.len(), 4, "{:?}", c.notes);
        assert!(c.notes.iter().any(|n| n.contains("b is negative: -1")), "{:?}", c.notes);
    }

    #[test]
    fn a_byte_order_mark_is_ignored() {
        let text = "\u{FEFF}{\"schema\":\"perfsage.ingest/0\",\"run\":{\"a\":1}}\n{\"t\":1700000000000,\"e\":2,\"l\":\"a\",\"s\":true}\n";
        let c = parse(text);
        assert_eq!((c.samples.len(), c.rejects.len()), (1, 0), "{:?}", c.rejects);
        assert_eq!(header_run_context(text.as_bytes()).unwrap().as_deref(), Some("{\"a\":1}"));
    }

    #[test]
    fn an_end_past_the_largest_timestamp_is_rejected() {
        let c = parse(r#"{"t":9223372036854775807,"e":9223372036854775807,"l":"a","s":true}"#);
        assert!(c.samples.is_empty());
        assert!(c.rejects[0].starts_with("end time out of range"), "{:?}", c.rejects);
    }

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
