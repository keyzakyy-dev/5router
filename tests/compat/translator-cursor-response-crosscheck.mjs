#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `cursor_response` module against the
// live `open-sse/translator/response/cursor-to-openai.js`.
//
//   node tests/compat/translator-cursor-response-crosscheck.mjs
//
// A passthrough translator, so the whole contract is the falsy guard and exact
// passthrough; both are compared here.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_cursor_response"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const mod = await import(
  path.join(REPO, "open-sse/translator/response/cursor-to-openai.js")
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const rustOut = JSON.stringify(rustValue);
  const jsOut = JSON.stringify(jsValue === undefined ? null : jsValue);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

// Mirrors `examples/emit_cursor_response.rs`.
const CHUNKS = [
  null,
  0,
  "",
  false,
  {},
  { object: "chat.completion.chunk", choices: [{ index: 0, delta: { content: "x" } }] },
  { object: "chat.completion", choices: [{ index: 0, message: { content: "x" } }] },
  { object: "other", choices: [] },
  { choices: [] },
  { z: 1, object: "chat.completion.chunk", a: [1, 2] },
];

CHUNKS.forEach((chunk, index) => {
  eq(
    `cursorResponse[${index}]`,
    rust.cursorResponse[index],
    mod.cursorToOpenAIResponse(chunk, {})
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
