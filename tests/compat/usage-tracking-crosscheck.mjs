#!/usr/bin/env node
// usage-core `tracking` module vs the live `open-sse/utils/usageTracking.js`.
//
//   node tests/compat/usage-tracking-crosscheck.mjs
//
// Both sides run the same input lists in the same order; the Rust emitter
// (`cargo run -p usage-core --example emit`) publishes them under the keys read
// here. A `null` result means "returned null/undefined" on either side.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "usage-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const U = await js("open-sse/utils/usageTracking.js");

let fail = 0;
let checked = 0;
const nullish = (v) => (v === undefined ? null : v);
const eq = (name, rustOut, jsOut) => {
  checked++;
  const a = JSON.stringify(rustOut);
  const b = JSON.stringify(nullish(jsOut));
  if (a !== b) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${b}\n  rust: ${a}`);
  }
};

// --- addBufferToUsage -------------------------------------------------------
const BUFFER_CASES = [
  { prompt_tokens: 10, completion_tokens: 5 },
  { input_tokens: 10, output_tokens: 5 },
  { prompt_tokens: 1, completion_tokens: 2, total_tokens: 3 },
  { input_tokens: 1, total_tokens: 3 },
  { prompt_tokens: "5" },
  { input_tokens: null },
  {},
  { prompt_tokens: 1.5, completion_tokens: 2.5 },
  null,
  [1, 2],
];
BUFFER_CASES.forEach((usage, i) =>
  eq(`addBufferToUsage ${i}`, rust.addBuffer[i], U.addBufferToUsage(usage))
);

// --- normalizeUsage ---------------------------------------------------------
const NORMALIZE_CASES = [
  { prompt_tokens: "12", completion_tokens: "x" },
  { prompt_tokens: null },
  { prompt_tokens: 1, completion_tokens: 0, total_tokens: 1 },
  { cache_read_input_tokens: "3", cache_creation_input_tokens: 4 },
  { prompt_tokens_details: { cached_tokens: 7 }, x: 1 },
  { prompt_tokens_details: null },
  { prompt_tokens: true },
  {},
  null,
  5,
  [1],
];
NORMALIZE_CASES.forEach((usage, i) =>
  eq(`normalizeUsage ${i}`, rust.normalize[i], U.normalizeUsage(usage))
);

// --- canonicalizeUsage ------------------------------------------------------
const CANONICAL_CASES = [
  { prompt_tokens: 10, completion_tokens: 4, cache_read_input_tokens: 3, cache_creation_input_tokens: 2 },
  { prompt_tokens: 10, completion_tokens: 4, cache_read_input_tokens: 3 },
  { input_tokens: 10, output_tokens: 4, cache_read_input_tokens: 3 },
  { prompt_tokens: 10, completion_tokens: 4, cached_tokens: 3, cache_read_input_tokens: 9 },
  { prompt_tokens: 10, completion_tokens: 4, prompt_tokens_details: { cached_tokens: 3 } },
  { prompt_tokens: 10, completion_tokens: 4, prompt_tokens_details: { cache_creation_tokens: 3 } },
  { prompt_tokens: 10, completion_tokens: 4, reasoning_tokens: 7 },
  { prompt_tokens: "10", completion_tokens: "x" },
  {},
  null,
  [],
];
CANONICAL_CASES.forEach((usage, i) =>
  eq(`canonicalizeUsage ${i}`, rust.canonicalize[i], U.canonicalizeUsage(usage))
);

// --- hasValidUsage ----------------------------------------------------------
[
  { prompt_tokens: 1 },
  { prompt_tokens: 0 },
  { input_tokens: 2 },
  { promptTokenCount: 3 },
  { prompt_tokens: "5" },
  { prompt_tokens: -1 },
  {},
  null,
].forEach((usage, i) => eq(`hasValidUsage ${i}`, rust.hasValid[i], U.hasValidUsage(usage)));

// --- extractUsage -----------------------------------------------------------
const EXTRACT_CASES = [
  { type: "message_start", message: { usage: { input_tokens: 7, output_tokens: 1 } } },
  { type: "message_start", message: { usage: { input_tokens: 7, cache_read_input_tokens: 3 } } },
  { type: "message_start", message: {} },
  { type: "message_delta", usage: { output_tokens: 5 } },
  { type: "message_delta", usage: null },
  {
    type: "response.completed",
    response: { usage: { input_tokens: 9, output_tokens: 2, input_tokens_details: { cached_tokens: 4 } } },
  },
  { type: "response.done", response: { usage: { input_tokens: 0, prompt_tokens: 9, completion_tokens: 3 } } },
  { usage: { prompt_tokens: 9, completion_tokens: 2, prompt_tokens_details: { cached_tokens: 4 } } },
  { usage: { prompt_tokens: 9, prompt_cache_hit_tokens: 6 } },
  { usage: { completion_tokens: 2 } },
  {
    usageMetadata: {
      promptTokenCount: 5,
      candidatesTokenCount: 2,
      totalTokenCount: 7,
      cachedContentTokenCount: 1,
      thoughtsTokenCount: 3,
    },
  },
  { response: { usageMetadata: { promptTokenCount: 5, candidatesTokenCount: 2 } } },
  { usageMetadata: null },
  { done: true, prompt_eval_count: 10, eval_count: 5 },
  { done: true, prompt_eval_count: 10, eval_count: 5, prompt_eval_cached_count: 4 },
  { done: true, prompt_eval_count: "10" },
  { done: false, prompt_eval_count: 10 },
  { type: "ping" },
  null,
  "str",
];
EXTRACT_CASES.forEach((chunk, i) => eq(`extractUsage ${i}`, rust.extract[i], U.extractUsage(chunk)));

// --- mergeUsage -------------------------------------------------------------
const MERGE_CASES = [
  [{ prompt_tokens: 100, completion_tokens: 1 }, { prompt_tokens: 40, cache_read_input_tokens: 60 }],
  [{ prompt_tokens: 100, cache_read_input_tokens: 1 }, { prompt_tokens: 40, cache_read_input_tokens: 60 }],
  [{ prompt_tokens: 5 }, { prompt_tokens: 9 }],
  [
    { prompt_tokens: 5, prompt_tokens_details: { cached_tokens: 1 } },
    { prompt_tokens_details: { cached_tokens: 3 } },
  ],
  [{ prompt_tokens: 5 }, { prompt_tokens: "7" }],
  [null, { a: 1 }],
  [{ a: 1 }, null],
  [null, null],
  [null, { a: 1 }],
];
MERGE_CASES.forEach(([prev, next], i) =>
  eq(`mergeUsage ${i}`, rust.merge[i], U.mergeUsage(prev, next))
);

// --- estimates --------------------------------------------------------------
const ESTIMATE_CASES = [
  [{}, 0],
  [{ messages: [{ role: "user", content: "hello" }] }, 12],
  [{ s: "😀" }, 100],
  [null, 5],
  [[], 3],
  [{ a: 1 }, -4],
  [{ a: 1 }, 4],
  [{ a: 1 }, 3.9],
];
ESTIMATE_CASES.forEach(([body, len], i) => {
  const row = rust.estimates[i];
  eq(`estimateInputTokens ${i}`, row.input, U.estimateInputTokens(body));
  eq(`estimateOutputTokens ${i}`, row.output, U.estimateOutputTokens(len));
  eq(`estimateUsage openai ${i}`, row.usageOpenai, U.estimateUsage(body, len, "openai"));
  eq(`estimateUsage claude ${i}`, row.usageClaude, U.estimateUsage(body, len, "claude"));
});

// --- filterUsageForFormat ---------------------------------------------------
const FILTER_CASES = [
  ["claude", { prompt_tokens: 1, input_tokens: 2, output_tokens: 3, estimated: true, cache_read_input_tokens: 4, x: 5 }],
  ["gemini", { promptTokenCount: 1, candidatesTokenCount: 2, totalTokenCount: 3, prompt_tokens: 9 }],
  ["gemini-cli", { promptTokenCount: 1, thoughtsTokenCount: 2, prompt_tokens: 9 }],
  ["antigravity", { promptTokenCount: 1, cachedContentTokenCount: 2 }],
  ["openai-responses", { input_tokens: 1, output_tokens: 2, prompt_tokens: 9, input_tokens_details: { x: 1 } }],
  ["openai-response", { input_tokens: 1, prompt_tokens: 9 }],
  ["openai", { prompt_tokens: 1, cached_tokens: 2, input_tokens: 9, estimated: false }],
  ["kiro", { prompt_tokens: 1, completion_tokens: 0, total_tokens: 1 }],
  ["ollama", {}],
  ["nonsense", { prompt_tokens: 1 }],
];
FILTER_CASES.forEach(([format, usage], i) =>
  eq(`filterUsageForFormat ${format}`, rust.filter[i], U.filterUsageForFormat(usage, format))
);

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
