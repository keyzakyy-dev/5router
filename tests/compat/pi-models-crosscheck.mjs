#!/usr/bin/env node
// pi-models-core crosscheck: the Rust crate emits, for every case, both the
// input it was given and its output; this script runs the SAME input through
// the live `src/shared/utils/piModels.js` and compares the JSON — key order
// included, since `JSON.stringify` reflects insertion order on both sides.
//
//   node tests/compat/pi-models-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "pi-models-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const pi = await js("src/shared/utils/piModels.js");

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

// --- constants -------------------------------------------------------------
const c = rust.constants;
eq("PI_PROVIDER_KEY", c.providerKey, pi.PI_PROVIDER_KEY);
eq("PI_CONTEXT_WINDOWS", c.contextWindows, pi.PI_CONTEXT_WINDOWS);
eq("PI_MAX_TOKENS", c.maxTokens, pi.PI_MAX_TOKENS);
eq("PI_THINKING_LEVELS", c.thinkingLevels, pi.PI_THINKING_LEVELS);
eq("PI_ALL_THINKING_LEVELS", c.thinkingLevels, pi.PI_ALL_THINKING_LEVELS);
eq("PI_DEFAULT_THINKING_LEVELS", c.defaultThinkingLevels, pi.PI_DEFAULT_THINKING_LEVELS);
eq("PI_INPUT_VALUES", c.inputValues, pi.PI_INPUT_VALUES);
eq("PI_LEVEL_VALUES", c.levelValues, pi.PI_LEVEL_VALUES);
eq("PI_DEFAULT_CAPS", c.defaultCaps, pi.PI_DEFAULT_CAPS);
eq("PI_CAP_LIMITS", c.capLimits, pi.PI_CAP_LIMITS);
eq("PI_DEFAULT_CONTEXT_WINDOW", c.defaultContextWindow, pi.PI_DEFAULT_CONTEXT_WINDOW);
eq("PI_DEFAULT_MAX_TOKENS", c.defaultMaxTokens, pi.PI_DEFAULT_MAX_TOKENS);
eq("PI_MAX_CONTEXT_WINDOW", c.maxContextWindow, pi.PI_MAX_CONTEXT_WINDOW);
eq("PI_MAX_MAX_TOKENS", c.maxMaxTokens, pi.PI_MAX_MAX_TOKENS);

for (const r of rust.piLevelValue) {
  eq(`piLevelValue ${r.level}`, r.out, pi.piLevelValue(r.level));
}

// --- formatTokens ----------------------------------------------------------
for (const [i, r] of rust.formatTokens.entries()) {
  eq(`formatTokens ${JSON.stringify(r.v)} #${i}`, r.out, pi.formatTokens(r.v));
}

// --- sanitizeCap -----------------------------------------------------------
for (const [i, r] of rust.sanitizeCap.entries()) {
  eq(`sanitizeCap ${JSON.stringify(r.v)} #${i}`, r.out, pi.sanitizeCap(r.v, r.fallback, r.max));
}

// --- capOptions ------------------------------------------------------------
for (const [i, r] of rust.capOptions.entries()) {
  eq(`capOptions ${JSON.stringify(r.current)} #${i}`, r.out, pi.capOptions(r.values, r.current));
}

// --- piModelCaps -----------------------------------------------------------
for (const [i, r] of rust.piModelCaps.entries()) {
  // `piModelCaps(undefined)` is the only argument Rust cannot express apart
  // from `null` (both spread nothing); every case here is a real value.
  eq(`piModelCaps #${i}`, r.out, pi.piModelCaps(r.caps ?? undefined));
}

// --- readThinkingLevels ----------------------------------------------------
for (const [i, r] of rust.readThinkingLevels.entries()) {
  eq(`readThinkingLevels ${JSON.stringify(r.map)} #${i}`, r.out, pi.readThinkingLevels(r.map));
}

// --- levelsFromServer ------------------------------------------------------
for (const [i, r] of rust.levelsFromServer.entries()) {
  eq(`levelsFromServer ${JSON.stringify(r.raw)} #${i}`, r.out, pi.levelsFromServer(r.raw));
}

// --- thinkingLevelMapFromLevels --------------------------------------------
for (const [i, r] of rust.thinkingLevelMapFromLevels.entries()) {
  eq(
    `thinkingLevelMapFromLevels ${JSON.stringify(r.levels)} #${i}`,
    r.out,
    pi.thinkingLevelMapFromLevels(r.levels)
  );
}

// --- capsFromModelInfo -----------------------------------------------------
for (const [i, r] of rust.capsFromModelInfo.entries()) {
  eq(`capsFromModelInfo ${JSON.stringify(r.info)} #${i}`, r.out, pi.capsFromModelInfo(r.info ?? undefined));
}

// --- piInputHasImage -------------------------------------------------------
for (const [i, r] of rust.piInputHasImage.entries()) {
  eq(`piInputHasImage #${i}`, r.out, pi.piInputHasImage(r.caps));
}

// --- buildPiModelEntry -----------------------------------------------------
for (const [i, r] of rust.buildPiModelEntry.entries()) {
  eq(`buildPiModelEntry ${r.id} #${i}`, r.out, pi.buildPiModelEntry(r.id, r.caps ?? undefined));
}

// --- readPiModels ----------------------------------------------------------
for (const [i, r] of rust.readPiModels.entries()) {
  eq(`readPiModels #${i}`, r.out, pi.readPiModels(r.cfg));
}

// --- sanitizePiInput -------------------------------------------------------
for (const [i, r] of rust.sanitizePiInput.entries()) {
  eq(`sanitizePiInput ${JSON.stringify(r.input)} #${i}`, r.out, pi.sanitizePiInput(r.input) ?? null);
}

// --- sanitizePiThinkingLevelMap --------------------------------------------
for (const [i, r] of rust.sanitizePiThinkingLevelMap.entries()) {
  eq(
    `sanitizePiThinkingLevelMap ${JSON.stringify(r.map)} #${i}`,
    r.out,
    pi.sanitizePiThinkingLevelMap(r.map) ?? null
  );
}

// --- sanitizePiModelCaps ---------------------------------------------------
for (const [i, r] of rust.sanitizePiModelCaps.entries()) {
  eq(`sanitizePiModelCaps ${JSON.stringify(r.raw)} #${i}`, r.out, pi.sanitizePiModelCaps(r.raw));
}

// --- fixtures from tests/unit/cli-tools-pi-model-caps.test.js --------------
// Those cases are all shapes the tables above already replay; these are the
// assertions the suite states in prose, checked here against Rust output built
// from the Rust tables so a divergence cannot pass unnoticed.
const entryFor = (fixtureId, caps) => {
  const hit = rust.buildPiModelEntry.find(
    (r) => r.id === fixtureId && JSON.stringify(r.caps) === JSON.stringify(caps)
  );
  if (!hit) throw new Error(`fixture ${fixtureId} ${JSON.stringify(caps)} not emitted`);
  return hit.out;
};

eq("suite: text-only entry", entryFor("oc/muse-spark-1.2", {}).input, ["text"]);
eq("suite: text-only entry reasoning", entryFor("oc/muse-spark-1.2", {}).reasoning, false);
eq(
  "suite: image + reasoning",
  [entryFor("oc/union-alpha", { input: ["text", "image"], reasoning: true }).input, entryFor("oc/union-alpha", { input: ["text", "image"], reasoning: true }).reasoning],
  [["text", "image"], true]
);
eq("suite: null level marked", entryFor("oc/union-alpha", { reasoning: true, thinkingLevels: ["off", "low", "medium", "high"] }).thinkingLevelMap, {
  off: "none", minimal: null, low: "low", medium: "medium", high: "high", xhigh: null, max: null,
});
eq("suite: single level map", entryFor("oc/union-alpha", { reasoning: true, thinkingLevels: ["high"] }).thinkingLevelMap, {
  off: null, minimal: null, low: null, medium: null, high: "high", xhigh: null, max: null,
});
eq("suite: thinking off clears map", entryFor("oc/union-alpha", { reasoning: false }).thinkingLevelMap, {});
eq("suite: unknown levels omit map", "thinkingLevelMap" in entryFor("oc/union-alpha", { reasoning: true, thinkingLevels: null }), false);
eq("suite: no generated null map", rust.buildPiModelEntry.filter((r) => {
  const m = r.out.thinkingLevelMap;
  return m !== undefined && (m === null || typeof m !== "object" || Array.isArray(m));
}).length, 0);
// The suite's entry carries what the card built from `capsFromModelInfo`, so
// the fixture's caps are that value's shape.
const deepseekCaps = pi.capsFromModelInfo({ reasoning: true, thinking_levels: ["none", "low", "high", "max"] });
const deepseek = entryFor("cmc/deepseek/deepseek-v4.1-flash", deepseekCaps);
eq("suite: deepseek map", deepseek.thinkingLevelMap, {
  off: "none", minimal: null, low: "low", medium: null, high: "high", xhigh: null, max: "max",
});
// The entry that carried `thinking_levels` in caps went through the JS card,
// which merges it first: run that exact pipeline through the live module.
const seeded = pi.buildPiModelEntry("cmc/deepseek/deepseek-v4.1-flash", pi.capsFromModelInfo({ reasoning: true, thinking_levels: ["none", "low", "high", "max"] }));
eq("suite: catalog-seeded entry", seeded, deepseek);

// The four capsFromModelInfo assertions from the suite, on live JS values.
eq("suite: vision reasoning caps", pi.capsFromModelInfo({ vision: true, reasoning: true, contextWindow: 400000, maxOutput: 32000 }), {
  contextWindow: 400000, maxTokens: 32000, input: ["text", "image"], reasoning: true, thinkingLevels: null,
});
eq("suite: unknown catalog caps", pi.capsFromModelInfo(undefined), {
  contextWindow: 200000, maxTokens: 64000, input: ["text"], reasoning: false, thinkingLevels: null,
});
eq(
  "suite: rust matches capsFromModelInfo(undefined)",
  rust.capsFromModelInfo.find((r) => r.info === null).out,
  pi.capsFromModelInfo(undefined)
);
eq(
  "suite: rust ignores out-of-range",
  rust.capsFromModelInfo.find((r) => r.info && r.info.contextWindow === -1 && r.info.maxOutput === 9000000).out,
  pi.capsFromModelInfo({ contextWindow: -1, maxOutput: 9000000 })
);

const readFixture = {
  providers: {
    "9router": {
      models: [
        "plain/string-entry",
        {
          id: "oc/vision-thinker",
          contextWindow: 600000,
          maxTokens: 128000,
          input: ["text", "image"],
          reasoning: true,
          thinkingLevelMap: { minimal: null },
        },
      ],
    },
  },
};
const readRust = rust.readPiModels.find((r) => JSON.stringify(r.cfg) === JSON.stringify(readFixture));
eq("suite: readPiModels fixture", readRust.out, pi.readPiModels(readFixture));
eq("suite: readPiModels ids", readRust.out.ids, ["plain/string-entry", "oc/vision-thinker"]);

// --- order-sensitive spot checks (raw JSON text) ---------------------------
// `JSON.stringify` equality above already pins order; these spell out the two
// objects whose order the source comment calls meaningful.
eq(
  "order: capsFromModelInfo keys",
  JSON.stringify(rust.capsFromModelInfo[2].out),
  JSON.stringify(pi.capsFromModelInfo({ vision: true, reasoning: true, contextWindow: 400000, maxOutput: 32000 }))
);
eq(
  "order: sanitizePiModelCaps keys",
  JSON.stringify(rust.sanitizePiModelCaps[3].out),
  JSON.stringify(
    pi.sanitizePiModelCaps({
      input: ["text", "image", "text"],
      reasoning: true,
      thinkingLevelMap: { off: null, minimal: "minimal", nope: 1 },
    })
  )
);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
