#!/usr/bin/env node
// Cluster 1b behaviour crosscheck: the Rust crate emits results for a fixed set
// of inputs, and this script runs the SAME inputs through the live JS modules
// and compares outcomes. Not a lengths/counts check — full strings and objects.
//
//   node tests/compat/utils-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { register } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

// `src/shared/utils/index.js` imports siblings without an extension (a bundler
// convenience, not a Node one). The hook appends `.js`, and maps `@/` too, so
// the crosscheck imports the real source files.
const HOOKS = `
import { existsSync } from "node:fs";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    return nextResolve(${JSON.stringify(pathToFileURL(path.join(REPO, "src")).href)} + "/" + specifier.slice(2) + ".js", context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`;
register(`data:text/javascript,${encodeURIComponent(HOOKS)}`);

// `buildClineHeaders` interpolates process-level values; pass the live ones to
// the Rust emit (ADR-008 rule 5) so the comparison stays an oracle.
const pkg = JSON.parse(
  (await import("node:fs")).readFileSync(path.join(REPO, "package.json"), "utf8")
);
process.env.CLINE_APP_VERSION = pkg.version || "0.0.0";
process.env.CLINE_PLATFORM = process.platform || "unknown";
process.env.CLINE_NODE_VERSION = process.version || "unknown";

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "utils-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const sse = await js("open-sse/utils/sse.js");
const sseConstants = await js("open-sse/utils/sseConstants.js");
const markers = await js("open-sse/utils/modelMarkers.js");
const upstream = await js("open-sse/utils/upstreamHeaders.js");
const detect = await js("open-sse/utils/clientDetector.js");
const codex = await js("open-sse/utils/codexToolSchema.js");
const gemini = await js("open-sse/utils/geminiCookies.js");
const sig = await js("open-sse/utils/claudeSignature.js");
const debugLog = await js("open-sse/utils/debugLog.js");
const zstd = await js("open-sse/utils/zstdCompat.js");
const web = await js("open-sse/utils/webCookieAuth.js");
const tagBlocks = await js("open-sse/utils/tagBlocks.js");
const ccv = await js("open-sse/utils/claudeCliVersion.js");

// --- sse -------------------------------------------------------------------
eq("sse done", rust.sse.done, sseConstants.SSE_DONE);
eq("sse headers", rust.sse.headers, sseConstants.SSE_HEADERS);
eq("sse headersNoBuffer", rust.sse.headersNoBuffer, sseConstants.SSE_HEADERS_NO_BUFFER);
eq("sse headersCors", rust.sse.headersCors, sseConstants.SSE_HEADERS_CORS);
eq("sse chunk", rust.sse.chunk, sse.sseChunk({ a: 1, b: [1, 2] }));
eq(
  "sse chatChunk",
  rust.sse.chatChunk,
  sse.chatChunkSse({ id: "i", created: 1, model: "m", delta: { content: "x" } })
);
eq(
  "sse chatChunk finish",
  rust.sse.chatChunkFinish,
  sse.chatChunkSse({ id: "j", created: 2, model: "n", delta: { content: "y" }, finishReason: "stop" })
);

// --- modelMarkers ----------------------------------------------------------
const markerOut = (m) => {
  const r = markers.stripModelContextMarker(m);
  return { model: r.model ?? null, contextMarker: r.contextMarker ?? null };
};
eq("markers a", rust.modelMarkers.a, markerOut("claude-opus-5[1m]"));
eq("markers b", rust.modelMarkers.b, markerOut(" x[1M] "));
eq("markers c", rust.modelMarkers.c, markerOut("plain"));
eq("markers d", rust.modelMarkers.d, markerOut(null));
eq("markers e", rust.modelMarkers.e, markerOut("a[1m]b"));

// --- upstreamHeaders -------------------------------------------------------
// `Headers.forEach` iterates in sorted order, so the Rust input is the same
// sorted list — the function preserves source order, it does not sort.
const H = new Headers({
  "Retry-After": "5",
  "anthropic-ratelimit-x": "9",
  other: "n",
  "X-Should-Retry": "true",
});
const jsUpstream = upstream.upstreamResponseHeaders(H);
eq("upstream headers", rust.upstreamHeaders, jsUpstream);
eq(
  "upstream header key order",
  Object.keys(rust.upstreamHeaders),
  Object.keys(jsUpstream)
);

// --- clientDetector --------------------------------------------------------
const d = (pairs, body) =>
  detect.detectClientTool(Object.fromEntries(pairs), body ? { userAgent: body } : {});
eq("detect claudeUa", rust.clientDetector.claudeUa, d([["user-agent", "claude-cli/1"]]));
eq("detect xAppCli", rust.clientDetector.xAppCli, d([["x-app", "CLI"]]));
eq("detect codexOrigin", rust.clientDetector.codexOrigin, d([["originator", "codex_work"]]));
eq("detect copilot", rust.clientDetector.copilot, d([["user-agent", "githubcopilotchat/1"]]));
eq("detect antigravity", rust.clientDetector.antigravity, d([], "antigravity"));
eq("detect deepseek", rust.clientDetector.deepseek, d([["user-agent", "deepseek-tui"]]));
eq("detect codexDesktop", rust.clientDetector.codexDesktop, d([["user-agent", "codex desktop"]]));
eq("detect openaiIntent", rust.clientDetector.openaiIntent, d([["openai-intent", "conversation-panel"]]));
eq("detect initiator", rust.clientDetector.initiator, d([["x-initiator", "user"]]));
eq("detect initiatorCap", rust.clientDetector.initiatorCap, d([["X-Initiator", "user"]]));
eq("detect none", rust.clientDetector.none, d([["user-agent", "curl/8"]]));
eq("native 1", rust.clientDetector.native1, detect.isNativePassthrough("claude", "anthropic-compatible-x"));
eq("native 2", rust.clientDetector.native2, detect.isNativePassthrough("claude", "openai"));
eq("native 3", rust.clientDetector.native3, detect.isNativePassthrough(null, "claude"));
eq("native 4", rust.clientDetector.native4, detect.isNativePassthrough("github-copilot", "x"));
eq("native 5", rust.clientDetector.native5, detect.isNativePassthrough("codex", "codex"));

// --- codexToolSchema -------------------------------------------------------
const schema = {
  type: "object",
  properties: {
    a: { type: "string", pattern: "^\\p{Cc}$" },
    pattern: { type: "string", pattern: "ok" },
  },
  pattern: "^x$",
};
const stats = { removed: 0 };
const stripped = codex.stripCodexUnsupportedPatterns(schema, stats);
eq("codex hasEscape", rust.codexToolSchema.hasEscape, [
  codex.hasUnicodePropertyEscape("^\\p{Cc}$"),
  codex.hasUnicodePropertyEscape("^\\\\p{Cc}$"),
  codex.hasUnicodePropertyEscape("abc"),
  codex.hasUnicodePropertyEscape("\\P{L}"),
]);
eq("codex stripped", rust.codexToolSchema.stripped, stripped);
eq("codex removed", rust.codexToolSchema.removed, stats.removed);

// --- geminiCookies ---------------------------------------------------------
const gin = (s) => gemini.normalizeGeminiCookieInput(s);
const gval = (s) => gemini.normalizeGeminiValidationCookie(s) ?? null;
eq(
  "gemini inputs",
  rust.geminiCookies.inputs,
  [
    "  ",
    "PSIDVALUE",
    "__Secure-1PSID=abc",
    '{"cookies":{"a":"b","c":"  "}}',
    '{"a":"b"}',
    "Cookie: __Secure-1PSID=x",
    "x=1; y=2",
    '{"cookies":[]}',
  ].map(gin)
);
eq(
  "gemini validations",
  rust.geminiCookies.validations,
  [
    "PSIDVAL",
    "__Secure-1PSID=a",
    "__Secure-1PSID= ",
    "x=1",
    "Cookie: __Secure-1PSID=z",
    "__secure-1psid=a; q=1",
  ].map(gval)
);

// --- claudeSignature + base64 ---------------------------------------------
const sigCases = [
  "EjEyMzQ=", "Eg==", "Eg", "E!!g==", "E", "QUJD", "", "AQUJD",
  "RWpFeU16UT0=", "RQUJD", "cache#EjEyMzQ=", "sso#Eg==", "abc#sig", "Rxyz", "Axyz",
];
eq(
  "signature valid",
  rust.claudeSignature.valid.map(([s]) => s),
  sigCases
);
eq(
  "signature valid verdicts",
  Object.fromEntries(rust.claudeSignature.valid),
  Object.fromEntries(sigCases.map((s) => [s, sig.isValidClaudeSignature(s)]))
);
eq(
  "signature prefix verdicts",
  Object.fromEntries(rust.claudeSignature.prefix),
  Object.fromEntries(sigCases.map((s) => [s, sig.hasClaudeSignaturePrefix(s)]))
);
eq(
  "base64 matches node",
  Object.fromEntries(rust.base64),
  Object.fromEntries(rust.base64.map(([s]) => [s, Buffer.from(s, "base64").toString("hex")]))
);

// --- debugLog / zstdCompat -------------------------------------------------
eq("debugLog enabled shape", rust.debugLog.on, `[09:05:09] 🐛 [DBG:stream] hello`);
eq("debugLog disabled", rust.debugLog.off, null);
eq("debugLog isDev", typeof debugLog.isDebugEnabled, typeof true);
eq("acceptEncoding", rust.debugLog.acceptEncoding, zstd.ACCEPT_ENCODING);

// --- ollamaTransform -------------------------------------------------------
// Drive the real TransformStream and compare line by line.
const enc = new TextEncoder();
async function runOllama(chunks) {
  const { transformToOllama } = await js("open-sse/utils/ollamaTransform.js");
  const src = new ReadableStream({
    start(c) {
      for (const ch of chunks) c.enqueue(enc.encode(ch));
      c.close();
    },
  });
  return transformToOllama(new Response(src), "m").text();
}
eq(
  "ollama stopNoTools",
  rust.ollamaTransform.stopNoTools,
  await runOllama([
    'data: {"choices":[{"delta":{"content":"b"},"finish_reason":"stop"}]}\n\n',
  ])
);
eq(
  "ollama toolCalls",
  rust.ollamaTransform.toolCalls,
  await runOllama([
    'data: {"choices":[{"delta":{"content":"hi"}}]}\n',
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"t1","function":{"name":"f","arguments":"{\\"a\\""}}]}}]}\n',
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":1}"}}]},"finish_reason":"tool_calls"}]}\n',
  ])
);
eq("ollama badJson", rust.ollamaTransform.badJson, await runOllama(["data: notjson\n"]));
eq(
  "ollama doneMarker",
  rust.ollamaTransform.doneMarker,
  await runOllama(['data: {"choices":[{"delta":{"content":"a"}}]}\n\ndata: [DONE]\n\n'])
);
eq(
  "ollama toolsNoFinish",
  rust.ollamaTransform.toolsNoFinish,
  await runOllama([
    'data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"i","function":{"name":"f","arguments":""}}]}}]}\n\ndata: [DONE]\n\n',
  ])
);

// --- tagBlocks -------------------------------------------------------------
const tb = (t) => tagBlocks.findTagBlocks(t, /<tool>/g, /<\/tool>/g);
const tbAttr = (t) => tagBlocks.findTagBlocks(t, /<tool_call(?:\s[^<>]*)?>/g, /<\/tool_call>/g);
eq("tagBlocks adjacent", rust.tagBlocks.adjacent, tb("<tool>a</tool><tool>b</tool>"));
eq("tagBlocks unclosed", rust.tagBlocks.unclosed, tb("<tool>no close"));
eq("tagBlocks emptyInner", rust.tagBlocks.emptyInner, tb("<tool></tool>"));
eq("tagBlocks emoji", rust.tagBlocks.emoji, tb("x<tool>😀a</tool>y"));
eq("tagBlocks partialSecond", rust.tagBlocks.partialSecond, tb("<tool>a</tool><tool>b"));
eq("tagBlocks strayClose", rust.tagBlocks.strayClose, tb("</tool><tool>a</tool>"));
eq("tagBlocks attr", rust.tagBlocks.attr, tbAttr('a<tool_call foo="1">x</tool_call>'));
eq("tagBlocks attrNotATag", rust.tagBlocks.attrNotATag, tbAttr("<tool_callx>y</tool_call>"));
eq("tagBlocks attrBare", rust.tagBlocks.attrBare, tbAttr("<tool_call>y</tool_call>"));

// --- webCookieAuth ---------------------------------------------------------
const attempt = (fn) => {
  try {
    return { ok: fn() };
  } catch (e) {
    return { err: e.message };
  }
};
eq("web strip", rust.webCookieAuth.strip, [
  web.stripCookieInputPrefix(" Bearer abc "),
  web.stripCookieInputPrefix("Cookie: x=1"),
  web.stripCookieInputPrefix(""),
]);
eq("web json", rust.webCookieAuth.json, [
  attempt(() => web.parseJsonCookiesToHeader('[{"name":"a","value":"b"}]')),
  attempt(() => web.parseJsonCookiesToHeader('{"cookies":[]}')),
  attempt(() => web.parseJsonCookiesToHeader("nope")),
  attempt(() => web.parseJsonCookiesToHeader('[{"name":"a"}]')),
  attempt(() => web.parseJsonCookiesToHeader("[1]")),
]);
eq("web normCookie", rust.webCookieAuth.normCookie, [
  attempt(() => web.normalizeCookieHeaderInput("a=1")),
  attempt(() => web.normalizeCookieHeaderInput("[1")),
  attempt(() => web.normalizeCookieHeaderInput("[]")),
]);
eq("web normSess", rust.webCookieAuth.normSess, [
  attempt(() => web.normalizeSessionCookieHeader("abc", "sso")),
  attempt(() => web.normalizeSessionCookieHeader("x=1", "sso")),
  attempt(() => web.normalizeSessionCookieHeader('[{"name":"a","value":"b"}]', "sso")),
]);
eq(
  "web playwright",
  rust.webCookieAuth.playwright,
  web.toPlaywrightCookies("sso=1; __Host-x=2; path=/; empty=", ".ex.com")
);
eq("web extract", rust.webCookieAuth.extract, [
  web.extractCookieValue("foo=1; sso=eyJ; bar=2", "sso"),
  web.extractCookieValue("eyJ", "sso"),
  web.extractCookieValue("sso=eyJ", "sso"),
  web.extractCookieValue("x=1", "sso"),
]);
eq("web grok", rust.webCookieAuth.grok, [
  web.buildGrokCookieHeader("sso=V"),
  web.buildGrokCookieHeader("sso=V; sso-rw=R; cf_clearance=C"),
  web.buildGrokCookieHeader("x=1"),
]);
eq("web multi", rust.webCookieAuth.multi, web.normalizeSessionCookieHeaders(["a=1", "a=1", 3, "b=2"], "sso"));

// --- claudeCliVersion ------------------------------------------------------
// Read-only: no lookup/ensure call, which would hit the network.
const initial = ccv.getClaudeCliVersion();
const appliedJs = ccv.applyClaudeCliVersion({
  a: "x claude-cli/0.1.0 y claude-cli/2.0.0",
  b: "notclaude-cli/1.1.1",
  c: "claude-cli/1.1",
});
eq("ccv initial", rust.claudeCliVersion.initial, initial);
eq("ccv applied", rust.claudeCliVersion.applied, appliedJs);

// --- requestLogger (pure parts) -------------------------------------------
// formatTimestamp is not exported; verify the shape through a session folder
// name built with a known timestamp instead (see ADR-010 D-9).
const reqTs = rust.requestLogger.ts;
eq(
  "requestLogger ts shape",
  reqTs.map((s) => /^\d{8}_\d{6}_\d{3}$/.test(s)),
  [true, true]
);
eq(
  "requestLogger folder shape",
  rust.requestLogger.folder,
  [
    "claude_openai_antigravity-gemini-2.5_TS",
    "openai_codex_unknown_TS",
    "a_b_unknown_TS",
  ]
);

// --- cn ---------------------------------------------------------------------
const { cn } = await js("src/shared/utils/cn.js");
const cnCases = [
  ["a", "b"],
  ["a", undefined, "b", null],
  ["", "b"],
  [],
  ["  a   b  "],
  ["a\n\tb", "  c"],
  ["a b"],
  ["a　b"],
  ["a﻿b"],
  ["a​b"],
  ["   ", "\t\n"],
  ["a", "", "", "b", " "],
];
for (const [i, rustOut] of rust.cn.entries()) {
  const input = cnCases[i];
  eq(`cn ${i} ${JSON.stringify(input)}`, rustOut, cn(...input));
}

// --- connectionStatus -------------------------------------------------------
const conn = await js("src/shared/utils/connectionStatus.js");
const variantPairs = [
  [false, "active"],
  [false, "error"],
  [true, "active"],
  [true, "success"],
  [undefined, "success"],
  [undefined, "error"],
  [true, "expired"],
  [true, "unavailable"],
  [true, undefined],
  [true, "unknown"],
  [true, ""],
  [null, "active"],
];
for (const [i, rustOut] of rust.connectionStatus.variants.entries()) {
  const [isActive, status] = variantPairs[i];
  eq(
    `statusVariant ${i} (${String(isActive)},${String(status)})`,
    rustOut,
    conn.getStatusVariant(isActive, status)
  );
}

const connCases = [
  [],
  null,
  undefined,
  [{ provider: "aws", isActive: true }, { provider: "gh", isActive: false }],
  [{ provider: "gh", isActive: false }, { provider: "gh", isActive: true }],
  [{ provider: "gh" }],
  [{ isActive: false }, { provider: "gh", isActive: false }],
  [{ provider: "", isActive: false }, { provider: 0, isActive: false }, { provider: null, isActive: false }],
  [{ provider: "z", isActive: false }, { provider: "a", isActive: false }, { provider: "z", isActive: false }],
  [{ provider: "a", isActive: false }, { provider: "b" }, { provider: "a", isActive: false }],
  [{ provider: "a", isActive: null }],
  [{ provider: "A", isActive: false }, { provider: "a", isActive: false }],
];
for (const [i, rustOut] of rust.connectionStatus.deactivated.entries()) {
  const input = connCases[i];
  eq(
    `deactivated ${i}`,
    rustOut,
    [...conn.getDeactivatedProviderIds(input)]
  );
}

// --- clineAuth --------------------------------------------------------------
const cline = await js("open-sse/shared/clineAuth.js");
const tokenCases = [
  undefined,
  null,
  "",
  "   ",
  " clp_abc ",
  "plain",
  "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig",
  "workos:eyJabc.def",
  "WorkOS:eyJabc.def",
  "eyJabc",
  "eyJ.abc",
  "xeyJabc.def",
  "eyJ!abc.def",
];
for (const [i, rustOut] of rust.clineAuth.tokens.entries()) {
  const token = tokenCases[i];
  eq(`cline accessToken ${i} ${JSON.stringify(token)}`, rustOut, cline.getClineAccessToken(token));
  eq(
    `cline authHeader ${i}`,
    rust.clineAuth.authHeaders[i],
    cline.getClineAuthorizationHeader(token)
  );
}

const extraCases = [
  {},
  { "X-Title": "custom", Accept: "application/json" },
  { Authorization: "Bearer old" },
  { "X-PLATFORM": "overridden" },
];
for (const [i, rustOut] of rust.clineAuth.headers.entries()) {
  const headers = cline.buildClineHeaders(tokenCases[i], extraCases[i]);
  eq(`cline headers ${i}`, rustOut, Object.entries(headers));
}
eq(
  "cline headers no-token order",
  rust.clineAuth.headersNoToken,
  Object.entries(cline.buildClineHeaders(undefined, {}))
);

// --- shared/utils/index.js --------------------------------------------------
const shared = await js("src/shared/utils/index.js");
const errorCodes = [
  undefined,
  null,
  "",
  "HTTP 429",
  "1500 503",
  "no code",
  "x401y",
  "x 401 y",
  "(503)",
  "401abc",
  "abc401",
  "a_401",
  "status: 500 and 404",
  "Rate limit exceeded for 429 requests",
];
for (const [i, rustOut] of rust.sharedIndex.errorCodes.entries()) {
  eq(`getErrorCode ${i}`, rustOut, shared.getErrorCode(errorCodes[i]));
}

// The clock is injected (ADR-008 rule 5). Sub-second precision would make the
// two sides read different `Date.now()` values, so the clock is pinned by
// overriding it for the JS calls below.
const NOW = 1_700_000_000_000;
const realNow = Date.now;
Date.now = () => NOW;
try {
  const offsets = [0, 59_999, 60_000, 59 * 60_000, 60 * 60_000, 23 * 3_600_000, 24 * 3_600_000, 30 * 86_400_000];
  const jsRelative = offsets.map((ms) => shared.getRelativeTime(new Date(NOW - ms).toISOString()));
  for (const [i, rustOut] of rust.sharedIndex.relativeTime.entries()) {
    eq(`getRelativeTime ${offsets[i]}ms`, rustOut, jsRelative[i]);
  }
  eq("getRelativeTime NaN", rust.sharedIndex.relativeTimeNan, shared.getRelativeTime("bogus"));
  eq(
    "getRelativeTime falsy",
    rust.sharedIndex.relativeTimeFalsy,
    [shared.getRelativeTime(""), shared.getRelativeTime(null), shared.getRelativeTime(undefined)]
  );
} finally {
  Date.now = realNow;
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
