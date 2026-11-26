#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `vertex` module against the live
// `open-sse/translator/request/openai-to-vertex.js`.
//
//   node tests/compat/translator-vertex-crosscheck.mjs
//
// `openaiToVertexRequest` is `openaiToGeminiRequest` plus one post-process pass,
// so this also re-checks the Gemini converter's output on the way through. The
// comparison is the whole body, key order included.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_vertex"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const mod = await import(
  path.join(REPO, "open-sse/translator/request/openai-to-vertex.js")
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 60), i + 160)}\n  rust: ${rustOut.slice(Math.max(0, i - 60), i + 160)}`
    );
  }
};

// Mirrors `rust/crates/translator-openai-core/examples/emit_vertex.rs`.
const BODIES = [
  {
    messages: [
      { role: "user", content: "q" },
      {
        role: "assistant",
        content: null,
        tool_calls: [
          { type: "function", id: "c1", function: { name: "f", arguments: '{"a":1}' } },
          { type: "function", id: "c2", function: { name: "g", arguments: "{}" } },
        ],
      },
      { role: "tool", tool_call_id: "c1", content: "ok" },
    ],
    tools: [{ type: "function", function: { name: "f", parameters: { type: "object" } } }],
  },
  { messages: [{ role: "user", content: "hi" }], temperature: 0.5 },
  {
    messages: [
      {
        role: "user",
        content: [
          { type: "text", text: "look" },
          { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
        ],
      },
      {
        role: "assistant",
        content: null,
        reasoning_content: "hm",
        tool_calls: [{ type: "function", id: "c9", function: { name: "h", arguments: "{}" } }],
      },
    ],
    tools: [{ type: "function", function: { name: "h", parameters: { type: "object" } } }],
  },
];

BODIES.forEach((body, index) => {
  eq(`vertex[${index}]`, rust.vertexRequest[index], mod.openaiToVertexRequest("gemini-3-pro", body, false, null));
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
