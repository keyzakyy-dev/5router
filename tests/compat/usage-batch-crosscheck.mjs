#!/usr/bin/env node
// Crosscheck for the six-module usage batch in `usage-report-core`:
// `commandcode`, `deeprelay`, `github`, `groq`, `opencode-go`, `opencode-zen`.
//
//   node tests/compat/usage-batch-crosscheck.mjs
//
// The oracle is the real handler in each source file, driven with
// `proxyAwareFetch` / `fetchWithTimeout` stubbed to a queue of canned responses.
// Nothing in the sources is edited: the probe copies have their import lines
// stripped and a stub header prepended, so the post-fetch shaping under test is
// the shipped code.
//
// `Date.now` is frozen around the groq cases — the source reads the clock inside
// `resetAtFromDuration`, and the Rust side takes the same instant as `nowMs`.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const NOW = 1_700_000_000_000;

const STUB = `
export const __stub = { queue: [] };
const take = () => (__stub.queue.length > 1 ? __stub.queue.shift() : __stub.queue[0]);
const proxyAwareFetch = async () => take();
const fetchWithTimeout = async () => take();
`;

function probe(file, header, exports = "") {
  const target = path.join(REPO, "open-sse/services/usage", ".probe-b-" + file + ".mjs");
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage", file), "utf8");
  fs.writeFileSync(
    target,
    header + source.replace(/^import [\s\S]*?from "[^"]*";\n/gm, "") + "\n" + exports + "\n"
  );
  return target;
}

const SHARED = `import { parseResetTime, toFiniteNumber } from "./shared.js";\n`;
const FILES = {
  commandcode: probe(
    "commandcode.js",
    STUB + SHARED + `const buildCommandCodeHeaders = () => ({});\n`,
    "export { normalizePlanId, qs, windowQuota };"
  ),
  deeprelay: probe(
    "deeprelay.js",
    STUB + SHARED,
    "export { spendQuota, authHeaders, centsToUsd, readErrorCode };"
  ),
  github: probe(
    "github.js",
    STUB + SHARED + `const PROVIDER_OAUTH = { github: {} };\nconst U = () => ({ url: "u" });\n`,
    "export { formatGitHubQuotaSnapshot };"
  ),
  groq: probe(
    "groq.js",
    STUB + SHARED + `const U = () => ({ url: "u" });\n`,
    "export { parseGroqDurationMs, resetAtFromDuration, buildRateLimitQuota };"
  ),
  "opencode-go": probe(
    "opencode-go.js",
    STUB + SHARED + `const U = () => ({ url: "u" });\n`,
    "export { parsePercent };"
  ),
  "opencode-zen": probe(
    "opencode-zen.js",
    STUB + SHARED + `const U = () => ({ url: "u" });\n`,
    "export { parsePercent };"
  ),
};

const mods = {};
try {
  for (const [name, file] of Object.entries(FILES)) {
    mods[name] = await import("file://" + file + "?t=" + Date.now());
  }
} finally {
  for (const file of Object.values(FILES)) if (fs.existsSync(file)) fs.unlinkSync(file);
}

const jsonResp = (body, status = 200, ok = status < 400) => ({
  ok, status,
  headers: { get: () => null },
  json: async () => JSON.parse(JSON.stringify(body)),
  text: async () => JSON.stringify(body),
});
const textResp = (text, status = 200, ok = status < 400) => ({
  ok, status,
  headers: { get: () => null },
  json: async () => JSON.parse(text),
  text: async () => text,
});
const headerResp = (headers, text = "") => ({
  ok: true, status: 200,
  headers: { get: (key) => (Object.hasOwn(headers, key) ? headers[key] : null) },
  json: async () => JSON.parse(text || "null"),
  text: async () => text,
});

const safeJson = async (resp) => {
  try { return await resp.json(); } catch { return null; }
};

const capture = async (fn) => {
  try {
    const value = await fn();
    return value === undefined ? { ok: null, undefinedResult: true } : { ok: value };
  } catch (error) {
    return { err: error.message };
  }
};
const drive = async (mod, fn, queue) => {
  mod.__stub.queue = queue;
  const value = await fn();
  mod.__stub.queue = [];
  return value;
};

const cases = [];

// --- commandcode ------------------------------------------------------------
{
  const m = mods.commandcode;
  // `"constructor"` / `"__proto__"` are `Object.prototype` keys, so the source
  // returns a function / the prototype object — not representable in JSON, so
  // those two are compared through the envelope's observable `plan` instead
  // (see the ccEnv scenarios below), not through this raw helper.
  for (const planId of [null, "", "   ", "go", " GO ", "GO-V1", "goat", "pro", "provider",
    "max", "ultra", "teams-pro", "individual-pro-v1", "toString", 5, true, {}, []]) {
    cases.push({ kind: "ccPlan", planId, expected: capture(() => m.normalizePlanId(planId)) });
  }
  for (const [route, params] of [
    ["/a", null], ["/a", {}], ["/a", { limits: "1" }], ["/a", { orgId: null }],
    ["/a", { orgId: undefined }], ["/a", { n: 0 }], ["/a", { e: "" }],
    ["/a", { q: "a b&c=d/é*" }], ["/a", { a: 1, b: "2" }],
  ]) {
    cases.push({
      kind: "ccQs", route, params: params === null ? null : params,
      // `undefined` cannot ride in JSON; drop it before handing the case over.
      rustParams: params && Object.fromEntries(Object.entries(params).filter(([, v]) => v !== undefined)),
      expected: capture(() => m.qs(route, params)),
    });
  }
  for (const win of [null, 0, "x", {}, { used: 0, cap: 0 }, { used: 50, cap: 200 },
    { used: 4 }, { cap: 4 }, { used: 0, cap: 5, resetAt: 0 },
    { used: 0, cap: 5, resetAt: 1700000000 }, { used: 30, cap: 10 },
    { used: "7", cap: "20" }, { used: -3, cap: 10 }, { used: 1, cap: 0 }]) {
    cases.push({ kind: "ccWindow", win, expected: capture(() => m.windowQuota(win)) });
  }

  const CC_ENV = [
    { apiKey: "k", whoami: jsonResp({ org: { id: "o" } }),
      credits: jsonResp({ credits: { monthlyCredits: 4, purchasedCredits: 2, freeCredits: 1 },
        windowLimits: { fiveHour: { used: 1, cap: 4, resetAt: 1700000000 },
          weekly: { used: 0, cap: 10 } } }),
      subs: jsonResp({ data: { planId: "go", currentPeriodEnd: 1800000000000 } }) },
    { apiKey: "", whoami: jsonResp({}), credits: jsonResp({}), subs: jsonResp({}) },
    { apiKey: null, whoami: jsonResp({}), credits: jsonResp({}), subs: jsonResp({}) },
    { apiKey: "k", whoami: textResp("nope", 401, false), credits: jsonResp({}), subs: jsonResp({}) },
    { apiKey: "k", whoami: textResp("x", 500, false), credits: jsonResp({}), subs: jsonResp({}) },
    { apiKey: "k", whoami: jsonResp({}), credits: textResp("x", 403, false), subs: jsonResp({}) },
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({}), subs: textResp("x", 500, false) },
    { apiKey: "k", whoami: jsonResp({}), credits: textResp("not json"), subs: jsonResp({}) },
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({}), subs: jsonResp({ data: { planId: "ultra" } }) },
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({ credits: { monthlyCredits: 999 } }),
      subs: jsonResp({ data: { planId: "constructor" } }) },
    // Prototype-key plan ids: the observably equal part is the `plan` string.
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({}), subs: jsonResp({ data: { planId: "__proto__" } }) },
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({}), subs: jsonResp({ data: { planId: "toString" } }) },
    { apiKey: "k", whoami: jsonResp({}), credits: jsonResp({ credits: { monthlyCredits: "5" } }),
      subs: jsonResp({ data: { planId: "goat", currentPeriodEnd: "2026-05-01T00:00:00Z" } }) },
  ];
  for (const scenario of CC_ENV) {
    const expected = await capture(() =>
      drive(m, () => m.getCommandCodeUsage(scenario.apiKey, null),
        [scenario.whoami, scenario.credits, scenario.subs])
    );
    cases.push({
      kind: "ccEnv", apiKey: scenario.apiKey,
      whoami: { ok: scenario.whoami.ok, status: scenario.whoami.status,
        json: scenario.whoami.ok ? await safeJson(scenario.whoami) : null },
      credits: { ok: scenario.credits.ok, status: scenario.credits.status,
        json: scenario.credits.ok ? await safeJson(scenario.credits) : null },
      subs: { ok: scenario.subs.ok, status: scenario.subs.status,
        json: scenario.subs.ok ? await safeJson(scenario.subs) : null },
      expected,
    });
  }
}

// --- deeprelay --------------------------------------------------------------
{
  const m = mods.deeprelay;
  for (const value of [null, 0, 445, 0.5, -1.5, "120", "abc", true, [], 100.49, 100.5]) {
    cases.push({ kind: "drCents", value, expected: capture(() => m.centsToUsd(value)) });
  }
  for (const apiKey of ["abc", "  padded  ", ""]) {
    cases.push({ kind: "drHeaders", apiKey, expected: capture(() => m.authHeaders(apiKey)) });
  }
  for (const body of [null, {}, { error: { code: "x" } }, { error: { code: "", type: "t" } },
    { error: { code: 0 } }, { code: "c" }, { error: "str" }, { error: { type: "insufficient_scope" } }]) {
    cases.push({ kind: "drCode", body, expected: capture(() => m.readErrorCode(body)) });
  }
  for (const body of [null, {}, { data: [] }, { data: "x" },
    { data: [{ cost_cents: 120.4, bucket_start: "2026-03-02T00:00:00Z" },
      { cost_cents: 80, bucket_start: "2026-03-01T00:00:00Z" }, null, 5, "x",
      { cost_cents: "abc" }] },
    { data: [{ cost_cents: 1 }] }, { data: [{ cost_cents: -50, bucket_start: "b" }] }]) {
    cases.push({ kind: "drSpend", body, expected: capture(() => m.spendQuota(body)) });
  }

  const DR_ENV = [
    { apiKey: "k", balance: jsonResp({ balance_cents: 445, balance_dollars: 4.45, burn_cents_per_hour: 0 }),
      usage: jsonResp({ data: [] }) },
    { apiKey: "k", balance: jsonResp({ balance_dollars: 0, burn_cents_per_hour: 250 }),
      usage: jsonResp({ data: [] }) },
    { apiKey: "k", balance: jsonResp({ balance_cents: 1234, burn_cents_per_hour: "12" }),
      usage: jsonResp({ data: [{ cost_cents: 100 }, { cost_cents: 250, bucket_start: "2026-01-01" }] }) },
    { apiKey: "k", balance: jsonResp({ balance_dollars: null, burn_cents_per_hour: -5 }),
      usage: textResp("nope", 500, false) },
    { apiKey: "", balance: jsonResp({}), usage: jsonResp({}) },
    { apiKey: "k", balance: textResp("x", 401, false), usage: jsonResp({}) },
    { apiKey: "k", balance: jsonResp({ error: { code: "insufficient_scope" } }, 403, false),
      usage: jsonResp({}) },
    { apiKey: "k", balance: jsonResp({}, 403, false), usage: jsonResp({}) },
    { apiKey: "k", balance: textResp("bad gateway", 502, false), usage: jsonResp({}) },
    { apiKey: "k", balance: textResp("null"), usage: jsonResp({}) },
  ];
  for (const scenario of DR_ENV) {
    const expected = await capture(() =>
      drive(m, () => m.getDeepRelayUsage(scenario.apiKey, null), [scenario.balance, scenario.usage])
    );
    const bodyOf = safeJson;
    const textOf = async (resp) => { try { return await resp.text(); } catch { return ""; } };
    cases.push({
      kind: "drEnv", apiKey: scenario.apiKey,
      ok: scenario.balance.ok, status: scenario.balance.status,
      // The source reads the body on success and on 403 (`readErrorCode`),
      // and the text only on the generic error path.
      body: scenario.balance.ok || scenario.balance.status === 403
        ? await bodyOf(scenario.balance) : null,
      text: scenario.balance.ok || scenario.balance.status === 403
        ? null : await textOf(scenario.balance),
      // `spendQuota` runs on the SECOND response only when the balance succeeded.
      spend: scenario.balance.ok && scenario.usage.ok
        ? m.spendQuota(await bodyOf(scenario.usage)) : null,
      expected,
    });
  }
}

// --- github -----------------------------------------------------------------
{
  const m = mods.github;
  for (const quota of [null, false, {}, { entitlement: 300, remaining: 120, unlimited: false },
    { entitlement: "10", remaining: "4" }, { entitlement: 10 },
    { unlimited: "yes" }, { unlimited: 0 }, { entitlement: 0, remaining: 0, unlimited: true }]) {
    cases.push({ kind: "ghSnap", quota, expected: capture(() => m.formatGitHubQuotaSnapshot(quota)) });
  }
  const GH_ENV = [
    { token: null, resp: jsonResp({}) },
    { token: "", resp: jsonResp({}) },
    { token: "t", resp: textResp("nope", 401, false) },
    { token: "t", resp: jsonResp({
      copilot_plan: "individual",
      quota_reset_date: "2026-01-01T00:00:00Z",
      quota_snapshots: {
        chat: { entitlement: 300, remaining: 200, unlimited: false },
        completions: { entitlement: 2000, remaining: 1500 },
        premium_interactions: { entitlement: 50, remaining: 50 },
      },
    }) },
    { token: "t", resp: jsonResp({ quota_snapshots: { chat: null }, quota_reset_date: 1700000000 }) },
    { token: "t", resp: jsonResp({
      access_type_sku: "copilot_free",
      limited_user_reset_date: "2026-02-01",
      monthly_quotas: { chat: 50, completions: 2000 },
      limited_user_quotas: { chat: "12" },
    }) },
    { token: "t", resp: jsonResp({ limited_user_quotas: { chat: 3 } }) },
    { token: "t", resp: jsonResp({ copilot_plan: "", access_type_sku: "sku" }) },
    { token: "t", resp: jsonResp({ monthly_quotas: { chat: 1 }, copilot_plan: "p" }) },
    { token: "t", resp: jsonResp({ x: 1 }) },
    { token: "t", resp: jsonResp(5) },
    { token: "t", resp: textResp("null") },
  ];
  for (const scenario of GH_ENV) {
    const expected = await capture(() =>
      drive(m, () => m.getGitHubUsage(scenario.token, null, null), [scenario.resp])
    );
    cases.push({
      kind: "ghEnv", accessToken: scenario.token,
      ok: scenario.resp.ok,
      data: scenario.resp.ok ? await safeJson(scenario.resp) : null,
      text: scenario.resp.ok ? null : await scenario.resp.text(),
      expected,
    });
  }
}

// --- groq -------------------------------------------------------------------
{
  const m = mods.groq;
  const realNow = Date.now;
  Date.now = () => NOW;
  try {
    for (const value of [null, "", "   ", "7.66s", "2m59.56s", "1h", "2ms", "250ms",
      "1h2m3s", "0s", "12", "1.m", "abc", "n/a 3s", ".5s", "1.5h30m"]) {
      cases.push({ kind: "gqMs", value, expected: capture(() => m.parseGroqDurationMs(value)) });
    }
    const GQ_ENV = [
      { apiKey: null, resp: headerResp({}) },
      { apiKey: "   ", resp: headerResp({}) },
      { apiKey: "k", resp: textResp("x", 403, false) },
      { apiKey: "k", resp: textResp("boom", 500, false) },
      { apiKey: "k", resp: headerResp({}) },
      { apiKey: "k", resp: headerResp({
        "x-ratelimit-limit-requests": "1000",
        "x-ratelimit-remaining-requests": "999",
        "x-ratelimit-reset-requests": "1m",
        "x-ratelimit-limit-tokens": "8000",
        "x-ratelimit-remaining-tokens": "7999",
      }) },
      { apiKey: "k", resp: headerResp({
        "x-ratelimit-limit-tokens": "10", "x-ratelimit-remaining-tokens": "0",
        "x-ratelimit-reset-tokens": "junk",
      }) },
      { apiKey: "k", resp: headerResp({
        "x-ratelimit-limit-requests": "x", "x-ratelimit-remaining-requests": "1",
        "x-ratelimit-limit-tokens": "5", "x-ratelimit-remaining-tokens": "9",
      }) },
      { apiKey: "k", resp: headerResp({
        "x-ratelimit-limit-requests": "", "x-ratelimit-remaining-requests": "",
        "x-ratelimit-limit-tokens": "100", "x-ratelimit-remaining-tokens": "40",
        "x-ratelimit-reset-tokens": "2m59.56s",
      }) },
      { apiKey: "k", resp: headerResp({
        "x-ratelimit-limit-requests": "100", "x-ratelimit-remaining-requests": "1",
        "x-ratelimit-reset-requests": "2ms",
      }) },
    ];
    for (const scenario of GQ_ENV) {
      const expected = await capture(() =>
        drive(m, () => m.getGroqUsage(scenario.apiKey, null), [scenario.resp])
      );
      const headers = {};
      if (scenario.resp.status === 200) {
        for (const key of ["x-ratelimit-limit-requests", "x-ratelimit-remaining-requests",
          "x-ratelimit-reset-requests", "x-ratelimit-limit-tokens",
          "x-ratelimit-remaining-tokens", "x-ratelimit-reset-tokens"]) {
          const found = scenario.resp.headers.get(key);
          if (found !== null) headers[key] = found;
        }
      }
      cases.push({
        kind: "gqEnv", apiKey: scenario.apiKey, headers,
        ok: scenario.resp.ok, status: scenario.resp.status,
        text: scenario.resp.ok ? null : await scenario.resp.text(),
        nowMs: NOW,
        expected,
      });
    }
  } finally {
    Date.now = realNow;
  }
}

// Direct cases for the two quota builders the envelopes call.
for (const [headers, limitKey, remainingKey, resetKey] of [
  [{}, "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "x-ratelimit-limit-requests": "1000" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "x-ratelimit-limit-requests": "1000", "x-ratelimit-remaining-requests": "999",
    "x-ratelimit-reset-requests": "1m" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "x-ratelimit-limit-requests": "", "x-ratelimit-remaining-requests": "",
    "x-ratelimit-reset-requests": "0s" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "x-ratelimit-limit-requests": "5", "x-ratelimit-remaining-requests": "9" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "x-ratelimit-limit-requests": "x", "x-ratelimit-remaining-requests": "1" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
  [{ "X-Ratelimit-Limit-Requests": "10", "X-Ratelimit-Remaining-Requests": "4" },
    "x-ratelimit-limit-requests", "x-ratelimit-remaining-requests", "x-ratelimit-reset-requests"],
]) {
  // Real `Headers.get` is case-insensitive, so the oracle stub must be too.
  const lower = Object.fromEntries(Object.entries(headers).map(([k, v]) => [k.toLowerCase(), v]));
  const hdrs = { get: (key) => (Object.hasOwn(lower, key.toLowerCase()) ? lower[key.toLowerCase()] : null) };
  const realNow = Date.now;
  Date.now = () => NOW;
  let expected;
  try {
    expected = await capture(() => mods.groq.buildRateLimitQuota(hdrs, limitKey, remainingKey, resetKey));
  } finally {
    Date.now = realNow;
  }
  cases.push({ kind: "gqQuota", headers, limitKey, remainingKey, resetKey, nowMs: NOW, expected });
}

for (const usage of [null, {}, { rolling: { percent: 12, resetsAt: 1700000000 }, weekly: { percent: "-5" },
  monthly: { percent: 250 } }, { rolling: null }, { rolling: [] }, { rolling: { percent: "7.5" } }]) {
  cases.push({
    kind: "ocQuotas",
    usage,
    expected: capture(() => {
      const quotas = {};
      for (const [period, name] of Object.entries({ rolling: "Rolling", weekly: "Weekly", monthly: "Monthly" })) {
        const quota = usage?.[period];
        if (!quota || typeof quota !== "object") continue;
        const percent = mods["opencode-go"].parsePercent(quota.percent);
        if (percent === null) continue;
        const used = Math.max(0, Math.min(100, percent));
        quotas[name] = {
          used, total: 100, remaining: 100 - used, remainingPercentage: 100 - used,
          resetAt: usage[period].resetsAt ? new Date(Number(usage[period].resetsAt) * 1000).toISOString() : null,
          unlimited: false,
        };
      }
      return quotas;
    }),
  });
}

// --- opencode-go / opencode-zen --------------------------------------------
for (const flavor of ["go", "zen"]) {
  const m = mods[`opencode-${flavor}`];
  const handler = flavor === "go" ? "getOpenCodeGoUsage" : "getOpenCodeZenUsage";
  if (flavor === "go") {
    for (const value of [null, 25, "25", " 25 ", "1e2", "", "   ", "abc", true, {},
      [], Number.POSITIVE_INFINITY]) {
      cases.push({ kind: "ocPct", value, expected: capture(() => m.parsePercent(value)) });
    }
  }
  const OC_ENV = [
    { apiKey: " ", resp: jsonResp({}) },
    { apiKey: "k", resp: textResp("x", 401, false) },
    { apiKey: "k", resp: jsonResp({ error: { type: "EntitlementError" } }, 403, false) },
    { apiKey: "k", resp: jsonResp({ error: { type: "Other" } }, 403, false) },
    { apiKey: "k", resp: textResp("x", 500, false) },
    { apiKey: "k", resp: textResp("null") },
    { apiKey: "k", resp: jsonResp({ usage: "x" }) },
    { apiKey: "k", resp: jsonResp({ usage: {} }) },
    { apiKey: "k", resp: jsonResp({ usage: {
      rolling: { percent: 12, resetsAt: 1700000000 },
      weekly: { percent: "-5" },
      monthly: { percent: 250 },
    } }) },
    { apiKey: "k", resp: jsonResp({ usage: {
      rolling: null, weekly: "not-an-object", monthly: { percent: null } } }) },
    { apiKey: "k", resp: jsonResp({ usage: { rolling: { percent: 0 } } }) },
  ];
  for (const scenario of OC_ENV) {
    const expected = await capture(() =>
      drive(m, () => m[handler](scenario.apiKey, null), [scenario.resp])
    );
    const data = scenario.resp.ok ? await safeJson(scenario.resp) : null;
    const errorBody = scenario.resp.status === 403 ? await safeJson(scenario.resp) : null;
    cases.push({
      kind: "ocEnv", flavor, apiKey: scenario.apiKey,
      ok: scenario.resp.ok, status: scenario.resp.status,
      errorBody, data, expected,
    });
  }
}

// The Rust side needs `params` without `undefined` (JSON cannot carry it).
for (const c of cases) if (c.kind === "ccQs" && c.rustParams) c.params = c.rustParams;
// `capture` is async so the cases could be built in plain top-level order.
for (const c of cases) c.expected = await c.expected;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "usage-report-core", "--example", "emit_usage_report"],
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
  const label = `${c.kind} ${JSON.stringify(c.value ?? c.win ?? c.planId ?? c.body ?? c.apiKey ?? c.flavor)}`;
  eq(label.slice(0, 140), rust.results[i], c.expected);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
