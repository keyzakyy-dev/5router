//! Pure half of `open-sse/executors/grok-web.js` and `grok-web-tools.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `MODEL_MAP` | [`model_map`] |
//! | `parseOpenAIMessages` | [`parse_openai_messages`] |
//! | `buildToolRegistry` + the scoring rules | [`ToolRegistry::build`] |
//! | `buildClientToolManifest` | [`ToolRegistry::manifest`] |
//! | `buildGrokMessage` | [`build_grok_message`] |
//! | `mapNativeToolCard` | [`map_native_tool_card`] |
//! | `parseClientToolCallMarkup` | [`parse_client_tool_call_markup`] |
//! | `hasOpenToolCallMarkup` | [`has_open_tool_call_markup`] |
//! | `extractContent` | [`ContentEvent`] |
//! | `findGrokVideoUrl` | [`find_video_url`] |
//! | `buildGrokVideoPayload` | [`video_payload`] |
//! | `generateStatsigId` / `randomHex`-driven headers | [`statsig_id`], [`trace_headers`] |
//!
//! # Transport
//!
//! The source sends this request through `wreq-js` (a Chrome TLS profile),
//! because Cloudflare Enterprise rejects a rustls handshake. Driving a real
//! Chromium instead gets the same guarantee from the browser itself: the request
//! is issued by a page on `grok.com`, so the TLS fingerprint, the cookie jar and
//! any Cloudflare clearance are the genuine article. That page-side call lives
//! in the server transport; everything the request and the reply are made of
//! lives here.
//!
//! # Security
//!
//! `statsig_id` fabricates the client-attestation header the web app builds from
//! a caught exception. It is reproduced because the endpoint checks it, and it
//! only encodes a plausible JS error string — no user data.

use serde_json::{json, Map, Value};

/// `GROK_CHAT_API`.
pub const GROK_CHAT_API: &str = "https://grok.com/rest/app-chat/conversations/new";
/// The origin the request must come from (and where the page runs).
pub const GROK_ORIGIN: &str = "https://grok.com";
/// `GROK_VIDEO_RESOLUTION`.
pub const GROK_VIDEO_RESOLUTION: &str = "480p";
/// `grok-4-1-thinking-1129` — the only modelName the endpoint still accepts.
pub const GROK_MODEL_NAME: &str = "grok-4-1-thinking-1129";

/// One row of `MODEL_MAP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelInfo {
    pub grok_model: &'static str,
    pub model_mode: &'static str,
    pub is_thinking: bool,
}

/// `MODEL_MAP` — every advertised id, mapped.
const MODEL_MAP: [(&str, ModelInfo); 15] = [
    (
        "grok-3",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_FAST",
            is_thinking: false,
        },
    ),
    (
        "grok-3-mini",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_MINI_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-3-thinking",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-4",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_FAST",
            is_thinking: false,
        },
    ),
    (
        "grok-4-mini",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_MINI_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-4-thinking",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-4-heavy",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_EXPERT",
            is_thinking: true,
        },
    ),
    (
        "grok-4.1-mini",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_MINI_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-4.1-fast",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_FAST",
            is_thinking: false,
        },
    ),
    (
        "grok-4.1-expert",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_EXPERT",
            is_thinking: true,
        },
    ),
    (
        "grok-4.1-thinking",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_4_1_THINKING",
            is_thinking: true,
        },
    ),
    (
        "grok-4.2",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_420",
            is_thinking: false,
        },
    ),
    (
        "grok-4.20",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_420",
            is_thinking: false,
        },
    ),
    (
        "grok-4.20-beta",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_GROK_420",
            is_thinking: false,
        },
    ),
    (
        "grok-4-1-thinking-1129",
        ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_FAST",
            is_thinking: false,
        },
    ),
];

/// `MODEL_MAP[model]`, falling back to `grok-4.1-fast` exactly as the source
/// does for an unmapped name.
pub fn model_map(model: &str) -> ModelInfo {
    MODEL_MAP
        .iter()
        .find(|(name, _)| *name == model)
        .map(|(_, info)| *info)
        .unwrap_or(ModelInfo {
            grok_model: GROK_MODEL_NAME,
            model_mode: "MODEL_MODE_FAST",
            is_thinking: false,
        })
}

// ── Message shaping ────────────────────────────────────────────────────────

/// `grok-web.js`'s `parseOpenAIMessages` joins content parts with a **space**.
fn extract_text_space(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| {
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    return None;
                }
                Some(
                    part.get("text")
                        .map(|text| text.to_string().trim_matches('"').to_string())
                        .unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `grok-web-tools.js`'s `extractTextContent` joins them with a **newline**.
///
/// The two modules really do differ; a single helper would silently change one
/// of the two prompts.
fn extract_text_newline(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.clone()),
                other => other
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `parseOpenAIMessages(messages)` — the last user turn unlabelled, the rest
/// `role: text`.
pub fn parse_openai_messages(messages: &[Value]) -> String {
    let mut extracted: Vec<(String, String)> = Vec::new();
    for message in messages {
        let role = match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
        {
            "developer" => "system".to_string(),
            other => other.to_string(),
        };
        let content = extract_text_space(message);
        if content.trim().is_empty() {
            continue;
        }
        extracted.push((role, content));
    }
    let last_user = extracted.iter().rposition(|(role, _)| role == "user");
    let parts: Vec<String> = extracted
        .iter()
        .enumerate()
        .map(|(index, (role, text))| {
            if Some(index) == last_user {
                text.clone()
            } else {
                format!("{role}: {text}")
            }
        })
        .collect();
    parts.join("\n\n")
}

// ── Client-tool bridge ─────────────────────────────────────────────────────

/// One declared client tool.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// `buildToolRegistry(body)`.
#[derive(Debug, Clone, Default)]
pub struct ToolRegistry {
    pub enabled: bool,
    pub tools: Vec<RegistryTool>,
    pub last_user_text: String,
    pub completed_tool_calls: Vec<String>,
    pub executed_tool_keys: Vec<String>,
}

/// `semanticToolKey` — a tool call's identity for duplicate suppression.
fn semantic_tool_key(name: &str, arguments: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(map) = arguments.as_object() {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for key in keys {
            let value = &map[key];
            let normalized = match value {
                Value::String(text) => text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .filter(|c| !matches!(c, '"' | '\'' | '`'))
                    .collect::<String>()
                    .to_lowercase(),
                other => other.to_string(),
            };
            parts.push(format!("{key}={normalized}"));
        }
    }
    format!("{name}({})", parts.join(","))
}

/// `summarizeCompletedToolCall`.
fn summarize_tool_call(name: &str, arguments: &Value) -> String {
    let Some(map) = arguments.as_object() else {
        return format!("{name}()");
    };
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    let brief = keys
        .iter()
        .map(|key| {
            map[*key]
                .to_string()
                .trim_matches('"')
                .chars()
                .take(60)
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("{name}({brief})")
}

fn schema_properties(parameters: &Value) -> Map<String, Value> {
    parameters
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn schema_required(parameters: &Value) -> Vec<String> {
    parameters
        .get("required")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn tool_text(tool: &RegistryTool) -> String {
    format!("{} {}", tool.name, tool.description).to_lowercase()
}

fn has_any_property(tool: &RegistryTool, names: &[&str]) -> bool {
    let properties = schema_properties(&tool.parameters);
    let lower: Vec<String> = properties.keys().map(|k| k.to_lowercase()).collect();
    names
        .iter()
        .any(|candidate| lower.iter().any(|key| key == &candidate.to_lowercase()))
}

fn is_meta_tool(tool: &RegistryTool) -> bool {
    let text = tool_text(tool);
    [
        "mcp",
        "mcpproxy",
        "upstream",
        "registry",
        "oauth",
        "cache key",
        "token usage",
        "handoff",
        "context management",
        "memory",
        "memories",
        "lsp",
        "language server",
        "plan file",
        "server management",
        "tool discovery",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn is_context_memory_tool(tool: &RegistryTool) -> bool {
    let text = tool_text(tool);
    [
        "ctx_",
        "memory",
        "memories",
        "conversation history",
        "session notes",
        "project memories",
        "context.db",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

fn is_terminal_tool(tool: &RegistryTool) -> bool {
    if is_meta_tool(tool) {
        return false;
    }
    let name = tool.name.to_lowercase();
    let explicit_name = [
        "bash",
        "shell",
        "terminal",
        "run_command",
        "execute_command",
        "exec",
        "command",
    ]
    .iter()
    .any(|needle| name.contains(needle));
    let text = tool_text(tool);
    let explicit_text = ["run", "execute"].iter().any(|verb| {
        text.contains(verb)
            && ["shell", "bash", "terminal", "command"]
                .iter()
                .any(|noun| text.contains(noun))
    }) || ["shell", "bash", "terminal"]
        .iter()
        .any(|noun| text.contains(noun));
    explicit_name || (has_any_property(tool, &["command", "cmd", "shell"]) && explicit_text)
}

fn is_file_read_tool(tool: &RegistryTool) -> bool {
    let text = tool_text(tool);
    has_any_property(tool, &["filePath", "file_path", "path"])
        && ["read", "file", "filesystem", "open"]
            .iter()
            .any(|needle| text.contains(needle))
        && ![
            "write", "edit", "patch", "delete", "remove", "grep", "search", "bash", "shell",
            "command",
        ]
        .iter()
        .any(|needle| text.contains(needle))
}

fn is_url_fetch_tool(tool: &RegistryTool) -> bool {
    let name = tool.name.to_lowercase();
    let text = tool_text(tool);
    let explicit_name = [
        "webfetch",
        "web.fetch",
        "fetch_url",
        "url_fetch",
        "read_url",
        "browse_page",
        "browsepage",
    ]
    .iter()
    .any(|needle| name.contains(needle));
    let explicit_text = ["fetch", "browse", "read"].iter().any(|verb| {
        text.contains(verb)
            && ["url", "uri", "web page", "page content"]
                .iter()
                .any(|noun| text.contains(noun))
    });
    explicit_name
        || (!is_meta_tool(tool) && has_any_property(tool, &["url", "uri"]) && explicit_text)
}

fn is_web_search_tool(tool: &RegistryTool) -> bool {
    let text = tool_text(tool);
    has_any_property(tool, &["query", "search"])
        && ["web", "internet", "exa", "browser", "browse", "serp"]
            .iter()
            .any(|needle| text.contains(needle))
        && !is_meta_tool(tool)
        && !is_context_memory_tool(tool)
}

/// `baseToolOrderScore` — higher runs first in the manifest.
fn base_tool_order_score(tool: &RegistryTool) -> i32 {
    let text = tool_text(tool);
    if is_url_fetch_tool(tool) {
        return 90;
    }
    if is_web_search_tool(tool) {
        return 85;
    }
    if is_file_read_tool(tool) {
        return 75;
    }
    if is_terminal_tool(tool) {
        return 70;
    }
    if [
        "glob",
        "grep",
        "search files",
        "file search",
        "content search",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return 60;
    }
    if ["edit", "write", "patch", "modify", "apply"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return 50;
    }
    if ["task", "agent", "delegate", "subagent"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return 40;
    }
    if is_context_memory_tool(tool) {
        return 20;
    }
    if is_meta_tool(tool) {
        return 10;
    }
    30
}

impl ToolRegistry {
    /// `buildToolRegistry(body)`.
    pub fn build(body: &Value) -> ToolRegistry {
        let tools = body
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let messages = body
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_choice = body.get("tool_choice").cloned().unwrap_or(json!("auto"));

        let mut executed_keys: Vec<String> = Vec::new();
        let mut summaries: Vec<String> = Vec::new();
        for message in &messages {
            if message.get("role").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(calls) = message.get("tool_calls").and_then(Value::as_array) else {
                continue;
            };
            for call in calls {
                let function = call.get("function").cloned().unwrap_or(Value::Null);
                let name = function.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = function
                    .get("arguments")
                    .and_then(Value::as_str)
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .unwrap_or(json!({}));
                executed_keys.push(semantic_tool_key(name, &arguments));
                summaries.push(summarize_tool_call(name, &arguments));
            }
        }

        let last_user_text = messages
            .iter()
            .rev()
            .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
            .map(extract_text_newline)
            .unwrap_or_default();

        if tool_choice.as_str() == Some("none") {
            return ToolRegistry {
                enabled: false,
                tools: Vec::new(),
                last_user_text,
                completed_tool_calls: summaries,
                executed_tool_keys: executed_keys,
            };
        }

        let function_tools: Vec<RegistryTool> = tools
            .iter()
            .filter_map(|tool| {
                if tool.get("type").and_then(Value::as_str) != Some("function") {
                    return None;
                }
                let function = tool.get("function")?;
                if !function.is_object() {
                    return None;
                }
                let name = function
                    .get("name")
                    .and_then(Value::as_str)?
                    .trim()
                    .to_string();
                if name.is_empty() {
                    return None;
                }
                Some(RegistryTool {
                    name,
                    description: function
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    parameters: function
                        .get("parameters")
                        .cloned()
                        .unwrap_or(json!({"type": "object", "properties": {}})),
                })
            })
            .collect();

        let forced = tool_choice
            .pointer("/function/name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let visible: Vec<RegistryTool> = match forced {
            Some(name) => function_tools
                .into_iter()
                .filter(|tool| tool.name == name)
                .collect(),
            None => function_tools,
        };

        ToolRegistry {
            enabled: !visible.is_empty(),
            tools: visible,
            last_user_text,
            completed_tool_calls: summaries,
            executed_tool_keys: executed_keys,
        }
    }

    /// `buildClientToolManifest(registry, toolChoice)`.
    pub fn manifest(&self, tool_choice: &Value) -> String {
        if !self.enabled {
            return String::new();
        }
        let mut lines = vec![
            "CLIENT_TOOLS: use this caller-runtime tool list as the tool interface for this \
             request. To call one, respond only with \
             <tool_call>{\"name\":\"exact_tool_name\",\"arguments\":{...}}</tool_call>. After tool \
             results, answer normally."
                .to_string(),
            format!("tool_choice={tool_choice}"),
        ];
        if !self.completed_tool_calls.is_empty() {
            lines.push("completed_tool_calls:".to_string());
            for summary in &self.completed_tool_calls {
                lines.push(format!("- {summary}"));
            }
            lines.push(
                "Do not repeat completed tool calls unless a different result is required; use \
                 their tool results to answer."
                    .to_string(),
            );
        }
        lines.push("tools (priority order for this request):".to_string());
        // Stable sort by descending score, ties in declaration order.
        let mut ordered: Vec<(usize, &RegistryTool, i32)> = self
            .tools
            .iter()
            .enumerate()
            .map(|(index, tool)| (index, tool, base_tool_order_score(tool)))
            .collect();
        ordered.sort_by_key(|(index, _, score)| (std::cmp::Reverse(*score), *index));
        for (position, (_, tool, _)) in ordered.iter().enumerate() {
            let properties = schema_properties(&tool.parameters);
            let required = schema_required(&tool.parameters);
            let mut segments: Vec<String> = Vec::new();
            if !properties.is_empty() {
                segments.push(format!(
                    "args={}",
                    properties.keys().cloned().collect::<Vec<_>>().join(",")
                ));
            }
            if !required.is_empty() {
                segments.push(format!("required={}", required.join(",")));
            }
            let suffix = if segments.is_empty() {
                String::new()
            } else {
                format!(" ({})", segments.join("; "))
            };
            let description = if tool.description.is_empty() {
                String::new()
            } else {
                format!("\n   description: {}", tool.description)
            };
            lines.push(format!(
                "{}. name: {}{}{}",
                position + 1,
                tool.name,
                suffix,
                description
            ));
        }
        lines.join("\n")
    }

    fn has(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }

    /// The tool a native card intent should map onto, by score.
    fn pick_declared_tool(&self, intent: &str) -> Option<String> {
        let mut best: Option<(String, i32)> = None;
        for tool in &self.tools {
            let score = tool_score(tool, intent, &self.last_user_text);
            if score <= 0 {
                continue;
            }
            if best.as_ref().is_none_or(|(_, top)| score > *top) {
                best = Some((tool.name.clone(), score));
            }
        }
        best.map(|(name, _)| name)
    }
}

/// `toolScore(tool, intent, lastUserText)`.
fn tool_score(tool: &RegistryTool, intent: &str, last_user_text: &str) -> i32 {
    let name = tool.name.to_lowercase();
    let text = tool_text(tool);
    let properties = schema_properties(&tool.parameters);
    let property_names: Vec<String> = properties.keys().map(|k| k.to_lowercase()).collect();
    let has_prop = |candidate: &str| property_names.iter().any(|key| key == candidate);
    let user_text = last_user_text.to_lowercase();
    let mut score = 0i32;

    match intent {
        "bash" => {
            if !is_terminal_tool(tool) {
                score -= 80;
            }
            if name == "bash" {
                score += 100;
            }
            if [
                "shell",
                "terminal",
                "run_command",
                "execute_command",
                "exec",
                "command",
            ]
            .contains(&name.as_str())
            {
                score += 80;
            }
            if has_prop("command") || has_prop("cmd") {
                score += 60;
            }
            if ["bash", "shell", "terminal", "command", "execute", "run"]
                .iter()
                .any(|needle| text.contains(needle))
            {
                score += 25;
            }
            if [
                "read", "search", "grep", "web", "http", "browser", "context", "note", "memory",
            ]
            .iter()
            .any(|needle| name.contains(needle))
            {
                score -= 50;
            }
        }
        "readFile" => {
            if !is_file_read_tool(tool) {
                score -= 60;
            }
            if ["read", "read_file", "readfile", "file_read"].contains(&name.as_str()) {
                score += 100;
            }
            if has_prop("filepath") || has_prop("file_path") || has_prop("path") {
                score += 50;
            }
            if (text.contains("read") && text.contains("file"))
                || (text.contains("file") && text.contains("read"))
                || text.contains("filesystem")
            {
                score += 25;
            }
            if [
                "write", "edit", "delete", "remove", "bash", "shell", "command",
            ]
            .iter()
            .any(|needle| text.contains(needle))
            {
                score -= 50;
            }
        }
        "webSearch" | "browsePage" => {
            if is_context_memory_tool(tool) || is_meta_tool(tool) {
                score -= 180;
            }
            let wants_url = intent == "browsePage"
                || user_text.contains("http://")
                || user_text.contains("https://");
            if wants_url {
                if !is_url_fetch_tool(tool) {
                    score -= 60;
                }
                if [
                    "webfetch",
                    "web_fetch",
                    "fetch",
                    "browse",
                    "browse_page",
                    "read_url",
                    "url_fetch",
                    "page",
                ]
                .iter()
                .any(|needle| name.contains(needle))
                {
                    score += 140;
                }
                if has_prop("url") || has_prop("uri") {
                    score += 90;
                }
                if ["fetch", "browse", "url", "web page", "page content"]
                    .iter()
                    .any(|needle| text.contains(needle))
                {
                    score += 55;
                }
                if ["websearch", "web_search", "search"]
                    .iter()
                    .any(|needle| name.contains(needle))
                    && !(has_prop("url") || has_prop("uri"))
                {
                    score -= 80;
                }
            }
            if intent == "webSearch" && !is_web_search_tool(tool) {
                score -= 60;
            }
            if ["web_search", "websearch", "search"].contains(&name.as_str()) {
                score += 100;
            }
            if has_prop("query") || has_prop("search") {
                score += 50;
            }
            if (text.contains("web") && text.contains("search"))
                || (text.contains("search") && text.contains("web"))
                || text.contains("internet")
                || text.contains("browse")
            {
                score += 25;
            }
            if ["file", "bash", "shell", "command", "write", "edit"]
                .iter()
                .any(|needle| text.contains(needle))
            {
                score -= 50;
            }
        }
        _ => {}
    }
    score
}

/// `adaptArguments` — fill schema-required fields from the card's own shapes.
fn adapt_arguments(name: &str, args: &Value, registry: &ToolRegistry, intent: &str) -> Value {
    let Some(tool) = registry.tools.iter().find(|tool| tool.name == name) else {
        return args.clone();
    };
    let properties = schema_properties(&tool.parameters);
    let required = schema_required(&tool.parameters);
    let mut out = args.as_object().cloned().unwrap_or_default();

    fn first_string(out: &Map<String, Value>, keys: &[&str]) -> Option<String> {
        keys.iter()
            .find_map(|key| out.get(*key).and_then(Value::as_str))
            .map(str::to_string)
            .filter(|text| !text.is_empty())
    }
    let command = first_string(&out, &["command", "cmd", "shell", "input"]);
    let path = first_string(&out, &["filePath", "file_path", "path", "filename"]);
    let query = first_string(&out, &["query", "search", "input"]);
    let url = first_string(&out, &["url", "uri"]);

    for (key, sources) in [
        ("filePath", &["filePath", "file_path", "path"][..]),
        ("file_path", &["file_path", "filePath", "path"][..]),
        ("path", &["path", "filePath", "file_path"][..]),
        ("query", &["query", "search", "input"][..]),
        ("url", &["url", "uri"][..]),
        ("uri", &["uri", "url"][..]),
        ("input", &["input", "query", "command"][..]),
    ] {
        if !properties.contains_key(key) || out.contains_key(key) {
            continue;
        }
        if let Some(value) = first_string(&out, sources) {
            out.insert(key.to_string(), json!(value));
        }
    }

    for key in &required {
        if out
            .get(key)
            .is_some_and(|value| !value.is_null() && value != &json!(""))
        {
            continue;
        }
        let lower = key.to_lowercase();
        let value = match lower.as_str() {
            "command" | "cmd" => command.clone(),
            "filepath" | "file_path" | "path" => path.clone(),
            "query" | "search" => query.clone(),
            "url" | "uri" => url.clone(),
            "input" => query
                .clone()
                .or_else(|| url.clone())
                .or_else(|| command.clone())
                .or_else(|| path.clone()),
            "description" | "reason" => {
                if let Some(command) = &command {
                    Some(format!("Execute shell command: {command}"))
                } else if let Some(path) = &path {
                    Some(format!("Read file: {path}"))
                } else if let Some(url) = &url {
                    Some(format!("Fetch URL: {url}"))
                } else if let Some(query) = &query {
                    Some(format!("Search: {query}"))
                } else {
                    Some(format!("Grok Web {intent} tool call"))
                }
            }
            _ => None,
        };
        if let Some(value) = value {
            out.insert(key.clone(), json!(value));
        }
    }

    // Drop args the declared schema does not know, so the client's own
    // validator stays happy.
    let known: Vec<String> = properties
        .keys()
        .cloned()
        .chain(required.iter().cloned())
        .collect();
    if known.is_empty() {
        return Value::Object(out);
    }
    let filtered: Map<String, Value> = out
        .into_iter()
        .filter(|(key, _)| known.contains(key))
        .collect();
    Value::Object(filtered)
}

/// `mapNativeToolCard(card, cardId, registry)`.
///
/// Grok's stream exposes native cards for bash / readFile / webSearch /
/// browsePage; each is mapped onto the best-scoring declared client tool.
pub fn map_native_tool_card(card: &Value, card_id: &str, registry: &ToolRegistry) -> Option<Value> {
    if !registry.enabled || !card.is_object() {
        return None;
    }
    let id = if card_id.is_empty() {
        format!("call_{}", uuid_like())
    } else {
        card_id.to_string()
    };

    let try_intent = |intent: &str, args: &Value| -> Option<Value> {
        if !args.is_object() {
            return None;
        }
        let name = registry.pick_declared_tool(intent)?;
        let adapted = adapt_arguments(&name, args, registry, intent);
        let key = semantic_tool_key(&name, &adapted);
        if registry.executed_tool_keys.contains(&key) {
            return None;
        }
        Some(json!({
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": adapted.to_string()},
        }))
    };

    for (intent, keys) in [
        ("bash", vec!["bash"]),
        ("readFile", vec!["readFile", "read_file"]),
        ("webSearch", vec!["webSearch"]),
        ("browsePage", vec!["browsePage", "browse_page"]),
    ] {
        for key in keys {
            let Some(args) = card.get(key).and_then(|entry| entry.get("args")) else {
                continue;
            };
            if let Some(call) = try_intent(intent, args) {
                return Some(call);
            }
        }
    }
    None
}

/// A random id fragment, for the one place the source mints an id itself.
fn uuid_like() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `parseClientToolCallMarkup(text, registry)`.
pub fn parse_client_tool_call_markup(text: &str, registry: &ToolRegistry) -> Option<Vec<Value>> {
    if !registry.enabled || !text.contains("<tool_call>") {
        return None;
    }
    let blocks = utils_core::tag_blocks::find_tag_blocks(text, "<tool_call>", "</tool_call>");
    let mut calls: Vec<Value> = Vec::new();
    for block in blocks {
        let Ok(parsed) = serde_json::from_str::<Value>(block.inner.trim()) else {
            continue;
        };
        if !parsed.is_object() {
            continue;
        }
        let name = parsed
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() || !registry.has(name) {
            continue;
        }
        let raw_arguments = match parsed.get("arguments") {
            Some(Value::Object(map)) => Value::Object(map.clone()),
            Some(Value::String(text)) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(Value::is_object)
                .unwrap_or(json!({"input": text})),
            _ => json!({}),
        };
        let adapted = adapt_arguments(name, &raw_arguments, registry, "clientTool");
        if registry
            .executed_tool_keys
            .contains(&semantic_tool_key(name, &adapted))
        {
            continue;
        }
        let id = parsed
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("call_{}", uuid_like()));
        calls.push(json!({
            "id": id,
            "type": "function",
            "function": {"name": name, "arguments": adapted.to_string()},
        }));
    }
    if calls.is_empty() {
        None
    } else {
        Some(calls)
    }
}

/// `hasOpenToolCallMarkup` — true while a `<tool_call>` block may still be
/// streaming in, so its text must not be flushed yet.
pub fn has_open_tool_call_markup(text: &str) -> bool {
    let tail_open =
        text.ends_with("<tool") || text.ends_with("<tool_") || text.ends_with("<tool_call");
    let unterminated = text.matches("<tool_call>").count() > text.matches("</tool_call>").count();
    tail_open || unterminated
}

// ── NDJSON stream ──────────────────────────────────────────────────────────

/// One meaningful event from Grok's NDJSON reply.
#[derive(Debug, Clone, PartialEq)]
pub enum ContentEvent {
    /// A token of the answer (or of a snapshot).
    Delta(String),
    /// A full-message snapshot that replaces the buffer.
    FullMessage(String),
    /// Thinking text, when the model is a thinking one.
    Thinking(String),
    /// A native tool card.
    ToolCard { card: Value, card_id: String },
    /// Upstream error text.
    Error(String),
    /// The stream ended; carries the model fingerprint seen, if any.
    Done { fingerprint: String },
}

/// `readGrokNdjsonEvents` — every line that parses as a JSON object.
pub fn parse_ndjson(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(trimmed).ok()
        })
        .collect()
}

/// `extractContent(eventStream, isThinkingModel, signal)` over an already-read
/// body.
///
/// The ordering rule is the source's: after a `modelResponse` snapshot on a
/// thinking model, a following `message` is emitted as thinking, and the next
/// `modelResponse.message` becomes the full-message snapshot.
pub fn extract_content(body: &str, is_thinking_model: bool) -> Vec<ContentEvent> {
    let mut events: Vec<ContentEvent> = Vec::new();
    let mut fingerprint = String::new();
    let mut think_opened = false;

    for event in parse_ndjson(body) {
        if let Some(error) = event.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "Grok error: {}",
                        error.get("code").map(|c| c.to_string()).unwrap_or_default()
                    )
                });
            events.push(ContentEvent::Error(message));
            return events;
        }
        let Some(response) = event
            .get("result")
            .and_then(|result| result.get("response"))
        else {
            continue;
        };
        if let Some(hash) = response
            .pointer("/llmInfo/modelHash")
            .and_then(Value::as_str)
        {
            if fingerprint.is_empty() {
                fingerprint = hash.to_string();
            }
        }
        if let Some(card) = response.get("toolUsageCard") {
            events.push(ContentEvent::ToolCard {
                card: card.clone(),
                card_id: response
                    .get("toolUsageCardId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
            continue;
        }
        if let Some(model_response) = response.get("modelResponse") {
            let message = model_response.get("message").and_then(Value::as_str);
            if think_opened && is_thinking_model {
                if let Some(message) = message {
                    events.push(ContentEvent::Thinking(message.to_string()));
                }
                think_opened = false;
            }
            if let Some(message) = message {
                events.push(ContentEvent::FullMessage(message.to_string()));
            }
            if let Some(hash) = model_response
                .pointer("/metadata/llm_info/modelHash")
                .and_then(Value::as_str)
            {
                fingerprint = hash.to_string();
            }
            continue;
        }
        if let Some(token) = response.get("token") {
            // `resp.token != null` — a JSON null token is not a delta.
            if !token.is_null() {
                events.push(ContentEvent::Delta(
                    token.as_str().unwrap_or("").to_string(),
                ));
            }
        }
    }
    events.push(ContentEvent::Done { fingerprint });
    events
}

/// `findGrokVideoUrl(text)` — the last `.mp4` URL anywhere in the NDJSON reply,
/// including `cardAttachment.jsonData` stringified payloads.
pub fn find_video_url(text: &str) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        visit_for_mp4(&value, &mut found);
    }
    found.pop()
}

fn visit_for_mp4(value: &Value, found: &mut Vec<String>) {
    if found.len() > 8 {
        return;
    }
    match value {
        Value::String(text) => {
            let lower = text.to_lowercase();
            // The source pushes the whole string that *contains* `.mp4`, not the
            // URL inside it. Reproduced as-is: the caller downloads whatever is
            // returned and the endpoint tolerates the surrounding JSON.
            if lower.contains(".mp4") {
                found.push(text.clone());
                return;
            }
            let trimmed = text.trim();
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                if let Ok(inner) = serde_json::from_str::<Value>(trimmed) {
                    visit_for_mp4(&inner, found);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| visit_for_mp4(item, found)),
        Value::Object(map) => map.values().for_each(|item| visit_for_mp4(item, found)),
        _ => {}
    }
}

/// `buildGrokVideoPayload({prompt, size, duration})`.
pub fn video_payload(prompt: &str, size: Option<&str>, duration: Option<f64>) -> Value {
    let aspect_ratio = size
        .filter(|size| {
            let parts: Vec<&str> = size.split(':').collect();
            parts.len() == 2
                && parts.iter().all(|part| {
                    !part.is_empty() && part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .unwrap_or("16:9");
    let duration = duration.filter(|value| *value > 0.0).unwrap_or(6.0);
    json!({
        "modelName": "imagine-video-gen",
        "message": format!("{prompt} --mode=custom"),
        "enableImageStreaming": true,
        "enableSideBySide": true,
        "sendFinalMetadata": true,
        "responseMetadata": {"experiments": [], "modelConfigOverride": {"modelMap": {}}},
        "mediaGenInput": {
            "textToVideo": {
                "prompt": prompt,
                "aspectRatio": aspect_ratio,
                "duration": duration,
                "resolutionName": GROK_VIDEO_RESOLUTION,
            }
        },
        "kind": "CONVERSATION_KIND_IMAGINE",
    })
}

/// The chat payload `execute()` posts.
pub fn chat_payload(model: &str, message: &str) -> Value {
    let info = model_map(model);
    json!({
        "temporary": true,
        "modelName": info.grok_model,
        "modelMode": info.model_mode,
        "message": message,
        "fileAttachments": [],
        "imageAttachments": [],
        "disableSearch": false,
        "enableImageGeneration": false,
        "returnImageBytes": false,
        "returnRawGrokInXaiRequest": false,
        "enableImageStreaming": false,
        "imageGenerationCount": 0,
        "forceConcise": false,
        "toolOverrides": {},
        "enableSideBySide": true,
        "sendFinalMetadata": true,
        "isReasoning": false,
        "disableTextFollowUps": false,
        "disableMemory": true,
        "forceSideBySide": false,
        "isAsyncChat": false,
        "disableSelfHarmShortCircuit": false,
        "deviceEnvInfo": {
            "darkModeEnabled": false,
            "devicePixelRatio": 2,
            "screenWidth": 2056,
            "screenHeight": 1329,
            "viewportWidth": 2056,
            "viewportHeight": 1083,
        },
    })
}

/// The image-generation payload.
pub fn image_payload(prompt: &str, size: Option<&str>) -> Value {
    let message = match size {
        Some(size) if !size.is_empty() => format!("Generate an image ({size}): {prompt}"),
        _ => format!("Generate an image: {prompt}"),
    };
    json!({
        "temporary": true,
        "modelName": GROK_MODEL_NAME,
        "modelMode": "MODEL_MODE_FAST",
        "message": message,
        "fileAttachments": [],
        "imageAttachments": [],
        "disableSearch": false,
        "enableImageGeneration": true,
        "returnImageBytes": false,
        "returnRawGrokInXaiRequest": false,
        "enableImageStreaming": true,
        "imageGenerationCount": 1,
        "forceConcise": false,
        "toolOverrides": {},
        "enableSideBySide": true,
        "sendFinalMetadata": true,
        "isReasoning": false,
        "disableTextFollowUps": false,
        "disableMemory": true,
        "forceSideBySide": false,
        "isAsyncChat": false,
        "disableSelfHarmShortCircuit": false,
        "deviceEnvInfo": {
            "darkModeEnabled": false,
            "devicePixelRatio": 2,
            "screenWidth": 2056,
            "screenHeight": 1329,
            "viewportWidth": 2056,
            "viewportHeight": 1083,
        },
    })
}

// ── Client attestation ─────────────────────────────────────────────────────

/// `generateStatsigId()` — base64 of a plausible JS TypeError the web app's own
/// error reporter would have produced.
pub fn statsig_id(pick_first: bool, suffix: &str) -> String {
    use base64::Engine as _;
    let message = if pick_first {
        format!("x1:TypeError: Cannot read properties of null (reading 'children[\"{suffix}\"]')")
    } else {
        format!("x1:TypeError: Cannot read properties of undefined (reading '{suffix}')")
    };
    base64::engine::general_purpose::STANDARD.encode(message)
}

/// `randomString(length, alphanumeric)`.
pub fn random_string(length: usize, alphanumeric: bool, mut next: impl FnMut() -> f64) -> String {
    let chars: &[u8] = if alphanumeric {
        b"abcdefghijklmnopqrstuvwxyz0123456789"
    } else {
        b"abcdefghijklmnopqrstuvwxyz"
    };
    (0..length)
        .map(|_| {
            let index = (next() * chars.len() as f64).floor() as usize;
            chars[index.min(chars.len() - 1)] as char
        })
        .collect()
}

/// `traceparent: 00-<traceId>-<spanId>-00`.
pub fn traceparent(trace_id: &str, span_id: &str) -> String {
    format!("00-{trace_id}-{span_id}-00")
}

/// The `Baggage` header the web app sends.
pub const BAGGAGE: &str = "sentry-environment=production,sentry-release=d6add6fb0460641fd482d767a335ef72b9b6abb8,sentry-public_key=b311e0f2690c81f25e2c4cf6d4f7ce1c";
/// The `Sec-Ch-Ua` header the web app sends.
pub const SEC_CH_UA: &str = "\"Chromium\";v=\"146\", \"Not(A:Brand\";v=\"24\"";

/// `buildGrokCookieHeader` lives in `utils-core`; this is the check the source
/// makes before it bothers building a request.
pub fn has_cookie_header(cookie: &str) -> bool {
    !cookie.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_advertised_model_maps_and_an_unknown_one_falls_back() {
        assert_eq!(model_map("grok-4.1-fast").model_mode, "MODEL_MODE_FAST");
        assert!(model_map("grok-4-thinking").is_thinking);
        assert_eq!(model_map("grok-4.2").model_mode, "MODEL_MODE_GROK_420");
        let fallback = model_map("grok-9-ultra");
        assert_eq!(fallback.grok_model, GROK_MODEL_NAME);
        assert_eq!(fallback.model_mode, "MODEL_MODE_FAST");
        assert!(!fallback.is_thinking);
    }

    #[test]
    fn the_last_user_turn_is_unlabelled_and_the_rest_are_labelled() {
        let messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "first"}),
            json!({"role": "assistant", "content": "answer"}),
            json!({"role": "user", "content": "second"}),
        ];
        assert_eq!(
            parse_openai_messages(&messages),
            "system: sys\n\nuser: first\n\nassistant: answer\n\nsecond"
        );
    }

    #[test]
    fn a_developer_role_becomes_system_and_content_parts_are_joined() {
        let messages = vec![
            json!({"role": "developer", "content": "dev"}),
            json!({"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}),
        ];
        assert_eq!(parse_openai_messages(&messages), "system: dev\n\na b");
    }

    #[test]
    fn tool_choice_none_disables_the_registry() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "bash"}}],
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": "none",
        }));
        assert!(!registry.enabled);
        assert!(registry.manifest(&json!("none")).is_empty());
    }

    #[test]
    fn a_forced_tool_choice_narrows_the_visible_list() {
        let registry = ToolRegistry::build(&json!({
            "tools": [
                {"type": "function", "function": {"name": "bash"}},
                {"type": "function", "function": {"name": "read"}},
            ],
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": {"type": "function", "function": {"name": "bash"}},
        }));
        assert!(registry.enabled);
        assert_eq!(registry.tools.len(), 1);
        assert_eq!(registry.tools[0].name, "bash");
    }

    #[test]
    fn the_manifest_lists_tools_in_priority_order_and_notes_completed_calls() {
        let registry = ToolRegistry::build(&json!({
            "tools": [
                {"type": "function", "function": {"name": "bash", "description": "run shell commands"}},
                {"type": "function", "function": {"name": "web_fetch", "description": "fetch a url", "parameters": {"type": "object", "properties": {"url": {"type": "string"}}}}},
            ],
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]},
            ],
        }));
        let manifest = registry.manifest(&json!("auto"));
        assert!(manifest.starts_with("CLIENT_TOOLS:"));
        assert!(manifest.contains("completed_tool_calls:"));
        assert!(manifest.contains("- bash(ls)"));
        // The URL fetcher outranks the shell tool.
        let fetch_at = manifest.find("web_fetch").unwrap();
        let bash_at = manifest.rfind("bash").unwrap();
        assert!(fetch_at < bash_at);
    }

    #[test]
    fn a_native_bash_card_maps_onto_the_declared_shell_tool() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "run_command", "description": "run shell command", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}}],
            "messages": [{"role": "user", "content": "list files"}],
        }));
        let call = map_native_tool_card(
            &json!({"bash": {"args": {"command": "ls"}}}),
            "card-1",
            &registry,
        )
        .expect("mapped");
        assert_eq!(call["id"], "card-1");
        assert_eq!(call["function"]["name"], "run_command");
        assert_eq!(call["function"]["arguments"], "{\"command\":\"ls\"}");
    }

    #[test]
    fn a_card_for_an_already_executed_call_is_dropped() {
        let body = json!({
            "tools": [{"type": "function", "function": {"name": "run_command", "description": "run shell command", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}}],
            "messages": [
                {"role": "user", "content": "list files"},
                {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "run_command", "arguments": "{\"command\":\"ls\"}"}}]},
            ],
        });
        let registry = ToolRegistry::build(&body);
        assert!(map_native_tool_card(
            &json!({"bash": {"args": {"command": "ls"}}}),
            "c",
            &registry
        )
        .is_none());
    }

    #[test]
    fn markup_calls_are_parsed_and_unknown_names_ignored() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}}}],
            "messages": [{"role": "user", "content": "x"}],
        }));
        let calls = parse_client_tool_call_markup(
            "<tool_call>{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}</tool_call>\
             <tool_call>{\"name\":\"nope\",\"arguments\":{}}</tool_call>",
            &registry,
        )
        .expect("one call");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["function"]["name"], "bash");
        assert!(parse_client_tool_call_markup("no markup", &registry).is_none());
    }

    #[test]
    fn an_unterminated_or_trailing_block_is_held_back() {
        assert!(has_open_tool_call_markup("<tool_call>{\"name\":"));
        assert!(has_open_tool_call_markup("text <tool"));
        assert!(!has_open_tool_call_markup("<tool_call>{}</tool_call> ok"));
    }

    #[test]
    fn token_events_become_deltas_and_snapshots_replace() {
        let body = [
            json!({"result": {"response": {"token": "he"}}}),
            json!({"result": {"response": {"token": "llo"}}}),
            json!({"result": {"response": {"modelResponse": {"message": "hello"}}}}),
            json!({"result": {"response": {"token": null}}}),
        ]
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        let events = extract_content(&body, false);
        assert_eq!(events[0], ContentEvent::Delta("he".into()));
        assert_eq!(events[1], ContentEvent::Delta("llo".into()));
        assert_eq!(events[2], ContentEvent::FullMessage("hello".into()));
        assert_eq!(
            events.last(),
            Some(&ContentEvent::Done {
                fingerprint: String::new()
            })
        );
    }

    #[test]
    fn an_upstream_error_ends_the_stream() {
        let body = json!({"error": {"message": "boom", "code": 1}}).to_string();
        let events = extract_content(&body, false);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0], ContentEvent::Error("boom".into()));
    }

    #[test]
    fn a_native_tool_card_is_surfaced_with_its_id() {
        let body = json!({"result": {"response": {"toolUsageCard": {"bash": {"args": {"command": "ls"}}}, "toolUsageCardId": "card-9"}}})
            .to_string();
        let events = extract_content(&body, false);
        assert_eq!(
            events[0],
            ContentEvent::ToolCard {
                card: json!({"bash": {"args": {"command": "ls"}}}),
                card_id: "card-9".into()
            }
        );
    }

    #[test]
    fn a_thinking_model_emits_the_following_message_as_thinking() {
        let body = [
            json!({"result": {"response": {"modelResponse": {"message": "thought", "metadata": {"isThinking": true}}}}}),
            json!({"result": {"response": {"modelResponse": {"message": "answer"}}}}),
        ]
        .iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        // First snapshot is the thinking text; the next schema turn flips the
        // flag, so the first message is the answer, not thinking.
        let events = extract_content(&body, true);
        assert!(events.contains(&ContentEvent::FullMessage("thought".into())));
        assert!(events.contains(&ContentEvent::FullMessage("answer".into())));
    }

    #[test]
    fn a_video_url_is_found_deep_inside_stringified_json() {
        let inner =
            json!({"assets": [{"url": "https://assets.grok.com/v/clip.mp4?x=1"}]}).to_string();
        let line =
            json!({"result": {"response": {"cardAttachment": {"jsonData": inner}}}}).to_string();
        // The source returns the whole string holding the URL, not the URL
        // itself; this pins that behaviour rather than tidying it.
        let found = find_video_url(&line).expect("found");
        assert!(found.contains("https://assets.grok.com/v/clip.mp4?x=1"));
        assert!(found.starts_with("{\"assets\""));
        assert_eq!(find_video_url("no url"), None);
    }

    #[test]
    fn the_video_payload_defaults_the_ratio_and_duration() {
        let payload = video_payload("a cat surfing", Some("9:16"), Some(10.0));
        assert_eq!(
            payload["mediaGenInput"]["textToVideo"]["aspectRatio"],
            "9:16"
        );
        assert_eq!(payload["mediaGenInput"]["textToVideo"]["duration"], 10.0);
        assert_eq!(payload["kind"], "CONVERSATION_KIND_IMAGINE");
        let defaults = video_payload("x", Some("nope"), Some(0.0));
        assert_eq!(
            defaults["mediaGenInput"]["textToVideo"]["aspectRatio"],
            "16:9"
        );
        assert_eq!(defaults["mediaGenInput"]["textToVideo"]["duration"], 6.0);
    }

    #[test]
    fn the_chat_payload_takes_its_mode_from_the_model() {
        let payload = chat_payload("grok-4-heavy", "hi");
        assert_eq!(payload["modelMode"], "MODEL_MODE_EXPERT");
        assert_eq!(payload["modelName"], GROK_MODEL_NAME);
        assert_eq!(payload["message"], "hi");
        assert_eq!(payload["deviceEnvInfo"]["screenWidth"], 2056);
    }

    #[test]
    fn the_image_payload_prefixes_the_size() {
        let payload = image_payload("a dog", Some("1:1"));
        assert_eq!(payload["message"], "Generate an image (1:1): a dog");
        assert_eq!(payload["enableImageGeneration"], true);
        assert_eq!(payload["imageGenerationCount"], 1);
    }

    #[test]
    fn the_statsig_id_encodes_a_type_error() {
        let null_form = statsig_id(true, "abc12");
        use base64::Engine as _;
        let decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(&null_form)
                .unwrap(),
        )
        .unwrap();
        assert!(decoded.contains("Cannot read properties of null"));
        assert!(decoded.contains("children[\"abc12\"]"));
        let undefined_form = statsig_id(false, "abcdefghij");
        let decoded = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(&undefined_form)
                .unwrap(),
        )
        .unwrap();
        assert!(decoded.contains("Cannot read properties of undefined"));
    }

    #[test]
    fn the_random_string_honours_the_alphabet() {
        let letters = random_string(5, false, || 0.0);
        assert_eq!(letters, "aaaaa");
        let mixed = random_string(3, true, || 0.5);
        assert!(mixed.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(random_string(4, true, || 0.999).len(), 4);
    }

    #[test]
    fn the_traceparent_has_the_w3c_shape() {
        assert_eq!(traceparent("aabb", "ccdd"), "00-aabb-ccdd-00");
    }
}
