//! Streaming JMeter XML JTL parser (`<httpSample>` / `<sample>` elements).

use crate::model::{RowSink, SampleRef};
use crate::timeutil::{normalize_bool, normalize_timestamp, parse_i64};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

#[derive(Default)]
struct Pending {
    ts: Option<Vec<u8>>,
    elapsed: Option<Vec<u8>>,
    label: String,
    code: String,
    success: Option<bool>,
    bytes: Option<i64>,
    sent: Option<i64>,
    grp: Option<i64>,
    all: Option<i64>,
    latency: Option<i64>,
    idle: Option<i64>,
    connect: Option<i64>,
    url: String,
}

fn is_sample(name: &[u8]) -> bool {
    name == b"httpSample" || name == b"sample"
}

fn read_attrs(e: &BytesStart<'_>) -> Pending {
    let mut p = Pending::default();
    for a in e.attributes().with_checks(false).flatten() {
        let v = a.unescape_value().map(|c| c.into_owned()).unwrap_or_default();
        match a.key.as_ref() {
            b"ts" => p.ts = Some(v.into_bytes()),
            b"t" => p.elapsed = Some(v.into_bytes()),
            b"lb" => p.label = v,
            b"rc" => p.code = v,
            b"s" => p.success = normalize_bool(v.as_bytes()),
            b"by" => p.bytes = parse_i64(v.as_bytes()),
            b"sby" => p.sent = parse_i64(v.as_bytes()),
            b"ng" => p.grp = parse_i64(v.as_bytes()),
            b"na" => p.all = parse_i64(v.as_bytes()),
            b"lt" => p.latency = parse_i64(v.as_bytes()),
            b"it" => p.idle = parse_i64(v.as_bytes()),
            b"ct" => p.connect = parse_i64(v.as_bytes()),
            _ => {}
        }
    }
    p
}

fn emit<S: RowSink>(p: &Pending, sink: &mut S) {
    let raw = || format!("<sample lb={:?} ts={:?} t={:?}>", p.label, p.ts, p.elapsed).into_bytes();
    let Some(elapsed_raw) = &p.elapsed else {
        sink.reject("missing required field: elapsed", &raw());
        return;
    };
    let elapsed = match parse_i64(elapsed_raw) {
        None => {
            sink.reject("elapsed is null", &raw());
            return;
        }
        Some(v) if v < 0 => {
            sink.reject(&format!("elapsed is negative: {v}"), &raw());
            return;
        }
        Some(v) => v,
    };
    let Some(ts_raw) = &p.ts else {
        sink.reject("missing required field: timestamp_ms", &raw());
        return;
    };
    let Ok(ts) = normalize_timestamp(ts_raw) else {
        sink.reject(&format!("unparseable timestamp: {:?}", String::from_utf8_lossy(ts_raw)), &raw());
        return;
    };
    let mut s = SampleRef::new(ts, elapsed, &p.label);
    s.response_code = &p.code;
    s.success = p.success;
    s.bytes = p.bytes;
    s.sent_bytes = p.sent;
    s.grp_threads = p.grp;
    s.all_threads = p.all;
    s.latency = p.latency;
    s.idle_time = p.idle;
    s.connect = p.connect;
    s.url = &p.url;
    sink.sample(&s);
}

/// Parses a block of XML containing complete sample elements. The block may
/// carry the document prolog and/or epilog; malformed tails are tolerated.
pub fn parse_block<S: RowSink>(block: &[u8], sink: &mut S) {
    let mut reader = Reader::from_reader(block);
    let cfg = reader.config_mut();
    cfg.check_end_names = false;
    cfg.allow_unmatched_ends = true;
    let mut stack: Vec<Pending> = Vec::new();
    let mut in_url = false;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if is_sample(e.name().as_ref()) {
                    stack.push(read_attrs(&e));
                } else if e.name().as_ref() == b"java.net.URL" {
                    in_url = true;
                }
            }
            Ok(Event::Empty(e)) => {
                if is_sample(e.name().as_ref()) {
                    emit(&read_attrs(&e), sink);
                }
            }
            Ok(Event::Text(t)) => {
                if in_url {
                    if let (Some(top), Ok(text)) = (stack.last_mut(), t.unescape()) {
                        top.url.push_str(&text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                if is_sample(e.name().as_ref()) {
                    if let Some(p) = stack.pop() {
                        emit(&p, sink);
                    }
                } else if e.name().as_ref() == b"java.net.URL" {
                    in_url = false;
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        buf.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collect {
        rows: Vec<(i64, i64, String, Option<bool>, String, String)>,
        rejects: Vec<String>,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.rows.push((
                s.ts_ms,
                s.elapsed,
                s.label.into(),
                s.success,
                s.response_code.into(),
                s.url.into(),
            ));
        }
        fn reject(&mut self, reason: &str, _raw: &[u8]) {
            self.rejects.push(reason.into());
        }
    }

    #[test]
    fn parses_http_and_plain_samples_with_nesting_and_url() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<testResults version="1.2">
<httpSample t="120" lt="80" ts="1700000000000" s="true" lb="GET /a" rc="200" rm="OK" tn="T 1-1" by="512" sby="64" ng="3" na="5" ct="10" it="0">
  <java.net.URL>http://h/a?x=1&amp;y=2</java.net.URL>
  <httpSample t="30" ts="1700000000010" s="true" lb="redirect" rc="302"/>
</httpSample>
<sample t="7" ts="1700000001000" s="false" lb="JDBC &quot;q&quot;" rc="500"/>
<sample t="-1" ts="1700000002000" s="true" lb="neg" rc="200"/>
</testResults>"#;
        let mut sink = Collect::default();
        parse_block(xml, &mut sink);
        assert_eq!(sink.rows.len(), 3);
        let top = sink.rows.iter().find(|r| r.2 == "GET /a").unwrap();
        assert_eq!(top.0, 1_700_000_000_000);
        assert_eq!(top.5, "http://h/a?x=1&y=2");
        let jdbc = sink.rows.iter().find(|r| r.2.starts_with("JDBC")).unwrap();
        assert_eq!(jdbc.2, "JDBC \"q\"");
        assert_eq!(jdbc.3, Some(false));
        assert_eq!(sink.rejects, vec!["elapsed is negative: -1".to_string()]);
    }

    #[test]
    fn tolerates_truncated_documents() {
        let mut sink = Collect::default();
        parse_block(br#"<testResults><sample t="5" ts="1700000000000" s="true" lb="a" rc="200"/><sample t="6" ts="17"#, &mut sink);
        assert_eq!(sink.rows.len(), 1);
    }
}
