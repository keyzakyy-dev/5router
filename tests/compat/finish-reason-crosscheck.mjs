#!/usr/bin/env node
// finish-reason-core crosscheck. The Rust example emits each (format, reason)
// pair with both `toOpenAIFinish` and `fromOpenAIFinish` results; this script
// replays the same calls in JS and compares the raw values — `undefined` stays
// `undefined`, `null` stays `null`, objects stay objects.
//
//   node tests/compat/finish-reason-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "finish-reason-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { toOpenAIFinish, fromOpenAIFinish } = await js(
  "open-sse/translator/concerns/finishReason.js"
);
const { OPENAI_FINISH, CLAUDE_STOP, GEMINI_FINISH } = await js(
  "open-sse/translator/schema/finishReasons.js"
);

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

// Rust's `Option<Value>`: `None` serialises to null in our emit, so carry the
// distinction explicitly instead — a `None` would appear as `undefined` in JS.
const NONE = "__undefined__";

// Every case × both directions.
for (const [i, c] of rust.cases.entries()) {
  const jsTo = toOpenAIFinish(c.reason, c.format);
  const jsFrom = fromOpenAIFinish(c.reason, c.format);

  eq(
    `toOpenAIFinish(${c.label}, ${JSON.stringify(c.format)}) #${i}`,
    c.to === NONE ? undefined : c.to,
    jsTo
  );
  eq(
    `fromOpenAIFinish(${c.label}, ${JSON.stringify(c.format)}) #${i}`,
    c.from === NONE ? undefined : c.from,
    jsFrom
  );
}

// --- `undefined` as the reason -------------------------------------------
// The Rust API takes `Option<&Value>` so `undefined` is expressible; both
// functions are compared against the source with the argument omitted.
for (const [i, c] of rust.undefinedReason.entries()) {
  eq(
    `toOpenAIFinish(undefined, ${JSON.stringify(c.format)}) #${i}`,
    c.to === NONE ? undefined : c.to,
    toOpenAIFinish(undefined, c.format)
  );
  eq(
    `fromOpenAIFinish(undefined, ${JSON.stringify(c.format)}) #${i}`,
    c.from === NONE ? undefined : c.from,
    fromOpenAIFinish(undefined, c.format)
  );
}

// --- the 9 Vitest cases, asserted against the emitted rows ------------------
const row = (format, label) => {
  const hit = rust.cases.find((c) => c.format === format && c.label === label);
  if (!hit) throw new Error(`fixture not emitted: ${format}/${label}`);
  return hit;
};

for (const [input, expected] of [
  ["SAFETY", "content_filter"],
  ["RECITATION", "content_filter"],
  ["BLOCKLIST", "content_filter"],
  ["PROHIBITED_CONTENT", "content_filter"],
  ["OTHER", "stop"],
  ["unknown", "stop"],
  ["STOP", "stop"],
  ["MAX_TOKENS", "length"],
]) {
  eq(`suite gemini ${input}`, row("gemini", input).to, expected);
}
for (const [input, expected] of [
  ["length", "length"],
  ["max_tokens", "length"],
  ["tool_calls", "tool_calls"],
  ["unknown", "stop"],
]) {
  eq(`suite ollama ${input}`, row("ollama", input).to, expected);
}
eq("suite kiro tool_use", row("kiro", "tool_use").to, "tool_calls");
for (const [input, expected] of [
  ["end_turn", "stop"],
  ["max_tokens", "length"],
  ["tool_use", "tool_calls"],
  ["stop_sequence", "stop"],
  ["refusal", "content_filter"],
  ["unknown", "stop"],
]) {
  eq(`suite claude ${input}`, row("claude", input).to, expected);
}
eq("suite commandcode tool-calls", row("commandcode", "tool-calls").to, "tool_calls");
eq("suite commandcode unknown passthrough", row("commandcode", "xyz").to, "xyz");
eq("suite from tool_calls", row("claude", "tool_calls").from, "tool_use");
eq("suite from content_filter", row("claude", "content_filter").from, "refusal");
eq("suite from length", row("claude", "length").from, "max_tokens");

// --- enum literals: the crate must use schema-translator's constants ------
eq("literals openai", rust.literals.openai, {
  stop: OPENAI_FINISH.STOP,
  length: OPENAI_FINISH.LENGTH,
  tool_calls: OPENAI_FINISH.TOOL_CALLS,
  content_filter: OPENAI_FINISH.CONTENT_FILTER,
});
eq("literals claude", rust.literals.claude, {
  end_turn: CLAUDE_STOP.END_TURN,
  max_tokens: CLAUDE_STOP.MAX_TOKENS,
  tool_use: CLAUDE_STOP.TOOL_USE,
  refusal: CLAUDE_STOP.REFUSAL,
});
eq("literals gemini", rust.literals.gemini, {
  STOP: GEMINI_FINISH.STOP,
  MAX_TOKENS: GEMINI_FINISH.MAX_TOKENS,
  SAFETY: GEMINI_FINISH.SAFETY,
});

// --- documented passthrough behaviour ------------------------------------
eq("raw object survives the default branch", row("openai", "object").to, { a: 1 });
eq("raw number survives", row("openai", "five").to, 5);
eq("raw 0 is falsy → stop", row("openai", "zero").to, "stop");
eq("raw null is falsy → stop", row("openai", "null").to, "stop");
eq("fromOpenAIFinish passes 0 through untouched", row("openai", "zero").from, 0);
eq("fromOpenAIFinish passes an object through", row("openai", "object").from, { a: 1 });
eq("fromOpenAIFinish claude with null → end_turn", row("claude", "null").from, "end_turn");
eq("format is not case-folded", row("Claude", "refusal").to, "refusal");
eq("gemini stringifies before folding", row("gemini", "arraySafety").to, "content_filter");

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
