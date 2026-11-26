#!/usr/bin/env node
// Crosscheck for `schema-translator`'s `max_tokens` module against the live
// `open-sse/translator/formats/maxTokens.js`.
//
//   node tests/compat/max-tokens-crosscheck.mjs
//
// The corpus is emitted by the Rust example (`maxTokens` key) and read back, so
// both sides run identical bodies.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const { adjustMaxTokens } = await import(
  path.join(REPO, "open-sse/translator/formats/maxTokens.js")
);

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "schema-translator", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
).maxTokens;

let fail = 0;
const eq = (name, a, b) => {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  fail++;
  console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
};

rust.bodies.forEach((body, i) => {
  // The JS default ceiling comes from the module itself, not a literal here.
  eq(`default ${i} ${JSON.stringify(body)}`, rust.default[i], adjustMaxTokens(body));
});

const CEILINGS = [64000, 1000];
rust.bodies.forEach((body, i) => {
  CEILINGS.forEach((ceiling, c) => {
    eq(
      `ceiling ${ceiling} #${i} ${JSON.stringify(body)}`,
      rust.withCeiling[i][c],
      adjustMaxTokens(body, ceiling)
    );
  });
});

console.log(
  `\n${rust.bodies.length} bodies × (default + ${CEILINGS.length} ceilings)\n${
    fail === 0 ? "PASS" : "FAIL"
  }: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
