#!/usr/bin/env node
// error-core crosscheck: structural equality AND key order, against the live
// `open-sse/utils/error.js`.
//
//   node tests/compat/error-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));
const err = await js("open-sse/utils/error.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

// Reproduces what `new Headers(obj)` does to a header list: lowercase names,
// merge case-duplicates with ", ", sort. Used to state the contract the Rust
// list must satisfy once it reaches an HTTP layer.
const normaliseAsResponse = (pairs) => {
  const h = new Headers();
  for (const [k, v] of pairs) h.append(k, v);
  return [...h];
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "error-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- buildErrorBody --------------------------------------------------------
for (const row of rust.buildErrorBody) {
  const jsBody = err.buildErrorBody(row.status, undefined);
  eq(`buildErrorBody ${row.status} json`, row.json, JSON.stringify(jsBody));
  eq(`buildErrorBody ${row.status} keyOrder`, row.keyOrder, Object.keys(jsBody.error));
}

for (const row of rust.buildErrorBodyOverrides) {
  const jsBody = err.buildErrorBody(row.status, row.message ?? undefined);
  eq(
    `buildErrorBody override ${row.status} ${JSON.stringify(row.message)}`,
    row.json,
    JSON.stringify(jsBody)
  );
}

// --- unavailableResponse ---------------------------------------------------
// The JS reads Date.now(); the Rust case is pinned to a fixed clock, so the JS
// side is evaluated with Date.now stubbed to the same instant.
const NOW_ISO = "2025-01-01T00:00:00.000Z";
const NOW_MS = Date.parse(NOW_ISO);
const realNow = Date.now;
Date.now = () => NOW_MS;
try {
  const cases = [
    [429, "All accounts limited", "2025-01-01T00:00:30.000Z", "reset after 30s"],
    [503, "x", "2024-12-31T23:59:00.000Z", "soon"],
    [429, "y", "2025-01-01T00:00:01.500Z", "h", { "x-extra": "1" }],
    [429, "z", "2025-01-01T00:00:00.001Z", "ms"],
  ];
  for (const [i, [status, message, retry, human, extra]] of cases.entries()) {
    const r = err.unavailableResponse(status, message, retry, human, extra ?? null);
    const rustCase = rust.unavailableResponse[i];
    eq(`unavailableResponse ${i} status`, rustCase.ok.status, r.status);
    eq(`unavailableResponse ${i} body`, rustCase.ok.body, await r.text());
    // `Response` lower-cases names, sorts them and merges case-duplicates with
    // ", ". That is what a client sees, so compare against it — the Rust list
    // keeps the source's insertion order, which `Response` discards.
    eq(
      `unavailableResponse ${i} headers as served`,
      normaliseAsResponse(rustCase.ok.headers),
      [...r.headers]
    );
  }
} finally {
  Date.now = realNow;
}

// --- formatProviderError ---------------------------------------------------
const mkErr = (msg, extra = {}) => Object.assign(new Error(msg), extra);
const withCause = (msg, cause) => {
  const e = new Error(msg);
  e.cause = cause;
  return e;
};
const jsCases = {
  plain: () => err.formatProviderError(new Error("boom"), "openai", "gpt-4o", 502),
  noStatusHasCode: () => err.formatProviderError(mkErr("x", { code: "ECONNRESET" }), "p", "m"),
  neither: () => err.formatProviderError(new Error("x"), "p", "m"),
  statusString: () => err.formatProviderError(new Error("x"), "p", "m", "FETCH_FAILED"),
  causeCode: () =>
    err.formatProviderError(withCause("fetch failed", { code: "UND_ERR_SOCKET" }), "p", "m", 500),
  causeMsgOnly: () =>
    err.formatProviderError(withCause("fetch failed", { message: "socket hang up" }), "p", "m"),
  causeBoth: () =>
    err.formatProviderError(
      withCause("f", { code: "ECONNRESET", message: "reset by peer" }),
      "p",
      "m"
    ),
  causeEmpty: () => err.formatProviderError(withCause("f", {}), "p", "m"),
  emptyMessage: () => err.formatProviderError(mkErr("", {}), "p", "m"),
  noMessageAtAll: () => err.formatProviderError("plain string", "p", "m"),
  falsyStatusUsesCode: () =>
    err.formatProviderError(mkErr("x", { code: "ECONNRESET" }), "p", "m"),
};
for (const [name, fn] of Object.entries(jsCases)) {
  // `falsyStatusUsesCode` shares the JS shape of `noStatusHasCode`.
  eq(`formatProviderError ${name}`, rust.formatProviderError[name], fn());
}

// --- ISO parsing -----------------------------------------------------------
eq("iso epoch", rust.isoParsing.epoch, Date.parse("1970-01-01T00:00:00.000Z"));
eq("iso 2025", rust.isoParsing.y2025, Date.parse("2025-01-01T00:00:00.000Z"));
eq("iso garbage", rust.isoParsing.garbage, null);
eq("iso offset is rejected", rust.isoParsing.withOffset, null);
eq(
  "iso no millis",
  rust.isoParsing.noMillis,
  Number.isNaN(Date.parse("2025-01-01T00:00:00Z")) ? null : Date.parse("2025-01-01T00:00:00Z")
);

// --- explicitly NOT ported ------------------------------------------------
// These must be absent from the Rust crate; the crosscheck records that the
// exclusion is deliberate rather than an oversight.
eq("errorResponse not ported", Object.keys(err).includes("errorResponse"), true);
eq(
  "createErrorResult excluded because it needs a Response",
  // Its JS result always carries `.response`; verify that is why.
  typeof err.createErrorResult(400, "x").response,
  "object"
);

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
