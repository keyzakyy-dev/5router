#!/usr/bin/env node
// Crosscheck for `utils-core`'s `web_identity` against
// `open-sse/services/webIdentity.js` and `open-sse/services/grokTlsClient.js`.
//
//   node tests/compat/web-identity-crosscheck.mjs
//
// `cookieJar` is exported; `decodeJwtPayload` and `PROBES` are private, so the
// former is exercised through a temporary export hook and the latter through the
// public `hasWebIdentityProbe`. `fetchWebIdentity` is network and is not ported.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync, writeFileSync, unlinkSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

// `decodeJwtPayload` is module-private. Rather than re-typing its rule, expose
// it by appending one export to a *copy* the loader resolves instead.
const COPY = path.join(REPO, "tests/compat/__web_identity_probe.mjs");
const original = readFileSync(path.join(REPO, "open-sse/services/webIdentity.js"), "utf8");
writeFileSync(
  COPY,
  original.replace(
    "function decodeJwtPayload(token) {",
    "export function decodeJwtPayload(token) {"
  )
);

register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
const COPY = "file://" + ${JSON.stringify(COPY)};
export async function resolve(specifier, context, nextResolve) {
  if (context.parentURL === COPY) {
    if (specifier.endsWith("grokTlsClient.js")) {
      return { url: "data:text/javascript,export const GROK_TLS_USER_AGENT='stub';export async function grokTlsFetch(){throw new Error('stub')};export function isCloudflareChallenge(){return false};export class GrokTlsUnavailableError extends Error {}", shortCircuit: true };
    }
    if (specifier.endsWith("webCookieAuth.js") || specifier.endsWith("geminiCookies.js")) {
      return { url: "data:text/javascript,export function extractCookieValue(){return ''};export function normalizeSessionCookieHeader(){return ''};export function normalizeCookieHeaderInput(x){return x};export function normalizeGeminiValidationCookie(){return ''}", shortCircuit: true };
    }
  }
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const probe = await import(COPY);
const grok = await import(path.join(REPO, "open-sse/services/grokTlsClient.js"));

const JAR_INPUTS = [
  null,
  undefined,
  "",
  "a=1",
  "a=1; b=2",
  "a=1; b=2; =orphan; noequals; c= 3 ",
  "=orphan; a=1",
  "x=1; x=2",
  "t=a=b",
  "  spaced = value  ",
  "; ; ;",
  "name=",
];

const JWT_INPUTS = [
  null,
  undefined,
  "",
  "noseparator",
  "a.",
  "a.!!!!.c",
  "header.eyJzaWQiOiJhYmMiLCJ1aWQiOiJtZUB4In0.signature",
  "base64-header.eyJzaWQiOiJhYmMiLCJ1aWQiOiJtZUB4In0.sig",
  "a.eyJhIjoxfQ.c",
  "a.bm90anNvbg.c",
  "a.bnVsbA.c",
];

const PROBE_IDS = [
  "deepseek-web",
  "chatgpt-web",
  "grok-web",
  "gemini-web",
  "muse-web",
  "uc-web",
  "nope",
  "",
  "constructor",
  "toString",
  "__proto__",
  "GROK-WEB",
];

const CLOUDFLARE_TEXTS = [
  "",
  "totally normal page",
  "<title>Just a moment...</title>",
  "JUST A MOMENT",
  "Attention Required! | Cloudflare",
  "cf-mitigated: challenge",
  "cf_mitigated",
  "cf-MITIGATED",
];

const cases = [
  ...JAR_INPUTS.map((raw) => ({ kind: "jar", raw })),
  ...JWT_INPUTS.map((token) => ({ kind: "jwt", token })),
  ...PROBE_IDS.map((provider) => ({ kind: "probe", provider })),
  ...CLOUDFLARE_TEXTS.map((text) => ({ kind: "cloudflare", text })),
];

const expected = cases.map((testCase) => {
  switch (testCase.kind) {
    case "jar": {
      const jar = probe.cookieJar(testCase.raw);
      return { entries: [...jar.entries()], size: jar.size };
    }
    case "jwt":
      return { payload: probe.decodeJwtPayload(testCase.token) ?? null };
    case "probe":
      return { result: probe.hasWebIdentityProbe(testCase.provider) };
    case "cloudflare":
      return { result: grok.isCloudflareChallenge(testCase.text) };
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_web_identity"],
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

eq("GROK_TLS_USER_AGENT", rust.userAgent, grok.GROK_TLS_USER_AGENT);

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "jar"
      ? `cookieJar ${JSON.stringify(testCase.raw)}`
      : testCase.kind === "jwt"
        ? `decodeJwtPayload ${JSON.stringify(testCase.token)}`
        : testCase.kind === "probe"
          ? `hasWebIdentityProbe ${JSON.stringify(testCase.provider)}`
          : `isCloudflareChallenge ${JSON.stringify(testCase.text)}`;
  eq(label, rust.results[index], expected[index]);
});

try {
  unlinkSync(COPY);
} catch {}

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
