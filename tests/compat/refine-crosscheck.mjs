#!/usr/bin/env node
// `refine` against the live `capabilities.js`.
//
//   node tests/compat/refine-crosscheck.mjs
//
// `refine` is private to capabilities.js, so the JS oracle is
// `getCapabilitiesForModel` with `setCatalogSource` pinned — that is exactly the
// path that reaches `refine`, and it is what production does. `capabilities.js`
// is not modified and no temporary export is added.
//
// The Rust side receives the same base as a **table row** (`Caps::from_fields`),
// which is the only way `refine` is reached in production too (MODEL/PATTERN
// rows, or `null` for the DEFAULT floor).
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

const rustRefine = rust.refine;

// The provider used in the Rust cases; the JS lookup must be that provider so
// neither side can short-circuit through the provider-override or commandcode
// branches (neither exists for "acme").
const PROVIDER = "acme";

// A catalog that reproduces each case's payload without any I/O.
function makeSource(modalities, limits) {
  return {
    getModalities: () => modalities ?? null,
    getLimits: () => limits ?? null,
  };
}

try {
  for (const row of rustRefine) {
    // The model must be one no table overrides, otherwise `getCapabilitiesForModel`
    // never reaches `refine`. All case models are synthetic except the two that
    // intentionally name real ids, where the table entry IS the base.
    caps.setCatalogSource(row.hasCatalog ? makeSource(row.modalities, row.limits) : null);
    const jsOut = caps.getCapabilitiesForModel(PROVIDER, row.model);
    eq(`refine ${row.name}`, row.result, jsOut);
    // Key order is part of the contract, so compare the key lists too.
    eq(
      `refine ${row.name} key order`,
      Object.keys(row.result),
      Object.keys(jsOut)
    );
  }
} finally {
  caps.setCatalogSource(null);
}

// --- properties restated so a rewrite that drops one fails by name ---------
{
  caps.setCatalogSource(null);
  const base = caps.getCapabilitiesForModel(PROVIDER, "zz-plain");
  eq(
    "no catalog, plain name: result is DEFAULT",
    base,
    caps.DEFAULT_CAPABILITIES
  );

  caps.setCatalogSource({ getModalities: () => ({ pdf: "true" }), getLimits: () => null });
  eq(
    "modalities \"true\" (string) is not applied",
    caps.getCapabilitiesForModel(PROVIDER, "zz-model").pdf,
    false
  );

  caps.setCatalogSource({
    getModalities: () => null,
    getLimits: () => ({ contextWindow: "50000", maxOutput: 123.5 }),
  });
  const limits = caps.getCapabilitiesForModel(PROVIDER, "zz-model");
  eq("limits keep a numeric string", limits.contextWindow, "50000");
  eq("limits keep a float", limits.maxOutput, 123.5);

  caps.setCatalogSource({ getModalities: () => null, getLimits: () => ({ contextWindow: 0 }) });
  eq(
    "limits 0 is ignored",
    caps.getCapabilitiesForModel(PROVIDER, "zz-model").contextWindow,
    200000
  );

  caps.setCatalogSource(null);
  eq(
    "heuristic only fires when vision is still falsy",
    caps.getCapabilitiesForModel(PROVIDER, "qwen3-vl-plus").vision,
    true
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
