#!/usr/bin/env node
// `pattern_for_model` against the resolver's own ordered loop.
//
//   node tests/compat/pattern-selection-crosscheck.mjs
//
// The oracle is the loop copied from `getCapabilitiesForModel`
// (`capabilities.js:922-926`), re-run over the live `PATTERN_CAPABILITIES`. The
// resolver itself would also apply MODEL lookups, provider overrides and
// `refine`, so it cannot isolate this step.
//
// What the assertions are for:
//   * first match wins by **table index**, not by which input matched;
//   * `baseModel` is tried before `model` inside one iteration, but that never
//     changes the winner — it only decides whether an early pattern qualifies;
//   * a miss returns null (the resolver then takes the DEFAULT floor).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const caps = await js("open-sse/providers/capabilities.js");
const { matchPattern } = await js("open-sse/providers/pricing.js");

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

const rustRows = rust.patternSelection;

// The source loop, verbatim in shape.
function jsChoose(model) {
  const baseModel = model.includes("/") ? model.split("/").pop() : model;
  for (const { pattern, caps: row } of caps.PATTERN_CAPABILITIES) {
    if (matchPattern(pattern, baseModel) || matchPattern(pattern, model)) {
      return { pattern, row };
    }
  }
  return { pattern: null, row: null };
}

for (const probe of rustRows) {
  const want = jsChoose(probe.model);
  eq(`pattern ${JSON.stringify(probe.model)}`, probe.pattern, want.pattern);
  eq(
    `pattern ${JSON.stringify(probe.model)} caps`,
    probe.caps,
    want.row === null ? null : want.row
  );
}

// --- hit / miss, counted separately ---------------------------------------
{
  const hits = rustRows.filter((r) => r.pattern !== null).length;
  const misses = rustRows.length - hits;
  eq("hits", hits, rustRows.filter((r) => jsChoose(r.model).pattern !== null).length);
  eq("misses", misses, rustRows.filter((r) => jsChoose(r.model).pattern === null).length);
  eq("at least one miss", misses > 0, true);
}

// --- order beats input preference ----------------------------------------
{
  // Index 17 (`*claude*`) matches only the full model; index 19
  // (`*gemini-4-hydrogen*`) matches only the base model. The earlier index wins.
  const row = rustRows.find((r) => r.model === "claude-host/gemini-4-hydrogen");
  eq("earlier index wins over base-model match", row.pattern, "*claude*");
  eq(
    "and that is what the source loop does",
    jsChoose("claude-host/gemini-4-hydrogen").pattern,
    "*claude*"
  );

  // The mirror image: the base model's keyword is at an earlier index.
  const row2 = rustRows.find((r) => r.model === "gemini-4-host/claude-3-opus");
  eq("base-model keyword at earlier index wins", row2.pattern, "*claude*opus*");
}

// --- base-only and model-only --------------------------------------------
{
  const modelOnly = rustRows.find((r) => r.model === "claude-vendor/gpt-4o");
  eq("model-only match", modelOnly.pattern, "*claude*");
  const baseOnly = rustRows.find((r) => r.model === "vendor/gpt-4o");
  eq("base and model both match, same pattern", baseOnly.pattern, "*gpt-4o*");
}

// --- exhaustive: every real model id, prefixed and bare ------------------
{
  const ids = new Set();
  for (const [model] of Object.entries(caps.MODEL_CAPABILITIES)) ids.add(model);
  for (const models of Object.values(caps.PROVIDER_CAPABILITIES)) {
    for (const model of Object.keys(models)) ids.add(model);
  }
  const list = [...ids];
  const results = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "pattern"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      input: JSON.stringify(list),
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "ignore"],
    })
  );
  let mismatches = 0;
  for (let i = 0; i < list.length; i++) {
    const want = jsChoose(list[i]).pattern;
    if (results[i] !== want) {
      mismatches++;
      if (mismatches <= 5) console.log(`FAIL real id ${JSON.stringify(list[i])}: js ${want} rust ${results[i]}`);
    }
  }
  eq(`real ids (${list.length}) mismatches`, mismatches, 0);
}

// --- documented limits ---------------------------------------------------
{
  console.log(
    "ok   limits: JS accepts non-string models via String coercion; `&str` does not."
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
