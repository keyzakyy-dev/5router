#!/usr/bin/env node
// Crosscheck for `utils-core`'s `reasoning_content_injector` against
// `open-sse/utils/reasoningContentInjector.js`.
//
//   node tests/compat/reasoning-inject-crosscheck.mjs
//
// The provider rule normally comes from `PROVIDERS[provider].reasoningInject`.
// That table is enumerated from the **live registry** here, not from a
// hand-written list, so a registry change that adds or drops a `reasoningInject`
// shows up as a mismatch instead of silently drifting.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const { injectReasoningContent } = await import(
  path.join(REPO, "open-sse/utils/reasoningContentInjector.js")
);
const { PROVIDERS } = await import(path.join(REPO, "open-sse/config/providers.js"));

const assistant = (extra = {}) => ({ role: "assistant", content: "x", ...extra });

const BODIES = {
  plainAssistant: { messages: [assistant()] },
  userOnly: { messages: [{ role: "user", content: "hi" }] },
  withToolCalls: { messages: [assistant({ tool_calls: [{ id: "1" }] })] },
  emptyToolCalls: { messages: [assistant({ tool_calls: [] })] },
  hasReasoning: { messages: [assistant({ reasoning_content: "thinking" })] },
  emptyReasoning: { messages: [assistant({ reasoning_content: "" })] },
  numericReasoning: { messages: [assistant({ reasoning_content: 42 })] },
  mixed: {
    messages: [
      { role: "user", content: "q" },
      assistant(),
      assistant({ tool_calls: [{ id: "1" }] }),
      { role: "tool", tool_call_id: "1", content: "r" },
    ],
  },
  noMessages: { model: "x" },
  v4ProMax: {
    model: "deepseek-v4-pro-max",
    messages: [assistant()],
    reasoning_effort: "low",
    extra_body: { thinking: { keep: true }, other: 1 },
  },
  v4ProNone: {
    model: "deepseek-v4-pro-none",
    messages: [assistant()],
    reasoning_effort: "low",
  },
};

// Every provider that declares `reasoningInject`, plus providers that do not.
const PROVIDER_CASES = [
  ...Object.entries(PROVIDERS)
    .filter(([, entry]) => entry.reasoningInject)
    .map(([name]) => name),
  "openai",
  "anthropic",
  "made-up-provider",
];

const MODEL_CASES = [
  "kimi-k2",
  "KIMI-K2-THINKING",
  "moonshot/kimi-k1",
  "deepseek-v3",
  "DeepSeek-R1",
  "deepseek-v4-pro-max",
  "deepseek-v4-pro-none",
  "deepseek-v4-pro",
  "gpt-5",
  "",
];

const cases = [];
for (const provider of PROVIDER_CASES) {
  for (const [name, body] of Object.entries(BODIES)) {
    cases.push({ provider, model: "gpt-5", body, bodyName: name });
  }
}
for (const model of MODEL_CASES) {
  for (const [name, body] of Object.entries(BODIES)) {
    // A provider with no rule, so the model rule decides.
    cases.push({ provider: "custom-provider", model, body, bodyName: name });
  }
}
// The alias crossing every body shape on its owning provider.
for (const [name, body] of Object.entries(BODIES)) {
  cases.push({ provider: "deepseek", model: body.model ?? "deepseek-v4-pro-max", body, bodyName: name });
}

const expected = cases.map(({ provider, model, body }) =>
  injectReasoningContent({ provider, model, body: structuredClone(body) })
);

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_reasoning_inject"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(
        cases.map(({ provider, model, body }) => ({
          provider,
          model,
          body,
          reasoningInject: PROVIDERS[provider]?.reasoningInject ?? null,
        }))
      ),
    }
  )
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const a = JSON.stringify(rustValue ?? null);
  const b = JSON.stringify(jsValue ?? null);
  if (a !== b) {
    fail++;
    let i = 0;
    while (i < Math.max(a.length, b.length) && a[i] === b[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${b.slice(Math.max(0, i - 100), i + 300)}\n  rust: ${a.slice(Math.max(0, i - 100), i + 300)}`
    );
  }
};

cases.forEach((testCase, index) => {
  const label = `${testCase.provider}/${testCase.model}/${testCase.bodyName}`;
  eq(`${label} — body`, rust.results[index].body, expected[index]);
  // The rule the port resolved must match the registry's own scope.
  const registryScope = PROVIDERS[testCase.provider]?.reasoningInject?.scope ?? null;
  if (registryScope) eq(`${label} — rule`, rust.results[index].rule, registryScope);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
