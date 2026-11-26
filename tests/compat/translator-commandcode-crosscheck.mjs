#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s CommandCode response translator
// against the live `open-sse/translator/response/commandcode-to-openai.js`.
//
//   node tests/compat/translator-commandcode-crosscheck.mjs
//
// One scripted event stream, replayed in the same order against one state. The
// comparison is every emitted chunk, plus the "no output" (`null`) and "throw"
// (`{error}`) outcomes — the source's three return shapes.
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
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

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

const cc = await import(path.join(REPO, "open-sse/translator/response/commandcode-to-openai.js"));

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

// The emitter publishes the exact inputs it used, so the JS side replays those
// rather than a hand-copied list that could drift.
const EVENTS = rust.commandcodeEvents;

const state = {};
const results = EVENTS.map((event) => {
  try {
    const out = cc.commandCodeToOpenAIResponse(event, state);
    return out === null ? null : out;
  } catch (err) {
    return { error: err.message };
  }
});
results.forEach((out, i) => eq(`commandCodeToOpenAIResponse ${i}`, rust.commandcode[i], out));

// A fresh stream whose `finish` arrives with no prior `finish-step`.
const plainState = {};
const plainOut = [
  { type: "text-delta", text: "x" },
  { type: "finish", finishReason: "length", totalUsage: { inputTokens: 1, outputTokens: 1 } },
].map((event) => cc.commandCodeToOpenAIResponse(event, plainState));
eq("commandcode finish without finish-step", rust.commandcodePlain, plainOut);

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
