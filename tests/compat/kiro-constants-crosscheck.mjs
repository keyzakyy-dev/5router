#!/usr/bin/env node
// Crosscheck for `schema-translator`'s `kiro_constants` module against the live
// `open-sse/config/kiroConstants.js`.
//
//   node tests/compat/kiro-constants-crosscheck.mjs
//
// Every function is driven over a wide input spread (every keyword branch of the
// model fold, snapshot suffixes, all four effort paths, every thinking-budget
// client shape, and all four override shapes), so the hand-rolled regex
// replacements are compared against the real ones rather than reviewed.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "schema-translator", "--example", "emit_kiro_constants"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const k = await import(path.join(REPO, "open-sse/config/kiroConstants.js"));
const { parseSuffix } = await import(
  path.join(REPO, "open-sse/translator/concerns/thinkingUnified.js")
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const rustOut = JSON.stringify(rustValue);
  const jsOut = JSON.stringify(jsValue === undefined ? null : jsValue);
  if (rustOut !== jsOut) {
    fail++;
    let i = 0;
    while (i < Math.max(rustOut.length, jsOut.length) && rustOut[i] === jsOut[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 70), i + 180)}\n  rust: ${rustOut.slice(Math.max(0, i - 70), i + 180)}`
    );
  }
};

// Mirrors `examples/emit_kiro_constants.rs`.
const MODELS = [
  "claude-sonnet-4-5-20250929",
  "claude-sonnet-5-5",
  "claude-sonnet-5",
  "claude-sonnet-4.6",
  "claude-sonnet-4",
  "claude-sonnet",
  "claude-fable-5",
  "claude-opus-4-5",
  "claude-opus-5-5",
  "claude-opus-5",
  "claude-opus-4.8",
  "claude-opus-4.7",
  "claude-opus-4.5",
  "claude-opus",
  "claude-haiku-5-5",
  "claude-haiku",
  "auto",
  "AUTO",
  "deepseek-v4",
  "glm-5",
  "minimax-m2.5",
  "minimax-m2",
  "qwen3-coder",
  "kimi-k3",
  "gpt-5.6-terra",
  "gpt-5.6-luna",
  "gpt-5.6-sol",
  "gpt-5.6",
  "GPT-5.5",
  "unknown-model",
  "",
  5,
  null,
  "claude-sonnet-4.5-agentic",
  "claude-sonnet-4.5-thinking",
  "claude-sonnet-4.5-thinking-agentic",
  "claude-sonnet-4.5(max)",
  "claude-sonnet-4.5(4096)",
  "claude-sonnet-4.5(unknown)",
  "gpt-5.6(high)",
  "gpt-5.6-thinking",
  "Claude-Sonnet-4-5-agentic",
];

eq("normalized", rust.normalized, MODELS.map((m) => k.normalizeKiroUpstreamModelId(m)));
eq("resolved", rust.resolved, MODELS.map((m) => k.resolveKiroModel(m)));
eq("intents", rust.intents, MODELS.map((m) => k.resolveKiroModelIntent(m)));

eq(
  "suffixFlags",
  rust.suffixFlags,
  MODELS.map((m) => ({
    isAgentic: k.isAgenticModel(m),
    stripped: k.stripAgenticSuffix(m),
    isThinking: k.isThinkingModel(m),
    thinkingStripped: k.stripThinkingSuffix(m),
  }))
);

const EFFORT_MODELS = [
  "gpt-5.6",
  "openai/gpt-5.6-sol",
  "gpt-5.6-terra",
  "claude-opus-4.5",
  "claude-opus-4.6",
  "claude-opus-4.7",
  "claude-sonnet-4-5-20250929",
  "claude-sonnet-5",
  "claude-sonnet-5-5",
  "claude-3-5-sonnet",
  "claude",
  "claude-opus",
  "unknown",
  "",
];
const EFFORT_BODIES = [
  { output_config: { effort: "xhigh" } },
  { output_config: { effort: "max" } },
  { reasoning_effort: "high" },
  { reasoning: { effort: "none" } },
  { reasoning: { effort: "low" } },
  { output_config: { effort: "bogus" } },
  {},
];
eq(
  "effortFields",
  rust.effortFields,
  EFFORT_MODELS.map((model) => ({
    effortPath: k.resolveKiroEffortPath(model),
    supports: k.supportsKiroAdditionalModelRequestFields(model),
    effortLevel: k.extractKiroEffortLevel({ output_config: { effort: "xhigh" } }, model),
    cases: EFFORT_BODIES.map((body) => {
      const entry = { native: k.usesKiroNativeGptEffort(body, model) };
      const fields = k.buildKiroAdditionalModelRequestFieldsForModel(body, model);
      // `undefined` drops the key; `null` would not.
      if (fields !== undefined) entry.fields = fields;
      return entry;
    }),
  }))
);

const BUDGET_BODIES = [
  { output_config: { effort: "none" } },
  { output_config: { effort: "high" } },
  { output_config: { effort: "disabled" } },
  { output_config: { effort: "ultra" } },
  { reasoning_effort: "medium" },
  { thinking: { type: "enabled", budget_tokens: 4096 } },
  { thinking: { type: "adaptive" } },
  { enable_thinking: true, thinking_budget: 2000 },
  {},
  { messages: [{ role: "system", content: "x <thinking_mode>enabled</thinking_mode> y" }] },
  {
    messages: [
      { role: "user", content: [{ type: "text", text: "<thinking_mode>interleaved</thinking_mode>" }] },
    ],
  },
  { system: "<thinking_mode>enabled</thinking_mode>" },
  { messages: [{ role: "assistant", content: "<thinking_mode>enabled</thinking_mode>" }] },
  { thinking: { budget_tokens: 0 } },
  { reasoning_effort: "" },
];
eq(
  "budgets",
  rust.budgets,
  BUDGET_BODIES.map((body) => ({
    budget: k.resolveKiroThinkingBudget(body, null, null),
    withBeta: k.resolveKiroThinkingBudget(
      body,
      { "Anthropic-Beta": "interleaved-thinking-2025" },
      null
    ),
    withModel: k.resolveKiroThinkingBudget(body, null, "claude-sonnet-4.5-thinking"),
    enabled: k.isThinkingEnabled(body, null, "claude-sonnet-4.5"),
  }))
);

const OVERRIDE_BODIES = [
  { model: "m", output_config: { effort: "low" }, reasoning_effort: "high" },
  { model: "m" },
];
const OVERRIDE_INTENTS = ["m(max)", "m(4096)", "m(none)", "m(auto)", "m"];
eq(
  "overrides",
  rust.overrides,
  OVERRIDE_INTENTS.map((intent) => {
    const { override } = parseSuffix(intent);
    return OVERRIDE_BODIES.map((body) => k.applyKiroThinkingOverride(body, override));
  })
);

const PREFIX_BUDGETS = [0, 1, 16000, 32000, 99999, -5, "5000", "abc", null, 2.7];
eq(
  "prefixes",
  rust.prefixes,
  PREFIX_BUDGETS.map((budget) => k.buildThinkingSystemPrefix(budget))
);
eq("defaultPrefix", rust.defaultPrefix, k.buildThinkingSystemPrefix());

eq(
  "profileArns",
  rust.profileArns,
  [
    k.resolveDefaultProfileArn("google"),
    k.resolveDefaultProfileArn("github"),
    k.resolveDefaultProfileArn("builder-id"),
    k.resolveDefaultProfileArn(undefined),
    k.KIRO_DEFAULT_PROFILE_ARN,
    k.KIRO_DEFAULT_PROFILE_ARNS["builder-id"],
    k.KIRO_DEFAULT_PROFILE_ARNS.social,
    k.KIRO_CODEWHISPERER_TARGET,
    k.KIRO_AGENTIC_SYSTEM_PROMPT.length,
  ]
);

eq(
  "consts",
  rust.consts,
  [
    k.KIRO_AGENTIC_SUFFIX,
    k.KIRO_THINKING_SUFFIX,
    k.KIRO_TOOL_NAME_MAX_LENGTH,
    k.KIRO_TOOL_DESCRIPTION_MAX_LENGTH,
    k.KIRO_TOOL_ID_MAX_LENGTH,
    k.KIRO_THINKING_BUDGET_DEFAULT,
  ]
);
eq("statuses", rust.statuses, [...k.KIRO_ENDPOINT_FALLBACK_STATUSES].sort((a, b) => a - b));
eq("regions", rust.regions, [...k.KIRO_RUNTIME_REGIONS]);

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
