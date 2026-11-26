#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `kiro_to_claude` module against the
// live `open-sse/translator/response/kiro-to-claude.js`.
//
//   node tests/compat/translator-kiro-to-claude-crosscheck.mjs
//
// This translator is a state machine over an event stream: block indices,
// thinking/text open-close pairing, tool-call buffers flushed at finish, and
// usage in Claude's shape. Each scripted stream is driven through one live state
// object on both sides, and the final state is compared alongside the events.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const NOW = 1_700_000_000_000;
Date.now = () => NOW;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_kiro_to_claude"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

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

const mod = await import(
  path.join(REPO, "open-sse/translator/response/kiro-to-claude.js")
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const rustOut = JSON.stringify(rustValue);
  const jsOut = JSON.stringify(jsValue === undefined ? null : jsValue);
  if (rustOut !== jsOut) {
    fail++;
    let i = 0;
    while (i < Math.max(rustOut.length, jsOut.length) && rustOut[i] === jsOut[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 80), i + 240)}\n  rust: ${rustOut.slice(Math.max(0, i - 80), i + 240)}`
    );
  }
};

const drive = (chunks, namePairs) => {
  const state = namePairs ? { toolNameMap: new Map(namePairs) } : {};
  const steps = chunks.map(
    (chunk) => mod.kiroToClaudeResponse(chunk ?? undefined, state) ?? null
  );
  return {
    steps,
    finishReason: state.finishReason ?? null,
    usage: state.usage ?? null,
    nextBlockIndex: state.nextBlockIndex ?? 0,
    messageId: state.messageId ?? null,
    model: state.model ?? null,
  };
};

// Mirrors `examples/emit_kiro_to_claude.rs`.
const MIXED = [
  {
    id: "chatcmpl-abc",
    model: "kiro-x",
    choices: [{ delta: { reasoning_content: "think" }, finish_reason: null }],
    usage: {
      prompt_tokens: 5,
      completion_tokens: 2,
      prompt_tokens_details: { cached_tokens: 3, cache_creation_tokens: 1 },
    },
  },
  { choices: [{ delta: { reasoning: "more reasoning" }, finish_reason: null }] },
  { choices: [{ delta: { content: "Hel" }, finish_reason: null }] },
  { choices: [{ delta: { content: "lo" }, finish_reason: null }] },
  {
    choices: [
      {
        delta: { tool_calls: [{ index: 0, id: "t1", function: { name: "read_ide", arguments: '{"p":' } }] },
        finish_reason: null,
      },
    ],
  },
  {
    choices: [
      { delta: { tool_calls: [{ index: 0, function: { arguments: '"/a"}' } }] }, finish_reason: null },
    ],
  },
  { choices: [{ delta: {}, finish_reason: "tool_calls" }] },
];

const TWO_TOOLS = [
  {
    choices: [
      {
        delta: {
          tool_calls: [
            { index: 0, id: "a", function: { name: "one", arguments: "{}" } },
            { index: 1, id: "b", function: { name: "two", arguments: "" } },
            { index: 2, function: { arguments: "no-id args" } },
          ],
        },
        finish_reason: null,
      },
    ],
  },
  {
    choices: [
      { delta: { tool_calls: [{ index: 1, function: { arguments: '{"x":' } }] }, finish_reason: null },
    ],
  },
  { choices: [{ delta: { content: "after tools" }, finish_reason: null }] },
  {
    choices: [{ delta: {}, finish_reason: "length" }],
    usage: { prompt_tokens: 1, completion_tokens: 9 },
  },
];

const ODD = [
  "  ",
  "[DONE]",
  'data: {"choices":[{"delta":{"content":"from data prefix"}}]}',
  "not json",
  { choices: [] },
  { id: "chatcmpl-", choices: [{ delta: { content: "x" } }] },
  {
    choices: [{ delta: {}, finish_reason: "stop" }],
    usage: {
      prompt_tokens: 2,
      completion_tokens: 3,
      cache_read_input_tokens: 7,
      cache_creation_input_tokens: 0,
    },
  },
  { choices: [{ delta: {}, finish_reason: "weird" }] },
];

const FINISH_ONLY = [{ choices: [{ delta: {}, finish_reason: "stop" }] }];

const NON_STREAMING = [
  {
    model: "kiro-x",
    choices: [
      {
        message: {
          content: "text",
          tool_calls: [
            { id: "t1", function: { name: "read_ide", arguments: '{"p":1}' } },
            { function: { name: "two", arguments: "not json" } },
            { id: "t3", function: { name: "three" } },
          ],
        },
        finish_reason: "tool_calls",
      },
    ],
    usage: {
      prompt_tokens: 4,
      completion_tokens: 5,
      prompt_tokens_details: { cached_tokens: 2, cache_creation_tokens: 1 },
    },
  },
  { choices: [{ message: { content: "", tool_calls: [] } }] },
  {},
  {
    choices: [{ message: { content: "c", tool_calls: "not an array" } }],
    usage: { prompt_tokens: 0, completion_tokens: 0 },
  },
];

eq("mixed", rust.mixed, drive(MIXED, [["read_ide", "read"]]));
eq("twoTools", rust.twoTools, drive(TWO_TOOLS, null));
eq("odd", rust.odd, drive(ODD, null));
eq("finishOnly", rust.finishOnly, drive(FINISH_ONLY, null));
eq(
  "nonStreaming",
  rust.nonStreaming,
  NON_STREAMING.map((data) => mod.kiroToClaudeNonStreaming(data))
);

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
