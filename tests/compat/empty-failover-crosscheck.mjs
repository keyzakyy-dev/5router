#!/usr/bin/env node
// Crosscheck for `sse-framing-core`'s `empty_failover` against
// `open-sse/services/emptyFailover.js`.
//
//   node tests/compat/empty-failover-crosscheck.mjs
//
// `peekStreamForContent` / `reconstructStream` are stream I/O and are not ported.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const ef = await import(path.join(REPO, "open-sse/services/emptyFailover.js"));

const DELTAS = [
  null,
  undefined,
  {},
  { role: "assistant" },
  { content: "" },
  { content: "x" },
  { content: [] },
  { content: [{ type: "text", text: "x" }] },
  { tool_calls: [] },
  { tool_calls: [{ id: "1" }] },
  { content: "", tool_calls: [{ id: "1" }] },
  { output_text: "" },
  { output_text: "abc" },
  { role: "assistant", content: "hi" },
  { reasoning_content: "thinking" },
  { reasoning: "thinking" },
  { content: 5 },
  { content: true },
  "not-an-object",
];

const LINES = [
  "",
  "   ",
  "data: [DONE]",
  ": comment",
  "event: ping",
  'data: {"choices":[{"delta":{"content":"hi"}}]}',
  'data: {"choices":[{"delta":{"role":"assistant"}}]}',
  'data: {"choices":[{"delta":{"reasoning_content":"r"}}]}',
  'data: {"choices":[{"delta":{},"finish_reason":"stop"}]}',
  'data: {"choices":[{"message":{"content":"m"}}]}',
  'data: {"choices":[{"delta":{"tool_calls":[{"id":"1"}]}}]}',
  'data: {"choices":[{"delta":{"content":""},"finish_reason":"length"}]}',
  // Claude events.
  'data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"a"}}',
  'data: {"type":"content_block_delta","delta":{"type":"text_delta","text":""}}',
  'data: {"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{"}}',
  'data: {"type":"content_block_start","content_block":{"type":"tool_use","id":"t"}}',
  'data: {"type":"content_block_start","content_block":{"type":"text","text":""}}',
  'data: {"type":"content_block_start","content_block":{"type":"text","text":"x"}}',
  'data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}',
  'data: {"type":"message_delta","delta":{"stop_reason":"refusal"}}',
  'data: {"type":"message_delta","delta":{"stop_reason":"max_tokens"}}',
  'data: {"type":"message_delta","delta":{}}',
  // Responses events.
  'data: {"type":"response.output_text.delta","delta":"a"}',
  'data: {"type":"response.output_text.delta","delta":""}',
  'data: {"type":"response.output_text.done","text":"a"}',
  'data: {"type":"response.function_call_arguments.delta","delta":"{"}',
  'data: {"type":"response.custom_tool_call_input.delta","delta":"x"}',
  'data: {"type":"response.output_item.added","item":{"type":"function_call"}}',
  'data: {"type":"response.output_item.done","item":{"type":"custom_tool_call"}}',
  'data: {"type":"response.output_item.added","item":{"type":"message"}}',
  'data: {"type":"response.completed"}',
  'data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}',
  'data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}',
  'data: {"type":"response.incomplete","response":{"incomplete_details":{}}}',
  'data: {"type":"response.incomplete"}',
  'data: {"type":"response.failed"}',
];

const SCANS = [
  { text: "", state: null },
  { text: "\n", state: null },
  { text: 'data: {"choices":[{"delta":{"content":"a"}}]}\n', state: null },
  { text: 'data: {"choices":[{"delta":{"content":"a"}}]}\npartial', state: null },
  { text: 'partial-data: {"choices":[{"delta":{"content":"a"}}]}', state: null },
  {
    text: 'data: {"choices":[{"delta":{},"finish_reason":"length"}]}\n',
    state: { sawContent: true, finishReason: "stop" },
  },
  {
    text: 'data: {"choices":[{"delta":{"content":"x"}}]}\ndata: {"choices":[{"delta":{},"finish_reason":"stop"}]}\n',
    state: null,
  },
];

const NO_RETRY = [null, "", "stop", "content_filter", "CONTENT_FILTER", "Content_Filter", "length", "failed", 0, "0"];

const cases = [
  ...DELTAS.map((delta) => ({ kind: "delta", delta })),
  ...LINES.map((line) => ({ kind: "line", line })),
  ...SCANS.map((scan) => ({ kind: "scan", text: scan.text, state: scan.state })),
  ...NO_RETRY.map((finishReason) => ({ kind: "noRetry", finishReason })),
];

const expected = cases.map((testCase) => {
  switch (testCase.kind) {
    case "delta":
      return { result: ef.deltaHasClientContent(testCase.delta) };
    case "line": {
      const info = ef.inspectSSELine(testCase.line);
      return { content: info.content, finishReason: info.finishReason ?? null };
    }
    case "scan": {
      const state = testCase.state
        ? { sawContent: testCase.state.sawContent, finishReason: testCase.state.finishReason ?? null }
        : { sawContent: false, finishReason: null };
      const out = ef.scanSSEBuffer(testCase.text, state);
      return {
        sawContent: out.sawContent,
        finishReason: out.finishReason ?? null,
        pending: out.pending,
      };
    }
    case "noRetry":
      return { result: ef.isNoRetryFinish(testCase.finishReason) };
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "sse-framing-core", "--example", "emit_empty_failover"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(cases),
    }
  )
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const a = JSON.stringify(rustValue ?? null);
  const b = JSON.stringify(jsValue ?? null);
  if (a !== b) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${b}\n  rust: ${a}`);
  }
};

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "line"
      ? `line ${JSON.stringify(testCase.line)}`
      : testCase.kind === "scan"
        ? `scan ${JSON.stringify(testCase.text).slice(0, 70)}`
        : `${testCase.kind} ${JSON.stringify(testCase.delta ?? testCase.finishReason)}`;
  eq(label, rust.results[index], expected[index]);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
