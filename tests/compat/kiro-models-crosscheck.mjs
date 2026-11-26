#!/usr/bin/env node
// Crosscheck for `kiro-models-core` against the live
// `open-sse/services/kiroModels.js`.
//
//   node tests/compat/kiro-models-crosscheck.mjs
//
// The module's helpers are module-private, so the oracle is a *copy* of the
// source with two extra `export`s and the network-only imports stubbed. The copy
// is written next to the source (so its own relative imports still resolve),
// imported, and deleted immediately — the expected values always come from the
// real source text, never from a re-typed interpretation of it.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const PROBE = path.join(REPO, "open-sse/services/.kiro-models.probe.mjs");

function buildProbe() {
  let body = fs.readFileSync(path.join(REPO, "open-sse/services/kiroModels.js"), "utf8");
  body = body.replace(/^import .*tokenRefresh\.js.*$/m, "const refreshKiroToken = async () => null;");
  body = body.replace(/^import .*from "uuid".*$/m, "const uuidv4 = () => 'uuid-fixed';");
  body += `
export { stripSyntheticSuffixes, regionFromProfileArn, buildVariants, formatDisplayName, cacheKey, buildKiroFingerprintHeaders };
export function catalogUrl(arn) {
  const profileArn = arn || "";
  const region = regionFromProfileArn(profileArn);
  const params = new URLSearchParams();
  params.set("origin", "AI_EDITOR");
  if (profileArn) params.set("profileArn", profileArn);
  return \`https://q.\${region}.amazonaws.com/ListAvailableModels?\${params.toString()}\`;
}
`;
  fs.writeFileSync(PROBE, body);
}

buildProbe();
let kiro;
try {
  kiro = await import("file://" + PROBE + "?t=" + Date.now());
} finally {
  fs.unlinkSync(PROBE);
}

// The expansion loop, copied verbatim from `resolveKiroModels`'s body (the only
// place it exists). Drift in any *other* helper is still caught, because every
// other expected value comes from the imported source.
function expand(raw) {
  const expanded = [];
  for (const m of raw) {
    if (!m || typeof m !== "object") continue;
    const upstreamId = m.modelId || m.id;
    if (!upstreamId) continue;
    const display = kiro.formatDisplayName(m.modelName, upstreamId, m.rateMultiplier);
    const ctx = Number(m?.tokenLimits?.maxInputTokens) || 200_000;
    for (const v of kiro.buildVariants(upstreamId, display)) {
      expanded.push({
        ...v,
        contextLength: ctx,
        rateMultiplier: Number.isFinite(Number(m.rateMultiplier)) ? Number(m.rateMultiplier) : 1.0,
        upstreamModelId: upstreamId,
        description: m.description || "",
      });
    }
  }
  return expanded;
}

const STRIP = ["auto","x-agentic","x-thinking","x-thinking-agentic","x-agentic-thinking","-agentic","-thinking","","-agentic-thinking","x-thinking-agentic-agentic","--agentic"];
const REGION = [null, 5, {}, "", "arn:aws:codewhisperer:us-east-1:123:profile/A", "a:b:c:d", "a:b:c:", "not-an-arn", "arn:aws:codewhisperer:eu-central-1:1:profile/x", "::::"];
const VARIANTS = [
  ["auto", "Auto"], ["auto", ""], ["auto", null], ["claude-4.5", "Claude 4.5"],
  ["claude-4.5", null], ["m-agentic", "Disp"], ["", ""], ["x", ""], ["x-thinking-agentic", "X"],
];
const DISPLAY = [
  ["Claude","m",1],["Claude","m",1.0],["Claude","m",1.0000000001],["Claude","m",0],["Claude","m",-1],
  ["Claude","m",0.25],["Claude","m",1.25],["Claude","m",2.5],["Claude","m","3"],["Claude","m","abc"],
  ["Claude","m",null],["  Padded  ","m",1],["","m1",1],[null,"m2",1],[null,null,1],["Claude","m",NaN],
  ["Claude","m",Infinity],["Claude","m",true],["Claude","m",1.05],["Claude","m",1.15],["Claude","m",1.45],
  ["Claude","m",1e21],["Claude","m",123.456],["Claude","m",[2]],["Claude","m",0.05],["Claude","m",9.99],
];
const CACHE = [
  { providerSpecificData: { profileArn: "arn" } },
  { providerSpecificData: { clientId: "cid" } },
  { refreshToken: "rt" },
  { accessToken: "at" },
  {},
  null,
  { providerSpecificData: {} },
  { providerSpecificData: { profileArn: "" }, accessToken: "at" },
  { providerSpecificData: { profileArn: 7 } },
  { providerSpecificData: { clientId: "cid", profileArn: "arn" }, accessToken: "at" },
];
const FINGERPRINT = [
  { accessToken: "at", providerSpecificData: { clientId: "cid" } },
  { refreshToken: "rt" },
  {},
];
const URLS = [null, "", "arn:aws:codewhisperer:us-east-1:123456789012:profile/ABC", "arn:aws:codewhisperer:eu-central-1:1:profile/X", 5, "arn with space:and:plus+slash/"];
const EXPAND = [
  [],
  [null, 5, "x"],
  [{ modelId: "auto", modelName: "Auto" }],
  [{ id: "m1", description: "D" }],
  [{ modelId: "m2", modelName: null, rateMultiplier: 2, tokenLimits: { maxInputTokens: 1000 } }],
  [{ modelId: "m3", rateMultiplier: "abc", tokenLimits: { maxInputTokens: "5000" } }],
  [{ modelId: "", id: "fallback-id" }],
  [{ modelId: 0, id: "id-from-zero" }],
  [{ modelId: "m4", tokenLimits: { maxInputTokens: 0 } }],
  [{ modelId: "m5", tokenLimits: { maxInputTokens: 1.5 }, description: "" }],
];

const cases = [
  ...STRIP.map((value) => ({ kind: "strip", value })),
  ...REGION.map((value) => ({ kind: "region", value })),
  ...VARIANTS.map(([upstream, display]) => ({ kind: "variants", upstream, display })),
  ...DISPLAY.map(([name, id, rate]) => ({ kind: "display", name, id, rate })),
  ...CACHE.map((credentials) => ({ kind: "cache", credentials })),
  ...FINGERPRINT.map((credentials) => ({ kind: "fingerprint", credentials, invocationId: "uuid-fixed" })),
  ...URLS.map((arn) => ({ kind: "url", arn })),
  ...EXPAND.map((raw) => ({ kind: "expand", raw })),
];

const expected = cases.map((c) => {
  switch (c.kind) {
    case "strip": return kiro.stripSyntheticSuffixes(c.value);
    case "region": return kiro.regionFromProfileArn(c.value);
    case "variants": return kiro.buildVariants(c.upstream, c.display);
    case "display": return kiro.formatDisplayName(c.name, c.id, c.rate);
    case "cache": return kiro.cacheKey(c.credentials);
    case "fingerprint": return { headers: kiro.buildKiroFingerprintHeaders(c.credentials) };
    case "url": return kiro.catalogUrl(c.arn);
    case "expand": return expand(c.raw);
    default: return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "kiro-models-core", "--example", "emit_kiro_models"],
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
  const label = `${c.kind} ${JSON.stringify(c.value ?? c.raw ?? c.credentials ?? c.upstream ?? c.name ?? c.arn)}`;
  eq(label.slice(0, 120), rust.results[i], expected[i]);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
