#!/usr/bin/env node
// provider-custom-models-core crosscheck: the Rust example emits both the input
// and its output for every case; this script runs the same input through the
// live `src/shared/utils/providerCustomModels.js` and compares the JSON — key
// order included.
//
//   node tests/compat/provider-custom-models-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "provider-custom-models-core", "--example", "emit"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    }
  )
);

const { applyQoderModelNames, getProviderCustomModelRows } = await js(
  "src/shared/utils/providerCustomModels.js"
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

// --- applyQoderModelNames --------------------------------------------------
// The source returns the SAME array reference for a non-Qoder alias; Rust
// signals that with `sameRef`/`None`. Identity is compared, not just contents.
for (const [i, r] of rust.applyQoderModelNames.entries()) {
  const models = r.models;
  const result = applyQoderModelNames(models, r.customModels, r.providerAlias);
  eq(`applyQoderModelNames sameRef ${r.name} #${i}`, r.sameRef, result === models);
  eq(`applyQoderModelNames out ${r.name} #${i}`, r.out, result === models ? null : result);
  eq(`applyQoderModelNames no mutation ${r.name} #${i}`, r.models, JSON.parse(JSON.stringify(models)));
}

// --- getProviderCustomModelRows --------------------------------------------
for (const [i, r] of rust.getProviderCustomModelRows.entries()) {
  // `undefined` options is the only input Rust cannot distinguish from an empty
  // object; every case here is a real options object.
  eq(`getProviderCustomModelRows #${i}`, r.out, getProviderCustomModelRows(r.options));
}

// --- fixtures from tests/unit/provider-custom-models.test.js ----------------
// Replayed through the emitted Rust results, so a drift in either side fails.
const rowsFor = (options) => {
  const hit = rust.getProviderCustomModelRows.find(
    (r) => JSON.stringify(r.options) === JSON.stringify(options)
  );
  if (!hit) throw new Error(`fixture not emitted: ${JSON.stringify(options)}`);
  return hit.out;
};
const namesFor = (name) => {
  const hit = rust.applyQoderModelNames.find((r) => r.name === name);
  if (!hit) throw new Error(`fixture not emitted: ${name}`);
  return hit.out;
};

const models = [{ id: "qmodel_latest", name: "Qwen3.7-Max", contextLength: 200000 }];
const savedQdcn = [{ providerAlias: "qdcn", id: "qmodel_latest", name: "Qwen4-Max-Preview", type: "llm" }];

eq("suite: qoder name applied", namesFor("savedName"), [
  { ...models[0], name: "Qwen4-Max-Preview" },
]);
eq(
  "suite: qoder rows empty for built-in model",
  rowsFor({ customModels: savedQdcn, providerAlias: "qdcn", builtInModels: models }),
  []
);
eq(
  "suite: live qoder name",
  applyQoderModelNames(models, savedQdcn, "qdcn"),
  namesFor("savedName")
);
eq("suite: live other alias is same ref", applyQoderModelNames(models, savedQdcn, "other") === models, true);

// The three "other providers / modalities / old ID-only records" cases.
const mixed = [
  { providerAlias: "qd", id: "qmodel_latest", name: "Intl model" },
  { providerAlias: "qdcn", id: "qmodel_latest", name: "Audio model", type: "tts" },
  { providerAlias: "qdcn", id: "qmodel_latest", name: "qmodel_latest" },
];
for (const alias of ["qdcn", "other"]) {
  eq(
    `suite: mixed records unchanged (${alias})`,
    JSON.stringify(applyQoderModelNames(models, mixed, alias)),
    JSON.stringify(models)
  );
}

// The provider-row fixtures by content, not by table position.
const twoProviders = [
  { providerAlias: "ollama", id: "minimax-m2.5", type: "llm", name: "MiniMax M2.5" },
  { providerAlias: "opencode-go", id: "minimax-m2.5", type: "llm", name: "MiniMax M2.5" },
];
for (const providerAlias of ["ollama", "opencode-go"]) {
  const options = { customModels: twoProviders, providerAlias };
  eq(`suite: per-provider rows ${providerAlias}`, rowsFor(options), [
    {
      id: "minimax-m2.5",
      name: "MiniMax M2.5",
      fullModel: `${providerAlias}/minimax-m2.5`,
      source: "custom",
      type: "llm",
    },
  ]);
}

const legacyOptions = {
  customModels: [{ providerAlias: "ollama", id: "custom-a", type: "llm", name: "Custom A" }],
  modelAliases: {
    "custom-a": "ollama/custom-a",
    "legacy-b": "ollama/legacy-b",
    "other-provider": "opencode-go/legacy-b",
  },
  providerAlias: "ollama",
};
eq("suite: legacy alias rows", rowsFor(legacyOptions), [
  { id: "custom-a", name: "Custom A", fullModel: "ollama/custom-a", source: "custom", type: "llm" },
  {
    id: "legacy-b",
    alias: "legacy-b",
    fullModel: "ollama/legacy-b",
    source: "legacyAlias",
    type: "llm",
  },
]);

const filterOptions = {
  customModels: [
    { providerAlias: "ollama", id: "llama3", type: "llm", name: "Llama 3" },
    { providerAlias: "ollama", id: "custom-image", type: "image", name: "Custom Image" },
    { providerAlias: "ollama", id: "custom-llm", type: "llm", name: "Custom LLM" },
  ],
  providerAlias: "ollama",
  builtInModels: [{ id: "llama3" }],
  type: "llm",
};
eq("suite: built-in and type filter", rowsFor(filterOptions), [
  {
    id: "custom-llm",
    name: "Custom LLM",
    fullModel: "ollama/custom-llm",
    source: "custom",
    type: "llm",
  },
]);

// --- order-sensitive spot check (raw JSON text) ----------------------------
eq(
  "order: legacy row keys",
  JSON.stringify(rowsFor(legacyOptions)[1]),
  JSON.stringify({
    id: "legacy-b",
    alias: "legacy-b",
    fullModel: "ollama/legacy-b",
    source: "legacyAlias",
    type: "llm",
  })
);
eq(
  "order: numeric alias entries first",
  rowsFor({ customModels: [], modelAliases: { b: "p/b", 1: "p/one", 0: "p/zero" }, providerAlias: "p" }).map(
    (r) => r.id
  ),
  ["zero", "one", "b"]
);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
