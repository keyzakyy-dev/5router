//! Emits Cluster 1b results as JSON for `tests/compat/utils-crosscheck.mjs`.
//!
//! Inputs are fixed literals listed below, mirrored by the JS side. Nothing is
//! generated from the JS here: this is a behaviour comparison, not a table copy.

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use utils_core::*;

fn sse_headers(list: &[(&str, &str); 0]) -> Value {
    let _ = list;
    json!(null)
}

fn headers(pairs: &[(&str, &str)]) -> Value {
    let map: Map<String, Value> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), json!(v)))
        .collect();
    Value::Object(map)
}

fn main() {
    let mut out = Map::new();

    // --- sse / sseConstants -------------------------------------------------
    let mut d1 = Map::new();
    d1.insert("content".into(), json!("x"));
    let chat_chunk = chat_chunk_sse(ChatChunk {
        id: "i".into(),
        created: 1,
        model: "m".into(),
        delta: d1,
        finish_reason: None,
    });
    let mut d2 = Map::new();
    d2.insert("content".into(), json!("y"));
    let chat_chunk_finish = chat_chunk_sse(ChatChunk {
        id: "j".into(),
        created: 2,
        model: "n".into(),
        delta: d2,
        finish_reason: Some("stop".into()),
    });
    out.insert(
        "sse".into(),
        json!({
            "done": SSE_DONE,
            "headers": headers(&SSE_HEADERS),
            "headersNoBuffer": headers(&SSE_HEADERS_NO_BUFFER),
            "headersCors": headers(&SSE_HEADERS_CORS),
            "chunk": sse_chunk(&serde_json::from_str(r#"{"a":1,"b":[1,2]}"#).unwrap()),
            "chatChunk": chat_chunk,
            "chatChunkFinish": chat_chunk_finish,
        }),
    );

    // --- modelMarkers -------------------------------------------------------
    let marker = |m: Option<&str>| {
        let r = strip_model_context_marker(m);
        json!({"model": r.model, "contextMarker": r.context_marker})
    };
    out.insert(
        "modelMarkers".into(),
        json!({
            "a": marker(Some("claude-opus-5[1m]")),
            "b": marker(Some(" x[1M] ")),
            "c": marker(Some("plain")),
            "d": marker(None),
            "e": marker(Some("a[1m]b")),
        }),
    );

    // --- upstreamHeaders ----------------------------------------------------
    // Sorted by lowercased name, matching `Headers.forEach`'s iteration order.
    let up = upstream_response_headers([
        ("anthropic-ratelimit-x", "9"),
        ("other", "n"),
        ("Retry-After", "5"),
        ("X-Should-Retry", "true"),
    ]);
    let up_map: Map<String, Value> = up.into_iter().map(|(k, v)| (k, json!(v))).collect();
    out.insert("upstreamHeaders".into(), Value::Object(up_map));

    // --- clientDetector -----------------------------------------------------
    let det = |pairs: &[(&str, &str)], body: Option<&str>| {
        let h: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        json!(detect_client_tool(&h, body))
    };
    out.insert(
        "clientDetector".into(),
        json!({
            "claudeUa": det(&[("user-agent", "claude-cli/1")], None),
            "xAppCli": det(&[("x-app", "CLI")], None),
            "codexOrigin": det(&[("originator", "codex_work")], None),
            "copilot": det(&[("user-agent", "githubcopilotchat/1")], None),
            "antigravity": det(&[], Some("antigravity")),
            "deepseek": det(&[("user-agent", "deepseek-tui")], None),
            "codexDesktop": det(&[("user-agent", "codex desktop")], None),
            "openaiIntent": det(&[("openai-intent", "conversation-panel")], None),
            "initiator": det(&[("x-initiator", "user")], None),
            "initiatorCap": det(&[("X-Initiator", "user")], None),
            "none": det(&[("user-agent", "curl/8")], None),
            "native1": is_native_passthrough(Some("claude"), "anthropic-compatible-x"),
            "native2": is_native_passthrough(Some("claude"), "openai"),
            "native3": is_native_passthrough(None, "claude"),
            "native4": is_native_passthrough(Some("github-copilot"), "x"),
            "native5": is_native_passthrough(Some("codex"), "codex"),
        }),
    );

    // --- codexToolSchema ----------------------------------------------------
    let schema: Value = serde_json::from_str(
        r#"{"type":"object","properties":{"a":{"type":"string","pattern":"^\\p{Cc}$"},"pattern":{"type":"string","pattern":"ok"}},"pattern":"^x$"}"#,
    )
    .unwrap();
    let (stripped, removed) = strip_codex_unsupported_patterns(&schema);
    out.insert(
        "codexToolSchema".into(),
        json!({
            "hasEscape": [
                has_unicode_property_escape("^\\p{Cc}$"),
                has_unicode_property_escape("^\\\\p{Cc}$"),
                has_unicode_property_escape("abc"),
                has_unicode_property_escape("\\P{L}"),
            ],
            "stripped": stripped,
            "removed": removed,
        }),
    );

    // --- geminiCookies ------------------------------------------------------
    let gin = |s: &str| normalize_gemini_cookie_input(s, "__Secure-1PSID");
    let gval = |s: &str| normalize_gemini_validation_cookie(s);
    out.insert(
        "geminiCookies".into(),
        json!({
            "inputs": [
                gin("  "), gin("PSIDVALUE"), gin("__Secure-1PSID=abc"),
                gin(r#"{"cookies":{"a":"b","c":"  "}}"#), gin(r#"{"a":"b"}"#),
                gin("Cookie: __Secure-1PSID=x"), gin("x=1; y=2"), gin(r#"{"cookies":[]}"#),
            ],
            "validations": [
                gval("PSIDVAL"), gval("__Secure-1PSID=a"), gval("__Secure-1PSID= "),
                gval("x=1"), gval("Cookie: __Secure-1PSID=z"), gval("__secure-1psid=a; q=1"),
            ],
        }),
    );

    // --- claudeSignature ----------------------------------------------------
    let sig_cases = [
        "EjEyMzQ=",
        "Eg==",
        "Eg",
        "E!!g==",
        "E",
        "QUJD",
        "",
        "AQUJD",
        "RWpFeU16UT0=",
        "RQUJD",
        "cache#EjEyMzQ=",
        "sso#Eg==",
        "abc#sig",
        "Rxyz",
        "Axyz",
    ];
    out.insert(
        "claudeSignature".into(),
        json!({
            "valid": sig_cases.iter().map(|s| json!([s, is_valid_claude_signature(Some(s))])).collect::<Vec<_>>(),
            "prefix": sig_cases.iter().map(|s| json!([s, has_claude_signature_prefix(Some(s))])).collect::<Vec<_>>(),
        }),
    );

    // --- base64 -------------------------------------------------------------
    let b64_cases = [
        "Eg==",
        "Eg",
        "E",
        "E!!g==",
        "E g ==",
        "-_-_",
        "AAEC",
        "A",
        "AAAA",
        "Rg==",
        "EjEyMzQ=",
        "AB==",
        "AAB=",
        "AAAAA",
        "zzzz",
        "+/+/",
        "\u{1F600}",
        "",
        "====",
        "QQ",
        "QQ==QQ==",
        "QQ==AAAA",
        "AAAAQQ==",
        "QQ==|QQ==",
        "AA==AA",
        "A===",
        "AAAA====",
        "==AAAA",
        "AB=CD",
        "QQ==,QQ==",
        "QUJD",
        "QUJDRA==",
        "QUJDRA",
        "QUJDRA=",
        "QUJDRA==QUJD",
    ];
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    out.insert(
        "base64".into(),
        json!(b64_cases
            .iter()
            .map(|s| json!([s, hex(&base64::decode(s))]))
            .collect::<Vec<_>>()),
    );

    // --- debugLog -----------------------------------------------------------
    let d_on = DebugLog::new(true);
    let d_off = DebugLog::new(false);
    out.insert(
        "debugLog".into(),
        json!({
            "on": d_on.format("09:05:09", "stream", "hello"),
            "off": d_off.format("09:05:09", "stream", "hello"),
            "ts": [
                format_timestamp(0, 5, 9), format_timestamp(9, 5, 9),
                format_timestamp(23, 59, 59),
            ],
            "acceptEncoding": ACCEPT_ENCODING,
        }),
    );

    // --- ollamaTransform ----------------------------------------------------
    let run_ollama = |chunks: &[&str]| {
        let mut t = OllamaTransformer::new("m");
        let mut bytes = Vec::new();
        for c in chunks {
            bytes.extend(t.push(c.as_bytes()));
        }
        bytes.extend(t.flush());
        String::from_utf8(bytes).unwrap()
    };
    let stop_no_tools = run_ollama(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"b\"},\"finish_reason\":\"stop\"}]}\n\n",
    ]);
    let tool_calls = run_ollama(&[
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"t1\",\"function\":{\"name\":\"f\",\"arguments\":\"{\\\"a\\\"\"}}]}}]}\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n",
    ]);
    let bad_json = run_ollama(&["data: notjson\n"]);
    let done_marker =
        run_ollama(&["data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\ndata: [DONE]\n\n"]);
    let tools_no_finish = run_ollama(&[
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"i\",\"function\":{\"name\":\"f\",\"arguments\":\"\"}}]}}]}\n\ndata: [DONE]\n\n",
    ]);
    let partial_split = {
        let mut t = OllamaTransformer::new("m");
        let a =
            String::from_utf8(t.push(b"data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n"))
                .unwrap();
        let b = String::from_utf8(t.push(b"data: [DONE]")).unwrap();
        let c = String::from_utf8(t.push(b"\n")).unwrap();
        json!([a, b, c])
    };
    out.insert(
        "ollamaTransform".into(),
        json!({
            "stopNoTools": stop_no_tools,
            "toolCalls": tool_calls,
            "badJson": bad_json,
            "doneMarker": done_marker,
            "toolsNoFinish": tools_no_finish,
            "partialSplit": partial_split,
        }),
    );

    // --- tagBlocks ----------------------------------------------------------
    let blocks = |text: &str| {
        find_tag_blocks(text, "<tool>", "</tool>")
            .into_iter()
            .map(|b| json!({"start": b.start, "end": b.end, "inner": b.inner}))
            .collect::<Vec<_>>()
    };
    let attr_blocks = |text: &str| {
        find_attr_tag_blocks(text, "<tool_call", "</tool_call>")
            .into_iter()
            .map(|b| json!({"start": b.start, "end": b.end, "inner": b.inner}))
            .collect::<Vec<_>>()
    };
    out.insert(
        "tagBlocks".into(),
        json!({
            "adjacent": blocks("<tool>a</tool><tool>b</tool>"),
            "unclosed": blocks("<tool>no close"),
            "emptyInner": blocks("<tool></tool>"),
            "emoji": blocks("x<tool>\u{1F600}a</tool>y"),
            "partialSecond": blocks("<tool>a</tool><tool>b"),
            "strayClose": blocks("</tool><tool>a</tool>"),
            "attr": attr_blocks("a<tool_call foo=\"1\">x</tool_call>"),
            "attrNotATag": attr_blocks("<tool_callx>y</tool_call>"),
            "attrBare": attr_blocks("<tool_call>y</tool_call>"),
        }),
    );

    // --- webCookieAuth ------------------------------------------------------
    let strip = |s: &str| strip_cookie_input_prefix(Some(s));
    let json_hdr = |s: &str| match parse_json_cookies_to_header(Some(s)) {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"err": e.message()}),
    };
    let norm_cookie = |s: &str| match normalize_cookie_header_input(Some(s)) {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"err": e.message()}),
    };
    let norm_sess = |s: &str| match normalize_session_cookie_header(Some(s), "sso") {
        Ok(v) => json!({"ok": v}),
        Err(e) => json!({"err": e.message()}),
    };
    out.insert(
        "webCookieAuth".into(),
        json!({
            "strip": [strip(" Bearer abc "), strip("Cookie: x=1"), strip("")],
            "json": [
                json_hdr(r#"[{"name":"a","value":"b"}]"#),
                json_hdr(r#"{"cookies":[]}"#),
                json_hdr("nope"),
                json_hdr(r#"[{"name":"a"}]"#),
                json_hdr("[1]"),
            ],
            "normCookie": [norm_cookie("a=1"), norm_cookie("[1"), norm_cookie("[]")],
            "normSess": [norm_sess("abc"), norm_sess("x=1"), norm_sess(r#"[{"name":"a","value":"b"}]"#)],
            "playwright": to_playwright_cookies(Some("sso=1; __Host-x=2; path=/; empty="), Some(".ex.com"))
                .into_iter()
                .map(|c| json!({"name": c.name, "value": c.value, "domain": c.domain, "path": c.path, "secure": c.secure}))
                .collect::<Vec<_>>(),
            "extract": [
                extract_cookie_value(Some("foo=1; sso=eyJ; bar=2"), "sso"),
                extract_cookie_value(Some("eyJ"), "sso"),
                extract_cookie_value(Some("sso=eyJ"), "sso"),
                extract_cookie_value(Some("x=1"), "sso"),
            ],
            "grok": [
                build_grok_cookie_header(Some("sso=V")),
                build_grok_cookie_header(Some("sso=V; sso-rw=R; cf_clearance=C")),
                build_grok_cookie_header(Some("x=1")),
            ],
            "multi": normalize_session_cookie_headers(
                &[Some("a=1"), Some("a=1"), None, Some("b=2")], "sso"),
        }),
    );

    // --- claudeCliVersion ---------------------------------------------------
    let mut c = ClaudeCliVersion::new(None);
    let initial = c.get();
    let mut h = BTreeMap::new();
    h.insert(
        "a".to_string(),
        "x claude-cli/0.1.0 y claude-cli/2.0.0".to_string(),
    );
    h.insert("b".to_string(), "notclaude-cli/1.1.1".to_string());
    h.insert("c".to_string(), "claude-cli/1.1".to_string());
    let applied = c.apply_headers(Some(h)).unwrap();
    c.set_fallback("9.9.9");
    let after_high = c.get();
    c.set_fallback("1.0.0");
    let after_low = c.get();
    let pinned = ClaudeCliVersion::new(Some("3.4.5".into())).get();
    out.insert(
        "claudeCliVersion".into(),
        json!({
            "initial": initial,
            "applied": applied,
            "afterHighFallback": after_high,
            "afterLowFallback": after_low,
            "pinned": pinned,
        }),
    );

    // --- requestLogger ------------------------------------------------------
    let mask_identity = {
        let mut m = BTreeMap::new();
        m.insert("authorization".to_string(), "Bearer secret".to_string());
        mask_sensitive_headers(Some(m))
    };
    out.insert(
        "requestLogger".into(),
        json!({
            "ts": [
                request_logger::format_timestamp(2025, 12, 28, 14, 30, 45, 123),
                request_logger::format_timestamp(2026, 1, 2, 0, 5, 9, 7),
            ],
            "folder": [
                session_folder_name("claude", "openai", Some("antigravity/gemini:2.5"), "TS"),
                session_folder_name("openai", "codex", None, "TS"),
                session_folder_name("a", "b", Some(""), "TS"),
            ],
            "maskIdentity": mask_identity,
        }),
    );

    // --- cn -----------------------------------------------------------------
    let cn_cases: &[&[Option<&str>]] = &[
        &[Some("a"), Some("b")],
        &[Some("a"), None, Some("b"), None],
        &[Some(""), Some("b")],
        &[],
        &[Some("  a   b  ")],
        &[Some("a\n\tb"), Some("  c")],
        &[Some("a\u{00A0}b")],
        &[Some("a\u{3000}b")],
        &[Some("a\u{FEFF}b")],
        &[Some("a\u{200B}b")],
        &[Some("   "), Some("\t\n")],
        &[Some("a"), Some(""), Some(""), Some("b"), Some(" ")],
    ];
    out.insert(
        "cn".into(),
        Value::Array(cn_cases.iter().map(|c| json!(cn(c))).collect()),
    );

    // --- connectionStatus ---------------------------------------------------
    let variant_pairs: &[(Option<bool>, Option<&str>)] = &[
        (Some(false), Some("active")),
        (Some(false), Some("error")),
        (Some(true), Some("active")),
        (Some(true), Some("success")),
        (None, Some("success")),
        (None, Some("error")),
        (Some(true), Some("expired")),
        (Some(true), Some("unavailable")),
        (Some(true), None),
        (Some(true), Some("unknown")),
        (Some(true), Some("")),
        (None, Some("active")),
    ];
    let variants: Vec<Value> = variant_pairs
        .iter()
        .map(|(a, s)| json!(get_status_variant(*a, *s)))
        .collect();

    let deactivated_cases = vec![
        json!([]),
        // JS `null` and JS `undefined` — both empty here.
        Value::Null,
        Value::Null,
        json!([
            {"provider": "aws", "isActive": true},
            {"provider": "gh", "isActive": false}
        ]),
        json!([
            {"provider": "gh", "isActive": false},
            {"provider": "gh", "isActive": true}
        ]),
        json!([{"provider": "gh"}]),
        json!([{"isActive": false}, {"provider": "gh", "isActive": false}]),
        json!([
            {"provider": "", "isActive": false},
            {"provider": 0, "isActive": false},
            {"provider": null, "isActive": false}
        ]),
        json!([
            {"provider": "z", "isActive": false},
            {"provider": "a", "isActive": false},
            {"provider": "z", "isActive": false}
        ]),
        json!([
            {"provider": "a", "isActive": false},
            {"provider": "b"},
            {"provider": "a", "isActive": false}
        ]),
        json!([{"provider": "a", "isActive": null}]),
        json!([
            {"provider": "A", "isActive": false},
            {"provider": "a", "isActive": false}
        ]),
    ];
    // `Value::Null` stands for the JS `null`/`undefined` inputs, which both take
    // the `connections || []` fallback.
    let deactivated: Vec<Value> = deactivated_cases
        .iter()
        .map(|c| {
            let input = if c.is_null() { None } else { Some(c) };
            json!(get_deactivated_provider_ids(input))
        })
        .collect();

    out.insert(
        "connectionStatus".into(),
        json!({ "variants": variants, "deactivated": deactivated }),
    );

    // --- clineAuth ----------------------------------------------------------
    // The crosscheck passes the live process values so this stays an oracle
    // rather than a copy of a hardcoded expectation.
    let env_var = |key: &str| std::env::var(key).unwrap_or_default();
    let app_version = env_var("CLINE_APP_VERSION");
    let platform = env_var("CLINE_PLATFORM");
    let node_version = env_var("CLINE_NODE_VERSION");
    let cline_env = ClineEnv {
        app_version: &app_version,
        platform: &platform,
        node_version: &node_version,
    };
    let tokens: Vec<Option<&str>> = vec![
        None,
        None, // JS null — folded into `undefined` by the token contract
        Some(""),
        Some("   "),
        Some(" clp_abc "),
        Some("plain"),
        Some("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig"),
        Some("workos:eyJabc.def"),
        Some("WorkOS:eyJabc.def"),
        Some("eyJabc"),
        Some("eyJ.abc"),
        Some("xeyJabc.def"),
        Some("eyJ!abc.def"),
    ];
    let extra_cases: Vec<Vec<(String, String)>> = vec![
        vec![],
        vec![
            ("X-Title".into(), "custom".into()),
            ("Accept".into(), "application/json".into()),
        ],
        vec![("Authorization".into(), "Bearer old".into())],
        vec![("X-PLATFORM".into(), "overridden".into())],
    ];
    out.insert(
        "clineAuth".into(),
        json!({
            "tokens": tokens.iter().map(|t| json!(get_cline_access_token(*t))).collect::<Vec<_>>(),
            "authHeaders": tokens
                .iter()
                .map(|t| json!(get_cline_authorization_header(*t)))
                .collect::<Vec<_>>(),
            "headers": (0..tokens.len().min(extra_cases.len()))
                .map(|i| json!(build_cline_headers(tokens[i], &extra_cases[i], cline_env)))
                .collect::<Vec<_>>(),
            "headersNoToken": build_cline_headers(None, &[], cline_env),
        }),
    );

    // --- src/shared/utils/index.js ------------------------------------------
    let error_code_cases: Vec<Option<&str>> = vec![
        None, // JS undefined
        None, // JS null
        Some(""),
        Some("HTTP 429"),
        Some("1500 503"),
        Some("no code"),
        Some("x401y"),
        Some("x 401 y"),
        Some("(503)"),
        Some("401abc"),
        Some("abc401"),
        Some("a_401"),
        Some("status: 500 and 404"),
        Some("Rate limit exceeded for 429 requests"),
    ];
    const NOW: i64 = 1_700_000_000_000;
    let offsets: [i64; 8] = [
        0,
        59_999,
        60_000,
        59 * 60_000,
        60 * 60_000,
        23 * 3_600_000,
        24 * 3_600_000,
        30 * 86_400_000,
    ];
    out.insert(
        "sharedIndex".into(),
        json!({
            "errorCodes": error_code_cases
                .iter()
                .map(|c| json!(get_error_code(*c)))
                .collect::<Vec<_>>(),
            "relativeTime": offsets
                .iter()
                .map(|ms| json!(get_relative_time(NOW, Some("iso"), Some(NOW - ms))))
                .collect::<Vec<_>>(),
            "relativeTimeNan": get_relative_time(NOW, Some("bogus"), None),
            "relativeTimeFalsy": [
                get_relative_time(NOW, Some(""), Some(NOW)),
                get_relative_time(NOW, None, Some(NOW)),
                get_relative_time(NOW, None, Some(NOW)),
            ],
        }),
    );

    let _ = sse_headers(&[]);

    // --- sessionManager (ADR-060) ------------------------------------------
    // One stubbed uuid/clock for the whole sequence, so the JS side can replay
    // the same script: `randomUUID` → `UUID`, `Date.now` → `NOW`.
    const UUID: &str = "11111111-2222-4333-8444-555555555555";
    let mut store = SessionStore::new();

    let header_cases: Vec<(Value, Value, &str)> = vec![
        (
            json!({"x-session-id": "  h1  ", "x-client-request-id": "r1"}),
            json!({}),
            "",
        ),
        (
            json!({"X-Session-Id": "h1", "x-client-request-id": "r1"}),
            json!({}),
            "",
        ),
        (
            json!({"x-claude-code-session-id": "cc1", "x-session-id": "s1"}),
            json!({}),
            "",
        ),
        (
            json!({}),
            json!({"metadata": {"user_id": "user_x_session_0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"}}),
            "",
        ),
        (
            json!({}),
            json!({"metadata": {"user_id": "{\"session_id\":\"abc\"}"}}),
            "",
        ),
        (json!({}), json!({"metadata": {"user_id": "plain"}}), ""),
        (json!({}), json!({"metadata": {"user_id": "plain"}}), "kiro"),
        (
            json!({}),
            json!({"requestId": "agent/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/2"}),
            "",
        ),
        (json!({}), json!({"request": {"sessionId": 0}}), ""),
        (json!({}), json!({"request": {"sessionId": ""}}), ""),
        (json!({"x-client-request-id": "r1"}), json!({}), ""),
        (json!({"x-client-request-id": "r1"}), json!({}), "kiro"),
        (
            json!({}),
            json!({"prompt_cache_key": "pk", "session_id": "s"}),
            "",
        ),
        (
            json!({}),
            json!({"session_id": "s", "conversation_id": "c"}),
            "",
        ),
        (json!({}), json!({"conversation_id": "  c  "}), ""),
        (json!({}), json!({"prompt_cache_key": ""}), ""),
    ];
    out.insert(
        "sessionClient".into(),
        Value::Array(
            header_cases
                .iter()
                .map(|(headers, body, scope)| {
                    json!(extract_client_session_id(Some(headers), body, scope))
                })
                .collect(),
        ),
    );

    let text_cases: Vec<Value> = vec![
        json!({"messages": [{"role": "assistant", "content": "a".repeat(60)}]}),
        json!({"messages": [{"role": "assistant", "content": "x".repeat(80)}, {"role": "assistant", "content": "yyyy"}]}),
        json!({"input": [{"role": "assistant", "content": [{"text": "ab"}, {"output": "cd"}, {"text": ""}]}]}),
        json!({"messages": [{"role": "user", "content": "nope"}]}),
        json!({"messages": [{"role": "assistant", "content": [{"text": 5}]}]}),
    ];
    // Observable proxy for "the assistant-text branch fired": that store is
    // keyed on `sha16(scope:text)` alone, so two different connectionIds yield
    // the SAME id, while the per-connection fallback yields two different ones.
    let assistant_probe: Vec<Value> = text_cases
        .iter()
        .map(|body| {
            let mut a = SessionStore::new();
            let mut b = SessionStore::new();
            let first = a.resolve_session_identity(None, body, Some("t1"), None, "", NOW, UUID);
            let second = b.resolve_session_identity(None, body, Some("t2"), None, "", NOW, UUID);
            json!({
                "text": accumulate_assistant_text(body),
                "sameAcrossConnections": first.session_id == second.session_id,
            })
        })
        .collect();
    out.insert("sessionAssistantText".into(), Value::Array(assistant_probe));

    // Scripted identity resolution against one store, in call order.
    let mut identity_script = Vec::new();
    type IdentityCase<'a> = (Value, Value, Option<&'a str>, Option<&'a str>, &'a str);
    let identity_cases: Vec<IdentityCase> = vec![
        (
            json!({}),
            json!({"prompt_cache_key": "pk"}),
            Some("conn"),
            None,
            "",
        ),
        (
            json!({}),
            json!({"messages": [{"role": "assistant", "content": "a".repeat(60)}]}),
            Some("conn"),
            None,
            "",
        ),
        (json!({}), json!({}), Some("conn"), Some(" ws "), ""),
        (json!({}), json!({}), Some("conn"), None, "kiro"),
        (json!({}), json!({}), Some("conn"), None, ""),
        (json!({}), json!({}), Some("conn"), None, ""),
        (json!({}), json!({}), None, None, ""),
        (json!({}), json!({}), Some("conn2"), None, ""),
    ];
    for (headers, body, connection, workspace, scope) in &identity_cases {
        let id = store.resolve_session_identity(
            Some(headers),
            body,
            *connection,
            *workspace,
            scope,
            NOW,
            UUID,
        );
        identity_script.push(json!({
            "sessionId": id.session_id,
            "ephemeral": id.ephemeral,
            "sizes": { "runtime": store.sizes().0, "assistant": store.sizes().1 },
        }));
    }
    out.insert("sessionIdentity".into(), Value::Array(identity_script));

    let mut continuation_script = Vec::new();
    for (session, connection, scope, ephemeral) in [
        (Some("s"), Some("c"), "", false),
        (Some("s"), Some("c"), "", false),
        (Some("t"), Some("c"), "", false),
        (Some("s"), Some("c"), "", true),
        (None, None, "kiro", false),
    ] {
        continuation_script.push(json!(
            store.resolve_continuation_id(session, connection, scope, ephemeral, UUID,)
        ));
    }
    out.insert(
        "sessionContinuation".into(),
        Value::Array(continuation_script),
    );

    out.insert(
        "sessionNumeric".into(),
        Value::Array(
            ["123", "-123", "abc", "  ", "😀", "0"]
                .iter()
                .map(|s| json!(to_numeric_session_id(s)))
                .collect(),
        ),
    );

    out.insert(
        "sessionBinaryId".into(),
        json!(generate_binary_style_id(UUID, NOW)),
    );

    // Size cap and TTL sweep on a fresh store.
    let mut cap_store = SessionStore::new();
    for i in 0..1002 {
        cap_store.derive_session_id(Some(&format!("c{i}")), i as i64, UUID);
    }
    // Only the cap is oracle-able: the TTL sweep runs on a private interval in
    // the source and is covered by the crate's unit test instead.
    out.insert(
        "sessionEviction".into(),
        json!({ "afterCap": cap_store.sizes().0 }),
    );

    // --- geminiLongDecode pure half (ADR-061) -------------------------------
    let usage_pairs: Vec<(Value, Option<Value>)> = vec![
        (
            json!({"promptTokenCount": 5}),
            Some(json!({"promptTokenCount": 2, "candidatesTokenCount": 3, "model": "m"})),
        ),
        (
            json!({"promptTokenCount": null}),
            Some(json!({"promptTokenCount": 2})),
        ),
        (
            json!({"promptTokenCount": 5}),
            Some(json!({"promptTokenCount": "x"})),
        ),
        (json!({"n": "3"}), Some(json!({"n": 2}))),
        (json!({}), Some(json!({"a": 1.5, "b": 0.25}))),
        (json!({"a": 1}), None),
        (json!({"a": 1}), Some(json!(5))),
    ];
    out.insert(
        "geminiUsage".into(),
        Value::Array(
            usage_pairs
                .iter()
                .map(|(total, usage)| add_gemini_usage(total, usage.as_ref()))
                .collect(),
        ),
    );

    let wants_cases: Vec<(Option<&str>, Option<&str>, Option<Value>)> = vec![
        (
            Some("openai"),
            Some("gpt-5.5"),
            Some(json!({"maxOutputTokens": 70000})),
        ),
        (
            Some("openai"),
            Some("gemini-3-pro"),
            Some(json!({"maxOutputTokens": 70000})),
        ),
        (
            Some("openai"),
            Some("gemini-3-pro"),
            Some(json!({"maxOutputTokens": "70000"})),
        ),
        (
            Some("openai"),
            Some("gemini-3-pro"),
            Some(json!({"maxOutputTokens": "abc"})),
        ),
        (
            Some("openai"),
            Some("gemini-3-pro"),
            Some(json!({"maxOutputTokens": 65536})),
        ),
        (
            Some("openai"),
            Some("gemini-3-pro"),
            Some(json!({"maxOutputTokens": 65537})),
        ),
        (Some("openai"), Some("gemini-3-pro"), None),
        (None, None, Some(json!({"maxOutputTokens": 1e9}))),
    ];
    out.insert(
        "geminiWants".into(),
        Value::Array(
            wants_cases
                .iter()
                .map(|(provider, model, cfg)| {
                    json!(wants_gemini_long_decode(*provider, *model, cfg.as_ref()))
                })
                .collect(),
        ),
    );
    out.insert(
        "geminiSupports".into(),
        Value::Array(
            [
                (Some("openai"), Some("gpt-5.5")),
                (None, None),
                (Some(""), Some("")),
            ]
            .iter()
            .map(|(p, m)| json!(supports_gemini_long_decode(*p, *m)))
            .collect(),
        ),
    );

    // --- kiroSessionReplay (ADR-062) ---------------------------------------
    // A scripted sequence against one store, in call order. The JS side replays
    // the same steps after `clearKiroSessionReplayStore()`.
    type ReplayStep<'a> = (
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        Value,
        Value,
    );
    let replay_steps: Vec<ReplayStep> = vec![
        (
            Some("conv"),
            Some("conn"),
            Some("m1"),
            "sys",
            json!([{"userInputMessage": {"content": "hi"}}, {"assistantResponseMessage": {"content": "ok"}}]),
            json!({"userInputMessage": {"content": "next"}}),
        ),
        (
            Some("conv"),
            Some("conn"),
            Some("m1"),
            "sys",
            json!([{"userInputMessage": {"content": "changed"}}, {"assistantResponseMessage": {"content": "a"}}]),
            json!({"userInputMessage": {"content": "third"}}),
        ),
        (
            Some("conv"),
            Some("conn"),
            Some("m2"),
            "sys",
            json!([{"userInputMessage": {"content": "changed2"}}]),
            json!({"userInputMessage": {"content": "fourth"}}),
        ),
        (
            Some("conv"),
            Some("conn"),
            Some("m1"),
            "other",
            json!([{"userInputMessage": {"content": "changed3"}}]),
            json!({"userInputMessage": {"content": "fifth"}}),
        ),
        (
            Some("conv2"),
            Some("conn"),
            Some("m1"),
            "sys",
            json!([{"userInputMessage": {"content": "r", "userInputMessageContext": {"toolResults": [{"x": 1}]}}}]),
            json!({"userInputMessage": {"content": "n"}}),
        ),
        (
            Some("conv3"),
            Some("conn"),
            Some("m1"),
            "sys",
            json!([]),
            json!({"userInputMessage": {"content": "solo"}}),
        ),
        (
            None,
            Some("conn"),
            Some("m1"),
            "sys",
            json!([{"userInputMessage": {"content": "hi"}}]),
            json!({"userInputMessage": {"content": "n"}}),
        ),
        (
            Some("conv4"),
            Some("conn"),
            Some("m1"),
            "sys",
            json!([{"userInputMessage": {"content": "hi"}, "x": 1}]),
            json!({"userInputMessage": {"content": "n", "modelId": "client"}}),
        ),
    ];
    let mut replay_store = KiroSessionStore::new();
    let mut replay_out = Vec::new();
    let mut replay_sizes = Vec::new();
    for (conversation, connection, model, system, history, current) in &replay_steps {
        let input = KiroReplayInput {
            conversation_id: *conversation,
            connection_id: *connection,
            model_id: *model,
            system_prompt: system,
            content_prefix: "TIME",
            current_content_prefix: "NOW",
            history: history.as_array().cloned().unwrap_or_default(),
            current_message: Some(current.clone()),
        };
        let out = replay_store.apply(&input, NOW);
        replay_out.push(json!({
            "history": out.history,
            "currentMessage": out.current_message,
            "replayed": out.replayed,
        }));
        replay_sizes.push(json!(replay_store.len()));
    }
    out.insert(
        "kiroReplay".into(),
        json!({ "results": replay_out, "sizes": replay_sizes }),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
