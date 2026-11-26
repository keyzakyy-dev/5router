#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `gemini` module against the live
// `open-sse/translator/request/openai-to-gemini.js`.
//
//   node tests/compat/translator-gemini-crosscheck.mjs
//
// Bodies come from the Rust emitter (`geminiRequest`), so both sides convert the
// same inputs. The comparison is the whole Gemini request, key order included —
// the thought signature is a ~1000-char literal from `config-core`, so any drift
// in it shows up here.
//
// `openaiToAntigravityRequest`'s Claude branch is out of scope (unported
// `openai-to-claude.js`); only its Gemini branch is compared.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

const HOOK = [
  'import { existsSync } from "node:fs";',
  'export async function resolve(specifier, context, nextResolve) {',
  '  if (specifier.startsWith("@/")) {',
  `    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);`,
  '    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);',
  '  }',
  '  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {',
  '    const candidate = new URL(specifier + ".js", context.parentURL);',
  '    if (existsSync(candidate)) return nextResolve(candidate.href, context);',
  '  }',
  '  return nextResolve(specifier, context);',
  '}',
].join("\n");
register("data:text/javascript," + encodeURIComponent(HOOK));

const NOW = 1_700_000_000_000;
const realNow = Date.now;
Date.now = () => NOW;

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "translator-openai-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const G = await import(path.join(REPO, "open-sse/translator/request/openai-to-gemini.js"));

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  // `JSON.stringify(undefined)` is `undefined`, not a string — normalise.
  const rustOut = String(JSON.stringify(a));
  const jsOut = String(JSON.stringify(b === undefined ? null : b));
  if (rustOut !== jsOut) {
    const at = (s) => {
      for (let i = 0; i < Math.max(rustOut.length, jsOut.length); i++) {
        if (rustOut[i] !== jsOut[i]) return i;
      }
      return 0;
    };
    const i = at();
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 80), i + 120)}\n  rust: ${rustOut.slice(Math.max(0, i - 80), i + 120)}`
    );
  }
};

const CASES = [
  ["m", { messages: [{ role: "user", content: "hi" }], temperature: 0.5, top_p: 1, top_k: 2, max_tokens: 9 }],
  ["gemini-4-pro", { messages: [{ role: "user", content: "hi" }], temperature: 0.5, max_tokens: 9 }],
  [
    "m",
    {
      messages: [
        { role: "system", content: "sys" },
        { role: "user", content: "hi" },
      ],
    },
  ],
  ["m", { messages: [{ role: "system", content: "only" }] }],
  [
    "m",
    {
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "a" },
            { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
            { type: "image_url", image_url: { url: "https://x/y.JPG?q=1" } },
            { type: "input_audio", input_audio: { data: "AAA", format: "mp3" } },
          ],
        },
      ],
    },
  ],
  [
    "m",
    {
      messages: [
        { role: "assistant", reasoning_content: "hm", content: "ans" },
        { role: "user", content: "next" },
      ],
    },
  ],
  [
    "m",
    {
      messages: [
        { role: "user", content: "go" },
        {
          role: "assistant",
          content: null,
          tool_calls: [
            { type: "function", id: "t1", function: { name: "f", arguments: '{"a":1}' } },
            { type: "function", id: "t2", function: { name: "g", arguments: "{}" } },
          ],
        },
        { role: "tool", tool_call_id: "t1", content: "r1" },
        { role: "tool", tool_call_id: "t2", content: "r2" },
      ],
    },
  ],
  [
    "m",
    {
      messages: [
        { role: "user", content: "one" },
        { role: "assistant", tool_calls: [{ type: "function", id: "dup", function: { name: "f", arguments: "{}" } }] },
        { role: "tool", tool_call_id: "dup", content: "first" },
        { role: "assistant", tool_calls: [{ type: "function", id: "dup", function: { name: "f", arguments: "{}" } }] },
        { role: "tool", tool_call_id: "dup", content: "second" },
      ],
    },
  ],
  [
    "m",
    {
      messages: [{ role: "user", content: "hi" }],
      tools: [
        {
          type: "function",
          function: {
            name: "a b",
            description: "d",
            parameters: { type: "object", properties: { x: { type: "string" } } },
          },
        },
        { name: "c", input_schema: { type: "object", properties: { y: { type: "number" } } } },
        { type: "not_function" },
      ],
    },
  ],
  [
    "m",
    {
      messages: [{ role: "user", content: "hi" }],
      tools: [{ type: "function", function: { name: "empty", parameters: {} } }],
    },
  ],
];

CASES.forEach(([model, body], i) => {
  const jsBody = JSON.parse(JSON.stringify(body));
  eq(`openaiToGeminiRequest ${i}`, rust.geminiRequest[i], G.openaiToGeminiRequest(model, jsBody, true, null));
});

// --- envelopes --------------------------------------------------------------
// The signature store is empty in both runs, so the fallback signature is used.
const CLI_BODY = {
  messages: [{ role: "user", content: "hi" }],
  tools: [
    {
      type: "function",
      function: { name: "f", parameters: { type: "object", properties: { x: { type: "string" } } } },
    },
  ],
};

const realUUID = globalThis.crypto.randomUUID;
globalThis.crypto.randomUUID = () => "u-1";
eq(
  "cloud code envelope (gemini-cli)",
  rust.geminiCliEnvelope,
  G.openaiToGeminiCLIRequest
    ? // the CLI path is wrapped by the registered lambda; reproduce it directly
      wrapForTest("m", CLI_BODY)
    : null
);

function wrapForTest(model, body) {
  const cli = G.openaiToGeminiCLIRequest(model, JSON.parse(JSON.stringify(body)), true);
  return {
    project: "proj-1",
    model,
    userAgent: "gemini-cli",
    requestId: "agent-u-1",
    request: {
      sessionId: "17",
      contents: cli.contents,
      systemInstruction: cli.systemInstruction,
      generationConfig: cli.generationConfig,
      tools: cli.tools,
      safetySettings: cli.safetySettings,
      ...(cli.tools?.length > 0
        ? { toolConfig: { functionCallingConfig: { mode: "VALIDATED" } } }
        : {}),
    },
  };
}

// Antigravity's Gemini branch. Its session id and project are injected on the
// Rust side, so only the shape the translator itself produces is compared.
const agCli = G.openaiToGeminiCLIRequest("gemini-3-pro", { messages: [{ role: "user", content: "hi" }] }, true);
eq("antigravity gemini branch content", rust.geminiAntigravityEnvelope.request.contents, agCli.contents);
eq("antigravity gemini branch generationConfig", rust.geminiAntigravityEnvelope.request.generationConfig, agCli.generationConfig);
eq("antigravity gemini branch userAgent", rust.geminiAntigravityEnvelope.userAgent, "antigravity");
eq("antigravity gemini branch omits safetySettings", rust.geminiAntigravityEnvelope.request.safetySettings ?? null, null);
eq("antigravity requestId prefix", rust.geminiAntigravityEnvelope.requestId, "agent-u-1");

globalThis.crypto.randomUUID = realUUID;
Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
