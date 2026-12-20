//! Gatling `simulation.log` parser (tab separated `REQUEST` records).

use crate::model::{RowSink, SampleRef};
use crate::timeutil::parse_i64;

/// Parses a block of log lines. The REQUEST layout differs slightly between
/// Gatling releases (extra scenario / user / group columns), so the start/end
/// pair is located structurally: two epoch-ms integers followed by `OK`/`KO`.
pub fn parse_block<S: RowSink>(block: &[u8], sink: &mut S) {
    let mut fields: Vec<&[u8]> = Vec::with_capacity(12);
    for line in block.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.starts_with(b"REQUEST\t") {
            continue;
        }
        fields.clear();
        fields.extend(line.split(|&b| b == b'\t'));
        let Some(i) = (2..fields.len().saturating_sub(2)).find(|&i| {
            matches!(fields[i + 2], b"OK" | b"KO")
                && parse_i64(fields[i]).is_some_and(|v| v > 1_000_000_000_000)
                && parse_i64(fields[i + 1]).is_some_and(|v| v > 1_000_000_000_000)
        }) else {
            sink.reject("unrecognised Gatling REQUEST record", line);
            continue;
        };
        let (start, end) = (parse_i64(fields[i]).unwrap_or(0), parse_i64(fields[i + 1]).unwrap_or(0));
        if end < start {
            sink.reject(&format!("elapsed is negative: {}", end - start), line);
            continue;
        }
        let Ok(name) = std::str::from_utf8(fields[i - 1]) else {
            sink.reject("label is not valid UTF-8", line);
            continue;
        };
        let ok = fields[i + 2] == b"OK";
        let mut s = SampleRef::new(start, end - start, name);
        s.success = Some(ok);
        s.response_code = if ok { "OK" } else { "KO" };
        sink.sample(&s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Collect {
        rows: Vec<(i64, i64, String, Option<bool>)>,
        rejects: usize,
    }
    impl RowSink for Collect {
        fn sample(&mut self, s: &SampleRef<'_>) {
            self.rows.push((s.ts_ms, s.elapsed, s.label.into(), s.success));
        }
        fn reject(&mut self, _r: &str, _raw: &[u8]) {
            self.rejects += 1;
        }
    }

    #[test]
    fn parses_both_record_layouts() {
        let log = "RUN\tsim\tsim\t1700000000000\t \t3.9\n\
                   USER\tscn\t1\tSTART\t1700000000100\n\
                   REQUEST\t1\tHome\t1700000000200\t1700000000350\tOK\t \n\
                   REQUEST\tscn\t2\t\tGET /api\t1700000000300\t1700000000900\tKO\tj.n.ConnectException\n\
                   REQUEST\tbroken\n";
        let mut sink = Collect::default();
        parse_block(log.as_bytes(), &mut sink);
        assert_eq!(sink.rows[0], (1_700_000_000_200, 150, "Home".into(), Some(true)));
        assert_eq!(sink.rows[1], (1_700_000_000_300, 600, "GET /api".into(), Some(false)));
        assert_eq!(sink.rejects, 1);
    }
}
