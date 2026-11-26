#!/usr/bin/env node
// `open-sse/translator/concerns/message.js` crosscheck: both exports against the
// live module.
//
//   node tests/compat/message-crosscheck.mjs
//
// `collapseTextParts` is compared on **reference identity** for every unchanged
// path: the source returns the very array it was given. Comparing JSON would miss
// a port that rebuilt an equal array.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const message = await js("open-sse/translator/concerns/message.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "schema-translator", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- stripAnthropicBillingHeader -------------------------------------------
for (const row of rust.stripAnthropicBillingHeader) {
  eq(
    `strip ${row.name}`,
    row.result,
    message.stripAnthropicBillingHeader(row.text)
  );
}
{
  // The non-string guard: the source returns "" for anything that is not a string.
  for (const [name, input] of [
    ["null", null],
    ["number", 5],
    ["bool", true],
    ["array", ["x"]],
  ]) {
    eq(`strip non-string ${name}`, rust.stripNonString[name], message.stripAnthropicBillingHeader(input));
  }
}
{
  // Three regex facts stated as their own assertions, so a future rewrite that
  // drops one of them fails by name rather than as an opaque mismatch.
  eq(
    "strip: header not at start is left alone",
    message.stripAnthropicBillingHeader("prefix x-anthropic-billing-header: a\n"),
    "prefix x-anthropic-billing-header: a\n"
  );
  eq(
    "strip: only one match is replaced",
    message.stripAnthropicBillingHeader(
      "x-anthropic-billing-header: a\nx-anthropic-billing-header: b\nrest"
    ),
    "x-anthropic-billing-header: b\nrest"
  );
  eq(
    "strip: a lone CR is swallowed by [^\\n]*",
    message.stripAnthropicBillingHeader("x-anthropic-billing-header: abc\rRest"),
    ""
  );
  eq(
    "strip: \\r\\n is removed as a unit",
    message.stripAnthropicBillingHeader("x-anthropic-billing-header: abc\r\nRest"),
    "Rest"
  );
}

// --- collapseTextParts: value and identity -------------------------------------
// `null`/`undefined` as the argument throws in the source (it reads `.length`);
// the Rust signature has no such input, so those rows assert the throw instead.
let threw = 0;
for (const row of rust.collapseTextParts) {
  const opts =
    row.preserveCacheControl === null
      ? {}
      : { preserveCacheControl: row.preserveCacheControl };
  const input = structuredClone(row.parts);
  let jsOut;
  try {
    jsOut = message.collapseTextParts(input, opts);
  } catch (e) {
    // Only a null/undefined `parts` reaches here; the Rust side reports
    // `changed: false` for it (ADR-029), so both agree "nothing was collapsed".
    eq(`collapse ${row.name} throws TypeError`, e.constructor.name, "TypeError");
    eq(`collapse ${row.name} unchanged when throwing`, row.changed, false);
    threw++;
    continue;
  }

  // Identity first: "unchanged" means the very same array came back.
  const jsChanged = jsOut !== input;
  eq(`collapse ${row.name} changed`, row.changed, jsChanged);

  if (row.changed) {
    // `parts[0].text` missing is `undefined` in JS and has no JSON form; the
    // `present` flag is what says so, so `null` is never used as a stand-in.
    eq(`collapse ${row.name} present`, row.present, jsOut !== undefined);
    if (row.present) eq(`collapse ${row.name} value`, row.value, jsOut);
  } else {
    eq(`collapse ${row.name} returns its own argument`, jsOut === input, true);
  }
}
eq("collapse null/undefined inputs are the only throwing rows", threw, 1);

// --- collapseTextParts: reference identity for the unchanged paths ------------
for (const [name, parts, opts] of [
  ["empty array", [], {}],
  ["two text parts", [{ type: "text", text: "a" }, { type: "text", text: "b" }], {}],
  ["one image part", [{ type: "image_url" }], {}],
  ["string input", "abc", {}],
  ["number input", 5, {}],
  [
    "preserved cache_control",
    [{ type: "text", text: "hi", cache_control: {} }],
    { preserveCacheControl: true },
  ],
]) {
  const input = parts;
  const out = message.collapseTextParts(input, opts);
  eq(`collapse identity: ${name} returns its own argument`, out === input, true);
}
{
  // And the collapsing path must NOT return the array.
  const one = [{ type: "text", text: "hi" }];
  eq("collapse identity: single text does not return the array", message.collapseTextParts(one, {}) === one, false);
  eq("collapse identity: single text yields the string", message.collapseTextParts(one, {}), "hi");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
