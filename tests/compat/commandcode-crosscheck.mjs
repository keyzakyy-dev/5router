#!/usr/bin/env node
// `isCommandCodeTextOnly` against the live module.
//
//   node tests/compat/commandcode-crosscheck.mjs
//
// The helper is private to capabilities.js, so the oracle is
// `getCapabilitiesForModel("commandcode", m).vision` with the catalog off — the
// fallback branch sets `vision: !isCommandCodeTextOnly(model)`.
//
// **One case cannot be isolated this way:** `PROVIDER_CAPABILITIES.commandcode`
// has exactly one entry, `claude-haiku-5-5`, with `vision: true`. That row is
// returned before the fallback runs, so its `vision` comes from the table, not
// from the helper. It is asserted as a *boundary* below (table wins, helper not
// reached) rather than compared to the helper's own answer.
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
);

// The helper answers "text only" = vision false on the fallback path.
// The one table entry is excluded from the parity loop.
const TABLE_ENTRY = "claude-haiku-5-5";

let compared = 0;
for (const row of rust.commandcode) {
  if (row.model === null) {
    // `None` is the source's `model || ""`, which is `""` and matches nothing.
    eq("null model is not text-only", row.textOnly, false);
    continue;
  }
  if (row.model === TABLE_ENTRY) continue;
  // `""` is falsy, so the resolver returns DEFAULT before the commandcode branch
  // ever runs. Its `vision: false` is the DEFAULT floor, not the helper.
  if (row.model === "") {
    eq("empty model is not text-only (helper)", row.textOnly, false);
    continue;
  }
  compared++;
  const vision = caps.getCapabilitiesForModel("commandcode", row.model).vision;
  eq(`commandcode ${JSON.stringify(row.model)}`, row.textOnly, vision === false);
}

// --- the table entry: prove the oracle cannot reach the helper -------------
{
  const r = caps.getCapabilitiesForModel("commandcode", TABLE_ENTRY);
  eq(`${TABLE_ENTRY} comes from the table, not the helper`, r.vision, true);
  // The helper itself would also say "not text-only" for this id, so the two
  // agree by coincidence here — which is exactly why it is not used as parity.
  eq(
    `${TABLE_ENTRY} helper answer agrees but is not reachable`,
    rust.commandcode.find((row) => row.model === TABLE_ENTRY).textOnly,
    false
  );
}

// --- the audited negatives, restated --------------------------------------
{
  for (const [model, want] of [
    ["hy3x", false],
    ["xhy3", false],
    ["x/hy3", true],
    ["glm-5.3", true],
    ["zai-org/glm-5.3", true],
    ["minimax/minimax-m2.7-free", true],
    ["glm-5.3x", false],
    ["qwen3-vl-plus", false],
  ]) {
    eq(
      `negative ${JSON.stringify(model)}`,
      caps.getCapabilitiesForModel("commandcode", model).vision === false,
      want
    );
  }
}

// --- suffix boundary is on `/`, never a bare substring --------------------
{
  for (const model of ["hy3", "tencent/hy3", "a/tencent/hy3", "hy3ab", "abhy3", "hy3/hy3"]) {
    const viaOracle = caps.getCapabilitiesForModel("commandcode", model).vision === false;
    const viaRust = rust.commandcode.find((r) => r.model === model)?.textOnly;
    if (viaRust === undefined) continue;
    eq(`boundary ${JSON.stringify(model)}`, viaRust, viaOracle);
  }
}

// --- documented limit: non-string JS inputs are outside the Rust API ------
{
  // `0` and `false` are falsy, so the resolver returns DEFAULT before the
  // commandcode branch — their result says nothing about the helper.
  eq("JS 0 short-circuits to DEFAULT", caps.getCapabilitiesForModel("commandcode", 0).vision, false);
  // `[]` is truthy, so the branch DOES run and `String([])` is `""`: the helper
  // is reached and answers "not text only". That agrees with `Some("")`.
  eq("JS [] reaches the helper with an empty key", caps.getCapabilitiesForModel("commandcode", []).vision, true);
  // `{}` throws on `.includes`. All of these are outside `Option<&str>`.
  console.log("ok   non-string JS inputs are outside the Rust API");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
console.log(`helper comparisons: ${compared}`);
process.exit(fail === 0 ? 0 : 1);
