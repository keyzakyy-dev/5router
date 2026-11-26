#!/usr/bin/env node
// Crosscheck for `claude-message-core` against the live
// `open-sse/translator/concerns/claudeMessage.js`.
//
//   node tests/compat/claude-message-crosscheck.mjs
//
// Full-value comparison: the function returns a response body, so key order and
// every field matter.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

// `openAICompletionToClaudeMessage` calls `Date.now()` for its fallback ids.
const NOW = 1_700_000_000_000;
const realNow = Date.now;
Date.now = () => NOW;

const { openAICompletionToClaudeMessage } = await js(
  "open-sse/translator/concerns/claudeMessage.js"
);

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "claude-message-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
).results;

// The same literals the Rust example emits, in the same order.
const CASES = [
  {},
  { choices: [] },
  { choices: [null] },
  { choices: [{}] },
  {
    id: "chatcmpl-abc",
    model: "m",
    choices: [{ message: { content: "hi" }, finish_reason: "stop" }],
    usage: { prompt_tokens: 3, completion_tokens: 4 },
  },
  { id: "msg_keep", choices: [{ message: { content: "" }, finish_reason: "length" }] },
  { id: "", model: "", choices: [{ message: {}, finish_reason: "tool_calls" }] },
  {
    choices: [
      {
        message: {
          reasoning_content: "why",
          content: "text",
          tool_calls: [{ id: "call_1", function: { name: "f", arguments: '{"a":1}' } }],
        },
      },
    ],
  },
  { choices: [{ message: { reasoning: "alias", content: "c" } }] },
  { choices: [{ message: { reasoning: { x: 1 }, content: "c" } }] },
  { choices: [{ message: { reasoning: 7, content: "c" } }] },
  { choices: [{ message: { reasoning: "", content: "c" } }] },
  {
    choices: [
      { message: { provider_specific_fields: { reasoning_content: "psf" }, reasoning: "alias" } },
    ],
  },
  {
    choices: [
      {
        message: {
          reasoning_content: "rc",
          provider_specific_fields: { reasoning_content: "psf" },
          reasoning: "alias",
        },
      },
    ],
  },
  { choices: [{ message: { reasoning_content: "", reasoning: "alias" } }] },
  { choices: [{ message: { content: [{ type: "text", text: "x" }] } }] },
  { choices: [{ message: { tool_calls: [{ function: { arguments: "{}" } }] } }] },
  {
    choices: [
      {
        message: {
          tool_calls: [
            { id: "a", function: { name: "f", arguments: '{"b":2}' } },
            { id: "b", name: "top", arguments: { c: 3 } },
            { function: { name: "g", arguments: "{bad" } },
          ],
        },
      },
    ],
  },
  { choices: [{ message: { tool_calls: [] } }] },
  { choices: [{ message: { tool_calls: "notarray", content: "c" } }] },
  { choices: [{}], usage: { input_tokens: 7, output_tokens: 8 } },
  { choices: [{}], usage: { prompt_tokens: 0, completion_tokens: null } },
  { choices: [{}], usage: null },
  { choices: [{ finish_reason: "content_filter" }] },
  { choices: [{ finish_reason: "weird" }] },
  { choices: [{ finish_reason: null }] },
  { choices: [{}], model: "kept" },
  { id: "x-chatcmpl-1", choices: [{}] },
  { id: 42, choices: [{}] },
];

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

for (let i = 0; i < CASES.length; i++) {
  eq(`case ${i}`, rust[i], openAICompletionToClaudeMessage(CASES[i]));
}

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
