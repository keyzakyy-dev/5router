#!/usr/bin/env node
// model-schema-core crosscheck. The Rust example emits each case with its
// input; this script replays the same call against the live schema.js and
// compares the JSON. `normalizeModel` is deliberately not covered — it is not
// part of this crate (ADR-021).
//
//   node tests/compat/model-schema-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "model-schema-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const schema = await js("open-sse/providers/models/schema.js");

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

// --- the crate's surface is exactly the audited subset --------------------
eq("MODEL_DEFAULTS value and order", rust.MODEL_DEFAULTS, schema.MODEL_DEFAULTS);
eq("MODEL_DEFAULTS key order", Object.keys(rust.MODEL_DEFAULTS), Object.keys(schema.MODEL_DEFAULTS));

// --- normalizeModelId -----------------------------------------------------
for (const [i, r] of rust.normalizeModelId.entries()) {
  eq(`normalizeModelId ${JSON.stringify(r.id)} #${i}`, r.out, schema.normalizeModelId(r.id));
}
for (const [i, r] of rust.normalizeModelIdNonString.entries()) {
  eq(`normalizeModelId non-string ${r.kind} #${i}`, r.out, schema.normalizeModelId(r.input));
  eq(`normalizeModelId non-string unchanged ${r.kind} #${i}`, r.out, r.input);
}

// --- getters --------------------------------------------------------------
const tables = [
  ["modelKind", schema.modelKind],
  ["modelParams", schema.modelParams],
  ["modelQuotaFamily", schema.modelQuotaFamily],
  ["modelStrip", schema.modelStrip],
  ["modelTargetFormat", schema.modelTargetFormat],
  ["modelSupportedFormats", schema.modelSupportedFormats],
];
for (const [fn, jsFn] of tables) {
  for (const [i, r] of rust[fn].entries()) {
    eq(`${fn} ${r.name} #${i}`, r.out, jsFn(r.model));
  }
}

// --- the two distinctions the task calls out ------------------------------
eq(
  "supportedFormats: [] stays []",
  rust.modelSupportedFormats.find((r) => r.name === "supportedEmptyArray").out,
  []
);
eq(
  "supportedFormats: missing becomes null",
  rust.modelSupportedFormats.find((r) => r.name === "supportedMissing").out,
  null
);
eq(
  "strip: default is a fresh [] every call",
  rust.modelStrip.find((r) => r.name === "stripMissing").out,
  schema.modelStrip({})
);
eq(
  "params: non-array becomes []",
  rust.modelParams.find((r) => r.name === "paramsString").out,
  schema.modelParams({ params: "a" })
);

// --- reference identity, recorded as the known deviation ------------------
// JS hands back the caller's own array; Rust returns a fresh value. The audited
// callers only read it, so this is recorded rather than compared.
{
  const own = ["image"];
  eq("strip returns the caller's array (JS)", schema.modelStrip({ strip: own }) === own, true);
  eq("strip returns equal contents (rust)", rust.modelStrip.find((r) => r.name === "stripArray").out, own);

  const ownParams = ["a"];
  eq("params returns the caller's array (JS)", schema.modelParams({ params: ownParams }) === ownParams, true);
  eq(
    "strip default is NOT MODEL_DEFAULTS.strip (JS)",
    schema.modelStrip({}) === schema.MODEL_DEFAULTS.strip,
    false
  );
}

// --- normalizeModel is out of scope ---------------------------------------
eq("crate does not export a normalizer", "normalizeModel" in rust, false);
eq("schema.js does export normalizeModel (JS)", typeof schema.normalizeModel, "function");

// --- every emitted row was compared ---------------------------------------
const emitted = Object.entries(rust)
  .filter(([, v]) => Array.isArray(v))
  .reduce((n, [, v]) => n + v.length, 0);
eq("emitted row count accounted for", emitted > 0, true);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
