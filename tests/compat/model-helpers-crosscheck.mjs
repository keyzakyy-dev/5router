#!/usr/bin/env node
// model-helpers-core crosscheck. The Rust example emits each case with its
// input; this script replays the same call against the live helpers.js and
// compares all three predicates. `withCodexReviewModels` and
// `opencodeFamilyFormats` are deliberately out of scope (ADR-022).
//
//   node tests/compat/model-helpers-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "model-helpers-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const h = await js("open-sse/providers/models/helpers.js");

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

// --- the constant ---------------------------------------------------------
eq("CODEX_REVIEW_SUFFIX", rust.CODEX_REVIEW_SUFFIX, h.CODEX_REVIEW_SUFFIX);

// --- every id through all three predicates --------------------------------
for (const [i, r] of rust.predicates.entries()) {
  eq(`isMuseSparkModel ${JSON.stringify(r.id)} #${i}`, r.muse, h.isMuseSparkModel(r.id));
  eq(`isDeepSeekModel ${JSON.stringify(r.id)} #${i}`, r.deepseek, h.isDeepSeekModel(r.id));
  eq(
    `isOpencodeFreeTierModel ${JSON.stringify(r.id)} #${i}`,
    r.free,
    h.isOpencodeFreeTierModel(r.id)
  );
}

// --- non-string and falsy inputs -----------------------------------------
for (const [i, r] of rust.nonString.entries()) {
  eq(`nonString ${r.kind} muse #${i}`, r.muse, h.isMuseSparkModel(r.input));
  eq(`nonString ${r.kind} deepseek #${i}`, r.deepseek, h.isDeepSeekModel(r.input));
  eq(`nonString ${r.kind} free #${i}`, r.free, h.isOpencodeFreeTierModel(r.input));
}
for (const v of [undefined, "", false, 0]) {
  eq(`falsy ${String(v)} muse`, h.isMuseSparkModel(v), false);
  eq(`falsy ${String(v)} deepseek`, h.isDeepSeekModel(v), false);
  eq(`falsy ${String(v)} free`, h.isOpencodeFreeTierModel(v), false);
}

// --- the claim the audit left open ---------------------------------------
// The audit report was self-contradictory about `"mimo-free\n"`. Measured
// against the source: `baseModelId` trims after the paren strip, so the newline
// is gone before `/-free$/i`, and the answer is **true**.
eq("mimo-free\\n (JS)", h.isOpencodeFreeTierModel("mimo-free\n"), true);
eq(
  "mimo-free\\n (rust)",
  rust.predicates.find((r) => r.id === "mimo-free\n").free,
  true
);
eq("mimo-free U+0085 (JS)", h.isOpencodeFreeTierModel("mimo-free\u0085"), false);
eq(
  "mimo-free U+0085 (rust)",
  rust.predicates.find((r) => r.id === "mimo-free\u0085").free,
  false
);

// --- case-folding bound: non-ASCII cannot match an ASCII pattern ----------
for (const [id, fn] of [
  ["MUSE-SPARK", h.isMuseSparkModel],
  ["mimo-FREE", h.isOpencodeFreeTierModel],
  ["DeepSeek-V4", h.isDeepSeekModel],
]) {
  eq(`case fold ${id}`, fn(id), true);
}
// A fullwidth/lookalike character must not fold onto ASCII.
eq("fullwidth muse is not muse", h.isMuseSparkModel("\u{ff4d}muse-spark"), false);
eq(
  "fullwidth muse (rust)",
  rust.predicates.find((r) => r.id === "\u{ff4d}muse-spark").muse,
  false
);

// --- scope guard ----------------------------------------------------------
eq("crate does not export withCodexReviewModels", "withCodexReviewModels" in rust, false);
eq("crate does not export opencodeFamilyFormats", "opencodeFamilyFormats" in rust, false);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
