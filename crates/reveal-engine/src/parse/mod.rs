//! Input format detection, block splitting and per-format parsers.

pub mod csvline;
pub mod gatling;
pub mod ingest0;
pub mod jmeter_xml;
pub mod k6;
pub mod locust;
pub mod mapped;

use crate::model::{FormatKind, RowSink};
use csvline::{sniff_delimiter, split_record, Records};
use k6::K6CsvCols;
use locust::StatsCols;
use mapped::{
    build_cols, header_names, Cols, GenericMapping, MappedCsv, TsMode, GENERIC_ALIASES, JMETER_ALIASES,
};
use serde::{Deserialize, Serialize};

/// How a byte stream is cut into independently parsable blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitKind {
    /// CSV records; newlines inside quotes do not end a record.
    CsvLines,
    /// Plain newline-delimited records.
    PlainLines,
    /// Complete top-level `<httpSample>`/`<sample>` elements.
    Xml,
    /// The file must be parsed as a single block (row order matters).
    Whole,
}

/// A resolved parser for one input.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Parser {
    Mapped(Box<MappedCsv>),
    JmeterXml,
    K6Json,
    K6Csv { delim: u8, cols: K6CsvColsSer },
    Gatling,
    LocustStats { delim: u8, header: Vec<String> },
    PerfsageIngest,
}

/// Serializable mirror of [`K6CsvCols`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct K6CsvColsSer {
    pub header: Vec<String>,
}

impl Parser {
    pub fn split_kind(&self) -> SplitKind {
        match self {
            Parser::Mapped(_) | Parser::K6Csv { .. } => SplitKind::CsvLines,
            Parser::JmeterXml => SplitKind::Xml,
            Parser::K6Json | Parser::Gatling | Parser::PerfsageIngest => SplitKind::PlainLines,
            Parser::LocustStats { .. } => SplitKind::Whole,
        }
    }

    pub fn parse_block<S: RowSink>(&self, block: &[u8], sink: &mut S) {
        match self {
            Parser::Mapped(m) => m.parse_block(block, sink),
            Parser::JmeterXml => jmeter_xml::parse_block(block, sink),
            Parser::K6Json => k6::parse_json_block(block, sink),
            Parser::K6Csv { delim, cols } => {
                if let Some(c) = K6CsvCols::from_header(&cols.header) {
                    k6::parse_csv_block(&c, *delim, block, sink);
                }
            }
            Parser::Gatling => gatling::parse_block(block, sink),
            Parser::PerfsageIngest => ingest0::parse_block(block, sink),
            Parser::LocustStats { delim, header } => {
                if let Some(c) = StatsCols::from_header(header) {
                    locust::parse_stats_history(&c, *delim, block, sink);
                }
            }
        }
    }
}

/// Result of sniffing the head of an input.
#[derive(Debug, Clone)]
pub struct Detected {
    pub kind: FormatKind,
    pub parser: Parser,
    /// Bytes of the header record(s) to skip before the data begins.
    pub header_len: usize,
    pub columns: Vec<String>,
    pub delimiter: u8,
}

#[derive(Debug, thiserror::Error)]
pub enum DetectError {
    #[error("input is empty")]
    Empty,
    #[error("input looks binary (NUL byte at offset {0}); expected text")]
    Binary(usize),
    #[error("unrecognised format; columns found: {columns:?}. Provide a column mapping to import it as generic CSV")]
    Unknown { columns: Vec<String>, delimiter: char },
    #[error("invalid generic column mapping: {0}")]
    Mapping(String),
    #[error("forced format {format} does not match the data: {reason}")]
    Forced { format: &'static str, reason: String },
    #[error("unsupported ingest schema {0:?}; this build reads perfsage.ingest/0")]
    UnsupportedSchema(String),
}

fn mapped_parser(m: MappedCsv) -> Parser {
    Parser::Mapped(Box::new(m))
}

fn strip_bom(b: &[u8]) -> (&[u8], usize) {
    match b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(r) => (r, 3),
        None => (b, 0),
    }
}

fn first_record_len(data: &[u8]) -> usize {
    let mut it = Records::new(data);
    match it.next() {
        Some(rec) => {
            let off = rec.as_ptr() as usize - data.as_ptr() as usize + rec.len();
            let mut end = off;
            while end < data.len() && (data[end] == b'\r' || data[end] == b'\n') {
                end += 1;
                if data[end - 1] == b'\n' {
                    break;
                }
            }
            end
        }
        None => data.len(),
    }
}

fn lower(h: &[String]) -> Vec<String> {
    h.iter().map(|s| s.to_ascii_lowercase()).collect()
}

/// Detects the format from the first bytes of an input.
///
/// `forced` skips detection and `mapping` supplies a generic column mapping.
pub fn detect(
    head: &[u8],
    forced: Option<FormatKind>,
    mapping: Option<&GenericMapping>,
) -> Result<Detected, DetectError> {
    if head.iter().all(u8::is_ascii_whitespace) {
        return Err(DetectError::Empty);
    }
    if let Some(i) = head.iter().position(|&b| b == 0) {
        return Err(DetectError::Binary(i));
    }
    let (body, bom) = strip_bom(head);
    let trimmed_start = body.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(0);
    let text = &body[trimmed_start..];

    let kind = match forced {
        Some(k) => k,
        None if mapping.is_some() => FormatKind::GenericCsv,
        None => sniff_kind(text)?,
    };

    let mismatch = |reason: &str| DetectError::Forced { format: kind.as_str(), reason: reason.into() };
    match kind {
        FormatKind::JmeterXml => {
            Ok(Detected { kind, parser: Parser::JmeterXml, header_len: 0, columns: vec![], delimiter: b',' })
        }
        FormatKind::K6Json => {
            Ok(Detected { kind, parser: Parser::K6Json, header_len: 0, columns: vec![], delimiter: b',' })
        }
        FormatKind::GatlingLog => {
            Ok(Detected { kind, parser: Parser::Gatling, header_len: 0, columns: vec![], delimiter: b'\t' })
        }
        FormatKind::PerfsageIngest => Ok(Detected {
            kind,
            parser: Parser::PerfsageIngest,
            header_len: 0,
            columns: vec![],
            delimiter: b',',
        }),
        _ => {
            let delim =
                mapping.and_then(|m| m.delimiter).map(|c| c as u8).unwrap_or_else(|| sniff_delimiter(body));
            let header_len = bom + first_record_len(body);
            let header_rec = Records::new(body).next().ok_or(DetectError::Empty)?;
            let columns = header_names(header_rec, delim);
            match kind {
                FormatKind::K6Csv => {
                    if K6CsvCols::from_header(&columns).is_none() {
                        return Err(mismatch("header lacks metric_name/timestamp/metric_value"));
                    }
                    Ok(Detected {
                        kind,
                        parser: Parser::K6Csv { delim, cols: K6CsvColsSer { header: columns.clone() } },
                        header_len,
                        columns,
                        delimiter: delim,
                    })
                }
                FormatKind::LocustStatsHistory => {
                    if StatsCols::from_header(&columns).is_none() {
                        return Err(mismatch("header lacks Locust stats history columns"));
                    }
                    Ok(Detected {
                        kind,
                        parser: Parser::LocustStats { delim, header: columns.clone() },
                        header_len,
                        columns,
                        delimiter: delim,
                    })
                }
                FormatKind::JmeterCsv => {
                    let cols = build_cols(&columns, &JMETER_ALIASES);
                    if cols.ts.is_some() && cols.elapsed.is_some() {
                        return Ok(Detected {
                            kind,
                            parser: mapped_parser(MappedCsv {
                                delim,
                                cols,
                                elapsed_scale: 1.0,
                                ts_mode: TsMode::Strict,
                            }),
                            header_len,
                            columns,
                            delimiter: delim,
                        });
                    }
                    headerless_jmeter(delim, &columns).ok_or_else(|| {
                        mismatch("header lacks timeStamp/elapsed and no headerless JMeter layout matched")
                    })
                }
                FormatKind::LocustRequests | FormatKind::GenericCsv => {
                    let (cols, scale) = match mapping {
                        Some(m) => (
                            m.to_cols(&columns).map_err(DetectError::Mapping)?,
                            m.elapsed_scale().map_err(DetectError::Mapping)?,
                        ),
                        None => (build_cols(&columns, &GENERIC_ALIASES), 1.0),
                    };
                    if cols.ts.is_none() || cols.elapsed.is_none() {
                        return Err(DetectError::Unknown { columns, delimiter: delim as char });
                    }
                    Ok(Detected {
                        kind,
                        parser: mapped_parser(MappedCsv {
                            delim,
                            cols,
                            elapsed_scale: scale,
                            ts_mode: TsMode::Fractional,
                        }),
                        header_len,
                        columns,
                        delimiter: delim,
                    })
                }
                _ => Err(mismatch("unsupported")),
            }
        }
    }
}

const JMETER_5X: [&str; 17] = [
    "timeStamp",
    "elapsed",
    "label",
    "responseCode",
    "responseMessage",
    "threadName",
    "dataType",
    "success",
    "failureMessage",
    "bytes",
    "sentBytes",
    "grpThreads",
    "allThreads",
    "URL",
    "Latency",
    "IdleTime",
    "Connect",
];
const JMETER_3X: [&str; 16] = [
    "timeStamp",
    "elapsed",
    "label",
    "responseCode",
    "responseMessage",
    "threadName",
    "dataType",
    "success",
    "bytes",
    "sentBytes",
    "grpThreads",
    "allThreads",
    "URL",
    "Latency",
    "IdleTime",
    "Connect",
];
const JMETER_2X: [&str; 9] = [
    "timeStamp",
    "elapsed",
    "label",
    "responseCode",
    "responseMessage",
    "threadName",
    "dataType",
    "success",
    "bytes",
];

/// JMeter writes no header when `print_field_names=false`; infer the layout
/// from the column count of the first data row.
fn headerless_jmeter(delim: u8, first_row: &[String]) -> Option<Detected> {
    let ts_ok = first_row.first().is_some_and(|f| f.len() >= 10 && f.bytes().all(|b| b.is_ascii_digit()));
    let el_ok = first_row.get(1).is_some_and(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()));
    if !(ts_ok && el_ok) {
        return None;
    }
    let names: &[&str] = match first_row.len() {
        17 => &JMETER_5X,
        16 => &JMETER_3X,
        9 => &JMETER_2X,
        _ => return None,
    };
    let columns: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    let cols = build_cols(&columns, &JMETER_ALIASES);
    Some(Detected {
        kind: FormatKind::JmeterCsv,
        parser: mapped_parser(MappedCsv { delim, cols, elapsed_scale: 1.0, ts_mode: TsMode::Strict }),
        header_len: 0,
        columns,
        delimiter: delim,
    })
}

fn sniff_kind(text: &[u8]) -> Result<FormatKind, DetectError> {
    if text.starts_with(b"<?xml") || text.starts_with(b"<testResults") {
        return Ok(FormatKind::JmeterXml);
    }
    if text.first() == Some(&b'{') {
        match ingest0::sniff(text) {
            ingest0::Sniff::Records => return Ok(FormatKind::PerfsageIngest),
            ingest0::Sniff::Unsupported(schema) => return Err(DetectError::UnsupportedSchema(schema)),
            ingest0::Sniff::NotIngest => {}
        }
        let first_line = text.split(|&b| b == b'\n').next().unwrap_or(text);
        if memchr::memmem::find(first_line, b"\"type\"").is_some()
            && (memchr::memmem::find(first_line, b"\"Metric\"").is_some()
                || memchr::memmem::find(first_line, b"\"Point\"").is_some())
        {
            return Ok(FormatKind::K6Json);
        }
        return Err(DetectError::Unknown { columns: vec![], delimiter: ',' });
    }
    if text.starts_with(b"RUN\t") || memchr::memmem::find(text, b"\nREQUEST\t").is_some() {
        return Ok(FormatKind::GatlingLog);
    }
    let delim = sniff_delimiter(text);
    let rec = Records::new(text).next().ok_or(DetectError::Empty)?;
    let mut f = Vec::new();
    split_record(rec, delim, &mut f);
    let columns = header_names(rec, delim);
    let lc = lower(&columns);
    let has = |n: &str| lc.iter().any(|c| c == n);
    if has("metric_name") && has("metric_value") {
        return Ok(FormatKind::K6Csv);
    }
    if has("total request count") && has("name") && has("timestamp") {
        return Ok(FormatKind::LocustStatsHistory);
    }
    let jm = build_cols(&columns, &JMETER_ALIASES);
    if jm.ts.is_some() && jm.elapsed.is_some() {
        return Ok(FormatKind::JmeterCsv);
    }
    if has("response_time") && has("name") {
        return Ok(FormatKind::LocustRequests);
    }
    let g: Cols = build_cols(&columns, &GENERIC_ALIASES);
    if g.ts.is_some() && g.elapsed.is_some() {
        return Ok(FormatKind::GenericCsv);
    }
    if f.len() >= 9 && headerless_jmeter(delim, &columns).is_some() {
        return Ok(FormatKind::JmeterCsv);
    }
    Err(DetectError::Unknown { columns, delimiter: delim as char })
}

fn count_quotes(b: &[u8]) -> usize {
    memchr::memchr_iter(b'"', b).count()
}

/// Returns how many leading bytes of `buf` form complete blocks. The caller
/// carries the remainder over to the next read. With `last` set the whole
/// buffer is returned.
pub fn complete_prefix(buf: &[u8], kind: SplitKind, last: bool) -> usize {
    if last {
        return buf.len();
    }
    match kind {
        SplitKind::Whole => 0,
        SplitKind::PlainLines => memchr::memrchr(b'\n', buf).map_or(0, |i| i + 1),
        SplitKind::CsvLines => {
            let Some(nl) = memchr::memrchr(b'\n', buf) else { return 0 };
            let mut end = nl + 1;
            let mut q = count_quotes(&buf[..end]);
            while q % 2 == 1 {
                if end < 2 {
                    return 0;
                }
                match memchr::memrchr(b'\n', &buf[..end - 1]) {
                    None => return 0,
                    Some(p) => {
                        q -= count_quotes(&buf[p + 1..end]);
                        end = p + 1;
                    }
                }
            }
            end
        }
        SplitKind::Xml => {
            let mut depth: i32 = 0;
            let mut split = 0usize;
            let mut i = 0usize;
            while let Some(off) = memchr::memchr(b'<', &buf[i..]) {
                let lt = i + off;
                let Some(gt_off) = memchr::memchr(b'>', &buf[lt..]) else { break };
                let gt = lt + gt_off;
                let tag = &buf[lt + 1..gt];
                let name_end = tag
                    .iter()
                    .position(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>')
                    .unwrap_or(tag.len());
                if let Some(closing) = tag.strip_prefix(b"/") {
                    if closing == b"httpSample" || closing == b"sample" {
                        depth -= 1;
                        if depth <= 0 {
                            depth = 0;
                            split = gt + 1;
                        }
                    }
                } else {
                    let name = &tag[..name_end];
                    if name == b"httpSample" || name == b"sample" {
                        if tag.ends_with(b"/") {
                            if depth == 0 {
                                split = gt + 1;
                            }
                        } else {
                            depth += 1;
                        }
                    }
                }
                i = gt + 1;
            }
            split
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_every_supported_format() {
        let cases: Vec<(&[u8], FormatKind)> = vec![
            (b"<?xml version=\"1.0\"?><testResults>", FormatKind::JmeterXml),
            (b"timeStamp,elapsed,label,responseCode,success\n1,2,3,4,true\n", FormatKind::JmeterCsv),
            (b"{\"type\":\"Metric\",\"data\":{},\"metric\":\"vus\"}\n", FormatKind::K6Json),
            (b"metric_name,timestamp,metric_value,check\nhttp_reqs,1,1,\n", FormatKind::K6Csv),
            (b"timestamp,name,response_time,success\n1.5,/a,3,True\n", FormatKind::LocustRequests),
            (b"RUN\tsim\tsim\t1700000000000\t \t3.9\nUSER\ts\t1\tSTART\t1\n", FormatKind::GatlingLog),
            (b"time,endpoint,duration_ms,ok\n2023-11-14 22:13:20,/a,12,true\n", FormatKind::GenericCsv),
            (b"{\"schema\":\"perfsage.ingest/0\"}\n{\"t\":1,\"e\":2,\"l\":\"a\",\"s\":true}\n", FormatKind::PerfsageIngest),
            (
                b"Timestamp,User Count,Type,Name,Requests/s,Failures/s,50%,Total Request Count,Total Failure Count\n",
                FormatKind::LocustStatsHistory,
            ),
        ];
        for (head, want) in cases {
            let got = detect(head, None, None).unwrap().kind;
            assert_eq!(got, want, "{}", String::from_utf8_lossy(head));
        }
    }

    #[test]
    fn headerless_jmeter_default_layout() {
        let row = b"1700000000000,120,GET /a,200,OK,T 1-1,text,true,,512,64,3,5,http://h/a,80,0,10\n";
        let d = detect(row, None, None).unwrap();
        assert_eq!(d.kind, FormatKind::JmeterCsv);
        assert_eq!(d.header_len, 0);
    }

    #[test]
    fn header_len_skips_header_and_bom() {
        let d = detect(b"\xEF\xBB\xBFtimeStamp,elapsed,label\r\n1,2,3\r\n", None, None).unwrap();
        assert_eq!(d.header_len, 3 + "timeStamp,elapsed,label\r\n".len());
        assert_eq!(d.columns[0], "timeStamp");
    }

    #[test]
    fn unknown_csv_reports_columns_for_mapping() {
        match detect(b"foo,bar,baz\n1,2,3\n", None, None) {
            Err(DetectError::Unknown { columns, .. }) => assert_eq!(columns, ["foo", "bar", "baz"]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn explicit_mapping_makes_unknown_csv_importable() {
        let m = GenericMapping {
            timestamp: Some("foo".into()),
            elapsed: Some("bar".into()),
            label: Some("baz".into()),
            elapsed_unit: Some("s".into()),
            ..Default::default()
        };
        let d = detect(b"foo,bar,baz\n1700000000,2,x\n", None, Some(&m)).unwrap();
        match d.parser {
            Parser::Mapped(p) => assert_eq!(p.elapsed_scale, 1000.0),
            _ => panic!("wrong parser"),
        }
    }

    #[test]
    fn rejects_empty_and_binary() {
        assert!(matches!(detect(b"  \n", None, None), Err(DetectError::Empty)));
        assert!(matches!(detect(b"ab\0cd", None, None), Err(DetectError::Binary(2))));
    }

    #[test]
    fn csv_split_respects_quoted_newlines() {
        let buf = b"a,b\n1,\"x\ny\"\n2,\"un";
        let end = complete_prefix(buf, SplitKind::CsvLines, false);
        assert_eq!(&buf[..end], b"a,b\n1,\"x\ny\"\n");
        assert_eq!(complete_prefix(b"a,\"b\nc", SplitKind::CsvLines, false), 0);
        assert_eq!(complete_prefix(b"x", SplitKind::CsvLines, true), 1);
    }

    #[test]
    fn xml_split_keeps_nested_samples_together() {
        let buf = b"<testResults><httpSample t=\"1\"><httpSample t=\"2\"/></httpSample>\n<sample t=\"3\"/>\n<httpSample t=\"4\">\n<httpSa";
        let end = complete_prefix(buf, SplitKind::Xml, false);
        assert!(buf[..end].ends_with(b"<sample t=\"3\"/>"), "{}", String::from_utf8_lossy(&buf[..end]));
    }
}
