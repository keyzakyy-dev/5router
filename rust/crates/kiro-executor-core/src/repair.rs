//! Port of the repair heuristics in `open-sse/executors/kiro.js`:
//! `appendRepairInstruction`, `isShortFutureAction`, and the constants they read.
//!
//! The instruction rides inside the current user turn, never a top-level
//! `systemPrompt`: kiro.dev answers any body carrying that field with
//! `400 REQUEST_BODY_INVALID`.

use serde_json::{json, Value};

/// `KIRO_SHORT_FINAL_MAX_CHARS`.
pub const KIRO_SHORT_FINAL_MAX_CHARS: usize = 800;

/// `REPAIR_INSTRUCTIONS`.
pub const REPAIR_TOOL: &str = "Retry the previous response because its Kiro tool_call wrapper was malformed. If you use the wrapper tool named tool_call, its input must contain a non-empty name and an arguments field.";
pub const REPAIR_ELLIPSIS: &str = "Retry the previous response because it ended with only an ellipsis. Return the complete final answer, not only ... or ….";
pub const REPAIR_SHORT_FINAL: &str = "Retry the previous response because its final only announced a future action. Complete the check now and return the result or a concrete blocker.";
pub const REPAIR_FALLBACK: &str = "Retry the previous incomplete Kiro response.";

/// The instruction text for a repair kind.
pub fn repair_instruction(kind: &str) -> &'static str {
    match kind {
        "tool" => REPAIR_TOOL,
        "ellipsis" => REPAIR_ELLIPSIS,
        "short_final" => REPAIR_SHORT_FINAL,
        _ => REPAIR_FALLBACK,
    }
}

/// `appendRepairInstruction(body, kind)`.
///
/// `structuredClone(body || {})` — a deep copy, so the caller's body is never
/// mutated. When `currentMessage.userInputMessage` is absent the clone is
/// returned unchanged.
pub fn append_repair_instruction(body: Option<&Value>, kind: &str) -> Value {
    let mut repaired = body.cloned().unwrap_or_else(|| json!({}));
    let instruction = repair_instruction(kind);
    if let Some(message) = repaired
        .get_mut("conversationState")
        .and_then(|state| state.get_mut("currentMessage"))
        .and_then(|message| message.get_mut("userInputMessage"))
    {
        if let Some(map) = message.as_object_mut() {
            let content = map.get("content").and_then(Value::as_str).unwrap_or("");
            let joined = if content.is_empty() {
                instruction.to_string()
            } else {
                format!("{content}\n\n{instruction}")
            };
            map.insert("content".into(), Value::String(joined));
        }
    }
    repaired
}

// --- `isShortFutureAction` -------------------------------------------------
//
// The source runs seven regular expressions with the `iu` flag. In ECMAScript
// `\b` is an **ASCII** word boundary even under `u` (`\w` stays `[A-Za-z0-9_]`),
// so every `\b` below is written `(?-u:\b)` to match that, not Rust's
// Unicode-aware default. See the `boundary_parity` test.

use regex::Regex;
use std::sync::OnceLock;

use crate::stop::is_ellipsis_only;

/// `SHORT_FUTURE_ACTION`.
pub const SHORT_FUTURE_ACTION_PATTERN: &str = concat!(
    r"(?i)^(?:(?:(?:現在|接著|接下來|下一步)[，,:：\s]*(?:我(?:只)?(?:會|要|將|再)?\s*)?|我只再)",
    r"(?:補|查|確認|驗證|追(?:查|蹤)?|繼續|檢查|測試)",
    r"|我(?:會|要|將)(?:再|重新)?(?:補(?:齊|查)?|抓取|查(?:詢)?|確認|驗證|追(?:查|蹤)?|繼續|檢查|測試)",
    r"|(?:(?:next|now|then)(?-u:\b)[\s,:-]*)?(?:i(?:'ll| will| am going to| need to)|let me)\s+",
    r"(?:verify|check|confirm|validate|investigate|trace|continue|follow up|test)(?-u:\b))"
);

/// `OBSERVED_TRAILING_FUTURE_ACTION` — tied to one observed whole-response shape.
const OBSERVED_TRAILING_FUTURE_ACTION: &str = concat!(
    r"(?i)^目前證據顯示[\s\S]{1,700}[。.!?；;]\s*最後補查\s+504\s+access\s+log[，,]\s*",
    r"確認\s+host[／/]路徑與是否為集中流量[。.!]?$"
);

/// `ENGLISH_FUTURE_ACTION`.
const ENGLISH_FUTURE_ACTION: &str = concat!(
    r"(?i)^(?:(?:next|now|then)(?-u:\b)[\s,:-]*)?(?:i(?:'ll| will| am going to| need to)|let me)\s+",
    r"(?:verify|check|confirm|validate|investigate|trace|continue|follow up|test)(?-u:\b)"
);

/// `ENGLISH_RESULT_CLAUSE`.
const ENGLISH_RESULT_CLAUSE: &str = concat!(
    r"(?i)(?:[:;\n]|[.!?]\s+\S",
    r"|(?-u:\b)(?:status|checksum|response|deployment)\s+(?:is|are|was|were|matches?|equals?|returned)(?-u:\b))"
);

/// `CHINESE_FUTURE_ACTION`.
const CHINESE_FUTURE_ACTION: &str = concat!(
    r"^(?:(?:現在|接著|接下來|下一步)[，,:：\s]*(?:我(?:只)?(?:會|要|將|再)?\s*)?|我只再|我(?:會|要|將)(?:再|重新)?)",
    r"(?:補|抓取|查|確認|驗證|追|繼續|檢查|測試)"
);

/// `CHINESE_RESULT_CLAUSE`.
const CHINESE_RESULT_CLAUSE: &str =
    r"(?:[。！？]\s*\S|(?:版本|狀態|回應|結果|部署|校驗碼)(?:是|為|等於|顯示))";

/// `USER_WAIT`.
const USER_WAIT: &str = concat!(
    r"(?i)(?:請(?:你|先)|你(?:先|需要|可以|提供|確認|批准|允許)|等待(?:你|使用者)|等你|核准|同意|授權",
    r"|(?-u:\b)(?:after|when|once)\s+you(?-u:\b)",
    r"|(?-u:\b)your\s+(?:approval|confirmation|permission|input)(?-u:\b)",
    r"|(?-u:\b)wait(?:ing)?\s+for\s+you(?-u:\b)",
    r"|(?-u:\b)please\s+(?:approve|confirm|provide|send)(?-u:\b))"
);

/// `COMPLETED_FINAL`.
const COMPLETED_FINAL: &str = concat!(
    r"(?i)(?:已(?:經)?完成|完成(?:了|驗證|確認)|修復完成|確認無誤|驗證(?:完成|通過)|測試(?:均)?通過|結論|總結",
    r"|(?-u:\b)(?:done|completed|fixed|verified|confirmed|passed|in conclusion|summary)(?-u:\b)",
    r"|(?-u:\b)(?:is|are) complete(?-u:\b))"
);

/// `RESULT_EVIDENCE`.
const RESULT_EVIDENCE: &str = concat!(
    r"(?i)(?:顯示|發現|因此|成功|失敗|正常|無錯誤|沒有錯誤",
    r"|(?-u:\b)(?:found|shows?|showed|because|therefore|succeeded|failed|healthy|green|no errors?)(?-u:\b))"
);

fn compiled(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static Kiro heuristic regex"))
}

fn short_future_action() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(SHORT_FUTURE_ACTION_PATTERN, &R)
}
fn observed_trailing_future_action() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(OBSERVED_TRAILING_FUTURE_ACTION, &R)
}
fn english_future_action() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(ENGLISH_FUTURE_ACTION, &R)
}
fn english_result_clause() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(ENGLISH_RESULT_CLAUSE, &R)
}
fn chinese_future_action() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(CHINESE_FUTURE_ACTION, &R)
}
fn chinese_result_clause() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(CHINESE_RESULT_CLAUSE, &R)
}
fn user_wait() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(USER_WAIT, &R)
}
fn completed_final() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(COMPLETED_FINAL, &R)
}
fn result_evidence() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    compiled(RESULT_EVIDENCE, &R)
}

/// `String.prototype.trim` over ECMAScript whitespace.
fn trim_js(value: &str) -> &str {
    value.trim_matches(|c: char| {
        matches!(
            c,
            ' ' | '\t'
                | '\n'
                | '\r'
                | '\u{000B}'
                | '\u{000C}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    })
}

/// `isShortFutureAction(value)`.
///
/// The caller already knows the turn produced no tool calls; this decides
/// whether the text only *announces* a future action, which the integrity gate
/// treats as an incomplete answer worth one bounded retry.
pub fn is_short_future_action(value: &str) -> bool {
    // `String(value || "").trim().replaceAll("’", "'")` — the repolacement is
    // applied after the trim, so it cannot reintroduce whitespace.
    let trimmed = trim_js(value);
    let text = trimmed.replace('\u{2019}', "'");

    if observed_trailing_future_action().is_match(&text) {
        return true;
    }
    if english_future_action().is_match(&text) && english_result_clause().is_match(&text) {
        return false;
    }
    if chinese_future_action().is_match(&text) && chinese_result_clause().is_match(&text) {
        return false;
    }
    // `text.length` is UTF-16 code units in JS, not `chars()`.
    let utf16_len: usize = text.chars().map(char::len_utf16).sum();
    utf16_len > 0
        && utf16_len <= KIRO_SHORT_FINAL_MAX_CHARS
        && short_future_action().is_match(&text)
        && !user_wait().is_match(&text)
        && !completed_final().is_match(&text)
        && !result_evidence().is_match(&text)
}

/// `isEllipsisOnly` re-exported for callers of this module.
pub fn is_ellipsis_only_text(value: &str) -> bool {
    is_ellipsis_only(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_instruction_is_appended_to_the_current_user_turn() {
        let body = json!({
            "conversationState": {
                "currentMessage": {"userInputMessage": {"content": "hello"}},
            }
        });
        let repaired = append_repair_instruction(Some(&body), "ellipsis");
        assert_eq!(
            repaired["conversationState"]["currentMessage"]["userInputMessage"]["content"],
            json!(format!("hello\n\n{REPAIR_ELLIPSIS}"))
        );
        // The original is untouched (structuredClone).
        assert_eq!(
            body["conversationState"]["currentMessage"]["userInputMessage"]["content"],
            json!("hello")
        );
    }

    #[test]
    fn an_empty_content_becomes_the_instruction_alone() {
        let body = json!({
            "conversationState": {"currentMessage": {"userInputMessage": {"content": ""}}}
        });
        let repaired = append_repair_instruction(Some(&body), "tool");
        assert_eq!(
            repaired["conversationState"]["currentMessage"]["userInputMessage"]["content"],
            json!(REPAIR_TOOL)
        );
    }

    #[test]
    fn a_body_without_a_current_message_is_cloned_unchanged() {
        let body = json!({"conversationState": {}});
        assert_eq!(append_repair_instruction(Some(&body), "short_final"), body);
        assert_eq!(append_repair_instruction(None, "short_final"), json!({}));
    }

    #[test]
    fn an_unknown_kind_uses_the_fallback_text() {
        assert_eq!(repair_instruction("nope"), REPAIR_FALLBACK);
    }
}
