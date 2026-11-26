#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s Claude ↔ OpenAI pair against the
// live `open-sse/translator/{request,response}/claude-to-openai.js`.
//
//   node tests/compat/translator-claude-crosscheck.mjs
//
// Request cases come from the emitter (`claudeRequest`); the response scripts
// are mirrored here so each step can run against one live state object.
// `Date.now` is stubbed to the emitter's constant.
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

const reqMod = await import(path.join(REPO, "open-sse/translator/request/claude-to-openai.js"));
const resMod = await import(path.join(REPO, "open-sse/translator/response/claude-to-openai.js"));
// The response translator expects an engine state (`initState`), not `{}`.
const { initState } = await import(path.join(REPO, "open-sse/translator/index.js"));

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

// --- claudeToOpenAIRequest --------------------------------------------------
const REQUEST_CASES = [
  [
    "m",
    {
      max_tokens: 100,
      temperature: 0.2,
      system: "plain system",
      messages: [
        { role: "user", content: "hi" },
        { role: "assistant", content: [{ type: "text", text: "a" }] },
      ],
      tools: [{ name: "f", description: "d", input_schema: { type: "object" } }],
      tool_choice: { type: "tool", name: "f" },
      reasoning_effort: "low",
    },
    true,
    {},
  ],
  [
    "m",
    {
      system: [
        { type: "text", text: "x-anthropic-billing-header: a\nreal" },
        { type: "text", text: "second", cache_control: { type: "ephemeral" } },
        { type: "text", text: "x-anthropic-billing-header: b\n", cache_control: { k: 1 } },
      ],
      messages: [{ role: "user", content: [{ type: "text", text: "q" }] }],
      tool_choice: "any",
    },
    true,
    { preserveCacheControl: true },
  ],
  ["m", { system: [{ type: "text", text: "s" }], messages: [] }, true, {}],
  [
    "m",
    {
      messages: [
        { role: "system", content: [{ type: "text", text: "mid" }] },
        { role: "system", content: "  " },
        {
          role: "user",
          content: [
            { type: "image", source: { type: "base64", media_type: "image/png", data: "QUJD" } },
            { type: "text", text: "see" },
          ],
        },
        { role: "assistant", content: [{ type: "tool_use", id: "t1", name: "f", input: { a: 1 } }] },
        { role: "user", content: [{ type: "tool_result", tool_use_id: "t1", content: "ok" }] },
      ],
    },
    undefined,
    {},
  ],
  [
    "m",
    {
      messages: [
        { role: "assistant", content: [{ type: "tool_use", id: "t1", name: "f", input: {} }] },
        {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "t1",
              content: [
                { type: "text", text: "a" },
                { type: "text", text: "b" },
                { type: "image", source: { type: "base64", media_type: "image/png", data: "QQ==" } },
              ],
            },
          ],
        },
      ],
    },
    true,
    {},
  ],
  [
    "m",
    {
      max_tokens: 0,
      messages: [{ role: "user", content: [] }],
      output_config: { effort: "high" },
      reasoning: { effort: "low" },
    },
    false,
    {},
  ],
];
REQUEST_CASES.forEach(([model, body, stream, opts], i) => {
  const jsBody = JSON.parse(JSON.stringify(body));
  const result =
    stream === undefined
      ? reqMod.claudeToOpenAIRequest(model, jsBody, undefined, undefined, opts)
      : reqMod.claudeToOpenAIRequest(model, jsBody, stream, undefined, opts);
  eq(`claudeToOpenAIRequest ${i}`, rust.claudeRequest[i], result);
});

// --- claudeToOpenAIResponse -------------------------------------------------
const CLAUDE_EVENTS = [
  {
    type: "message_start",
    message: {
      id: "msg_1",
      model: "claude-x",
      usage: { input_tokens: 4, cache_read_input_tokens: 2, cache_creation_input_tokens: 1 },
    },
  },
  { type: "content_block_start", index: 0, content_block: { type: "text" } },
  { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "He" } },
  { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "hm" } },
  { type: "content_block_stop", index: 0 },
  { type: "content_block_start", index: 1, content_block: { type: "tool_use", id: "t1", name: "f" } },
  { type: "content_block_delta", index: 1, delta: { type: "input_json_delta", partial_json: '{"a":' } },
  { type: "content_block_start", index: 2, content_block: { type: "server_tool_use" } },
  { type: "content_block_delta", index: 2, delta: { type: "text_delta", text: "skip" } },
  { type: "content_block_stop", index: 2 },
  { type: "message_delta", usage: { output_tokens: 5 }, delta: { stop_reason: "tool_use" } },
  { type: "message_stop" },
  { type: "unknown" },
];
const state = initState("claude");
// Production serialises each chunk the moment it is enqueued. The source also
// keeps an alias to the live tool-call object inside the chunk it already
// returned, so a later `input_json_delta` mutates that earlier chunk too —
// snapshotting here is what a stream writer sees, and is the only way the
// comparison matches what reaches the client.
const snapshot = (out) => (out === null ? null : JSON.parse(JSON.stringify(out)));
const results = CLAUDE_EVENTS.map((event) =>
  snapshot(resMod.claudeToOpenAIResponse(JSON.parse(JSON.stringify(event)), state))
);
results.forEach((out, i) => eq(`claudeToOpenAIResponse ${i}`, rust.claudeEvents[i], out));

// A refusal turn: no content blocks, an explanation, then `message_stop` after
// the finish chunk already went out.
const refusalState = initState("claude");
const refusal = [
  { type: "message_start", message: { id: "msg_r", model: "c" } },
  {
    type: "message_delta",
    delta: { stop_reason: "refusal", stop_details: { explanation: "nope" } },
  },
  { type: "message_stop" },
].map((event) => snapshot(resMod.claudeToOpenAIResponse(event, refusalState)));
eq("claude refusal", rust.claudeRefusal, refusal);

// `message_stop` with no earlier `message_delta`.
const lateState = initState("claude");
const lateStart = [
  { type: "message_start", message: { id: "msg_l", model: "c", usage: { input_tokens: 2, output_tokens: 1 } } },
].map((event) => snapshot(resMod.claudeToOpenAIResponse(event, lateState)));
eq("claude late start", rust.claudeLateStart, lateStart);
const lateStop = snapshot(resMod.claudeToOpenAIResponse({ type: "message_stop" }, lateState));
eq("claude late stop", rust.claudeLateStop, lateStop);

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
