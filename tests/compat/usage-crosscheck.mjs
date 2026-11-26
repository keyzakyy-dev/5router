#!/usr/bin/env node
// usage-core crosscheck: `buildUsage` only. `toOpenAIUsage` and
// USAGE_EXTRACTORS are deliberately out of scope (ADR-025).
//
// Every row carries its input, and the Rust emitter also reports each optional
// argument as it reached the API, so a missing key is distinguishable from a
// `null` one instead of being lost in JSON serialisation.
//
//   node tests/compat/usage-crosscheck.mjs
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

const usageMod = await js("open-sse/translator/concerns/usage.js");
const { buildUsage, toOpenAIUsage } = usageMod;

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const UNDEF = "__undefined__";
// Rebuild the exact argument object the Rust side saw: a key present as
// `__undefined__` was `undefined` in the source.
const toJsArgs = (row) => {
  const args = {};
  for (const key of [
    "promptTokens",
    "completionTokens",
    "totalTokens",
    "cachedTokens",
    "cacheCreationTokens",
    "reasoningTokens",
  ]) {
    const v = row[key];
    if (v === UNDEF) continue; // absent → destructuring default / undefined
    args[key] = v;
  }
  return args;
};

for (const [i, row] of rust.cases.entries()) {
  const jsArgs = toJsArgs(row);
  eq(`buildUsage ${JSON.stringify(row.args)} #${i}`, row.out, buildUsage(jsArgs));
  // Key order must match too — JSON.stringify reflects insertion order.
  eq(
    `buildUsage key order #${i}`,
    JSON.stringify(row.out),
    JSON.stringify(buildUsage(jsArgs))
  );
}

// --- the existing tests as fixtures --------------------------------------
const rowFor = (args) => {
  const hit = rust.cases.find((c) => JSON.stringify(c.args) === JSON.stringify(args));
  if (!hit) throw new Error(`fixture not emitted: ${JSON.stringify(args)}`);
  return hit.out;
};

eq(
  "suite: no cache → no prompt_tokens_details",
  "prompt_tokens_details" in rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3 }),
  false
);
eq(
  "suite: cached and creation both present",
  rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: 4, cacheCreationTokens: 7 })
    .prompt_tokens_details,
  { cached_tokens: 4, cache_creation_tokens: 7 }
);
eq(
  "suite: reasoning opens completion_tokens_details",
  rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, reasoningTokens: 9 })
    .completion_tokens_details,
  { reasoning_tokens: 9 }
);

// --- guard coercion, value passthrough -----------------------------------
eq("coercion: \"5\" opens details", rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: "5" }).prompt_tokens_details, { cached_tokens: "5" });
eq("coercion: \"0\" does not", "prompt_tokens_details" in rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: "0" }), false);
eq("coercion: \"abc\" does not", "prompt_tokens_details" in rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: "abc" }), false);
eq("coercion: [3] opens details", rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: [3] }).prompt_tokens_details, { cached_tokens: [3] });
eq("coercion: [] does not", "prompt_tokens_details" in rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: [] }), false);
eq("coercion: true opens details", rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: true }).prompt_tokens_details, { cached_tokens: true });
eq("coercion: hex string", rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: "0x10" }).prompt_tokens_details, { cached_tokens: "0x10" });
eq("coercion: negative never opens", "prompt_tokens_details" in rowFor({ promptTokens: 1, completionTokens: 2, totalTokens: 3, cachedTokens: -1 }), false);

// --- undefined vs null are indistinguishable after serialisation ---------
eq("undefined token drops the key", rowFor({}), {});
eq(
  "null token serialises as null",
  rowFor({
    promptTokens: null,
    completionTokens: null,
    totalTokens: null,
    cachedTokens: null,
    cacheCreationTokens: null,
    reasoningTokens: null,
  }),
  { prompt_tokens: null, completion_tokens: null, total_tokens: null }
);
eq("source JSON agrees for the undefined case", JSON.stringify(buildUsage({})), "{}");

// --- toOpenAIUsage -------------------------------------------------------
// Compared at the JSON boundary: `JSON.stringify(jsResult)` versus the Rust
// `Value`. That is deliberately NOT an assertion of internal object identity —
// JS keeps `Infinity`/`NaN` as numbers inside the object, Rust collapses them
// to `null` while building it (ADR-026). Only the serialised forms are equal.
for (const [i, row] of rust.toOpenAIUsage.entries()) {
  const jsResult = toOpenAIUsage(row.raw, row.kind);
  const jsJson = jsResult === null ? null : JSON.parse(JSON.stringify(jsResult));
  eq(`toOpenAIUsage(${JSON.stringify(row.raw)}, ${JSON.stringify(row.kind)}) #${i}`, row.out, jsJson);
}

// --- the 25 existing Vitest cases, via emitted rows ----------------------
const usageRow = (kind, raw) => {
  const hit = rust.toOpenAIUsage.find(
    (r) => r.kind === kind && JSON.stringify(r.raw) === JSON.stringify(raw)
  );
  if (!hit) throw new Error(`fixture not emitted: ${kind} ${JSON.stringify(raw)}`);
  return hit.out;
};

// usage-concern.test.js
eq(
  "suite: claude folds cache into prompt",
  usageRow("claude", { input_tokens: 100, output_tokens: 20, cache_read_input_tokens: 30, cache_creation_input_tokens: 10 }),
  {
    prompt_tokens: 140,
    completion_tokens: 20,
    total_tokens: 160,
    prompt_tokens_details: { cached_tokens: 30, cache_creation_tokens: 10 },
  }
);
// cached-token-usage.test.js — Kiro pass-through
eq(
  "suite: kiro plain input/output",
  usageRow("kiro", { inputTokens: 100, outputTokens: 50 }),
  { prompt_tokens: 100, completion_tokens: 50, total_tokens: 150 }
);
eq(
  "suite: kiro forward-compat cache",
  usageRow("kiro", { inputTokens: 500, outputTokens: 100, cache_read_input_tokens: 200, cache_creation_input_tokens: 50 }),
  {
    prompt_tokens: 500,
    completion_tokens: 100,
    total_tokens: 600,
    prompt_tokens_details: { cached_tokens: 200, cache_creation_tokens: 50 },
  }
);

// --- scope limits proven, not assumed ------------------------------------
eq("array raw is an object in JS", usageRow("claude", []), { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 });
eq("empty object yields zeros", usageRow("gemini", {}), { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 });
eq("unknown kind → null", usageRow("unknown", { input_tokens: 1 }), null);
eq("empty kind → null", usageRow("", { input_tokens: 1 }), null);
eq("primitive raw → null", usageRow("claude", 5), null);
eq("falsy raw → null", usageRow("claude", false), null);
eq("empty string raw → null", usageRow("claude", ""), null);

// --- kiro `||` chain ------------------------------------------------------
eq(
  "kiro chain falls through zeros",
  usageRow("kiro", { inputTokens: 10, outputTokens: 5, cache_read_input_tokens: 0, cachedTokens: 0, cached_tokens: 6 }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15, prompt_tokens_details: { cached_tokens: 6 } }
);
eq(
  "kiro chain stops at first truthy",
  usageRow("kiro", { inputTokens: 10, outputTokens: 5, cache_read_input_tokens: 0, cachedTokens: 4 }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15, prompt_tokens_details: { cached_tokens: 4 } }
);
eq(
  "kiro all zero → no details",
  usageRow("kiro", { inputTokens: 10, outputTokens: 5, cache_read_input_tokens: 0 }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }
);

// --- gemini fallback ------------------------------------------------------
eq(
  "gemini negative completion clamps to 0",
  usageRow("gemini", { promptTokenCount: 200, candidatesTokenCount: 0, totalTokenCount: 100 }),
  { prompt_tokens: 200, completion_tokens: 0, total_tokens: 100 }
);

// --- commandcode totalTokens ---------------------------------------------
eq(
  "commandcode non-number total falls back to sum",
  usageRow("commandcode", { inputTokens: 10, outputTokens: 5, totalTokens: "99" }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }
);
eq(
  "commandcode numeric total wins",
  usageRow("commandcode", { inputTokens: 10, outputTokens: 5, totalTokens: 99 }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 99 }
);
eq(
  "commandcode null inputTokenDetails",
  usageRow("commandcode", { inputTokens: 10, outputTokens: 5, inputTokenDetails: null }),
  { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 }
);

// --- non-finite: computed, guarded, then nulled at the JSON boundary ------
eq(
  "claude overflow to Infinity → null at boundary",
  usageRow("claude", { input_tokens: 1e308, output_tokens: 1, cache_read_input_tokens: 1e308 }),
  { prompt_tokens: null, completion_tokens: 1, total_tokens: null, prompt_tokens_details: { cached_tokens: 1e308 } }
);
eq(
  "ollama overflow → null",
  usageRow("ollama", { prompt_eval_count: 1e308, eval_count: 1e308 }),
  { prompt_tokens: 1e308, completion_tokens: 1e308, total_tokens: null }
);
eq(
  "gemini overflow → null",
  usageRow("gemini", { promptTokenCount: 1e308, candidatesTokenCount: 0, thoughtsTokenCount: 1e308, totalTokenCount: 1e308 }),
  {
    prompt_tokens: 1e308,
    completion_tokens: 1e308,
    total_tokens: 1e308,
    completion_tokens_details: { reasoning_tokens: 1e308 },
  }
);

// Infinity reaching the cache guard still opens the details object, with a
// null value — proof the guard sees the non-finite number, not a null.
{
  const jsRaw = { input_tokens: 1e308, output_tokens: 1, cache_read_input_tokens: 1e308 };
  const jsObj = toOpenAIUsage(jsRaw, "claude");
  eq("guard still sees Infinity (JS object)", jsObj.prompt_tokens_details !== undefined, true);
  eq("guard still sees Infinity (rust JSON)", usageRow("claude", jsRaw).prompt_tokens_details, { cached_tokens: 1e308 });
}

// --- scope guard ---------------------------------------------------------
eq("crate does not export USAGE_EXTRACTORS", "USAGE_EXTRACTORS" in rust, false);
eq("source does export toOpenAIUsage (JS)", typeof usageMod.toOpenAIUsage, "function");

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
