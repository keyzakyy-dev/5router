//! Pure parts of `src/lib/db/version.js` (ADR-014).
//!
//! Ported: `timestampSlug(date)` and the parse step of `getAppVersion()` —
//! `pkg.version || "0.0.0"`.
//!
//! **Not ported here:** `getAppVersion()` itself. It reads `<cwd>/package.json`
//! with `fs` and caches the first result in a module-level variable. Neither
//! belongs in a pure crate; the caller supplies the file text.
//!
//! # Version parsing is NOT semver
//!
//! The source is `pkg.version || "0.0.0"`. Nothing validates the shape or the
//! type, so:
//!
//! | `package.json` | JS result | type |
//! |---|---|---|
//! | `{"version":"1.0.0"}` | `"1.0.0"` | string |
//! | `{"version":"abc"}` | `"abc"` | string |
//! | `{"version":123}` | `123` | **number** |
//! | `{"version":["1"]}` | `["1"]` | **object** |
//! | `{"version":0}` / `false` / `""` / `null` / missing | `"0.0.0"` | string |
//! | invalid JSON, `null`, `[]`, `"hello"` at top level | `"0.0.0"` | string |
//!
//! # Two forms, because two consumers need different things
//!
//! `setMetaSync` and `backup.js` only need `String(value)`. `migrate.js:296`
//! needs the **type**:
//!
//! ```js
//! const oldVer = getMetaSync(adapter, "appVersion", null); // string, from SQLite
//! if (oldVer !== newVer) setMetaSync(adapter, "appVersion", newVer);
//! ```
//!
//! `oldVer` is always a string, so `"123" !== 123` is `true` and a numeric
//! `version` rewrites the row on every boot. Reproducing that needs the raw
//! value, not its string form. Hence `AppVersion { raw, display }` (ADR-014,
//! revised): `raw` is `pkg.version || "0.0.0"` **before** stringification, and
//! `display` is `String(raw)` — what the database and the folder name receive.
//!
//! An adapter comparing versions must therefore use `old_ver != version.raw`,
//! not `version.display`.

use js_number_core::js_string;
use serde_json::Value;

/// `timestampSlug(date)` — `YYYYMMDD-HHmmss` from the **local** clock fields.
///
/// The caller computes the local components (JS `date.getFullYear()` etc.); this
/// function converts nothing and knows no timezone. Out-of-range values are
/// formatted as given — the source does not validate either, and `padStart(2)`
/// simply leaves a wider number untouched, which is reproduced by letting the
/// formatter emit as many digits as the value has.
pub fn timestamp_slug(
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> String {
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// The parsed version: the raw value and its JS `String()` form.
///
/// `raw` is `pkg.version || "0.0.0"` — the value *before* stringification, so
/// `{"version":123}` keeps a number. `display` is `String(raw)`, which is what
/// `_meta.appVersion` and the backup folder name receive.
#[derive(Debug, PartialEq, Clone)]
pub struct AppVersion {
    pub raw: Value,
    pub display: String,
}

impl AppVersion {
    /// `String(value)` — what the database and the backup folder name store.
    pub fn as_str(&self) -> &str {
        &self.display
    }
}

/// The parse step of `getAppVersion()`: read `version` out of the package.json
/// text and apply `pkg.version || "0.0.0"`, keeping both the raw value and its
/// `String()` form.
///
/// Falls back to `"0.0.0"` when the text is not valid JSON, is not an object, or
/// has no truthy `version`.
pub fn parse_package_version(package_json: &str) -> AppVersion {
    let fallback = || AppVersion {
        raw: Value::String("0.0.0".to_string()),
        display: "0.0.0".to_string(),
    };

    let parsed: Value = match serde_json::from_str(package_json) {
        Ok(v) => v,
        Err(_) => return fallback(),
    };
    let Some(obj) = parsed.as_object() else {
        return fallback();
    };
    let Some(version) = obj.get("version") else {
        return fallback();
    };
    // `value || "0.0.0"`: falsy becomes the literal default.
    if is_js_falsy(version) {
        return fallback();
    }
    AppVersion {
        raw: version.clone(),
        display: js_string(version),
    }
}

/// JS falsy set: `false`, `0` (including `-0`), `""`, `null`, `undefined`, `NaN`.
/// JSON cannot carry `undefined` or `NaN`, so those cannot reach here.
fn is_js_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(_) | Value::Object(_) => false, // always truthy, even `[]` and `{}`
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_format_and_zero_padding() {
        assert_eq!(timestamp_slug(2026, 1, 2, 3, 4, 5), "20260102-030405");
        assert_eq!(timestamp_slug(2025, 12, 28, 14, 30, 45), "20251228-143045");
        assert_eq!(timestamp_slug(2026, 3, 29, 1, 30, 0), "20260329-013000");
    }

    #[test]
    fn slug_midnight_and_year_rollover() {
        assert_eq!(timestamp_slug(2026, 1, 1, 0, 0, 0), "20260101-000000");
        assert_eq!(timestamp_slug(2025, 12, 31, 23, 59, 59), "20251231-235959");
    }

    #[test]
    fn version_string_is_kept_verbatim() {
        assert_eq!(
            parse_package_version(r#"{"version":"1.0.0"}"#).as_str(),
            "1.0.0"
        );
        // Not semver-validated: any non-empty string passes through.
        assert_eq!(
            parse_package_version(r#"{"version":"abc"}"#).as_str(),
            "abc"
        );
        assert_eq!(parse_package_version(r#"{"version":"v1"}"#).as_str(), "v1");
    }

    #[test]
    fn missing_or_falsy_version_falls_back() {
        for input in [
            r#"{"version":""}"#,
            r#"{"version":null}"#,
            r#"{"version":0}"#,
            r#"{"version":false}"#,
            "{}",
        ] {
            assert_eq!(parse_package_version(input).as_str(), "0.0.0", "{input}");
        }
    }

    #[test]
    fn invalid_json_and_non_objects_fall_back() {
        for input in ["not json", "", "null", "\"hello\"", "[]", "123"] {
            assert_eq!(parse_package_version(input).as_str(), "0.0.0", "{input:?}");
        }
    }

    #[test]
    fn non_string_versions_are_stringified_like_js() {
        // `setMetaSync` does String(value); these are the JS String() results.
        assert_eq!(parse_package_version(r#"{"version":123}"#).as_str(), "123");
        assert_eq!(parse_package_version(r#"{"version":1.5}"#).as_str(), "1.5");
        assert_eq!(
            parse_package_version(r#"{"version":true}"#).as_str(),
            "true"
        );
        assert_eq!(parse_package_version(r#"{"version":["1"]}"#).as_str(), "1");
        assert_eq!(
            parse_package_version(r#"{"version":["a","b"]}"#).as_str(),
            "a,b"
        );
        assert_eq!(
            parse_package_version(r#"{"version":{"a":1}}"#).as_str(),
            "[object Object]"
        );
        assert_eq!(
            parse_package_version(r#"{"version":["a\u0000"]}"#).as_str(),
            "a\u{0}"
        );
    }

    #[test]
    fn raw_keeps_the_js_type() {
        // Vectors from `node -e` evaluating `pkg.version || "0.0.0"` on each case.
        let numeric = parse_package_version(r#"{"version":123}"#);
        assert_eq!(numeric.raw, serde_json::json!(123));
        assert_eq!(numeric.display, "123");

        let array = parse_package_version(r#"{"version":["1"]}"#);
        assert_eq!(array.raw, serde_json::json!(["1"]));
        assert_eq!(array.display, "1");

        let object = parse_package_version(r#"{"version":{"a":1}}"#);
        assert_eq!(object.raw, serde_json::json!({"a": 1}));
        assert_eq!(object.display, "[object Object]");

        // Falsy falls back in BOTH fields.
        for input in [
            r#"{"version":0}"#,
            r#"{"version":false}"#,
            r#"{"version":null}"#,
            "{}",
        ] {
            let v = parse_package_version(input);
            assert_eq!(v.raw, serde_json::json!("0.0.0"), "{input}");
            assert_eq!(v.display, "0.0.0", "{input}");
        }
    }

    #[test]
    fn strict_inequality_matches_js_when_old_ver_is_a_string() {
        // `migrate.js:296`: oldVer comes from SQLite TEXT, newVer keeps its type.
        // The JS results for each case were measured with `node -e`.
        let cases: &[(&str, bool)] = &[
            (r#"{"version":"1.0.0"}"#, false), // string === string
            (r#"{"version":"abc"}"#, false),
            (r#"{"version":123}"#, true),   // "123" !== 123
            (r#"{"version":1.5}"#, true),   // "1.5" !== 1.5
            (r#"{"version":true}"#, true),  // "true" !== true
            (r#"{"version":["1"]}"#, true), // "1" !== ["1"]
            (r#"{"version":{"a":1}}"#, true),
            (r#"{"version":0}"#, false), // falls back to the *string* "0.0.0"
            (r#"{"version":false}"#, false),
            ("{}", false),
        ];
        for (input, expected) in cases {
            let v = parse_package_version(input);
            // String != Value is what an adapter must do; emulate it here.
            let old_ver = v.display.clone();
            let differs = match &v.raw {
                serde_json::Value::String(s) => old_ver != *s,
                _ => true, // any non-string raw is never `===` to a string
            };
            assert_eq!(differs, *expected, "{input}");
        }
    }

    #[test]
    fn the_real_package_json_parses() {
        let text = include_str!("../../../../package.json");
        let v = parse_package_version(text);
        // The product version lives in package.json; pin it so a rebrand bump here
        // cannot silently outrun `server::config::DEFAULT_APP_VERSION`.
        assert_eq!(v.as_str(), "0.1.0");
    }
}
