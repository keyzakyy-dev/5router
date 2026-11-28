//! `open-sse/services/usage/minimax.js` + `open-sse/services/minimaxCodeUsage.js`.
//!
//! Two different lanes share the provider family:
//!
//! * `minimax` / `minimax-cn` — `model_remains` request-count windows with a
//!   two-URL fallback chain (`usage.urls`).
//! * `minimax-code` / `minimax-code-global` — the mcode account API: a signed
//!   `yy`/`x-signature` pair over identity + membership, then the plain-Bearer
//!   `coding_plan/remains` window list.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::state::AppState;

use super::{credential, fetch, js_number, js_string, js_truthy, psd, RequestSpec};

/// `health` regex of `minimax.js`: `/token plan|coding plan|invalid api key|
/// invalid key|unauthorized|inactive/i`.
const AUTH_LIKE: &[&str] = &[
    "token plan",
    "coding plan",
    "invalid api key",
    "invalid key",
    "unauthorized",
    "inactive",
];

/// `getMiniMaxUsage(apiKey, provider, proxyOptions)`.
pub async fn get_minimax_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return json!({ "message": "MiniMax API key invalid or inactive. Use an active Token/Coding Plan key." });
    };
    let urls: Vec<String> = super::usage_block(provider)
        .get("urls")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if urls.is_empty() {
        return json!({ "message": "MiniMax connected. Usage endpoint is not configured." });
    }

    let mut last_error: Option<String> = None;
    for (index, url) in urls.iter().enumerate() {
        let can_fallback = index + 1 < urls.len();
        let Some(fetched) = fetch(
            state,
            proxy,
            RequestSpec::get(url)
                .bearer(api_key)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json"),
        )
        .await
        else {
            last_error = Some("network error".to_string());
            if !can_fallback {
                break;
            }
            continue;
        };

        let payload = fetched.body.clone().unwrap_or_else(|| json!({}));
        let base_resp = payload
            .get("base_resp")
            .or_else(|| payload.get("baseResp"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let api_status_code = js_number(
            base_resp
                .get("status_code")
                .or_else(|| base_resp.get("statusCode")),
        );
        let api_status_message = js_string(
            base_resp
                .get("status_msg")
                .or_else(|| base_resp.get("statusMsg"))
                .unwrap_or(&Value::Null),
        );
        let combined = format!("{api_status_message} {}", fetched.text).to_lowercase();
        let auth_like = AUTH_LIKE.iter().any(|needle| combined.contains(needle));

        if fetched.status == 401 || fetched.status == 403 || api_status_code == 1004.0 || auth_like
        {
            return json!({ "message": "MiniMax API key invalid or inactive. Use an active Token/Coding Plan key." });
        }

        if !fetched.ok {
            last_error = Some(format!("MiniMax usage endpoint error ({})", fetched.status));
            if (fetched.status == 404 || fetched.status == 405 || fetched.status >= 500)
                && can_fallback
            {
                continue;
            }
            return json!({
                "message": format!(
                    "MiniMax connected. {}",
                    last_error.as_deref().unwrap_or_default()
                ),
            });
        }

        if api_status_code != 0.0 {
            let message = if api_status_message.trim().is_empty() {
                "Upstream quota API error"
            } else {
                api_status_message.trim()
            };
            return json!({ "message": format!("MiniMax connected. {message}") });
        }

        let models = payload
            .get("model_remains")
            .or_else(|| payload.get("modelRemains"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let quota_models: Vec<Value> = models
            .into_iter()
            .filter(|model| usage_report_core::minimax_quota::has_quota(Some(model)))
            .collect();
        if quota_models.is_empty() {
            return json!({ "message": "MiniMax connected. No quota data was returned." });
        }

        let count_means_remaining = url.contains("/coding_plan/remains");
        let Some(quotas) = usage_report_core::minimax_quota::model_quotas(
            &quota_models,
            super::now_ms_i64(),
            count_means_remaining,
        ) else {
            return json!({ "message": "MiniMax connected. Unable to extract quota usage." });
        };
        return json!({ "quotas": Value::Object(quotas) });
    }

    json!({
        "message": match last_error {
            Some(error) => format!("MiniMax connected. Unable to fetch usage: {error}"),
            None => "MiniMax connected. Unable to fetch usage.".to_string(),
        },
    })
}

// ---------------------------------------------------------------------------
// minimax-code (mcode)
// ---------------------------------------------------------------------------

/// `SITES` in `minimaxCodeUsage.js`.
struct Site {
    agent: &'static str,
    platform: &'static str,
    lang: &'static str,
}

fn site_for(provider: &str) -> Option<Site> {
    match provider {
        "minimax-code" => Some(Site {
            agent: "https://agent.minimaxi.com",
            platform: "https://www.minimaxi.com",
            lang: "zh",
        }),
        "minimax-code-global" => Some(Site {
            agent: "https://agent.minimax.io",
            platform: "https://platform.minimax.io",
            lang: "en",
        }),
        _ => None,
    }
}

/// `SIGN_SECRET` — the vendor's own signing salt, not a credential of ours.
const SIGN_SECRET: &str = "I*7Cf%WZ#S&%1RlZJ&C2";

/// A failed account call. `Refused` is the source's `AccountRefused`, which the
/// route maps to an auth-expired message so it force-refreshes and retries;
/// `Failed` is every other error, reported verbatim.
#[derive(Debug)]
enum AccountError {
    Refused(String),
    Failed(String),
}

/// `signedAccountRequest(site, path, opts)`.
fn signed_account_request(
    site: &Site,
    path: &str,
    access: &str,
    user_id: Option<&str>,
    body: Option<&Value>,
    now: i64,
    tz_offset_sec: i64,
) -> (String, String, Vec<(String, String)>) {
    let query = [
        ("device_platform", "mcode".to_string()),
        ("biz_id", "3".to_string()),
        ("app_id", "3001".to_string()),
        ("version_code", "22201".to_string()),
        ("unix", now.to_string()),
        ("timezone_offset", tz_offset_sec.to_string()),
        ("sys_language", site.lang.to_string()),
        ("lang", site.lang.to_string()),
        ("device_id", "0".to_string()),
        ("os_name", os_platform().to_string()),
        ("browser_name", "mcode".to_string()),
        (
            "user_id",
            user_id
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| "0".to_string()),
        ),
        ("client", "mcode".to_string()),
    ];
    let encoded: String = query
        .iter()
        .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let url = format!("{}{}?{}", site.agent, path, encoded);
    let at = format!("{path}?{encoded}");
    let ts = now / 1000;
    let json_body = body.map(|b| serde_json::to_string(b).unwrap_or_default());
    let at_encoded = encode_uri_component(&at);
    let now_hash = md5_hex(&now.to_string());

    let yy = match &json_body {
        Some(text) => md5_hex(&format!("{at_encoded}_{text}{now_hash}ooui")),
        None => md5_hex(&format!("{at_encoded}_{{}}{now_hash}ooui")),
    };
    let signature = match &json_body {
        Some(text) => md5_hex(&format!("{ts}{SIGN_SECRET}{text}")),
        None => md5_hex(&format!("{ts}{SIGN_SECRET}")),
    };
    let headers = vec![
        ("Accept".to_string(), "application/json".to_string()),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), "MiniMaxCode".to_string()),
        ("Authorization".to_string(), format!("Bearer {access}")),
        ("yy".to_string(), yy),
        ("x-timestamp".to_string(), ts.to_string()),
        ("x-signature".to_string(), signature),
    ];
    (url, at, headers)
}

/// `process.platform`.
fn os_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// `encodeURIComponent` — `!*'()` unescaped, everything else percent-encoded.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `URLSearchParams` value encoding (`+` for space, `*`/`-`/`.`/`_` literal).
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// MD5, used only for the vendor's request-signing scheme (not for secrets).
///
/// `md-5`/`md5` are not in the offline cargo registry and crates.io is
/// unreachable from this host, so the digest is implemented here rather than
/// pulled in. It is RFC 1321, exercised by the test below against published
/// vectors.
pub(crate) fn md5_hex(input: &str) -> String {
    let digest = md5_bytes(input.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn md5_bytes(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut message = input.to_vec();
    let bit_len = (input.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xefcd_ab89;
    let mut c0: u32 = 0x98ba_dcfe;
    let mut d0: u32 = 0x1032_5476;

    for chunk in message.chunks(64) {
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]))
            .collect();
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// `checked(env, what)` — a `statusInfo`/`base_resp` refusal becomes an error.
fn checked(env: &Value, what: &str) -> Result<Value, AccountError> {
    let status_info = env.get("statusInfo").filter(|v| v.is_object());
    if let Some(code) = status_info
        .and_then(|s| s.get("code"))
        .and_then(Value::as_f64)
    {
        if code != 0.0 {
            if code == 1_000_048.0 {
                return Err(AccountError::Refused(format!(
                    "{what}: the sign-in was refused"
                )));
            }
            let message = status_info
                .and_then(|s| {
                    s.get("message")
                        .filter(|v| js_truthy(v))
                        .or_else(|| s.get("msg").filter(|v| js_truthy(v)))
                })
                .map(|v| js_string(v).trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("status {code}"));
            return Err(AccountError::Failed(format!("{what}: {message}")));
        }
    }
    let base_resp = env.get("base_resp").filter(|v| v.is_object());
    if let Some(code) = base_resp
        .and_then(|b| b.get("status_code"))
        .and_then(Value::as_f64)
    {
        if code != 0.0 {
            let message = base_resp
                .and_then(|b| b.get("status_msg"))
                .map(|v| js_string(v).trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("status {code}"));
            return Err(AccountError::Failed(format!("{what}: {message}")));
        }
    }
    Ok(env.clone())
}

/// `accountCall(site, path, opts, what)`.
// The transport (`state` + `proxy`) and the signing inputs (`site`, `access`,
// `user_id`, `body`) are all positional in the source; grouping them into a
// struct would only rename eight arguments, so the lint is waived here.
#[allow(clippy::too_many_arguments)]
async fn account_call(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    site: &Site,
    path: &str,
    access: &str,
    user_id: Option<&str>,
    body: Option<&Value>,
    what: &str,
) -> Result<Value, AccountError> {
    let tz_offset_sec = -local_offset_minutes() * 60;
    let (url, _at, headers) = signed_account_request(
        site,
        path,
        access,
        user_id,
        body,
        super::now_ms_i64(),
        tz_offset_sec,
    );
    let mut spec = if body.is_some() {
        RequestSpec::post(&url)
    } else {
        RequestSpec::get(&url)
    }
    .timeout_ms(15_000);
    for (name, value) in headers {
        spec = spec.header(name, value);
    }
    if let Some(body) = body {
        spec = spec.json_body(body);
    }
    let Some(fetched) = fetch(state, proxy, spec).await else {
        return Err(AccountError::Failed(format!("{what}: network error")));
    };
    if fetched.status == 401 || fetched.status == 403 {
        return Err(AccountError::Refused(format!(
            "{what}: the sign-in was refused (HTTP {})",
            fetched.status
        )));
    }
    if !fetched.ok {
        return Err(AccountError::Failed(format!(
            "{what}: HTTP {}",
            fetched.status
        )));
    }
    let Some(env) = fetched.body.as_ref().filter(|v| v.is_object()) else {
        return Err(AccountError::Failed(format!("{what}: not JSON")));
    };
    checked(env, what)
}

/// Local UTC offset in minutes, `new Date().getTimezoneOffset()` semantics
/// (negative east of UTC).
fn local_offset_minutes() -> i64 {
    // No tz database access without a dependency; the vendor accepts 0 and the
    // value only decorates the signature, so UTC is sent.
    0
}

/// A JS number as JSON: an integral value serialises without a fraction, the
/// way `JSON.stringify` writes it.
fn js_number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// `str(o, k)` from `minimaxCodeUsage.js`.
fn str_field<'a>(object: Option<&'a Value>, key: &str) -> Option<&'a str> {
    object
        .and_then(|o| o.get(key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// `num(v)` — only a finite JSON number counts.
fn num_field(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `parseMembership(e)`.
fn parse_membership(env: Option<&Value>) -> Map<String, Value> {
    let data = env.and_then(|e| e.get("data")).filter(|v| v.is_object());
    let pick = |key: &str| {
        env.and_then(|e| e.get(key))
            .or_else(|| data.and_then(|d| d.get(key)))
    };
    let mut out = Map::new();
    if let Some(has) = pick("has_token_plan").and_then(Value::as_bool) {
        out.insert("hasTokenPlan".into(), json!(has));
    }
    if let Some(group) = str_field(pick("op_group_id"), "") {
        out.insert("opGroupId".into(), json!(group));
    }
    if let Some(group) = pick("op_group_id").and_then(Value::as_str) {
        let trimmed = group.trim();
        if !trimmed.is_empty() {
            out.insert("opGroupId".into(), json!(trimmed));
        }
    }
    if let Some(tier) = pick("token_plan_tier").and_then(Value::as_str) {
        let trimmed = tier.trim();
        if !trimmed.is_empty() {
            out.insert("tier".into(), json!(trimmed));
        }
    }
    if let Some(ends) = num_field(pick("token_plan_expires_at")) {
        if ends > 0.0 {
            out.insert("expiresAt".into(), json!(ends));
        }
    }
    let summary = env
        .and_then(|e| e.get("op_credit_summary"))
        .filter(|v| v.is_object())
        .or_else(|| {
            data.and_then(|d| d.get("op_credit_summary"))
                .filter(|v| v.is_object())
        });
    let balance = str_field(summary, "total_remaining_amount")
        .map(str::to_string)
        .or_else(|| match pick("opcredit_balance") {
            Some(Value::String(text)) if !text.trim().is_empty() => Some(text.trim().to_string()),
            Some(Value::Number(number)) => Some(js_number_core::js_number_to_string(number)),
            _ => None,
        });
    if let Some(balance) = balance {
        out.insert("balance".into(), json!(balance));
    }
    out
}

/// `getMiniMaxCodeMembership` plus `getMiniMaxCodeIdentity`.
async fn membership(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    site: &Site,
    access: &str,
    user_id: &str,
) -> Result<Map<String, Value>, AccountError> {
    let workspace = account_call(
        state,
        proxy,
        site,
        "/matrix/api/v1/user/get_user_extra_info",
        access,
        Some(user_id),
        Some(&json!({})),
        "workspace",
    )
    .await;
    let membership_path = "/matrix/api/v1/commerce/get_membership_info";

    let ws = match workspace {
        Ok(env) => {
            let list = ["workspaces"]
                .iter()
                .find_map(|key| env.get(*key).and_then(Value::as_array))
                .or_else(|| {
                    env.get("data")
                        .and_then(|d| d.get("workspaces"))
                        .and_then(Value::as_array)
                })
                .cloned()
                .unwrap_or_default();
            list.into_iter()
                .find(|w| num_field(w.get("workspace_type")) == Some(0.0))
                .and_then(|w| {
                    let id = match w.get("workspace_id") {
                        Some(Value::Number(number))
                            if number.as_f64().is_some_and(|n| n >= 0.0) =>
                        {
                            Value::Number(number.clone())
                        }
                        _ => match str_field(Some(&w), "workspace_id") {
                            Some(id) => json!(id),
                            None => return None,
                        },
                    };
                    Some((id, parse_membership(Some(&w))))
                })
        }
        Err(AccountError::Refused(refused)) => return Err(AccountError::Refused(refused)),
        Err(AccountError::Failed(_)) => {
            let env = account_call(
                state,
                proxy,
                site,
                membership_path,
                access,
                Some(user_id),
                Some(&json!({})),
                "membership",
            )
            .await?;
            return Ok(parse_membership(Some(&env)));
        }
    };

    let Some((workspace_id, ws_membership)) = ws else {
        return Ok(Map::new());
    };
    let body = json!({ "workspace_id": workspace_id });
    let env = match account_call(
        state,
        proxy,
        site,
        membership_path,
        access,
        Some(user_id),
        Some(&body),
        "membership",
    )
    .await
    {
        Ok(env) => env,
        Err(AccountError::Refused(refused)) => return Err(AccountError::Refused(refused)),
        Err(AccountError::Failed(_)) => return Ok(ws_membership),
    };
    let m = parse_membership(Some(&env));
    let mut merged = ws_membership.clone();
    for (key, value) in m.iter() {
        merged.insert(key.clone(), value.clone());
    }
    // `hasTokenPlan`: either side saying true wins, then either saying false.
    let has = match (
        ws_membership.get("hasTokenPlan").and_then(Value::as_bool),
        m.get("hasTokenPlan").and_then(Value::as_bool),
    ) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), _) | (_, Some(false)) => Some(false),
        _ => None,
    };
    match has {
        Some(has) => {
            merged.insert("hasTokenPlan".into(), json!(has));
        }
        None => {
            merged.remove("hasTokenPlan");
        }
    }
    if !merged.contains_key("opGroupId") {
        if let Some(group) = m.get("opGroupId") {
            merged.insert("opGroupId".into(), group.clone());
        }
    }
    Ok(merged)
}

/// `getMiniMaxPlanWindows` — the M Plan rate windows (plain Bearer).
async fn plan_windows(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    site: &Site,
    access: &str,
    group: Option<&str>,
) -> Result<Vec<Value>, String> {
    let url = format!("{}/v1/api/openplatform/coding_plan/remains", site.platform);
    let mut spec = RequestSpec::get(url)
        .bearer(access)
        .header("Accept", "application/json")
        .timeout_ms(15_000);
    if let Some(group) = group {
        spec = spec.header("X-Group-Id", group);
    }
    let Some(fetched) = fetch(state, proxy, spec).await else {
        return Err("M Plan: network error".to_string());
    };
    if !fetched.ok {
        return Err(format!("M Plan: HTTP {}", fetched.status));
    }
    parse_plan_windows(fetched.body.as_ref())
}

/// `parsePlanWindows(body)`.
fn parse_plan_windows(body: Option<&Value>) -> Result<Vec<Value>, String> {
    let base_resp = body
        .and_then(|b| b.get("base_resp"))
        .filter(|v| v.is_object());
    if let Some(code) = base_resp
        .and_then(|b| b.get("status_code"))
        .and_then(Value::as_f64)
    {
        if code != 0.0 {
            let message = base_resp
                .and_then(|b| b.get("status_msg"))
                .map(js_string)
                .unwrap_or_else(|| format!("MiniMax said {code}"));
            return Err(message);
        }
    }
    let remains = body
        .and_then(|b| b.get("model_remains"))
        .and_then(Value::as_array);
    if base_resp.is_none() && remains.is_none() {
        return Err("no plan in the reply".to_string());
    }

    let scale = |n: f64| if n < 1e12 { n * 1000.0 } else { n };
    let mut out = Vec::new();
    for model in remains.into_iter().flatten() {
        let name = js_string(model.get("model_name").unwrap_or(&Value::Null))
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let interval_status = num_field(model.get("current_interval_status"));
        let weekly_status = num_field(model.get("current_weekly_status"));
        let interval_total = num_field(model.get("current_interval_total_count"));
        let weekly_total = num_field(model.get("current_weekly_total_count"));
        if interval_status == Some(3.0)
            && weekly_status == Some(3.0)
            && interval_total == Some(0.0)
            && weekly_total == Some(0.0)
        {
            continue;
        }
        let general = name.to_lowercase() == "general";
        let windows = [
            (
                model.get("current_interval_remaining_percent"),
                interval_status,
                num_field(model.get("start_time")),
                num_field(model.get("end_time")),
                false,
            ),
            (
                model.get("current_weekly_remaining_percent"),
                weekly_status,
                num_field(model.get("weekly_start_time")),
                num_field(model.get("weekly_end_time")),
                true,
            ),
        ];
        for (left, status, start, end, week) in windows {
            if status == Some(3.0) || (left.is_none() && status != Some(2.0)) {
                continue;
            }
            let left = if status == Some(2.0) {
                0.0
            } else {
                js_number(left).clamp(0.0, 100.0)
            };
            let start = start.unwrap_or(0.0);
            let end = end.unwrap_or(0.0);
            let span: f64 = if start > 0.0 && end > start {
                scale(end) - scale(start)
            } else if week {
                7.0 * 86_400_000.0
            } else {
                0.0
            };
            let label = if week {
                "7 days".to_string()
            } else if span > 86_400_000.0 && span % 86_400_000.0 == 0.0 {
                format!("{} days", span / 86_400_000.0)
            } else if span >= 3_600_000.0 && span % 3_600_000.0 == 0.0 {
                format!("{} hours", span / 3_600_000.0)
            } else if span > 0.0 {
                format!("{} minutes", (span / 60_000.0).floor())
            } else {
                "Allowance".to_string()
            };
            let window_name = if general {
                label
            } else {
                let mut chars = name.chars();
                let first = chars
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default();
                format!("{first}{} · {label}", chars.as_str())
            };
            let reset_at = if end > 0.0 {
                js_date_core::iso_from_millis(scale(end))
                    .map(Value::String)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            let mut row = Map::new();
            row.insert("name".into(), json!(window_name));
            row.insert("used".into(), js_number_value(100.0 - left));
            row.insert("total".into(), json!(100));
            row.insert("remaining".into(), js_number_value(left));
            row.insert("remainingPercentage".into(), js_number_value(left));
            row.insert("resetAt".into(), reset_at);
            out.push(Value::Object(row));
        }
    }
    Ok(out)
}

/// `getMiniMaxCodeUsage(connection)`.
pub async fn get_minimax_code_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
    is_lease: bool,
) -> Value {
    let Some(site) = site_for(provider) else {
        return json!({ "message": format!("Usage API not implemented for {provider}") });
    };
    let access = match credential(connection, "accessToken") {
        Some(token) => token.to_string(),
        // Lease connections borrow the desktop broker's token; without the app
        // running the source falls through to the same "not implemented" reply.
        None if is_lease => {
            return json!({ "message": format!("Usage API not implemented for {provider}") })
        }
        None => return json!({ "message": format!("Usage API not implemented for {provider}") }),
    };
    let psd = psd(connection);

    let mut user_id = str_field(Some(&psd), "realUserID").map(str::to_string);
    let mut who: Option<(Option<String>, Option<String>)> = None;
    if user_id.is_none() {
        match identity(state, proxy, &site, &access).await {
            Ok((id, email, name)) => {
                who = Some((email, name));
                user_id = Some(id);
            }
            Err(AccountError::Refused(message)) => return auth_expired(&message),
            Err(AccountError::Failed(message)) => return json!({ "message": message }),
        }
    }
    let user_id = user_id.unwrap_or_default();

    let membership = match membership(state, proxy, &site, &access, &user_id).await {
        Ok(map) => map,
        Err(AccountError::Refused(message)) => return auth_expired(&message),
        Err(AccountError::Failed(message)) => return json!({ "message": message }),
    };

    let mut quotas = Map::new();
    if let Some(balance) = membership.get("balance") {
        let n = js_number_core::js_to_number(balance);
        let mut row = Map::new();
        row.insert("used".into(), json!(0));
        row.insert("total".into(), json!(if n.is_finite() { n } else { 0.0 }));
        row.insert("isCreditBalance".into(), json!(true));
        row.insert("currency".into(), json!("credits"));
        quotas.insert("Credits".into(), Value::Object(row));
    }
    let has_plan = membership.get("hasTokenPlan").and_then(Value::as_bool) == Some(true);
    if has_plan {
        if let Some(group) = membership.get("opGroupId").and_then(Value::as_str) {
            match plan_windows(state, proxy, &site, &access, Some(group)).await {
                Ok(windows) => {
                    for window in windows {
                        if let Some(name) = window.get("name").and_then(Value::as_str) {
                            quotas.insert(name.to_string(), window.clone());
                        }
                    }
                }
                Err(message) => {
                    quotas.insert(
                        "M Plan windows".into(),
                        json!({
                            "name": "M Plan windows",
                            "used": 0,
                            "total": 0,
                            "resetAt": Value::Null,
                            "message": message,
                        }),
                    );
                }
            }
        }
    }
    if quotas.is_empty() {
        let message = if membership.get("hasTokenPlan").and_then(Value::as_bool) == Some(false) {
            "Free account (no M Plan)"
        } else {
            "No usage data returned"
        };
        quotas.insert(
            "Plan".into(),
            json!({
                "name": "Plan",
                "used": 0,
                "total": 0,
                "resetAt": Value::Null,
                "message": message,
            }),
        );
    }

    let tier = membership.get("tier").and_then(Value::as_str);
    let plan = if has_plan {
        match tier {
            Some(tier) => format!("M Plan {tier}"),
            None => "M Plan".to_string(),
        }
    } else {
        "Free".to_string()
    };
    let mut out = Map::new();
    out.insert("quotas".into(), Value::Object(quotas));
    out.insert("plan".into(), json!(plan));
    if let Some(expires) = membership.get("expiresAt").and_then(Value::as_f64) {
        if expires > 0.0 {
            let millis = if expires < 1e12 {
                expires * 1000.0
            } else {
                expires
            };
            if let Some(iso) = js_date_core::iso_from_millis(millis) {
                out.insert("planExpiresAt".into(), json!(iso));
            }
        }
    }
    let user = who
        .as_ref()
        .and_then(|(email, name)| email.clone().or_else(|| name.clone()))
        .or_else(|| str_field(Some(&psd), "realUserID").map(str::to_string))
        .or_else(|| Some(user_id).filter(|id| !id.is_empty()));
    out.insert(
        "user".into(),
        user.map(Value::String).unwrap_or(Value::Null),
    );
    Value::Object(out)
}

/// `getMiniMaxCodeIdentity` — realUserID, email, name.
async fn identity(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    site: &Site,
    access: &str,
) -> Result<(String, Option<String>, Option<String>), AccountError> {
    let env = account_call(
        state,
        proxy,
        site,
        "/v1/api/user/info",
        access,
        None,
        None,
        "account",
    )
    .await?;
    let data = env.get("data").filter(|v| v.is_object());
    let user = data
        .and_then(|d| d.get("userInfo"))
        .filter(|v| v.is_object())
        .or_else(|| {
            data.and_then(|d| d.get("user_info"))
                .filter(|v| v.is_object())
        })
        .or_else(|| env.get("userInfo").filter(|v| v.is_object()))
        .or_else(|| env.get("user_info").filter(|v| v.is_object()));
    let id = str_field(user, "realUserID")
        .or_else(|| str_field(user, "real_user_id"))
        .map(str::to_string)
        .ok_or_else(|| AccountError::Failed("account: no user id in the reply".to_string()))?;
    let first = |keys: &[&str]| {
        keys.iter()
            .find_map(|key| str_field(user, key).map(str::to_string))
    };
    Ok((
        id,
        first(&["userEmail", "email", "userMail", "user_email"]),
        first(&["name", "userName", "user_name"]),
    ))
}

/// The source's `AccountRefused` reply: worded so the route force-refreshes.
fn auth_expired(message: &str) -> Value {
    json!({
        "message": format!(
            "MiniMax Code sign-in expired — unauthorized, please re-authorize ({message})"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex("message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex("abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890"
            ),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn encode_helpers_follow_the_js_builtins() {
        assert_eq!(
            encode_uri_component("/a b?x=1&y=~*'()"),
            "%2Fa%20b%3Fx%3D1%26y%3D~*'()"
        );
        assert_eq!(form_encode("a b&c"), "a+b%26c");
        assert_eq!(form_encode("*. -_"), "*.+-_");
    }

    #[test]
    fn windows_label_spans_and_clamp() {
        let body = json!({
            "base_resp": {"status_code": 0},
            "model_remains": [{
                "model_name": "general",
                "current_interval_remaining_percent": 42,
                "current_interval_status": 1,
                "start_time": 1_700_000_000_000i64,
                "end_time": 1_700_018_000_000i64,
            }]
        });
        let windows = parse_plan_windows(Some(&body)).unwrap();
        // Only the 5 h window is present: the weekly pair is absent from the
        // body, and the source emits no row for an absent window.
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["name"], json!("5 hours"));
        assert_eq!(windows[0]["remainingPercentage"], json!(42));
        assert_eq!(windows[0]["used"], json!(58));
    }

    #[test]
    fn a_refused_sign_in_is_worded_for_the_route_retry() {
        let env = json!({"statusInfo": {"code": 1000048}});
        match checked(&env, "membership") {
            Err(AccountError::Refused(message)) => {
                assert_eq!(message, "membership: the sign-in was refused");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}
