#!/usr/bin/env node
// Crosscheck for `schema-translator`'s `param_support` module against the live
// `open-sse/translator/concerns/paramSupport.js`.
//
//   node tests/compat/param-support-crosscheck.mjs
//
// Inputs come from the Rust emitter (`-p schema-translator --example emit`,
// key `strip`), so both sides run the same provider/model/body list. The
// comparison is the whole mutated body.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "schema-translator", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { stripUnsupportedParams } = await js("open-sse/translator/concerns/paramSupport.js");

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  } else console.log(`ok   ${name}`);
};

rust.strip.cases.forEach(({ provider, model, body }, i) => {
  const jsBody = JSON.parse(JSON.stringify(body));
  const result = stripUnsupportedParams(provider, model, jsBody);
  eq(`strip ${i} ${provider}/${model}`, rust.strip.results[i], result);
});

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
