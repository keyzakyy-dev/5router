#!/usr/bin/env node
// `matchPattern`, `isGemini4Model`, `capabilitiesFromServiceKind` against the
// live modules.
//
//   node tests/compat/patterns-crosscheck.mjs
//
// `matchPattern` is a hand-written matcher standing in for a JS `RegExp`. That is
// only acceptable if it agrees with the **regex**, not with a guess about what
// the regex does — so besides the probe set this script runs every one of the 114
// real capability patterns against a model corpus and compares to the live
// `matchPattern`, plus a cross-pair case-folding sweep over a character set
// chosen to include the ones ECMAScript folds oddly (`ſ`, `ß`, `Σ`/`ς`, `İ`).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const { matchPattern } = await js("open-sse/providers/pricing.js");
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
    maxBuffer: 32 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
).patterns;

// --- probe set --------------------------------------------------------------
for (const row of rust.matchPattern) {
  eq(
    `matchPattern ${JSON.stringify(row.pattern)} / ${JSON.stringify(row.model)}`,
    row.match,
    matchPattern(row.pattern, row.model)
  );
}

// --- bulk: every real pattern x corpus, compared against JS -----------------
// The pattern list is passed to Rust through argv so the table is never
// duplicated in Rust source — the live JS module stays the only source.
{
  const models = [
    "claude-opus-5-5",
    "claude-sonnet-4.6",
    "claude-opus-4-8",
    "anthropic/claude-opus-4.7",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-6",
    "openai/gpt-5.6-sol",
    "gemini-4-hydrogen",
    "Gemini-4-Neon",
    "gemini-4",
    "gemini-40",
    "MiniMax-M3",
    "minimax-m2.5",
    "mimo-v2.6-flash-free",
    "deepseek-v4.1-flash-free",
    "zai-org/glm-5.3",
    "GLM-5.2",
    "qwen3-vl-plus",
    "no-such-model-xyz",
    "",
  ];
  const pairs = [];
  for (const { pattern } of caps.PATTERN_CAPABILITIES) {
    for (const model of models) pairs.push([pattern, model]);
  }
  const bulk = JSON.parse(
    execFileSync(
      "cargo",
      ["run", "-q", "-p", "config-core", "--example", "patterns"],
      {
        cwd: path.join(REPO, "rust"),
        encoding: "utf8",
        input: JSON.stringify(pairs),
        maxBuffer: 64 * 1024 * 1024,
        stdio: ["pipe", "pipe", "ignore"],
      }
    )
  );
  let mismatches = 0;
  for (let i = 0; i < pairs.length; i++) {
    const [pattern, model] = pairs[i];
    const want = matchPattern(pattern, model);
    if (bulk[i] !== want) {
      mismatches++;
      if (mismatches <= 10) {
        console.log(`FAIL bulk ${JSON.stringify(pattern)} / ${JSON.stringify(model)}: js ${want} rust ${bulk[i]}`);
      }
    }
  }
  eq(`bulk: ${pairs.length} real pairs, mismatches`, mismatches, 0);
}

// --- case-folding sweep -----------------------------------------------------
{
  // Characters ECMAScript's non-`u` `Canonicalize` treats specially, plus the
  // plain ASCII/Arabic-range ones that must still fold normally.
  const chars = ["ſ", "s", "S", "Σ", "σ", "ς", "ß", "İ", "i", "I", "Å", "å", "ǅ", "ǆ", "ﬃ", "K", "k", "Ä", "ä", "é", "É"];
  const pairs = [];
  for (const a of chars) for (const b of chars) pairs.push([a, b]);
  const results = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "patterns"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      input: JSON.stringify(pairs),
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "ignore"],
    })
  );
  let mismatches = 0;
  for (let i = 0; i < pairs.length; i++) {
    const [a, b] = pairs[i];
    if (results[i] !== matchPattern(a, b)) {
      mismatches++;
      if (mismatches <= 10) console.log(`FAIL fold ${JSON.stringify(a)} / ${JSON.stringify(b)}`);
    }
  }
  eq(`fold sweep: ${pairs.length} pairs, mismatches`, mismatches, 0);
}

// --- isGemini4Model ---------------------------------------------------------
for (const row of rust.gemini4) {
  eq(
    `isGemini4Model ${JSON.stringify(row.model)}`,
    row.isGemini4,
    caps.isGemini4Model(row.model)
  );
}
{
  // Boundaries restated: these must not become false positives.
  for (const m of ["gemini-40", "gemini-4x", "gemini-4_"]) {
    eq(`gemini-4 boundary ${m}`, caps.isGemini4Model(m), false);
  }
  eq("non-string model", caps.isGemini4Model(5), false);
}

// --- capabilitiesFromServiceKind -------------------------------------------
const DEVIATING = new Set(["toString", "constructor", "valueOf", "hasOwnProperty", "__proto__"]);
for (const row of rust.serviceKinds) {
  const jsValue = caps.capabilitiesFromServiceKind(row.kind);
  if (DEVIATING.has(row.kind)) {
    // Recorded deviation: JS returns an inherited function or `{}`, Rust `null`.
    eq(`serviceKind ${row.kind}: Rust is null`, row.delta, null);
    eq(`serviceKind ${row.kind}: JS is not null`, jsValue === null, false);
    continue;
  }
  eq(
    `serviceKind ${row.kind}`,
    row.delta,
    jsValue === null ? null : Object.entries(jsValue)
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
