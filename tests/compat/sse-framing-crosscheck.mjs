#!/usr/bin/env node
// Crosscheck for `sse-framing-core` against the live
// `open-sse/utils/{streamHelpers,responsesStreamHelpers}.js`.
//
//   node tests/compat/sse-framing-crosscheck.mjs
//
// The comparison is full strings: frame bytes are the contract. `cleanUsagePayload`
// is not exported, so it is only ever exercised through `formatSSE` — the same
// path production uses.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

// `formatIncompleteOpenAIResponsesStreamFailure` calls `Date.now()` itself, so
// pin the clock before importing and pass the same value to Rust.
const NOW = 1_700_000_000_000;
const realNow = Date.now;
Date.now = () => NOW;

const helpers = await js("open-sse/utils/streamHelpers.js");
const responses = await js("open-sse/utils/responsesStreamHelpers.js");
const { FORMATS } = await js("open-sse/translator/formats.js");

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "sse-framing-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

// --- formatSSE --------------------------------------------------------------
// Inputs are written once and emitted by Rust as the same literals.
const FORMAT_CASES = [
  ["openai-null", null, FORMATS.OPENAI],
  ["openai-undefined", undefined, FORMATS.OPENAI],
  ["openai-done", { done: true }, FORMATS.OPENAI],
  ["openai-done-false", { done: false, a: 1 }, FORMATS.OPENAI],
  ["openai-done-zero", { done: 0, a: 1 }, FORMATS.OPENAI],
  ["openai-done-empty-string", { done: "", a: 1 }, FORMATS.OPENAI],
  ["openai-plain-object", { id: "c", choices: [] }, FORMATS.OPENAI],
  ["openai-string", "hello", FORMATS.OPENAI],
  ["openai-number", 5, FORMATS.OPENAI],
  ["openai-array", [1, "two", null], FORMATS.OPENAI],
  ["openai-empty-object", {}, FORMATS.OPENAI],
  ["openai-false", false, FORMATS.OPENAI],
  ["openai-zero", 0, FORMATS.OPENAI],
  ["openai-empty-string", "", FORMATS.OPENAI],
  ["event-and-data", { event: "e", data: { type: "t", n: 1 } }, FORMATS.OPENAI_RESPONSES],
  ["event-null-data", { event: "e", data: null }, FORMATS.OPENAI_RESPONSES],
  ["event-zero-data", { event: "e", data: 0 }, FORMATS.OPENAI_RESPONSES],
  ["event-empty-string-data", { event: "e", data: "" }, FORMATS.OPENAI_RESPONSES],
  ["event-empty-event", { event: "", data: { a: 1 } }, FORMATS.OPENAI_RESPONSES],
  ["event-string-data", { event: "e", data: "s" }, FORMATS.OPENAI_RESPONSES],
  ["event-usage-null", { event: "e", data: { usage: null, id: "r" } }, FORMATS.OPENAI_RESPONSES],
  ["claude-type", { type: "content_block_delta", x: 1 }, FORMATS.CLAUDE],
  ["claude-no-type", { x: 1 }, FORMATS.CLAUDE],
  ["claude-empty-type", { type: "", x: 1 }, FORMATS.CLAUDE],
  ["claude-as-openai", { type: "content_block_delta" }, FORMATS.OPENAI],
  ["nested-usage-null", { response: { usage: null, id: "r" }, z: 1 }, FORMATS.OPENAI_RESPONSES],
  ["nested-perf-null", { usage: { perf_metrics: null, tokens: 5 } }, FORMATS.OPENAI],
  ["nested-perf-kept", { usage: { perf_metrics: { x: 1 }, tokens: 5 } }, FORMATS.OPENAI],
  [
    "nested-deep",
    { a: { response: { usage: null, b: { response: { usage: null, c: 1 } } } } },
    FORMATS.OPENAI,
  ],
  ["unicode-and-escapes", { s: "héllo 😀 \"q\" \\ \n\t" }, FORMATS.OPENAI],
  ["big-numbers", { i: 9007199254740991, f: 0.1, neg: -0, e: 1e21 }, FORMATS.OPENAI],
  ["key-order", { z: 1, a: 2, m: { y: 3, b: 4 } }, FORMATS.OPENAI],
];

for (const [i, rustOut] of rust.formatSse.entries()) {
  const [name, data, format] = FORMAT_CASES[i];
  eq(`formatSSE ${name}`, rustOut, helpers.formatSSE(data, format));
}

// --- responsesStreamHelpers -------------------------------------------------
const EVENT_NAME_CASES = [
  ["both-given", "x", { type: "y" }],
  ["event-wins", "response.done", { type: "other" }],
  ["empty-event-falls-back", "", { type: "response.done" }],
  ["null-event", null, { type: "response.done" }],
  ["undefined-event", undefined, { type: "response.done" }],
  ["no-chunk", "x", null],
  ["no-event-no-chunk", null, null],
  ["non-string-type", null, { type: 5 }],
  ["missing-type", null, { a: 1 }],
  ["chunk-not-object", null, "str"],
];
for (const [i, rustOut] of rust.eventName.entries()) {
  const [name, eventName, chunk] = EVENT_NAME_CASES[i];
  eq(
    `eventName ${name}`,
    rustOut,
    responses.getOpenAIResponsesEventName(eventName, chunk)
  );
}

const TERMINAL_CASES = [
  ["completed", "response.completed", null],
  ["done", "response.done", null],
  ["failed", "response.failed", null],
  ["error", "error", null],
  ["chunk-type-error", null, { type: "error" }],
  ["status-completed", "response.created", { response: { status: "completed" } }],
  ["status-failed", "response.created", { response: { status: "failed" } }],
  ["status-in-progress", "response.created", { response: { status: "in_progress" } }],
  ["status-number", "response.created", { response: { status: 200 } }],
  ["no-response", "response.created", { type: "response.created" }],
  ["nothing", null, null],
  ["non-terminal-name", "response.output_text.delta", null],
];
for (const [i, rustOut] of rust.terminal.entries()) {
  const [name, eventName, chunk] = TERMINAL_CASES[i];
  eq(
    `terminal ${name}`,
    rustOut,
    responses.isOpenAIResponsesTerminalEvent(eventName, chunk)
  );
}

eq(
  "incomplete failure frame",
  rust.incompleteFailure,
  responses.formatIncompleteOpenAIResponsesStreamFailure()
);

// `buildAbortedResponsesTerminalBytes` returns Uint8Array; compare decoded text.
eq(
  "aborted terminal text",
  rust.abortedTerminal,
  new TextDecoder().decode(responses.buildAbortedResponsesTerminalBytes())
);

// --- stream_lines -----------------------------------------------------------
// Mirrored literals for the Rust `emit` example. Order is the contract.

const LINE_CASES = [
  ['{"a":1}', FORMATS.OLLAMA],
  ['  {"a":1}  ', FORMATS.OLLAMA],
  ["5", FORMATS.OLLAMA],
  ['data: {"a":1}', FORMATS.OLLAMA],
  ['{"a":1}', null],
  ['data: {"a":1}', null],
  ['data:{"a":1}', null],
  ['data:   {"a": 1}   ', null],
  ["data: [DONE]", null],
  ["data:  [DONE]  ", null],
  ["event: message", null],
  ["", null],
  [null, null],
  ["data: null", null],
  ['data: {"a":', null],
  ['data: {"s":"\\u00e9\\ud83d\\ude00"}', null],
  ["data: [1,2]", null],
  ['data: "str"', null],
  ["data: 5", null],
  ["data: true", null],
  ['D: {"a":1}', null],
  ['x{"a":1}', FORMATS.OLLAMA],
];
const parseOut = (v) => (v === undefined || v === null ? null : v);
for (const [i, rustOut] of rust.parseSseLine.entries()) {
  const [line, format] = LINE_CASES[i];
  eq(`parseSSELine ${i} ${JSON.stringify(line)}`, rustOut, parseOut(helpers.parseSSELine(line, format)));
}

const VALUABLE_CASES = [
  [{ choices: [{ delta: { content: "x" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { content: "" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { content: null } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { reasoning_content: "r" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { reasoning_content: "" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { tool_calls: [{}] } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { tool_calls: [] } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { tool_calls: null } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: {}, finish_reason: "stop" }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: {}, finish_reason: "" }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { role: "assistant" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: { role: "" } }] }, FORMATS.OPENAI],
  [{ choices: [{ delta: null }] }, FORMATS.OPENAI],
  [{ choices: [] }, FORMATS.OPENAI],
  [{}, FORMATS.OPENAI],
  [{ choices: [{ delta: { content: "x" } }] }, FORMATS.CLAUDE],
  [{ type: "content_block_delta", delta: { text: "" } }, FORMATS.CLAUDE],
  [{ type: "content_block_delta", delta: { text: "t" } }, FORMATS.CLAUDE],
  [{ type: "content_block_delta", delta: { thinking: "h" } }, FORMATS.CLAUDE],
  [{ type: "content_block_delta", delta: { partial_json: "{" } }, FORMATS.CLAUDE],
  [{ type: "content_block_delta" }, FORMATS.CLAUDE],
  [{ type: "message_start" }, FORMATS.CLAUDE],
  [{}, FORMATS.CLAUDE],
  [{ type: "content_block_delta", delta: { text: "" } }, FORMATS.OLLAMA],
];
for (const [i, rustOut] of rust.valuable.entries()) {
  const [chunk, format] = VALUABLE_CASES[i];
  eq(
    `hasValuableContent ${i}`,
    rustOut,
    // The JS returns the operand's value, not a boolean; the Rust side returns
    // an actual bool, so compare truthiness — that is all every caller does.
    Boolean(helpers.hasValuableContent(chunk, format))
  );
}

// One scripted sequence of chunks shares a single `seenIds` Map, like a stream.
const TOOL_SCRIPT = [
  { choices: [{ delta: { tool_calls: [{ index: 0, id: "call_a", function: { name: "f" } }] } }] },
  { choices: [{ delta: { tool_calls: [{ index: 0, function: { arguments: "{}" } }] } }] },
  { choices: [{ delta: { tool_calls: [{ index: 2 }] } }] },
  { choices: [{ delta: { tool_calls: [{ index: 2, function: { arguments: "1" } }] } }] },
  { choices: [{ delta: { tool_calls: [{ index: 0, id: "" }] } }] },
  { choices: [{ delta: {} }] },
  {},
  { choices: [{ delta: { tool_calls: "notarray" } }] },
];
const seenIds = new Map();
TOOL_SCRIPT.forEach((chunk, i) => {
  const changed = helpers.ensureStreamToolCallIds(chunk, seenIds);
  eq(`ensureStreamToolCallIds changed ${i}`, rust.toolCallChanged[i], changed);
  eq(`ensureStreamToolCallIds chunk ${i}`, rust.toolCallChunks[i], chunk);
});
for (const [i, index] of [0, 2, 3].entries()) {
  eq(`ensureStreamToolCallIds seen[${index}]`, rust.toolCallSeen[i], seenIds.get(index) ?? null);
}

const FIX_ID_CASES = [
  { id: "chat" },
  { id: "completion" },
  { id: "short" },
  { id: "chatcmpl-abcdefgh" },
  { id: "12345678" },
  { id: "1234567" },
  { id: "" },
  { id: 5 },
  {},
  { id: "chat", extend_fields: { requestId: "r1" } },
  { id: "chat", extend_fields: { traceId: "t1" } },
  { id: "chat", extend_fields: { requestId: "", traceId: "t1" } },
  { id: "chat", extend_fields: { requestId: 0, traceId: 7 } },
  { id: "chat", extend_fields: {} },
  { id: "chat", extend_fields: null },
  [1, 2],
  "string",
  null,
  { id: "😀😀😀😀", extend_fields: { traceId: "z" } },
];
FIX_ID_CASES.forEach((parsed, i) => {
  let changed;
  try {
    changed = helpers.fixInvalidId(parsed);
  } catch {
    // `parsed.id` on a non-object throws in JS; the Rust side is a no-op.
    changed = false;
  }
  eq(`fixInvalidId changed ${i}`, rust.fixIdChanged[i], changed);
  eq(`fixInvalidId result ${i}`, rust.fixIdAfter[i], parsed);
});

const { fallbackToolCallId } = await js("open-sse/translator/concerns/toolCall.js");
const FALLBACK_CASES = [undefined, null, 0, 2, "x", 1.5, true, false, [1, 2]];
for (const [i, rustOut] of rust.fallbackIds.entries()) {
  eq(`fallbackToolCallId ${i}`, rustOut, fallbackToolCallId(FALLBACK_CASES[i]));
}

const STREAM_ERROR_CASES = [
  [504, "upstream timed out", FORMATS.CLAUDE],
  [504, "upstream timed out", FORMATS.OPENAI],
  [500, null, FORMATS.OPENAI],
  [502, null, FORMATS.CLAUDE],
  [429, "", FORMATS.OPENAI],
  [418, "teapot", FORMATS.OPENAI],
  [400, "bad", FORMATS.OLLAMA],
];
for (const [i, rustOut] of rust.streamErrors.entries()) {
  const [status, message, format] = STREAM_ERROR_CASES[i];
  eq(
    `buildStreamErrorBytes ${i}`,
    rustOut,
    new TextDecoder().decode(helpers.buildStreamErrorBytes(status, message, format))
  );
}

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
