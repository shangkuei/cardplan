//! Source times: RFC 3339 timestamps normalized to the store's fixed form.

/// `text` as UTC ISO 8601 with exactly three fractional digits
/// (`2026-12-11T06:06:04.123Z`), the form every stored time takes. Accepts
/// RFC 3339 date-times with `T` (or `t`), zero to nine fractional digits and a
/// `Z` or `±HH:MM` offset; extra fractional digits are cut, not rounded, so a
/// time never moves past the second it names. `None` for anything else, and for
/// two RFC 3339 times the store cannot hold: a leap second (`23:59:60`), and a
/// time whose UTC year falls outside 0000 to 9999.
pub fn normalize(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let digits = |from: usize, len: usize| -> Option<i64> {
        let part = b.get(from..from + len)?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| part.iter().fold(0, |n, d| n * 10 + i64::from(d - b'0')))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(at(4, b'-')
        && at(7, b'-')
        && (at(10, b'T') || at(10, b't'))
        && at(13, b':')
        && at(16, b':'))
    {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    let (hour, minute, second) = (digits(11, 2)?, digits(14, 2)?, digits(17, 2)?);
    let mut i = 19;
    let mut millis = 0;
    if at(i, b'.') {
        let start = i + 1;
        let mut end = start;
        while b.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
        if end == start || end - start > 9 {
            return None;
        }
        for k in 0..3 {
            millis = millis * 10
                + b.get(start + k)
                    .filter(|_| start + k < end)
                    .map_or(0, |d| i64::from(d - b'0'));
        }
        i = end;
    }
    let offset = match b.get(i) {
        Some(b'Z' | b'z') if i + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if i + 6 == b.len() && at(i + 3, b':') => {
            let (h, m) = (digits(i + 1, 2)?, digits(i + 4, 2)?);
            if h > 23 || m > 59 {
                return None;
            }
            let minutes = h * 60 + m;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        // RFC 3339 allows a leap second; the store's clock never writes one.
        || second > 59
    {
        return None;
    }
    let local = days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    let utc = local - offset * 60;
    let (days, secs) = (utc.div_euclid(86_400), utc.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    if !(0..=9999).contains(&y) {
        return None;
    }
    Some(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs / 3_600,
        secs % 3_600 / 60,
        secs % 60
    ))
}

/// The seconds from 1970-01-01 UTC to the time `text`, which [`normalize`] accepts.
pub fn unix_seconds(text: &str) -> Option<i64> {
    let utc = normalize(text)?;
    let number = |at: std::ops::Range<usize>| utc.get(at)?.parse::<i64>().ok();
    let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
    Some(days * 86_400 + number(11..13)? * 3_600 + number(14..16)? * 60 + number(17..19)?)
}

/// Whether `text` is a day that exists, written `YYYY-MM-DD`.
pub fn is_date(text: &str) -> bool {
    text.len() == 10 && normalize(&format!("{text}T00:00:00Z")).is_some()
}

fn leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::{normalize, unix_seconds};

    #[test]
    fn a_time_counts_its_seconds_from_1970() {
        for (text, want) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("1969-12-31T23:59:59.999Z", Some(-1)),
            ("2001-09-09T01:46:40Z", Some(1_000_000_000)),
            ("2024-02-29T12:00:00.5Z", Some(1_709_208_000)),
            ("2024-02-29T14:00:00+02:00", Some(1_709_208_000)),
            ("2024-02-30T00:00:00Z", None),
            ("yesterday", None),
        ] {
            assert_eq!(unix_seconds(text), want, "{text}");
        }
    }

    #[test]
    fn fractions_become_exactly_three_digits() {
        for (text, want) in [
            ("2026-01-05T09:10:00Z", "2026-01-05T09:10:00.000Z"),
            ("2026-01-05T09:10:00.5Z", "2026-01-05T09:10:00.500Z"),
            ("2026-01-05T09:10:00.12Z", "2026-01-05T09:10:00.120Z"),
            ("2026-01-05T09:10:00.123Z", "2026-01-05T09:10:00.123Z"),
            // Extra digits are cut, never rounded up into the next millisecond.
            ("2026-01-05T09:10:00.123456Z", "2026-01-05T09:10:00.123Z"),
            ("2026-01-05T09:10:59.999999999Z", "2026-01-05T09:10:59.999Z"),
            ("2026-01-05t09:10:00z", "2026-01-05T09:10:00.000Z"),
            ("0000-01-01T00:00:00Z", "0000-01-01T00:00:00.000Z"),
            ("9999-12-31T23:59:59.999Z", "9999-12-31T23:59:59.999Z"),
            // Leap years: every fourth year, but not every hundredth unless every 400th.
            ("2000-02-29T00:00:00Z", "2000-02-29T00:00:00.000Z"),
            ("2024-02-29T00:00:00Z", "2024-02-29T00:00:00.000Z"),
        ] {
            assert_eq!(normalize(text).as_deref(), Some(want), "{text}");
        }
    }

    #[test]
    fn offsets_move_to_utc_across_days_months_and_years() {
        for (text, want) in [
            ("2026-01-05T08:00:00+08:00", "2026-01-05T00:00:00.000Z"),
            ("2026-01-01T07:30:00.25+08:00", "2025-12-31T23:30:00.250Z"),
            ("2024-02-28T20:00:00-05:00", "2024-02-29T01:00:00.000Z"),
            ("2026-03-01T00:00:00+00:00", "2026-03-01T00:00:00.000Z"),
            ("2026-03-01T00:00:00-00:00", "2026-03-01T00:00:00.000Z"),
            ("0000-01-01T01:00:00+01:00", "0000-01-01T00:00:00.000Z"),
            (
                "2026-01-05T09:10:00.123456+08:00",
                "2026-01-05T01:10:00.123Z",
            ),
        ] {
            assert_eq!(normalize(text).as_deref(), Some(want), "{text}");
        }
    }

    #[test]
    fn anything_else_is_refused() {
        for text in [
            "",
            "2026-01-05",
            "2026-01-05 09:10:00Z",
            "2026-01-05T09:10:00",
            "2026-01-05T09:10Z",
            "2026-01-05T09:10:00.Z",
            "2026-01-05T09:10:00.1234567890Z",
            "2026-13-05T09:10:00Z",
            "2026-02-29T09:10:00Z",
            "2026-04-31T09:10:00Z",
            "2026-01-05T24:00:00Z",
            "2026-01-05T09:60:00Z",
            "2026-12-31T23:59:60Z",
            "2026-01-05T09:10:00+0800",
            "2026-01-05T09:10:00+24:00",
            "2026-01-05T09:10:00+08:60",
            "2100-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            // Valid RFC 3339 whose UTC year leaves 0000 to 9999.
            "0000-01-01T00:30:00+01:00",
            "9999-12-31T23:59:59-00:01",
            "2026-01-05T09:10:00Z ",
            "２０２６-01-05T09:10:00Z",
            "1776-07-04T12:00:00 GMT",
        ] {
            assert_eq!(normalize(text), None, "{text:?}");
        }
    }
}
