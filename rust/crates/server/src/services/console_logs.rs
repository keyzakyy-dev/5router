//! `src/lib/consoleLogBuffer.js` — the 200-line console ring the dashboard's
//! log panel reads (ADR-146).
//!
//! | JS | Rust |
//! |---|---|
//! | `initConsoleLogCapture()` | [`ConsoleLogBuffer::install`] |
//! | `getConsoleLogs()` | [`ConsoleLogBuffer::snapshot`] |
//! | `clearConsoleLogs()` | [`ConsoleLogBuffer::clear`] |
//! | `emitter.on("line"/"lines"/"clear")` | [`ConsoleLogBuffer::subscribe`] |
//!
//! # Semantics preserved
//!
//! * **200 lines**, oldest dropped first (`CONSOLE_LOG_CONFIG.maxLines`).
//! * Lines are **batched**: a burst of up to 50 flushes immediately, anything
//!   smaller waits 100 ms so a chatty request does not produce one event per
//!   `println!`.
//! * A line is `"<level> <message>"` with ANSI escapes stripped, which is what
//!   `toLogLine` produces.
//! * `clear` empties the buffer and tells every subscriber, so a second tab does
//!   not keep showing lines the first one cleared.
//!
//! # Security notes
//!
//! * This buffer can contain anything the process prints. It is only ever read
//!   by the authenticated dashboard routes (never by an inference route), and
//!   nothing here adds data the process was not already printing.
//! * ANSI stripping happens before storage, so an escape sequence cannot be used
//!   to rewrite a terminal that later reads these lines.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

/// `CONSOLE_LOG_CONFIG.maxLines`.
pub const MAX_LINES: usize = 200;
/// `MAX_BATCH_LINES`.
pub const MAX_BATCH_LINES: usize = 50;
/// `FLUSH_INTERVAL_MS`.
pub const FLUSH_INTERVAL_MS: u64 = 100;

/// What a subscriber is told happened.
///
/// `consoleLogBuffer.js` registers a `line` listener but never emits it — every
/// flush goes out as `lines` (`:33`), which is why the enum has no `Line`
/// variant: emitting one made the panel append each single log twice.
#[derive(Debug, Clone, PartialEq)]
pub enum ConsoleEvent {
    /// `emitter.emit("lines", lines)` — a batch.
    Lines(Vec<String>),
    /// `emitter.emit("clear")`.
    Clear,
}

#[derive(Default)]
pub struct ConsoleLogBuffer {
    logs: Mutex<VecDeque<String>>,
    /// `state.pendingLines` + the 100 ms flush.
    pending: Mutex<Vec<String>>,
    subscribers: Mutex<Vec<tokio::sync::broadcast::Sender<ConsoleEvent>>>,
    installed: std::sync::atomic::AtomicBool,
}

static BUFFER: OnceLock<ConsoleLogBuffer> = OnceLock::new();

/// The process-wide buffer (`global._consoleLogBufferState`).
pub fn buffer() -> &'static ConsoleLogBuffer {
    BUFFER.get_or_init(ConsoleLogBuffer::default)
}

/// `stripAnsi(str)` — `\x1b\[[0-9;]*m`.
pub fn strip_ansi(text: &str) -> String {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == '\u{1b}' && bytes.get(i + 1) == Some(&'[') {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == ';') {
                j += 1;
            }
            if bytes.get(j) == Some(&'m') {
                i = j + 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// `toLogLine(level, args)` for one already-formatted message.
pub fn format_line(level: &str, message: &str) -> String {
    format!("{level} {}", strip_ansi(message))
}

impl ConsoleLogBuffer {
    /// `getConsoleLogs()` — a copy, in insertion order.
    pub fn snapshot(&self) -> Vec<String> {
        self.logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// `appendLine(line)` — push, trim to `MAX_LINES`, then batch-or-flush.
    pub fn push(&self, line: String) {
        {
            let mut logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
            logs.push_back(line.clone());
            while logs.len() > MAX_LINES {
                logs.pop_front();
            }
        }
        let flush_now = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.push(line.clone());
            pending.len() >= MAX_BATCH_LINES
        };
        if flush_now {
            self.flush();
        } else if self.pending.lock().unwrap_or_else(|e| e.into_inner()).len() == 1 {
            // First line of a quiet period: arm the 100 ms flush. The JS uses
            // `setTimeout().unref()` — a detached timer that never keeps the
            // process alive — so a plain thread is the closer equivalent than a
            // tokio task (which would also require a runtime in unit tests).
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(FLUSH_INTERVAL_MS));
                buffer().flush();
            });
        }
    }

    /// `flushPendingLines()` — emit the batch, if any.
    ///
    /// Emits `lines` only (matching `consoleLogBuffer.js:33`). Emitting both
    /// `line` and `lines` for a 1-line batch caused `ConsoleLogClient.js` (which
    /// listens to both event types) to append every single log twice.
    pub fn flush(&self) {
        let lines = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_empty() {
                return;
            }
            std::mem::take(&mut *pending)
        };
        self.emit(ConsoleEvent::Lines(lines));
    }

    /// `clearConsoleLogs()` — empty the buffer and tell every subscriber.
    pub fn clear(&self) {
        self.logs.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.emit(ConsoleEvent::Clear);
    }

    /// `getConsoleEmitter().on(...)` — a receiver for the caller's stream.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ConsoleEvent> {
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        // Drop senders nobody holds any more so the list cannot grow forever.
        subs.retain(|tx| tx.receiver_count() > 0);
        let (tx, rx) = tokio::sync::broadcast::channel(256);
        subs.push(tx);
        rx
    }

    fn emit(&self, event: ConsoleEvent) {
        let subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        for tx in subs.iter() {
            // A slow subscriber misses events rather than blocking the logger.
            let _ = tx.send(event.clone());
        }
    }

    /// `initConsoleLogCapture()` — idempotent; `true` the first time only.
    pub fn install(&self) -> bool {
        use std::sync::atomic::Ordering;
        !self.installed.swap(true, Ordering::SeqCst)
    }
}

/// Record one line through the process-wide buffer.
///
/// Call sites are the server's own log statements; nothing from a request body
/// is passed here verbatim except the messages the source already printed.
pub fn record(level: &str, message: &str) {
    buffer().push(format_line(level, message));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_escapes_are_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32mgreen\u{1b}[0m text"), "green text");
        assert_eq!(strip_ansi("plain"), "plain");
        // A bare escape without the `m` terminator survives, as the regex does.
        assert_eq!(strip_ansi("a\u{1b}[1b"), "a\u{1b}[1b");
        // `[0-9;]*` covers multi-attribute codes; a digit-only scan leaked them
        // into the panel (`\x1b[1;32m`, 256-colour `\x1b[38;5;196m`).
        assert_eq!(strip_ansi("\u{1b}[1;32mbold\u{1b}[0m"), "bold");
        assert_eq!(strip_ansi("\u{1b}[38;5;196mred\u{1b}[0m"), "red");
    }

    #[test]
    fn a_line_carries_its_level() {
        assert_eq!(
            format_line("warn", "\u{1b}[33mcareful\u{1b}[0m"),
            "warn careful"
        );
    }

    #[test]
    fn the_ring_keeps_the_last_200_lines() {
        let buf = ConsoleLogBuffer::default();
        for i in 0..250 {
            buf.push(format!("line {i}"));
        }
        buf.flush();
        let all = buf.snapshot();
        assert_eq!(all.len(), MAX_LINES);
        assert_eq!(all.first().unwrap(), "line 50");
        assert_eq!(all.last().unwrap(), "line 249");
    }

    #[test]
    fn clear_empties_the_buffer() {
        let buf = ConsoleLogBuffer::default();
        buf.push("a".into());
        buf.clear();
        assert!(buf.snapshot().is_empty());
    }

    #[test]
    fn a_single_line_flushes_as_one_batch_event_only() {
        // `consoleLogBuffer.js:33` emits `lines` and nothing else; a second
        // event of any kind made the panel render the same log twice.
        let buf = ConsoleLogBuffer::default();
        let mut rx = buf.subscribe();
        buf.push("first".into());
        buf.flush();
        assert_eq!(
            rx.try_recv().unwrap(),
            ConsoleEvent::Lines(vec!["first".into()])
        );
        assert!(rx.try_recv().is_err(), "exactly one event per flush");
    }

    #[test]
    fn a_batch_of_50_flushes_immediately() {
        let buf = ConsoleLogBuffer::default();
        let mut rx = buf.subscribe();
        for i in 0..MAX_BATCH_LINES {
            buf.push(format!("l{i}"));
        }
        // No explicit flush: the 50th line flushed the batch itself.
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, ConsoleEvent::Lines(v) if v.len() == MAX_BATCH_LINES));
    }

    #[test]
    fn clear_reaches_every_subscriber() {
        let buf = ConsoleLogBuffer::default();
        let mut a = buf.subscribe();
        let mut b = buf.subscribe();
        buf.clear();
        assert_eq!(a.try_recv().unwrap(), ConsoleEvent::Clear);
        assert_eq!(b.try_recv().unwrap(), ConsoleEvent::Clear);
    }
}
