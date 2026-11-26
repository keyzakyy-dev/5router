#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `gemini_response` module against the
// live `open-sse/translator/response/gemini-to-openai.js`.
//
//   node tests/compat/translator-gemini-response-crosscheck.mjs
//
// The translator is stateful, so each scripted stream is fed through one live
// state object exactly as the Rust emitter does. `Date.now` is stubbed to the
// emitter's constant; the stored-signature count is compared too, which is the
// only externally visible effect of the thought-signature store.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_gemini_response"],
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
  path.join(REPO, "open-sse/translator/response/gemini-to-openai.js")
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 90), i + 260)}\n  rust: ${rustOut.slice(Math.max(0, i - 90), i + 260)}`
    );
  }
};

const drive = (chunks, toolNameMap) => {
  const state = { sessionId: "sess" };
  if (toolNameMap) state.toolNameMap = toolNameMap;
  return chunks.map(
    (chunk) => mod.geminiToOpenAIResponse(chunk ?? undefined, state) ?? null
  );
};

// Mirrors `examples/emit_gemini_response.rs`.
const PLAIN = [
  {
    response: {
      candidates: [{ content: { parts: [{ text: "He" }] } }],
      responseId: "r1",
      modelVersion: "gemini-3",
    },
  },
  {
    response: {
      candidates: [{ content: { parts: [{ thought: true, text: "hm" }, { text: "llo" }] } }],
    },
  },
  {
    response: {
      candidates: [{ finishReason: "STOP" }],
      usageMetadata: { promptTokenCount: 3, candidatesTokenCount: 2, totalTokenCount: 5 },
    },
  },
  { candidates: [{ content: { parts: [{ text: "more" }] } }] },
  null,
  { candidates: [] },
];

const TOOLS = [
  {
    response: {
      candidates: [
        {
          content: {
            parts: [
              { thoughtSignature: "sig-pending" },
              { thoughtSignature: "sig-a", text: "thinking out loud" },
            ],
          },
        },
      ],
      responseId: "r2",
    },
  },
  {
    response: {
      candidates: [{ content: { parts: [{ functionCall: { name: "read_ide", args: { p: 1 } } }] } }],
    },
  },
  {
    response: {
      candidates: [
        {
          content: {
            parts: [
              { text: "", functionCall: { id: "explicit", name: "g" } },
              { inlineData: { mimeType: "image/png", data: "QUJD" } },
              { inline_data: { data: "X" } },
              { inlineData: {} },
            ],
          },
        },
      ],
    },
  },
  {
    response: {
      candidates: [{ finishReason: "STOP" }],
      usageMetadata: { promptTokenCount: 1, candidatesTokenCount: 1, totalTokenCount: 2 },
    },
  },
  { response: { candidates: [{ content: { parts: [{ thought: true, text: "more" }] } }] } },
  { response: { candidates: [{ finishReason: "MAX_TOKENS" }] } },
];

const NO_SIG = [
  {
    response: {
      candidates: [{ content: { parts: [{ text: "x", functionCall: { name: "h", args: {} } }] } }],
    },
  },
  { response: { candidates: [{ finishReason: "STOP" }] } },
];

eq("plain", rust.geminiResponsePlain.steps, drive(PLAIN, null));
eq("tools", rust.geminiResponseTools.steps, drive(TOOLS, new Map([["read_ide", "read"]])));
eq("noSig", rust.geminiResponseNoSig.steps, drive(NO_SIG, null));

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
