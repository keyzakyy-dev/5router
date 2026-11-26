#!/usr/bin/env node
// `open-sse/translator/concerns/reasoning.js` crosscheck: the three exports plus
// the borrowed `extractTextContent`, against the live module.
//
//   node tests/compat/reasoning-crosscheck.mjs
//
// `liftReasoningAliases` is compared on **reference identity**, not on JSON:
// `open-sse/utils/stream.js:236` decides whether to mark a chunk as modified with
// `lifted !== choice.delta`. A Rust port that always returned a fresh object would
// compare equal as JSON and still change the emitted event stream, so the JS side
// re-derives that identity for every case and asserts Rust's `changed` agrees.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const reasoning = await js("open-sse/translator/concerns/reasoning.js");
const gemini = await js("open-sse/translator/formats/gemini.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "schema-translator", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- reasoningDelta ---------------------------------------------------------
// Compared as JSON text so key order is part of the assertion.
for (const row of rust.reasoningDelta) {
  const jsOut =
    row.withRole === true
      ? reasoning.reasoningDelta(row.text, true)
      : row.withRole === false
        ? reasoning.reasoningDelta(row.text, false)
        : reasoning.reasoningDelta(row.text); // absent
  eq(`reasoningDelta ${row.name}`, row.json, JSON.stringify(jsOut));
}
{
  // The default-parameter case the requirement calls out explicitly: an
  // explicit `undefined` is the same call as omitting the argument.
  eq(
    "reasoningDelta withRole=undefined == absent",
    JSON.stringify(reasoning.reasoningDelta("x")),
    JSON.stringify(reasoning.reasoningDelta("x", undefined))
  );
  eq(
    "reasoningDelta withRole=undefined has no role key",
    "role" in reasoning.reasoningDelta("x", undefined),
    false
  );
}

// --- extractReasoningText ---------------------------------------------------
for (const row of rust.extractReasoningText) {
  eq(`extractReasoningText ${row.name}`, row.text, reasoning.extractReasoningText(row.delta));
}

// --- liftReasoningAliases: identity, not JSON -------------------------------
for (const row of rust.liftReasoningAliases) {
  // Build a fresh copy so a returned-equal-but-new object is still detectable.
  const input = structuredClone(row.delta);
  const out = reasoning.liftReasoningAliases(input);
  const jsChanged = out !== input;
  eq(`liftReasoningAliases ${row.name} changed`, row.changed, jsChanged);
  if (jsChanged) {
    // Key order matters here: `{...delta, reasoning_content}` puts the new key last.
    eq(`liftReasoningAliases ${row.name} json`, row.json, JSON.stringify(out));
  } else {
    eq(`liftReasoningAliases ${row.name} json`, row.json, null);
  }
}
{
  // The three unchanged paths, spelled out, each asserted by reference.
  for (const [name, delta] of [
    ["null", null],
    ["undefined", undefined],
    ["string", "s"],
    ["number", 5],
    ["array", [1]],
    ["already has reasoning_content", { reasoning_content: "abc" }],
    ["no reasoning at all", { content: "hi" }],
  ]) {
    eq(
      `lift identity: ${name} returns its own argument`,
      reasoning.liftReasoningAliases(delta) === delta,
      true
    );
  }
  // And the one path that must produce a new object.
  const changed = { reasoning: "y" };
  const lifted = reasoning.liftReasoningAliases(changed);
  eq("lift identity: new object when text extracted", lifted !== changed, true);
  eq("lift identity: original untouched", changed.reasoning_content, undefined);
}

// --- extractTextContent (borrowed from formats/gemini.js) -------------------
for (const row of rust.extractTextContent) {
  eq(`extractTextContent ${row.name}`, row.text, gemini.extractTextContent(row.content, row.separator));
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
