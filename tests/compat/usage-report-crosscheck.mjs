#!/usr/bin/env node
// Crosscheck for `usage-report-core` against the live
// `usage/opendesign.js`, `usage/antigravity-weekly.js` and `usage/google.js`.
//
//   node tests/compat/usage-report-crosscheck.mjs
//
// `parseWeeklyQuotaSummary` is exported; the opendesign helpers are
// module-private, so that oracle is a *copy* of the source with the two
// transport imports stubbed and the helpers exported. The copy is written beside
// the original, loaded, and deleted immediately.
//
// The two `google.js` transforms are inline in `getGeminiUsage` /
// `getAntigravityUsage`; their expected values are produced by copies of those
// exact expressions, and this script compares every input the source can see.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const PROBE = path.join(REPO, "open-sse/services/usage/.od-crosscheck.probe.mjs");
let od;
try {
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage/opendesign.js"), "utf8");
  const transformed = source
    .replace(/^import \{ proxyAwareFetch \}.*$/m, "const proxyAwareFetch = () => {};")
    .replace(
      /^import \{ parseResetTime, toFiniteNumber \}.*$/m,
      `import { parseResetTime, toFiniteNumber } from "./shared.js";`
    );
  fs.writeFileSync(
    PROBE,
    transformed +
      "\nexport { authHeaders, workspaceMatches, parseCredits, remainingPercentOf, windowQuota, planQuotas, balanceQuota, describeFailure };\n"
  );
  od = await import("file://" + PROBE + "?t=" + Date.now());
} finally {
  if (fs.existsSync(PROBE)) fs.unlinkSync(PROBE);
}

const weekly = await import(path.join(REPO, "open-sse/services/usage/antigravity-weekly.js"));

// `codebuddy-cn.js`, `deepseek.js` and `zed.js` probes.
const CB_PROBE = makeProbe(
  "open-sse/services/usage", "codebuddy-cn.js",
  `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst proxyAwareFetch = () => {};\nconst PROVIDERS = {}; const U = () => ({});\n`,
  null, "export { num, refillCadence };"
);
const DS_PROBE = makeProbe(
  "open-sse/services/usage", "deepseek.js",
  `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst proxyAwareFetch = () => {};\n`,
  null, "export { parseBalanceInfos };"
);
const ZD_PROBE = makeProbe(
  "open-sse/services/usage", "zed.js",
  `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst proxyAwareFetch = () => {};\n`,
  null, "export { makeZedQuotaRow, usageBucketLimit };"
);
let cbx, dsx, zdx;
try {
  cbx = await import("file://" + CB_PROBE + "?t=" + Date.now());
  dsx = await import("file://" + DS_PROBE + "?t=" + Date.now());
  zdx = await import("file://" + ZD_PROBE + "?t=" + Date.now());
} finally {
  for (const f of [CB_PROBE, DS_PROBE, ZD_PROBE]) if (fs.existsSync(f)) fs.unlinkSync(f);
}

// `minimax.js` and `cursor.js` shaping helpers are module-private.
function makeProbe(dir, file, headerImports, replaceRules, exports) {
  const probe = path.join(REPO, dir, ".probe-" + file + ".mjs");
  const source = fs.readFileSync(path.join(REPO, dir, file), "utf8");
  let body = source.replace(/^import [\s\S]*?from "[^"]*";\n/gm, "");
  fs.writeFileSync(probe, headerImports + body + "\n" + exports + "\n");
  return probe;
}

const MINIMAX_PROBE = makeProbe(
  "open-sse/services/usage",
  "minimax.js",
  `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst U = () => ({ urls: {} });\nconst proxyAwareFetch = () => {};\n`,
  null,
  "export { getMiniMaxField, getMiniMaxModelName, formatMiniMaxQuotaName, getMiniMaxProvidedPercent, getMiniMaxSessionTotal, getMiniMaxWeeklyTotal, hasMiniMaxQuota, getMiniMaxResetAt, buildMiniMaxQuota, providedPercentage, addMiniMaxQuota };"
);
const CURSOR_PROBE = makeProbe(
  "open-sse/services/usage",
  "cursor.js",
  `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst U = () => ({});\nconst proxyAwareFetch = () => {};\n`,
  null,
  "export { centsToUsd, remainingFromPercentUsed, addPlanSpendQuotas, addOnDemandQuota, addAuthUsageQuotas };"
);
let mm, cu;
try {
  mm = await import("file://" + MINIMAX_PROBE + "?t=" + Date.now());
  cu = await import("file://" + CURSOR_PROBE + "?t=" + Date.now());
} finally {
  for (const f of [MINIMAX_PROBE, CURSOR_PROBE]) if (fs.existsSync(f)) fs.unlinkSync(f);
}

// `grok-cli.js`'s shaping helpers are module-private too.
const GROK_PROBE = path.join(REPO, "open-sse/services/usage/.grok-crosscheck.probe.mjs");
let grokCli;
try {
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage/grok-cli.js"), "utf8");
  const header = [
    `import { parseResetTime, toFiniteNumber } from "./shared.js";`,
    "const proxyAwareFetch = () => {};",
    "const GROK_CLI_CLIENT_IDENTIFIER = 'ci', GROK_CLI_USER_AGENT = 'ua', GROK_CLI_VERSION = 'v';",
    "const decodeGrokCreditsFrame = () => null;",
    "",
  ].join("\n");
  fs.writeFileSync(
    GROK_PROBE,
    source
      .replace(/^import \{ proxyAwareFetch \}.*?from "\.\/grokCliQuotaFrame\.js";\n/ms, header)
      .replace(/const USAGE = U\("grok-cli"\);/, "const USAGE = {};") +
      "\nexport { unwrapVal, makeQuota, subscriptionTier, resolvePlan, planFromAccessToken, quotasFromGrpcCredits };\n"
  );
  grokCli = await import("file://" + GROK_PROBE + "?t=" + Date.now());
} finally {
  if (fs.existsSync(GROK_PROBE)) fs.unlinkSync(GROK_PROBE);
}

// `codex.js`'s shaping helpers are module-private; the oracle is a copy with the
// transport imports stubbed and the helpers exported.
const CODEX_PROBE = path.join(REPO, "open-sse/services/usage/.codex-crosscheck.probe.mjs");
let codex;
try {
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage/codex.js"), "utf8");
  fs.writeFileSync(
    CODEX_PROBE,
    source
      .replace(/^import \{ proxyAwareFetch \}.*$/m, "const proxyAwareFetch = () => {};")
      .replace(/^import \{ U, parseResetTime, toFiniteNumber \}.*$/m, `import { parseResetTime, toFiniteNumber } from "./shared.js";`)
      .replace(/const CODEX_CONFIG = \{[\s\S]*?\};/, "const CODEX_CONFIG = {};") +
      "\nexport { toIsoDate, errorMessage, getCodexAccountId, getCodexRateLimitBody, formatCodexWindow, appendCodexQuotaWindows, getCodexReviewRateLimit, getCodexSparkRateLimit };\n"
  );
  codex = await import("file://" + CODEX_PROBE + "?t=" + Date.now());
} finally {
  if (fs.existsSync(CODEX_PROBE)) fs.unlinkSync(CODEX_PROBE);
}

// `addUtcMonths` / `nextMonthlyResetFromSignup` are module-private; the oracle is
// a copy of `misc.js` with the transport imports stubbed and the two helpers
// exported, written beside the original and deleted immediately.
const MISC_PROBE = path.join(REPO, "open-sse/services/usage/.misc-crosscheck.probe.mjs");
let misc;
try {
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage/misc.js"), "utf8");
  fs.writeFileSync(
    MISC_PROBE,
    source
      .replace(/^import \{ proxyAwareFetch \}.*$/m, `const proxyAwareFetch = async (url) => {
  if (url.includes("/api/balance")) return __mk(__stub.balance);
  if (url.includes("/api/me")) return __mk(__stub.me);
  return __mk(__stub.usage);
};`)
      .replace(/^import \{ U \}.*$/m, "const U = () => ({});") +
      "\nexport { addUtcMonths, nextMonthlyResetFromSignup };\n" +
      // `ratioQuota` is nested inside `getOllamaUsage`; copy its exact source
      // text to top level (it closes over nothing).
      (source.match(/function ratioQuota\(usageRatio, resetAt = null\) \{[\s\S]*?\n    \}/) || [""])[0]
        .replace(/^function ratioQuota/, "export function ratioQuotaForTest") + "\n" +
      // Drive the real `getOllamaUsage` with canned response bodies.
      `export const __stub = { usage: null, me: null, balance: null };
const __mk = (r) => r && { ok: true, status: 200, json: async () => r, text: async () => "" };
const __realFetch = proxyAwareFetch;
export async function getOllamaUsageWith(usage, me, balance) {
  __stub.usage = usage; __stub.me = me; __stub.balance = balance;
  return getOllamaUsage("k", {}, null);
}
`
  );
  misc = await import("file://" + MISC_PROBE + "?t=" + Date.now());
} finally {
  if (fs.existsSync(MISC_PROBE)) fs.unlinkSync(MISC_PROBE);
}

const capture = (fn) => {
  try {
    const value = fn();
    // JSON cannot carry `undefined`; record it explicitly so a Rust `null` for
    // an undefined argument is not confused with a JS `undefined` result.
    return value === undefined ? { ok: null, undefinedResult: true } : { ok: value };
  } catch (error) {
    return { err: error.message };
  }
};

const cases = [];

const CREDITS = [
  "0", "12", " 12 ", "", "  ", "12.5", "-1", "1e3", "0x10", null, undefined,
  5, -5, 5.5, Number.MAX_SAFE_INTEGER, Number.MAX_SAFE_INTEGER + 2, true, [],
  {}, "٠١٢", "999999999999999999999999", "007",
];
for (const value of CREDITS) {
  cases.push({ kind: "credits", value, expected: capture(() => od.parseCredits(value)?.toString() ?? null) });
}

const PCT = [
  ["0", "100"], ["50", "100"], ["100", "100"], ["150", "100"], ["0", "0"], ["5", "-1"],
  ["1", "9007199254740992"], ["999999999999999999999", "1000000000000000000000"],
  ["0", "1"], ["1", "1"], ["3", "7"], ["2", "3"],
];
for (const [used, limit] of PCT) {
  cases.push({
    kind: "pct",
    used,
    limit,
    expected: capture(() => od.remainingPercentOf(BigInt(used), BigInt(limit))),
  });
}

const W = (usedCredits, limitCredits, resetsAt) => ({ usedCredits, limitCredits, resetsAt });
const WINDOWS = [
  null, undefined, {}, W("0", "100", "2026-01-01T00:00:00Z"), W("50", "100", 1700000000),
  W("0", "0"), W("abc", "100"), W("10", null), W("1", "3"), W(5, 10, null),
  W("-1", "100"), W("1.5", "3"), W("999999999999999999999999", "1000000000000000000000000"),
  "not an object",
];
for (const window of WINDOWS) {
  cases.push({ kind: "window", window, expected: capture(() => od.windowQuota(window)) });
}

const PREFLIGHTS = [
  { codingPlan: { eligible: false, windows: [{ durationSeconds: 18000, usedCredits: "1", limitCredits: "2" }] } },
  { codingPlan: { windows: [] } },
  {},
  { codingPlan: { windows: [
    { durationSeconds: 18000, usedCredits: "50", limitCredits: "100" },
    { durationSeconds: 604800, usedCredits: "10", limitCredits: "100" },
  ] } },
  { codingPlan: { windows: [{ durationSeconds: "604800", usedCredits: "10", limitCredits: "100" }] } },
  { codingPlan: { windows: [
    { durationSeconds: 3600, usedCredits: "1", limitCredits: "2" },
    { durationSeconds: 18000, usedCredits: "1", limitCredits: "2" },
  ] } },
  { codingPlan: { windows: [{ durationSeconds: 18000, usedCredits: "1", limitCredits: "0" }] } },
];
for (const preflight of PREFLIGHTS) {
  cases.push({ kind: "plan", preflight, expected: capture(() => od.planQuotas(preflight)) });
}

const BALANCES = [
  null, {}, { balanceUsd: "0" }, { balanceUsd: "95.50" }, { balanceUsd: " 12.345 " },
  { balanceUsd: "" }, { balanceUsd: "  " }, { balanceUsd: "-1" }, { balanceUsd: 5 },
  { balanceUsd: "abc" }, { balanceUsd: "1e3" }, { balanceUsd: "0.005" },
];
for (const body of BALANCES) {
  cases.push({ kind: "balance", body, expected: capture(() => od.balanceQuota(body)) });
}

const WORKSPACE = [
  [null, "w"], [{}, "w"], [{ workspaceId: "w" }, "w"], [{ workspaceId: " w " }, "w"],
  [{ workspaceId: "x" }, "w"], [{ workspaceId: 5 }, "w"], [{ workspaceId: "" }, ""],
];
for (const [body, workspaceId] of WORKSPACE) {
  cases.push({ kind: "wsmatch", body, workspaceId, expected: capture(() => od.workspaceMatches(body, workspaceId)) });
}

const AUTH = [
  [" key ", "w"], [" key ", null], [" k ", ""], ["k", undefined], ["  ", "w"],
];
for (const [controlKey, workspaceId] of AUTH) {
  cases.push({ kind: "auth", controlKey, workspaceId, expected: capture(() => od.authHeaders(controlKey, workspaceId)) });
}

for (const [label, error] of [["L", "E"], ["Label", "boom"]]) {
  cases.push({ kind: "describe", label, error, expected: capture(() => od.describeFailure(label, error)) });
}

// --- antigravity-weekly ----------------------------------------------------
const G = (displayName, buckets) => ({ displayName, buckets });
const WEEKLY = [
  null, undefined, 5, "x", [], {},
  { groups: [] }, { quotaSummary: { groups: [] } }, { groups: "x" },
  { groups: [null, 5] },
  { groups: [G("Gemini 4 Argon", [{ window: "weekly", remainingFraction: 0.5, resetTime: 1700000000 }])] },
  { groups: [G("Gemini", [{ window: "5h", remainingFraction: 0.25 }])] },
  { groups: [G("Claude", [{ bucketId: "x-weekly", displayName: "Weekly", remainingFraction: 1 }])] },
  { groups: [G("GPT", [{ window: "daily", remainingFraction: 0.5 }])] },
  { groups: [G("Gemini", [{ window: "weekly", disabled: true, remainingFraction: 1 }])] },
  { groups: [G("Gemini", [{ window: "5h", disabled: true, remainingFraction: 1 }])] },
  { groups: [G("Gemini", [{ window: "weekly", remainingFraction: "abc" }])] },
  { groups: [G("Gemini", [
    { window: "weekly", remainingFraction: 0.5 },
    { window: "weekly", remainingFraction: 0.9 },
  ])] },
  { groups: [
    G("Gemini", [{ window: "weekly", remainingFraction: 0.5 }]),
    G("Claude", [{ window: "weekly", remainingFraction: 0.9 }]),
  ] },
  { groups: [G("Argon Gemini", [{ window: "weekly", remainingFraction: 0.5 }])] },
  { groups: [G("image gemini", [{ window: "weekly", remainingFraction: 0.5 }])] },
  { groups: [G("", [{ window: "weekly", remainingFraction: 0.5 }])] },
  { groups: [G("Gemini", [null, 5, { window: "weekly", remainingFraction: 0.5 }])] },
  { groups: [G("Gemini", [{ window: null, bucketId: null, displayName: null, remainingFraction: 0.5 }])] },
  { groups: [G("Gemini", [{ window: "WEEKLY", remainingFraction: 0.5 }])] },
  { quotaSummary: { groups: [G("Gemini", [{ window: "5h", remainingFraction: 0.75 }])] } },
];
for (const data of WEEKLY) {
  cases.push({
    kind: "weekly",
    data,
    expected: capture(() => JSON.parse(JSON.stringify(weekly.parseWeeklyQuotaSummary(data)))),
  });
}

// --- google.js inline transforms -------------------------------------------
const geminiQuota = (bucket) => {
  const remainingFraction = Number(bucket.remainingFraction) || 0;
  const total = 1000;
  const remaining = Math.round(total * remainingFraction);
  const used = Math.max(0, total - remaining);
  return { used, total, remaining, remainingPercentage: remainingFraction * 100 };
};
const antigravityQuota = (info, modelKey) => {
  const remainingFraction = info.quotaInfo.remainingFraction || 0;
  const remainingPercentage = remainingFraction * 100;
  const total = 1000;
  const remaining = Math.round(total * remainingFraction);
  const used = total - remaining;
  return { used, total, remainingPercentage, displayName: info.displayName || modelKey };
};
const FRACTIONS = [0, 0.5, 1, 1.5, -0.1, "0.25", "abc", null, undefined, 0.0004, 0.0006, "0.0004"];
for (const fraction of FRACTIONS) {
  cases.push({
    kind: "gemini",
    remainingFraction: fraction,
    expected: capture(() => geminiQuota({ remainingFraction: fraction })),
  });
  cases.push({
    kind: "anti",
    remainingFraction: fraction,
    modelKey: "m",
    expected: capture(() => antigravityQuota({ quotaInfo: { remainingFraction: fraction } }, "m")),
  });
}
for (const [fraction, displayName] of [[0.5, "Shown"], [0.5, ""], [0.5, null]]) {
  cases.push({
    kind: "anti",
    remainingFraction: fraction,
    displayName,
    modelKey: "fallback",
    expected: capture(() => antigravityQuota({ quotaInfo: { remainingFraction: fraction }, displayName }, "fallback")),
  });
}

// --- misc.js UTC month helpers ---------------------------------------------
const ADD_MONTHS = [
  ["2026-01-31T10:20:30Z", 1], ["2026-01-31T10:20:30Z", 2], ["2026-01-31T10:20:30Z", 3],
  ["2026-03-31T00:00:00Z", -1], ["2024-01-31T12:00:00Z", 1], ["2024-02-29T12:00:00Z", 12],
  ["2026-01-15T00:00:00Z", 12], ["2026-12-15T00:00:00Z", 1], ["2026-01-15T00:00:00Z", -1],
  ["2026-01-15T00:00:00Z", 0], ["2026-01-15T00:00:00Z", 13], ["2026-01-31T23:59:59Z", 1],
  ["2026-08-31T00:00:00Z", 1], ["2025-12-31T00:00:00Z", 2], ["2026-01-15T00:00:00Z", 120],
  ["2026-01-15T00:00:00Z", -120], ["2100-01-31T00:00:00Z", 1], ["2028-02-29T00:00:00Z", 1],
];
for (const [iso, months] of ADD_MONTHS) {
  cases.push({
    kind: "addMonths",
    dateMs: Date.parse(iso),
    months,
    expected: capture(() => misc.addUtcMonths(new Date(iso), months).toISOString()),
  });
}

const NEXT_RESET = [
  ["2026-01-15T00:00:00Z", "2026-01-20T00:00:00Z"],
  ["2026-01-15T00:00:00Z", "2026-01-15T00:00:00Z"],
  ["2026-01-31T00:00:00Z", "2026-02-15T00:00:00Z"],
  ["2026-01-31T00:00:00Z", "2026-03-15T00:00:00Z"],
  ["2026-01-15T00:00:00Z", "2027-05-20T00:00:00Z"],
  ["2024-02-29T00:00:00Z", "2024-03-01T00:00:00Z"],
  ["2026-01-15T00:00:00Z", "2025-01-20T00:00:00Z"],
  ["1970-01-01T00:00:00Z", "2026-01-20T00:00:00Z"],
  ["2026-12-15T00:00:00Z", "2027-01-01T00:00:00Z"],
  ["2026-01-31T23:59:59Z", "2026-02-28T23:59:58Z"],
  ["2026-01-31T00:00:00Z", "2026-02-28T00:00:00Z"],
];
for (const [createdAt, now] of NEXT_RESET) {
  cases.push({
    kind: "nextReset",
    createdAtMs: Date.parse(createdAt),
    nowMs: Date.parse(now),
    expected: capture(() => misc.nextMonthlyResetFromSignup(createdAt, new Date(now)) ?? null),
  });
}
// An unparseable createdAt is `null` in the source.
cases.push({
  kind: "nextReset",
  createdAtMs: null,
  nowMs: Date.parse("2026-01-20T00:00:00Z"),
  expected: capture(() => misc.nextMonthlyResetFromSignup("bogus", new Date("2026-01-20T00:00:00Z")) ?? null),
});

// --- codex.js shaping helpers ----------------------------------------------
const push = (kind, key, value, expected) => cases.push({ kind, [key]: value, expected });

for (const value of [null, undefined, 0, "", 1700000000, 1700000000000, 1e12, -1,
  "2026-01-15T10:00:00Z", "2026-01-15", "bogus", true, [], {}, 1e15]) {
  push("cxIso", "value", value, capture(() => codex.toIsoDate(value)));
}
for (const [value, fallback] of [[null, "fb"], ["", "fb"], ["s", "fb"], [{ message: "m" }, "fb"],
  [{ message: 5 }, "fb"], [{ a: 1 }, "fb"], [5, "fb"], [0, "fb"], [false, "fb"]]) {
  push("cxErr", "value", value, capture(() => codex.errorMessage(value, fallback)));
  cases[cases.length - 1].fallback = fallback;
}
for (const psd of [null, undefined, {}, { workspaceId: "w" }, { accountId: "a" },
  { chatgptAccountId: "c" }, { workspaceId: "", accountId: "a" },
  { workspaceId: "w", accountId: "a" }]) {
  push("cxAcc", "psd", psd, capture(() => codex.getCodexAccountId(psd)));
}
for (const snapshot of [null, undefined, 5, "x", [], {}, { rate_limit: {} },
  { rate_limit: "x" }, { rate_limit: { a: 1 } }, { a: 1 }]) {
  push("cxBody", "snapshot", snapshot, capture(() => codex.getCodexRateLimitBody(snapshot)));
}
for (const window of [null, undefined, {}, { used_percent: 0 }, { used_percent: 50 },
  { used_percent: 150 }, { percent_used: -5 }, { used_percent: "25" },
  { used_percent: "abc" }, { used_percent: 10, reset_at: 1700000000 },
  { used_percent: 10, resets_at: "2026-01-15T10:00:00Z" },
  { used_percent: 10, resetAt: null }]) {
  push("cxWin", "window", window, capture(() => codex.formatCodexWindow(window)));
}
for (const [snapshot, prefix] of [
  [null, ""], [{}, ""], [{ primary_window: { used_percent: 10 } }, ""],
  [{ primary_window: { used_percent: 10 }, secondary_window: { used_percent: 20 } }, ""],
  [{ primary: { used_percent: 5 } }, "review"],
  [{ rate_limit: { primary: { used_percent: 7 } } }, "spark"],
  [{ primary_window: null, secondary: { used_percent: 9 } }, ""],
]) {
  cases.push({
    kind: "cxAppend",
    snapshot,
    prefix,
    expected: capture(() => {
      const q = {};
      const added = codex.appendCodexQuotaWindows(q, prefix, snapshot);
      return { added, q };
    }),
  });
}
const reviewEntry = (entry) => ({ additional_rate_limits: [entry] });
for (const data of [{}, null, 5, { code_review_rate_limit: { r: 1 } },
  { review_rate_limit: { r: 2 } }, { rate_limits_by_limit_id: { code_review: { r: 3 } } },
  { rate_limits_by_limit_id: { codex_review: { r: 4 } } },
  { rate_limits_by_limit_id: { review: { r: 5 } } },
  { rate_limits_by_limit_id: "x" }, reviewEntry({ limit_name: "Code Review" }),
  reviewEntry({ metered_feature: "codex_review" }), reviewEntry({ id: "MY_REVIEW_X" }),
  reviewEntry({ id: "unrelated" }), { additional_rate_limits: [null, { id: "review" }] }]) {
  push("cxReview", "data", data, capture(() => codex.getCodexReviewRateLimit(data)));
}
for (const data of [{}, { spark_rate_limit: { s: 1 } }, { gpt_5_3_codex_spark_rate_limit: { s: 2 } },
  { rate_limits_by_limit_id: { "gpt-5.3-codex-spark": { s: 3 } } },
  { rate_limits_by_limit_id: { gpt_5_3_codex_spark: { s: 4 } } },
  { rate_limits_by_limit_id: { spark: { s: 5 } } },
  reviewEntry({ id: "SPARK" }), reviewEntry({ id: "5.3-codex-spark" }),
  reviewEntry({ id: "unrelated" })]) {
  push("cxSpark", "data", data, capture(() => codex.getCodexSparkRateLimit(data)));
}

// --- grok-cli.js billing shaping -------------------------------------------
for (const [value, fallback] of [[null], [{ __undefined: true }], [0], [5], ["7"], [""], ["abc"],
  [{ val: 9 }], [{ val: "8" }], [{ val: -3 }], [{ val: null }], [{ x: 1 }], [[1]], [[]],
  [true], [false], [{ val: { a: 1 } }]]) {
  const isUndefined = Boolean(value && value.__undefined);
  cases.push({
    kind: "gkUnwrap",
    value: isUndefined ? null : value,
    undefinedArg: isUndefined,
    fallback: 0,
    expected: capture(() => grokCli.unwrapVal(isUndefined ? undefined : value)),
  });
}
for (const [value, fallback] of [[null, NaN], [{ x: 1 }, NaN], [{ val: "abc" }, 42]]) {
  cases.push({
    kind: "gkUnwrap",
    value,
    fallback: Number.isNaN(fallback) ? null : fallback,
    fallbackNaN: Number.isNaN(fallback),
    expected: capture(() => grokCli.unwrapVal(value, fallback)),
  });
}

for (const quota of [{}, { used: 0, total: 0 }, { used: 5, total: 10 }, { used: -5, total: 10 },
  { used: 15, total: 10 }, { used: 5, total: 0 }, { used: "3", total: "10" },
  { used: 5, total: 10, resetAt: "2026-01-15T00:00:00Z" },
  { used: 0, total: 0, unlimited: true }, { used: 5, total: 10, unlimited: true },
  { used: null, total: null }, { used: 1, total: 3, resetAt: null },
  { used: 1, total: 3, resetAt: "" }]) {
  cases.push({
    kind: "gkQuota",
    used: quota.used ?? null,
    total: quota.total ?? null,
    resetAt: quota.resetAt ?? null,
    unlimited: quota.unlimited ?? false,
    expected: capture(() => grokCli.makeQuota(quota)),
  });
}

for (const [user, config] of [[null, null], [{}, null], [{ subscriptionTier: "pro" }, null],
  [{ subscription_tier: " pro " }, null], [{ subscription: { tier: "x" } }, null],
  [null, { subscriptionTier: "cfg" }], [{ subscriptionTier: 5 }, null],
  [{ subscriptionTier: "" }, null], [{ subscriptionTier: null, subscription_tier: "fallback" }, null]]) {
  cases.push({
    kind: "gkTier",
    user,
    config,
    expected: capture(() => grokCli.subscriptionTier(user, config)),
  });
}
for (const [user, config] of [[null, null], [{}, null], [{ subscriptionTier: "super_grok" }, null],
  [{ subscriptionTier: "a-b_c" }, null], [{ subscriptionTier: "  pro plan  " }, null],
  [{ subscriptionTier: "free" }, null], [{ hasGrokCodeAccess: true }, null],
  [null, { isUnifiedBillingUser: true }], [{ hasGrokCodeAccess: "true" }, null],
  [{ subscriptionTier: "x", hasGrokCodeAccess: true }, null]]) {
  cases.push({
    kind: "gkPlan",
    user,
    config,
    expected: capture(() => grokCli.resolvePlan(user, config)),
  });
}

const jwtTok = (obj) => "h." + Buffer.from(JSON.stringify(obj)).toString("base64url") + ".s";
for (const token of [null, { __undefined: true }, "", "notajwt", "a.b", "a.b.c", jwtTok({ tier: 0 }),
  jwtTok({ tier: 1 }), jwtTok({ tier: 5 }), jwtTok({ tier: 6 }), jwtTok({ tier: 7 }),
  jwtTok({ tier: 99 }), jwtTok({ tier: "1" }), jwtTok({ tier: 1.5 }), jwtTok({}),
  "h.@@@.s", "h." + Buffer.from("notjson").toString("base64url") + ".s"]) {
  const isUndefined = Boolean(token && token.__undefined);
  cases.push({
    kind: "gkPat",
    token: isUndefined ? null : token,
    undefinedArg: isUndefined,
    expected: capture(() => grokCli.planFromAccessToken(isUndefined ? undefined : token)),
  });
}

const GK_BILLING = [
  null, undefined, 5, "x", [], {},
  { monthlyLimit: 100, includedUsed: 10 },
  { monthlyLimit: 100, includedUsed: 10, onDemandCap: 50, onDemandUsed: 5 },
  { config: { monthlyLimit: 100, includedUsed: 10, onDemandCap: 50, onDemandUsed: 5 } },
  { onDemandCap: 0, onDemandUsed: 0 },
  { onDemandCap: 0, onDemandUsed: 0, billingPeriodEnd: "2026-02-01T00:00:00Z" },
  { onDemandCap: { val: 100 }, onDemandUsed: { val: 25 } },
  { monthlyLimit: { val: 1000 }, includedUsed: { val: 100 } },
  { prepaidBalance: 12.5 }, { prepaidBalance: 0 },
  { creditUsagePercent: 42 }, { creditUsagePercent: 150 }, { creditUsagePercent: -5 },
  { credits: { total: 100, used: 40 } }, { credits: { total: 100, remaining: 60 } },
  { credits: { remaining: 25 } }, { credits: { remaining: 0 } },
  { creditBalance: { limit: 50, spent: 10 }, usage: { cap: 20, consumed: 5 } },
  { billingPeriodEnd: 1700000000 }, { currentPeriod: { end: "2026-03-01T00:00:00Z" } },
  { resetAt: "2026-04-01T00:00:00Z" }, { resetsAt: 1800000000 },
  { periodEnd: "2026-05-01T00:00:00Z" },
  { monthlyLimit: 100, includedUsed: NaN }, { monthlyLimit: 100, totalUsed: 30 },
  { monthlyLimit: -5 },
  { config: { onDemandCap: 0, onDemandUsed: 5 }, billingPeriodEnd: 1700000000 },
];
const GK_USERS = [
  null, { subscriptionTier: "supergrok" }, { subscriptionTier: "free" },
  { subscriptionTier: "none" }, { subscriptionTier: "null" },
  { hasGrokCodeAccess: true }, { subscription: { tier: "x_premium" } },
];
for (const billing of GK_BILLING) {
  for (const user of GK_USERS) {
    cases.push({
      kind: "gkBilling",
      billing,
      user,
      expected: capture(() => JSON.parse(JSON.stringify(grokCli.parseGrokCliBilling(billing, user)))),
    });
  }
}

// --- ratioQuota + Grok gRPC envelope ---------------------------------------
for (const ratio of [undefined, null, 0, 1, 0.5, -0.5, 1.5, 2, "0.35", "abc", "", true,
  false, [], [0.5], {}, 0.004, 0.005, 0.994, 0.995, -0.004]) {
  const isUndefined = ratio === undefined;
  cases.push({
    kind: "ratioQuota",
    ratio: isUndefined ? null : ratio,
    undefinedArg: isUndefined,
    expected: capture(() => misc.ratioQuotaForTest(ratio)),
  });
}
for (const resetAt of [null, undefined, "2026-01-15T00:00:00Z", 1700000000, ""]) {
  const isUndefined = resetAt === undefined;
  cases.push({
    kind: "ratioReset",
    resetAt: isUndefined ? null : resetAt,
    undefinedArg: isUndefined,
    expected: capture(() => misc.ratioQuotaForTest(0.5, resetAt)),
  });
}
for (const decoded of [null, undefined, 5, "x", {}, { percentUsed: -5 }, { percentUsed: 0 },
  { percentUsed: 34.999 }, { percentUsed: 100 }, { percentUsed: 150 },
  { percentUsed: 42, resetAt: "2026-01-15T00:00:00Z" },
  { percentUsed: 42, resetAt: 1700000000 }, { percentUsed: 42, resetAt: "" },
  { percentUsed: "42" }, { percentUsed: 0.5 }]) {
  const isUndefined = decoded === undefined;
  cases.push({
    kind: "grpcCredits",
    decoded: isUndefined ? null : decoded,
    undefinedArg: isUndefined,
    expected: capture(() => {
      const result = grokCli.quotasFromGrpcCredits(decoded);
      return result === null ? null : JSON.parse(JSON.stringify(result));
    }),
  });
}

// --- getOllamaUsage envelope ------------------------------------------------
const OLLAMA = [
  { usage: {}, me: null, balance: null },
  { usage: { limits: {} }, me: null, balance: null },
  { usage: { limits: { session: { usage: 0.5 } } }, me: null, balance: null },
  { usage: { limits: { session: { usage: 0.5 }, weekly: { usage: 0.25 }, monthly: { usage: 1 } } }, me: null, balance: null },
  { usage: { limits: { session: { usage: "0.35" }, weekly: { usage: "abc" }, monthly: { usage: null } } }, me: null, balance: null },
  { usage: { limits: { session: { usage: 0 }, weekly: { usage: -1 }, monthly: { usage: 2 } } }, me: null, balance: null },
  { usage: { limits: {} }, me: { Plan: "pRo" }, balance: null },
  { usage: { limits: {} }, me: { Plan: "" }, balance: null },
  { usage: { limits: {} }, me: { Plan: 5 }, balance: null },
  { usage: { limits: "x" }, me: null, balance: null },
  { usage: { limits: null }, me: null, balance: null },
  { usage: { limits: {} }, me: null, balance: { included: { session: { remaining_percent: 40, resets_at: "2026-01-15T00:00:00Z" } } } },
  { usage: { limits: {} }, me: null, balance: { included: { session: { remaining_percent: "abc" }, weekly: { remaining_percent: 150 } } } },
  { usage: { limits: {} }, me: null, balance: { included: { session: { remaining_percent: -5 }, weekly: { remaining_percent: "50" } } } },
  { usage: { limits: {} }, me: null, balance: { included: { allowance_usd: 10, balance_usd: 4, period: { until: "2026-02-01T00:00:00Z" } } } },
  { usage: { limits: {} }, me: null, balance: { included: { allowance_usd: 0, balance_usd: 4 } } },
  { usage: { limits: {} }, me: null, balance: { included: { allowance_usd: "10", balance_usd: "4" } } },
  { usage: { limits: {} }, me: null, balance: { purchased: { balance_usd: 5 } } },
  { usage: { limits: {} }, me: null, balance: { purchased: { balance_usd: 0 } } },
  { usage: { limits: {} }, me: null, balance: { included: { session: { remaining_percent: 100 } }, purchased: { balance_usd: 5 } } },
  { usage: { limits: {} }, me: null, balance: {} },
  { usage: { limits: { monthly: { usage: 0.5 } } }, me: { Plan: "FREE", CreatedAt: "2026-01-31T00:00:00Z" }, balance: null },
];
// The signup-reset branch reads `Date.now`; pin it so both sides agree, then
// hand the resulting ISO string to Rust as the injected value.
for (const c of OLLAMA) {
  const result = await misc.getOllamaUsageWith(c.usage, c.me, c.balance);
  // Mirror the source expression exactly: `nextMonthlyResetFromSignup(CreatedAt)`
  // is called with the process's *real* clock, not a pinned one.
  const monthlyResetAt =
    c.me && typeof c.me.Plan === "string" && c.me.Plan.toLowerCase() === "free" && c.me.CreatedAt
      ? misc.nextMonthlyResetFromSignup(c.me.CreatedAt)
      : null;
  cases.push({
    kind: "ollamaEnvelope",
    usage: c.usage,
    me: c.me,
    balance: c.balance,
    monthlyResetAt,
    expected: capture(() => JSON.parse(JSON.stringify(result))),
  });
}

// --- minimax.js -------------------------------------------------------------
const MM_MODELS = [
  null, 5, "x", {},
  { model_name: "MiniMax-M*" }, { modelName: "general" },
  { model_name: "minimax_tts-hd" }, { model_name: "  " }, { model_name: 5 },
  { current_interval_total_count: 100, current_interval_used_count: 30 },
  { currentIntervalTotalCount: 100 },
  { current_interval_total_count: 0, current_interval_remaining_percent: 75 },
  { current_interval_remaining_percent: 150 }, { current_interval_remaining_percent: -5 },
  { current_interval_remaining_percent: "abc" }, { current_interval_remaining_percent: "60" },
  { remains_ms: 60000 }, { ends_at: 1800000000 },
];
for (const model of MM_MODELS) {
  const m = model ?? null;
  cases.push({ kind: "mmQuotaName", model: m, expected: capture(() => mm.formatMiniMaxQuotaName(m)) });
  cases.push({ kind: "mmHas", model: m, expected: capture(() => mm.hasMiniMaxQuota(m)) });
  cases.push({
    kind: "mmReset",
    model: m,
    expected: capture(() => mm.getMiniMaxResetAt(m, 1700000000000, "remains_ms", "remainsMs", "ends_at", "endsAt")),
  });
}
for (const [total, count, resetAt, cmr, provided] of [
  [100, 30, null, false, null], [100, 30, null, true, null],
  [100, 0, null, false, 75], [100, 0, null, true, 75],
  [0, 0, null, false, 50], [100, 150, null, false, null],
  [100, 30, "2026-01-15T00:00:00Z", false, 120], [100, 30, null, false, -20],
]) {
  cases.push({
    kind: "mmBuild",
    total, count, resetAt, countMeansRemaining: cmr, provided,
    expected: capture(() => mm.buildMiniMaxQuota(total, count, resetAt, cmr, provided)),
  });
}
for (const model of [{ current_interval_total_count: 100, current_interval_used_count: 30 },
  { current_interval_remaining_percent: 75 }, {}]) {
  cases.push({
    kind: "mmAdd",
    model,
    expected: capture(() => {
      const quotas = {};
      mm.addMiniMaxQuota(quotas, "k", model, mm.getMiniMaxSessionTotal,
        "current_interval_used_count", "currentIntervalUsedCount",
        "current_interval_remaining_percent", "currentIntervalRemainingPercent",
        [1700000000000, "current_interval_remains_ms", "currentIntervalRemainsMs", "current_interval_ends_at", "currentIntervalEndsAt"],
        false);
      return JSON.parse(JSON.stringify(quotas));
    }),
  });
}

for (const [models, cmr] of [
  [[], false],
  [[{}], false],
  [[{ model_name: "general", current_interval_total_count: 100, current_interval_usage_count: 30,
      current_weekly_total_count: 100, current_weekly_usage_count: 50 }], true],
  [[{ model_name: "MiniMax-M*", current_interval_remaining_percent: 75 }], false],
  [[{ model_name: "a_b", current_interval_total_count: 10, current_interval_usage_count: 3 },
    { model_name: "c-d", current_weekly_total_count: 20, current_weekly_usage_count: 5 }], false],
]) {
  // Drive the real loop through `getMiniMaxUsage`'s own helpers.
  const quotas = {};
  for (const model of models.filter((m) => mm.hasMiniMaxQuota(m))) {
    const name = mm.formatMiniMaxQuotaName(model);
    mm.addMiniMaxQuota(quotas, `${name} (5h)`, model, mm.getMiniMaxSessionTotal,
      "current_interval_usage_count", "currentIntervalUsageCount",
      "current_interval_remaining_percent", "currentIntervalRemainingPercent",
      [1700000000000, "remains_time", "remainsTime", "end_time", "endTime"], cmr);
    mm.addMiniMaxQuota(quotas, `${name} (7d)`, model, mm.getMiniMaxWeeklyTotal,
      "current_weekly_usage_count", "currentWeeklyUsageCount",
      "current_weekly_remaining_percent", "currentWeeklyRemainingPercent",
      [1700000000000, "weekly_remains_time", "weeklyRemainsTime", "weekly_end_time", "weeklyEndTime"], cmr);
  }
  cases.push({
    kind: "mmModelQuotas",
    models,
    countMeansRemaining: cmr,
    expected: capture(() => (Object.keys(quotas).length === 0 ? null : JSON.parse(JSON.stringify(quotas)))),
  });
}

// --- cursor.js --------------------------------------------------------------
for (const cents of [0, 1, 100, 150, "150", "abc", null, -100, 12.345]) {
  cases.push({ kind: "cuCents", value: cents, expected: capture(() => cu.centsToUsd(cents)) });
}
for (const pct of [0, 50, 150, -5, "30", "abc", null]) {
  cases.push({ kind: "cuRemain", value: pct, expected: capture(() => cu.remainingFromPercentUsed(pct)) });
}
const cursorRun = (fn, data, seed) => {
  const quotas = { ...(seed ?? {}) };
  const ret = fn(quotas, data);
  return { ret: ret ?? null, q: JSON.parse(JSON.stringify(quotas)) };
};
for (const data of [
  null, 5, {}, { planUsage: {} },
  { planUsage: { limit: 10000, includedSpend: 2500, totalPercentUsed: 25 } },
  { planUsage: { limit: 10000, remaining: 5000 }, billingCycleEnd: "2026-02-01T00:00:00Z" },
  { planUsage: { limit: 10000, totalSpend: 3000 } },
  { planUsage: { limit: 0, totalPercentUsed: 40 } },
  { planUsage: { limit: 0 } },
  { planUsage: { limit: 10000, autoPercentUsed: 10, apiPercentUsed: 20 } },
]) {
  cases.push({ kind: "cuPlan", data, expected: capture(() => cursorRun(cu.addPlanSpendQuotas, data)) });
}
cases.push({
  kind: "cuPlanSeed",
  data: { planUsage: { limit: 10000, totalPercentUsed: 25 } },
  seed: { Existing: { used: 1 } },
  expected: capture(() => cursorRun(cu.addPlanSpendQuotas, { planUsage: { limit: 10000, totalPercentUsed: 25 } }, { Existing: { used: 1 } })),
});
for (const data of [
  null, {}, { spendLimitUsage: {} },
  { spendLimitUsage: { individualLimit: 1000, individualUsed: 250 } },
  { spendLimitUsage: { individualLimit: 1000, individualRemaining: 500 } },
  { spendLimitUsage: { pooledLimit: 2000, pooledUsed: 500 }, billingCycleEnd: 1800000000 },
]) {
  cases.push({ kind: "cuOnDemand", data, expected: capture(() => cursorRun(cu.addOnDemandQuota, data)) });
}
for (const data of [
  null, {}, { foo: { maxRequestUsage: 100, numRequests: 40 }, startOfMonth: "2026-01-01T00:00:00Z" },
  { foo: { maxRequestUsage: 0 } }, { baz: { maxRequestUsage: 10, numRequests: 20 } },
]) {
  cases.push({ kind: "cuAuth", data, expected: capture(() => cursorRun(cu.addAuthUsageQuotas, data)) });
}

// --- codebuddy-cn / deepseek / zed -----------------------------------------
for (const [precise, plain] of [["1.5", null], [null, 5], [{}, 7], ["abc", 3], ["", 9],
  [0, 5], [null, 2], [["1.5"], 0]]) {
  cases.push({
    kind: "cbNum",
    precise,
    plain,
    expected: capture(() => cbx.num(precise ?? undefined, plain ?? undefined)),
  });
}
for (const acc of [{}, { CycleStartTime: "2026-01-01T00:00:00Z", CycleEndTime: "2026-01-01T12:00:00Z" },
  { CycleStartTime: "2026-01-01T00:00:00Z", CycleEndTime: "2026-01-07T00:00:00Z" },
  { CycleStartTime: "2026-01-01T00:00:00Z", CycleEndTime: "2026-02-01T00:00:00Z" },
  { CycleStartTime: "bogus", CycleEndTime: "2026-02-01T00:00:00Z" },
  { CycleStartTime: 1700000000, CycleEndTime: 1700086400 }]) {
  cases.push({ kind: "cbCadence", acc, expected: capture(() => cbx.refillCadence(acc)) });
}
for (const data of [null, 5, {}, { balance_infos: "x" }, { balance_infos: [] },
  { balance_infos: [{ currency: "usd", total_balance: "1.50" }] },
  { balance_infos: [{ currency: "CNY", total_balance: 10, granted_balance: 2, topped_up_balance: 8 }] },
  { balance_infos: [{ currency: 5 }] }, { balance_infos: [{ currency: "" }] },
  { balance_infos: [null, 5, { currency: "usd" }] },
  { balance_infos: [{ currency: "eur", totalBalance: "abc" }] }]) {
  cases.push({ kind: "dsBalance", data, expected: capture(() => dsx.parseBalanceInfos(data)) });
}
// `formatZedPlanLabel`, `parseZedUsageLimit`,
// `isZedTokenBillingModelRequestsLimit` and
// `parseZedAuthenticatedUserUsage` are already exported by the source.
const zedMod = await import(path.join(REPO, "open-sse/services/usage/zed.js"));
for (const plan of [null, "", "  ", "zed_free", "ZED_PRO", "zed_pro_trial", "zed_student",
  "zed_business", "zed_unknown_x", 5, { a: 1 }]) {
  cases.push({ kind: "zdPlan", plan, expected: capture(() => zedMod.formatZedPlanLabel(plan)) });
}
for (const limit of [null, "unlimited", { unlimited: true }, { limited: 0 }, { limited: 50 },
  { Limited: 25 }, 42, -5, "  42  ", "abc", "", {}, [], 1.5]) {
  cases.push({ kind: "zdLimit", limit, expected: capture(() => zedMod.parseZedUsageLimit(limit)) });
  cases.push({ kind: "zdToken", limit, expected: capture(() => zedMod.isZedTokenBillingModelRequestsLimit(limit)) });
}
for (const [used, limit, resetAt] of [[0, { limited: 100 }], [150, { limited: 100 }],
  [10, { unlimited: true }], [10, { limited: 0 }], [10, null],
  [10, 100, "2026-01-15T00:00:00Z"], [-5, 100]]) {
  cases.push({ kind: "zdRow", used, limit, resetAt, expected: capture(() => zdx.makeZedQuotaRow("n", used, limit, resetAt ?? null)) });
}
for (const userInfo of [null, {}, { plan: {} },
  { plan: { plan_v3: "zed_pro", usage: { model_requests: { used: 10, limit: 100 } } } },
  { plan: { plan_v2: "zed_free", subscription_period: { ended_at: "2026-02-01T00:00:00Z" },
    usage: { edit_predictions: { used: 3, limit: 20 } } } },
  { plan: { plan: "zed_pro", trial_started_at: "2026-01-01T00:00:00Z", usage: {} } },
  { plan: { plan_v3: "zed_pro", has_overdue_invoices: true, usage: {} } },
  { plan: { plan_v3: "zed_pro", usage: { model_requests: { used: 5, limit: 0 } } } },
  { plan_v3: "zed_student", usage: { modelRequests: { used: 1, limit: { limited: 10 } } } },
  { plan: { plan_v3: "zed_business", usage: { editPredictions: { used: 1, limit: "unlimited" } } } }]) {
  cases.push({ kind: "zdParsed", userInfo, expected: capture(() => zedMod.parseZedAuthenticatedUserUsage(userInfo)) });
}


// Handler-level oracles: the REAL `getKimiUsage` / `getGlmUsage` /
// `getClinepassUsage` / `getSyntheticUsage` driven with the transport stubbed to
// a canned response, so the post-fetch shaping is compared, not a copy of it.
function handlerProbe(file, header, exports) {
  const probe = path.join(REPO, "open-sse/services/usage", ".probe-h-" + file + ".mjs");
  const source = fs.readFileSync(path.join(REPO, "open-sse/services/usage", file), "utf8");
  fs.writeFileSync(probe, header + source.replace(/^import [\s\S]*?from "[^"]*";\n/gm, "") + "\n" + exports + "\n");

  return probe;
}
const STUB_HEADER = () => `
export const __stub = { resp: null };
const proxyAwareFetch = async () => __stub.resp;
const fetchWithTimeout = async () => __stub.resp;
`;
const respOf = ({ ok = true, status = 200, body = null, text = "" }) => {
  const raw = body === null ? text : JSON.stringify(body);
  return { ok, status, json: async () => JSON.parse(raw), text: async () => raw };
};

const KM_H = handlerProbe("kimi.js",
  STUB_HEADER() + `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst buildKimiHeaders = () => ({});\n`,
  "export { getKimiPlanName, makeQuota };");
const GLM_H = handlerProbe("glm.js",
  STUB_HEADER() + `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst U = () => ({ url: "u" });\n`,
  "");
const CP_H = handlerProbe("clinepass.js",
  STUB_HEADER() + `import { parseResetTime, toFiniteNumber } from "./shared.js";\nimport { buildClineHeaders } from "../../shared/clineAuth.js";\nconst U = () => ({ url: "u" });\n`,
  "export { percentQuota };");
const SY_H = handlerProbe("synthetic.js",
  STUB_HEADER() + `import { parseResetTime, toFiniteNumber } from "./shared.js";\nconst U = () => ({ url: "u" });\n`,
  "export { pick, countQuota, weeklyQuota };");
const CL_H = handlerProbe("claude.js",
  STUB_HEADER() + `import { parseResetTime } from "./shared.js";\nconst U = () => ({ oauthUrl: "o", orgUrl: "g", settingsUrl: "s", profileUrl: "p", resetUrl: "r" });\nconst ANTHROPIC_API_VERSION = "v"; const CLAUDE_CLI_VERSION = "c";\n`,
  "");
let kmh, glmh, cph, syh, clh;
try {
  kmh = await import("file://" + KM_H + "?t=" + Date.now());
  glmh = await import("file://" + GLM_H + "?t=" + Date.now());
  cph = await import("file://" + CP_H + "?t=" + Date.now());
  syh = await import("file://" + SY_H + "?t=" + Date.now());
  clh = await import("file://" + CL_H + "?t=" + Date.now());
} finally {
  for (const f of [KM_H, GLM_H, CP_H, SY_H, CL_H]) if (fs.existsSync(f)) fs.unlinkSync(f);
}

// --- kimi -------------------------------------------------------------------
for (const level of [null, "", "LEVEL_BASIC", "LEVEL_INTERMEDIATE", "LEVEL_STANDARD",
  "LEVEL_ADVANCED", "LEVEL_X", "basic", 5, {}, []]) {
  cases.push({ kind: "kmPlan", level, expected: capture(() => kmh.getKimiPlanName(level)) });
}
for (const [used, total, remaining, resetAt] of [
  [5, 10, 8, null], [5, 10, "abc", "2026-01-01T00:00:00Z"], [15, 10, null, ""],
  [0, 0, 3, 1700000000], [-3, 10, -1, null], ["7", "20", null, null],
  [null, null, null, null], [1, 2, "", 0],
]) {
  cases.push({ kind: "kmQuota", used, total, remaining, resetAt,
    expected: capture(() => kmh.makeQuota({ used, total, remaining, resetAt })) });
}
for (const [status, text] of [
  [401, ""], [403, ""], [403, "not json"],
  [403, JSON.stringify({ debug: { reason: "REASON_FEATURE_NO_PERMISSION" } })],
  [403, JSON.stringify({ debug: { localizedMessage: { message: "no perm" } } })],
  [403, JSON.stringify({ code: "permission_denied" })],
  [500, "plain text"], [500, "x".repeat(150)],
]) {
  cases.push({ kind: "kmError", status, text, expected: capture(() => kmh.formatKimiUsageError(status, text)) });
}
const captureAsync = async (fn) => {
  try {
    const value = await fn();
    return value === undefined ? { ok: null, undefinedResult: true } : { ok: value };
  } catch (error) {
    return { err: error.message };
  }
};
const driveHandler = async (mod, name, args, resp) => {
  mod.__stub.resp = respOf(resp);
  const value = await mod[name](...args);
  mod.__stub.resp = null;
  return value;
};

const KM_RESPONSES = [
  { ok: false, status: 401, text: "" },
  { ok: false, status: 403, text: JSON.stringify({ code: "permission_denied" }) },
  { ok: false, status: 500, body: "nope" },
  { ok: true, body: { usage: { limit: 100, used: 40, remaining: 60, resetTime: "2026-01-01T00:00:00Z" } } },
  { ok: true, body: { usage: { Limit: 100, Used: 40, Remaining: "" } } },
  { ok: true, body: { usage: { limit: 0 } } },
  { ok: true, body: { usage: { limit: 10 }, limits: [
    { detail: { limit: 50, remaining: 20 } },
    { detail: { limit: 10 } }, null, 5, "x" ] } },
  { ok: true, body: { user: { membership: { level: "LEVEL_BASIC" } } } },
  { ok: true, body: { user: { membership: { level: "LEVEL_UNKNOWN" } }, usage: { limit: 5, used: 1 } } },
  { ok: true, text: "not json" },
];
for (const resp of KM_RESPONSES) {
  cases.push({ kind: "kmEnvelope", ok: resp.ok, status: resp.status,
    // The exact text `response.text()` yields, so the emitter sees what the
    // source sees (a JSON-string body keeps its quotes).
    body: resp.body === undefined ? (resp.text ?? "") : JSON.stringify(resp.body),
    expected: await captureAsync(() => driveHandler(kmh, "getKimiUsage", ["tok", null, null, null], resp)) });
}

const GLM_RESPONSES = [
  { ok: false, status: 401 },
  { ok: false, status: 500 },
  { ok: true, body: { data: { level: "PRO", limits: [
    { type: "TOKENS_LIMIT", percentage: 30, unit: 3, number: 5, nextResetTime: 1700000000000 },
    { type: "CREDIT_LIMIT", percentage: 40, unit: 6 },
    { type: "OTHER" }, null ] } } },
  { ok: true, body: { data: { limits: "x" } } },
  { ok: true, body: {} },
];
for (const resp of GLM_RESPONSES) {
  cases.push({ kind: "glmEnv", ok: resp.ok, status: resp.status, body: resp.body ?? null,
    expected: await captureAsync(() => driveHandler(glmh, "getGlmUsage", ["k", "glm"], resp)) });
}
for (const [used, resetAt] of [[50, null], [150, 1700000000], [-5, "2026-01-01T00:00:00Z"],
  ["abc", ""], [null, 0], [12.345, "9999999999999"]]) {
  cases.push({ kind: "cpPct", used, resetAt,
    expected: capture(() => cph.percentQuota(used, resetAt)) });
}
const CP_RESPONSES = [
  { ok: false, status: 401 },
  { ok: false, status: 403 },
  { ok: false, status: 500, text: "boom" },
  { ok: false, status: 500, text: "y".repeat(200) },
  { ok: true, text: "not json" },
  { ok: true, body: { data: { limits: [
    { type: "five_hour", percentUsed: 30, resetsAt: "2026-01-01T00:00:00Z" },
    { type: "weekly", percentUsed: 80 },
    { type: "monthly", percentUsed: 10 },
    { type: "weekly", percentUsed: 99 },
    { type: "unknown" }, null ] } } },
  { ok: true, body: { data: { limits: [] } } },
  { ok: true, body: {} },
];
for (const resp of CP_RESPONSES) {
  cases.push({ kind: "cpEnv", ok: resp.ok, status: resp.status,
    text: resp.text ?? null, body: resp.body ?? null,
    expected: await captureAsync(() => driveHandler(cph, "getClinepassUsage", ["tok", null, null], resp)) });
}
for (const [body, path] of [[{ a: { b: 1 } }, "a.b"], [{ a: { b: 1 } }, "a.c"],
  [{ a: null }, "a.b"], [{}, ""], [null, "a"], [{ a: [1, 2] }, "a.0"],
  [{ a: { b: 1 } }, "a.b.c"]]) {
  cases.push({ kind: "syPick", body, path, expected: capture(() => syh.pick(body, path)) });
}
for (const body of [null, { limit: 10, requests: 3, renewsAt: "2026-01-01T00:00:00Z" },
  { limit: 0 }, { limit: -1 }, { limit: "5", requests: "9" },
  { limit: 10, requests: -2 }, "x", [1, 2]]) {
  cases.push({ kind: "syCount", body, expected: capture(() => syh.countQuota(body)) });
}
for (const weekly of [null, {}, { percentRemaining: 84.23, nextRegenAt: "2026-01-01T00:00:00Z" },
  { percentRemaining: null }, { percentRemaining: "" }, { percentRemaining: 150 },
  { percentRemaining: -20 }, { percentRemaining: "abc" }, { percentRemaining: 0.005 },
  "x", [1]]) {
  cases.push({ kind: "syWeekly", body: weekly, expected: capture(() => syh.weeklyQuota(weekly)) });
}
const SY_RESPONSES = [
  { ok: false, status: 401 },
  { ok: false, status: 403 },
  { ok: false, status: 500, text: "nope" },
  { ok: false, status: 500, text: "z".repeat(200) },
  { ok: true, text: "not json" },
  { ok: true, body: { subscription: { limit: 500, requests: 0, renewsAt: "2026-01-01T00:00:00Z" },
    search: { hourly: { limit: 250, requests: 5 } },
    planWeeklyLimit: { nextRegenAt: "2026-01-08T00:00:00Z", percentRemaining: 84.23 } } },
  { ok: true, body: { subscription: { limit: 0 } } },
  { ok: true, body: {} },
];
for (const resp of SY_RESPONSES) {
  cases.push({ kind: "syEnv", ok: resp.ok, status: resp.status,
    text: resp.text ?? null, body: resp.body ?? null,
    expected: await captureAsync(() => driveHandler(syh, "getSyntheticUsage", ["k", null], resp)) });
}
const CL_BLOCKS = [
  null, {}, { eligible: false, grants: [] }, { eligible: true },
  { eligible: true, grants: {} },
  { eligible: true, grants: [] },
  { eligible: true, next_grant_id: "b", grants: [
    { id: "a", resets_left: 2, label: "L", clears: ["x"], paused: false,
      starts_at: "s", ends_at: "e", resets_total: 3, usable_now: true },
    { id: "b", resets_left: "1", ends_at: "E2", clears: "notarray" },
    { id: "c", resets_left: 0 }, { resets_left: 4 }, { id: "d", paused: true, resets_left: 5 } ] },
  { eligible: true, grants: [{ id: "a", resets_left: "abc" }] },
  { eligible: true, cooldown_until: "c", weekly_resets_at: "w", grants: [{ id: "a", resets_left: 1, use_requires_limit: false, usable_now: 1 }] },
];
for (const block of CL_BLOCKS) {
  cases.push({ kind: "clGrants", block, expected: capture(() => clh.parseClaudeResetGrants(block)) });
}
const CL_BODIES = [
  null, {},
  { five_hour: { utilization: 87, resets_at: "2026-01-01T00:00:00Z" } },
  { seven_day: { utilization: 10 }, seven_day_opus: { utilization: 40 }, seven_day_: { utilization: 5 } },
  { five_hour: { utilization: "87" }, seven_day: 5 },
  { limits: [{ kind: "weekly_scoped", percent: 150, scope: { model: { display_name: "  Fable " } } },
    { kind: "other", percent: 3 }, null, { kind: "weekly_scoped", percent: "5" }] },
  { limits: "x", five_hour: { utilization: 0 } },
  { five_hour: { utilization: -5 } },
];
let clToken = 0;
for (const body of CL_BODIES) {
  // A fresh token per case keeps the module's usage cache from serving a
  // previous body.
  cases.push({ kind: body === null ? "clBodyNull" : "clEnv", body,
    expected: await captureAsync(() => driveHandler(clh, "getClaudeUsage", ["tok" + clToken++, null, { force: true }],
      body === null ? { ok: true, text: "null" } : { ok: true, body })) });
}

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
  const label = `${c.kind} ${JSON.stringify(c.value ?? c.window ?? c.preflight ?? c.body ?? c.data ?? c.remainingFraction ?? c.controlKey)}`;
  eq(label.slice(0, 140), rust.results[i], c.expected);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
