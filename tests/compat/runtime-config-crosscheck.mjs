#!/usr/bin/env node
// Crosscheck for the `runtimeConfig.js` remainder against `config-core`.
//
//   node tests/compat/runtime-config-crosscheck.mjs
//
// Covers `HTTP_STATUS`, `resolveKeepAliveTimeouts`, and every input shape
// `resolveRetryEntry` accepts (the constants were already checked by
// `config-crosscheck.mjs` and are not repeated).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const runtime = await import(path.join(REPO, "open-sse/config/runtimeConfig.js"));

// Each case carries the env value the JS side must see, so the two sides read
// the same input. `undefined` means "do not set the variable".
const RETRY_CASES = [
  null,
  undefined,
  0,
  5,
  -3,
  true,
  "3",
  [],
  {},
  { attempts: 2 },
  { attempts: "3" },
  { attempts: null },
  { attempts: 0 },
  { attempts: -1 },
  { attempts: [1] },
  { attempts: {} },
  { delayMs: 0 },
  { delayMs: null },
  { delayMs: -5 },
  { attempts: 2, delayMs: 500 },
  { attempts: 0, delayMs: 0 },
];

const KEEPALIVE_CASES = [undefined, "", "0", "-1", "abc", "1", "15000", " 7000 ", "999999999999999999999"];

const cases = [
  ...RETRY_CASES.map((entry) => ({ kind: "retry", entry })),
  ...KEEPALIVE_CASES.map((env) => ({ kind: "keepalive", env })),
];

const expectedRetries = RETRY_CASES.map((entry) => runtime.resolveRetryEntry(entry));
const expectedKeepalive = KEEPALIVE_CASES.map((env) => {
  if (env === undefined) delete process.env.FETCH_KEEPALIVE_TIMEOUT_MS;
  else process.env.FETCH_KEEPALIVE_TIMEOUT_MS = env;
  return runtime.resolveKeepAliveTimeouts();
});
delete process.env.FETCH_KEEPALIVE_TIMEOUT_MS;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "config-core", "--example", "emit_runtime_config"],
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
    console.log(`FAIL ${name}\n  js  : ${b}\n  rust: ${a}`);
  }
};

// `HTTP_STATUS` as an object, in source order.
eq(
  "HTTP_STATUS",
  rust.httpStatus,
  Object.entries(runtime.HTTP_STATUS)
);

eq("RETRY_CONFIG.delayMs", rust.retryConfigDelayMs, runtime.RETRY_CONFIG.delayMs);

RETRY_CASES.forEach((entry, index) => {
  eq(`resolveRetryEntry ${JSON.stringify(entry) ?? "undefined"}`, rust.retries[index].result, expectedRetries[index]);
});

// Documented divergence: `parseInt` yields a JS number, which is exact well past
// `i64::MAX`. The Rust field is `i64`, so it saturates. The case is kept (not
// dropped) so the difference stays visible; every value a real env var could
// carry is far inside the range and matches exactly.
const SATURATING_ENVS = new Set(["999999999999999999999"]);

KEEPALIVE_CASES.forEach((env, index) => {
  const actual = {
    keepAliveTimeout: rust.keepalive[index].keepAliveTimeout,
    keepAliveMaxTimeout: rust.keepalive[index].keepAliveMaxTimeout,
  };
  if (SATURATING_ENVS.has(env)) {
    eq(
      `resolveKeepAliveTimeouts env=${JSON.stringify(env)} (saturates, documented)`,
      actual,
      { keepAliveTimeout: 9223372036854775807, keepAliveMaxTimeout: 9223372036854775807 }
    );
    return;
  }
  eq(
    `resolveKeepAliveTimeouts env=${JSON.stringify(env) ?? "undefined"}`,
    actual,
    expectedKeepalive[index]
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
