#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `openai_responses` module against the
// live `open-sse/translator/response/openai-responses.js`.
//
//   node tests/compat/translator-responses-crosscheck.mjs
//
// Both directions are checked. The forward one is **event-shaped**: the whole
// `{ event, data }` array is compared, `sequence_number` included, because the
// counter is seeded from `state.seq` and is part of the wire format. The state
// is the real `initState("openai-responses")`, which is what the live stream
// layer passes.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

const HOOK = [
  'import { existsSync } from "node:fs";',
  'export async function resolve(specifier, context, nextResolve) {',
  '  if (specifier.startsWith("@/")) {',
  '    const base = ' + JSON.stringify(SRC) + ' + "/" + specifier.slice(2);',
  '    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);',
  '  }',
  '  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {',
  '    const candidate = new URL(specifier + ".js", context.parentURL);',
  '    if (existsSync(candidate)) return nextResolve(candidate.href, context);',
  '  }',
  '  return nextResolve(specifier, context);',
  '}',
].join("\n");
register("data:text/javascript," + encodeURIComponent(HOOK));

const NOW = 1_700_000_000_000;
const realNow = Date.now;
Date.now = () => NOW;

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "translator-openai-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { initState } = await import(path.join(REPO, "open-sse/translator/index.js"));
const R = await import(path.join(REPO, "open-sse/translator/response/openai-responses.js"));

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b === undefined ? null : b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

// --- forward: Chat Completions -> Responses --------------------------------
const CHUNKS = [
  {
    id: "c1",
    object: "chat.completion.chunk",
    choices: [{ index: 0, delta: { role: "assistant", content: "He" }, finish_reason: null }],
    model: "om",
  },
  { id: "c1", choices: [{ index: 0, delta: { content: "llo" }, finish_reason: null }] },
  {
    id: "c1",
    choices: [{ index: 0, delta: { content: "<think>hm</think>ans" }, finish_reason: null }],
  },
  {
    id: "c1",
    choices: [
      {
        index: 0,
        delta: { tool_calls: [{ index: 0, id: "t1", function: { name: "f", arguments: '{"a":' } }] },
        finish_reason: null,
      },
    ],
  },
  {
    id: "c1",
    choices: [
      {
        index: 0,
        delta: { tool_calls: [{ index: 0, function: { arguments: "1}" } }] },
        finish_reason: "tool_calls",
      },
    ],
    usage: { prompt_tokens: 3, completion_tokens: 2 },
  },
  { id: "c1", choices: [], usage: { prompt_tokens: 3, completion_tokens: 2 } },
  null,
];
const state = initState("openai-responses");
state.targetFormat = "openai";
const forward = CHUNKS.map((chunk) => R.openaiToOpenAIResponsesResponse(chunk, state));
eq("forward events", rust.responsesForward, forward);
eq("forward seq", rust.responsesSeq, state.seq);

// Deferred completion on the direct route: `finish_reason` without usage must
// not emit `response.completed`.
const deferState = initState("openai-responses");
deferState.targetFormat = "openai";
const deferred = [
  { id: "c2", choices: [{ index: 0, delta: { content: "x" }, finish_reason: "stop" }] },
  null,
].map((chunk) => R.openaiToOpenAIResponsesResponse(chunk, deferState));
eq("forward deferred completion", rust.responsesDeferred, deferred);

// --- reverse: Responses -> Chat Completions --------------------------------
const EVENTS = [
  { type: "response.output_text.delta", delta: "He" },
  { type: "response.output_text.done", text: "He" },
  {
    type: "response.output_item.added",
    item: { id: "i1", type: "function_call", call_id: "c9", name: "f" },
  },
  { type: "response.function_call_arguments.delta", item_id: "i1", delta: '{"a":' },
  {
    type: "response.output_item.added",
    item: { id: "i2", type: "custom_tool_call", call_id: "c10", name: "exec" },
  },
  { type: "response.custom_tool_call_input.delta", item_id: "i2", delta: "ls" },
  { type: "response.reasoning_summary_text.delta", delta: "hm" },
  {
    type: "response.completed",
    response: { usage: { input_tokens: 4, output_tokens: 2, input_tokens_details: { cached_tokens: 1 } } },
  },
  { type: "response.completed", response: { usage: { input_tokens: 4, output_tokens: 2 } } },
  { type: "response.failed", response: { error: { message: "nope" } } },
  { type: "unknown.event" },
  null,
];
const revState = initState("openai-responses");
const reverse = EVENTS.map((event) => R.openaiResponsesToOpenAIResponse(event, revState));
eq("reverse chunks", rust.responsesReverse, reverse);

// Error-first stream: `error` then `response.failed` for the same failure.
const errState = initState("openai-responses");
const errs = [
  { type: "error", error: { message: "boom" } },
  { type: "response.failed", response: { error: { message: "boom" } } },
  { type: "error", error: { code: 400, detail: "x" } },
  null,
  null,
].map((event) => R.openaiResponsesToOpenAIResponse(event, errState));
eq("reverse errors", rust.responsesErrors, errs);

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
