#!/usr/bin/env node
// Crosscheck for `formats-core`'s `provider_helpers` against the live
// `open-sse/services/provider.js`.
//
//   node tests/compat/provider-helpers-crosscheck.mjs
//
// `detectFormat` is covered by `detect-format-crosscheck.mjs` and is not
// repeated here. `isOpenAICompatible`/`isAnthropicCompatible` are
// module-private, so their observable effect is compared through
// `resolveOpenAICompatibleApiType` and `getTargetFormat`-free paths.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const provider = await import(path.join(REPO, "open-sse/services/provider.js"));

const PROVIDERS = [
  null,
  "openai-compatible-chat-abc",
  "openai-compatible-responses-abc",
  "openai-compatible-abc-responses",
  "openai-compatible-RESPONSES-abc",
  "OpenAI-compatible-responses",
  "openai",
  "",
  "responses",
  5,
];

const CREDENTIALS = [
  null,
  {},
  { providerSpecificData: {} },
  { providerSpecificData: { apiType: "chat" } },
  { providerSpecificData: { apiType: "responses" } },
  { providerSpecificData: { apiType: "Chat" } },
  { providerSpecificData: { apiType: null } },
  { providerSpecificData: { apiType: 5 } },
  { providerSpecificData: { apiType: ["responses"] } },
];

const BODIES = [
  {},
  { messages: [] },
  { messages: [{ role: "user" }] },
  { messages: [{ role: "assistant" }] },
  { messages: [{ role: "assistant" }, { role: "tool" }] },
  { messages: [{ role: "user" }, { role: "assistant" }] },
  { messages: null, contents: [{ role: "user" }] },
  { messages: null, contents: [{ role: "model" }] },
  { contents: [] },
  { contents: [{ role: "user" }] },
  { contents: [{ role: "assistant" }] },
  { messages: [], contents: [{ role: "assistant" }] },
  { messages: "not-an-array" },
  { messages: [{}] },
  { messages: [{ role: "tool" }] },
];

const THINKING_BODIES = [
  {},
  { reasoning_effort: "high" },
  { reasoning_effort: "" },
  { reasoning_effort: null },
  { reasoning_effort: 0 },
  { thinking: { type: "enabled" } },
  { thinking: { type: "disabled" } },
  { thinking: null },
  { thinking: "enabled" },
];

const NORMALIZE_BODIES = [
  { thinking: { type: "enabled" }, messages: [{ role: "user" }, { role: "assistant" }] },
  { thinking: { type: "enabled" }, messages: [{ role: "assistant" }, { role: "tool" }] },
  { thinking: { type: "enabled" }, messages: [{ role: "user" }] },
  { thinking: { type: "enabled" }, messages: [] },
  { thinking: { type: "enabled" } },
  { thinking: { type: "enabled" }, messages: null, contents: [{ role: "user" }] },
  { thinking: { type: "enabled" }, contents: [{ role: "model" }] },
  { messages: [{ role: "assistant" }] },
  { thinking: { type: "enabled" }, messages: [{ role: "tool" }] },
  { thinking: { type: "enabled" }, messages: "x" },
];

const cases = [
  ...PROVIDERS.flatMap((p) =>
    CREDENTIALS.map((credentials) => ({ kind: "apiType", provider: p, credentials }))
  ),
  ...BODIES.map((body) => ({ kind: "lastFromUser", body })),
  ...THINKING_BODIES.map((body) => ({ kind: "hasThinking", body })),
  ...NORMALIZE_BODIES.map((body) => ({ kind: "normalize", body })),
];

const expected = cases.map((testCase) => {
  switch (testCase.kind) {
    case "apiType":
      return {
        result: provider.resolveOpenAICompatibleApiType(
          testCase.provider,
          testCase.credentials
        ),
      };
    case "lastFromUser":
      return { result: provider.isLastMessageFromUser(structuredClone(testCase.body)) };
    case "hasThinking":
      return { result: provider.hasThinkingConfig(structuredClone(testCase.body)) };
    case "normalize": {
      const body = structuredClone(testCase.body);
      provider.normalizeThinkingConfig(body);
      return { body };
    }
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "formats-core", "--example", "emit_provider_helpers"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(cases),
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
    console.log(`FAIL ${name}\n  js  : ${b}\n  rust: ${a}`);
  }
};

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "apiType"
      ? `apiType provider=${JSON.stringify(testCase.provider)} creds=${JSON.stringify(testCase.credentials)}`
      : `${testCase.kind} ${JSON.stringify(testCase.body)}`;
  eq(label, rust.results[index], expected[index]);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
