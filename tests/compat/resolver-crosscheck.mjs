#!/usr/bin/env node
// `resolve_capabilities` against `getCapabilitiesForModel`, end to end.
//
//   node tests/compat/resolver-crosscheck.mjs
//
// This is the only crosscheck that compares the **whole chain**, so it is also
// the one that can catch a branch running in the wrong order: the per-step
// crosschecks (lookup, pattern-selection, refine, commandcode) each isolate one
// helper and would all stay green if, say, the provider override ran before the
// commandcode branch.
//
// The oracle is the real function with `setCatalogSource` pinned. `capabilities.js`
// is not modified and no temporary export is added.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const caps = await js("open-sse/providers/capabilities.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// The two catalog payloads `emit.rs` builds, restated so neither side derives
// them from the other.
const CATALOGS = {
  a: {
    getModalities: () => ({ vision: true, pdf: "true" }),
    getLimits: () => ({ contextWindow: "50000", maxOutput: 123.5 }),
  },
  b: {
    getModalities: () => null,
    getLimits: () => ({ contextWindow: 999 }),
  },
};

try {
  for (const row of rust.resolver) {
    caps.setCatalogSource(row.catalog === null ? null : CATALOGS[row.catalog]);
    let jsOut;
    try {
      jsOut = caps.getCapabilitiesForModel(row.provider, row.model);
    } catch (e) {
      console.log(`FAIL ${row.name}: the JS oracle threw ${e.constructor.name}`);
      fail++;
      continue;
    }
    eq(`resolver ${row.name}`, row.result, jsOut);
    // Key order is part of the contract, so compare the key lists too.
    eq(`resolver ${row.name} key order`, row.keys, Object.keys(jsOut));
  }
} finally {
  caps.setCatalogSource(null);
}

// --- order: commandcode branch runs before the provider override ----------
{
  // `claude-haiku-5-5` is both a commandcode table row and a models.dev row. The
  // commandcode answer (1M context, 128k output) is reached only if that branch
  // is stepped into first; the models.dev row would be the answer otherwise.
  const viaCmc = caps.getCapabilitiesForModel("cmc", "claude-haiku-5-5");
  eq("cmc uses the commandcode table", viaCmc.contextWindow, 1000000);
  eq("cmc maxOutput is the commandcode one", viaCmc.maxOutput, 128000);
  // Provider overrides short-circuit MODEL_CAPABILITIES: opencode-go's own row
  // wins, which only happens if step 2 is still ahead of step 3.
  eq(
    "provider override beats the MODEL row",
    caps.getCapabilitiesForModel("opencode-go", "glm-5.3-flash").maxOutput,
    131072
  );
}

// --- order: provider override never runs refine ---------------------------
{
  caps.setCatalogSource({
    getModalities: () => null,
    getLimits: () => ({ contextWindow: 777 }),
  });
  eq(
    "provider override ignores the catalog",
    caps.getCapabilitiesForModel("mistral", "mistral-large-4").contextWindow,
    1048576
  );
  eq(
    "the same model without a provider does use it",
    caps.getCapabilitiesForModel(null, "mistral-large-4").contextWindow,
    777
  );
  caps.setCatalogSource(null);
}

// --- order: falsy model returns DEFAULT before any branch -----------------
{
  caps.setCatalogSource({
    getModalities: () => ({ vision: true }),
    getLimits: () => ({ contextWindow: 777 }),
  });
  eq(
    "empty model is DEFAULT with a catalog installed",
    caps.getCapabilitiesForModel("commandcode", ""),
    caps.DEFAULT_CAPABILITIES
  );
  eq(
    "null model is DEFAULT with a catalog installed",
    caps.getCapabilitiesForModel("acme", null),
    caps.DEFAULT_CAPABILITIES
  );
  caps.setCatalogSource(null);
}

// --- order: pattern choice is table index, not base-model preference ------
{
  // The full model matches `*claude*` (an early index) and the base model
  // matches `*gemini-4-hydrogen*` (a later one). The earlier index wins, so the
  // result is the `*claude*` row, never the hydrogen one. Pinned as a per-step
  // property by `pattern-selection-crosscheck.mjs`; restated here through the
  // resolver, where a reordered branch would change the answer.
  const row = (pattern) =>
    caps.PATTERN_CAPABILITIES.find((p) => p.pattern === pattern).caps;
  const merged = (r) => ({ ...caps.DEFAULT_CAPABILITIES, ...r });
  const got = caps.getCapabilitiesForModel(null, "claude-host/gemini-4-hydrogen");
  eq("mixed model resolves to the *claude* row", got, merged(row("*claude*")));
  eq("and not to the hydrogen row", JSON.stringify(got) !== JSON.stringify(merged(row("*gemini-4-hydrogen*"))), true);
  // Sanity: the hydrogen row really is a different answer.
  eq(
    "the two pattern rows differ",
    JSON.stringify(merged(row("*claude*"))) === JSON.stringify(merged(row("*gemini-4-hydrogen*"))),
    false
  );
}

// --- probe every table id through the resolver, per provider --------------
{
  // For each provider, every id the commandcode table and the models.dev table
  // carry, plus the model side read with no provider. The Rust rows for these
  // exist only when `emit.rs` listed them, so this block asserts the explicit
  // cases above agree with a fresh read — a cheap guard against the oracle and
  // the Rust case list drifting apart.
  const cases = [];
  for (const model of Object.keys(caps.MODEL_CAPABILITIES)) cases.push([null, model]);
  for (const [provider, models] of Object.entries(caps.PROVIDER_CAPABILITIES)) {
    for (const model of Object.keys(models)) cases.push([provider, model]);
  }
  const emitted = new Set(
    rust.resolver
      .filter((r) => r.catalog === null)
      .map((r) => JSON.stringify([r.provider, r.model]))
  );
  let swept = 0;
  caps.setCatalogSource(null);
  for (const [provider, model] of cases) {
    if (!emitted.has(JSON.stringify([provider, model]))) continue;
    const row = rust.resolver.find(
      (r) => r.provider === provider && r.model === model && r.catalog === null
    );
    eq(`sweep ${provider}/${model}`, row.result, caps.getCapabilitiesForModel(provider, model));
    swept++;
  }
  eq("sweep covered at least one real id", swept > 0, true);
}

// --- documented limits ----------------------------------------------------
{
  // The Rust API takes `Option<&str>`; these JS shapes have no Rust counterpart.
  // `[]` is truthy and reaches the helper as `""` — covered by `Some("")`.
  // `{}` and numbers hit `.includes` / `.split` on a non-string and throw, or
  // stringify to something no table can hold.
  console.log(
    "ok   limits: non-string JS models (arrays coerce, objects throw) are outside `Option<&str>`."
  );
  // `provider` numbers/objects: the JS comparison `provider === "commandcode"`
  // is false for them and the table read is a miss, which `Some(other)` also is
  // — but the value is not a string, so parity is not claimed for that input.
  console.log("ok   limits: non-string JS providers are outside `Option<&str>`.");
  // `caller`/`arguments` as a model name throw in JS on the prototype read;
  // `&str` cannot represent them, so they are not claimed.
  console.log("ok   limits: `caller`/`arguments` model names throw in JS; not represented.");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
