//! Calendar arithmetic shared by the pure ports of JS date code.
//!
//! Every `toISOString()`-shaped helper in this workspace needs the same two
//! conversions, and before this crate there were four private copies
//! (`usage-models-core`, `grok-quota-frame-core`, `translator-openai-core`'s
//! `format_ms_timestamp`, `error-core`'s `days_from_civil`). This crate is the
//! one place the proleptic Gregorian calendar lives.
//!
//! | function | JS |
//! |---|---|
//! | [`civil_from_days`] | Howard Hinnant's algorithm used by `Date` |
//! | [`days_from_civil`] | its inverse |
//! | [`iso_from_millis`] | `new Date(ms).toISOString()`, `None` when invalid |
//! | [`iso_from_days`] | the same for UTC midnight of a day count |
//! | [`civil_to_millis`] | a broken-down UTC time as epoch millis |
//!
//! No clock is read here: callers pass the millis they already hold (the
//! `now_ms` injection the workspace uses for every time-dependent port).

/// The ECMAScript time value limit: `±8.64e15` ms.
pub const MAX_TIME_MILLIS: f64 = 8.64e15;

/// Howard Hinnant's `civil_from_days`, for the proleptic Gregorian calendar.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// `days_from_civil` (the inverse) — a day count since 1970-01-01.
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// A broken-down UTC time as epoch millis (no validation — callers check).
pub fn civil_to_millis(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
) -> i64 {
    days_from_civil(year, month, day) * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1000
}

/// `Number.isNaN(new Date(ms).getTime())` — true when the time value is invalid.
pub fn is_invalid_time(millis: f64) -> bool {
    !millis.is_finite() || millis.abs() > MAX_TIME_MILLIS
}

/// `new Date(millis).toISOString()`, or `None` when the Date is invalid.
pub fn iso_from_millis(millis: f64) -> Option<String> {
    if is_invalid_time(millis) {
        return None;
    }
    iso_from_millis_unchecked(millis.trunc() as i64)
}

/// The same for UTC midnight of a day count.
pub fn iso_from_days(days: i64) -> Option<String> {
    iso_from_millis_unchecked(days * 86_400_000)
}

/// Format a millis value already known to be in range.
pub fn iso_from_millis_unchecked(ms: i64) -> Option<String> {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    Some(format_iso(
        year,
        month as i64,
        day as i64,
        rem / 3_600_000,
        (rem % 3_600_000) / 60_000,
        (rem % 60_000) / 1000,
        rem % 1000,
    ))
}

/// `toISOString` text for a broken-down UTC time.
pub fn format_iso(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
) -> String {
    // JS writes years outside 0000..9999 with an explicit sign and six digits.
    let year_text = if (0..=9999).contains(&year) {
        format!("{year:04}")
    } else {
        format!("{}{:06}", if year < 0 { '-' } else { '+' }, year.abs())
    };
    format!("{year_text}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_round_trips() {
        for days in [-1_000_000i64, -1, 0, 1, 19_000, 100_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m as i64, d as i64), days, "{days}");
        }
    }

    /// `days_from_civil` must agree with `civil_from_days` over a wide span and
    /// with the manual floor-division form `error-core` used before ADR-102
    /// (`(y - 399) / 400` for negatives is truncating division, which equals
    /// `div_euclid` for the divisor 400).
    #[test]
    fn days_from_civil_agrees_with_the_former_manual_form() {
        fn former(y: i64, m: i64, d: i64) -> i64 {
            let y = if m <= 2 { y - 1 } else { y };
            let era = if y >= 0 { y } else { y - 399 } / 400;
            let yoe = y - era * 400;
            let mp = (m + 9) % 12;
            let doy = (153 * mp + 2) / 5 + d - 1;
            let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
            era * 146097 + doe - 719468
        }
        for year in [
            -1999i64, -401, -400, -399, -1, 0, 1, 1969, 1970, 2024, 2100, 9999,
        ] {
            for month in 1..=12i64 {
                for day in [1i64, 15, 28] {
                    assert_eq!(
                        days_from_civil(year, month, day),
                        former(year, month, day),
                        "{year}-{month}-{day}"
                    );
                }
            }
        }
    }

    #[test]
    fn iso_matches_node() {
        // Values measured from Node: `new Date(ms).toISOString()`.
        assert_eq!(iso_from_millis(0.0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_from_millis(-1.0).unwrap(), "1969-12-31T23:59:59.999Z");
        assert_eq!(
            iso_from_millis(1_700_000_000_000.0).unwrap(),
            "2023-11-14T22:13:20.000Z"
        );
        assert_eq!(
            iso_from_millis(MAX_TIME_MILLIS).unwrap(),
            "+275760-09-13T00:00:00.000Z"
        );
        assert_eq!(iso_from_millis(MAX_TIME_MILLIS + 1.0), None);
        assert_eq!(iso_from_millis(f64::NAN), None);
        assert_eq!(iso_from_days(0).unwrap(), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_from_days(has_leap(2024)).unwrap(),
            "2024-02-29T00:00:00.000Z"
        );
    }

    fn has_leap(year: i64) -> i64 {
        days_from_civil(year, 2, 29)
    }
}
