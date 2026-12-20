//! Timestamp and scalar normalisation rules shared by every parser.
//!
//! The rules mirror the Python reference implementation
//! (`perfsage/core/parsing/cleanup.py`): numeric values above 1e12 are epoch
//! milliseconds, smaller numerics are epoch seconds, and a handful of
//! datetime string layouts are interpreted as UTC. ISO-8601 with fractional
//! seconds and numeric offsets is accepted as a superset (needed for k6).

/// Parses an ASCII integer (optional sign) without allocating.
pub fn parse_i64(s: &[u8]) -> Option<i64> {
    if s.is_empty() {
        return None;
    }
    let (neg, digits) = match s[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || digits.len() > 18 {
        return None;
    }
    let mut v: i64 = 0;
    for &c in digits {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + i64::from(c - b'0');
    }
    Some(if neg { -v } else { v })
}

/// Parses a float string (used for k6 durations and generic CSV values).
pub fn parse_f64(s: &[u8]) -> Option<f64> {
    let t = std::str::from_utf8(s).ok()?.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Days since 1970-01-01 for a proleptic Gregorian civil date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`]: `(year, month, day)`.
pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Formats epoch milliseconds as `YYYY-MM-DDTHH:MM:SS.mmmZ`, appending to `out`.
pub fn push_iso_ms(out: &mut Vec<u8>, ms: i64) {
    fn put(out: &mut Vec<u8>, v: i64, width: usize) {
        let mut buf = itoa::Buffer::new();
        let s = buf.format(v);
        for _ in s.len()..width {
            out.push(b'0');
        }
        out.extend_from_slice(s.as_bytes());
    }
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    put(out, y, 4);
    out.push(b'-');
    put(out, m, 2);
    out.push(b'-');
    put(out, d, 2);
    out.push(b'T');
    put(out, tod / 3600, 2);
    out.push(b':');
    put(out, tod % 3600 / 60, 2);
    out.push(b':');
    put(out, tod % 60, 2);
    out.push(b'.');
    put(out, ms.rem_euclid(1000), 3);
    out.push(b'Z');
}

fn two(b: &[u8]) -> Option<i64> {
    if b.len() == 2 && b[0].is_ascii_digit() && b[1].is_ascii_digit() {
        Some(i64::from(b[0] - b'0') * 10 + i64::from(b[1] - b'0'))
    } else {
        None
    }
}

/// Parses `YYYY-MM-DD[T ]HH:MM:SS[.fff][Z|±HH[:MM]]` or `YYYY/MM/DD HH:MM:SS`
/// into epoch milliseconds. Strings without an offset are UTC.
pub fn parse_datetime_ms(s: &[u8]) -> Option<i64> {
    let s = trim_ascii(s);
    if s.len() < 19 {
        return None;
    }
    let sep1 = s[4];
    if !(sep1 == b'-' || sep1 == b'/') || s[7] != sep1 {
        return None;
    }
    if !(s[10] == b'T' || s[10] == b' ') || s[13] != b':' || s[16] != b':' {
        return None;
    }
    let year = parse_i64(&s[0..4])?;
    let month = two(&s[5..7])?;
    let day = two(&s[8..10])?;
    let hour = two(&s[11..13])?;
    let min = two(&s[14..16])?;
    let sec = two(&s[17..19])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut idx = 19;
    let mut millis: i64 = 0;
    if idx < s.len() && s[idx] == b'.' {
        idx += 1;
        let start = idx;
        let mut scale = 100;
        while idx < s.len() && s[idx].is_ascii_digit() {
            if idx - start < 3 {
                millis += i64::from(s[idx] - b'0') * scale;
                scale /= 10;
            }
            idx += 1;
        }
        if idx == start {
            return None;
        }
    }
    let mut offset_min: i64 = 0;
    if idx < s.len() {
        match s[idx] {
            b'Z' | b'z' => {
                if idx + 1 != s.len() {
                    return None;
                }
            }
            b'+' | b'-' => {
                let sign = if s[idx] == b'-' { -1 } else { 1 };
                let rest = &s[idx + 1..];
                let (h, m) = match rest.len() {
                    2 => (two(rest)?, 0),
                    4 => (two(&rest[0..2])?, two(&rest[2..4])?),
                    5 if rest[2] == b':' => (two(&rest[0..2])?, two(&rest[3..5])?),
                    _ => return None,
                };
                offset_min = sign * (h * 60 + m);
            }
            _ => return None,
        }
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - offset_min * 60;
    Some(secs * 1000 + millis)
}

fn trim_ascii(mut s: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = s {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = s {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

/// Why a timestamp could not be normalised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadTimestamp;

/// Normalises epoch ms / epoch s / datetime text to epoch milliseconds.
pub fn normalize_timestamp(raw: &[u8]) -> Result<i64, BadTimestamp> {
    let s = trim_ascii(raw);
    if let Some(v) = parse_i64(s) {
        return Ok(if v > 1_000_000_000_000 { v } else { v.saturating_mul(1000) });
    }
    if let Some(f) = parse_f64(s) {
        let v = f.trunc() as i64;
        return Ok(if v > 1_000_000_000_000 { v } else { v.saturating_mul(1000) });
    }
    parse_datetime_ms(s).ok_or(BadTimestamp)
}

/// `true/1/yes` → true, `false/0/no` → false (case-insensitive); otherwise `None`.
pub fn normalize_bool(raw: &[u8]) -> Option<bool> {
    let s = trim_ascii(raw);
    match s.len() {
        1 => match s[0] {
            b'1' => Some(true),
            b'0' => Some(false),
            _ => None,
        },
        2 if s.eq_ignore_ascii_case(b"no") => Some(false),
        3 if s.eq_ignore_ascii_case(b"yes") => Some(true),
        4 if s.eq_ignore_ascii_case(b"true") => Some(true),
        5 if s.eq_ignore_ascii_case(b"false") => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_ms_passthrough() {
        assert_eq!(normalize_timestamp(b"1700000000123"), Ok(1_700_000_000_123));
    }

    #[test]
    fn epoch_seconds_scaled() {
        assert_eq!(normalize_timestamp(b"1700000000"), Ok(1_700_000_000_000));
    }

    #[test]
    fn boundary_is_exclusive_at_1e12() {
        assert_eq!(normalize_timestamp(b"1000000000000"), Ok(1_000_000_000_000_000));
        assert_eq!(normalize_timestamp(b"1000000000001"), Ok(1_000_000_000_001));
    }

    #[test]
    fn float_seconds_truncate() {
        assert_eq!(normalize_timestamp(b"1700000000.9"), Ok(1_700_000_000_000));
    }

    #[test]
    fn datetime_layouts_are_utc() {
        let want = 1_700_000_000_000;
        for s in ["2023-11-14T22:13:20Z", "2023-11-14T22:13:20", "2023-11-14 22:13:20", "2023/11/14 22:13:20"]
        {
            assert_eq!(normalize_timestamp(s.as_bytes()), Ok(want), "{s}");
        }
    }

    #[test]
    fn iso_fraction_and_offset() {
        assert_eq!(parse_datetime_ms(b"2023-11-15T03:43:20.123456+05:30"), Some(1_700_000_000_123));
        assert_eq!(parse_datetime_ms(b"2023-11-14T17:13:20-05:00"), Some(1_700_000_000_000));
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(normalize_timestamp(b"yesterday"), Err(BadTimestamp));
        assert_eq!(normalize_timestamp(b""), Err(BadTimestamp));
        assert_eq!(parse_datetime_ms(b"2023-13-14 22:13:20"), None);
    }

    #[test]
    fn bools() {
        assert_eq!(normalize_bool(b"TRUE"), Some(true));
        assert_eq!(normalize_bool(b"yes"), Some(true));
        assert_eq!(normalize_bool(b"0"), Some(false));
        assert_eq!(normalize_bool(b"No"), Some(false));
        assert_eq!(normalize_bool(b"maybe"), None);
    }

    #[test]
    fn iso_formatting_round_trips() {
        let mut out = Vec::new();
        push_iso_ms(&mut out, 1_700_000_000_123);
        assert_eq!(out, b"2023-11-14T22:13:20.123Z");
        assert_eq!(parse_datetime_ms(&out), Some(1_700_000_000_123));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn ints() {
        assert_eq!(parse_i64(b"-42"), Some(-42));
        assert_eq!(parse_i64(b"4x"), None);
        assert_eq!(parse_i64(b""), None);
    }
}
