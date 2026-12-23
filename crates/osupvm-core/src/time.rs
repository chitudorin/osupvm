use std::time::{SystemTime, UNIX_EPOCH};

/// Current UTC Unix timestamp in seconds.
pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Convert Unix days since 1970-01-01 to `(year, month, day)` using Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Convert `(year, month, day)` to Unix days since 1970-01-01 using Howard Hinnant's algorithm.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64; // [0, 399]
    let m_adj = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * m_adj + 2) / 5 + d as u64 - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe as i64 - 719_468
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Format a UTC Unix timestamp in seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z")
}

/// Format the current UTC time as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn now_rfc3339() -> String {
    format_rfc3339(unix_now_secs())
}

fn parse_digits(bytes: &[u8], start: usize, len: usize) -> Option<u32> {
    let slice = bytes.get(start..start + len)?;
    let mut val = 0u32;
    for &b in slice {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + (b - b'0') as u32;
    }
    Some(val)
}

/// Parse an RFC3339 timestamp string into UTC Unix seconds.
/// Supports `Z`/`z`, `+HH:MM`, `-HH:MM`, and optional fractional seconds (`.123456`).
pub fn parse_rfc3339_secs(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    if b.len() < 20 {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year = parse_digits(b, 0, 4)? as i64;
    let month = parse_digits(b, 5, 2)?;
    let day = parse_digits(b, 8, 2)?;
    let hour = parse_digits(b, 11, 2)?;
    let min = parse_digits(b, 14, 2)?;
    let sec = parse_digits(b, 17, 2)?;

    if !(1..=12).contains(&month) {
        return None;
    }
    let dim = days_in_month(year, month);
    if day < 1 || day > dim || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut pos = 19;
    // Skip optional fractional seconds
    if pos < b.len() && b[pos] == b'.' {
        pos += 1;
        let start = pos;
        while pos < b.len() && b[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }

    let offset_secs: i64 = if pos >= b.len() {
        return None;
    } else if b[pos] == b'Z' || b[pos] == b'z' {
        pos += 1;
        0
    } else if b[pos] == b'+' || b[pos] == b'-' {
        let sign = if b[pos] == b'+' { 1i64 } else { -1i64 };
        pos += 1;
        let oh = parse_digits(b, pos, 2)? as i64;
        pos += 2;
        if pos < b.len() && b[pos] == b':' {
            pos += 1;
        }
        let om = parse_digits(b, pos, 2)? as i64;
        pos += 2;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3_600 + om * 60)
    } else {
        return None;
    };

    if pos != b.len() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let local_secs = days * 86_400 + (hour as i64) * 3_600 + (min as i64) * 60 + (sec as i64);
    Some(local_secs - offset_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_leap_years_roundtrip() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(parse_rfc3339_secs("1970-01-01T00:00:00Z"), Some(0));

        // 2000 is a leap year (divisible by 400)
        let y2k_leap = parse_rfc3339_secs("2000-02-29T12:34:56Z").unwrap();
        assert_eq!(format_rfc3339(y2k_leap), "2000-02-29T12:34:56Z");

        // 2024 is a leap year
        let y2024_leap = parse_rfc3339_secs("2024-02-29T23:59:59Z").unwrap();
        assert_eq!(format_rfc3339(y2024_leap), "2024-02-29T23:59:59Z");
        assert_eq!(format_rfc3339(y2024_leap + 1), "2024-03-01T00:00:00Z");

        // 2100 is NOT a leap year
        assert_eq!(parse_rfc3339_secs("2100-02-29T00:00:00Z"), None);
        let y2100 = parse_rfc3339_secs("2100-02-28T23:59:59Z").unwrap();
        assert_eq!(format_rfc3339(y2100 + 1), "2100-03-01T00:00:00Z");
    }

    #[test]
    fn parses_offsets_and_fractions() {
        let base = parse_rfc3339_secs("2026-12-23T05:30:00Z").unwrap();
        assert_eq!(
            parse_rfc3339_secs("2026-12-23T05:30:00.123456789Z"),
            Some(base)
        );
        assert_eq!(
            parse_rfc3339_secs("2026-12-23T07:30:00+02:00"),
            Some(base)
        );
        assert_eq!(
            parse_rfc3339_secs("2026-12-22T21:30:00-08:00"),
            Some(base)
        );
        assert_eq!(
            parse_rfc3339_secs("2026-12-22T21:30:00.5-08:00"),
            Some(base)
        );
        assert_eq!(parse_rfc3339_secs("not-a-timestamp"), None);
        assert_eq!(parse_rfc3339_secs("2026-12-23T05:30:00"), None);
    }
}
