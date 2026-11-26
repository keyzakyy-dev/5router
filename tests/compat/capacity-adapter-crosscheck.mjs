#!/usr/bin/env node
// Crosscheck for `config-core`'s `capacity_adapter` against
// `open-sse/services/capacityAdapter.js`.
//
//   node tests/compat/capacity-adapter-crosscheck.mjs
//
// `modelSatisfies` calls `getCapabilitiesForModel`; the crosscheck **stubs that
// module** for both sides from the same table, so the comparison isolates the
// adapter logic from the capability tables.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync, unlinkSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

let capsTable = {};
register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
const STUB = "file://" + ${JSON.stringify(path.join(REPO, "tests/compat/__caps_stub.mjs"))};
export async function resolve(specifier, context, nextResolve) {
  if (context.parentURL && context.parentURL.includes("capacityAdapter.js")) {
    if (specifier.endsWith("providers/capabilities.js")) {
      return { url: STUB, shortCircuit: true };
    }
  }
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

// The stub reads the current table from a global the harness sets per case.
writeFileSync(
  path.join(REPO, "tests/compat/__caps_stub.mjs"),
  `export function getCapabilitiesForModel(provider, model) {
  const key = provider ? \`\${provider}/\${model}\` : model;
  return globalThis.__CAPS_TABLE?.[key] ?? {};
}
`
);
const ca = await import(path.join(REPO, "open-sse/services/capacityAdapter.js"));

const SETTINGS = [
  null,
  {},
  { capacityAdapter: {} },
  { capacityAdapter: { vision: ["a/b", "c/d"] } },
  { capacityAdapter: { vision: ["oc/mimo-v2.5-free"] } },
  { capacityAdapter: { vision: { enabled: true, models: [] } } },
  { capacityAdapter: { vision: { enabled: false, models: ["a"] } } },
  { capacityAdapter: { vision: { roundRobin: true, models: ["a"] } } },
  { capacityAdapter: { vision: { enabled: true, roundRobin: false, models: ["a"] } } },
  { capacityAdapter: { vision: ["a", "b"], audioInput: ["b", "c"], pdf: { enabled: false, models: ["d"] } } },
  { capacityAdapter: { vision: [{"model": "x/y"}, "z", "{bad}"] } },
  { capacityAdapter: { vision: [] } },
];

const ACTIVE_CASES = [
  { required: null },
  { required: [] },
  { required: ["text"] },
  { required: ["vision"] },
  { required: ["vision", "audioInput"] },
  { required: ["pdf", "vision"] },
];

const CAPS = [
  {},
  { "oc/plain": {} },
  { "oc/plain": { vision: false } },
  { "oc/vision-model": { vision: true }, "oc/plain": {} },
  { "claude-sonnet-4.5": { vision: true }, "oc/plain": {} },
];

const AUGMENT_MODELS = [null, [], ["oc/plain"], ["claude-sonnet-4.5"], ["oc/plain", "oc/vision-model"]];

const STRIP_BODIES = [
  { messages: [] },
  {},
  { model: "x" },
  { messages: [{ role: "system", content: "s" }, { role: "user", content: "u" }] },
  {
    messages: [
      ...Array.from({ length: 12 }, (_, i) => ({ role: "user", content: `m${i}` })),
      { role: "assistant", content: "a" },
      { role: "user", content: "tail" },
    ],
  },
  {
    messages: [
      { role: "developer", content: "d" },
      ...Array.from({ length: 8 }, (_, i) => ({ role: "assistant", content: "x".repeat(100) })),
      { role: "user", content: "u" },
    ],
  },
  { contents: [{ role: "model", parts: [{ text: "p" }] }, { role: "user" }] },
  { input: [{ role: "assistant", content: "a" }, { role: "user", content: "u" }] },
  { messages: [{ role: "assistant", content: [{ type: "text", text: "t" }] }, { role: "user" }] },
];

const cases = [
  ...SETTINGS.flatMap((settings) =>
    ["vision", "pdf", "audioInput", "videoInput", "bogus"].map((cap) => ({ kind: "config", cap, settings }))
  ),
  ...SETTINGS.map((settings) => ({ kind: "models", settings })),
  ...SETTINGS.flatMap((settings) =>
    ["vision", "audioInput"].map((cap) => ({ kind: "strategy", cap, settings }))
  ),
  ...SETTINGS.flatMap((settings) => ACTIVE_CASES.map((c) => ({ kind: "activeStrategy", required: c.required, settings }))),
  ...SETTINGS.flatMap((settings) =>
    CAPS.flatMap((caps) =>
      AUGMENT_MODELS.map((models) => ({
        kind: "augment",
        models,
        required: ["vision"],
        settings,
        caps,
      }))
    )
  ),
  ...[
    { messages: [{ role: "system", content: "s" }, { role: "user", content: "u" }] },
    {
      messages: [
        ...Array.from({ length: 12 }, (_, i) => ({ role: "user", content: `m${i}` })),
        { role: "assistant", content: "a" },
        { role: "user", content: "tail" },
      ],
    },
    { contents: [{ role: "model", parts: [{ text: "p" }] }, { role: "user" }] },
  ].flatMap((body) => [null, 10, 200000].map((contextWindow) => ({ kind: "strip", body, contextWindow }))),
];

// `Math.floor` is what the Rust side stores; `contextWindow` stays a float end to
// end in both languages, so no rounding is needed.

const expected = cases.map((testCase) => {
  globalThis.__CAPS_TABLE = testCase.caps ?? {};
  switch (testCase.kind) {
    case "config": {
      const e = ca.getCapacityAdapterConfig(testCase.cap, testCase.settings);
      return { enabled: e.enabled, roundRobin: e.roundRobin, models: e.models };
    }
    case "models":
      return { result: ca.getCapacityAdapterModels(testCase.settings) };
    case "strategy":
      return { result: ca.getCapacityAdapterStrategy(testCase.cap, testCase.settings) };
    case "activeStrategy":
      return { result: ca.getActiveAdapterStrategy(testCase.required, testCase.settings) };
    case "augment":
      return {
        result: ca.augmentModelsWithCapacityAdapter(
          testCase.models,
          testCase.required,
          testCase.settings
        ),
      };
    case "strip":
      return { body: ca.stripHistoryForContext(structuredClone(testCase.body), testCase.contextWindow) };
    default:
      return null;
  }
});
delete globalThis.__CAPS_TABLE;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "config-core", "--example", "emit_capacity_adapter"],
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
    console.log(`FAIL ${name}\n  js  : ${b.slice(0, 400)}\n  rust: ${a.slice(0, 400)}`);
  }
};

cases.forEach((testCase, index) => {
  const label = `${testCase.kind} ${testCase.cap ?? ""} settings=${JSON.stringify(testCase.settings)?.slice(0, 60)} models=${JSON.stringify(testCase.models)} caps=${JSON.stringify(testCase.caps)?.slice(0, 50)}`;
  eq(label, rust.results[index], expected[index]);
});

// The stub is generated by this harness; leave no stray file behind. This must
// be synchronous: `process.exit` below would otherwise win the race.
try {
  unlinkSync(path.join(REPO, "tests/compat/__caps_stub.mjs"));
} catch {}

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
