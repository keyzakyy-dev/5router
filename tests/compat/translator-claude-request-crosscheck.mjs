#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `claude_request` module against the
// live `open-sse/translator/request/openai-to-claude.js`.
//
//   node tests/compat/translator-claude-request-crosscheck.mjs
//
// Bodies come from the Rust emitter (`claudeRequestBody`) so both sides convert
// the same inputs. The comparison is the whole request body with key order,
// because order is part of the contract (`model`, `max_tokens`, `stream`,
// `temperature`, `messages`, `system`, `tools`, `tool_choice`, `_toolNameMap`).
//
// `_toolNameMap` is a JS `Map` on the JS side and a `[[k, v], …]` array on the
// Rust side; it is normalised to entries before comparing.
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

const rust = JSON.parse(
  execFileSync(
    "cargo",
    [
      "run",
      "-q",
      "-p",
      "translator-openai-core",
      "--example",
      "emit_claude_request",
    ],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const mod = await import(
  path.join(REPO, "open-sse/translator/request/openai-to-claude.js")
);

// `JSON.stringify` drops undefined keys; the Rust side never emits them, so a
// plain stringify of the JS result is the right oracle.
const normalise = (value) => {
  if (value && value._toolNameMap instanceof Map) {
    const copy = { ...value, _toolNameMap: [...value._toolNameMap.entries()] };
    return copy;
  }
  return value;
};

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const rustOut = JSON.stringify(rustValue);
  const jsOut = JSON.stringify(normalise(jsValue));
  if (rustOut !== jsOut) {
    fail++;
    let i = 0;
    while (i < Math.max(rustOut.length, jsOut.length) && rustOut[i] === jsOut[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 60), i + 160)}\n  rust: ${rustOut.slice(Math.max(0, i - 60), i + 160)}`
    );
  }
};

// The same literals as `rust/crates/translator-openai-core/examples/emit_claude_request.rs`.
const BODIES = JSON.parse(
  process.env.CROSSCHECK_BODIES ??
    "null"
);

// Bodies are duplicated here on purpose: the emitter is Rust-only, and reading
// them back from it would make the oracle agree with itself.
const CASES = [
  ["claude-sonnet-4.5", {
    max_tokens: 100,
    temperature: 0.3,
    messages: [
      { role: "system", content: "Answer like a tutor." },
      { role: "user", content: "What is 2+2?" },
      { role: "assistant", content: [{ type: "text", text: "4" }, { type: "thinking", thinking: "hm", signature: "s" }] },
    ],
    tools: [
      { type: "function", function: { name: "echo", description: "d", parameters: { type: "object", properties: { x: { type: "string" } } } } },
      { function: { name: "echo", parameters: { type: "object" } } },
      { type: "web_search_20250305", name: "web_search" },
      { type: "function", function: { name: "bare" } },
    ],
    tool_choice: { type: "function", function: { name: "echo" } },
    response_format: { type: "json_schema", json_schema: { schema: { type: "object", properties: { answer: { type: "number" }, why: { type: "string" } }, required: ["answer"] } } },
  }, true],
  ["claude-opus-4-8", {
    messages: [
      { role: "system", content: "x-anthropic-billing-header: cc_version=2.1.322; cc_entrypoint=cli;\nFollow the project instructions.\nKeep answers concise." },
      { role: "system", content: [{ type: "text", text: "X-ANTHROPIC-BILLING-HEADER: CC_VERSION=2.1.323;\r\nSecond block." }] },
      { role: "system", content: "Stable prefix\nx-anthropic-billing-header: cc_workload=cron;\nBody" },
      { role: "system", content: "x-anthropic-billing-header: only-header" },
      { role: "user", content: "x-anthropic-billing-header: not-stripped-in-user-text" },
    ],
    response_format: { type: "json_object" },
  }, false],
  ["claude-haiku-4-5", {
    messages: [
      { role: "user", content: "look" },
      { role: "assistant", content: null, tool_calls: [
        { type: "function", id: "t1", function: { name: "v", arguments: "{\"q\":\"x\"}" } },
        { type: "function", id: "t2", function: { name: "v", arguments: "not json" } },
        { type: "other", id: "t3", function: { name: "ignored", arguments: "{}" } },
      ] },
      { role: "tool", tool_call_id: "t1", status: "error", content: [
        { type: "text", text: "shot" },
        { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
        { type: "image_url", image_url: { url: "https://x/y.png" } },
        { type: "image_url", image_url: { url: "ftp://x/z" } },
        { type: "input_audio", input_audio: { data: "AAA" } },
      ] },
      { role: "tool", tool_call_id: "t2" },
    ],
  }, true],
  ["claude-x", {
    messages: [
      { role: "user", content: [
        { type: "text", text: "" },
        { type: "text", text: "read" },
        { type: "file", file: { filename: "d.pdf", file_data: "data:application/pdf;base64,JVBERi0xLjE=" } },
        { type: "file", file: { file_data: "data:image/png;base64,QUJD" } },
        { type: "file", file: { file_data: "https://x/d.pdf" } },
        { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "QQ==" } },
        { type: "image_url", image_url: { url: "data:image/webp;base64,QUJD" } },
      ] },
      { role: "user", content: [
        { type: "tool_result", tool_use_id: "u1", content: [{ type: "text", text: "ok" }] },
        { type: "tool_result", tool_use_id: "u2", is_error: true },
      ] },
    ],
  }, null],
  ["m", {
    messages: [
      { role: "assistant", content: "plain" },
      { role: "assistant", content: [{ type: "text", text: 5 }] },
      { role: "assistant", content: { weird: "object" } },
      { role: "assistant", content: [
        { type: "tool_use", id: "a1", name: "f" },
        { type: "tool_use", id: "a2", name: "g", input: { z: 1.0 } },
        { type: "thinking", thinking: "t", cache_control: { type: "ephemeral" } },
      ] },
      { role: "weird", content: "x" },
    ],
  }, false],
  ["m", { max_tokens: 0, tools: [], tool_choice: "none", messages: "not an array" }, true],
  ["m", { messages: [] }, null],
  ["claude-sonnet-4.5", {
    max_tokens: "5000",
    thinking: { budget_tokens: 90000 },
    tools: [{ type: "function", function: { name: "f" } }],
    messages: [{ role: "user", content: "q" }],
  }, true],
  ["m", {
    messages: [
      { role: "user", content: "a" },
      { role: "user", content: "b" },
      { role: "assistant", content: [{ type: "text", text: "c" }] },
      { role: "user", content: "d" },
      { role: "assistant", content: [{ type: "image", source: { type: "url", url: "https://x" } }] },
    ],
  }, false],
];

CASES.forEach(([model, body, stream], index) => {
  eq(
    `request[${index}]`,
    rust.claudeRequestBody[index],
    mod.openaiToClaudeRequest(model, body, stream === null ? undefined : stream)
  );
  eq(
    `antigravity[${index}]`,
    rust.claudeRequestAntigravity[index],
    mod.openaiToClaudeRequestForAntigravity(model, body, stream === null ? undefined : stream)
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
