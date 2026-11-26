#!/usr/bin/env node
// Crosscheck for `utils-core`'s `combo_helpers` against the live
// `open-sse/services/combo.js`.
//
//   node tests/compat/combo-helpers-crosscheck.mjs
//
// `handleComboChat` and every other `combo.js` export drive responses, so only
// the two pure helpers are compared.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

// `combo.js` imports cleanly; `compact.js` re-exports one of the same helpers
// with an identical body, and the crosscheck asserts that equality so the two
// copies cannot drift apart unnoticed.
const comboPath = path.join(REPO, "open-sse/services/combo.js");
const compactPath = path.join(REPO, "open-sse/services/compact.js");

function bodyOf(source, name) {
  const start = source.indexOf(`export function ${name}(`);
  if (start < 0) throw new Error(`missing ${name}`);
  let depth = 0;
  let index = source.indexOf("{", start);
  const from = index;
  for (; index < source.length; index++) {
    if (source[index] === "{") depth++;
    else if (source[index] === "}") {
      depth--;
      if (depth === 0) break;
    }
  }
  return source
    .slice(from, index + 1)
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/\/\/[^\n]*/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

{
  const canonical = readFileSync(comboPath, "utf8");
  const duplicate = readFileSync(compactPath, "utf8");
  if (bodyOf(canonical, "getComboModelsFromData") !== bodyOf(duplicate, "getComboModelsFromData")) {
    throw new Error("getComboModelsFromData bodies differ between combo.js and compact.js");
  }
}

const combo = await import(comboPath);

const COMBO_CASES = [
  { model: "c", combos: null },
  { model: "c", combos: undefined },
  { model: "c", combos: [] },
  { model: "c", combos: {} },
  { model: "c", combos: { combos: [] } },
  { model: "c", combos: [{ name: "c", models: ["m1", "m2"] }] },
  { model: "c", combos: { combos: [{ name: "c", models: ["m3"] }] } },
  { model: "c", combos: [{ name: "c", models: [] }] },
  { model: "c", combos: [{ name: "c" }] },
  { model: "c", combos: [{ name: "other", models: ["m"] }] },
  { model: "a/b", combos: [{ name: "a/b", models: ["m"] }] },
  { model: "", combos: [{ name: "", models: ["m"] }] },
  { model: "C", combos: [{ name: "c", models: ["m"] }] },
  { model: "c", combos: [{ name: "c", models: ["m", 5, "n"] }] },
];

const ZERO_CASES = [
  null,
  undefined,
  5,
  "text",
  [],
  {},
  { choices: [] },
  { choices: [null] },
  { choices: [{ message: { content: "hi" }, finish_reason: "stop" }] },
  { choices: [{ message: { content: "   " }, finish_reason: "stop" }] },
  { choices: [{ message: { content: "" }, finish_reason: "in_progress" }] },
  { choices: [{ message: {}, finish_reason: null }] },
  { choices: [{ message: {}, finish_reason: "length" }] },
  { choices: [{ message: {}, finish_reason: "tool_calls" }] },
  { choices: [{ message: {}, finish_reason: "function_call" }] },
  { choices: [{ message: { content: [{ type: "text" }] }, finish_reason: null }] },
  { choices: [{ message: { content: "" }, finish_reason: "incomplete" }] },
  { choices: [{ message: { tool_calls: [] }, finish_reason: null }] },
  { choices: [{ message: { tool_calls: [{ id: "1" }] }, finish_reason: null }] },
  { choices: [{ message: { function_call: {} }, finish_reason: null }] },
  { choices: [{ message: { reasoning_content: "r" }, finish_reason: null }] },
  { choices: [{ message: { reasoning_content: "  " }, finish_reason: null }] },
  { choices: [{ delta: { content: "x" }, finish_reason: null }] },
  { content: [] },
  { content: [{ type: "text", text: "hello" }] },
  { content: [{ type: "text", text: " " }] },
  { content: [{ type: "tool_use", id: "t" }] },
  { content: [], stop_reason: "end_turn" },
  { content: [], stop_reason: "in_progress" },
  { content: [], stop_reason: "incomplete" },
  { content: [], stop_reason: "" },
  // Both shapes in one body: both branches run, no early return.
  { choices: [{ message: { content: "x" }, finish_reason: "stop" }], content: [] },
];

const cases = [
  ...COMBO_CASES.map((c) => ({ kind: "comboModels", ...c })),
  ...ZERO_CASES.map((data) => ({ kind: "zeroContent", data })),
];

const expected = cases.map((testCase) =>
  testCase.kind === "comboModels"
    ? { result: combo.getComboModelsFromData(testCase.model, testCase.combos) ?? null }
    : { result: combo.isZeroContentResponse(testCase.data) }
);

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_combo_helpers"],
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
    testCase.kind === "comboModels"
      ? `getComboModelsFromData ${JSON.stringify(testCase.model)} ${JSON.stringify(testCase.combos)}`
      : `isZeroContentResponse ${JSON.stringify(testCase.data)}`;
  eq(label, rust.results[index], expected[index]);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
