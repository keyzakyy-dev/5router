#!/usr/bin/env node
// Crosscheck for `kiro-executor-core`'s `transform` module against the live
// `KiroExecutor.transformEventStreamToSSE` in `open-sse/executors/kiro.js`.
//
//   node tests/compat/kiro-executor-transform-crosscheck.mjs
//
// The executor method is pure given a scripted `Response`: only `reader.read()`
// touches I/O, so a `ReadableStream` over the case's byte chunks is all it needs.
// `Date.now()` is pinned so `chatcmpl-<ms>` and `created` agree.
//
// Cases are generated here (EventStream frames are built with the real
// `encodeEventFrame`), then written to `cases.json` for the Rust example so both
// sides read identical bytes.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const NOW = 1_700_000_000_000;
const CASES_PATH = path.join(REPO, "rust/crates/kiro-executor-core/examples/cases.json");

Date.now = () => NOW;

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

const { KiroExecutor } = await import(path.join(REPO, "open-sse/executors/kiro.js"));
const { encodeEventFrame } = await import(path.join(REPO, "open-sse/utils/awsEventStream.js"));

const executor = new KiroExecutor();

// --- frame builders -------------------------------------------------------

const frame = (eventType, payload, messageType = "event") =>
  encodeEventFrame(
    {
      ":message-type": messageType,
      ":event-type": eventType,
      ":content-type": "application/json",
    },
    payload
  );

const concat = (buffers) => Buffer.concat(buffers);

const CORRUPT = Buffer.from([0, 0, 0, 32, 0, 0, 0, 4, 9, 9, 9, 9]);

// --- cases ----------------------------------------------------------------

const CASES = [
  {
    name: "text then end_turn",
    chunks: [
      frame("assistantResponseEvent", { content: "Hel" }),
      frame("assistantResponseEvent", { content: "lo" }),
      frame("messageStopEvent", { stopReason: "end_turn" }),
    ],
  },
  {
    name: "reasoning then text",
    chunks: [
      frame("reasoningContentEvent", { text: "thinking" }),
      frame("assistantResponseEvent", { content: "answer" }),
      frame("messageStopEvent", { stopReason: "end_turn" }),
    ],
  },
  {
    name: "inline thinking tags are stripped",
    chunks: [
      frame("assistantResponseEvent", { content: "before<thinking>hidden" }),
      frame("assistantResponseEvent", { content: "</thinking>\nafter" }),
      frame("messageStopEvent", { stopReason: "end_turn" }),
    ],
  },
  {
    name: "one tool call, arguments as object",
    chunks: [
      frame("toolUseEvent", { name: "read_file", toolUseId: "t1", input: { path: "/a" } }),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
  },
  {
    name: "one tool call, arguments streamed as strings",
    chunks: [
      frame("toolUseEvent", { name: "read_file", toolUseId: "t1", input: '{"pa' }),
      frame("toolUseEvent", { name: "read_file", toolUseId: "t1", input: 'th":"/a"}' }),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
  },
  {
    name: "two tool calls in one event",
    chunks: [
      frame("toolUseEvent", [
        { name: "a", toolUseId: "t1", input: {} },
        { name: "b", toolUseId: "t2", input: {} },
      ]),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
  },
  {
    name: "tool_call wrapper without nested name is dropped",
    chunks: [
      frame("toolUseEvent", { name: "tool_call", toolUseId: "t1", input: { notName: 1 } }),
      frame("assistantResponseEvent", { content: "kept text" }),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
  },
  {
    name: "metrics and context usage",
    chunks: [
      frame("assistantResponseEvent", { content: "hello world" }),
      frame("metricsEvent", { inputTokens: 11, outputTokens: 7, cacheReadInputTokens: 3 }),
      frame("contextUsageEvent", { contextUsagePercentage: 5 }),
      frame("meteringEvent", { usage: 0.25, unit: "credit" }),
      frame("messageStopEvent", { stopReason: "end_turn" }),
    ],
  },
  {
    name: "metering without metrics derives usage from context",
    chunks: [
      frame("assistantResponseEvent", { content: "abcd" }),
      frame("contextUsageEvent", { contextUsagePercentage: 50 }),
      frame("meteringEvent", { usage: 1 }),
      frame("messageStopEvent", { stopReason: "end_turn" }),
    ],
  },
  {
    name: "max_tokens after output closes as length",
    chunks: [
      frame("assistantResponseEvent", { content: "partial" }),
      frame("messageStopEvent", { stopReason: "max_tokens" }),
    ],
  },
  {
    name: "max_tokens before any output is terminal_incomplete",
    chunks: [frame("messageStopEvent", { stopReason: "max_tokens" })],
  },
  {
    name: "empty stream",
    chunks: [],
  },
  {
    name: "only metadata, no output",
    chunks: [frame("metadataEvent", { stopReason: "end_turn" })],
  },
  {
    name: "upstream error event",
    chunks: [
      frame("assistantResponseEvent", { content: "x" }),
      encodeEventFrame({ "message-type": "error", ":event-type": "error" }, {
        message: "upstream exploded",
      }),
    ],
  },
  {
    name: "truncated final frame",
    chunks: [frame("assistantResponseEvent", { content: "ok", pad: "x".repeat(40) }).subarray(0, 20)],
  },
  {
    name: "prelude crc mismatch",
    chunks: [Buffer.concat([frame("assistantResponseEvent", { content: "x" }).subarray(0, 8), CORRUPT.subarray(8, 12)])],
  },
  {
    name: "refusal stop reason",
    chunks: [
      frame("assistantResponseEvent", { content: "no" }),
      frame("messageStopEvent", { stopReason: "refusal" }),
    ],
  },
  {
    name: "tool input changes fragment type",
    chunks: [
      frame("toolUseEvent", { name: "f", toolUseId: "t1", input: '{"a"' }),
      frame("toolUseEvent", { name: "f", toolUseId: "t1", input: { a: 1 } }),
      frame("assistantResponseEvent", { content: "text" }),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
  },
  {
    name: "several chunks one frame each, split across reads",
    chunks: [
      ...splitRandom(concat([frame("assistantResponseEvent", { content: "a" })])),
      ...splitRandom(concat([frame("assistantResponseEvent", { content: "b" })])),
      ...splitRandom(concat([frame("messageStopEvent", { stopReason: "end_turn" })])),
    ],
  },
  {
    name: "tool buffer bound exceeded",
    chunks: [
      frame("toolUseEvent", { name: "f", toolUseId: "t1", input: '{"a":"' + "z".repeat(200) + '"}' }),
      frame("messageStopEvent", { stopReason: "tool_use" }),
    ],
    maxToolBytes: 16,
  },
];

// Split a buffer into two reads at byte 7, so frame headers straddle chunks.
function splitRandom(buffer) {
  if (buffer.length <= 8) return [buffer];
  return [buffer.subarray(0, 7), buffer.subarray(7)];
}

// --- run the oracle -------------------------------------------------------

const INF = Number.MAX_SAFE_INTEGER;

async function runJs(testCase) {
  const chunks = testCase.chunks;
  const stream = new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(new Uint8Array(chunk));
      controller.close();
    },
  });
  const response = new Response(stream, { status: 200 });
  const options = {};
  if (testCase.maxToolBytes != null) options.maxToolBytes = testCase.maxToolBytes;

  const transformed = executor.transformEventStreamToSSE(
    response,
    "claude-sonnet-4.5",
    options
  );

  const events = [];
  const idleComments = [];
  let terminal = null;
  const reader = transformed.body.getReader();
  const decoder = new TextDecoder();
  let pending = "";
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    pending += decoder.decode(value, { stream: true });
    // The JS enqueues one string per emit; a chunk can carry several.
    while (pending.includes("\n\n")) {
      const at = pending.indexOf("\n\n") + 2;
      events.push(pending.slice(0, at));
      pending = pending.slice(at);
    }
  }
  if (pending) events.push(pending);

  return { events, terminal };
}

// The JS does not expose `onTerminalState` through the public options; instead
// capture it the way the integrity gate does.
async function runJsWithTerminal(testCase) {
  const chunks = testCase.chunks;
  const stream = new ReadableStream({
    start(controller) {
      for (const chunk of chunks) controller.enqueue(new Uint8Array(chunk));
      controller.close();
    },
  });
  const options = {
    onTerminalState: (value) => {
      terminalCapture = value;
    },
  };
  if (testCase.maxToolBytes != null) options.maxToolBytes = testCase.maxToolBytes;
  let terminalCapture = null;
  const transformed = executor.transformEventStreamToSSE(
    new Response(stream, { status: 200 }),
    "claude-sonnet-4.5",
    options
  );
  const events = [];
  const decoder = new TextDecoder();
  let pending = "";
  const reader = transformed.body.getReader();
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    pending += decoder.decode(value, { stream: true });
    while (pending.includes("\n\n")) {
      const at = pending.indexOf("\n\n") + 2;
      events.push(pending.slice(0, at));
      pending = pending.slice(at);
    }
  }
  if (pending) events.push(pending);
  return { events, terminal: terminalCapture ?? null };
}

// --- write the Rust input -------------------------------------------------

writeFileSync(
  CASES_PATH,
  JSON.stringify(
    CASES.map((c) => ({
      name: c.name,
      chunks: c.chunks.map((b) => Buffer.from(b).toString("base64")),
      ...(c.maxToolBytes != null ? { maxToolBytes: c.maxToolBytes } : {}),
    })),
    null,
    0
  )
);

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "kiro-executor-core", "--example", "emit_transform"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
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
    let i = 0;
    while (i < Math.max(a.length, b.length) && a[i] === b[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${b.slice(Math.max(0, i - 120), i + 320)}\n  rust: ${a.slice(Math.max(0, i - 120), i + 320)}`
    );
  }
};

for (const [index, testCase] of CASES.entries()) {
  const js = await runJsWithTerminal(testCase);
  // Compare the byte stream, not the JS harness's arbitrary frame splits: one
  // Rust string may carry two SSE frames that `TextDecoder` delivered together.
  eq(`${testCase.name} — stream`, rust.transform[index].events.join(""), js.events.join(""));
  eq(
    `${testCase.name} — frame count`,
    rust.transform[index].events.join("").split("\n\n").filter(Boolean).length,
    js.events.join("").split("\n\n").filter(Boolean).length
  );
  eq(`${testCase.name} — terminal`, rust.transform[index].terminal, js.terminal);
}

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
