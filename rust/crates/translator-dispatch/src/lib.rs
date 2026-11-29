//! Port of `open-sse/translator/index.js` — the pair table and the two
//! translation pipelines (ADR-125).
//!
//! | JS | Rust |
//! |---|---|
//! | `register(from, to, reqFn, resFn)` | `match` in [`translate_request`] / [`translate_response`] |
//! | `translateRequest(...)` | [`translate_request`] |
//! | `translateResponse(...)` | [`translate_response`] |
//! | `initState(sourceFormat)` | [`StreamState::new`] |
//! | `stripContentTypes` / `detectClientLastRole` | [`strip_content_types`] / [`detect_client_last_role`] |
//! | `needsTranslation` | [`needs_translation`] |
//!
//! # Why a `match` instead of two `Map`s
//!
//! The source fills two `Map`s through import side effects and guards against
//! circular-import ordering with a hoisted `var`. In Rust a pair that is not in
//! the `match` simply does not exist — the same observable contract with no
//! init-order hazard (ADR-118 decision 1).
//!
//! # State
//!
//! [`StreamState`] replaces the untyped per-stream object: every field a
//! translator reads explicitly, plus [`StreamState::extra`] for the
//! `openai-responses` fields only that translator touches (ADR-118 decision 4).
//! Each translator keeps its own typed state in [`TranslatorStates`], advanced on
//! the same chunk.
//!
//! # Deviation: translators with an injected clock/session
//!
//! `wrapInCloudCodeEnvelope` and `openaiToCommandCodeRequest` take ids the
//! source reads from `crypto.randomUUID()`, and Gemini/Vertex need a signature
//! store. Those inputs arrive through [`DispatchEnv`] instead of being read from
//! globals, so the pipeline stays deterministic in tests (the same injection the
//! per-translator ports already use).

use capabilities_core::claude_format::{ensure_trailing_user_turn, prepare_claude_request};
use capabilities_core::openai_format::{filter_to_openai_format, FilterOptions};
use capabilities_core::thinking::apply_thinking;
use claude_cloak_core::{cloak_claude_tools, decloak_stream_chunk};
use formats_core as fmt;
use formats_core::provider_helpers::normalize_thinking_config;
use opencode_fingerprint_core::restore_tool_names;
use schema_translator::concerns::thinking_unified::{capture_thinking, ThinkingConfig};
use serde_json::{json, Map, Value};
use sse_framing_core::stream_lines::{ensure_stream_tool_call_ids, StreamToolCallIds};
use tool_call_core::{ensure_tool_call_ids, fix_missing_tool_responses};
use translator_openai_core::antigravity_request::antigravity_to_openai_request;
use translator_openai_core::claude::{
    claude_to_openai_request, claude_to_openai_response, ClaudeResponseState,
    ClaudeTranslateOptions,
};
use translator_openai_core::claude_request::openai_to_claude_request;
use translator_openai_core::claude_to_kiro::claude_to_kiro_request;
use translator_openai_core::commandcode::{
    command_code_to_openai_response, CommandCodeOutput, CommandCodeState,
};
use translator_openai_core::commandcode_request::{openai_to_command_code_request, CommandCodeEnv};
use translator_openai_core::cursor::openai_to_cursor_request;
use translator_openai_core::cursor_response::cursor_to_openai_response;
use translator_openai_core::gemini::{
    openai_to_gemini_cli_request, openai_to_gemini_request, wrap_in_cloud_code_envelope,
    GeminiRequestContext,
};
use translator_openai_core::gemini_response::{gemini_to_openai_response, GeminiResponseState};
use translator_openai_core::kiro_response::{kiro_to_openai_response, KiroResponseState};
use translator_openai_core::kiro_to_claude::{kiro_to_claude_response, KiroToClaudeState};
use translator_openai_core::ollama::{
    ollama_to_openai_response, openai_to_ollama_request, OllamaResponseState,
};
use translator_openai_core::openai_responses::{
    openai_completion_to_responses, openai_responses_to_openai_response,
    openai_to_openai_responses_response, ResponsesState,
};
use translator_openai_core::openai_to_antigravity::{
    openai_to_antigravity_response, AntigravityResponseState,
};
use translator_openai_core::openai_to_claude::openai_to_claude_response;
use translator_openai_core::openai_to_kiro::{openai_to_kiro_request, KiroRequestState};
use translator_openai_core::responses_request::{
    openai_responses_to_openai_request, openai_to_openai_responses_request,
};
use translator_openai_core::vertex::openai_to_vertex_request;
use utils_core::kiro_session_replay::KiroSessionStore;
use utils_core::session_manager::{capture_session_id, SessionStore};
use utils_core::MemorySignatures;

#[allow(unused_imports)]
use fmt as _;
pub use formats_core::*;

/// Streaming state shared by every translator (`initState`'s base object).
#[derive(Debug, Default, Clone)]
pub struct StreamState {
    pub message_id: Option<Value>,
    pub model: Option<Value>,
    pub text_block_started: bool,
    pub thinking_block_started: bool,
    pub in_thinking_block: bool,
    pub current_block_index: Option<Value>,
    pub finish_reason: Option<Value>,
    pub finish_reason_sent: bool,
    pub usage: Option<Value>,
    pub content_block_index: i64,
    /// Tool-call ids already emitted to the client, keyed by tool-call index.
    pub tool_call_ids: StreamToolCallIds,
    /// Names cloaked in [`translate_request`], restored on the way out.
    pub tool_name_map: Vec<(String, String)>,
    /// `openai-responses`-only fields; absent for every other source format.
    pub extra: Map<String, Value>,
}

impl StreamState {
    /// `initState(sourceFormat)`.
    pub fn new(source_format: &str, now_ms: i64) -> Self {
        let mut state = Self {
            content_block_index: -1,
            ..Self::default()
        };
        if source_format == OPENAI_RESPONSES {
            state.extra.insert("seq".into(), json!(0));
            state
                .extra
                .insert("responseId".into(), json!(format!("resp_{now_ms}")));
            state.extra.insert("created".into(), json!(now_ms / 1000));
            for key in [
                "msgTextBuf",
                "msgItemAdded",
                "msgContentAdded",
                "msgItemDone",
                "funcArgsBuf",
                "funcNames",
                "funcCallIds",
                "funcItemAdded",
                "funcArgsDone",
                "funcItemDone",
            ] {
                state.extra.insert(key.into(), json!({}));
            }
            state.extra.insert("reasoningId".into(), json!(""));
            state.extra.insert("reasoningIndex".into(), json!(-1));
            state.extra.insert("reasoningBuf".into(), json!(""));
            state.extra.insert("customToolNames".into(), json!([]));
            for key in [
                "started",
                "reasoningPartAdded",
                "reasoningDone",
                "inThinking",
                "completionPending",
                "completedSent",
            ] {
                state.extra.insert(key.into(), Value::Bool(false));
            }
            state.extra.insert("responsesUsage".into(), Value::Null);
        }
        state
    }
}

/// Inputs a request-side translator may need beyond the body.
///
/// Everything the source reads from `Date.now()`, `crypto.randomUUID()`,
/// `process.cwd()` and the Gemini signature store is injected here so a run is
/// reproducible; the executor supplies live values in production.
pub struct DispatchEnv<'a> {
    pub now_ms: i64,
    pub uuid: &'a str,
    /// `Date.now()` for command-code session ids and Gemini signature TTLs.
    pub client_session_id: Option<Value>,
    pub connection_id: Option<&'a str>,
    pub raw_headers: Option<&'a Value>,
    pub auth_method: Option<&'a str>,
    pub profile_arn: Option<&'a str>,
    pub working_dir: &'a str,
    pub platform: &'a str,
    pub date: &'a str,
    pub project_id: &'a str,
    pub request_id: &'a str,
    pub is_antigravity: bool,
    pub signatures: &'a mut MemorySignatures,
    pub replay_store: &'a mut KiroSessionStore,
    pub sessions: &'a mut SessionStore,
}

impl<'a> Default for DispatchEnv<'a> {
    fn default() -> Self {
        Self {
            now_ms: 0,
            uuid: "",
            client_session_id: None,
            connection_id: None,
            raw_headers: None,
            auth_method: None,
            profile_arn: None,
            working_dir: "",
            platform: "",
            date: "",
            project_id: "",
            request_id: "",
            is_antigravity: false,
            signatures: Box::leak(Box::default()),
            replay_store: Box::leak(Box::default()),
            sessions: Box::leak(Box::default()),
        }
    }
}

/// `translateRequest`'s arguments the caller owns.
pub struct RequestContext<'a> {
    pub source_format: &'a str,
    pub target_format: &'a str,
    pub model: &'a Value,
    pub stream: bool,
    pub credentials: Option<&'a Value>,
    pub provider: Option<&'a str>,
    pub strip_list: &'a [&'a str],
}

/// [`translate_request`]'s result.
pub struct TranslatedRequest {
    pub body: Value,
    pub client_session_id: String,
    pub tool_name_map: Option<Vec<(String, String)>>,
    /// `chatCore.js`'s `translatedBody._customToolNames`: the freeform custom
    /// tools the Responses request translator found. Lifted off the body here
    /// so it never reaches an upstream, and seeded into the stream state by the
    /// caller (`stream.js` does the same).
    pub custom_tool_names: Vec<String>,
}

/// `translateRequest(sourceFormat, targetFormat, model, body, …)`.
pub fn translate_request(
    ctx: &RequestContext<'_>,
    env: &mut DispatchEnv<'_>,
    body: Value,
) -> TranslatedRequest {
    let mut result = body;
    let client_last_role = detect_client_last_role(&result);

    strip_content_types(&mut result, ctx.strip_list);
    normalize_thinking_config(&mut result);
    ensure_tool_call_ids(&mut result);
    // Kiro reconciles source-aware after session replay, and a Claude→Kiro body
    // cannot consume OpenAI `role: tool` messages.
    if ctx.target_format != KIRO {
        fix_missing_tool_responses(&mut result);
    }

    // Captured from the original body, before conversion strips the fields.
    let thinking_intent: Option<ThinkingConfig> = capture_thinking(&result);

    let client_session_id = capture_session_id(
        env.sessions,
        &result,
        ctx.credentials.unwrap_or(&Value::Null),
        env.connection_id,
        ctx.source_format,
        env.now_ms,
        env.uuid,
    );
    if !client_session_id.is_empty() {
        env.client_session_id = Some(json!(client_session_id));
    }

    let translation_options = FilterOptions {
        preserve_cache_control: ctx.target_format == OPENAI
            && ctx.provider.is_some_and(preserves_cache_control),
    };

    if ctx.source_format != ctx.target_format {
        if let Some(translated) = apply_request_pair(ctx, env, &result) {
            result = translated;
        }
    } else if ctx.source_format == OPENAI {
        // An OpenAI→OpenAI body passes through untouched, so an absent client
        // `stream` key would leave the upstream answering JSON while the
        // router's own default (`body.stream !== false`) streams and reads it
        // as SSE. Every other pair gets `ctx.stream` injected by its
        // translator; the identity case must do it here.
        result["stream"] = json!(ctx.stream);
    }

    // Kiro maps thinking intent through its own translator; GenerateAssistant-
    // Response does not accept the generic top-level field.
    let kiro_thinking_mapped =
        ctx.target_format == KIRO && (ctx.source_format == OPENAI || ctx.source_format == CLAUDE);
    if !kiro_thinking_mapped {
        apply_thinking(
            ctx.target_format,
            ctx.model,
            &mut result,
            ctx.provider,
            thinking_intent.as_ref(),
        );
    }

    if ctx.target_format == OPENAI {
        result = filter_to_openai_format(&mut result, translation_options).clone();
    }

    if ctx.target_format == CLAUDE {
        let api_key = ctx
            .credentials
            .and_then(|c| c.get("accessToken").or_else(|| c.get("apiKey")))
            .filter(|v| js_truthy(v))
            .map(js_string);
        let raw_headers = ctx.credentials.and_then(|c| c.get("rawHeaders"));
        result = prepare_claude_request(
            &mut result,
            ctx.provider,
            api_key.as_deref(),
            env.connection_id,
            raw_headers,
            Some(client_session_id.as_str()).filter(|s| !s.is_empty()),
        )
        .clone();
        if let Some(messages) = result.get("messages").and_then(Value::as_array) {
            let fixed = ensure_trailing_user_turn(messages, client_last_role.as_deref());
            result["messages"] = Value::Array(fixed);
        }
    }

    // Anti-ban cloaking: only providers that opt in, and only on an OAuth token.
    let mut tool_name_map = None;
    if ctx.provider.is_some_and(cloaks_tools_on_oauth) {
        let api_key = ctx
            .credentials
            .and_then(|c| c.get("accessToken").or_else(|| c.get("apiKey")))
            .map(js_string);
        if api_key.as_deref().is_some_and(|k| k.contains("sk-ant-oat")) {
            let cloaked = cloak_claude_tools(result);
            result = cloaked.body;
            if let Some(map) = cloaked.tool_name_map.filter(|m| !m.is_empty()) {
                tool_name_map = Some(map);
            }
        }
    }

    // `chatCore.js` takes these two private keys off the body before dispatch.
    let custom_tool_names = result
        .as_object_mut()
        .and_then(|obj| obj.shift_remove("_customToolNames"))
        .and_then(|v| v.as_array().cloned())
        .map(|names| {
            names
                .into_iter()
                .filter_map(|n| n.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(obj) = result.as_object_mut() {
        obj.shift_remove("_toolNameMap");
    }

    TranslatedRequest {
        body: result,
        client_session_id,
        tool_name_map,
        custom_tool_names,
    }
}

/// One request-side translator for an exact `(source, target)` pair.
fn apply_request_pair(
    ctx: &RequestContext<'_>,
    env: &mut DispatchEnv<'_>,
    body: &Value,
) -> Option<Value> {
    let stream = Some(json!(ctx.stream));
    Some(match (ctx.source_format, ctx.target_format) {
        (fmt::CLAUDE, fmt::OPENAI) => claude_to_openai_request(
            ctx.model,
            body,
            stream.as_ref(),
            ClaudeTranslateOptions {
                preserve_cache_control: ctx.provider.is_some_and(preserves_cache_control),
            },
        ),
        (fmt::CLAUDE, fmt::KIRO) => {
            let mut state = KiroRequestState {
                connection_id: env.connection_id,
                raw_headers: env.raw_headers,
                client_session_id: env.client_session_id.as_ref(),
                auth_method: env.auth_method,
                profile_arn: env.profile_arn,
                now_ms: env.now_ms,
                uuid: env.uuid,
                replay_store: env.replay_store,
                sessions: env.sessions,
            };
            claude_to_kiro_request(ctx.model, body, &mut state)
                .body
                .unwrap_or_else(|| body.clone())
        }
        // Responses ↔ OpenAI are *registered* pairs in the source, so they run
        // as direct routes — not as the `source → openai` pivot leg.
        (fmt::OPENAI_RESPONSES, fmt::OPENAI) => {
            openai_responses_to_openai_request(ctx.model, body, stream.as_ref(), ctx.credentials)
        }
        (fmt::OPENAI, fmt::OPENAI_RESPONSES) => {
            openai_to_openai_responses_request(ctx.model, body, ctx.stream, env.now_ms)
        }
        // The exact-pair table has no entry: pivot through OpenAI.
        (from, to) => {
            let mut current = body.clone();
            if from != OPENAI {
                current = request_leg(from, OPENAI, ctx, env, &current)?;
            }
            if to != OPENAI {
                current = request_leg(fmt::OPENAI, to, ctx, env, &current)?;
            }
            current
        }
    })
}

/// One leg of the pivot (`openai` as source or as target).
fn request_leg(
    from: &str,
    to: &str,
    ctx: &RequestContext<'_>,
    env: &mut DispatchEnv<'_>,
    body: &Value,
) -> Option<Value> {
    let stream = Some(json!(ctx.stream));
    Some(match (from, to) {
        (fmt::CLAUDE, fmt::OPENAI) => claude_to_openai_request(
            ctx.model,
            body,
            stream.as_ref(),
            ClaudeTranslateOptions {
                preserve_cache_control: ctx.provider.is_some_and(preserves_cache_control),
            },
        ),
        (fmt::GEMINI, fmt::OPENAI)
        | (fmt::GEMINI_CLI, fmt::OPENAI)
        | (fmt::ANTIGRAVITY, fmt::OPENAI) => {
            antigravity_to_openai_request(ctx.model, body, stream.as_ref())
        }
        (fmt::OPENAI_RESPONSES, fmt::OPENAI) => {
            openai_responses_to_openai_request(ctx.model, body, stream.as_ref(), ctx.credentials)
        }
        (fmt::OPENAI, fmt::OPENAI_RESPONSES) => {
            openai_to_openai_responses_request(ctx.model, body, ctx.stream, env.now_ms)
        }
        (fmt::OPENAI, fmt::CLAUDE) => openai_to_claude_request(ctx.model, body, stream.as_ref()),
        (fmt::OPENAI, fmt::CURSOR) => openai_to_cursor_request(body),
        (fmt::OPENAI, fmt::COMMANDCODE) => openai_to_command_code_request(
            ctx.model,
            body,
            stream.as_ref(),
            env.client_session_id.as_ref(),
            &CommandCodeEnv {
                working_dir: env.working_dir,
                platform: env.platform,
                date: env.date,
                uuid: env.uuid,
            },
        ),
        (fmt::OPENAI, fmt::KIRO) => {
            let mut state = KiroRequestState {
                connection_id: env.connection_id,
                raw_headers: env.raw_headers,
                client_session_id: env.client_session_id.as_ref(),
                auth_method: env.auth_method,
                profile_arn: env.profile_arn,
                now_ms: env.now_ms,
                uuid: env.uuid,
                replay_store: env.replay_store,
                sessions: env.sessions,
            };
            openai_to_kiro_request(ctx.model, body, &mut state).body?
        }
        (fmt::OPENAI, fmt::GEMINI) => {
            let mut context = GeminiRequestContext {
                session_id: env.client_session_id.as_ref(),
                signatures: env.signatures,
                now_ms: env.now_ms,
            };
            openai_to_gemini_request(ctx.model, body, &mut context)
        }
        (fmt::OPENAI, fmt::GEMINI_CLI) => {
            let mut context = GeminiRequestContext {
                session_id: env.client_session_id.as_ref(),
                signatures: env.signatures,
                now_ms: env.now_ms,
            };
            let inner = openai_to_gemini_cli_request(ctx.model, body, &mut context);
            wrap_in_cloud_code_envelope(
                ctx.model,
                &inner,
                env.project_id,
                env.request_id,
                env.client_session_id.as_ref().unwrap_or(&Value::Null),
                env.is_antigravity,
            )
        }
        (fmt::OPENAI, fmt::ANTIGRAVITY) => {
            let mut context = GeminiRequestContext {
                session_id: env.client_session_id.as_ref(),
                signatures: env.signatures,
                now_ms: env.now_ms,
            };
            let session_id = env.client_session_id.clone().unwrap_or(Value::Null);
            translator_openai_core::gemini::openai_to_antigravity_request(
                ctx.model,
                body,
                stream.as_ref(),
                translator_openai_core::gemini::DEFAULT_THINKING_AG_SIGNATURE,
                &mut context,
                &translator_openai_core::gemini::EnvelopeEntropy {
                    uuid: env.uuid,
                    project_id: env.project_id,
                    session_id: &session_id,
                },
            )
        }
        (fmt::OPENAI, fmt::OLLAMA) => openai_to_ollama_request(ctx.model, body, stream.as_ref()),
        (fmt::OPENAI, fmt::VERTEX) => {
            let mut context = GeminiRequestContext {
                session_id: env.client_session_id.as_ref(),
                signatures: env.signatures,
                now_ms: env.now_ms,
            };
            openai_to_vertex_request(ctx.model, body, &mut context)
        }
        _ => return None,
    })
}

/// Per-format response states a caller owns for the length of one stream.
#[derive(Debug, Default)]
pub struct TranslatorStates {
    pub claude: ClaudeResponseState,
    pub claude_out: translator_openai_core::openai_to_claude::ClaudeStreamState,
    pub gemini: GeminiResponseState,
    pub kiro: KiroResponseState,
    pub kiro_to_claude: KiroToClaudeState,
    pub ollama: OllamaResponseState,
    pub antigravity: AntigravityResponseState,
    pub responses: ResponsesState,
    pub commandcode: CommandCodeState,
    pub signatures: MemorySignatures,
    /// `customToolNames` lifted off the translated body (`_customToolNames`) and
    /// seeded into the stream state by `stream.js`. Empty for every other pair.
    pub custom_tool_names: Vec<String>,
}

impl TranslatorStates {
    /// The two seeds `stream.js` puts on the Responses stream state: the format
    /// spoken to the provider (which decides whether completion defers to the
    /// usage trailer) and the freeform custom-tool names.
    fn prepare(&mut self, provider_format: &str) {
        self.responses.target_format = Some(provider_format.to_string());
        if self.responses.custom_tool_names.is_empty() {
            self.responses.custom_tool_names = self.custom_tool_names.clone();
        }
    }
}

/// `translateResponse(targetFormat, sourceFormat, chunk, state)`.
pub fn translate_response(
    state: &mut StreamState,
    states: &mut TranslatorStates,
    now_ms: i64,
    target_format: &str,
    source_format: &str,
    chunk: Value,
) -> Vec<Value> {
    states.prepare(target_format);
    // Same format: the upstream chunk reaches the client as-is, but a fragment
    // that opens a new tool-call index without an id aborts strict clients
    // (#4992), and a cloaked name must be decloaked.
    if source_format == target_format {
        let mut chunk = chunk;
        if js_truthy(&chunk) {
            ensure_stream_tool_call_ids(&mut chunk, &mut state.tool_call_ids, now_ms);
        }
        let map = state.tool_name_map.clone();
        let decloaked = decloak_stream_chunk(chunk, Some(map.as_slice()));
        return vec![restore_tool_names(decloaked, &map)];
    }

    // Direct route, mirroring the request side.
    if (target_format, source_format) == (fmt::KIRO, fmt::CLAUDE) {
        let converted = kiro_to_claude_response(Some(&chunk), &mut states.kiro_to_claude, now_ms)
            .unwrap_or_default();
        let map = state.tool_name_map.clone();
        return converted
            .into_iter()
            .map(|r| restore_tool_names(r, &map))
            .collect();
    }

    let mut results = vec![chunk];
    if target_format != OPENAI {
        if let Some(converted) = to_openai(states, now_ms, target_format, &results[0]) {
            results = converted;
        }
    }
    if source_format != OPENAI {
        if let Some(converted) = from_openai(states, now_ms, source_format, &results) {
            results = converted;
        }
    }

    let map = state.tool_name_map.clone();
    results
        .into_iter()
        .map(|r| restore_tool_names(r, &map))
        .collect()
}

fn to_openai(
    states: &mut TranslatorStates,
    now_ms: i64,
    target_format: &str,
    chunk: &Value,
) -> Option<Vec<Value>> {
    Some(match target_format {
        CLAUDE => claude_to_openai_response(chunk, &mut states.claude, now_ms)?,
        GEMINI | GEMINI_CLI | ANTIGRAVITY | VERTEX => gemini_to_openai_response(
            Some(chunk),
            &mut states.gemini,
            &mut states.signatures,
            now_ms,
        )?,
        KIRO => vec![kiro_to_openai_response(
            Some(chunk),
            &mut states.kiro,
            now_ms,
        )?],
        CURSOR => vec![cursor_to_openai_response(Some(chunk))?],
        COMMANDCODE => {
            let out =
                command_code_to_openai_response(chunk, &mut states.commandcode, now_ms).ok()?;
            match out {
                CommandCodeOutput::None => return None,
                CommandCodeOutput::Single(v) => vec![v],
                CommandCodeOutput::Many(v) => v,
            }
        }
        OLLAMA => vec![ollama_to_openai_response(
            chunk,
            &mut states.ollama,
            now_ms,
        )?],
        OPENAI_RESPONSES => vec![openai_responses_to_openai_response(
            Some(chunk),
            &mut states.responses,
            now_ms,
        )?],
        _ => return None,
    })
}

fn from_openai(
    states: &mut TranslatorStates,
    now_ms: i64,
    source_format: &str,
    chunks: &[Value],
) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    for chunk in chunks {
        let converted: Option<Vec<Value>> = match source_format {
            CLAUDE => openai_to_claude_response(chunk, &mut states.claude_out, now_ms),
            ANTIGRAVITY => {
                openai_to_antigravity_response(Some(chunk), &mut states.antigravity, now_ms)
                    .map(|v| vec![v])
            }
            OPENAI_RESPONSES => Some(
                openai_to_openai_responses_response(Some(chunk), &mut states.responses)
                    .into_iter()
                    .map(|e| json!({"event": e.event, "data": e.data}))
                    .collect(),
            ),
            _ => None,
        };
        if let Some(values) = converted {
            out.extend(values);
        }
    }
    Some(out)
}

/// `needsTranslation(sourceFormat, targetFormat)`.
pub fn needs_translation(source_format: &str, target_format: &str) -> bool {
    source_format != target_format
}

/// `translateNonStreamingResponse(responseBody, targetFormat, sourceFormat, …)`.
///
/// The non-streaming counterpart of [`translate_response`]: a JSON body is one
/// complete message, so the streaming pipeline (which yields chunk-shaped
/// events) cannot serve it. The Responses and Gemini-family branches are
/// ported; any other pair falls through to [`translate_response`], which is
/// what the call site used before.
pub fn translate_non_streaming_response(
    state: &mut StreamState,
    states: &mut TranslatorStates,
    now_ms: i64,
    target_format: &str,
    source_format: &str,
    body: Value,
    custom_tool_names: &[String],
) -> Value {
    if target_format == source_format {
        return body;
    }
    // A Responses client behind a Chat Completions upstream: the provider's
    // `chat.completion` becomes a `response` body, or tool_calls vanish from the
    // client's view (`nonStreamingHandler.js`).
    if target_format == OPENAI && source_format == OPENAI_RESPONSES {
        return openai_completion_to_responses(
            &body,
            custom_tool_names,
            now_ms,
            // The source's `status`: tool_calls/stop → completed, else the reason.
            false,
        );
    }
    // Gemini / Antigravity / Gemini-CLI / Vertex: one upstream body is a whole
    // message, while the streaming translator emits chunks — feeding it here
    // kept only the `role: "assistant"` opener, so the content vanished.
    if matches!(
        target_format,
        fmt::GEMINI | fmt::GEMINI_CLI | fmt::ANTIGRAVITY | fmt::VERTEX
    ) {
        return gemini_body_to_openai_completion(&body, now_ms);
    }
    translate_response(state, states, now_ms, target_format, source_format, body)
        .into_iter()
        .next()
        .unwrap_or(Value::Null)
}

/// `stripContentTypes(body, stripList)` — drop `image`/`audio` parts, and turn an
/// emptied array back into `""`.
pub fn strip_content_types(body: &mut Value, strip_list: &[&str]) {
    if strip_list.is_empty() {
        return;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for msg in messages.iter_mut() {
        let Some(content) = msg.get("content").and_then(Value::as_array).cloned() else {
            continue;
        };
        let kept: Vec<Value> = content
            .into_iter()
            .filter(|part| match part.get("type").and_then(Value::as_str) {
                Some("image_url") | Some("image") => !strip_list.contains(&"image"),
                Some("audio_url") | Some("input_audio") => !strip_list.contains(&"audio"),
                _ => true,
            })
            .collect();
        msg["content"] = if kept.is_empty() {
            Value::String(String::new())
        } else {
            Value::Array(kept)
        };
    }
}

/// `detectClientLastRole(body)` — only an explicit trailing assistant turn is
/// real prefill; every other tail (including no role) stays `None`.
pub fn detect_client_last_role(body: &Value) -> Option<String> {
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        return messages
            .last()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    let items = body
        .get("contents")
        .and_then(Value::as_array)
        .or_else(|| body.get("input").and_then(Value::as_array))?;
    let role = items.last()?.get("role").and_then(Value::as_str)?;
    if role == schema_translator::ROLE_ASSISTANT || role == schema_translator::GEMINI_ROLE_MODEL {
        Some(schema_translator::ROLE_ASSISTANT.to_string())
    } else {
        None
    }
}

fn quirk_flag(provider: &str, key: &str) -> bool {
    provider_registry::provider_config(provider)
        .and_then(|c| c.get("quirks").and_then(|q| q.get(key)).cloned())
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

fn preserves_cache_control(provider: &str) -> bool {
    quirk_flag(provider, "preserveCacheControl")
}

fn cloaks_tools_on_oauth(provider: &str) -> bool {
    quirk_flag(provider, "cloakToolsOnOAuth")
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn js_string(v: &Value) -> String {
    js_number_core::js_string(v)
}

/// `translateNonStreamingResponse`'s Gemini branch: a whole
/// `generateContent` body → one `chat.completion`.
///
/// Deviations from the source, both deliberate: `arguments` is stringified
/// with object keys sorted (the workspace drop-in for JS insertion order), and
/// the tool-call id uses the promoted `functionCall.id` when Gemini supplies
/// one instead of always `call_<name>_<now>_<i>`.
fn gemini_body_to_openai_completion(body: &Value, now_ms: i64) -> Value {
    let response = body
        .get("response")
        .filter(|v| !v.is_null())
        .unwrap_or(body);
    let Some(candidate) = response
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    else {
        return body.clone();
    };

    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    if let Some(parts) = candidate
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            let part_text = part.get("text").and_then(Value::as_str);
            if part.get("thought") == Some(&Value::Bool(true)) {
                if let Some(t) = part_text.filter(|t| !t.is_empty()) {
                    reasoning.push_str(t);
                }
            } else if let Some(t) = part_text {
                text.push_str(t);
            }
            if let Some(call) = part.get("functionCall").filter(|v| !v.is_null()) {
                let name = call
                    .get("name")
                    .map(js_number_core::js_string)
                    .unwrap_or_else(|| "undefined".to_string());
                let args = call
                    .get("args")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let id = call.get("id").map(js_number_core::js_string);
                tool_calls.push(json!({
                    "id": id.unwrap_or_else(|| format!("call_{name}_{now_ms}_{}", tool_calls.len())),
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": js_number_core::js_json_stringify(&args),
                    },
                }));
            }
            let inline = part
                .get("inlineData")
                .filter(|v| !v.is_null())
                .or_else(|| part.get("inline_data").filter(|v| !v.is_null()));
            if let Some(data) = inline.and_then(|d| d.get("data")).and_then(Value::as_str) {
                let mime = inline
                    .and_then(|d| {
                        d.get("mimeType")
                            .filter(|v| !v.is_null())
                            .or_else(|| d.get("mime_type").filter(|v| !v.is_null()))
                    })
                    .map(js_number_core::js_string)
                    .unwrap_or_else(|| schema_translator::defaults::DEFAULT_IMAGE_MIME.to_string());
                text.push_str(&format!("\n![image](data:{mime};base64,{data})\n"));
            }
        }
    }

    let mut message = json!({"role": "assistant"});
    if !text.is_empty() {
        message["content"] = json!(text);
    }
    // The source's non-streaming post-processing drops `reasoning_content`
    // whenever there is content, so thinking survives only on a bare answer.
    if !reasoning.is_empty() && text.is_empty() {
        message["reasoning_content"] = json!(reasoning);
    }
    if !tool_calls.is_empty() {
        message["tool_calls"] = json!(tool_calls);
    }
    if message.get("content").is_none() && message.get("tool_calls").is_none() {
        message["content"] = json!("");
    }

    // `candidate.finishReason || "stop"`, lowercased, then the source's
    // Chat-Completions fix-up: any reason with tool calls reads `tool_calls`.
    let finish = if tool_calls.is_empty() {
        candidate
            .get("finishReason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("stop")
            .to_ascii_lowercase()
    } else {
        "tool_calls".to_string()
    };

    // `Math.floor(new Date(response.createTime || Date.now()).getTime() / 1000)`.
    let created = response
        .get("createTime")
        .and_then(Value::as_str)
        .and_then(error_core::parse_iso8601_ms)
        .map(|ms| ms.div_euclid(1000))
        .unwrap_or_else(|| now_ms.div_euclid(1000));
    let id = response
        .get("responseId")
        .filter(|v| !v.is_null())
        .map(|v| format!("chatcmpl-{}", js_number_core::js_string(v)))
        .unwrap_or_else(|| format!("chatcmpl-{now_ms}"));
    let model = response
        .get("modelVersion")
        .filter(|v| !v.is_null())
        .map(js_number_core::js_string)
        .unwrap_or_else(|| "gemini".to_string());

    let mut result = json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish,
        }],
    });

    // Usage comes from raw `usageMetadata`: the thought count is billed as
    // prompt tokens here, unlike the streaming translator's mapping.
    if let Some(usage) = response
        .get("usageMetadata")
        .filter(|v| !v.is_null())
        .or_else(|| body.get("usageMetadata").filter(|v| !v.is_null()))
    {
        let count = |key: &str| usage.get(key).and_then(Value::as_i64).unwrap_or(0);
        let prompt = count("promptTokenCount") + count("thoughtsTokenCount");
        let completion = count("candidatesTokenCount");
        let mut mapped = json!({
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": count("totalTokenCount"),
        });
        if count("thoughtsTokenCount") > 0 {
            mapped["completion_tokens_details"] = json!({
                "reasoning_tokens": count("thoughtsTokenCount"),
            });
        }
        result["usage"] = mapped;
    }
    result
}

#[cfg(test)]
mod identity_stream_tests {
    use super::*;

    #[test]
    fn openai_identity_body_gets_the_router_stream_flag() {
        for (stream, expected) in [(true, json!(true)), (false, json!(false))] {
            let ctx = RequestContext {
                source_format: OPENAI,
                target_format: OPENAI,
                model: &json!("m"),
                stream,
                credentials: None,
                provider: None,
                strip_list: &[],
            };
            let mut env = DispatchEnv::default();
            let out = translate_request(&ctx, &mut env, json!({"model": "m"}));
            assert_eq!(out.body["stream"], expected);
        }
    }
}
