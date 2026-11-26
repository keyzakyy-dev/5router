//! Port of `open-sse/config/errorConfig.js`.

pub const TRANSIENT_COOLDOWN_MS: i64 = 30 * 1000;
pub const MAX_RATE_LIMIT_COOLDOWN_MS: i64 = 30 * 60 * 1000;
const COOLDOWN_LONG: i64 = 2 * 60 * 1000;
const COOLDOWN_SHORT: i64 = 5 * 1000;

/// `{ type, code }` per status code.
pub fn error_type(status: u16) -> Option<(&'static str, &'static str)> {
    Some(match status {
        400 => ("invalid_request_error", "bad_request"),
        401 => ("authentication_error", "invalid_api_key"),
        402 => ("billing_error", "payment_required"),
        403 => ("permission_error", "insufficient_quota"),
        404 => ("invalid_request_error", "model_not_found"),
        406 => ("invalid_request_error", "model_not_supported"),
        429 => ("rate_limit_error", "rate_limit_exceeded"),
        500 => ("server_error", "internal_server_error"),
        502 => ("server_error", "bad_gateway"),
        503 => ("server_error", "service_unavailable"),
        504 => ("server_error", "gateway_timeout"),
        _ => return None,
    })
}

pub fn default_error_message(status: u16) -> Option<&'static str> {
    Some(match status {
        400 => "Bad request",
        401 => "Invalid API key provided",
        402 => "Payment required",
        403 => "You exceeded your current quota",
        404 => "Model not found",
        406 => "Model not supported",
        429 => "Rate limit exceeded",
        500 => "Internal server error",
        502 => "Bad gateway - upstream provider error",
        503 => "Service temporarily unavailable",
        504 => "Gateway timeout",
        _ => return None,
    })
}

pub const BACKOFF_BASE_MS: i64 = 2000;
pub const BACKOFF_MAX_MS: i64 = 5 * 60 * 1000;
pub const BACKOFF_MAX_LEVEL: u32 = 15;

/// One entry of `ERROR_RULES`. `None` = the field is absent in the JS object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorRule {
    pub provider: Option<&'static str>,
    pub text: Option<&'static str>,
    pub status: Option<u16>,
    pub cooldown_ms: Option<i64>,
    pub backoff: bool,
    pub model_scoped: bool,
}

/// Rules in the JS order: text rules first (order is priority), then status rules.
pub const ERROR_RULES: &[ErrorRule] = &[
    ErrorRule {
        provider: Some("codex"),
        text: Some("model is not supported when using codex with a chatgpt account"),
        status: None,
        cooldown_ms: Some(MAX_RATE_LIMIT_COOLDOWN_MS),
        backoff: false,
        model_scoped: false,
    },
    ErrorRule {
        provider: Some("codebuddy-intl"),
        text: Some("request illegal"),
        status: None,
        cooldown_ms: None,
        backoff: true,
        model_scoped: false,
    },
    ErrorRule {
        provider: Some("codebuddy-intl"),
        text: Some("conversation id missing"),
        status: None,
        cooldown_ms: None,
        backoff: true,
        model_scoped: false,
    },
    ErrorRule {
        provider: Some("nvidia"),
        text: Some("degraded"),
        status: None,
        cooldown_ms: Some(15 * 60 * 1000),
        backoff: false,
        model_scoped: true,
    },
    rule_text("no credentials", COOLDOWN_LONG),
    rule_text("request not allowed", COOLDOWN_SHORT),
    rule_text("improperly formed request", COOLDOWN_LONG),
    rule_backoff("rate limit"),
    rule_backoff("too many requests"),
    rule_backoff("quota exceeded"),
    rule_backoff("insufficient credit"),
    rule_backoff("credit balance is too low"),
    rule_backoff("capacity"),
    rule_backoff("overloaded"),
    rule_status(401, COOLDOWN_LONG),
    rule_status(402, COOLDOWN_LONG),
    rule_status(403, COOLDOWN_LONG),
    rule_status(404, COOLDOWN_LONG),
    ErrorRule {
        provider: None,
        text: None,
        status: Some(429),
        cooldown_ms: None,
        backoff: true,
        model_scoped: false,
    },
];

const fn rule_text(text: &'static str, cooldown_ms: i64) -> ErrorRule {
    ErrorRule {
        provider: None,
        text: Some(text),
        status: None,
        cooldown_ms: Some(cooldown_ms),
        backoff: false,
        model_scoped: false,
    }
}

const fn rule_backoff(text: &'static str) -> ErrorRule {
    ErrorRule {
        provider: None,
        text: Some(text),
        status: None,
        cooldown_ms: None,
        backoff: true,
        model_scoped: false,
    }
}

const fn rule_status(status: u16, cooldown_ms: i64) -> ErrorRule {
    ErrorRule {
        provider: None,
        text: None,
        status: Some(status),
        cooldown_ms: Some(cooldown_ms),
        backoff: false,
        model_scoped: false,
    }
}

/// Result of `checkFallbackError` — field presence mirrors the JS return object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackDecision {
    pub should_fallback: bool,
    pub cooldown_ms: i64,
    pub new_backoff_level: Option<u32>,
    pub model_scoped: bool,
    pub request_scoped: bool,
}

/// `getQuotaCooldown`: base * 2^(level-1), clamped to max.
pub fn get_quota_cooldown(backoff_level: u32) -> i64 {
    let level = backoff_level.saturating_sub(1);
    let cooldown = BACKOFF_BASE_MS.saturating_mul(1i64.checked_shl(level).unwrap_or(i64::MAX));
    cooldown.min(BACKOFF_MAX_MS)
}

/// Port of `checkFallbackError` — one pass over `ERROR_RULES`, text and status
/// rules interleaved in declaration order, provider scoping applied first.
pub fn check_fallback_error(
    status: u16,
    error_text: Option<&str>,
    backoff_level: u32,
    provider: Option<&str>,
) -> FallbackDecision {
    let lower = error_text.map(|t| t.to_lowercase()).unwrap_or_default();

    for rule in ERROR_RULES {
        if let Some(want) = rule.provider {
            if Some(want) != provider {
                continue;
            }
        }
        let text_hit = rule
            .text
            .map(|t| !lower.is_empty() && lower.contains(t))
            .unwrap_or(false);
        if text_hit {
            if rule.backoff {
                let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                return FallbackDecision {
                    should_fallback: true,
                    cooldown_ms: get_quota_cooldown(new_level),
                    new_backoff_level: Some(new_level),
                    model_scoped: false,
                    request_scoped: false,
                };
            }
            return FallbackDecision {
                should_fallback: true,
                cooldown_ms: rule.cooldown_ms.unwrap_or(0),
                new_backoff_level: None,
                model_scoped: rule.model_scoped,
                request_scoped: false,
            };
        }
        if rule.status == Some(status) {
            if rule.backoff {
                let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                return FallbackDecision {
                    should_fallback: true,
                    cooldown_ms: get_quota_cooldown(new_level),
                    new_backoff_level: Some(new_level),
                    model_scoped: false,
                    request_scoped: false,
                };
            }
            return FallbackDecision {
                should_fallback: true,
                cooldown_ms: rule.cooldown_ms.unwrap_or(0),
                new_backoff_level: None,
                model_scoped: rule.model_scoped,
                request_scoped: false,
            };
        }
    }

    // Request-scoped client errors: the credential is healthy, this request is not.
    if (400..500).contains(&status) && !matches!(status, 401 | 402 | 403 | 429) {
        return FallbackDecision {
            should_fallback: false,
            cooldown_ms: 0,
            new_backoff_level: None,
            model_scoped: false,
            request_scoped: true,
        };
    }

    FallbackDecision {
        should_fallback: true,
        cooldown_ms: TRANSIENT_COOLDOWN_MS,
        new_backoff_level: None,
        model_scoped: false,
        request_scoped: false,
    }
}

/// `COOLDOWN_MS` backward-compat object.
pub struct CooldownMs;
impl CooldownMs {
    pub const UNAUTHORIZED: i64 = COOLDOWN_LONG;
    pub const PAYMENT_REQUIRED: i64 = COOLDOWN_LONG;
    pub const NOT_FOUND: i64 = COOLDOWN_LONG;
    pub const TRANSIENT: i64 = TRANSIENT_COOLDOWN_MS;
    pub const REQUEST_NOT_ALLOWED: i64 = COOLDOWN_SHORT;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(status: u16, text: Option<&str>, level: u32, provider: Option<&str>) -> FallbackDecision {
        check_fallback_error(status, text, level, provider)
    }

    #[test]
    fn status_table_matches_js() {
        assert_eq!(
            error_type(403),
            Some(("permission_error", "insufficient_quota"))
        );
        assert_eq!(error_type(418), None);
        assert_eq!(default_error_message(504), Some("Gateway timeout"));
        assert_eq!(default_error_message(418), None);
    }

    #[test]
    fn quota_cooldown_grows_then_clamps() {
        assert_eq!(get_quota_cooldown(0), BACKOFF_BASE_MS);
        assert_eq!(get_quota_cooldown(1), BACKOFF_BASE_MS);
        assert_eq!(get_quota_cooldown(2), 2 * BACKOFF_BASE_MS);
        assert_eq!(get_quota_cooldown(3), 4 * BACKOFF_BASE_MS);
        assert_eq!(get_quota_cooldown(99), BACKOFF_MAX_MS);
    }

    #[test]
    fn text_rules_win_over_status_rules() {
        // 429 whose body says "rate limit": the text rule (backoff) hits first.
        let r = d(429, Some("Rate Limit Exceeded"), 0, None);
        assert!(r.should_fallback);
        assert_eq!(r.new_backoff_level, Some(1));
        assert_eq!(r.cooldown_ms, BACKOFF_BASE_MS);
        // A 429 with no text match falls through to the status-429 rule (also backoff).
        let r2 = d(429, Some("nope"), 3, None);
        assert_eq!(r2.new_backoff_level, Some(4));
        assert_eq!(r2.cooldown_ms, 8 * BACKOFF_BASE_MS);
    }

    #[test]
    fn provider_scoped_rules_only_apply_to_that_provider() {
        let msg = "Model is not supported when using Codex with a ChatGPT account";
        assert_eq!(
            d(400, Some(msg), 0, Some("codex")).cooldown_ms,
            MAX_RATE_LIMIT_COOLDOWN_MS
        );
        // Same text from another provider: falls through; 400 is request-scoped.
        let other = d(400, Some(msg), 0, Some("openai"));
        assert!(!other.should_fallback);
        assert!(other.request_scoped);
    }

    #[test]
    fn nvidia_degraded_is_model_scoped() {
        let r = d(400, Some("cluster degraded"), 0, Some("nvidia"));
        assert!(r.should_fallback);
        assert!(r.model_scoped);
        assert_eq!(r.cooldown_ms, 15 * 60 * 1000);
    }

    #[test]
    fn unmatched_4xx_is_request_scoped_but_5xx_is_transient() {
        let r4 = d(400, Some("boom"), 0, None);
        assert!(!r4.should_fallback);
        assert!(r4.request_scoped);
        let r5 = d(500, Some("boom"), 0, None);
        assert!(r5.should_fallback);
        assert_eq!(r5.cooldown_ms, TRANSIENT_COOLDOWN_MS);
        assert!(!r5.request_scoped);
    }

    #[test]
    fn account_scoped_statuses_keep_their_rules() {
        for status in [401u16, 402, 403, 404] {
            let r = d(status, None, 0, None);
            assert!(r.should_fallback, "{status}");
            assert_eq!(r.cooldown_ms, COOLDOWN_LONG, "{status}");
            assert!(!r.request_scoped, "{status}");
        }
    }
}
