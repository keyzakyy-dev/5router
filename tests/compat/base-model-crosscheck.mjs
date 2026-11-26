#!/usr/bin/env node
// `base_model` against the resolver's own expression.
//
//   node tests/compat/base-model-crosscheck.mjs
//
// The JS expression is copied verbatim from `getCapabilitiesForModel`
// (`capabilities.js:891`):
//
//   const baseModel = model.includes("/") ? model.split("/").pop() : model;
//
// It is not exported and not reachable through the resolver for arbitrary inputs
// (the resolver also resolves capabilities), so the oracle is that one line,
// re-run here. The expression itself is not modified in the source.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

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

const rustBase = rust.baseModel;

// The source expression, verbatim.
const jsBaseModel = (model) => (model.includes("/") ? model.split("/").pop() : model);

for (const row of rustBase) {
  eq(`baseModel ${JSON.stringify(row.model)}`, row.base, jsBaseModel(row.model));
}

// --- the edges named in the audit, restated -------------------------------
{
  for (const [input, want] of [
    ["", ""],
    ["/", ""],
    ["a/", ""],
    ["/a", "a"],
    ["a//b", "b"],
    ["a//", ""],
    ["///", ""],
    ["no-slash", "no-slash"],
    [" vendor / model ", " model "],
    ["A/B", "B"],
  ]) {
    eq(`edge ${JSON.stringify(input)}`, jsBaseModel(input), want);
  }
}

// --- a model carrying every real slash-bearing id from the tables ---------
{
  const caps = await import(path.join(REPO, "open-sse/providers/capabilities.js"));
  const ids = new Set();
  for (const [model] of Object.entries(caps.MODEL_CAPABILITIES)) ids.add(model);
  for (const models of Object.values(caps.PROVIDER_CAPABILITIES)) {
    for (const model of Object.keys(models)) ids.add(model);
  }
  // And the shapes the registry actually sends: a vendor prefix on each.
  const list = [...ids].map((id) => `vendor/${id}`);
  const results = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "base-model"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      input: JSON.stringify(list),
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "ignore"],
    })
  );
  let mismatches = 0;
  for (let i = 0; i < list.length; i++) {
    if (results[i] !== jsBaseModel(list[i])) {
      mismatches++;
      if (mismatches <= 5) console.log(`FAIL ${JSON.stringify(list[i])}`);
    }
  }
  eq(`real ids prefixed (${list.length}) mismatches`, mismatches, 0);
}

// --- documented limits -----------------------------------------------------
{
  // The JS line is only string-safe.
  let threw = null;
  try {
    jsBaseModel(null);
  } catch (e) {
    threw = e.constructor.name;
  }
  eq("JS null throws", threw, "TypeError");
  // An array is NOT split: `.includes` tests elements, so `["x/y"]` misses and
  // the array is returned unchanged. Outside `&str`.
  eq("JS array input is returned unchanged", jsBaseModel(["x/y"]), ["x/y"]);
  console.log("ok   non-string inputs are outside the `&str` signature");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
