#!/usr/bin/env node
// Crosscheck for `config-core`'s `web_login_config` against
// `open-sse/services/webLoginConfig.js`.
//
//   node tests/compat/web-login-config-crosscheck.mjs
//
// The two closures in the table (`deepseek-web`'s `validateToken`, `uc-web`'s
// `validateCookie`) are compared by calling the source's own functions through
// `harvest`'s readiness cascade, plus a direct per-value probe.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const wlc = await import(path.join(REPO, "open-sse/services/webLoginConfig.js"));

const PROVIDER_IDS = [...wlc.listWebLoginProviders(), "nope", "", "GROK-WEB"];

// Documented divergence: `WEB_LOGIN_CONFIGS[id] || null` reads inherited object
// members, so these names return a JS function/object rather than `null`. The
// Rust port has no such type and answers "absent". Asserted once, by name, so
// the difference is visible rather than silently "fixed".
const INHERITED_NAMES = ["constructor", "toString", "__proto__"];

const VALIDATOR_VALUES = [
  "",
  "   ",
  "short",
  "a".repeat(19),
  "a".repeat(20),
  '{"value":"' + "b".repeat(20) + '"}',
  '{"value":"short"}',
  '{"value":123}',
  '{"other":"' + "c".repeat(20) + '"}',
  "not json at all but long enough yes",
  "0",
  "1",
  "-1",
  "abc",
  "1700000000",
  "1e3",
  "Infinity",
];

const READY_CASES = [
  { provider: "grok-web", cookies: {}, localStorage: {} },
  { provider: "grok-web", cookies: { sso: "x" }, localStorage: {} },
  { provider: "gemini-web", cookies: { "__Secure-1PSID": "x" }, localStorage: {} },
  { provider: "gemini-web", cookies: {}, localStorage: {} },
  {
    provider: "uc-web",
    cookies: { __client: "x", __client_uat: "1700000000" },
    localStorage: {},
  },
  { provider: "uc-web", cookies: { __client: "x", __client_uat: "0" }, localStorage: {} },
  { provider: "uc-web", cookies: { __client: "x", __client_uat: "abc" }, localStorage: {} },
  { provider: "deepseek-web", cookies: {}, localStorage: { userToken: "t".repeat(24) } },
  { provider: "deepseek-web", cookies: {}, localStorage: { userToken: "short" } },
  { provider: "deepseek-web", cookies: {}, localStorage: {} },
  { provider: "chatgpt-web", cookies: { "__Secure-next-auth.session-token": "s" }, localStorage: {} },
  {
    provider: "muse-web",
    cookies: { hatch_sess: "h" },
    localStorage: {},
  },
];

const cases = [
  ...PROVIDER_IDS.map((provider) => ({ kind: "config", provider })),
  ...INHERITED_NAMES.map((provider) => ({ kind: "config", provider })),
  ...VALIDATOR_VALUES.map((value) => ({ kind: "validators", value })),
  ...READY_CASES.map((c) => ({ kind: "ready", ...c })),
];

// The source has no exported readiness helper; reproduce its cascade exactly
// once here, reading the config objects (and their closures) from the module.
function jsReady(provider, cookies, localStorage) {
  const config = wlc.getWebLoginConfig(provider);
  if (!config) return null;
  return config.tokenSources.every((source) => {
    const value =
      source.type === "cookie" ? cookies[source.name] ?? null : localStorage[source.name] || null;
    if (source.optional) return true;
    if (!value) return false;
    if (source.validateCookie) return source.validateCookie(value);
    if (source.validateToken) return source.validateToken(value);
    if (config.validateToken) return config.validateToken(value);
    if (config.validateCookie) return config.validateCookie(value);
    return true;
  });
}

const expected = cases.map((testCase) => {
  switch (testCase.kind) {
    case "config": {
      const config = wlc.getWebLoginConfig(testCase.provider);
      // For an inherited name the source yields a non-null function/object; the
      // Rust side yields absent. Both are recorded and the divergence is
      // asserted below.
      return { present: Boolean(config) };
    }
    case "validators": {
      const deepseek = wlc.WEB_LOGIN_CONFIGS["deepseek-web"].validateToken;
      const uc = wlc.WEB_LOGIN_CONFIGS["uc-web"].tokenSources[1].validateCookie;
      return { deepseek: deepseek(testCase.value), uc: uc(testCase.value) };
    }
    case "ready":
      return { result: jsReady(testCase.provider, testCase.cookies, testCase.localStorage) };
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "config-core", "--example", "emit_web_login"],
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

// Table first: provider order and every field.
const jsTable = wlc.listWebLoginProviders().map((id) => [
  id,
  wlc.WEB_LOGIN_CONFIGS[id],
]);
eq(
  "table order",
  rust.table.map(([id]) => id),
  jsTable.map(([id]) => id)
);

for (const [id, config] of jsTable) {
  const fromRust = rust.table.find(([rustId]) => rustId === id)[1];
  eq(`${id} loginUrl`, fromRust.loginUrl, config.loginUrl);
  eq(`${id} cookieDomain`, fromRust.cookieDomain, config.cookieDomain);
  eq(`${id} credentialFrom`, fromRust.credentialFrom ?? null, config.credentialFrom ?? null);
  eq(
    `${id} tokenSources names`,
    fromRust.tokenSources.map((s) => `${s.type}:${s.name}:${s.optional === true}`),
    config.tokenSources.map((s) => `${s.type}:${s.name}:${s.optional === true}`)
  );
  // A closure's *presence* is what the table can express; behaviour is covered
  // by the validator cases below.
  eq(
    `${id} validator presence`,
    {
      validateToken: fromRust.validateToken !== undefined,
      sourceCookies: fromRust.tokenSources.map((s) => s.validateCookie !== undefined),
    },
    {
      validateToken: typeof config.validateToken === "function",
      sourceCookies: config.tokenSources.map((s) => typeof s.validateCookie === "function"),
    }
  );
}

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "config"
      ? `config ${JSON.stringify(testCase.provider)}`
      : testCase.kind === "validators"
        ? `validators ${JSON.stringify(testCase.value)}`
        : `ready ${testCase.provider}`;
  if (testCase.kind === "config") {
    if (INHERITED_NAMES.includes(testCase.provider)) {
      // Divergence: JS is truthy (inherited member), Rust is absent.
      checked++;
      if (expected[index].present !== true || rust.results[index].present !== false) {
        fail++;
        console.log(
          `FAIL ${label} divergence changed\n  js  : ${expected[index].present}\n  rust: ${rust.results[index].present}`
        );
      }
      return;
    }
    eq(`${label} present`, rust.results[index].present, expected[index].present);
  } else {
    eq(label, rust.results[index], expected[index]);
  }
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
