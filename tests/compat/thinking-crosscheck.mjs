#!/usr/bin/env node
// `open-sse/translator/concerns/thinking.js` crosscheck: six exports against the
// live module.
//
//   node tests/compat/thinking-crosscheck.mjs
//
// Prototype-name inputs (`"constructor"`, `"__proto__"`, …) are the one recorded
// divergence: JS walks `LEVEL_TO_BUDGET`'s prototype chain and returns a function
// or `{}`, Rust returns `None`. Those rows assert the results DIFFER — they are
// not compared as if they agreed (ADR-030).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const thinking = await js("open-sse/translator/concerns/thinking.js");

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

// --- constants -------------------------------------------------------------
eq("EFFORT_LEVELS", rust.effortLevels, thinking.EFFORT_LEVELS);
eq(
  "LEVEL_TO_BUDGET entries and order",
  rust.levelToBudget,
  Object.entries(thinking.LEVEL_TO_BUDGET)
);

// --- the four functions over every probe -----------------------------------
// Rust `undefined`/`null` both serialise as `null` here; JS distinguishes them
// (`effortToBudget` -> undefined, `budgetToLevel` -> null). Normalise the JS
// side for the comparison and keep the distinction in its own assertions below.
// Prototype names are the recorded deviation; they are asserted at the bottom
// instead, so this loop stays a like-for-like comparison.
const DEVIATING = new Set(["constructor", "__proto__"]);
for (const row of rust.thinking) {
  const inp = row.input;
  if (!DEVIATING.has(inp)) {
    eq(
      `effortToBudget ${JSON.stringify(inp)}`,
      row.effortToBudget,
      thinking.effortToBudget(inp) ?? null
    );
  }
  eq(
    `effortToThinkingLevel ${JSON.stringify(inp)}`,
    row.effortToThinkingLevel,
    thinking.effortToThinkingLevel(inp)
  );
  eq(
    `budgetToLevel ${JSON.stringify(inp)}`,
    row.budgetToLevel,
    thinking.budgetToLevel(inp) ?? null
  );
  eq(
    `budgetToEffort ${JSON.stringify(inp)}`,
    row.budgetToEffort,
    thinking.budgetToEffort(inp) ?? null
  );
}

// --- the assertions the requirement names explicitly -----------------------
{
  // The module's JS `null`/`undefined` split, which Rust folds into `None`.
  eq("effortToBudget(null) is undefined in JS", thinking.effortToBudget(null), undefined);
  eq("budgetToLevel(null) is null in JS", thinking.budgetToLevel(null), null);

  // No trim in effortToBudget; trim in effortToThinkingLevel.
  eq('effortToBudget(" high ") misses', thinking.effortToBudget(" high "), undefined);
  eq('effortToThinkingLevel(" high ") trims', thinking.effortToThinkingLevel(" high "), "high");

  // The 80384 midpoint is reachable and exclusive.
  eq("budgetToLevel(80384)", thinking.budgetToLevel(80384), "xhigh");
  eq("budgetToLevel(80385)", thinking.budgetToLevel(80385), "max");

  // The two tables really are different.
  eq("budgetToEffort(80385) differs from budgetToLevel", thinking.budgetToEffort(80385), "high");

  // budgetToEffort coerces through `<=` only, so a non-numeric object lands high.
  eq("budgetToEffort({}) falls through to high", thinking.budgetToEffort({}), "high");
  eq("budgetToLevel({}) is null (Number is NaN)", thinking.budgetToLevel({}), null);

  // Throughput of the coercion helpers themselves.
  eq('budgetToLevel("8192")', thinking.budgetToLevel("8192"), "medium");
  eq("budgetToLevel([9000])", thinking.budgetToLevel([9000]), "medium");
  eq('budgetToLevel("Infinity")', thinking.budgetToLevel("Infinity"), "max");
}

// --- prototype-name deviation: asserted as a DIFFERENCE --------------------
// Only `constructor` and `__proto__` are genuine deviations. `toString`,
// `valueOf` and `hasOwnProperty` are inherited but resolve to `undefined` on
// this literal, so they already agree with Rust's `None` — asserted separately
// below so the boundary of the deviation is pinned, not implied.
for (const row of rust.thinkingPrototypeDeviation) {
  const jsValue = thinking.effortToBudget(row.name);
  eq(`prototype ${row.name}: Rust returns None`, row.rust, null);
  eq(
    `prototype ${row.name}: JS does not return undefined (deviation is real)`,
    jsValue === undefined,
    false
  );
  eq(
    `prototype ${row.name}: JS value is not a number`,
    typeof jsValue === "number",
    false
  );
  eq(
    `prototype ${row.name}: Rust None does NOT match JS`,
    row.rust === (jsValue ?? null),
    false
  );
}
for (const name of ["toString", "valueOf", "hasOwnProperty"]) {
  eq(
    `prototype ${name}: JS and Rust both say unknown`,
    thinking.effortToBudget(name),
    undefined
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
