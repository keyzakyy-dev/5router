//! Port of `open-sse/services/usage/misc.js`'s two UTC-month helpers.
//!
//! | JS | Rust |
//! |---|---|
//! | `addUtcMonths(date, months)` | [`add_utc_months`] |
//! | `nextMonthlyResetFromSignup(createdAt, now)` | [`next_monthly_reset_from_signup`] |
//!
//! Both read only fields of the `Date` values they are handed; `now` is a
//! parameter here so the port never touches the system clock (the `now_ms`
//! injection pattern `openai_to_kiro` uses).
//!
//! # Fidelity
//!
//! - Everything is **UTC** (`getUTC*` / `Date.UTC`), so the host timezone never
//!   enters the result.
//! - `addUtcMonths` clamps the day to the target month's last day:
//!   `2026-01-31 + 1 month` is `2026-02-28`, not a rollover into March. The
//!   clamp uses the *target* year's leap rule, so `2024-01-31 + 1` is
//!   `2024-02-29`.
//! - `nextMonthlyResetFromSignup` walks from `max(0, elapsedMonths)` to
//!   `elapsedMonths + 1` and returns the first candidate strictly after `now`.
//!   A `createdAt` that `new Date` cannot parse is `null`.
//! - Time of day is carried over unchanged; only the calendar part moves.

/// A UTC instant, broken down. `millis` is the sub-second part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcParts {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub millis: i64,
}

impl UtcParts {
    /// Decompose an epoch-millis value the way `new Date(ms)` reads it.
    pub fn from_millis(ms: i64) -> Self {
        let days = ms.div_euclid(86_400_000);
        let rem = ms.rem_euclid(86_400_000);
        let (year, month, day) = js_date_core::civil_from_days(days);
        Self {
            year,
            month: i64::from(month),
            day: i64::from(day),
            hour: rem / 3_600_000,
            minute: (rem % 3_600_000) / 60_000,
            second: (rem % 60_000) / 1000,
            millis: rem % 1000,
        }
    }

    /// The epoch-millis value this instant denotes.
    pub fn to_millis(&self) -> i64 {
        js_date_core::civil_to_millis(
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        ) + self.millis
    }
}

/// Days in `month` of `year`, Gregorian leap rule.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

/// `addUtcMonths(date, months)` — returns the shifted instant.
///
/// The month itself is normalised through floor-division so a negative `months`
/// crosses years correctly, and the day is clamped to the target month's last
/// day rather than falling into the next month.
pub fn add_utc_months(parts: UtcParts, months: i64) -> UtcParts {
    let total = parts.month - 1 + months;
    let year = parts.year + total.div_euclid(12);
    let month = (total.rem_euclid(12) + 12).rem_euclid(12) + 1;
    let last_day = days_in_month(year, month);
    let day = parts.day.min(last_day);
    UtcParts {
        year,
        month,
        day,
        ..parts
    }
}

/// `nextMonthlyResetFromSignup(createdAt, now)`.
///
/// `created_at_ms` is `new Date(createdAt).getTime()`; `None` means the Date was
/// invalid (the source's `Number.isNaN(anchor.getTime())`), which returns
/// `null`. The result is the first anchor-plus-N-months strictly after `now`.
pub fn next_monthly_reset_from_signup(created_at_ms: Option<i64>, now_ms: i64) -> Option<UtcParts> {
    let anchor = UtcParts::from_millis(created_at_ms?);
    let now = UtcParts::from_millis(now_ms);

    let elapsed_months = (now.year - anchor.year) * 12 + (now.month - anchor.month);
    let start = elapsed_months.max(0);
    for i in start..=(elapsed_months + 1) {
        let candidate = add_utc_months(anchor, i);
        if candidate.to_millis() > now_ms {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(iso: &str) -> i64 {
        // Test helper: build millis from a fixed UTC date (no clock read).
        let (date, time) = match iso.split_once('T') {
            Some((d, t)) => (d, t.trim_end_matches('Z')),
            None => (iso, "00:00:00"),
        };
        let parts: Vec<i64> = date.split('-').map(|p| p.parse().unwrap()).collect();
        let hms: Vec<i64> = time.split(':').map(|p| p.parse().unwrap_or(0)).collect();
        js_date_core::civil_to_millis(
            parts[0],
            parts[1],
            parts[2],
            hms.first().copied().unwrap_or(0),
            hms.get(1).copied().unwrap_or(0),
            hms.get(2).copied().unwrap_or(0),
        )
    }

    fn iso(parts: UtcParts) -> String {
        js_date_core::iso_from_millis(parts.to_millis() as f64).unwrap()
    }

    // Every expected value below came from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.
    #[test]
    fn month_end_days_are_clamped_not_rolled_over() {
        let add = |start: &str, months: i64| {
            iso(add_utc_months(UtcParts::from_millis(ms(start)), months))
        };
        assert_eq!(add("2026-01-31T10:20:30Z", 1), "2026-02-28T10:20:30.000Z");
        assert_eq!(add("2026-01-31T10:20:30Z", 2), "2026-03-31T10:20:30.000Z");
        assert_eq!(add("2026-01-31T10:20:30Z", 3), "2026-04-30T10:20:30.000Z");
        assert_eq!(add("2026-03-31T00:00:00Z", -1), "2026-02-28T00:00:00.000Z");
        assert_eq!(add("2024-01-31T12:00:00Z", 1), "2024-02-29T12:00:00.000Z");
        assert_eq!(add("2026-08-31T00:00:00Z", 1), "2026-09-30T00:00:00.000Z");
        assert_eq!(add("2100-01-31T00:00:00Z", 1), "2100-02-28T00:00:00.000Z");
        assert_eq!(add("2028-02-29T00:00:00Z", 1), "2028-03-29T00:00:00.000Z");
    }

    #[test]
    fn months_cross_years_in_both_directions() {
        let add = |start: &str, months: i64| {
            iso(add_utc_months(UtcParts::from_millis(ms(start)), months))
        };
        assert_eq!(add("2026-01-15T00:00:00Z", 12), "2027-01-15T00:00:00.000Z");
        assert_eq!(add("2026-12-15T00:00:00Z", 1), "2027-01-15T00:00:00.000Z");
        assert_eq!(add("2026-01-15T00:00:00Z", -1), "2025-12-15T00:00:00.000Z");
        assert_eq!(add("2026-01-15T00:00:00Z", 0), "2026-01-15T00:00:00.000Z");
        assert_eq!(add("2026-01-15T00:00:00Z", 13), "2027-02-15T00:00:00.000Z");
        assert_eq!(add("2026-01-15T00:00:00Z", 120), "2036-01-15T00:00:00.000Z");
        assert_eq!(
            add("2026-01-15T00:00:00Z", -120),
            "2016-01-15T00:00:00.000Z"
        );
    }

    #[test]
    fn the_next_reset_is_the_first_anniversary_after_now() {
        let next = |created: Option<i64>, now: &str| {
            next_monthly_reset_from_signup(created, ms(now)).map(iso)
        };
        assert_eq!(
            next(Some(ms("2026-01-15T00:00:00Z")), "2026-01-20T00:00:00Z"),
            Some("2026-02-15T00:00:00.000Z".into())
        );
        // On the anniversary itself the following month wins (strict `>`).
        assert_eq!(
            next(Some(ms("2026-01-15T00:00:00Z")), "2026-01-15T00:00:00Z"),
            Some("2026-02-15T00:00:00.000Z".into())
        );
        assert_eq!(
            next(Some(ms("2026-01-31T00:00:00Z")), "2026-02-15T00:00:00Z"),
            Some("2026-02-28T00:00:00.000Z".into())
        );
        assert_eq!(
            next(Some(ms("2026-01-31T00:00:00Z")), "2026-03-15T00:00:00Z"),
            Some("2026-03-31T00:00:00.000Z".into())
        );
        assert_eq!(
            next(Some(ms("2026-01-15T00:00:00Z")), "2027-05-20T00:00:00Z"),
            Some("2027-06-15T00:00:00.000Z".into())
        );
        assert_eq!(
            next(Some(ms("2024-02-29T00:00:00Z")), "2024-03-01T00:00:00Z"),
            Some("2024-03-29T00:00:00.000Z".into())
        );
        // `now` before the signup date: `elapsedMonths` is negative, `start`
        // clamps to 0, and the loop's upper bound (`elapsedMonths + 1`) is then
        // below `start`, so the body never runs and the source returns null.
        assert_eq!(
            next(Some(ms("2026-01-15T00:00:00Z")), "2025-01-20T00:00:00Z"),
            None
        );
        // `new Date(null).getTime()` is 0 (not invalid): the anchor is 1970.
        assert_eq!(
            next(Some(0), "2026-01-20T00:00:00Z"),
            Some("2026-02-01T00:00:00.000Z".into())
        );
        // An invalid createdAt is null.
        assert_eq!(next(None, "2026-01-20T00:00:00Z"), None);
    }
}
