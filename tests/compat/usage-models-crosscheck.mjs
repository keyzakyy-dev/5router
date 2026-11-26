#!/usr/bin/env node
// Crosscheck for `usage-models-core` against the live
// `open-sse/services/usage/shared.js`, `usage/kiro.js` and
// `tokenRefresh/providers.js`.
//
//   node tests/compat/usage-models-crosscheck.mjs
//
// Two of the three helpers are module-private, so those oracles are *copies* of
// the source with the network imports stubbed and the helper exported. The
// copies are written beside the originals (so relative imports resolve), loaded,
// and deleted immediately.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const PROBES = [];
function probe(dir, name, source, transform, extraExports) {
  const file = path.join(REPO, dir, name);
  fs.writeFileSync(file, transform(source) + "\n" + extraExports + "\n");
  PROBES.push(file);
  return file;
}

// --- shared.js: providers/index.js pulls the whole registry, so stub it. -----
const sharedFile = probe(
  "open-sse/services/usage",
  ".usage-shared.probe.mjs",
  fs.readFileSync(path.join(REPO, "open-sse/services/usage/shared.js"), "utf8"),
  (s) =>
    s
      .replace(/^import \{ PROVIDERS \}.*$/m, "const PROVIDERS = {};")
      .replace(/^import \{ proxyAwareFetch \}.*$/m, "const proxyAwareFetch = () => {};"),
  ""
);

// --- usage/kiro.js: keep parseResetTime from the real shared.js. -------------
const kiroUsageFile = probe(
  "open-sse/services/usage",
  ".usage-kiro.probe.mjs",
  fs.readFileSync(path.join(REPO, "open-sse/services/usage/kiro.js"), "utf8"),
  (s) =>
    s
      .replace(/^import \{ proxyAwareFetch \}.*$/m, "const proxyAwareFetch = () => {};")
      .replace(/^import \{ resolveDefaultProfileArn \}.*$/m, "const resolveDefaultProfileArn = () => '';")
      .replace(/^import \{ U, parseResetTime \}.*$/m, `import { parseResetTime } from "./.usage-shared.probe.mjs";`)
      .replace(/^import \{ buildKiroIdentityHeaders \}.*$/m, "const buildKiroIdentityHeaders = () => ({});")
      .replace(/U\("kiro"\)/g, "KIRO_USAGE")
      .replace(
        "export async function getKiroUsage",
        "const KIRO_USAGE = {};\nexport async function getKiroUsage"
      ),
  "export { parseKiroQuotaData };"
);

// --- tokenRefresh/providers.js: stub every import; keep the pure helpers. ----
const tokenRefreshFile = probe(
  "open-sse/services/tokenRefresh",
  ".token-refresh.probe.mjs",
  fs.readFileSync(path.join(REPO, "open-sse/services/tokenRefresh/providers.js"), "utf8"),
  (s) =>
    s
      .replace(/^import \{ PROVIDERS, PROVIDER_OAUTH \}.*$/m, "const PROVIDERS = {}; const PROVIDER_OAUTH = {};")
      .replace(
        /^import \{ OAUTH_ENDPOINTS.*$/m,
        "const OAUTH_ENDPOINTS = { anthropic: { token: 'https://api.anthropic.com/v1/oauth/token' } };\n" +
          "const GITHUB_COPILOT = {}; const buildKimiHeaders = () => ({});"
      )
      .replace(/^import \{ proxyAwareFetch \}.*$/m, "const proxyAwareFetch = () => {};")
      .replace(/^import \{ dedupRefresh \}.*$/m, "const dedupRefresh = () => {};")
      .replace(/^import \{ buildExternalIdpRefreshParams \}.*$/m, "const buildExternalIdpRefreshParams = () => {};")
      .replace(/^import \{ buildKiroIdentityHeaders \}.*$/m, "const buildKiroIdentityHeaders = () => ({});"),
  "export { resolveRefreshUrl, buildRefreshBody };"
);

let shared, kiroUsage, tokenRefresh;
try {
  shared = await import("file://" + sharedFile + "?t=" + Date.now());
  kiroUsage = await import("file://" + kiroUsageFile + "?t=" + Date.now());
  tokenRefresh = await import("file://" + tokenRefreshFile + "?t=" + Date.now());
} finally {
  for (const file of PROBES) fs.unlinkSync(file);
}

const capture = (fn) => {
  try {
    return { ok: fn() };
  } catch (error) {
    return { throws: error.constructor.name };
  }
};

// The source prints a warning when a date fails to parse; keep the run quiet.
const warn = console.warn;
console.warn = () => {};
const buildCases = () => {
  const cases = [];

  const RESET = [
    null, undefined, 0, "", "0", 1, 1700000000, 1700000000000, 1e12, 1e12 - 1,
    "1700000000", "1700000000000", " 1700000000 ", "12abc", "abc",
    "2026-01-15T10:00:00Z", "2026-01-15", "2026-01-15T10:00:00.5Z",
    "2026-01-15T10:00:00+02:00", "2026-01-15T10:00:00-05:30", "2026-01-15 10:00:00Z",
    "not a date", "  ", "2026-13-01", "2026-02-29", "2024-02-29",
    true, false, [], [1], ["2026-01-15"], [{}], {}, NaN, -1, -1e12, Infinity, "0x10", "1e15",
  ];
  for (const value of RESET) {
    cases.push({ kind: "reset", value, expected: capture(() => shared.parseResetTime(value) ?? null) });
  }

  const FINITE = [
    [5, 0], [5.5, 0], ["5", 0], ["5.5", 0], [" 5 ", 0], ["", 0], ["  ", 0],
    ["abc", 0], [NaN, 0], [Infinity, 0], [null, 0], [undefined, 0], [true, 0],
    [[], 0], [[5], 0], [{}, 0], [5, 7], ["x", 7], [NaN, 7], ["", 7], [undefined, 7],
    ["0", 0], ["0x10", 0], ["1e3", 0], [-5, 0], [-5, 9], ["  42  ", 1],
  ];
  for (const [value, fallback] of FINITE) {
    cases.push({
      kind: "finite",
      value,
      fallback,
      expected: capture(() => shared.toFiniteNumber(value, fallback)),
    });
  }

  const PROJECT = [
    null, undefined, "abc", "  abc  ", "   ", "", 5, {}, { id: "p" }, { id: " p " },
    { id: "" }, { id: 5 }, { id: null }, [], ["a"],
  ];
  for (const value of PROJECT) {
    cases.push({
      kind: "project",
      value,
      expected: capture(() => shared.normalizeCloudCodeProjectId(value) ?? null),
    });
  }

  const CLASSIFY = [
    ["", 0], ["{}", 0], ["not json", 401], ['{"error":"invalid_grant"}', 400],
    ['{"error":{"code":"refresh_token_expired"}}', 400],
    ['{"error":"refresh_token_reused"}', 400],
    ['{"error":"refresh_token_invalidated"}', 400],
    ['{"error_code":"invalid_grant"}', 400],
    ['{"error_description":"Refresh Token Expired"}', 400],
    ['{"message":"invalid_grant"}', 400],
    ['{"error":"other"}', 400],
    ['{"error":{"code":"X"}}', 500],
    ["null", 200], ["undefined", 200], ['"str"', 200], ["[1]", 200],
    ['{"error":""}', 400], ['{"error":0}', 400], ['{"error":false}', 400],
    ['{"error":{"code":5}}', 400], ['{"error":{"code":null},"message":"m"}', 400],
    ['{"error":{"code":"INVALID_GRANT"}}', 400],
  ];
  for (const [text, status] of CLASSIFY) {
    cases.push({
      kind: "classify",
      text,
      status,
      expected: capture(() => tokenRefresh.classifyOAuthRefreshError(text, status)),
    });
  }

  const BODY = [
    [{}, { clientId: "c", clientSecret: "s" }, "rt"],
    [{}, { clientId: "c" }, "rt"],
    [{}, {}, "rt"],
    [{}, { clientId: undefined, clientSecret: undefined }, "rt"],
    [{ bodyFormat: "json" }, { clientId: "c", clientSecret: "s" }, "rt"],
    [{ bodyFormat: "json", includeClientSecret: false }, { clientId: "c", clientSecret: "s" }, "rt"],
    [{ includeClientSecret: (c) => !!c?.clientSecret }, { clientId: "c" }, "rt"],
    [{ includeClientSecret: (c) => !!c?.clientSecret }, { clientId: "c", clientSecret: "s" }, "rt"],
    [{ bodyFormat: "JSON" }, { clientId: "c" }, "rt"],
    [null, { clientId: "c" }, "rt"],
    [{}, { clientId: "a b&c=d", clientSecret: "" }, "rt+/="],
    [{ bodyFormat: "json" }, {}, undefined],
  ];
  for (const [profile, config, token] of BODY) {
    cases.push({
      kind: "body",
      profile,
      config,
      token,
      expected: capture(() => {
        const built = tokenRefresh.buildRefreshBody(profile, config, token);
        return {
          format: built.format,
          body: typeof built.body === "string" ? built.body : built.body.toString(),
        };
      }),
    });
  }

  const QUOTA = [
    {}, null, undefined, 5, "x", [],
    { usageBreakdownList: [] },
    {
      subscriptionInfo: { subscriptionTitle: "Pro" }, nextDateReset: 1700000000,
      usageBreakdownList: [{ resourceType: "AGENTIC_REQUEST", currentUsageWithPrecision: 10, usageLimitWithPrecision: 100 }],
    },
    {
      resetDate: "2026-01-15T10:00:00Z",
      usageBreakdownList: [{
        resourceType: "AGENTIC_REQUEST", currentUsageWithPrecision: 5, usageLimitWithPrecision: 50,
        freeTrialInfo: { currentUsageWithPrecision: 1, usageLimitWithPrecision: 10, freeTrialExpiry: 1800000000 },
      }],
    },
    { usageBreakdownList: [{ resourceType: null, currentUsageWithPrecision: null, usageLimitWithPrecision: null }] },
    { usageBreakdownList: [{ resourceType: "  Mixed  ", currentUsageWithPrecision: "10", usageLimitWithPrecision: "100" }] },
    { usageBreakdownList: [null, 5, "x"] },
    { usageBreakdownList: [{ resourceType: "A" }, { resourceType: "A", currentUsageWithPrecision: 2, usageLimitWithPrecision: 4 }] },
    { usageBreakdownList: [{ resourceType: "B", freeTrialInfo: {} }] },
    { nextDateReset: null, resetDate: null, usageBreakdownList: [{ resourceType: "C", freeTrialInfo: { freeTrialExpiry: null } }] },
    { usageBreakdownList: [{ resourceType: "" }] },
    { usageBreakdownList: [{ resourceType: "E", currentUsageWithPrecision: -5, usageLimitWithPrecision: 0 }] },
    { usageBreakdownList: [{ resourceType: "F", currentUsageWithPrecision: "abc", usageLimitWithPrecision: 10 }] },
    { subscriptionInfo: {}, nextDateReset: "", usageBreakdownList: [{ resourceType: "G" }] },
    { usageBreakdownList: [{ resourceType: "H", freeTrialInfo: "x" }] },
    { usageBreakdownList: "not a list" },
  ];
  for (const data of QUOTA) {
    cases.push({
      kind: "quota",
      data,
      expected: capture(() => JSON.parse(JSON.stringify(kiroUsage.parseKiroQuotaData(data)))),
    });
  }

  return cases;
};

const cases = buildCases();
console.warn = warn;

const responses = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "usage-models-core", "--example", "emit_usage_models"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(cases),
      env: { ...process.env, CARGO_TARGET_DIR: "/tmp/rt-target", CARGO_INCREMENTAL: "0" },
    }
  )
);

let fail = 0;
let checked = 0;
const compares = new Set(["reset", "finite", "classify", "quota"]);
const eq = (name, rustValue, jsValue) => {
  checked++;
  const a = JSON.stringify(rustValue ?? null);
  const b = JSON.stringify(jsValue ?? null);
  if (a !== b) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${b.slice(0, 400)}\n  rust: ${a.slice(0, 400)}`);
  }
};

cases.forEach((c, i) => {
  const label = `${c.kind} ${JSON.stringify(c.value ?? c.text ?? c.data ?? c.profile ?? c.config ?? "")}`;
  if (compares.has(c.kind)) {
    eq(label.slice(0, 140), responses.results[i], c.expected);
  } else {
    eq(label.slice(0, 140), responses.results[i], c.expected);
  }
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
