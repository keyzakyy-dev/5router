//! The **decision** half of the Kiro integrity gate.
//!
//! Port of `runIntegrityRecovery`, `integrityFailureSSE` and the verdict part of
//! `readIntegrityAttempt` in `open-sse/executors/kiro.js`.
//!
//! What is here: every rule that turns an attempt's diagnostics into a
//! `kind` and a resume/retry/error decision. What is **not** here, because it
//! needs the transport (`AbortController`, timers, `Promise.race`, a second
//! upstream call): the read loop, the heartbeat, and the retry fetch.
//!
//! The split is the same one the source itself already has — `readIntegrityAttempt`
//! validates, `runIntegrityRecovery` decides — so a Rust caller that later owns
//! the transport plugs its reads into [`classify_attempt`] and [`failure_code`].

use serde_json::Value;

use crate::repair::is_short_future_action;
use crate::stop::is_ellipsis_only;
use crate::transform::encode_sse_error;

/// The `kind` an attempt resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptKind {
    /// The turn is usable as-is.
    Complete,
    /// A clean stop the client should get with an error frame.
    TerminalStop,
    /// The upstream EventStream carried an error event.
    UpstreamError,
    /// Ended with only `...` — worth one bounded retry.
    Ellipsis,
    /// The final only announced a future action.
    ShortFinal,
    /// A tool call fragment the validator rejected.
    InvalidTool,
    /// A retryable protocol failure this port does not name further.
    RetryableStop,
    /// No terminal event was seen.
    MissingTerminal,
}

impl AttemptKind {
    /// The string the source uses (`attempt.kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            AttemptKind::Complete => "complete",
            AttemptKind::TerminalStop => "terminal_stop",
            AttemptKind::UpstreamError => "upstream_error",
            AttemptKind::Ellipsis => "ellipsis",
            AttemptKind::ShortFinal => "short_final",
            AttemptKind::InvalidTool => "invalid_tool",
            AttemptKind::RetryableStop => "retryable_stop",
            AttemptKind::MissingTerminal => "missing_terminal",
        }
    }

    /// Whether `runIntegrityRecovery` would send a repair retry for this kind.
    pub fn is_repairable(self) -> bool {
        matches!(
            self,
            AttemptKind::Ellipsis | AttemptKind::ShortFinal | AttemptKind::InvalidTool
        )
    }

    /// The `REPAIR_INSTRUCTIONS` key for this kind (`null` = no repair).
    pub fn repair_instruction_kind(self) -> Option<&'static str> {
        match self {
            AttemptKind::InvalidTool => Some("tool"),
            AttemptKind::Ellipsis => Some("ellipsis"),
            AttemptKind::ShortFinal => Some("short_final"),
            _ => None,
        }
    }
}

/// What the transformer accumulated while streaming, in the shape
/// `readIntegrityAttempt` inspects it.
#[derive(Debug, Default, Clone)]
pub struct AttemptOutput {
    pub content: String,
    pub reasoning: String,
    pub has_tool_calls: bool,
    /// `true` when any `data:` line carried an `error` object.
    pub has_error: bool,
    pub error_message: Option<String>,
}

/// The diagnostics the transformer attached via `onTerminalState`.
#[derive(Debug, Default, Clone)]
pub struct AttemptDiagnostics {
    pub terminal_provenance: Option<String>,
    pub response_has_terminated: bool,
    pub stop_disposition: Option<String>,
}

/// `safeDiagnostics` as `readIntegrityAttempt` rebuilds it from `onTerminalState`.
#[derive(Debug, Clone)]
pub struct SafeDiagnostics {
    pub attempt: String,
    pub terminal_provenance: String,
    pub transport_state: String,
    pub stop_reason: Option<String>,
    pub stop_disposition: String,
    pub response_state: String,
    pub event_counts: Value,
    pub incomplete_frame_bytes: u64,
}

impl SafeDiagnostics {
    /// Fill the defaults the source applies with `||` when a slot is missing.
    pub fn from_reported(attempt: &str, reported: Option<&Value>) -> Self {
        let get = |key: &str| reported.and_then(|value| value.get(key));
        let text = |key: &str, fallback: &str| {
            get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(fallback)
                .to_string()
        };
        Self {
            attempt: attempt.to_string(),
            terminal_provenance: text("terminal_provenance", "missing_terminal_diagnostics"),
            transport_state: text("transport_state", "unknown"),
            // `stop_reason: diagnostics?.stop_reason || null`
            stop_reason: get("stop_reason")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            stop_disposition: text("stop_disposition", "terminal_incomplete"),
            response_state: text("response_state", "no_semantic_output"),
            event_counts: get("event_counts")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default())),
            incomplete_frame_bytes: get("incomplete_frame_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0),
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "attempt": self.attempt,
            "terminal_provenance": self.terminal_provenance,
            "transport_state": self.transport_state,
            "stop_reason": self.stop_reason,
            "stop_disposition": self.stop_disposition,
            "response_state": self.response_state,
            "event_counts": self.event_counts,
            "incomplete_frame_bytes": self.incomplete_frame_bytes,
        })
    }
}

/// The verdict `readIntegrityAttempt` returns before classifying: the read loop
/// itself can declare an attempt terminal on its own bounds, without ever
/// consulting the stop reason. `readIntegrityAttempt` returns that verdict
/// unchanged, so it must be checked before [`classify_attempt`].
pub enum ReadOutcome {
    /// The byte bound was hit (`integrity_buffer_exceeded` on the terminal state).
    BufferExceeded { max_bytes: u64 },
    /// The read completed; classify the accumulated output.
    Read,
}

/// The verdict `readIntegrityAttempt` returns, minus the buffered bytes.
#[derive(Debug, Clone)]
pub struct AttemptVerdict {
    pub kind: AttemptKind,
    pub message: Option<String>,
    pub diagnostics: SafeDiagnostics,
}

/// `readIntegrityAttempt`'s own verdict: the byte bound wins over classification.
///
/// The source checks `totalBytes > options.maxBytes` inside the read loop and
/// returns `{kind: "terminal_stop"}` immediately, before `safeDiagnostics` is
/// built. Callers must use this entry point rather than [`classify_attempt`]
/// whenever they enforced a byte bound.
pub fn read_attempt_verdict(
    output: &AttemptOutput,
    diagnostics: SafeDiagnostics,
    read: ReadOutcome,
) -> AttemptVerdict {
    match read {
        ReadOutcome::BufferExceeded { max_bytes } => buffer_exceeded_verdict(max_bytes),
        ReadOutcome::Read => classify_attempt(output, diagnostics),
    }
}

/// The verdict when the read loop hit its byte bound — `readIntegrityAttempt`'s
/// early return. Note the message names the *read* bound, and the diagnostics
/// carry only `terminal_provenance`.
pub fn buffer_exceeded_verdict(max_bytes: u64) -> AttemptVerdict {
    AttemptVerdict {
        kind: AttemptKind::TerminalStop,
        message: Some(format!("Kiro integrity buffer exceeded {max_bytes} bytes")),
        diagnostics: SafeDiagnostics {
            attempt: "initial".to_string(),
            terminal_provenance: "integrity_buffer_exceeded".to_string(),
            transport_state: String::new(),
            stop_reason: None,
            stop_disposition: String::new(),
            response_state: String::new(),
            event_counts: Value::Object(Default::default()),
            incomplete_frame_bytes: 0,
        },
    }
}

/// The verdict part of `readIntegrityAttempt`, after the stream has been read.
///
/// Order matters and is the source's: disposition first, then the terminal
/// provenance mapping, then a carried error, then the two text heuristics.
pub fn classify_attempt(output: &AttemptOutput, diagnostics: SafeDiagnostics) -> AttemptVerdict {
    let verdict = |kind: AttemptKind, message: Option<String>| AttemptVerdict {
        kind,
        message,
        diagnostics: diagnostics.clone(),
    };

    if diagnostics.stop_disposition == "retryable_protocol_failure" {
        let kind = if diagnostics.terminal_provenance == "invalid_tool_call" {
            AttemptKind::InvalidTool
        } else {
            AttemptKind::RetryableStop
        };
        return verdict(kind, output.error_message.clone());
    }

    if ["terminal_incomplete", "terminal_refusal", "unknown_failure"]
        .contains(&diagnostics.stop_disposition.as_str())
    {
        let kind = match diagnostics.terminal_provenance.as_str() {
            "upstream_eventstream_error" => AttemptKind::UpstreamError,
            "integrity_buffer_exceeded" => AttemptKind::TerminalStop,
            "metadata_stop_reason" | "message_stop_event" => AttemptKind::TerminalStop,
            _ => AttemptKind::MissingTerminal,
        };
        return verdict(kind, output.error_message.clone());
    }

    if output.has_error {
        return verdict(AttemptKind::MissingTerminal, output.error_message.clone());
    }

    if !output.has_tool_calls {
        if is_ellipsis_only(&output.content)
            || (output.content.trim().is_empty() && is_ellipsis_only(&output.reasoning))
        {
            return verdict(AttemptKind::Ellipsis, None);
        }
        if is_short_future_action(&output.content) {
            return verdict(AttemptKind::ShortFinal, None);
        }
    }

    verdict(AttemptKind::Complete, None)
}

/// The verdict when the transport read itself threw: `readRecoverableIntegrityAttempt`'s
/// catch branch.
pub fn transport_read_failure(attempt: &str, message: &str) -> AttemptVerdict {
    AttemptVerdict {
        kind: AttemptKind::MissingTerminal,
        message: Some(if message.is_empty() {
            "Kiro transport read failed".to_string()
        } else {
            message.to_string()
        }),
        diagnostics: SafeDiagnostics {
            attempt: attempt.to_string(),
            terminal_provenance: "transport_read_error".to_string(),
            transport_state: "upstream_error".to_string(),
            stop_reason: None,
            stop_disposition: "terminal_incomplete".to_string(),
            response_state: "no_semantic_output".to_string(),
            event_counts: Value::Object(Default::default()),
            incomplete_frame_bytes: 0,
        },
    }
}

/// `integrityFailureSSE(attempt)` — the error code, then the frame.
pub fn failure_code(verdict: &AttemptVerdict) -> &'static str {
    if verdict.diagnostics.terminal_provenance == "integrity_buffer_exceeded" {
        return "kiro_integrity_buffer_exceeded";
    }
    if verdict.kind == AttemptKind::UpstreamError {
        return "kiro_upstream_eventstream_error";
    }
    match verdict.diagnostics.stop_disposition.as_str() {
        "terminal_refusal" => "kiro_terminal_refusal",
        "terminal_incomplete" => "kiro_terminal_incomplete",
        _ => "kiro_unknown_stop_reason",
    }
}

/// `integrityFailureSSE(attempt)` as the bytes the client receives.
pub fn integrity_failure_sse(verdict: &AttemptVerdict) -> String {
    let message = verdict
        .message
        .clone()
        .unwrap_or_else(|| "Kiro stream ended with a terminal failure".to_string());
    encode_sse_error(
        failure_code(verdict),
        &message,
        Some(&verdict.diagnostics.to_json()),
    )
}

/// The error code used when the *retry* attempt also failed to validate.
pub fn retry_failure_code(kind: AttemptKind) -> &'static str {
    match kind {
        AttemptKind::Ellipsis => "kiro_ellipsis_retry_failed",
        AttemptKind::ShortFinal => "kiro_short_final_retry_failed",
        AttemptKind::InvalidTool => "kiro_tool_call_repair_retry_failed",
        _ => "kiro_missing_terminal_retry_failed",
    }
}

/// `runIntegrityRecovery`'s final frame after one bounded retry.
///
/// `second.message || second.kind` — a kind with no message reports its own name.
pub fn retry_failure_sse(first: &AttemptVerdict, second: &AttemptVerdict) -> String {
    let message = second
        .message
        .clone()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| second.kind.as_str().to_string());
    let attempts = Value::Array(vec![
        first.diagnostics.to_json(),
        second.diagnostics.to_json(),
    ]);
    encode_sse_error(
        retry_failure_code(second.kind),
        &format!("Kiro integrity validation failed after one bounded retry: {message}"),
        Some(&serde_json::json!({ "attempts": attempts })),
    )
}

/// The error code the source emits when the retry's *upstream* call failed.
pub fn retry_upstream_error_sse(body: &str, status: i64) -> String {
    let message = if body.is_empty() {
        format!("Kiro integrity retry failed with HTTP {status}")
    } else {
        body.to_string()
    };
    encode_sse_error(
        "kiro_integrity_retry_upstream_error",
        &message,
        Some(&serde_json::json!({ "status": status })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn diagnostics(provenance: &str, disposition: &str) -> SafeDiagnostics {
        SafeDiagnostics {
            attempt: "initial".to_string(),
            terminal_provenance: provenance.to_string(),
            transport_state: "clean_eof".to_string(),
            stop_reason: None,
            stop_disposition: disposition.to_string(),
            response_state: "text_reasoning".to_string(),
            event_counts: json!({}),
            incomplete_frame_bytes: 0,
        }
    }

    fn output(content: &str) -> AttemptOutput {
        AttemptOutput {
            content: content.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn a_clean_turn_is_complete() {
        let verdict = classify_attempt(
            &output("the answer"),
            diagnostics("clean_eventstream_eof", "complete"),
        );
        assert_eq!(verdict.kind, AttemptKind::Complete);
        assert!(!verdict.kind.is_repairable());
    }

    #[test]
    fn an_ellipsis_only_turn_asks_for_a_retry() {
        let verdict = classify_attempt(
            &output("  …  "),
            diagnostics("clean_eventstream_eof", "complete"),
        );
        assert_eq!(verdict.kind, AttemptKind::Ellipsis);
        assert_eq!(verdict.kind.repair_instruction_kind(), Some("ellipsis"));
    }

    #[test]
    fn an_ellipsis_in_reasoning_counts_only_when_content_is_blank() {
        let mut reasoning_only = output("   ");
        reasoning_only.reasoning = "...".to_string();
        assert_eq!(
            classify_attempt(
                &reasoning_only,
                diagnostics("clean_eventstream_eof", "complete")
            )
            .kind,
            AttemptKind::Ellipsis
        );

        let mut with_content = output("real text");
        with_content.reasoning = "...".to_string();
        assert_eq!(
            classify_attempt(
                &with_content,
                diagnostics("clean_eventstream_eof", "complete")
            )
            .kind,
            AttemptKind::Complete
        );
    }

    #[test]
    fn a_future_action_final_asks_for_a_retry() {
        let verdict = classify_attempt(
            &output("I will verify the checksum"),
            diagnostics("clean_eventstream_eof", "complete"),
        );
        assert_eq!(verdict.kind, AttemptKind::ShortFinal);
        assert_eq!(verdict.kind.repair_instruction_kind(), Some("short_final"));
    }

    #[test]
    fn text_heuristics_never_fire_when_tool_calls_were_emitted() {
        let mut with_calls = output("I will verify the checksum");
        with_calls.has_tool_calls = true;
        let verdict = classify_attempt(
            &with_calls,
            diagnostics("clean_eventstream_eof", "complete"),
        );
        assert_eq!(verdict.kind, AttemptKind::Complete);
    }

    #[test]
    fn invalid_tool_call_maps_to_the_tool_instruction() {
        let verdict = classify_attempt(
            &AttemptOutput::default(),
            diagnostics("invalid_tool_call", "retryable_protocol_failure"),
        );
        assert_eq!(verdict.kind, AttemptKind::InvalidTool);
        assert_eq!(verdict.kind.repair_instruction_kind(), Some("tool"));
    }

    #[test]
    fn terminal_dispositions_map_by_provenance() {
        assert_eq!(
            classify_attempt(
                &AttemptOutput::default(),
                diagnostics("upstream_eventstream_error", "terminal_incomplete")
            )
            .kind,
            AttemptKind::UpstreamError
        );
        assert_eq!(
            classify_attempt(
                &AttemptOutput::default(),
                diagnostics("integrity_buffer_exceeded", "terminal_incomplete")
            )
            .kind,
            AttemptKind::TerminalStop
        );
        assert_eq!(
            classify_attempt(
                &AttemptOutput::default(),
                diagnostics("message_stop_event", "terminal_refusal")
            )
            .kind,
            AttemptKind::TerminalStop
        );
        assert_eq!(
            classify_attempt(
                &AttemptOutput::default(),
                diagnostics("nothing_known", "terminal_incomplete")
            )
            .kind,
            AttemptKind::MissingTerminal
        );
    }

    #[test]
    fn a_carried_error_short_circuits_to_missing_terminal() {
        let mut failed = output("");
        failed.has_error = true;
        failed.error_message = Some("boom".to_string());
        let verdict = classify_attempt(&failed, diagnostics("clean_eventstream_eof", "complete"));
        assert_eq!(verdict.kind, AttemptKind::MissingTerminal);
        assert_eq!(verdict.message.as_deref(), Some("boom"));
    }

    #[test]
    fn failure_codes_follow_the_sources_cascade() {
        let buffer = AttemptVerdict {
            kind: AttemptKind::TerminalStop,
            message: None,
            diagnostics: diagnostics("integrity_buffer_exceeded", "terminal_incomplete"),
        };
        assert_eq!(failure_code(&buffer), "kiro_integrity_buffer_exceeded");

        let upstream = AttemptVerdict {
            kind: AttemptKind::UpstreamError,
            message: None,
            diagnostics: diagnostics("upstream_eventstream_error", "terminal_incomplete"),
        };
        assert_eq!(failure_code(&upstream), "kiro_upstream_eventstream_error");

        let refusal = AttemptVerdict {
            kind: AttemptKind::TerminalStop,
            message: None,
            diagnostics: diagnostics("message_stop_event", "terminal_refusal"),
        };
        assert_eq!(failure_code(&refusal), "kiro_terminal_refusal");
    }

    #[test]
    fn retry_codes_name_the_kind() {
        assert_eq!(
            retry_failure_code(AttemptKind::Ellipsis),
            "kiro_ellipsis_retry_failed"
        );
        assert_eq!(
            retry_failure_code(AttemptKind::ShortFinal),
            "kiro_short_final_retry_failed"
        );
        assert_eq!(
            retry_failure_code(AttemptKind::InvalidTool),
            "kiro_tool_call_repair_retry_failed"
        );
        assert_eq!(
            retry_failure_code(AttemptKind::Complete),
            "kiro_missing_terminal_retry_failed"
        );
    }

    #[test]
    fn safe_diagnostics_fill_the_sources_defaults() {
        let filled = SafeDiagnostics::from_reported("retry", None);
        assert_eq!(filled.terminal_provenance, "missing_terminal_diagnostics");
        assert_eq!(filled.transport_state, "unknown");
        assert_eq!(filled.stop_disposition, "terminal_incomplete");
        assert_eq!(filled.response_state, "no_semantic_output");
        assert_eq!(filled.event_counts, json!({}));

        // An empty stop_reason is `|| null`, not the empty string.
        let reported = json!({"stop_reason": "", "incomplete_frame_bytes": 12});
        let partial = SafeDiagnostics::from_reported("initial", Some(&reported));
        assert_eq!(partial.stop_reason, None);
        assert_eq!(partial.incomplete_frame_bytes, 12);
    }

    #[test]
    fn the_retry_frame_reports_both_attempts_and_the_kind_when_messageless() {
        let first = AttemptVerdict {
            kind: AttemptKind::Ellipsis,
            message: None,
            diagnostics: diagnostics("clean_eventstream_eof", "complete"),
        };
        let second = AttemptVerdict {
            kind: AttemptKind::ShortFinal,
            message: None,
            diagnostics: SafeDiagnostics {
                attempt: "retry".to_string(),
                ..diagnostics("clean_eventstream_eof", "complete")
            },
        };
        let frame = retry_failure_sse(&first, &second);
        assert!(frame.contains("\"code\":\"kiro_short_final_retry_failed\""));
        assert!(frame.contains("after one bounded retry: short_final"));
        assert!(frame.contains("\"attempts\":["));
        assert!(frame.ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn a_transport_read_failure_reports_transport_read_error() {
        let verdict = transport_read_failure("initial", "");
        assert_eq!(
            verdict.diagnostics.terminal_provenance,
            "transport_read_error"
        );
        assert_eq!(
            verdict.message.as_deref(),
            Some("Kiro transport read failed")
        );
        assert_eq!(verdict.kind, AttemptKind::MissingTerminal);
    }

    #[test]
    fn a_read_bound_overflow_beats_classification() {
        // The read loop returns before `safeDiagnostics` exists, so even a
        // clean-looking stream reports `terminal_stop`.
        let verdict = read_attempt_verdict(
            &output("perfectly fine answer"),
            diagnostics("clean_eventstream_eof", "complete"),
            ReadOutcome::BufferExceeded { max_bytes: 32 },
        );
        assert_eq!(verdict.kind, AttemptKind::TerminalStop);
        assert_eq!(
            verdict.message.as_deref(),
            Some("Kiro integrity buffer exceeded 32 bytes")
        );
        assert_eq!(failure_code(&verdict), "kiro_integrity_buffer_exceeded");

        // Without an overflow the same input classifies normally.
        let clean = read_attempt_verdict(
            &output("perfectly fine answer"),
            diagnostics("clean_eventstream_eof", "complete"),
            ReadOutcome::Read,
        );
        assert_eq!(clean.kind, AttemptKind::Complete);
    }

    #[test]
    fn an_empty_retry_body_reports_the_status() {
        assert!(retry_upstream_error_sse("", 502).contains("HTTP 502"));
        assert!(retry_upstream_error_sse("bad gateway", 502).contains("bad gateway"));
    }
}
