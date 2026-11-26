#!/usr/bin/env node
// `formats-core` against the live `open-sse/translator/formats.js`.
//
//   node tests/compat/formats-crosscheck.mjs
//
// The table is compared as `(key, value)` pairs so a renamed constant fails, not
// just a changed value. `detectFormatByEndpoint` is compared over the Rust case
// list and then over cases restated here.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const formats = await js("open-sse/translator/formats.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rustOut = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "formats-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- table ------------------------------------------------------------------
{
  const jsKeys = Object.keys(formats.FORMATS);
  const jsValues = Object.values(formats.FORMATS);
  eq("FORMATS key order", rustOut.table.map((r) => r.key), jsKeys);
  eq("FORMATS values", rustOut.table.map((r) => r.value), jsValues);
  eq("FORMATS cardinality", rustOut.table.length, jsKeys.length);
}

// --- detections: the Rust case list -----------------------------------------
{
  for (const row of rustOut.detections) {
    const want = formats.detectFormatByEndpoint(row.pathname, row.body);
    eq(
      `detect ${JSON.stringify(row.pathname)} body=${JSON.stringify(row.body)}`,
      row.result,
      want
    );
  }
}

// --- detections: a case list restated here ----------------------------------
{
  for (const [pathname, body] of [
    ["/v1/responses", undefined],
    ["/v1/messages/v1/responses", { input: [] }],
    ["/v1/chat/completions", { input: [1, 2, 3] }],
    ["/v1/chat/completions", { input: {} }],
    ["/v1/chat/completions", { Input: [] }],
    ["/v1/chat", undefined],
    ["/prefix/v1/messages", null],
    ["/V1/Messages", null],
    ["/v1/messages\n", null],
    ["/v1/responses?x=1", null],
    ["//v1//messages", null],
    ["/v1/chat/completionss", { input: [] }],
  ]) {
    const want = formats.detectFormatByEndpoint(pathname, body);
    const args = ["run", "-q", "-p", "formats-core", "--example", "emit", "--", "detect", pathname];
    if (body !== undefined) args.push(JSON.stringify(body));
    const got = JSON.parse(
      execFileSync("cargo", args, {
        cwd: path.join(REPO, "rust"),
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      })
    );
    eq(`restated detect ${JSON.stringify(pathname)} body=${JSON.stringify(body)}`, got, want);
  }
}

// --- the two properties that are easy to get wrong --------------------------
{
  // `responses` is tested before `messages`.
  eq(
    "responses wins over messages on a path with both",
    formats.detectFormatByEndpoint("/v1/messages/v1/responses", null),
    "openai-responses"
  );
  // `includes` is case-sensitive: an uppercase path detects nothing.
  eq("uppercase path misses", formats.detectFormatByEndpoint("/V1/RESPONSES", null), null);
  eq(
    "rust agrees on the uppercase miss",
    rustOut.detections.find((r) => r.pathname === "/V1/RESPONSES").result,
    null
  );
}

// --- documented limits ------------------------------------------------------
{
  // The Rust signature takes `Option<&Value>`, so `undefined` and `null` are one
  // input there while JS distinguishes them only syntactically — both are falsy
  // in `body?.input`, so the observable result is the same.
  console.log("ok   limits: `body` null/absent are the same input in both languages.");
  console.log("ok   limits: non-string pathnames are outside &str.");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
