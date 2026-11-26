#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s Ollama pair against the live
// `open-sse/translator/request/openai-to-ollama.js` and
// `.../response/ollama-to-openai.js`.
//
//   node tests/compat/translator-ollama-crosscheck.mjs
//
// Inputs come from the Rust emitter (`-p translator-openai-core --example emit`)
// so both sides run the same lists. `Date.now` is stubbed to the emitter's
// constant because ids and `created` derive from it.
//
// The translator modules import `../index.js`, which pulls the whole engine; a
// resolver hook maps the `@/` alias and extension-less relative imports so the
// two files load in isolation.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");

register(
  `data:text/javascript,${encodeURIComponent(`
import { existsSync } from "node:fs";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    const base = ${JSON.stringify(SRC)} + "/" + specifier.slice(2);
    return nextResolve(existsSync(base + ".js") ? base + ".js" : base, context);
  }
  if (specifier.startsWith(".") && !/\\.[cm]?js$/.test(specifier)) {
    const candidate = new URL(specifier + ".js", context.parentURL);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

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

const reqMod = await import(path.join(REPO, "open-sse/translator/request/openai-to-ollama.js"));
const resMod = await import(path.join(REPO, "open-sse/translator/response/ollama-to-openai.js"));

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b === undefined ? null : b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

// --- openaiToOllamaRequest --------------------------------------------------
const REQUEST_CASES = [
  [
    "m",
    {
      messages: [
        { role: "assistant", tool_calls: [{ id: "c1", function: { name: "f", arguments: '{"a":1}' } }] },
        { role: "tool", tool_call_id: "c1", content: "r" },
        {
          role: "user",
          content: [
            { type: "text", text: "a" },
            { type: "text", text: "b" },
            { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
          ],
        },
        { role: "assistant", content: "hi" },
        { role: "user", content: "" },
      ],
      temperature: 0.5,
      max_tokens: 10,
      top_p: 0.9,
      tools: [{ x: 1 }],
      tool_choice: "auto",
    },
    true,
  ],
  ["m", { messages: [] }, undefined],
  ["m", { messages: "notarray", temperature: null, tools: [], tool_choice: "" }, false],
  [
    "m",
    {
      messages: [
        { role: "user", content: "plain" },
        { role: "tool", content: "unmatched" },
        { role: "tool", tool_call_id: "zz", content: "named", name: "n1" },
        { role: "tool", tool_call_id: "zz", content: "" },
        { role: "assistant" },
      ],
    },
    true,
  ],
  [
    "m",
    {
      messages: [
        {
          role: "assistant",
          content: "c",
          tool_calls: [
            { index: 2, function: { name: "g", arguments: "notjson" } },
            { function: { name: "h" } },
            { function: { arguments: { k: [1, 2] } } },
          ],
        },
      ],
    },
    true,
  ],
  [
    "m",
    {
      messages: [
        {
          role: "user",
          content: [
            { type: "image_url", image_url: "data:image/jpeg;base64,QQ==" },
            { type: "image_url", image_url: { url: "https://x/y.png" } },
            { type: "image_url", image_url: {} },
            { type: "image_url" },
            { type: "text", text: "" },
          ],
        },
      ],
    },
    true,
  ],
  ["m", { messages: [{ role: "user", content: [{ type: "text", text: 5 }] }] }, true],
];
REQUEST_CASES.forEach(([model, body, stream], i) => {
  // `stream` omitted is `undefined`, which drops the key — pass it explicitly as
  // the source would receive it.
  const jsBody = JSON.parse(JSON.stringify(body));
  const result = stream === undefined
    ? reqMod.openaiToOllamaRequest(model, jsBody, undefined)
    : reqMod.openaiToOllamaRequest(model, jsBody, stream);
  eq(`openaiToOllamaRequest ${i}`, rust.request[i], result);
});

// --- ollamaToOpenAIResponse -------------------------------------------------
const STREAM_CASES = [
  { model: "om", message: { role: "assistant", content: "He" } },
  { message: { thinking: "hm" } },
  { message: {} },
  {
    message: {
      content: "",
      tool_calls: [
        { function: { index: 0, name: "f", arguments: '{"a":' } },
        { id: "keep", function: { name: "g", arguments: { b: 2 } } },
      ],
    },
  },
  { message: { content: "llo" } },
  { done: true, done_reason: "length", prompt_eval_count: 3, eval_count: 4 },
  "string",
  null,
];
const state = { model: "fallback" };
STREAM_CASES.forEach((chunk, i) => {
  eq(`ollamaToOpenAIResponse ${i}`, rust.stream[i], resMod.ollamaToOpenAIResponse(chunk, state));
});
eq("stream accumulatedContent", rust.streamState.content, state.accumulatedContent ?? "");
eq("stream accumulatedThinking", rust.streamState.thinking, state.accumulatedThinking ?? "");
eq("stream hadToolCalls", rust.streamState.hadToolCalls, state.hadToolCalls === true);

// A tool-call stream whose final chunk has no `done_reason`.
const toolState = {};
const toolOut = [
  { model: "tm", message: { tool_calls: [{ function: { name: "f", arguments: "{}" } }] } },
  { done: true },
].map((chunk) => resMod.ollamaToOpenAIResponse(chunk, toolState) ?? null);
eq("streamToolFinish", rust.streamToolFinish, toolOut);

const emptyOut = resMod.ollamaToOpenAIResponse({ model: "em", done: true }, {}) ?? null;
eq("streamEmptyDone", rust.streamEmptyDone, emptyOut);

// --- ollamaBodyToOpenAI -----------------------------------------------------
const BODY_CASES = [
  {
    model: "om",
    message: { content: "hi", tool_calls: [{ function: { name: "f", arguments: { a: 1 } } }] },
    done_reason: "stop",
    prompt_eval_count: 3,
    eval_count: 2,
  },
  { message: { content: "", thinking: "t" }, done_reason: "length" },
  { message: {}, done_reason: "tool_calls" },
  { done_reason: "weird", prompt_eval_count: 1, eval_count: 1 },
  { message: { content: "x", tool_calls: "notarray" } },
];
BODY_CASES.forEach((body, i) =>
  eq(`ollamaBodyToOpenAI ${i}`, rust.body[i], resMod.ollamaBodyToOpenAI(JSON.parse(JSON.stringify(body))))
);

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
