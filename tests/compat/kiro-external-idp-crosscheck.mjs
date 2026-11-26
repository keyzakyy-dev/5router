#!/usr/bin/env node
// Crosscheck for `utils_core::kiro_external_idp` against the live
// `src/lib/oauth/kiroExternalIdp.js`.
//
//   node tests/compat/kiro-external-idp-crosscheck.mjs
//
// Three exports are public in the source; `buildExternalIdpRefreshParams` is
// too, so no probe copy is needed — the module is imported as-is.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const m = await import(path.join(REPO, "src/lib/oauth/kiroExternalIdp.js"));

const capture = (fn) => {
  try {
    return { ok: fn() ?? null };
  } catch (error) {
    return {
      err: error.message,
      // The source's only TypeError here is a null providerSpecificData.
      type: error instanceof TypeError ? "TypeError" : "Error",
    };
  }
};

const ENDPOINTS = [
  "https://login.microsoftonline.com/t/oauth2/v2.0/token",
  "https://login.microsoftonline.com/t/oauth2/v2.0/token?x=1",
  "HTTPS://Login.MicrosoftOnline.COM/A/B",
  "https://login.microsoft.com/x",
  "https://login.windows.net/x",
  "https://evil.com/x",
  "http://login.microsoftonline.com/x",
  "ftp://login.microsoftonline.com/x",
  "  https://login.microsoftonline.com/a  ",
  "not a url",
  "//login.microsoftonline.com/x",
  "/relative/path",
  "https://login.microsoftonline.com:443/x",
  "https://LOGIN.MICROSOFTONLINE.COM/x#frag",
  "https://login.microsoftonline.com/a/../b",
  "https://login.microsoftonline.com/a b",
  "https://sub.login.microsoftonline.com/x",
  "https://user:pass@login.microsoftonline.com/x",
  "https://login.microsoftonline.com",
];

const SCOPES = [
  ["a", "b"], ["a", "", "b"], [], "", "  a  ", null, undefined, 5,
  ["  a  ", "b "], {}, [null, "x"], ["a", 5], [" ", " "], ["a b"],
];

const JWTS = [
  null, undefined, "", "a.b.c", "a.b", "abc", "a.b.c.d", "x..y", 5, {},
  "x." + Buffer.from(JSON.stringify({ email: "e@x" })).toString("base64url") + ".y",
  "x." + Buffer.from("notjson").toString("base64") + ".y",
  "x." + Buffer.from(JSON.stringify({ exp: 123 })).toString("base64url") + ".y",
  "h." + Buffer.from(JSON.stringify([1, 2])).toString("base64url") + ".s",
];

const GOOD = {
  clientId: "c",
  tokenEndpoint: "https://login.microsoftonline.com/t/x",
  scope: "s",
};
const PSD = [
  GOOD,
  { client_id: " c ", token_endpoint: "https://login.microsoftonline.com/t/x", scopes: ["a", "b"] },
  { clientId: 5, client_id: "good", tokenEndpoint: "https://login.microsoftonline.com/t/x", scope: "s" },
  { client_id: "good", clientId: "", tokenEndpoint: "https://login.microsoftonline.com/t/x", scope: "s" },
  { clientId: "c", tokenEndpoint: "https://login.microsoftonline.com/t/x", scope: "  ", scopes: ["a"] },
  { clientId: "c", tokenEndpoint: "https://login.microsoftonline.com/t/x", scope: "a b&c=d+/" },
  { ...GOOD, extra: "kept" },
  { tokenEndpoint: "https://login.microsoftonline.com/t/x", scope: "s" },
  { clientId: "c", tokenEndpoint: "https://login.microsoftonline.com/t/x" },
  { clientId: "c", scope: "s" },
  {},
  null,
  "a string",
  [],
];
const REFRESH_TOKENS = ["rt", "  ", "", 5, true, ["a"], { a: 1 }, null];

// `resolveExpiresAt` is module-private and reads `Date.now`; the oracle is a
// copy of the source with the helper exported, loaded with the clock pinned.
const EXPIRY_PROBE = path.join(REPO, "src/lib/oauth/.eidp-crosscheck.probe.mjs");
function buildExpiryOracle() {
  const source = fs.readFileSync(path.join(REPO, "src/lib/oauth/kiroExternalIdp.js"), "utf8");
  fs.writeFileSync(EXPIRY_PROBE, source + "\nexport { resolveExpiresAt };\n");
  return EXPIRY_PROBE;
}
const expiryFile = buildExpiryOracle();
let expiry;
try {
  expiry = await import("file://" + expiryFile + "?t=" + Date.now());
} finally {
  fs.unlinkSync(expiryFile);
}

const cases = [];
for (const endpoint of ENDPOINTS) {
  cases.push({ kind: "endpoint", endpoint, expected: capture(() => m.validateMicrosoftTokenEndpoint(endpoint)) });
}
for (const scopes of SCOPES) {
  cases.push({ kind: "scope", scopes, expected: capture(() => m.normalizeScope(scopes)) });
}
for (const jwt of JWTS) {
  cases.push({ kind: "jwt", jwt, expected: capture(() => m.decodeJwtPayload(jwt)) });
}
for (const psd of PSD) {
  for (const refreshToken of REFRESH_TOKENS) {
    const expected = capture(() => {
      const built = m.buildExternalIdpRefreshParams(refreshToken, psd);
      return {
        tokenEndpoint: built.tokenEndpoint,
        body: built.body.toString(),
        providerSpecificData: JSON.parse(JSON.stringify(built.providerSpecificData)),
      };
    });
    cases.push({ kind: "params", refreshToken, psd, expected });
  }
}

// --- resolveExpiresAt: pinned clock ---------------------------------------
const NOW_MS = 1_785_000_000_000;
const realNow = Date.now;
Date.now = () => NOW_MS;
const jwtOf = (payload) => "h." + Buffer.from(payload).toString("base64url") + ".s";
const EXPIRY = [
  {}, null,
  { expires_at: "2027-01-15T10:00:00Z" },
  { expired: 1800000000 },
  { expiresAt: 1800000000000 },
  { expires_at: "bogus", expires_in: 3600 },
  { expires_in: 3600 }, { expiresIn: "7200" }, { expires_in: 0 }, { expires_in: -5 },
  { expires_in: "abc" }, { expires_in: "  60 " },
  { expires_in: 0, access_token: jwtOf('{"exp":1900000000}') },
  { access_token: jwtOf('{"exp":1900000000}') },
  { accessToken: jwtOf('{"exp":0}') },
  { access_token: jwtOf("{}") },
  { access_token: "notajwt" },
  { expired: "2027-01-15T10:00:00Z", expires_in: 60 },
  { expires_at: "", expires_in: 60 },
  { expires_at: 0, expires_in: 60 },
];
for (const input of EXPIRY) {
  cases.push({ kind: "expires", input, expected: capture(() => expiry.resolveExpiresAt(input ?? {})) });
}
Date.now = realNow;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_kiro_external_idp"],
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
  const label = `${c.kind} ${JSON.stringify(c.endpoint ?? c.scopes ?? c.jwt ?? c.psd)} ${JSON.stringify(c.refreshToken ?? "")}`;
  eq(label.slice(0, 140), rust.results[i], c.expected);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
