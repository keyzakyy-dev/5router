//! Emits every Cluster 1a table as JSON so `tests/compat/config-crosscheck.mjs`
//! can compare it against the live JS modules. Read-only; no arguments.
//!
//!   cargo run -q -p config-core --example emit

use config_core::tts::{build_tts_provider_models, tts_provider, GOOGLE_TTS_LANGUAGES};
use config_core::*;
use serde_json::{json, Value};

/// JS `String.prototype.length`: UTF-16 code units (R3).
fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn voices(list: &[tts::Voice]) -> Value {
    Value::Array(list.iter().map(tts::Voice::to_json).collect())
}

fn main() {
    let providers: Vec<Value> = config_core::tts::TTS_PROVIDERS
        .iter()
        .map(|p| {
            let mut o = serde_json::Map::new();
            o.insert("name".into(), json!(p.name));
            if !p.models.is_empty() {
                o.insert("models".into(), voices(p.models));
            }
            if !p.defaults.is_empty() {
                o.insert("defaults".into(), voices(p.defaults));
            }
            if !p.voices.is_empty() {
                let v: serde_json::Map<String, Value> = p
                    .voices
                    .iter()
                    .map(|(m, list)| ((*m).to_string(), voices(list)))
                    .collect();
                o.insert("voices".into(), Value::Object(v));
            }
            if !p.all_voices.is_empty() {
                o.insert("allVoices".into(), voices(p.all_voices));
            }
            Value::Object(o)
        })
        .collect();

    let mut out_obj: serde_json::Map<String, Value> = match json!({
        "aws": {
            "sigv4Algorithm": AWS_SIGV4_ALGORITHM,
            "credentialModeStatic": AWS_CREDENTIAL_MODE_STATIC,
            "credentialModeProfile": AWS_CREDENTIAL_MODE_PROFILE,
            "refreshLeadMs": AWS_CREDENTIAL_REFRESH_LEAD_MS,
            "noExpiryTtlMs": AWS_CREDENTIAL_NO_EXPIRY_TTL_MS,
            "resolveTimeoutMs": AWS_CREDENTIAL_RESOLVE_TIMEOUT_MS,
            "providersModule": AWS_CREDENTIAL_PROVIDERS_MODULE,
            "bedrock": {
                "service": BEDROCK_SERVICE,
                "defaultRegion": BEDROCK_DEFAULT_REGION,
                "anthropicVersion": BEDROCK_ANTHROPIC_VERSION,
                "streamPath": BEDROCK_STREAM_PATH,
                "invokePath": BEDROCK_INVOKE_PATH,
                "chunkEventName": BEDROCK_CHUNK_EVENT_NAME,
                "terminalEventType": BEDROCK_TERMINAL_EVENT_TYPE,
                "probePath": BEDROCK_PROBE_PATH,
                "probeTimeoutMs": BEDROCK_PROBE_TIMEOUT_MS,
                "errorTypeHeader": BEDROCK_ERROR_TYPE_HEADER,
                "accessDeniedErrorType": BEDROCK_ACCESS_DENIED_ERROR_TYPE,
                "claudeHint": BEDROCK_HINT_CLAUDE,
                "openaiHint": BEDROCK_HINT_OPENAI,
            },
            "eventstream": {
                "maxMessageBytes": AWS_EVENTSTREAM_MAX_MESSAGE_BYTES,
                "maxHeadersBytes": AWS_EVENTSTREAM_MAX_HEADERS_BYTES,
            },
            "regionCases": REGION_CASES.iter().map(|s| json!({"input": s, "valid": is_valid_aws_region(s)})).collect::<Vec<_>>(),
            "profileCases": PROFILE_CASES.iter().map(|s| json!({"input": s, "valid": is_valid_aws_profile(s)})).collect::<Vec<_>>(),
            "familyCases": FAMILY_CASES.iter().map(|s| json!({
                "input": s,
                "claude": is_bedrock_claude_model(s),
                "openai": is_bedrock_openai_model(s),
            })).collect::<Vec<_>>(),
        },
        "kiro": {
            "ideVersion": KIRO_IDE_VERSION,
            "sdkVersion": KIRO_SDK_VERSION,
            "agentOs": KIRO_AGENT_OS,
            "agentOsVersion": KIRO_AGENT_OS_VERSION,
            "nodeVersion": KIRO_NODE_VERSION,
            "streaming": {"api": KIRO_SDK_STREAMING.api, "metrics": KIRO_SDK_STREAMING.metrics},
            "runtime": {"api": KIRO_SDK_RUNTIME.api, "metrics": KIRO_SDK_RUNTIME.metrics},
        },
        "media": {
            "maxImageBytes": MAX_IMAGE_BYTES,
            "fetchTimeoutMs": FETCH_TIMEOUT_MS,
            "signatures": IMAGE_SIGNATURES.iter().map(|s| json!({
                "sig": s.sig, "offset": s.offset, "mime": s.mime,
                "verifyWebp": s.verify_webp,
            })).collect::<Vec<_>>(),
            "blockedHosts": BLOCKED_HOSTS,
        },
        "modelInfo": {
            "default": {"types": get_model_info(None).types, "contextWindow": get_model_info(None).context_window},
        },
        "ollama": ollama_tags_json(),
        "googleTtsLanguages": GOOGLE_TTS_LANGUAGES.iter().map(tts::Voice::to_json).collect::<Vec<_>>(),
        "ttsProviders": providers,
        "buildTtsKeys": build_tts_provider_models().keys().cloned().collect::<Vec<_>>(),
        "ttsVoicesFor": {
            "openai/tts-1": get_tts_voices_for_model("openai", "tts-1").map(voices),
            "gemini/unknown": get_tts_voices_for_model("gemini", "unknown-model").map(voices),
            "elevenlabs/eleven_v4": get_tts_voices_for_model("elevenlabs", "eleven_v4").map(voices),
            "nope/x": get_tts_voices_for_model("nope", "x").map(voices),
        },
        // The full strings, not just lengths: a length matches while a character
        // differs. `codexUtf16Length` is emitted as well because JS `.length`
        // counts UTF-16 units, not bytes (R3) — the text carries 13 non-ASCII
        // characters, so a byte count would land 26 short of the JS value.
        "instructions": {
            "codex": CODEX_DEFAULT_INSTRUCTIONS,
            "codexUtf16Length": utf16_len(CODEX_DEFAULT_INSTRUCTIONS),
            "codexBytes": CODEX_DEFAULT_INSTRUCTIONS.len(),
            "claudeSig": DEFAULT_THINKING_CLAUDE_SIGNATURE,
            "agSig": DEFAULT_THINKING_AG_SIGNATURE,
            "vertexSig": DEFAULT_THINKING_VERTEX_SIGNATURE,
            "geminiCliSig": DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
            "text": DEFAULT_THINKING_TEXT,
        },
        "ttsProviderLookup": tts_provider("openai").map(|p| p.name),
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    };

    // --- patterns.rs ------------------------------------------------------
    // Probe set for `matchPattern`: hand-picked edges plus real model ids. The
    // capability patterns themselves are enumerated by the crosscheck, which
    // reads them from the live JS module, so they are not duplicated here.
    let pattern_pairs: Vec<(&str, &str)> = vec![
        ("", ""),
        ("", "x"),
        ("*", ""),
        ("*", "x"),
        ("**", "x"),
        ("***", "zzz"),
        ("*", "*"),
        ("abc", "abcd"),
        ("abc", "xabc"),
        ("*a*b*", "xxayybzz"),
        ("a**b", "ab"),
        ("a.b", "a.b"),
        ("a.b", "axb"),
        ("*.*", "a.b"),
        ("*(*", "a(b"),
        ("*[*", "a[b"),
        ("*?*", "a?b"),
        ("*+*", "a+b"),
        ("*^*", "a^b"),
        ("*$*", "a$b"),
        ("*|*", "a|b"),
        (r"*\\*", r"a\\b"),
        ("*{*", "a{b"),
        ("*}*", "a}b"),
        ("*-*", "a-b"),
        ("*]*", "a]b"),
        ("*", "a\nb"),
        ("*", "a\rb"),
        ("*", "a\u{2028}b"),
        ("*", "a\u{2029}b"),
        ("*", "a\tb"),
        ("*", "a\u{000b}b"),
        ("*", "a\u{000c}b"),
        ("*", "a\u{0000}b"),
        ("A", "a"),
        ("Ä", "ä"),
        ("Å", "å"),
        ("I", "i"),
        ("Σ", "σ"),
        ("Σ", "ς"),
        ("ǅ", "ǆ"),
        ("ſ", "s"),
        ("s", "ſ"),
        ("ß", "SS"),
        ("ß", "ß"),
        ("İ", "i"),
        ("*😀*", "x😀y"),
        ("*minimax*", "MiniMax-M3"),
        ("*glm-5.3*", "zai-org/glm-5.3"),
        ("*claude*opus-5*", "claude-opus-5-5"),
        ("*gemini-4-neon*", "Gemini-4-Neon"),
        ("*gpt-5.6-sol*", "openai/gpt-5.6-sol"),
    ];
    let gemini_rows: Vec<Value> = [
        "gemini-4",
        "gemini-4-hydrogen",
        "gemini-4.1",
        "gemini-4-neon",
        "google/gemini-4",
        "GEMINI-4",
        "gemini-40",
        "gemini-4x",
        "gemini-4_",
        "xgemini-4",
        "gemini-3",
        "",
    ]
    .iter()
    .map(|m| json!({"model": m, "isGemini4": is_gemini_4_model(Some(m))}))
    .chain(std::iter::once(
        json!({"model": null, "isGemini4": is_gemini_4_model(None)}),
    ))
    .collect();

    let mut kinds: Vec<&str> = SERVICE_KINDS.to_vec();
    kind_extras(&mut kinds);
    let kind_rows: Vec<Value> = kinds
        .iter()
        .map(|k| {
            json!({
                "kind": k,
                "delta": capabilities_from_service_kind(k)
                    .map(|d| d.iter().map(|(n, v)| json!([n, v])).collect::<Vec<_>>()),
            })
        })
        .collect();

    out_obj.insert(
        "patterns".to_string(),
        json!({
            "matchPattern": pattern_pairs
                .iter()
                .map(|(p, m)| json!({
                    "pattern": p,
                    "model": m,
                    "match": match_pattern(p, m),
                }))
                .collect::<Vec<_>>(),
            "gemini4": gemini_rows,
            "serviceKinds": kind_rows,
        }),
    );
    // --- capabilities tables (generated types, not `Value` fixtures) ---------
    let mut cap_tables = serde_json::Map::new();
    cap_tables.insert(
        "default".to_string(),
        row_to_json(config_core::capabilities_generated::DEFAULT_CAPABILITIES),
    );
    cap_tables.insert(
        "model".to_string(),
        Value::Array(
            config_core::capabilities_generated::MODEL_CAPABILITIES
                .iter()
                .map(|(name, fields)| json!([name, row_to_json(fields)]))
                .collect(),
        ),
    );
    cap_tables.insert(
        "provider".to_string(),
        Value::Array(
            config_core::capabilities_generated::PROVIDER_CAPABILITIES
                .iter()
                .map(|(provider, model, fields)| json!([provider, model, row_to_json(fields)]))
                .collect(),
        ),
    );
    cap_tables.insert(
        "pattern".to_string(),
        Value::Array(
            config_core::capabilities_generated::PATTERN_CAPABILITIES
                .iter()
                .map(|(pattern, fields)| json!([pattern, row_to_json(fields)]))
                .collect(),
        ),
    );
    out_obj.insert("capabilityTables".into(), Value::Object(cap_tables));

    // --- vision.rs --------------------------------------------------------
    // Ids come from the live tables on the JS side; here only the explicit
    // edge cases are listed, plus a sweep over real model ids below.
    let vision_probes: Vec<&str> = vec![
        "",
        "qwen3-vl-plus",
        "glm-4.6v",
        "glm-5v-turbo",
        "gpt-4v",
        "deepseek-v4-flash-vision-exp",
        "123-vision",
        "vision-",
        "-vision",
        "foo:vision",
        "foo.vision.bar",
        "vision-embed",
        "myvisionmodel",
        "GLM-4.6V",
        "Qwen3-VL-Plus",
        "IMAGE-GEN",
        "foo-image-bar",
        "my-img-model",
        "x:img:y",
        "stable-image",
        "gen1_image",
        "nanobanana",
        "imagine-x",
        "text-embed-3",
        "bge-rerank",
        "llama-guard-3",
        "omni-moderation-latest",
        "whisper-1",
        "speech-x",
        "audio-x",
        "stt-x",
        "tts-x",
        "t2v-model",
        "sdxl-turbo",
        "flux-pro",
        "llava-1.6",
        "pixtral-12b",
        "minicpm-v-2.6",
        "idefics-2",
        "fuyu-8b",
        "claude-opus-4.8",
        "gpt-4o",
        "ſ-vision",
        "ſ",
        "K-vision",
        "Σ-vision",
    ];
    let mut vision_rows: Vec<Value> = vision_probes
        .iter()
        .map(|m| json!({"model": m, "vision": looks_like_vision_model(Some(m))}))
        .collect();
    vision_rows.push(json!({"model": null, "vision": looks_like_vision_model(None)}));
    out_obj.insert("vision".into(), Value::Array(vision_rows));

    // --- capabilities::refine ---------------------------------------------
    // Each case is (name, base row fields or null, model, modalities, limits).
    // `base` is a *table row*, resolved with `Caps::from_fields`, so the
    // crosscheck can use the same row on the JS side.
    type RefineCase = (
        &'static str,
        Option<config_core::capabilities::Fields>,
        &'static str,
        Option<Value>,
        Option<Value>,
    );
    let refine_cases: Vec<RefineCase> = vec![
        ("noCatalogPlain", None, "zz-plain", None, None),
        ("noCatalogHeuristic", None, "zz-vision-only", None, None),
        (
            "modalitiesStrictTrue",
            None,
            "zz-model",
            Some(json!({"vision": true, "pdf": "true", "audioInput": 1, "videoInput": null})),
            None,
        ),
        (
            "limitsStringAndFloat",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": "50000", "maxOutput": 123.5})),
        ),
        (
            "limitsZero",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": 0})),
        ),
        (
            "limitsNegative",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": -1})),
        ),
        (
            "limitsNaN",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": "abc"})),
        ),
        (
            "limitsBool",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": true})),
        ),
        (
            "limitsNull",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": null})),
        ),
        (
            "limitsOne",
            None,
            "zz-model",
            None,
            Some(json!({"contextWindow": 1})),
        ),
        (
            "catalogVisionPlusHeuristic",
            None,
            "zz-vision-only",
            Some(json!({"vision": true})),
            None,
        ),
    ];

    // Two cases where the base is a **real generated row**, which is the only
    // shape `refine` ever receives in production besides `null`. The model id
    // used here is one whose table row that is, so the JS oracle
    // (`getCapabilitiesForModel`) reaches `refine` with the same base.
    let mut refine_cases = refine_cases;
    refine_cases.push((
        "modalitiesFalseOnVisionRow",
        Some(
            config_core::capabilities_generated::MODEL_CAPABILITIES
                .iter()
                .find(|(n, _)| *n == "sensenova-6.8-flash-lite")
                .map(|(_, f)| *f)
                .expect("row present"),
        ),
        "sensenova-6.8-flash-lite",
        Some(json!({"vision": false, "pdf": false})),
        None,
    ));
    refine_cases.push((
        "extrasSurviveOnRealRow",
        Some(
            config_core::capabilities_generated::MODEL_CAPABILITIES
                .iter()
                .find(|(n, _)| *n == "claude-sonnet-5.5")
                .map(|(_, f)| *f)
                .expect("row present"),
        ),
        "claude-sonnet-5.5",
        Some(json!({"vision": true})),
        Some(json!({"contextWindow": 999})),
    ));
    struct CaseCatalog {
        modalities: Option<Value>,
        limits: Option<Value>,
    }
    impl config_core::capabilities::CatalogSource for CaseCatalog {
        fn modalities(&self, _p: Option<&str>, _m: &str) -> Option<Value> {
            self.modalities.clone()
        }
        fn limits(&self, _p: Option<&str>, _m: &str) -> Option<Value> {
            self.limits.clone()
        }
    }
    let refine_rows: Vec<Value> = refine_cases
        .iter()
        .map(|(name, fields, model, modalities, limits)| {
            let base = fields.map(config_core::capabilities::Caps::from_fields);
            let catalog = CaseCatalog {
                modalities: modalities.clone(),
                limits: limits.clone(),
            };
            let has_catalog = modalities.is_some() || limits.is_some();
            let got = config_core::capabilities::refine(
                base.as_ref(),
                Some("acme"),
                model,
                if has_catalog { Some(&catalog) } else { None },
            );
            json!({
                "name": name,
                "model": model,
                "hasCatalog": has_catalog,
                "modalities": modalities,
                "limits": limits,
                "result": got.to_json(),
            })
        })
        .collect();
    out_obj.insert("refine".into(), Value::Array(refine_rows));

    // --- is_command_code_text_only ----------------------------------------
    // Every denylisted id plus the audited negatives. The JS oracle is
    // `getCapabilitiesForModel("commandcode", m).vision`, which only reaches the
    // helper on the fallback path — `claude-haiku-5-5` is the one table entry and
    // is excluded here because its row would mask the helper.
    let mut cc_probes: Vec<String> = config_core::patterns::COMMANDCODE_TEXT_ONLY
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for extra in [
        "glm-5",
        "vendor/glm-5",
        "x/y/deepseek-v4-pro",
        "deepseek-v4-pro",
        "ZAI-ORG/GLM-5.3",
        "DEEPSEEK/DEEPSEEK-V4-PRO",
        "glm-5.3",
        "zai-org/glm-5.3",
        "minimax/minimax-m2.7-free",
        "hy3x",
        "xhy3",
        "x/hy3",
        "glm-5.3x",
        "qwen3-vl-plus",
        "",
        "claude-haiku-5-5",
    ] {
        cc_probes.push(extra.to_string());
    }
    let cc_rows: Vec<Value> = cc_probes
        .iter()
        .map(|m| {
            json!({
                "model": m,
                "textOnly": config_core::patterns::is_command_code_text_only(Some(m)),
            })
        })
        .chain(std::iter::once(json!({
            "model": null,
            "textOnly": config_core::patterns::is_command_code_text_only(None),
        })))
        .collect();
    out_obj.insert("commandcode".into(), Value::Array(cc_rows));

    // --- MODEL_CAPABILITIES / PROVIDER_CAPABILITIES lookup ----------------
    // The oracle is the exact table read, not `getCapabilitiesForModel` (which
    // adds refine, baseModel and pattern fallback).
    let mut model_lookup: Vec<Value> = config_core::capabilities_generated::MODEL_CAPABILITIES
        .iter()
        .map(|(name, fields)| {
            let hit = config_core::capabilities::model_row(name);
            json!({
                "model": name,
                "hit": hit.is_some(),
                "fieldsMatchSource": hit == Some(*fields),
            })
        })
        .collect();
    for probe in [
        "Claude-Opus-4.8",
        "anthropic/claude-opus-4.8",
        "",
        "toString",
        "valueOf",
        "constructor",
        "__proto__",
        "no-such-model",
    ] {
        model_lookup.push(json!({
            "model": probe,
            "hit": config_core::capabilities::model_row(probe).is_some(),
            "fieldsMatchSource": null,
        }));
    }
    out_obj.insert("modelLookup".into(), Value::Array(model_lookup));

    let provider_lookup: Vec<Value> = config_core::capabilities_generated::PROVIDER_CAPABILITIES
        .iter()
        .map(|(provider, model, fields)| {
            let hit = config_core::capabilities::provider_model_row(provider, model);
            json!({
                "provider": provider,
                "model": model,
                "hit": hit.is_some(),
                "fieldsMatchSource": hit == Some(*fields),
            })
        })
        .collect();
    out_obj.insert("providerLookup".into(), Value::Array(provider_lookup));

    // --- base_model -------------------------------------------------------
    let base_probes: Vec<&str> = vec![
        "",
        "/",
        "a/",
        "/a",
        "a/b",
        "a/b/c",
        "a//b",
        "//",
        "///",
        "a//",
        "no-slash",
        "a b/c d",
        "/a/b/",
        "A/B",
        " vendor / model ",
        "anthropic/claude-opus-4.8",
        "vendor/deepseek-v4-pro",
    ];
    // --- pattern selection -------------------------------------------------
    // Oracle: the same ordered loop, with `PATTERN_CAPABILITIES` entries printed
    // as their pattern string so the chosen index can be compared.
    let pattern_probes: Vec<&str> = vec![
        "claude-3-opus",
        "vendor/claude-3-opus",
        "claude-opus-4.8",
        "claude-vendor/gpt-4o",
        "vendor/gpt-4o",
        "gpt-4o",
        "gemini-4-host/claude-3-opus",
        "claude-host/gemini-4-hydrogen",
        "vendor/gemini-4-hydrogen",
        "gemini-4-hydrogen",
        "no-such-model-zzz",
        "",
    ];
    out_obj.insert(
        "patternSelection".into(),
        Value::Array(
            pattern_probes
                .iter()
                .map(|m| {
                    let base = config_core::capabilities::base_model(m);
                    let hit = config_core::capabilities::pattern_for_model(m, base);
                    json!({
                        "model": m,
                        "base": base,
                        "pattern": hit.map(|(p, _)| p),
                        "caps": hit.map(|(_, f)| row_to_json(f)),
                    })
                })
                .collect(),
        ),
    );

    out_obj.insert(
        "baseModel".into(),
        Value::Array(
            base_probes
                .iter()
                .map(|m| json!({"model": m, "base": config_core::capabilities::base_model(m)}))
                .collect(),
        ),
    );

    // --- capabilities::resolve_capabilities -------------------------------
    // Each case is (provider, model, catalog). The catalog is `None` (slot not
    // installed) or one of two fixed payloads the crosscheck rebuilds verbatim.
    // `provider: None` is JS `null`; `Some("")` is JS `""`. Models are listed
    // exactly because several cases turn on prototype names and vendor prefixes.
    #[derive(Clone, Copy)]
    enum Cat {
        Off,
        A,
        B,
    }
    // A: modalities that flip two fields, plus a numeric string and a float in
    // the limits — the raw values `refine` copies without coercing.
    // B: limits only, a plain integer, so a branch that skipped `refine` shows.
    fn cat_a() -> CaseCatalog {
        CaseCatalog {
            modalities: Some(json!({"vision": true, "pdf": "true"})),
            limits: Some(json!({"contextWindow": "50000", "maxOutput": 123.5})),
        }
    }
    fn cat_b() -> CaseCatalog {
        CaseCatalog {
            modalities: None,
            limits: Some(json!({"contextWindow": 999})),
        }
    }
    let resolve_cases: Vec<(&str, Option<&str>, Option<&str>, Cat)> = vec![
        // Falsy model: DEFAULT, no refine even with a catalog installed.
        ("falsyNull", Some("acme"), None, Cat::A),
        ("falsyEmpty", Some("acme"), Some(""), Cat::A),
        // commandcode/cmc ahead of the provider override.
        ("ccExact", Some("cmc"), Some("claude-haiku-5-5"), Cat::Off),
        (
            "ccExactWithCatalog",
            Some("cmc"),
            Some("claude-haiku-5-5"),
            Cat::A,
        ),
        (
            "ccBase",
            Some("commandcode"),
            Some("vendor/claude-haiku-5-5"),
            Cat::Off,
        ),
        ("ccFallback", Some("cmc"), Some("zz-model"), Cat::A),
        (
            "ccFallbackTextOnly",
            Some("cmc"),
            Some("zai-org/glm-5"),
            Cat::Off,
        ),
        (
            "ccFallbackTextOnlyBare",
            Some("cmc"),
            Some("glm-5"),
            Cat::Off,
        ),
        (
            "ccFallbackVision",
            Some("cmc"),
            Some("acme-vision"),
            Cat::Off,
        ),
        ("ccPrototype", Some("cmc"), Some("toString"), Cat::Off),
        (
            "ccPrototypeWithCatalog",
            Some("cmc"),
            Some("toString"),
            Cat::A,
        ),
        (
            "ccPrototypeBase",
            Some("cmc"),
            Some("vendor/valueOf"),
            Cat::Off,
        ),
        // Provider override: exact, base, then a miss that refines.
        (
            "providerExact",
            Some("mistral"),
            Some("mistral-large-4"),
            Cat::A,
        ),
        (
            "providerBase",
            Some("mistral"),
            Some("vendor/mistral-large-4"),
            Cat::A,
        ),
        (
            "providerMiss",
            Some("mistral"),
            Some("mistral-small"),
            Cat::A,
        ),
        ("providerPrototype", Some("codex"), Some("toString"), Cat::A),
        (
            "providerPrototypeBase",
            Some("codex"),
            Some("vendor/toString"),
            Cat::A,
        ),
        ("providerEmpty", Some(""), Some("zz-no-such-model"), Cat::B),
        // MODEL_CAPABILITIES: exact, base, and with the catalog overlay.
        ("modelExact", None, Some("claude-opus-4.8"), Cat::Off),
        (
            "modelExactWithCatalog",
            None,
            Some("claude-opus-4.8"),
            Cat::A,
        ),
        (
            "modelBase",
            None,
            Some("anthropic/claude-opus-4.8"),
            Cat::Off,
        ),
        (
            "modelBaseWithCatalog",
            None,
            Some("anthropic/claude-opus-4.8"),
            Cat::B,
        ),
        // Patterns: hit, and base/model matching different patterns.
        ("patternHit", None, Some("claude-3-opus"), Cat::Off),
        (
            "patternBaseVsModel",
            None,
            Some("claude-host/gemini-4-hydrogen"),
            Cat::Off,
        ),
        (
            "patternBaseVsModelReverse",
            None,
            Some("gemini-4-host/claude-3-opus"),
            Cat::Off,
        ),
        ("patternWithCatalog", None, Some("claude-3-opus"), Cat::B),
        // Floor: nothing matched, refine(null) with and without a catalog.
        ("floor", None, Some("zz-no-such-model"), Cat::Off),
        ("floorWithCatalog", None, Some("zz-no-such-model"), Cat::A),
        (
            "floorVisionHeuristic",
            None,
            Some("qwen3-vl-plus"),
            Cat::Off,
        ),
        // Prototype names with no provider: step 3's own read hits the
        // prototype, which for `refine` means a DEFAULT base plus the catalog.
        ("prototypeNoProvider", None, Some("toString"), Cat::A),
        (
            "prototypeNoProviderOff",
            None,
            Some("constructor"),
            Cat::Off,
        ),
    ];
    let resolver_rows: Vec<Value> = resolve_cases
        .iter()
        .map(|(name, provider, model, cat)| {
            let catalog = match cat {
                Cat::Off => None,
                Cat::A => Some(cat_a()),
                Cat::B => Some(cat_b()),
            };
            let got = config_core::capabilities::resolve_capabilities(
                *provider,
                *model,
                catalog.as_ref().map(|c| c as &dyn config_core::capabilities::CatalogSource),
            );
            let result = got.to_json();
            json!({
                "name": name,
                "provider": provider,
                "model": model,
                "catalog": match cat { Cat::Off => Value::Null, Cat::A => json!("a"), Cat::B => json!("b") },
                "result": result,
                // Key order is part of the contract.
                "keys": result.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
            })
        })
        .collect();
    out_obj.insert("resolver".into(), Value::Array(resolver_rows));

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out_obj)).expect("serialise")
    );
}

/// One generated table row as a JSON object, key order preserved.
fn row_to_json(fields: config_core::capabilities::Fields) -> Value {
    let mut m = serde_json::Map::new();
    for (key, value) in fields {
        m.insert((*key).to_string(), value.to_json());
    }
    Value::Object(m)
}

/// Inputs are fixed, small and listed here so the JS side can re-run the same
/// cases through the real regexes. Not derived from the Rust implementation.
pub const REGION_CASES: [&str; 12] = [
    "us-east-1",
    "ap-southeast-3",
    "eu-west-1",
    "a",
    "0",
    "US-EAST-1",
    "us_east_1",
    "-us-east-1",
    "us-east-1/x",
    "evil.com/x",
    "",
    "us-east-1 ",
];

pub const PROFILE_CASES: [&str; 10] = [
    "default",
    "my profile",
    "a@b+c.d%e:f-g",
    "_",
    "with/slash",
    "with\\backslash",
    "tab\there",
    "emoji🙂",
    "ü",
    "",
];

pub const FAMILY_CASES: [&str; 8] = [
    "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
    "anthropic.claude-3",
    "a/anthropic.x",
    "us.xai.grok-4.6",
    "us-meta.llama",
    "anthropicx.claude",
    "",
    "us.meta/anthropic.z",
];

/// Non-`SERVICE_KINDS` probes: unknown string, empty string, and the prototype
/// names that are the recorded deviation.
fn kind_extras(out: &mut Vec<&'static str>) {
    out.extend([
        "nope",
        "",
        "toString",
        "constructor",
        "valueOf",
        "hasOwnProperty",
        "__proto__",
    ]);
}
