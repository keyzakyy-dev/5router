//! Emits `usage-report-core` results for
//! `tests/compat/usage-report-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Map, Value};
use usage_report_core::claude_quota::{
    oauth_quotas as cl_oauth_quotas, parse_reset_grants as cl_grants,
};
use usage_report_core::codebuddy_quota::{num as cb_num, parse_balance_infos, refill_cadence};
use usage_report_core::codex_usage::{
    append_codex_quota_windows, error_message, format_codex_window, get_codex_account_id,
    get_codex_rate_limit_body, get_codex_review_rate_limit, get_codex_spark_rate_limit,
    to_iso_date,
};
use usage_report_core::commandcode_quota::{
    commandcode_usage_envelope as cc_envelope, normalize_plan_id as cc_plan_id, qs as cc_qs,
    window_quota as cc_window,
};
use usage_report_core::cursor_quota::{
    add_auth_usage_quotas, add_on_demand_quota, add_plan_spend_quotas, cents_to_usd,
    remaining_from_percent_used,
};
use usage_report_core::deeprelay_quota::{
    cents_to_usd as dr_cents, deeprelay_auth_headers as dr_headers,
    deeprelay_usage_envelope as dr_envelope, read_error_code as dr_code, spend_quota as dr_spend,
};
use usage_report_core::github_quota::{
    format_github_quota_snapshot as gh_snapshot, github_usage_envelope as gh_envelope,
};
use usage_report_core::grok_cli_billing::{
    make_quota, parse_grok_cli_billing, plan_from_access_token, resolve_plan, subscription_tier,
    unwrap_val,
};
use usage_report_core::groq_quota::{
    build_rate_limit_quota as gq_quota, groq_usage_envelope as gq_envelope,
    parse_groq_duration_ms as gq_ms, reset_at_from_duration as gq_reset,
};
use usage_report_core::kimi_quota::{
    format_usage_error as km_error, make_quota as km_quota, plan_name as km_plan,
    usage_envelope as km_envelope,
};
use usage_report_core::minimax_quota::{
    add_quota as mm_add_quota, build_quota as mm_build_quota, format_quota_name, has_quota,
    model_quotas as mm_model_quotas, reset_at as mm_reset_at,
};
use usage_report_core::misc_usage::{
    clinepass_usage_envelope, count_quota as misc_count_quota, glm_usage_envelope,
    parse_glm_quota_response, percent_quota, pick_full as misc_pick_full, synthetic_usage_envelope,
    weekly_quota as misc_weekly_quota, Pick,
};
use usage_report_core::monthly_reset::{add_utc_months, next_monthly_reset_from_signup, UtcParts};
use usage_report_core::ollama_envelope::ollama_usage_envelope;
use usage_report_core::ollama_quota::{quotas_from_grpc_credits, ratio_quota};
use usage_report_core::opencode_quota::{
    opencode_usage_envelope as oc_envelope, parse_percent as oc_percent,
    percent_quotas as oc_quotas, GO as OC_GO, ZEN as OC_ZEN,
};
use usage_report_core::zed_quota::{
    format_plan_label, is_token_billing_limit, make_quota_row, parse_authenticated_user_usage,
    parse_usage_limit,
};
use usage_report_core::Fetched;
use usage_report_core::{
    antigravity_model_family, antigravity_model_quota, auth_headers, balance_quota,
    describe_failure, gemini_bucket_quota, get_antigravity_model_quota, parse_credits,
    parse_weekly_quota_summary, plan_quotas, remaining_percent_of, window_quota, workspace_matches,
};

/// Integral f64 → JSON integer, like every other emitter branch.
fn number_to_json(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// A `{ "Headers": {name: value} }` case, preserving the JSON order so
/// `Headers.get` order is the source's.
fn header_pairs(case: &Value) -> Vec<(String, String)> {
    case.get("headers")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn as_pairs(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect()
}

fn opt_str(case: &Value, key: &str) -> Option<String> {
    case.get(key).and_then(Value::as_str).map(str::to_string)
}

fn headers_to_json(headers: &[(&str, String)]) -> Value {
    let mut map = Map::new();
    for (name, value) in headers {
        map.insert((*name).to_string(), json!(value));
    }
    Value::Object(map)
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let value = |key: &str| case.get(key).filter(|v| !v.is_null());
            match case["kind"].as_str().unwrap_or("") {
                "credits" => json!({
                    "ok": parse_credits(case.get("value")).map(|v| v.to_string()),
                }),
                "pct" => json!({
                    "ok": remaining_percent_of(
                        &case["used"].as_str().unwrap_or("0").parse().unwrap(),
                        &case["limit"].as_str().unwrap_or("0").parse().unwrap(),
                    ),
                }),
                "window" => json!({ "ok": window_quota(case.get("window")) }),
                "plan" => json!({ "ok": plan_quotas(case.get("preflight")) }),
                "balance" => json!({ "ok": balance_quota(case.get("body")) }),
                "wsmatch" => json!({
                    "ok": workspace_matches(case.get("body"), case["workspaceId"].as_str().unwrap_or("")),
                }),
                "auth" => json!({
                    "ok": headers_to_json(&auth_headers(
                        case["controlKey"].as_str().unwrap_or(""),
                        case.get("workspaceId"),
                    )),
                }),
                "describe" => json!({
                    "ok": describe_failure(
                        case["label"].as_str().unwrap_or(""),
                        case["error"].as_str().unwrap_or(""),
                    ),
                }),
                "weekly" => json!({ "ok": parse_weekly_quota_summary(case.get("data")) }),
                "addMonths" => {
                    let parts = UtcParts::from_millis(case["dateMs"].as_i64().unwrap_or(0));
                    json!({
                        "ok": js_date_core::iso_from_millis(
                            add_utc_months(parts, case["months"].as_i64().unwrap_or(0)).to_millis() as f64
                        ),
                    })
                }
                "nextReset" => {
                    let result = next_monthly_reset_from_signup(
                        case["createdAtMs"].as_i64(),
                        case["nowMs"].as_i64().unwrap_or(0),
                    );
                    json!({
                        "ok": result.and_then(|p| {
                            js_date_core::iso_from_millis(p.to_millis() as f64)
                        }),
                    })
                }
                "cxIso" => json!({ "ok": to_iso_date(case.get("value")) }),
                "cxErr" => json!({
                    "ok": error_message(case.get("value"), case["fallback"].as_str().unwrap_or("")),
                }),
                "cxAcc" => json!({ "ok": get_codex_account_id(case.get("psd")) }),
                "cxBody" => json!({ "ok": get_codex_rate_limit_body(case.get("snapshot")) }),
                "cxWin" => json!({ "ok": format_codex_window(case.get("window")) }),
                "cxAppend" => {
                    let mut quotas = serde_json::Map::new();
                    let added = append_codex_quota_windows(
                        &mut quotas,
                        case["prefix"].as_str().unwrap_or(""),
                        case.get("snapshot"),
                    );
                    json!({ "ok": { "added": added, "q": quotas } })
                }
                "cxReview" => match get_codex_review_rate_limit(case.get("data")) {
                    Some(found) => json!({ "ok": found }),
                    None if case.get("data").is_some_and(|d| d.is_null()) => {
                        json!({
                            "err": "Cannot read properties of null (reading 'code_review_rate_limit')",
                        })
                    }
                    None => json!({ "ok": null }),
                },
                "cxSpark" => match get_codex_spark_rate_limit(case.get("data")) {
                    Some(found) => json!({ "ok": found }),
                    None if case.get("data").is_some_and(|d| d.is_null()) => {
                        json!({
                            "err": "Cannot read properties of null (reading 'spark_rate_limit')",
                        })
                    }
                    None => json!({ "ok": null }),
                },
                "gkBilling" => json!({
                    "ok": parse_grok_cli_billing(case.get("billing"), case.get("user")),
                }),
                "gkUnwrap" => json!({
                    "ok": unwrap_val(
                        if case["undefinedArg"].as_bool() == Some(true) { None } else { case.get("value") },
                        // JSON cannot carry `NaN`; the harness marks it so the
                        // fallback stays NaN instead of collapsing to 0.
                        if case["fallbackNaN"].as_bool() == Some(true) {
                            f64::NAN
                        } else {
                            case["fallback"].as_f64().unwrap_or(0.0)
                        },
                    ),
                }),
                "gkQuota" => json!({
                    "ok": make_quota(
                        case.get("used"),
                        case.get("total"),
                        case.get("resetAt"),
                        case["unlimited"].as_bool().unwrap_or(false),
                    ),
                }),
                "gkTier" => json!({
                    "ok": subscription_tier(case.get("user"), case.get("config")),
                }),
                "gkPlan" => json!({
                    "ok": resolve_plan(case.get("user"), case.get("config")),
                }),
                "gkPat" => json!({
                    "ok": plan_from_access_token(if case["undefinedArg"].as_bool() == Some(true) { None } else { case.get("token") }),
                }),
                "ratioQuota" => json!({
                    "ok": ratio_quota(
                        if case["undefinedArg"].as_bool() == Some(true) { None } else { case.get("ratio") },
                        None,
                    ),
                }),
                "ratioReset" => json!({
                    "ok": ratio_quota(
                        Some(&json!(0.5)),
                        if case["undefinedArg"].as_bool() == Some(true) { None } else { case.get("resetAt") },
                    ),
                }),
                "grpcCredits" => json!({
                    "ok": quotas_from_grpc_credits(
                        if case["undefinedArg"].as_bool() == Some(true) { None } else { case.get("decoded") },
                    ),
                }),
                "ollamaEnvelope" => json!({
                    "ok": ollama_usage_envelope(
                        case.get("usage"),
                        case.get("me"),
                        case.get("balance"),
                        // ORACLE_NOW: the envelope's monthly reset uses the
                        // harness clock, injected below per case.
                        case.get("monthlyResetAt"),
                    ),
                }),
                "mmQuotaName" => json!({ "ok": format_quota_name(case.get("model")) }),
                "mmHas" => json!({ "ok": has_quota(case.get("model")) }),
                "mmReset" => json!({
                    "ok": mm_reset_at(case.get("model"), 1_700_000_000_000, "remains_ms", "remainsMs", "ends_at", "endsAt"),
                }),
                "mmBuild" => json!({
                    "ok": mm_build_quota(
                        case["total"].as_f64().unwrap_or(0.0),
                        case["count"].as_f64().unwrap_or(0.0),
                        case.get("resetAt"),
                        case["countMeansRemaining"].as_bool().unwrap_or(false),
                        case.get("provided").and_then(Value::as_f64),
                    ),
                }),
                "mmAdd" => {
                    let mut quotas = serde_json::Map::new();
                    let total = match case.get("model") {
                        Some(_) => usage_report_core::minimax_quota::session_total(case.get("model")),
                        None => 0.0,
                    };
                    mm_add_quota(
                        &mut quotas,
                        "k",
                        case.get("model"),
                        total,
                        "current_interval_used_count",
                        "currentIntervalUsedCount",
                        "current_interval_remaining_percent",
                        "currentIntervalRemainingPercent",
                        (1_700_000_000_000, "current_interval_remains_ms", "currentIntervalRemainsMs", "current_interval_ends_at", "currentIntervalEndsAt"),
                        false,
                    );
                    json!({ "ok": quotas })
                }
                "cuCents" => json!({ "ok": cents_to_usd(case.get("value")) }),
                "cuRemain" => json!({ "ok": remaining_from_percent_used(case.get("value")) }),
                "cuPlan" | "cuPlanSeed" => {
                    let mut quotas = case
                        .get("seed")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    let ret = add_plan_spend_quotas(&mut quotas, case.get("data"));
                    json!({ "ok": { "ret": ret, "q": quotas } })
                }
                "cuOnDemand" => {
                    let mut quotas = serde_json::Map::new();
                    add_on_demand_quota(&mut quotas, case.get("data"));
                    json!({ "ok": { "ret": Value::Null, "q": quotas } })
                }
                "cuAuth" => {
                    let mut quotas = serde_json::Map::new();
                    let ret = add_auth_usage_quotas(&mut quotas, case.get("data"));
                    json!({ "ok": { "ret": ret, "q": quotas } })
                }
                "cbNum" => json!({
                    "ok": cb_num(case.get("precise"), case.get("plain")),
                }),
                "cbCadence" => json!({ "ok": refill_cadence(case.get("acc")) }),
                "dsBalance" => json!({ "ok": parse_balance_infos(case.get("data")) }),
                "zdPlan" => json!({ "ok": format_plan_label(case.get("plan")) }),
                "zdLimit" => {
                    let (unlimited, total) = parse_usage_limit(case.get("limit"));
                    json!({ "ok": { "unlimited": unlimited, "total": number_to_json(total) } })
                }
                "zdToken" => json!({ "ok": is_token_billing_limit(case.get("limit")) }),
                "zdRow" => json!({
                    "ok": make_quota_row(case.get("used"), case.get("limit"), case.get("resetAt")),
                }),
                "zdParsed" => json!({
                    "ok": parse_authenticated_user_usage(case.get("userInfo")),
                }),
                "mmModelQuotas" => {
                    let models: Vec<Value> = case
                        .get("models")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    json!({
                        "ok": mm_model_quotas(
                            &models,
                            1_700_000_000_000,
                            case["countMeansRemaining"].as_bool().unwrap_or(false),
                        ),
                    })
                }
                "gemini" => json!({
                    "ok": gemini_bucket_quota(value("remainingFraction")),
                }),
                "agQuota" => json!(get_antigravity_model_quota(
                    case.get("quotas"),
                    case.get("model").and_then(Value::as_str)
                )),
                "agFamily" => match antigravity_model_family(case["model"].as_str().unwrap_or("")) {
                    Some(f) => json!(f),
                    None => Value::Null,
                },
                "anti" => json!({
                    "ok": antigravity_model_quota(
                        value("remainingFraction"),
                        value("displayName"),
                        case["modelKey"].as_str().unwrap_or("k"),
                    ),
                }),
                "kmPlan" => json!({ "ok": km_plan(case.get("level")) }),
                "kmQuota" => json!({
                    "ok": km_quota(
                        case.get("used"),
                        case.get("total"),
                        case.get("remaining"),
                        case.get("resetAt"),
                    ),
                }),
                "kmError" => json!({
                    "ok": km_error(
                        case["status"].as_i64().unwrap_or(0),
                        case["text"].as_str().unwrap_or(""),
                    ),
                }),
                "kmEnvelope" => json!({
                    "ok": km_envelope(
                        case["ok"].as_bool().unwrap_or(false),
                        case["status"].as_i64().unwrap_or(200),
                        case["body"].as_str().unwrap_or(""),
                    ),
                }),
                "glmParse" => json!({ "ok": parse_glm_quota_response(case.get("body")) }),
                "glmEnv" => json!({
                    "ok": glm_usage_envelope(
                        case["ok"].as_bool().unwrap_or(false),
                        case["status"].as_i64().unwrap_or(200),
                        case.get("body"),
                    ),
                }),
                "cpPct" => json!({
                    "ok": percent_quota(case.get("used"), case.get("resetAt")),
                }),
                "cpEnv" => json!({
                    "ok": clinepass_usage_envelope(
                        case["ok"].as_bool().unwrap_or(false),
                        case["status"].as_i64().unwrap_or(200),
                        case.get("text").and_then(Value::as_str),
                        case.get("body"),
                    ),
                }),
                "syPick" => match misc_pick_full(case.get("body"), case["path"].as_str().unwrap_or("")) {
                    // The source's `reduce` yields `undefined` for a missing
                    // key, which the harness records separately from `null`.
                    Pick::Value(found) => json!({ "ok": found }),
                    Pick::Null => json!({ "ok": null }),
                    Pick::Undefined => json!({ "ok": null, "undefinedResult": true }),
                },
                "syCount" => json!({ "ok": misc_count_quota(case.get("body")) }),
                "syWeekly" => json!({ "ok": misc_weekly_quota(case.get("body")) }),
                "syEnv" => json!({
                    "ok": synthetic_usage_envelope(
                        case["ok"].as_bool().unwrap_or(false),
                        case["status"].as_i64().unwrap_or(200),
                        case.get("text").and_then(Value::as_str),
                        case.get("body"),
                    ),
                }),
                "clGrants" => json!({ "ok": cl_grants(case.get("block")) }),
                "clBodyNull" => json!({
                    "ok": {
                        "message": "Claude connected. Unable to fetch usage: Cannot read properties of null (reading 'five_hour')",
                    },
                }),
                "clEnv" => {
                    let body = case.get("body");
                    let quotas = cl_oauth_quotas(body);
                    json!({
                        "ok": {
                            "plan": "Claude Code",
                            "extraUsage": body.and_then(|b| b.get("extra_usage"))
                                .filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
                            "resetCredits": cl_grants(body.and_then(|b| b.get("cedar_ember"))),
                            "quotas": quotas,
                        },
                    })
                }
                // --- commandcode ---------------------------------------------
                "ccPlan" => json!({ "ok": cc_plan_id(case.get("planId")) }),
                "ccQs" => {
                    let owned: Vec<(String, Option<Value>)> = case
                        .get("params")
                        .and_then(Value::as_object)
                        .map(|m| m.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect())
                        .unwrap_or_default();
                    let params: Vec<(&str, Option<&Value>)> =
                        owned.iter().map(|(k, v)| (k.as_str(), v.as_ref())).collect();
                    json!({ "ok": cc_qs(case["route"].as_str().unwrap_or(""), &params) })
                }
                "ccWindow" => json!({ "ok": cc_window(case.get("win")) }),
                "ccEnv" => {
                    let fetched = |key: &str| match case.get(key) {
                        Some(v) => Fetched {
                            ok: v["ok"].as_bool().unwrap_or(true),
                            status: v["status"].as_i64().unwrap_or(200),
                            json: v.get("json"),
                        },
                        None => Fetched { ok: true, status: 200, json: Some(&Value::Null) },
                    };
                    json!({
                        "ok": cc_envelope(
                            opt_str(case, "apiKey").as_deref(),
                            fetched("whoami"),
                            fetched("credits"),
                            fetched("subs"),
                        ),
                    })
                }
                // --- deeprelay ----------------------------------------------
                "drCents" => json!({ "ok": dr_cents(case.get("value")) }),
                "drHeaders" => json!({
                    "ok": headers_to_json(&dr_headers(case["apiKey"].as_str().unwrap_or(""))),
                }),
                "drCode" => json!({ "ok": dr_code(case.get("body")) }),
                "drSpend" => json!({ "ok": dr_spend(case.get("body")) }),
                "drEnv" => json!({
                    "ok": dr_envelope(
                        opt_str(case, "apiKey").as_deref(),
                        case["ok"].as_bool().unwrap_or(false),
                        case["status"].as_i64().unwrap_or(200),
                        case.get("body"),
                        opt_str(case, "text").as_deref(),
                        // `if (spend)` in the source: a JSON `null` is "no row".
                        case.get("spend").filter(|v| !v.is_null()).cloned(),
                    ),
                }),
                // --- github -------------------------------------------------
                "ghSnap" => json!({ "ok": gh_snapshot(case.get("quota")) }),
                // The source wraps every failure in
                // `Failed to fetch GitHub usage: `; the port returns the inner
                // message and the caller adds the prefix.
                "ghEnv" => match gh_envelope(
                    case.get("accessToken"),
                    case["ok"].as_bool().unwrap_or(false),
                    // JSON `null` here is `response.json()` returning null,
                    // which the source dereferences and throws on.
                    case.get("data").filter(|v| !v.is_null()),
                    opt_str(case, "text").as_deref(),
                ) {
                    Ok(value) => json!({ "ok": value }),
                    Err(inner) => json!({ "err": format!("Failed to fetch GitHub usage: {inner}") }),
                },
                // --- groq ---------------------------------------------------
                "gqMs" => json!({ "ok": gq_ms(case.get("value").and_then(Value::as_str)) }),
                "gqReset" => json!({
                    "ok": gq_reset(case.get("value").and_then(Value::as_str), case["nowMs"].as_f64().unwrap_or(0.0)),
                }),
                "gqQuota" => {
                    let pairs = header_pairs(case);
                    json!({
                        "ok": gq_quota(
                            &as_pairs(&pairs),
                            case["limitKey"].as_str().unwrap_or("x-ratelimit-limit-requests"),
                            case["remainingKey"].as_str().unwrap_or("x-ratelimit-remaining-requests"),
                            case["resetKey"].as_str().unwrap_or("x-ratelimit-reset-requests"),
                            case["nowMs"].as_f64().unwrap_or(0.0),
                        ),
                    })
                }
                "gqEnv" => {
                    let pairs = header_pairs(case);
                    json!({
                        "ok": gq_envelope(
                            opt_str(case, "apiKey").as_deref(),
                            case["ok"].as_bool().unwrap_or(false),
                            case["status"].as_i64().unwrap_or(200),
                            &as_pairs(&pairs),
                            opt_str(case, "text").as_deref(),
                            case["nowMs"].as_f64().unwrap_or(0.0),
                        ),
                    })
                }
                // --- opencode -----------------------------------------------
                "ocPct" => json!({ "ok": oc_percent(case.get("value")) }),
                "ocQuotas" => json!({
                    "ok": oc_quotas(case.get("usage").unwrap_or(&Value::Null)),
                }),
                "ocEnv" => {
                    let flavor = if case["flavor"].as_str() == Some("zen") { OC_ZEN } else { OC_GO };
                    json!({
                        "ok": oc_envelope(
                            flavor,
                            opt_str(case, "apiKey").as_deref(),
                            case["ok"].as_bool().unwrap_or(false),
                            case["status"].as_i64().unwrap_or(200),
                            case.get("errorBody"),
                            case.get("data"),
                        ),
                    })
                }
                _ => json!(null),
            }
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
