#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `openai_to_antigravity` module against
// the live `open-sse/translator/response/openai-to-antigravity.js`.
//
//   node tests/compat/translator-openai-to-antigravity-crosscheck.mjs
//
// The translator is stateful, so the chunk sequences are mirrored here and fed
// through one live state object each, exactly as the Rust emitter does.
// `Date.now` is stubbed to the emitter's constant for the `resp_${Date.now()}`
// fallback id.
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
    [
      "run",
      "-q",
      "-p",
      "translator-openai-core",
      "--example",
      "emit_openai_to_antigravity",
    ],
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
  path.join(REPO, "open-sse/translator/response/openai-to-antigravity.js")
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 90), i + 240)}\n  rust: ${rustOut.slice(Math.max(0, i - 90), i + 240)}`
    );
  }
};

// Mirrors `examples/emit_openai_to_antigravity.rs`.
const PLAIN = [
  { choices: [{ index: 0, delta: { reasoning_content: "thinking" }, finish_reason: null }] },
  { choices: [{ index: 0, delta: { content: "He" }, finish_reason: null }] },
  { choices: [{ index: 0, delta: { reasoning: "alias" }, finish_reason: null }] },
  { choices: [{ index: 0, delta: { content: "llo" }, finish_reason: "stop" }] },
  { choices: [], usage: { prompt_tokens: 3, completion_tokens: 2, total_tokens: 5 } },
  { choices: [{ index: 0, delta: {}, finish_reason: "length" }] },
  null,
];

const TOOLS = [
  {
    id: "chatcmpl-1",
    model: "om",
    choices: [
      {
        index: 0,
        delta: { tool_calls: [{ index: 0, id: "t1", function: { name: "re", arguments: '{"a":' } }] },
        finish_reason: null,
      },
    ],
  },
  {
    choices: [
      { index: 0, delta: { tool_calls: [{ index: 0, function: { name: "ad", arguments: "1}" } }] }, finish_reason: null },
    ],
  },
  {
    choices: [
      {
        index: 0,
        delta: { content: "done", tool_calls: [{ index: 1, id: "t2", function: { name: "read_ide" } }] },
        finish_reason: "tool_calls",
      },
    ],
    usage: {
      prompt_tokens: 1,
      completion_tokens: 2,
      total_tokens: 3,
      completion_tokens_details: { reasoning_tokens: 7 },
      prompt_tokens_details: { cached_tokens: 4 },
    },
  },
  {
    choices: [
      { index: 0, delta: { tool_calls: [{ index: 0, id: "t3", function: { name: "bad", arguments: "nope" } }] }, finish_reason: null },
    ],
  },
  { choices: [{ index: 0, delta: {}, finish_reason: "content_filter" }] },
  {
    choices: [
      { index: 0, delta: { tool_calls: [{ index: 5, function: { arguments: "{}" } }] }, finish_reason: null },
    ],
  },
];

const drive = (chunks, toolNameMap) => {
  const state = toolNameMap ? { toolNameMap } : {};
  return chunks.map((chunk) => mod.openaiToAntigravityResponse(chunk ?? undefined, state));
};

eq("plain", rust.antigravityResponsePlain, drive(PLAIN, null));
eq(
  "tools",
  rust.antigravityResponseTools,
  drive(TOOLS, new Map([["read_ide", "read"]]))
);

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
