//! `src/app/api/locale/route.js` + `src/i18n/config.js` (the parts the route
//! uses): `POST {locale}` → sets the `locale` cookie for one year.
//!
//! `normalizeLocale` is a chain of exact-match branches ending in
//! `DEFAULT_LOCALE`, so it reduces to "the locale if supported, else `en`" — with
//! `"zh"` folded into `"zh-CN"`. `isSupportedLocale` is a membership test on the
//! same list. Reproducing the list (not the if-chain) gives the same answers and
//! cannot drift from the data.

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Json;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::state::AppState;

/// `LOCALES`.
pub const LOCALES: &[&str] = &[
    "en", "vi", "zh-CN", "zh-TW", "ja", "pt-BR", "pt-PT", "ko", "es", "de", "fr", "he", "ar", "ru",
    "pl", "cs", "nl", "tr", "uk", "tl", "id", "km", "th", "hi", "bn", "ur", "ro", "sv", "it", "el",
    "hu", "fi", "da", "no", "fa",
];

/// `DEFAULT_LOCALE`.
pub const DEFAULT_LOCALE: &str = "en";

/// `LOCALE_COOKIE`.
pub const LOCALE_COOKIE: &str = "locale";

/// `isSupportedLocale`.
pub fn is_supported_locale(locale: &str) -> bool {
    LOCALES.contains(&locale)
}

/// `normalizeLocale`.
pub fn normalize_locale(locale: &str) -> String {
    if locale == "zh" {
        return "zh-CN".to_string();
    }
    if is_supported_locale(locale) {
        locale.to_string()
    } else {
        DEFAULT_LOCALE.to_string()
    }
}

async fn post_locale(State(_state): State<Arc<AppState>>, body: Option<Json<Value>>) -> Response {
    let parsed = body.map(|Json(v)| v);
    let locale = parsed
        .as_ref()
        .and_then(|v| v.get("locale"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if locale.is_empty() || !is_supported_locale(locale) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid locale" })),
        )
            .into_response();
    }

    let normalized = normalize_locale(locale);
    let mut res = Json(json!({ "success": true, "locale": normalized })).into_response();
    let cookie = format!(
        "{LOCALE_COOKIE}={normalized}; Path=/; Max-Age={}",
        60 * 60 * 24 * 365
    );
    res.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("cookie is ASCII"),
    );
    res
}

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/api/locale", post(post_locale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zh_folds_into_zh_cn() {
        assert_eq!(normalize_locale("zh"), "zh-CN");
        assert_eq!(normalize_locale("zh-CN"), "zh-CN");
    }

    #[test]
    fn unsupported_falls_back_to_en() {
        assert_eq!(normalize_locale("xx"), "en");
        assert_eq!(normalize_locale(""), "en");
    }

    #[test]
    fn supported_passes_through() {
        for l in LOCALES {
            assert_eq!(normalize_locale(l), *l);
        }
    }

    /// `isSupportedLocale("zh")` is false — the route rejects it, even though
    /// `normalizeLocale` would fold it. Both behaviours are the source's.
    #[test]
    fn zh_is_not_a_supported_locale() {
        assert!(!is_supported_locale("zh"));
    }
}
