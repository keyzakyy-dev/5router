#!/usr/bin/env node
// The generated capability tables against the live `capabilities.js`.
//
//   node tests/compat/capabilities-tables-crosscheck.mjs
//
// Scope is the **data**, not `getCapabilitiesForModel`: no resolver, no `refine`,
// no catalog (ADR-033). This proves the generated Rust rows carry the same keys,
// values and order as the source tables — including the three extras, the two
// `null`s, the one `{min,max}` range, and the four provider aliases.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const caps = await js("open-sse/providers/capabilities.js");
caps.setCatalogSource(null);

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
).capabilityTables;

// --- DEFAULT_CAPABILITIES ---------------------------------------------------
eq("DEFAULT_CAPABILITIES", rust.default, caps.DEFAULT_CAPABILITIES);
eq(
  "DEFAULT_CAPABILITIES key order",
  Object.keys(rust.default),
  Object.keys(caps.DEFAULT_CAPABILITIES)
);

// --- MODEL_CAPABILITIES -----------------------------------------------------
{
  const jsEntries = Object.entries(caps.MODEL_CAPABILITIES);
  eq("MODEL entry count", rust.model.length, jsEntries.length);
  eq(
    "MODEL names in source order",
    rust.model.map(([n]) => n),
    jsEntries.map(([n]) => n)
  );
  // Every row compared as JSON text, which carries key order.
  let rowMismatch = 0;
  for (let i = 0; i < jsEntries.length; i++) {
    const [name, obj] = jsEntries[i];
    const [, row] = rust.model[i];
    if (JSON.stringify(row) !== JSON.stringify(obj)) {
      rowMismatch++;
      if (rowMismatch <= 5) {
        console.log(`FAIL MODEL row ${name}\n  js  : ${JSON.stringify(obj)}\n  rust: ${JSON.stringify(row)}`);
      }
    }
  }
  eq(`MODEL rows byte-identical JSON (${jsEntries.length})`, rowMismatch, 0);
}

// --- PROVIDER_CAPABILITIES --------------------------------------------------
{
  const jsRows = [];
  for (const [provider, models] of Object.entries(caps.PROVIDER_CAPABILITIES)) {
    for (const [model, obj] of Object.entries(models)) jsRows.push([provider, model, obj]);
  }
  eq("PROVIDER row count", rust.provider.length, jsRows.length);
  eq(
    "PROVIDER (provider, model) in source order",
    rust.provider.map(([p, m]) => [p, m]),
    jsRows.map(([p, m]) => [p, m])
  );
  let rowMismatch = 0;
  for (let i = 0; i < jsRows.length; i++) {
    if (JSON.stringify(rust.provider[i][2]) !== JSON.stringify(jsRows[i][2])) {
      rowMismatch++;
      if (rowMismatch <= 5) {
        console.log(`FAIL PROVIDER row ${jsRows[i][0]}/${jsRows[i][1]}`);
      }
    }
  }
  eq(`PROVIDER rows byte-identical JSON (${jsRows.length})`, rowMismatch, 0);

  // The four alias groups: written per name, so both names must be present and
  // carry identical data.
  const byProvider = new Map();
  for (const [p, m, row] of rust.provider) {
    if (!byProvider.has(p)) byProvider.set(p, []);
    byProvider.get(p).push([m, row]);
  }
  for (const [a, b] of [
    ["codex", "cx"],
    ["qoder", "qoder-cn"],
    ["minimax-code", "minimax-code-global"],
    ["devin-cli", "devin"],
    ["devin-cli", "dv"],
  ]) {
    eq(`alias ${a} == ${b}`, byProvider.get(a), byProvider.get(b));
  }
  eq("distinct provider names", byProvider.size, Object.keys(caps.PROVIDER_CAPABILITIES).length);
}

// --- PATTERN_CAPABILITIES ---------------------------------------------------
{
  const jsEntries = caps.PATTERN_CAPABILITIES;
  eq("PATTERN entry count", rust.pattern.length, jsEntries.length);
  // Order is the contract: the resolver takes the first match.
  eq(
    "PATTERN order preserved",
    rust.pattern.map(([p]) => p),
    jsEntries.map((e) => e.pattern)
  );
  let rowMismatch = 0;
  for (let i = 0; i < jsEntries.length; i++) {
    if (JSON.stringify(rust.pattern[i][1]) !== JSON.stringify(jsEntries[i].caps)) {
      rowMismatch++;
      if (rowMismatch <= 5) console.log(`FAIL PATTERN row ${jsEntries[i].pattern}`);
    }
  }
  eq(`PATTERN rows byte-identical JSON (${jsEntries.length})`, rowMismatch, 0);
}

// --- the specific shapes the port had to preserve ---------------------------
{
  const findModel = (name) => rust.model.find(([n]) => n === name)?.[1];
  // Measured: `claude-opus-5.5` carries only `forcedToolChoice`;
  // `claude-sonnet-5.5` is the one with both extras.
  const withOffType = findModel("claude-sonnet-5.5");
  eq("extras present: thinkingOffType", withOffType.thinkingOffType, "between_tools");
  eq("extras present: forcedToolChoice false kept", withOffType.forcedToolChoice, false);
  eq(
    "extras order: thinkingOffType before forcedToolChoice",
    Object.keys(withOffType).slice(-2),
    ["thinkingOffType", "forcedToolChoice"]
  );
  eq(
    "no forcedToolChoice where absent",
    "forcedToolChoice" in rust.default,
    false
  );

  const hydrogen = rust.pattern.find(([p]) => p === "*gemini-4-hydrogen*")?.[1];
  eq("longDecode true kept", hydrogen.longDecode, true);
  eq(
    "longDecode is the last key",
    Object.keys(hydrogen).pop(),
    "longDecode"
  );

  const gemini = rust.pattern.find(([p]) => p === "*gemini-2.5*")?.[1];
  eq("thinkingRange {min,max} preserved", gemini.thinkingRange, { min: 0, max: 24576 });

  // `null` must be a value, not a missing key.
  eq("thinkingFormat null present", "thinkingFormat" in rust.default, true);
  eq("thinkingFormat is null", rust.default.thinkingFormat, null);
  eq("thinkingRange null present", "thinkingRange" in rust.default, true);

  let nullCount = 0;
  for (const [, row] of rust.model) for (const v of Object.values(row)) if (v === null) nullCount++;
  for (const [, , row] of rust.provider) for (const v of Object.values(row)) if (v === null) nullCount++;
  for (const [, row] of rust.pattern) for (const v of Object.values(row)) if (v === null) nullCount++;
  eq("total null values in the three sampled tables", nullCount, 0);
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
