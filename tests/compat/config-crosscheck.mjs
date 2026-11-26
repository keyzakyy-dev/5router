#!/usr/bin/env node
// Cross-check the pure config ports against the live JS modules they mirror.
// Imports the real JS (not copies), so a drift in either side fails here.
//
//   node tests/compat/config-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const { resolveInputType } = await js("open-sse/config/embeddingParams.js");
const { checkFallbackError, getQuotaCooldown } = await js("open-sse/services/accountFallback.js");
const { ERROR_TYPES, DEFAULT_ERROR_MESSAGES } = await js("open-sse/config/errorConfig.js");
const { supportsGrokCliReasoningEffort } = await js("open-sse/config/grokCli.js");
const runtime = await js("open-sse/config/runtimeConfig.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}: js=${JSON.stringify(b)} rust/js=${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

// The Rust side is exercised through its unit tests; here we assert that the
// JS behaviour we encoded agrees with the live module for the same inputs.
// Each block states the Rust expectation inline, so a JS change that invalidates
// a Rust test shows up as a mismatch here.
eq("resolveInputType no params", resolveInputType(undefined, "query"), null);
eq("resolveInputType default", resolveInputType(["input_type"], "bogus"), "query");
eq("resolveInputType passage", resolveInputType(["input_type"], " PASSAGE "), "passage");
eq("resolveInputType symmetric", resolveInputType(["dimensions"], "query"), null);

eq("quotacooldown 0", getQuotaCooldown(0), 2000);
eq("quotacooldown 3", getQuotaCooldown(3), 8000);
eq("quotacooldown clamp", getQuotaCooldown(99), 300000);

const fb = (s, t, l = 0, p = null) => checkFallbackError(s, t, l, p);
eq("fallback: text beats status", fb(429, "Rate limit exceeded", 0).newBackoffLevel, 1);
eq("fallback: codex scoped", fb(400, "Model is not supported when using Codex with a ChatGPT account", 0, "codex").cooldownMs, 1800000);
eq("fallback: other provider 400 is request-scoped", [fb(400, "x", 0, "openai").shouldFallback, fb(400, "x", 0, "openai").requestScoped], [false, true]);
eq("fallback: nvidia degraded", [fb(400, "cluster degraded", 0, "nvidia").modelScoped, fb(400, "cluster degraded", 0, "nvidia").cooldownMs], [true, 900000]);
eq("fallback: 401 account scoped", fb(401, null, 0).cooldownMs, 120000);
eq("fallback: 500 transient", fb(500, "boom", 0).cooldownMs, 30000);

eq("error type 403", [ERROR_TYPES[403].type, ERROR_TYPES[403].code], ["permission_error", "insufficient_quota"]);
eq("error msg 504", DEFAULT_ERROR_MESSAGES[504], "Gateway timeout");

eq("grok effort yes", supportsGrokCliReasoningEffort("grok-4.5-mini"), true);
eq("grok effort no", supportsGrokCliReasoningEffort("grok-4.50"), false);

eq("runtime constants", [runtime.DEFAULT_MAX_TOKENS, runtime.DEFAULT_MIN_TOKENS, runtime.TOKEN_SAVER_HEADER], [64000, 32000, "x-9router-token-saver"]);
eq("memory config", runtime.MEMORY_CONFIG, { sessionTtlMs: 7200000, sessionCleanupIntervalMs: 1800000, dnsCacheTtlMs: 300000, proxyDispatchersMaxSize: 20 });
eq("retry table", runtime.DEFAULT_RETRY_CONFIG[502], { attempts: 3, delayMs: 3000 });
eq("cache ttl", runtime.CACHE_TTL, { userInfo: 300, modelAlias: 3600 });

// ---------------------------------------------------------------------------
// Cluster 1a — the Rust crate emits every table and the JS side compares it
// against the live modules. Nothing below restates a Rust value by hand.
// ---------------------------------------------------------------------------
const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
);

const {
  AWS_SIGV4, AWS_CREDENTIAL_MODE, AWS_CREDENTIAL_REFRESH_LEAD_MS, AWS_CREDENTIAL_NO_EXPIRY_TTL_MS,
  AWS_CREDENTIAL_RESOLVE_TIMEOUT_MS, AWS_CREDENTIAL_PROVIDERS_MODULE, AWS_REGION_PATTERN,
  AWS_PROFILE_PATTERN, BEDROCK, AWS_EVENTSTREAM,
} = await js("open-sse/config/awsConstants.js");
const kiro = await js("open-sse/config/kiroClient.js");
const media = await js("open-sse/config/mediaConfig.js");
const { MODEL_INFO, getModelInfo } = await js("open-sse/config/models.js");
const { ollamaModels } = await js("open-sse/config/ollamaModels.js");
const { GOOGLE_TTS_LANGUAGES } = await js("open-sse/config/googleTtsLanguages.js");
const {
  TTS_MODELS_CONFIG, getTtsVoicesForModel, buildTtsProviderModels,
} = await js("open-sse/config/ttsModels.js");
const { CODEX_DEFAULT_INSTRUCTIONS } = await js("open-sse/config/codexInstructions.js");
const think = await js("open-sse/config/defaultThinkingSignature.js");

eq("1a aws sigv4", rust.aws.sigv4Algorithm, AWS_SIGV4.algorithm);
eq("1a aws credential modes", [rust.aws.credentialModeStatic, rust.aws.credentialModeProfile],
  [AWS_CREDENTIAL_MODE.STATIC, AWS_CREDENTIAL_MODE.PROFILE]);
eq("1a aws credential numbers", [
  rust.aws.refreshLeadMs, rust.aws.noExpiryTtlMs, rust.aws.resolveTimeoutMs,
], [AWS_CREDENTIAL_REFRESH_LEAD_MS, AWS_CREDENTIAL_NO_EXPIRY_TTL_MS, AWS_CREDENTIAL_RESOLVE_TIMEOUT_MS]);
eq("1a aws providers module", rust.aws.providersModule, AWS_CREDENTIAL_PROVIDERS_MODULE);
eq("1a bedrock scalars", [rust.aws.bedrock.service, rust.aws.bedrock.defaultRegion, rust.aws.bedrock.anthropicVersion,
  rust.aws.bedrock.streamPath, rust.aws.bedrock.invokePath, rust.aws.bedrock.chunkEventName,
  rust.aws.bedrock.terminalEventType, rust.aws.bedrock.probePath, rust.aws.bedrock.probeTimeoutMs,
  rust.aws.bedrock.errorTypeHeader, rust.aws.bedrock.accessDeniedErrorType],
  [BEDROCK.service, BEDROCK.defaultRegion, BEDROCK.anthropicVersion, BEDROCK.streamPath,
   BEDROCK.invokePath, BEDROCK.chunkEventName, BEDROCK.terminalEventType, BEDROCK.probePath,
   BEDROCK.probeTimeoutMs, BEDROCK.errorTypeHeader, BEDROCK.accessDeniedErrorType]);
eq("1a bedrock hints", [rust.aws.bedrock.claudeHint, rust.aws.bedrock.openaiHint],
  [BEDROCK.modelFamilyHints.claude, BEDROCK.modelFamilyHints.openai]);
eq("1a eventstream bounds", [rust.aws.eventstream.maxMessageBytes, rust.aws.eventstream.maxHeadersBytes],
  [AWS_EVENTSTREAM.maxMessageBytes, AWS_EVENTSTREAM.maxHeadersBytes]);
eq("1a region regex parity",
  Object.fromEntries(rust.aws.regionCases.map((c) => [c.input, c.valid])),
  Object.fromEntries(rust.aws.regionCases.map((c) => [c.input, AWS_REGION_PATTERN.test(c.input)])));
eq("1a profile regex parity",
  Object.fromEntries(rust.aws.profileCases.map((c) => [c.input, c.valid])),
  Object.fromEntries(rust.aws.profileCases.map((c) => [c.input, AWS_PROFILE_PATTERN.test(c.input)])));
eq("1a bedrock family regex parity",
  Object.fromEntries(rust.aws.familyCases.map((c) => [c.input, [c.claude, c.openai]])),
  Object.fromEntries(rust.aws.familyCases.map((c) => [c.input, [
    BEDROCK.modelFamilyPatterns.claude.test(c.input), BEDROCK.modelFamilyPatterns.openai.test(c.input)]])));

eq("1a kiro identity", [
  rust.kiro.ideVersion, rust.kiro.sdkVersion, rust.kiro.agentOs, rust.kiro.agentOsVersion,
  rust.kiro.nodeVersion, rust.kiro.streaming, rust.kiro.runtime,
], [
  kiro.KIRO_IDE_VERSION, kiro.KIRO_SDK_VERSION, kiro.KIRO_AGENT_OS, kiro.KIRO_AGENT_OS_VERSION,
  kiro.KIRO_NODE_VERSION, kiro.KIRO_SDK_CLIENTS.streaming, kiro.KIRO_SDK_CLIENTS.runtime,
]);

eq("1a media limits", [rust.media.maxImageBytes, rust.media.fetchTimeoutMs],
  [media.MAX_IMAGE_BYTES, media.FETCH_TIMEOUT_MS]);
eq("1a media signatures", rust.media.signatures, media.IMAGE_SIGNATURES.map((s) => ({
  sig: s.sig, offset: s.offset, mime: s.mime, verifyWebp: !!s.verifyWebp,
})));
eq("1a media blocked hosts", [...rust.media.blockedHosts].sort(), [...media.BLOCKED_HOSTS].sort());

eq("1a model info override table is empty", Object.keys(MODEL_INFO).length, 0);
eq("1a model info default", rust.modelInfo.default,
  { types: getModelInfo("anything").type, contextWindow: getModelInfo("anything").contextWindow });

eq("1a ollama tags body", rust.ollama, ollamaModels);

eq("1a google tts languages", rust.googleTtsLanguages, GOOGLE_TTS_LANGUAGES);
eq("1a tts providers", rust.ttsProviders, Object.entries(TTS_MODELS_CONFIG).map(([name, cfg]) => {
  const o = { name };
  if (cfg.models) o.models = cfg.models;
  if (cfg.defaults) o.defaults = cfg.defaults;
  if (cfg.voices) o.voices = cfg.voices;
  if (cfg.allVoices) o.allVoices = cfg.allVoices;
  return o;
}));
eq("1a build tts keys", rust.buildTtsKeys, Object.keys(buildTtsProviderModels()));
eq("1a tts voices lookup", rust.ttsVoicesFor, {
  "openai/tts-1": getTtsVoicesForModel("openai", "tts-1"),
  "gemini/unknown": getTtsVoicesForModel("gemini", "unknown-model"),
  "elevenlabs/eleven_v4": getTtsVoicesForModel("elevenlabs", "eleven_v4"),
  "nope/x": getTtsVoicesForModel("nope", "x"),
});

eq("1a codex instructions text", rust.instructions.codex, CODEX_DEFAULT_INSTRUCTIONS);
eq("1a codex instructions byte length", rust.instructions.codexBytes, Buffer.byteLength(CODEX_DEFAULT_INSTRUCTIONS, "utf8"));
eq("1a codex utf16 length", rust.instructions.codexUtf16Length, CODEX_DEFAULT_INSTRUCTIONS.length);
eq("1a thinking signatures text", [
  rust.instructions.claudeSig, rust.instructions.agSig,
  rust.instructions.vertexSig, rust.instructions.geminiCliSig, rust.instructions.text,
], [
  think.DEFAULT_THINKING_CLAUDE_SIGNATURE, think.DEFAULT_THINKING_AG_SIGNATURE,
  think.DEFAULT_THINKING_VERTEX_SIGNATURE, think.DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
  think.DEFAULT_THINKING_TEXT,
]);

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
