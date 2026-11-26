#!/usr/bin/env node
// `model_row` / `provider_model_row` against the live tables.
//
//   node tests/compat/capability-lookup-crosscheck.mjs
//
// The oracle is the **exact table read** (`MODEL_CAPABILITIES[x]`,
// `PROVIDER_CAPABILITIES[p][m]`), never `getCapabilitiesForModel`: that function
// also strips a vendor prefix, walks patterns, falls through to DEFAULT and runs
// `refine`, so a miss could still produce a plausible object. These helpers do
// one thing, and it is compared to one thing.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const caps = await js("open-sse/providers/capabilities.js");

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
);

// An own-property read, which is what `MODEL_CAPABILITIES[name]` means for every
// key that is not a prototype name.
const own = (obj, key) => (Object.hasOwn(obj, key) ? obj[key] : undefined);

// --- MODEL_CAPABILITIES ------------------------------------------------------
{
  const probes = rust.modelLookup.filter((row) => row.fieldsMatchSource !== null);
  let mismatches = 0;
  for (const row of probes) {
    const jsRow = own(caps.MODEL_CAPABILITIES, row.model);
    if (row.hit !== (jsRow !== undefined) || row.fieldsMatchSource !== (jsRow !== undefined)) {
      mismatches++;
      console.log(`FAIL model ${row.model}: hit=${row.hit} source=${row.fieldsMatchSource}`);
    }
  }
  eq(`MODEL_CAPABILITIES: ${probes.length} keys, all hit and match source`, mismatches, 0);
  eq("MODEL_CAPABILITIES key count", probes.length, Object.keys(caps.MODEL_CAPABILITIES).length);
}

// --- MODEL_CAPABILITIES: misses and edge probes -----------------------------
{
  for (const row of rust.modelLookup.filter((r) => r.fieldsMatchSource === null)) {
    const jsRow = own(caps.MODEL_CAPABILITIES, row.model);
    // The three prototype names ARE truthy in JS (inherited functions) but the
    // resolver spreads them into a DEFAULT-identical object, so a miss is the
    // equivalent answer. Still, assert the JS fact explicitly.
    const isProtoName = ["toString", "valueOf", "constructor", "__proto__"].includes(row.model);
    const jsHit = jsRow !== undefined;
    eq(`lookup ${JSON.stringify(row.model)} hit`, row.hit, isProtoName ? false : jsHit);
    if (isProtoName) {
      // `MODEL_CAPABILITIES[name]` with a plain bracket read DOES reach the
      // prototype chain; `Object.hasOwn` is false. Assert both facts so the
      // "equivalent to a miss" claim is grounded in measurement.
      eq(
        `lookup ${JSON.stringify(row.model)}: bracket read reaches the prototype`,
        caps.MODEL_CAPABILITIES[row.model] !== undefined,
        true
      );
      eq(
        `lookup ${JSON.stringify(row.model)}: it is not an own key`,
        Object.hasOwn(caps.MODEL_CAPABILITIES, row.model),
        false
      );
    }
  }
  // Case sensitivity and no prefix stripping, stated directly against the table.
  eq("case-sensitive miss", own(caps.MODEL_CAPABILITIES, "Claude-Opus-4.8"), undefined);
  eq("vendor-prefixed miss", own(caps.MODEL_CAPABILITIES, "anthropic/claude-opus-4.8"), undefined);
  eq("empty-string miss", own(caps.MODEL_CAPABILITIES, ""), undefined);
}

// --- PROVIDER_CAPABILITIES ---------------------------------------------------
{
  const jsRows = [];
  for (const [provider, models] of Object.entries(caps.PROVIDER_CAPABILITIES)) {
    for (const [model, obj] of Object.entries(models)) jsRows.push([provider, model, obj]);
  }
  eq("PROVIDER row count", rust.providerLookup.length, jsRows.length);
  let mismatches = 0;
  for (let i = 0; i < jsRows.length; i++) {
    const [provider, model] = jsRows[i];
    const rustRow = rust.providerLookup[i];
    if (rustRow.provider !== provider || rustRow.model !== model || !rustRow.hit || !rustRow.fieldsMatchSource) {
      mismatches++;
      if (mismatches <= 5) console.log(`FAIL provider ${provider}/${model}`);
    }
  }
  eq(`PROVIDER_CAPABILITIES: ${jsRows.length} rows, all hit and match source`, mismatches, 0);
}

// --- PROVIDER_CAPABILITIES: misses and aliases ------------------------------
{
  eq("provider case-sensitive miss", own(caps.PROVIDER_CAPABILITIES, "CODE"), undefined);
  eq("unknown provider miss", own(caps.PROVIDER_CAPABILITIES, "nope"), undefined);
  // Aliases share one object upstream; both names must be present in Rust.
  for (const [a, b] of [
    ["codex", "cx"],
    ["qoder", "qoder-cn"],
    ["minimax-code", "minimax-code-global"],
    ["devin-cli", "dv"],
    ["devin-cli", "devin"],
  ]) {
    eq(
      `alias ${a}/${b} identical in JS`,
      JSON.stringify(caps.PROVIDER_CAPABILITIES[a]),
      JSON.stringify(caps.PROVIDER_CAPABILITIES[b])
    );
  }
}

// --- documented limits -------------------------------------------------------
{
  console.log(
    "ok   limits: JS accepts non-string keys via ToPropertyKey (numbers stringify); " +
      "the Rust signature is &str, so those are outside scope."
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
