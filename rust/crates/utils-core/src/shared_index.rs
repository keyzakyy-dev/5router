//! Port of the pure helpers in `src/shared/utils/index.js` (ADR-045).
//!
//! Ported: `getErrorCode`, `getRelativeTime`.
//! **Not ported:** `generateId` — it is `uuid.v4()` verbatim; a Rust caller uses
//! its own UUID source and there is no behaviour to match beyond randomness.

/// `getErrorCode(lastError)` — the first 4xx/5xx in the message, else `"ERR"`.
///
/// `/\b([45]\d{2})\b/`: a word boundary on both sides, so `x401y` does not
/// match (`x` is a word char) but ` 503` at the end does.
pub fn get_error_code(last_error: Option<&str>) -> Option<String> {
    // `if (!lastError) return null` — the empty string is falsy too.
    let last_error = last_error.filter(|s| !s.is_empty())?;

    let bytes = last_error.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';

    for i in 0..bytes.len().saturating_sub(2) {
        let (a, b, c) = (bytes[i], bytes[i + 1], bytes[i + 2]);
        if !(a == b'4' || a == b'5') || !b.is_ascii_digit() || !c.is_ascii_digit() {
            continue;
        }
        let before_ok = i == 0 || !is_word(bytes[i - 1]);
        let after_ok = i + 3 == bytes.len() || !is_word(bytes[i + 3]);
        if before_ok && after_ok {
            return Some(last_error[i..i + 3].to_string());
        }
    }
    Some("ERR".to_string())
}

/// `getRelativeTime(isoDate)` with the clock and the parsed date injected.
///
/// Two inputs are needed because JS has two separate failure modes:
///
/// * `iso_date` is the raw argument. Falsy (`undefined`/`null`/`""`) returns
///   `""` **before** any date parsing — `None` covers all three, since the
///   source's `if (!isoDate)` treats them identically.
/// * `parsed_ms` is `new Date(iso_date).getTime()`. `None` is the JS `NaN`
///   (a malformed but non-empty string), which the source formats as
///   `"NaNd ago"` — the observable behaviour, kept as-is.
pub fn get_relative_time(now_ms: i64, iso_date: Option<&str>, parsed_ms: Option<i64>) -> String {
    match iso_date {
        Some(s) if !s.is_empty() => {}
        _ => return String::new(),
    }
    let Some(parsed) = parsed_ms else {
        return "NaNd ago".to_string();
    };
    let mins = ((now_ms - parsed) as f64 / 60000.0).floor();
    if mins < 1.0 {
        return "just now".to_string();
    }
    if mins < 60.0 {
        return format!("{}m ago", fmt_number(mins));
    }
    let hours = (mins / 60.0).floor();
    if hours < 24.0 {
        return format!("{}h ago", fmt_number(hours));
    }
    format!("{}d ago", fmt_number((hours / 24.0).floor()))
}

/// Template-literal stringification of a JS number: integral values drop the
/// `.0`, `NaN` and infinities print their names.
fn fmt_number(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == x.trunc() && x.abs() < 1e21 {
        return format!("{}", x as i128);
    }
    format!("{x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live module:
    //   node -e '<the two helpers>' (see ADR-008 rule 3)
    #[test]
    fn error_code_finds_the_first_match() {
        assert_eq!(get_error_code(Some("HTTP 429")).as_deref(), Some("429"));
        assert_eq!(
            get_error_code(Some("1500 503")).as_deref(),
            Some("503"),
            "1500 is not a boundary match; 503 is"
        );
    }

    #[test]
    fn error_code_returns_err_when_nothing_matches() {
        assert_eq!(get_error_code(Some("no code")).as_deref(), Some("ERR"));
        assert_eq!(get_error_code(Some("x401y")).as_deref(), Some("ERR"));
    }

    #[test]
    fn falsy_input_is_null() {
        assert_eq!(get_error_code(None), None);
        assert_eq!(get_error_code(Some("")), None);
    }

    #[test]
    fn word_boundaries_require_a_non_word_neighbour() {
        assert_eq!(get_error_code(Some("x 401 y")).as_deref(), Some("401"));
        assert_eq!(get_error_code(Some("(503)")).as_deref(), Some("503"));
        assert_eq!(get_error_code(Some("401abc")).as_deref(), Some("ERR"));
        assert_eq!(get_error_code(Some("abc401")).as_deref(), Some("ERR"));
        assert_eq!(
            get_error_code(Some("a_401")).as_deref(),
            Some("ERR"),
            "underscore is a word char"
        );
    }

    #[test]
    fn relative_time_buckets() {
        let now = 1_700_000_000_000i64;
        let ago = |ms: i64| get_relative_time(now, Some("2023-11-14T22:13:20Z"), Some(now - ms));
        assert_eq!(ago(0), "just now");
        assert_eq!(ago(59_999), "just now");
        assert_eq!(ago(60_000), "1m ago");
        assert_eq!(ago(59 * 60_000), "59m ago");
        assert_eq!(ago(60 * 60_000), "1h ago");
        assert_eq!(ago(23 * 3_600_000), "23h ago");
        assert_eq!(ago(24 * 3_600_000), "1d ago");
        assert_eq!(ago(30 * 86_400_000), "30d ago");
    }

    #[test]
    fn relative_time_matches_the_nan_branch() {
        // `new Date("bogus").getTime()` is NaN → "NaNd ago" in the source.
        assert_eq!(
            get_relative_time(1_700_000_000_000, Some("bogus"), None),
            "NaNd ago"
        );
    }

    #[test]
    fn falsy_iso_dates_return_the_empty_string() {
        for iso in [None, Some("")] {
            assert_eq!(get_relative_time(1_700_000_000_000, iso, Some(0)), "");
        }
    }

    #[test]
    fn a_future_date_is_just_now() {
        // Negative diff → mins < 1 → "just now"; the source does not clamp.
        assert_eq!(get_relative_time(1000, Some("x"), Some(5000)), "just now");
    }
}
