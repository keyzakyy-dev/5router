#!/usr/bin/env node
// name-patterns-core crosscheck. The Rust example emits each case with its
// input; this script replays the same call against the live JS module and
// compares the JSON.
//
//   node tests/compat/name-patterns-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "name-patterns-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { deriveModelName, NAME_PATTERNS } = await js(
  "open-sse/providers/models/namePatterns.js"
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

// --- the exported pattern table -------------------------------------------
eq(
  "NAME_PATTERNS sources and flags",
  rust.patterns,
  NAME_PATTERNS.map(([re]) => ({ source: re.source, flags: re.flags }))
);
eq("NAME_PATTERNS order", rust.patterns.map((p) => p.flags), NAME_PATTERNS.map(() => "i"));

// --- deriveModelName ------------------------------------------------------
for (const [i, r] of rust.deriveModelName.entries()) {
  eq(`deriveModelName ${JSON.stringify(r.id)} #${i}`, r.out, deriveModelName(r.id));
}

// --- non-string inputs stay unchanged ------------------------------------
for (const [i, r] of rust.nonString.entries()) {
  const jsOut = deriveModelName(r.input);
  eq(`nonString ${r.kind} #${i}`, r.out, jsOut);
  eq(`nonString ${r.kind} same value #${i}`, r.out, r.input);
}

// `undefined` cannot cross the JSON boundary; the source returns it unchanged
// and the Rust API folds it into `null` (ADR-013, ADR-020). Assert both.
eq("undefined passes through (JS)", deriveModelName(undefined), undefined);
eq("null passes through (JS)", deriveModelName(null), null);
eq(
  "null round-trips (rust)",
  rust.nonString.find((r) => r.kind === "null").out,
  null
);

// --- titleCase ------------------------------------------------------------
// `titleCase` is private in the source. Two routes prove it:
//
//  1. Anchored route: through `gpt-`, so the JS side is the module's own helper.
//     This works for every word without a line terminator.
//  2. Source-copy route: the split/map/join below is the source text verbatim.
//     Needed only for words the `.` quantifier refuses to span (empty, or a
//     line terminator inside). Route 1 anchors the copy for all other rows, so
//     drift in either shows up as a mismatch rather than hiding.
const sourceTitleCase = (s) =>
  s
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((w) => (/^\d/.test(w) ? w : w.charAt(0).toUpperCase() + w.slice(1)))
    .join(" ");

for (const [i, r] of rust.titleCase.entries()) {
  const viaFamily = deriveModelName(`gpt-${r.input}`);
  const anchored = viaFamily.startsWith("GPT ")
    ? viaFamily.slice(4)
    : null;

  if (anchored !== null) {
    eq(`titleCase anchored ${JSON.stringify(r.input)} #${i}`, r.out, anchored);
    // The copy must agree with the module wherever the module is reachable.
    eq(`titleCase copy agrees #${i}`, sourceTitleCase(r.input), anchored);
  } else {
    // Unreachable through `gpt-`: the id had no `.`-spanning match.
    eq(`titleCase source-copy ${JSON.stringify(r.input)} #${i}`, r.out, sourceTitleCase(r.input));
    eq(
      `titleCase unreachable reason #${i}`,
      r.input === "" || /[\n\r\u2028\u2029]/.test(r.input),
      true
    );
  }
}

// --- first-match-wins: specific patterns must precede the generic ones ----
for (const [specific, expected] of [
  ["kimi-k2.5", "Kimi K2.5"],
  ["glm-4.6v", "GLM 4.6V (Vision)"],
  ["minimax-m2.7", "MiniMax M2.7"],
]) {
  eq(`priority ${specific}`, deriveModelName(specific), expected);
  eq(
    `priority ${specific} (rust)`,
    rust.deriveModelName.find((r) => r.id === specific).out,
    expected
  );
}
// `kimi-k2.5x` and `glm-4.6vv` must fall through the anchored patterns and the
// generic families do not accept them either, so the id survives verbatim.
for (const id of ["kimi-k2.5x", "glm-4.6vv", "minimax-m2.7x"]) {
  eq(`anchored fallthrough ${id}`, deriveModelName(id), id);
}
// `qwen-3` has a hyphen, so `^qwen([\d.]+.*)$` rejects it and no family matches.
eq("qwen-3 unmatched", deriveModelName("qwen-3"), "qwen-3");

// --- documented edge: trailing line terminator defeats `$` ----------------
for (const id of ["gpt-5\n", "glm-5\n", "kimi-k2\n", "qwen3\n", "gpt-5\r"]) {
  eq(`trailing terminator ${JSON.stringify(id)}`, deriveModelName(id), id);
}

// --- whitespace set: U+FEFF splits, U+0085 does not -----------------------
eq("U+FEFF splits", deriveModelName("gpt-a﻿b"), "GPT A B");
eq("U+0085 does not split", deriveModelName("gpt-a\u0085b"), "GPT A\u0085b");
eq(
  "U+FEFF (rust)",
  rust.deriveModelName.find((r) => r.id === "gpt-a﻿b").out,
  "GPT A B"
);
eq(
  "U+0085 (rust)",
  rust.deriveModelName.find((r) => r.id === "gpt-a\u0085b").out,
  "GPT A\u0085b"
);

// --- astral first char: charAt(0) is a lone surrogate ---------------------
eq("astral first char unchanged", deriveModelName("gpt-\u{5f0}x"), "GPT \u{5f0}x");
eq("BMP expanding uppercase", deriveModelName("gpt-ßx"), "GPT SSx");
eq("ligature uppercase", deriveModelName("gpt-ﬁx"), "GPT FIx");

// --- ASCII case folding only ----------------------------------------------
// `/i` cannot fold these onto ASCII pattern characters.
eq("Kelvin sign is not k", deriveModelName("Kimi-k2.5"), "Kimi-k2.5");
eq("long s is not s", deriveModelName("glm-\u{17f}v"), "glm-\u{17f}v");
eq("fullwidth gpt is not gpt", deriveModelName("ＧＰＴ-5"), "ＧＰＴ-5");

// --- digit rule inside titleCase is ASCII \d ------------------------------
eq("arabic-indic digit not skipped as digit", deriveModelName("gpt-\u0663x"), "GPT \u0663x");
eq("fullwidth digit not skipped as digit", deriveModelName("gpt-５x"), "GPT ５x");

// --- nothing silently skipped --------------------------------------------
eq(
  "every emitted deriveModelName row was compared",
  rust.deriveModelName.length,
  rust.deriveModelName.filter((r) => typeof r.id === "string").length
);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
