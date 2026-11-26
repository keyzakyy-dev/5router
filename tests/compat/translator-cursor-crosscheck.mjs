#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `cursor` module against the live
// `open-sse/translator/request/openai-to-cursor.js`.
//
//   node tests/compat/translator-cursor-crosscheck.mjs
//
// Bodies come from the Rust emitter (`cursorRequest`), so both sides convert the
// same inputs. The comparison is the whole body, key order included: the source
// spreads `...rest` and appends `messages` then `max_tokens`.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_cursor"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const mod = await import(
  path.join(REPO, "open-sse/translator/request/openai-to-cursor.js")
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const rustOut = JSON.stringify(rustValue);
  const jsOut = JSON.stringify(jsValue);
  if (rustOut !== jsOut) {
    fail++;
    let i = 0;
    while (i < Math.max(rustOut.length, jsOut.length) && rustOut[i] === jsOut[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 80), i + 200)}\n  rust: ${rustOut.slice(Math.max(0, i - 80), i + 200)}`
    );
  }
};

// Mirrors `rust/crates/translator-openai-core/examples/emit_cursor.rs`.
const BODIES = [
  {
    model: "m",
    user: "u",
    metadata: { a: 1 },
    tool_choice: "auto",
    stream_options: { include_usage: true },
    system: "s",
    temperature: 0.2,
    max_tokens: 5,
    messages: [{ role: "user", content: "hi" }],
  },
  {
    messages: [
      { role: "system", content: "be brief" },
      { role: "system", content: [{ type: "text", text: "a" }, { type: "text", text: 5 }] },
      { role: "user", content: [{ type: "text", text: "q" }, { type: "image_url", image_url: { url: "x" } }] },
      {
        role: "assistant",
        content: null,
        tool_calls: [
          { index: 0, id: "c1", type: "function", function: { name: "f", arguments: "{}" } },
          { index: 1, id: "c2\nsecond", type: "function", function: { name: "g", arguments: "{}" } },
        ],
      },
      { role: "tool", tool_call_id: "c1", content: "ok" },
      {
        role: "tool",
        tool_call_id: "c2",
        name: "explicit",
        content: [{ type: "text", text: "a<b & c>" }, { type: "text", text: 7 }],
      },
      { role: "user", content: [{ type: "image_url", image_url: { url: "y" } }] },
    ],
  },
  {
    messages: [
      {
        role: "assistant",
        content: [
          { type: "tool_use", id: "t1\nmore", name: "read_file", input: { p: "a<b" } },
          { type: "tool_use", id: "", name: "nameless" },
          { type: "tool_use", name: 5, input: null },
          { type: "text", text: "aside" },
        ],
      },
      {
        role: "user",
        content: [
          { type: "tool_result", tool_use_id: "t1\nmore", content: "x&y" },
          { type: "tool_result", tool_use_id: "unknown" },
          { type: "text", text: "" },
          "not an object",
        ],
      },
    ],
  },
  {
    messages: [
      { role: "tool", tool_call_id: "z", content: "a\u0000b\u0008c\u000bd\u001fe\u007ff\tg\nh" },
      { role: "assistant", content: [{ type: "text", text: "only text" }] },
      { role: "assistant", content: [{ type: "image", source: { x: 1 } }] },
      { role: "developer", content: "ignored" },
    ],
  },
  { model: "m", system: "drop me" },
  { messages: "abc" },
  {
    messages: [
      { role: "assistant", content: "x", tool_calls: [{ id: "c9" }, 5] },
      { role: "tool", tool_call_id: "c9", content: "r" },
    ],
  },
];

BODIES.forEach((body, index) => {
  eq(`cursor[${index}]`, rust.cursorRequest[index], mod.openaiToCursorRequest("m", body, false, null));
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
