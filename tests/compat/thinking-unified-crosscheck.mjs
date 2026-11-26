#!/usr/bin/env node
// `open-sse/translator/concerns/thinkingUnified.js` Group A crosscheck:
// `stripThinkingSuffix`, `parseSuffix`, `extractThinking`, `captureThinking`.
//
//   node tests/compat/thinking-unified-crosscheck.mjs
//
// `applyThinking` is deliberately out of scope (ADR-031): it needs
// `capabilities.js`, `thinkingLevels.js` and the provider registry, which are
// Phase 4. This script does not touch them.
//
// Prototype-name suffixes (`m(constructor)`, `m(__proto__)`) are the recorded
// deviation: JS forms a real override, Rust returns null. Those are asserted as
// differences.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const tu = await js("open-sse/translator/concerns/thinkingUnified.js");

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

const DEVIATING = new Set(["m(constructor)", "m(__proto__)"]);

// --- stripThinkingSuffix / parseSuffix -------------------------------------
for (const row of rust.suffix) {
  eq(`strip ${JSON.stringify(row.model)}`, row.stripped, tu.stripThinkingSuffix(row.model));
  if (DEVIATING.has(row.model)) continue;
  const parsed = tu.parseSuffix(row.model);
  eq(`parse cleanModel ${JSON.stringify(row.model)}`, row.cleanModel, parsed.cleanModel);
  // Compared as JSON text so the override key order is part of the assertion.
  eq(
    `parse override ${JSON.stringify(row.model)}`,
    JSON.stringify(row.override),
    JSON.stringify(parsed.override)
  );
}

{
  // Source facts restated so a rewrite that drops one fails by name.
  eq("strip on non-string null", tu.stripThinkingSuffix(null), null);
  eq("strip on non-string number", tu.stripThinkingSuffix(5), 5);
  eq("strip is left-greedy", tu.stripThinkingSuffix("a(b)(c)"), "a(b)");
  eq("strip needs a non-empty body", tu.stripThinkingSuffix("x()"), "x()");
  eq("strip trims only its result", tu.stripThinkingSuffix(" claude(high) "), "claude");
  eq("parse requires all digits for a budget", tu.parseSuffix("m(1e3)").override, null);
  eq("parse keeps ultra as a level", tu.parseSuffix("m(ultra)").override, {
    mode: "level",
    level: "ultra",
  });
  eq("parse non-string passthrough", tu.parseSuffix(null), {
    cleanModel: null,
    override: null,
  });
}

// --- prototype deviation: asserted as a difference -------------------------
for (const row of rust.suffixPrototypeDeviation) {
  const jsOverride = tu.parseSuffix(row.model).override;
  if (DEVIATING.has(row.model)) {
    eq(`prototype ${row.model}: Rust says null`, row.override, null);
    eq(`prototype ${row.model}: JS does not`, jsOverride, { mode: "level", level: row.model.slice(2, -1) });
    eq(
      `prototype ${row.model}: the two disagree`,
      row.override === jsOverride,
      false
    );
  } else {
    // toString / valueOf resolve to undefined on this literal, so both agree.
    eq(`prototype ${row.model}: both unknown`, row.override, jsOverride);
  }
}

// --- extractThinking --------------------------------------------------------
for (const row of rust.extractThinking) {
  eq(
    `extract ${JSON.stringify(row.body)}`,
    row.config,
    tu.extractThinking(row.body)
  );
}

{
  // Priorities and coercion edges, restated.
  eq(
    "output_config beats reasoning_effort",
    tu.extractThinking({ output_config: { effort: "high" }, reasoning_effort: "low" }),
    { mode: "level", level: "high" }
  );
  // `??` keeps "" and then fails the guard, so the whole call is null.
  eq(
    "reasoning_effort \"\" short-circuits to null",
    tu.extractThinking({ reasoning_effort: "", reasoning: { effort: "low" } }),
    null
  );
  eq(
    "gemini thinkingBudget 0 is none, not auto",
    tu.extractThinking({ thinkingConfig: { thinkingBudget: 0 } }),
    { mode: "none" }
  );
  eq(
    "gemini thinkingBudget -1 is auto",
    tu.extractThinking({ thinkingConfig: { thinkingBudget: -1 } }),
    { mode: "auto" }
  );
  eq(
    "claude budget 0 is auto",
    tu.extractThinking({ thinking: { type: "enabled", budget_tokens: 0 } }),
    { mode: "auto" }
  );
  eq(
    "enable_thinking uses === not truthiness",
    tu.extractThinking({ enable_thinking: 0 }),
    null
  );
}

// --- captureThinking: JSON text, so key order is asserted ------------------
for (const row of rust.captureThinking) {
  const cfg = tu.captureThinking(row.body);
  eq(
    `capture ${JSON.stringify(row.body)}`,
    row.json,
    cfg === null ? null : JSON.stringify(cfg)
  );
}

{
  eq(
    "capture value-key order is mode,budget,display",
    Object.keys(tu.captureThinking({ thinking: { type: "enabled", budget_tokens: 5000 }, reasoning: { summary: "auto" } })),
    ["mode", "budget", "display"]
  );
  eq(
    "capture level-key order is mode,level,display",
    Object.keys(tu.captureThinking({ output_config: { effort: "high" }, reasoning_effort: "high" })),
    ["mode", "level", "display"]
  );
  eq(
    "capture mode none has no display key",
    Object.keys(tu.captureThinking({ output_config: { effort: "none" }, reasoning_effort: "high" })),
    ["mode"]
  );
  eq(
    "capture whole budget renders as an integer",
    JSON.stringify(tu.captureThinking({ thinking: { type: "enabled", budget_tokens: 8192 } })),
    '{"mode":"budget","budget":8192}'
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
