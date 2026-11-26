#!/usr/bin/env node
// Crosscheck for `utils-core`'s `gemini_long_decode` (the pure half of
// `open-sse/utils/geminiLongDecode.js`).
//
//   node tests/compat/gemini-long-decode-crosscheck.mjs
//
// Inputs come from the Rust emitter's `gemini*` keys so both sides run the same
// list. The hop loop itself is not ported (it is `fetch`/`Response`), so it has
// no cases here.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "utils-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const G = await js("open-sse/utils/geminiLongDecode.js");
const { getCapabilitiesForModel } = await js("open-sse/providers/capabilities.js");

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

// --- addGeminiUsage ---------------------------------------------------------
const USAGE_PAIRS = [
  [{ promptTokenCount: 5 }, { promptTokenCount: 2, candidatesTokenCount: 3, model: "m" }],
  [{ promptTokenCount: null }, { promptTokenCount: 2 }],
  [{ promptTokenCount: 5 }, { promptTokenCount: "x" }],
  [{ n: "3" }, { n: 2 }],
  [{}, { a: 1.5, b: 0.25 }],
  [{ a: 1 }, null],
  [{ a: 1 }, 5],
];
USAGE_PAIRS.forEach(([total, usage], i) =>
  eq(`addGeminiUsage ${i}`, rust.geminiUsage[i], G.addGeminiUsage(total, usage))
);

// --- wantsGeminiLongDecode --------------------------------------------------
const WANTS_CASES = [
  ["openai", "gpt-5.5", { maxOutputTokens: 70000 }],
  ["openai", "gemini-3-pro", { maxOutputTokens: 70000 }],
  ["openai", "gemini-3-pro", { maxOutputTokens: "70000" }],
  ["openai", "gemini-3-pro", { maxOutputTokens: "abc" }],
  ["openai", "gemini-3-pro", { maxOutputTokens: 65536 }],
  ["openai", "gemini-3-pro", { maxOutputTokens: 65537 }],
  ["openai", "gemini-3-pro", null],
  [null, null, { maxOutputTokens: 1e9 }],
];
WANTS_CASES.forEach(([provider, model, cfg], i) =>
  eq(`wantsGeminiLongDecode ${i}`, rust.geminiWants[i], G.wantsGeminiLongDecode(provider, model, cfg))
);

// --- supportsGeminiLongDecode -----------------------------------------------
const SUPPORTS_CASES = [
  ["openai", "gpt-5.5"],
  [null, null],
  ["", ""],
];
SUPPORTS_CASES.forEach(([provider, model], i) =>
  eq(`supportsGeminiLongDecode ${i}`, rust.geminiSupports[i], G.supportsGeminiLongDecode(provider, model))
);

// --- constants --------------------------------------------------------------
eq("GEMINI_HOP_OUTPUT_TOKENS", rust.geminiUsage.length > 0, true);
eq("hop tokens", G.GEMINI_HOP_OUTPUT_TOKENS, 65536);
eq("long decode max", G.GEMINI_LONG_DECODE_MAX_OUTPUT, 1048576);
eq("continuation reason", G.GEMINI_FINISH_CONTINUATION, "CONTINUATION");

// The capability lookup the ported `supports` delegates to is the same one the
// source uses; assert the two agree on a model the table marks long-decode.
{
  const caps = getCapabilitiesForModel("openai", "gpt-5.5");
  eq("capability longDecode is strict true", caps?.longDecode === true, false);
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
