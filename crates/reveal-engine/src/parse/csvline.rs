//! Allocation-free, quote-aware CSV record scanning.

use std::borrow::Cow;

/// Iterates complete CSV records in `block`, honouring quoted newlines.
pub struct Records<'a> {
    block: &'a [u8],
    pos: usize,
}

impl<'a> Records<'a> {
    pub fn new(block: &'a [u8]) -> Self {
        Records { block, pos: 0 }
    }
}

impl<'a> Iterator for Records<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            if self.pos >= self.block.len() {
                return None;
            }
            let start = self.pos;
            let mut search = start;
            let end = loop {
                let rest = &self.block[search..];
                match memchr::memchr(b'\n', rest) {
                    Some(i) => {
                        let nl = search + i;
                        let line = &self.block[start..nl];
                        if memchr::memchr_iter(b'"', line).count().is_multiple_of(2) {
                            break nl;
                        }
                        search = nl + 1;
                        if search >= self.block.len() {
                            break self.block.len();
                        }
                    }
                    None => break self.block.len(),
                }
            };
            self.pos = end + 1;
            let mut rec = &self.block[start..end.min(self.block.len())];
            if let [head @ .., b'\r'] = rec {
                rec = head;
            }
            if rec.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            return Some(rec);
        }
    }
}

/// Splits one record into fields. Quoted fields are returned without their
/// surrounding quotes; doubled quotes inside them are left as-is (use
/// [`unquote`] when the clean text matters).
pub fn split_record<'a>(rec: &'a [u8], delim: u8, out: &mut Vec<&'a [u8]>) {
    out.clear();
    let mut i = 0;
    let n = rec.len();
    loop {
        if i < n && rec[i] == b'"' {
            // Quoted field: find the closing quote (a doubled quote is an escape).
            let mut j = i + 1;
            loop {
                match memchr::memchr(b'"', &rec[j..]) {
                    Some(k) => {
                        let q = j + k;
                        if q + 1 < n && rec[q + 1] == b'"' {
                            j = q + 2;
                            continue;
                        }
                        out.push(&rec[i + 1..q]);
                        // Skip to the delimiter after the closing quote.
                        match memchr::memchr(delim, &rec[q + 1..]) {
                            Some(d) => {
                                i = q + 1 + d + 1;
                                break;
                            }
                            None => return,
                        }
                    }
                    None => {
                        out.push(&rec[i + 1..]);
                        return;
                    }
                }
            }
        } else {
            match memchr::memchr(delim, &rec[i..]) {
                Some(d) => {
                    out.push(&rec[i..i + d]);
                    i += d + 1;
                }
                None => {
                    out.push(&rec[i..]);
                    return;
                }
            }
        }
        if i > n {
            return;
        }
        if i == n {
            out.push(&rec[n..n]);
            return;
        }
    }
}

/// Collapses doubled quotes (`""` → `"`) in a quoted field.
pub fn unquote(field: &[u8]) -> Cow<'_, [u8]> {
    if memchr::memmem::find(field, b"\"\"").is_none() {
        return Cow::Borrowed(field);
    }
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        out.push(field[i]);
        if field[i] == b'"' && i + 1 < field.len() && field[i + 1] == b'"' {
            i += 1;
        }
        i += 1;
    }
    Cow::Owned(out)
}

/// Picks the most plausible delimiter from the first lines of a CSV file.
pub fn sniff_delimiter(head: &[u8]) -> u8 {
    let mut best = (b',', 0usize);
    for &d in b",\t;" {
        let mut consistent: Option<usize> = None;
        let mut ok = true;
        let mut total = 0;
        for rec in Records::new(head).take(10) {
            let mut f = Vec::new();
            split_record(rec, d, &mut f);
            let n = f.len();
            total += n;
            match consistent {
                None => consistent = Some(n),
                Some(c) if c != n => ok = false,
                _ => {}
            }
        }
        let first = consistent.unwrap_or(1);
        if first > 1 {
            // Prefer consistent column counts, then the widest split.
            let score = if ok { first * 1000 + total } else { first };
            if score > best.1 {
                best = (d, score);
            }
        }
    }
    best.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(rec: &str, d: u8) -> Vec<String> {
        let mut out = Vec::new();
        split_record(rec.as_bytes(), d, &mut out);
        out.iter().map(|f| String::from_utf8_lossy(f).into_owned()).collect()
    }

    #[test]
    fn plain_and_empty_fields() {
        assert_eq!(fields("a,b,,d", b','), ["a", "b", "", "d"]);
        assert_eq!(fields("a,b,", b','), ["a", "b", ""]);
        assert_eq!(fields("", b','), [""]);
    }

    #[test]
    fn quoted_fields_with_delimiters_and_escapes() {
        assert_eq!(fields(r#"1,"a,b",3"#, b','), ["1", "a,b", "3"]);
        assert_eq!(fields(r#""x ""y"" z",2"#, b','), [r#"x ""y"" z"#, "2"]);
        assert_eq!(unquote(br#"x ""y"" z"#).as_ref(), br#"x "y" z"#);
        assert_eq!(fields(r#"a,"b""#, b','), ["a", "b"]);
    }

    #[test]
    fn records_handle_quoted_newlines_and_crlf() {
        let data = b"a,b\r\n1,\"two\nlines\"\r\n\r\n3,4\n";
        let recs: Vec<&[u8]> = Records::new(data).collect();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[1], b"1,\"two\nlines\"");
        assert_eq!(recs[2], b"3,4");
    }

    #[test]
    fn sniff_picks_tabs_and_semicolons() {
        assert_eq!(sniff_delimiter(b"a\tb\tc\n1\t2\t3\n"), b'\t');
        assert_eq!(sniff_delimiter(b"a;b;c\n1;2;3\n"), b';');
        assert_eq!(sniff_delimiter(b"a,b,c\n1,2,3\n"), b',');
        assert_eq!(sniff_delimiter(b"x\n1\n"), b',');
    }
}
