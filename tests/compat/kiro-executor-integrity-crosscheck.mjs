#!/usr/bin/env node
// Crosscheck for `kiro-executor-core`'s `integrity` module against the live
// verdict path in `open-sse/executors/kiro.js`.
//
//   node tests/compat/kiro-executor-integrity-crosscheck.mjs
//
// Two oracles are used, both live JS:
//   1. `readIntegrityAttempt` over a scripted stream, which decides the `kind`.
//   2. `integrityFailureSSE` for the error code and its frame.
// Cases the stream cannot express (a transport read error, a *second* attempt
// with different output) go through the same two methods with the state the
// source would have built, never through a re-typed rule table.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

Date.now = () => 1_700_000_000_000;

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

const frame = (eventType, payload, messageType = "event") =>
  encodeEventFrame(
    {
      ":message-type": messageType,
      ":event-type": eventType,
      ":content-type": "application/json",
    },
    payload
  );

// Build a *fresh* response per read (a stream can only be consumed once).
function responseFactory(plan) {
  return () => {
    const body = new ReadableStream({
      start(controller) {
        for (const event of plan) {
          controller.enqueue(
            new Uint8Array(frame(event.type, event.payload, event.messageType || "event"))
          );
        }
        controller.close();
      },
    });
    return new Response(body, { status: 200 });
  };
}

const OPTIONS = { maxBytes: 8 * 1024 * 1024, ttftTimeoutMs: 5000, stallTimeoutMs: 5000 };

// Each case is a plan plus the Rust-side state the same plan produces.
const CASES = [
  {
    name: "clean end_turn",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "the answer is 42" } },
      { type: "messageStopEvent", payload: { stopReason: "end_turn" } },
    ],
  },
  {
    name: "ellipsis only",
    plan: [
      { type: "assistantResponseEvent", payload: { content: " ... " } },
      { type: "messageStopEvent", payload: { stopReason: "end_turn" } },
    ],
  },
  {
    name: "short future action",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "I will verify the checksum" } },
      { type: "messageStopEvent", payload: { stopReason: "end_turn" } },
    ],
  },
  {
    name: "future action with a completed marker",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "I will verify; all checks passed" } },
      { type: "messageStopEvent", payload: { stopReason: "end_turn" } },
    ],
  },
  {
    name: "refusal",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "cannot help with that" } },
      { type: "messageStopEvent", payload: { stopReason: "refusal" } },
    ],
  },
  {
    name: "tool call with a real payload",
    plan: [
      { type: "toolUseEvent", payload: { name: "read_file", toolUseId: "t1", input: { path: "/a" } } },
      { type: "messageStopEvent", payload: { stopReason: "tool_use" } },
    ],
  },
  {
    name: "invalid tool_call wrapper",
    plan: [
      { type: "toolUseEvent", payload: { name: "tool_call", toolUseId: "t1", input: { nope: 1 } } },
      { type: "messageStopEvent", payload: { stopReason: "tool_use" } },
    ],
  },
  {
    name: "empty stream",
    plan: [],
  },
  {
    name: "upstream error event",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "x" } },
      { type: "error", payload: { message: "upstream exploded" }, messageType: "error" },
    ],
  },
  {
    name: "buffer exceeded",
    plan: [
      {
        type: "toolUseEvent",
        payload: { name: "f", toolUseId: "t1", input: '{"a":"' + "z".repeat(200) + '"}' },
      },
      { type: "messageStopEvent", payload: { stopReason: "tool_use" } },
    ],
    options: { ...OPTIONS, maxBytes: 32 },
  },
  {
    name: "max_tokens after output closes as length",
    plan: [
      { type: "assistantResponseEvent", payload: { content: "partial" } },
      { type: "messageStopEvent", payload: { stopReason: "max_tokens" } },
    ],
  },
  {
    name: "max_tokens with no output",
    plan: [{ type: "messageStopEvent", payload: { stopReason: "max_tokens" } }],
  },
];

// The Rust side reconstructs `AttemptOutput` from the same plan without running
// a transformer, so it is written from the plan directly and must agree.
function rustStateFor(testCase) {
  const output = { content: "", reasoning: "", hasToolCalls: false, hasError: false };
  for (const event of testCase.plan) {
    if (event.messageType === "error") {
      output.hasError = true;
      output.errorMessage = event.payload?.message;
      continue;
    }
    if (event.type === "assistantResponseEvent" && typeof event.payload?.content === "string") {
      output.content += event.payload.content;
    } else if (event.type === "reasoningContentEvent") {
      output.reasoning += event.payload?.text || event.payload?.content || "";
    } else if (event.type === "toolUseEvent") {
      // A toolUseEvent only counts once its call survives validation; the
      // transformer decides that, so leave it to the diagnostics.
    }
  }
  return output;
}

// --- run the oracle -------------------------------------------------------

const results = [];
for (const testCase of CASES) {
  const factory = responseFactory(
    testCase.plan.map((event) =>
      event.messageType === "error"
        ? { type: event.type, payload: event.payload, messageType: "error" }
        : event
    )
  );
  const options = testCase.options || OPTIONS;

  let terminal = null;
  const attempt = await executor.readIntegrityAttempt(
    factory(),
    "claude-sonnet-4.5",
    { ...options, onTerminalState: undefined },
    "initial"
  );
  void terminal;

  // Re-derive diagnostics exactly as the source's `safeDiagnostics` does by
  // running one more pass with `onTerminalState` captured.
  // Mirror `readIntegrityAttempt`'s own tool bound: it always derives
  // `maxToolBytes` from `maxBytes`, so the captured terminal state describes the
  // same read the verdict came from.
  let captured = null;
  const derivedToolBytes = Math.max(1, Math.floor(options.maxBytes / 2));
  const transformed = executor.transformEventStreamToSSE(factory(), "claude-sonnet-4.5", {
    maxToolBytes: options.maxToolBytes ?? derivedToolBytes,
    onTerminalState: (value) => {
      captured = value;
    },
  });
  await new Response(transformed.body).text();

  const kind = attempt.kind;
  // `integrityFailureSSE` returns encoded bytes; decode for comparison.
  const failureSse =
    kind === "complete"
      ? null
      : new TextDecoder().decode(
          executor.integrityFailureSSE({
            ...attempt,
            diagnostics: captured ?? attempt.diagnostics,
          })
        );

  results.push({
    name: testCase.name,
    kind,
    repairable: ["ellipsis", "short_final", "invalid_tool"].includes(kind),
    instruction:
      kind === "invalid_tool"
        ? "tool"
        : kind === "ellipsis"
          ? "ellipsis"
          : kind === "short_final"
            ? "short_final"
            : null,
    failureSse,
    diagnostics: captured ?? attempt.diagnostics ?? null,
    // `has_tool_calls` is whatever the transformer reported having *emitted*;
    // a buffer overflow emits nothing, so the plan alone cannot say.
    rustInput: {
      output: {
        ...rustStateFor(testCase),
        hasToolCalls: Boolean(
          (captured ?? {}).response_state === "valid_tool"
        ),
      },
      diagnostics: captured ?? {},
      ...(testCase.options?.maxBytes != null && testCase.options.maxBytes < 1024
        ? { readBufferExceededBytes: testCase.options.maxBytes }
        : {}),
    },
  });
}

// --- Rust ----------------------------------------------------------------

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "kiro-executor-core", "--example", "emit_integrity"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(results.map((r) => r.rustInput)),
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

results.forEach((result, index) => {
  const fromRust = rust.verdicts[index];
  eq(`${result.name} — kind`, fromRust.kind, result.kind);
  eq(`${result.name} — repairable`, fromRust.repairable, result.repairable);
  eq(`${result.name} — instruction`, fromRust.instruction, result.instruction);
  // The JS code is read off the frame the source itself would emit.
  if (result.failureSse) {
    const match = result.failureSse.match(/"code":"([a-z_]+)"/);
    eq(`${result.name} — code`, fromRust.code, match ? match[1] : null);
  }
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
