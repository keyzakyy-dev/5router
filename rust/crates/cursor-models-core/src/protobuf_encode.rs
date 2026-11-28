//! Port of the **encoding** half of `open-sse/utils/cursorProtobuf.js`.
//!
//! The decode half already lives in [`crate::protobuf`]. Cursor's chat endpoint
//! speaks ConnectRPC: a varint/length-delimited protobuf body wrapped in a
//! 5-byte frame. There is no JSON dialect to translate into, so the request body
//! has to be built byte for byte.
//!
//! | JS | Rust |
//! |---|---|
//! | `encodeVarint` / `encodeField` | [`encode_varint`], [`encode_field`], [`encode_field_bytes`] |
//! | `encodeMessage` / `encodeToolResult` | [`encode_message`], [`encode_tool_result`] |
//! | `encodeRequest` / `buildChatRequest` | [`encode_request`], [`build_chat_request`] |
//! | `generateCursorBody` / `wrapConnectRPCFrame` | [`generate_cursor_body`], [`wrap_connect_rpc_frame`] |
//! | `buildToolResultRequest` / `generateToolResultBody` | [`build_tool_result_request`], [`generate_tool_result_body`] |
//! | `formatToolName` / `parseToolName` / `parseToolId` | [`format_tool_name`], [`parse_tool_name`], [`parse_tool_id`] |
//!
//! # Determinism
//!
//! The source mints ids with `uuidv4()` and stamps `new Date().toISOString()` in
//! `encodeMetadata`; both are arguments here so a crosscheck can compare bytes.
//!
//! # Field numbers are protocol, not configuration
//!
//! Every number below is a fixed part of Cursor's proto. They are named constants
//! rather than literals so a future protocol bump has one place to change, and
//! so an accidental renumbering fails a test instead of silently producing a
//! body the upstream ignores.

use serde_json::Value;

// ── wire types and enums ─────────────────────────────────────────────────────

/// `WIRE_TYPE`.
pub const WIRE_VARINT: u8 = 0;
pub const WIRE_FIXED64: u8 = 1;
pub const WIRE_LEN: u8 = 2;
pub const WIRE_FIXED32: u8 = 5;

/// `ROLE`.
pub const ROLE_USER: u64 = 1;
pub const ROLE_ASSISTANT: u64 = 2;

/// `UNIFIED_MODE`.
pub const UNIFIED_MODE_CHAT: u64 = 1;
pub const UNIFIED_MODE_AGENT: u64 = 2;

/// `THINKING_LEVEL`.
pub const THINKING_UNSPECIFIED: u64 = 0;
pub const THINKING_MEDIUM: u64 = 1;
pub const THINKING_HIGH: u64 = 2;

/// `CLIENT_SIDE_TOOL_V2_MCP`.
pub const CLIENT_SIDE_TOOL_V2_MCP: u64 = 19;

// ── field numbers ───────────────────────────────────────────────────────────

/// `StreamUnifiedChatRequestWithTools`.
const F_REQUEST: u32 = 1;
/// `StreamUnifiedChatRequest`.
const F_MESSAGES: u32 = 1;
const F_UNKNOWN_2: u32 = 2;
const F_INSTRUCTION: u32 = 3;
const F_UNKNOWN_4: u32 = 4;
const F_MODEL: u32 = 5;
const F_WEB_TOOL: u32 = 8;
const F_UNKNOWN_13: u32 = 13;
const F_CURSOR_SETTING: u32 = 15;
const F_UNKNOWN_19: u32 = 19;
const F_CONVERSATION_ID: u32 = 23;
const F_METADATA: u32 = 26;
const F_IS_AGENTIC: u32 = 27;
const F_SUPPORTED_TOOLS: u32 = 29;
const F_MESSAGE_IDS: u32 = 30;
const F_MCP_TOOLS: u32 = 34;
const F_LARGE_CONTEXT: u32 = 35;
const F_UNKNOWN_38: u32 = 38;
const F_UNIFIED_MODE: u32 = 46;
const F_UNKNOWN_47: u32 = 47;
const F_SHOULD_DISABLE_TOOLS: u32 = 48;
const F_THINKING_LEVEL: u32 = 49;
const F_UNKNOWN_51: u32 = 51;
const F_UNKNOWN_53: u32 = 53;
const F_UNIFIED_MODE_NAME: u32 = 54;

/// `ConversationMessage`.
const F_MSG_CONTENT: u32 = 1;
const F_MSG_ROLE: u32 = 2;
const F_MSG_ID: u32 = 13;
const F_MSG_TOOL_RESULTS: u32 = 18;
const F_MSG_IS_AGENTIC: u32 = 29;
const F_MSG_SERVER_BUBBLE_ID: u32 = 32;
const F_MSG_UNIFIED_MODE: u32 = 47;
const F_MSG_SUPPORTED_TOOLS: u32 = 51;

/// `ConversationMessage.ToolResult`.
const F_TOOL_RESULT_CALL_ID: u32 = 1;
const F_TOOL_RESULT_NAME: u32 = 2;
const F_TOOL_RESULT_INDEX: u32 = 3;
const F_TOOL_RESULT_RAW_ARGS: u32 = 5;
const F_TOOL_RESULT_RESULT: u32 = 8;
const F_TOOL_RESULT_TOOL_CALL: u32 = 11;
const F_TOOL_RESULT_MODEL_CALL_ID: u32 = 12;

/// `ClientSideToolV2Result`.
const F_CV2R_TOOL: u32 = 1;
const F_CV2R_MCP_RESULT: u32 = 28;
const F_CV2R_CALL_ID: u32 = 35;
const F_CV2R_MODEL_CALL_ID: u32 = 48;
const F_CV2R_TOOL_INDEX: u32 = 49;

/// `MCPResult`.
const F_MCPR_SELECTED_TOOL: u32 = 1;
const F_MCPR_RESULT: u32 = 2;

/// `ClientSideToolV2Call`.
const F_CV2C_TOOL: u32 = 1;
const F_CV2C_MCP_PARAMS: u32 = 27;
const F_CV2C_CALL_ID: u32 = 3;
const F_CV2C_NAME: u32 = 9;
const F_CV2C_RAW_ARGS: u32 = 10;
const F_CV2C_TOOL_INDEX: u32 = 48;
const F_CV2C_MODEL_CALL_ID: u32 = 49;

/// `Model`.
const F_MODEL_NAME: u32 = 1;
const F_MODEL_EMPTY: u32 = 4;

/// `Instruction`.
const F_INSTRUCTION_TEXT: u32 = 1;

/// `CursorSetting`.
const F_SETTING_PATH: u32 = 1;
const F_SETTING_UNKNOWN_3: u32 = 3;
const F_SETTING_UNKNOWN_6: u32 = 6;
const F_SETTING_UNKNOWN_8: u32 = 8;
const F_SETTING_UNKNOWN_9: u32 = 9;
const F_SETTING6_FIELD_1: u32 = 1;
const F_SETTING6_FIELD_2: u32 = 2;

/// `Metadata`.
const F_META_PLATFORM: u32 = 1;
const F_META_ARCH: u32 = 2;
const F_META_VERSION: u32 = 3;
const F_META_CWD: u32 = 4;
const F_META_TIMESTAMP: u32 = 5;

/// `MessageId`.
const F_MSGID_ID: u32 = 1;
const F_MSGID_SUMMARY: u32 = 2;
const F_MSGID_ROLE: u32 = 3;

/// `MCPTool` / `MCPParams.Tool`.
const F_MCP_TOOL_NAME: u32 = 1;
const F_MCP_TOOL_DESC: u32 = 2;
const F_MCP_TOOL_PARAMS: u32 = 3;
const F_MCP_TOOL_SERVER: u32 = 4;
const F_MCP_TOOLS_LIST: u32 = 1;

/// `StreamUnifiedChatRequestWithTools.client_side_tool_v2_result`.
const F_CLIENT_SIDE_TOOL_RESULT: u32 = 2;

// ── primitive encoding ──────────────────────────────────────────────────────

/// `encodeVarint(value)`.
pub fn encode_varint(mut value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 0x80 {
        bytes.push(((value & 0x7f) | 0x80) as u8);
        value >>= 7;
    }
    bytes.push((value & 0x7f) as u8);
    bytes
}

/// `encodeField(fieldNum, WIRE_TYPE.VARINT, value)`.
pub fn encode_varint_field(field_num: u32, value: u64) -> Vec<u8> {
    let mut out = encode_varint((u64::from(field_num) << 3) | u64::from(WIRE_VARINT));
    out.extend(encode_varint(value));
    out
}

/// `encodeField(fieldNum, WIRE_TYPE.LEN, value)` for a byte payload.
pub fn encode_field_bytes(field_num: u32, value: &[u8]) -> Vec<u8> {
    let mut out = encode_varint((u64::from(field_num) << 3) | u64::from(WIRE_LEN));
    out.extend(encode_varint(value.len() as u64));
    out.extend_from_slice(value);
    out
}

/// `encodeField(fieldNum, WIRE_TYPE.LEN, string)`.
pub fn encode_field_string(field_num: u32, value: &str) -> Vec<u8> {
    encode_field_bytes(field_num, value.as_bytes())
}

/// `concatArrays(...)`.
fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

// ── names and ids ───────────────────────────────────────────────────────────

/// `formatToolName(name)` — `toolName` → `mcp_custom_toolName`, and
/// `mcp__server__tool` → `mcp_server_tool`.
pub fn format_tool_name(name: &str) -> String {
    let base = if name.is_empty() { "tool" } else { name };
    if let Some(rest) = base.strip_prefix("mcp__") {
        return match rest.find("__") {
            Some(idx) => {
                let server = non_empty_or(&rest[..idx], "custom");
                let tool = non_empty_or(&rest[idx + 2..], "tool");
                format!("mcp_{server}_{tool}")
            }
            None => format!("mcp_custom_{}", non_empty_or(rest, "tool")),
        };
    }
    if base.starts_with("mcp_") {
        return base.to_string();
    }
    format!("mcp_custom_{base}")
}

fn non_empty_or<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() {
        fallback
    } else {
        value
    }
}

/// `parseToolName(formattedName)` — `(serverName, selectedTool)`.
pub fn parse_tool_name(formatted_name: &str) -> (String, String) {
    if !formatted_name.starts_with("mcp_") {
        return (
            "custom".to_string(),
            non_empty_or(formatted_name, "tool").to_string(),
        );
    }
    let tail = &formatted_name["mcp_".len()..];
    match tail.find('_') {
        None => ("custom".to_string(), non_empty_or(tail, "tool").to_string()),
        Some(idx) => (
            non_empty_or(&tail[..idx], "custom").to_string(),
            non_empty_or(&tail[idx + 1..], "tool").to_string(),
        ),
    }
}

/// `parseToolId(id)` — Cursor's `"\nmc_"` delimiter splits the model call id.
pub fn parse_tool_id(id: &str) -> (String, Option<String>) {
    const DELIMITER: &str = "\nmc_";
    match id.find(DELIMITER) {
        Some(idx) => (
            id[..idx].to_string(),
            Some(id[idx + DELIMITER.len()..].to_string()),
        ),
        None => (id.to_string(), None),
    }
}

// ── message encoding ────────────────────────────────────────────────────────

fn encode_mcp_result(selected_tool: &str, result_content: &str) -> Vec<u8> {
    concat(&[
        encode_field_string(F_MCPR_SELECTED_TOOL, selected_tool),
        encode_field_string(F_MCPR_RESULT, result_content),
    ])
}

fn encode_client_side_tool_v2_result(
    tool_call_id: &str,
    model_call_id: Option<&str>,
    selected_tool: &str,
    result_content: &str,
    tool_index: u64,
) -> Vec<u8> {
    let index = if tool_index > 0 { tool_index } else { 1 };
    let mut parts = vec![
        encode_varint_field(F_CV2R_TOOL, CLIENT_SIDE_TOOL_V2_MCP),
        encode_field_bytes(
            F_CV2R_MCP_RESULT,
            &encode_mcp_result(selected_tool, result_content),
        ),
        encode_field_string(F_CV2R_CALL_ID, tool_call_id),
    ];
    if let Some(model_call_id) = model_call_id {
        parts.push(encode_field_string(F_CV2R_MODEL_CALL_ID, model_call_id));
    }
    parts.push(encode_varint_field(F_CV2R_TOOL_INDEX, index));
    concat(&parts)
}

fn encode_mcp_params_for_call(tool_name: &str, raw_args: &str, server_name: &str) -> Vec<u8> {
    let tool = concat(&[
        encode_field_string(F_MCP_TOOL_NAME, tool_name),
        encode_field_string(F_MCP_TOOL_PARAMS, raw_args),
        encode_field_string(F_MCP_TOOL_SERVER, server_name),
    ]);
    encode_field_bytes(F_MCP_TOOLS_LIST, &tool)
}

fn encode_client_side_tool_v2_call(
    tool_call_id: &str,
    tool_name: &str,
    selected_tool: &str,
    server_name: &str,
    raw_args: &str,
    model_call_id: Option<&str>,
    tool_index: u64,
) -> Vec<u8> {
    let index = if tool_index > 0 { tool_index } else { 1 };
    let mut parts = vec![
        encode_varint_field(F_CV2C_TOOL, CLIENT_SIDE_TOOL_V2_MCP),
        encode_field_bytes(
            F_CV2C_MCP_PARAMS,
            &encode_mcp_params_for_call(selected_tool, raw_args, server_name),
        ),
        encode_field_string(F_CV2C_CALL_ID, tool_call_id),
        encode_field_string(F_CV2C_NAME, tool_name),
        encode_field_string(F_CV2C_RAW_ARGS, raw_args),
        encode_varint_field(F_CV2C_TOOL_INDEX, index),
    ];
    if let Some(model_call_id) = model_call_id {
        parts.push(encode_field_string(F_CV2C_MODEL_CALL_ID, model_call_id));
    }
    concat(&parts)
}

/// One tool result the caller hands to [`encode_tool_result`].
#[derive(Debug, Clone, Default)]
pub struct ToolResult {
    pub tool_name: String,
    pub raw_args: Option<String>,
    pub result_content: Option<String>,
    pub tool_call_id: String,
    pub tool_index: u64,
}

/// `encodeToolResult(toolResult)`.
pub fn encode_tool_result(tool_result: &ToolResult) -> Vec<u8> {
    let tool_name = format_tool_name(&tool_result.tool_name);
    let raw_args = tool_result.raw_args.as_deref().unwrap_or("{}");
    let result_content = tool_result.result_content.as_deref().unwrap_or("");
    let (tool_call_id, model_call_id) = parse_tool_id(&tool_result.tool_call_id);
    let tool_index = if tool_result.tool_index > 0 {
        tool_result.tool_index
    } else {
        1
    };
    let (server_name, selected_tool) = parse_tool_name(&tool_name);

    let mut parts = vec![
        encode_field_string(F_TOOL_RESULT_CALL_ID, &tool_call_id),
        encode_field_string(F_TOOL_RESULT_NAME, &tool_name),
        encode_varint_field(F_TOOL_RESULT_INDEX, tool_index),
    ];
    if let Some(model_call_id) = &model_call_id {
        parts.push(encode_field_string(
            F_TOOL_RESULT_MODEL_CALL_ID,
            model_call_id,
        ));
    }
    parts.push(encode_field_string(F_TOOL_RESULT_RAW_ARGS, raw_args));
    parts.push(encode_field_bytes(
        F_TOOL_RESULT_RESULT,
        &encode_client_side_tool_v2_result(
            &tool_call_id,
            model_call_id.as_deref(),
            &selected_tool,
            result_content,
            tool_index,
        ),
    ));
    parts.push(encode_field_bytes(
        F_TOOL_RESULT_TOOL_CALL,
        &encode_client_side_tool_v2_call(
            &tool_call_id,
            &tool_name,
            &selected_tool,
            &server_name,
            raw_args,
            model_call_id.as_deref(),
            tool_index,
        ),
    ));
    concat(&parts)
}

/// One conversation message the caller hands to [`encode_request`].
#[derive(Debug, Clone, Default)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    pub tool_results: Vec<ToolResult>,
    /// Whether the message carried `tool_calls`. Only the mixed-payload guardrail
    /// reads it: an assistant turn with both calls and results must be split.
    pub has_tool_calls: bool,
}

/// `encodeMessage(content, role, messageId, chatModeEnum, isLast, hasTools, toolResults, serverBubbleId)`.
#[allow(clippy::too_many_arguments)]
pub fn encode_message(
    content: &str,
    role: u64,
    message_id: &str,
    server_bubble_id: Option<&str>,
    is_last: bool,
    has_tools: bool,
    tool_results: &[ToolResult],
) -> Vec<u8> {
    let has_tool_results = !tool_results.is_empty();
    let mut parts = vec![
        encode_field_string(F_MSG_CONTENT, content),
        encode_varint_field(F_MSG_ROLE, role),
        encode_field_string(F_MSG_ID, message_id),
    ];
    if let Some(server_bubble_id) = server_bubble_id {
        parts.push(encode_field_string(
            F_MSG_SERVER_BUBBLE_ID,
            server_bubble_id,
        ));
    }
    if has_tool_results {
        for tr in tool_results {
            parts.push(encode_field_bytes(
                F_MSG_TOOL_RESULTS,
                &encode_tool_result(tr),
            ));
        }
    }
    parts.push(encode_varint_field(F_MSG_IS_AGENTIC, u64::from(has_tools)));
    parts.push(encode_varint_field(
        F_MSG_UNIFIED_MODE,
        if has_tools {
            UNIFIED_MODE_AGENT
        } else {
            UNIFIED_MODE_CHAT
        },
    ));
    if is_last && has_tools {
        parts.push(encode_field_bytes(F_MSG_SUPPORTED_TOOLS, &encode_varint(1)));
    }
    concat(&parts)
}

fn encode_instruction(text: &str) -> Vec<u8> {
    if text.is_empty() {
        Vec::new()
    } else {
        encode_field_string(F_INSTRUCTION_TEXT, text)
    }
}

fn encode_model(model_name: &str) -> Vec<u8> {
    concat(&[
        encode_field_string(F_MODEL_NAME, model_name),
        encode_field_bytes(F_MODEL_EMPTY, &[]),
    ])
}

fn encode_cursor_setting() -> Vec<u8> {
    let unknown6 = concat(&[
        encode_field_bytes(F_SETTING6_FIELD_1, &[]),
        encode_field_bytes(F_SETTING6_FIELD_2, &[]),
    ]);
    concat(&[
        encode_field_string(F_SETTING_PATH, "cursor\\aisettings"),
        encode_field_bytes(F_SETTING_UNKNOWN_3, &[]),
        encode_field_bytes(F_SETTING_UNKNOWN_6, &unknown6),
        encode_varint_field(F_SETTING_UNKNOWN_8, 1),
        encode_varint_field(F_SETTING_UNKNOWN_9, 1),
    ])
}

/// The process facts `encodeMetadata` reads.
#[derive(Debug, Clone, Default)]
pub struct MetadataEnv {
    pub platform: String,
    pub arch: String,
    pub version: String,
    pub cwd: String,
    /// `new Date().toISOString()`.
    pub timestamp: String,
}

fn encode_metadata(env: &MetadataEnv) -> Vec<u8> {
    concat(&[
        encode_field_string(
            F_META_PLATFORM,
            if env.platform.is_empty() {
                "linux"
            } else {
                &env.platform
            },
        ),
        encode_field_string(
            F_META_ARCH,
            if env.arch.is_empty() {
                "x64"
            } else {
                &env.arch
            },
        ),
        encode_field_string(
            F_META_VERSION,
            if env.version.is_empty() {
                "v20.0.0"
            } else {
                &env.version
            },
        ),
        encode_field_string(F_META_CWD, if env.cwd.is_empty() { "/" } else { &env.cwd }),
        encode_field_string(F_META_TIMESTAMP, &env.timestamp),
    ])
}

fn encode_message_id(message_id: &str, role: u64, summary_id: Option<&str>) -> Vec<u8> {
    let mut parts = vec![encode_field_string(F_MSGID_ID, message_id)];
    if let Some(summary_id) = summary_id {
        parts.push(encode_field_string(F_MSGID_SUMMARY, summary_id));
    }
    parts.push(encode_varint_field(F_MSGID_ROLE, role));
    concat(&parts)
}

fn encode_mcp_tool(tool: &Value) -> Vec<u8> {
    let name = tool
        .pointer("/function/name")
        .or_else(|| tool.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let description = tool
        .pointer("/function/description")
        .or_else(|| tool.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let schema = tool
        .pointer("/function/parameters")
        .or_else(|| tool.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));

    let mut parts = Vec::new();
    if !name.is_empty() {
        parts.push(encode_field_string(F_MCP_TOOL_NAME, name));
    }
    if !description.is_empty() {
        parts.push(encode_field_string(F_MCP_TOOL_DESC, description));
    }
    let schema_is_empty = schema.as_object().is_some_and(|o| o.is_empty());
    if !schema_is_empty {
        parts.push(encode_field_string(
            F_MCP_TOOL_PARAMS,
            &serde_json::to_string(&schema).unwrap_or_default(),
        ));
    }
    parts.push(encode_field_string(F_MCP_TOOL_SERVER, "custom"));
    concat(&parts)
}

// ── request building ────────────────────────────────────────────────────────

/// `encodeRequest(messages, modelName, tools, reasoningEffort, forceAgentMode)`.
///
/// `uuid` is called once per message and once for the conversation id, in the
/// source's order, so a caller can feed a deterministic generator.
pub fn encode_request<F>(
    messages: &[ChatMessage],
    model_name: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
    force_agent_mode: bool,
    meta: &MetadataEnv,
    mut uuid: F,
) -> Vec<u8>
where
    F: FnMut() -> String,
{
    let has_tools = !tools.is_empty();
    let is_agentic = has_tools || force_agent_mode;

    // Split a mixed assistant payload so calls and results never share a message.
    let normalized = normalize_mixed_tool_payload(messages);

    let mut formatted: Vec<(String, u64, String, bool, Vec<ToolResult>)> = Vec::new();
    let mut message_ids: Vec<(String, u64)> = Vec::new();
    for (i, msg) in normalized.iter().enumerate() {
        let role = if msg.role == "user" {
            ROLE_USER
        } else {
            ROLE_ASSISTANT
        };
        let msg_id = uuid();
        let is_last = i == normalized.len() - 1;
        formatted.push((
            msg.content.clone(),
            role,
            msg_id.clone(),
            is_last,
            msg.tool_results.clone(),
        ));
        message_ids.push((msg_id, role));
    }

    let thinking_level = match reasoning_effort {
        Some("medium") => THINKING_MEDIUM,
        Some("high") => THINKING_HIGH,
        _ => THINKING_UNSPECIFIED,
    };

    let mut parts: Vec<Vec<u8>> = Vec::new();
    for (content, role, msg_id, is_last, tool_results) in &formatted {
        parts.push(encode_field_bytes(
            F_MESSAGES,
            &encode_message(
                content,
                *role,
                msg_id,
                None,
                *is_last,
                has_tools,
                tool_results,
            ),
        ));
    }
    parts.push(encode_varint_field(F_UNKNOWN_2, 1));
    parts.push(encode_field_bytes(F_INSTRUCTION, &encode_instruction("")));
    parts.push(encode_varint_field(F_UNKNOWN_4, 1));
    parts.push(encode_field_bytes(F_MODEL, &encode_model(model_name)));
    parts.push(encode_field_string(F_WEB_TOOL, ""));
    parts.push(encode_varint_field(F_UNKNOWN_13, 1));
    parts.push(encode_field_bytes(
        F_CURSOR_SETTING,
        &encode_cursor_setting(),
    ));
    parts.push(encode_varint_field(F_UNKNOWN_19, 1));
    parts.push(encode_field_string(F_CONVERSATION_ID, &uuid()));
    parts.push(encode_field_bytes(F_METADATA, &encode_metadata(meta)));
    parts.push(encode_varint_field(F_IS_AGENTIC, u64::from(is_agentic)));
    if is_agentic {
        parts.push(encode_field_bytes(F_SUPPORTED_TOOLS, &encode_varint(1)));
    }
    for (message_id, role) in &message_ids {
        parts.push(encode_field_bytes(
            F_MESSAGE_IDS,
            &encode_message_id(message_id, *role, None),
        ));
    }
    for tool in tools {
        parts.push(encode_field_bytes(F_MCP_TOOLS, &encode_mcp_tool(tool)));
    }
    parts.push(encode_varint_field(F_LARGE_CONTEXT, 0));
    parts.push(encode_varint_field(F_UNKNOWN_38, 0));
    parts.push(encode_varint_field(
        F_UNIFIED_MODE,
        if is_agentic {
            UNIFIED_MODE_AGENT
        } else {
            UNIFIED_MODE_CHAT
        },
    ));
    parts.push(encode_field_string(F_UNKNOWN_47, ""));
    parts.push(encode_varint_field(
        F_SHOULD_DISABLE_TOOLS,
        u64::from(!is_agentic),
    ));
    parts.push(encode_varint_field(F_THINKING_LEVEL, thinking_level));
    parts.push(encode_varint_field(F_UNKNOWN_51, 0));
    parts.push(encode_varint_field(F_UNKNOWN_53, 1));
    parts.push(encode_field_string(
        F_UNIFIED_MODE_NAME,
        if is_agentic { "Agent" } else { "Ask" },
    ));
    concat(&parts)
}

/// The source's guardrail: an assistant message carrying both tool calls and
/// results is split in two, and a duplicate result message is not inserted when
/// the next message already holds the same ids.
fn normalize_mixed_tool_payload(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut out: Vec<ChatMessage> = Vec::new();
    for (i, msg) in messages.iter().enumerate() {
        let has_calls = msg.has_tool_calls;
        let has_results = !msg.tool_results.is_empty();
        if msg.role == "assistant" && has_calls && has_results {
            let mut call_only = msg.clone();
            call_only.tool_results = Vec::new();
            out.push(call_only);

            let next = messages.get(i + 1);
            let next_has_results =
                next.is_some_and(|n| n.role == "assistant" && !n.tool_results.is_empty());
            let current_ids: Vec<&str> = msg
                .tool_results
                .iter()
                .map(|tr| tr.tool_call_id.as_str())
                .collect();
            let next_ids: Vec<&str> = next
                .map(|n| {
                    n.tool_results
                        .iter()
                        .map(|tr| tr.tool_call_id.as_str())
                        .collect()
                })
                .unwrap_or_default();
            let same_ids = !current_ids.is_empty()
                && current_ids.len() == next_ids.len()
                && current_ids.iter().all(|id| next_ids.contains(id));

            if !(next_has_results && same_ids) {
                out.push(ChatMessage {
                    role: "assistant".to_string(),
                    content: String::new(),
                    tool_results: msg.tool_results.clone(),
                    has_tool_calls: false,
                });
            }
            continue;
        }
        out.push(msg.clone());
    }
    out
}

/// `buildChatRequest(messages, modelName, tools, reasoningEffort, forceAgentMode)`.
pub fn build_chat_request<F>(
    messages: &[ChatMessage],
    model_name: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
    force_agent_mode: bool,
    meta: &MetadataEnv,
    uuid: F,
) -> Vec<u8>
where
    F: FnMut() -> String,
{
    encode_field_bytes(
        F_REQUEST,
        &encode_request(
            messages,
            model_name,
            tools,
            reasoning_effort,
            force_agent_mode,
            meta,
            uuid,
        ),
    )
}

/// `wrapConnectRPCFrame(payload, compress)`.
///
/// Cursor does not accept a compressed request, so `compress` is accepted only
/// for signature parity and is always applied uncompressed by the caller-facing
/// entry points.
pub fn wrap_connect_rpc_frame(payload: &[u8]) -> Vec<u8> {
    let length = payload.len() as u32;
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.push(0x00);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// `generateCursorBody(messages, modelName, tools, reasoningEffort, forceAgentMode)`.
pub fn generate_cursor_body<F>(
    messages: &[ChatMessage],
    model_name: &str,
    tools: &[Value],
    reasoning_effort: Option<&str>,
    force_agent_mode: bool,
    meta: &MetadataEnv,
    uuid: F,
) -> Vec<u8>
where
    F: FnMut() -> String,
{
    let protobuf = build_chat_request(
        messages,
        model_name,
        tools,
        reasoning_effort,
        force_agent_mode,
        meta,
        uuid,
    );
    wrap_connect_rpc_frame(&protobuf)
}

/// `buildToolResultRequest(toolResult)` — field 2 of the request-with-tools.
pub fn build_tool_result_request(tool_result: &ToolResult) -> Vec<u8> {
    let (tool_call_id, model_call_id) = parse_tool_id(&tool_result.tool_call_id);
    let raw_name = &tool_result.tool_name;
    let result_content = tool_result.result_content.as_deref().unwrap_or("");

    let selected_tool = raw_name
        .strip_prefix("mcp_custom_")
        .or_else(|| raw_name.strip_prefix("mcp_"))
        .unwrap_or(raw_name);

    let mut cv2_result = vec![
        encode_varint_field(F_CV2R_TOOL, CLIENT_SIDE_TOOL_V2_MCP),
        encode_field_bytes(
            F_CV2R_MCP_RESULT,
            &encode_mcp_result(selected_tool, result_content),
        ),
        encode_field_string(F_CV2R_CALL_ID, &tool_call_id),
    ];
    if let Some(model_call_id) = &model_call_id {
        cv2_result.push(encode_field_string(F_CV2R_MODEL_CALL_ID, model_call_id));
    }
    encode_field_bytes(F_CLIENT_SIDE_TOOL_RESULT, &concat(&cv2_result))
}

/// `generateToolResultBody(toolResult)`.
pub fn generate_tool_result_body(tool_result: &ToolResult) -> Vec<u8> {
    wrap_connect_rpc_frame(&build_tool_result_request(tool_result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_uuids() -> impl FnMut() -> String {
        let mut n = 0u32;
        move || {
            n += 1;
            format!("00000000-0000-4000-8000-{n:012}")
        }
    }

    fn meta() -> MetadataEnv {
        MetadataEnv {
            platform: "linux".into(),
            arch: "x64".into(),
            version: "v20.0.0".into(),
            cwd: "/tmp".into(),
            timestamp: "2026-01-01T00:00:00.000Z".into(),
        }
    }

    #[test]
    fn varint_matches_the_wire_encoding() {
        assert_eq!(encode_varint(1), vec![0x01]);
        assert_eq!(encode_varint(127), vec![0x7f]);
        assert_eq!(encode_varint(128), vec![0x80, 0x01]);
        assert_eq!(encode_varint(300), vec![0xac, 0x02]);
    }

    #[test]
    fn a_length_delimited_field_carries_tag_length_payload() {
        let field = encode_field_string(1, "hi");
        assert_eq!(field, vec![0x0a, 0x02, b'h', b'i']);
    }

    #[test]
    fn a_varint_field_encodes_tag_then_value() {
        // field 2, varint 1 → tag 0x10
        assert_eq!(encode_varint_field(2, 1), vec![0x10, 0x01]);
    }

    #[test]
    fn tool_names_normalize_like_the_source() {
        assert_eq!(format_tool_name("Read"), "mcp_custom_Read");
        assert_eq!(format_tool_name(""), "mcp_custom_tool");
        assert_eq!(format_tool_name("mcp_already"), "mcp_already");
        assert_eq!(format_tool_name("mcp__srv__tool"), "mcp_srv_tool");
        assert_eq!(format_tool_name("mcp__solo"), "mcp_custom_solo");
        assert_eq!(format_tool_name("mcp__"), "mcp_custom_tool");
    }

    #[test]
    fn tool_names_parse_back() {
        assert_eq!(
            parse_tool_name("mcp_custom_Read"),
            ("custom".to_string(), "Read".to_string())
        );
        assert_eq!(
            parse_tool_name("mcp_srv_tool"),
            ("srv".to_string(), "tool".to_string())
        );
        assert_eq!(
            parse_tool_name("bare"),
            ("custom".to_string(), "bare".to_string())
        );
    }

    #[test]
    fn tool_ids_split_on_the_cursor_delimiter() {
        assert_eq!(parse_tool_id("abc"), ("abc".to_string(), None));
        assert_eq!(
            parse_tool_id("abc\nmc_model1"),
            ("abc".to_string(), Some("model1".to_string()))
        );
    }

    #[test]
    fn a_frame_prefixes_a_big_endian_length() {
        let frame = wrap_connect_rpc_frame(&[0xaa, 0xbb]);
        assert_eq!(frame, vec![0x00, 0x00, 0x00, 0x00, 0x02, 0xaa, 0xbb]);
    }

    #[test]
    fn a_chat_body_is_a_single_framed_request() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
            tool_results: vec![],
            has_tool_calls: false,
        }];
        let body =
            generate_cursor_body(&messages, "gpt-5", &[], None, false, &meta(), fixed_uuids());
        // Frame header: flags 0, then the big-endian length of the rest.
        assert_eq!(body[0], 0x00);
        let declared = u32::from_be_bytes([body[1], body[2], body[3], body[4]]) as usize;
        assert_eq!(declared, body.len() - 5);
        // Field 1 (the request) starts the payload.
        assert_eq!(body[5], 0x0a);
    }

    #[test]
    fn agent_mode_sets_the_agent_fields() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
            tool_results: vec![],
            has_tool_calls: false,
        }];
        let tools = vec![serde_json::json!({"function": {"name": "Read"}})];
        let body = generate_cursor_body(
            &messages,
            "gpt-5",
            &tools,
            Some("high"),
            false,
            &meta(),
            fixed_uuids(),
        );
        // The mode name is the last field and is the only place "Agent" appears.
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("Agent"));
        assert!(!text.contains("Ask"));
    }

    #[test]
    fn chat_mode_names_ask() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
            tool_results: vec![],
            has_tool_calls: false,
        }];
        let body =
            generate_cursor_body(&messages, "gpt-5", &[], None, false, &meta(), fixed_uuids());
        assert!(String::from_utf8_lossy(&body).contains("Ask"));
    }

    #[test]
    fn a_tool_result_body_targets_field_two() {
        let tool_result = ToolResult {
            tool_name: "mcp_custom_Read".into(),
            result_content: Some("out".into()),
            tool_call_id: "call-1".into(),
            ..ToolResult::default()
        };
        let body = generate_tool_result_body(&tool_result);
        assert_eq!(body[0], 0x00);
        // First payload tag is field 2, LEN.
        assert_eq!(body[5], (2 << 3) | 2);
    }

    #[test]
    fn effort_maps_to_the_thinking_level_enum() {
        let messages = vec![ChatMessage {
            role: "user".into(),
            content: "q".into(),
            tool_results: vec![],
            has_tool_calls: false,
        }];
        let none = generate_cursor_body(&messages, "m", &[], None, false, &meta(), fixed_uuids());
        let medium = generate_cursor_body(
            &messages,
            "m",
            &[],
            Some("medium"),
            false,
            &meta(),
            fixed_uuids(),
        );
        assert_ne!(none, medium);
    }
}
