#!/usr/bin/env node
// Crosscheck for `formats-core`'s `detect_format` against the live
// `open-sse/services/provider.js`'s `detectFormat`.
//
//   node tests/compat/detect-format-crosscheck.mjs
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
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const { detectFormat } = await import(path.join(REPO, "open-sse/services/provider.js"));

const BODIES = [
  // Responses: `input` array or string without `messages`.
  { input: [{ role: "user" }] },
  { input: "hi" },
  { input: 5 },
  { input: [{ role: "user" }], messages: [] },
  { input: [] },
  // Antigravity: nested contents + the userAgent flag.
  { request: { contents: [] }, userAgent: "antigravity" },
  { request: { contents: [] } },
  { request: {}, userAgent: "antigravity" },
  // Gemini.
  { contents: [] },
  { contents: "x" },
  // OpenAI indicators; `!== undefined` vs truthiness matters here.
  { stream_options: {} },
  { stream_options: null },
  { response_format: { type: "json_object" } },
  { response_format: null },
  { logprobs: null },
  { logprobs: 0 },
  { n: 0 },
  { presence_penalty: 0 },
  { frequency_penalty: null },
  { logit_bias: {} },
  { logit_bias: null },
  { user: "u" },
  { user: null },
  // Claude shapes.
  { messages: [{ content: [{ type: "text", text: "x" }] }], system: "s" },
  { messages: [{ content: [{ type: "text", text: "x" }] }], anthropic_version: "v" },
  { messages: [{ content: [{ type: "text", text: "x" }] }] },
  { messages: [{ content: [{ type: "text", text: "x" }] }], model: "a/b" },
  { messages: [{ content: [{ type: "image", source: { type: "base64", data: "x" } }] }] },
  { messages: [{ content: [{ type: "image_url", image_url: { url: "x" } }] }] },
  { messages: [{ content: [{ type: "image", source: { type: "url" } }] }] },
  { messages: [{ content: [{ type: "tool_use" }] }] },
  { messages: [{ content: [{ type: "tool_result" }] }] },
  { messages: [{ content: [{ type: "text", text: "x" }] }], system: null },
  { messages: [{ content: ["not-an-object"] }], system: "s" },
  { messages: [{ content: "plain" }], system: "s" },
  { messages: "not-array" },
  { messages: [] },
  { system: "s" },
  {},
  // Claude naming prompt seen in practice.
  {
    messages: [{ role: "user", content: [{ type: "text", text: "title" }] }],
    system: [{ type: "text", text: "isNewTopic" }],
  },
];

const expected = BODIES.map(detectFormat);

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "formats-core", "--example", "emit_detect_format"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(BODIES),
    }
  )
);

let fail = 0;
let checked = 0;
BODIES.forEach((body, index) => {
  checked++;
  if (rust.results[index] !== expected[index]) {
    fail++;
    console.log(
      `FAIL ${JSON.stringify(body)}\n  js  : ${JSON.stringify(expected[index])}\n  rust: ${JSON.stringify(rust.results[index])}`
    );
  }
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
