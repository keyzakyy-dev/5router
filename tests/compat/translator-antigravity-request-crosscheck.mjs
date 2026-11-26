#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `antigravity_request` module against
// the live `open-sse/translator/request/antigravity-to-openai.js`.
//
//   node tests/compat/translator-antigravity-request-crosscheck.mjs
//
// Bodies come from the Rust emitter (`antigravityToOpenai`), so both sides
// convert the same inputs. The comparison is the whole OpenAI request, key order
// included — `model`, `messages`, `stream`, then the generation config fields.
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
      "emit_antigravity_request",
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
  path.join(REPO, "open-sse/translator/request/antigravity-to-openai.js")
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 90), i + 240)}\n  rust: ${rustOut.slice(Math.max(0, i - 90), i + 240)}`
    );
  }
};

// Mirrors `examples/emit_antigravity_request.rs`.
const CASES = [
  [
    "gemini-3-pro",
    {
      project: "p",
      model: "gemini-3-pro",
      userAgent: "antigravity",
      requestId: "agent-x",
      request: {
        sessionId: "-1",
        contents: [
          { role: "user", parts: [{ text: "hi" }] },
          {
            role: "model",
            parts: [
              { thought: true, text: "let me think" },
              { thoughtSignature: "sig", text: "Answer." },
              { functionCall: { name: "read_file", args: { path: "/a" } } },
            ],
          },
          {
            role: "user",
            parts: [
              { functionResponse: { name: "read_file", response: { result: "content" } } },
              { functionResponse: { id: "explicit", name: "other", response: { other: 1 } } },
            ],
          },
        ],
        systemInstruction: { role: "user", parts: [{ text: "be brief" }, { text: 5 }, { noText: 1 }] },
        tools: [
          {
            functionDeclarations: [
              {
                name: "read_file",
                description: "read",
                parameters: {
                  type: "OBJECT",
                  properties: {
                    path: { type: "STRING", enumDescriptions: ["a"] },
                    nested: { type: "Array", items: { type: "NUMBER" } },
                  },
                },
              },
              { name: "bare" },
            ],
          },
        ],
        generationConfig: {
          maxOutputTokens: 4096,
          temperature: 0.4,
          topP: 0.9,
          topK: 40,
          thinkingConfig: { thinkingBudget: 4096 },
        },
      },
    },
    true,
  ],
  [
    "m",
    {
      contents: [
        { role: "user", parts: [] },
        { role: "model", parts: [{ text: "" }] },
        { role: "system", parts: [{ text: "as-is role" }] },
        { parts: [{ text: "no role" }] },
      ],
      systemInstruction: "plain string",
      generationConfig: {
        maxOutputTokens: 0,
        temperature: null,
        topP: null,
        topK: 0,
        thinkingConfig: { thinkingBudget: 0 },
      },
    },
    null,
  ],
  [
    "m",
    {
      request: {
        contents: [
          {
            role: "user",
            parts: [
              { text: "look", inlineData: { mimeType: "image/png", data: "QUJD" } },
              { inlineData: { data: "no mime" } },
              { text: "and call", functionCall: { id: "c1", name: "f", args: {} } },
            ],
          },
          { role: "model", parts: [{ functionCall: { name: "g" } }] },
          {
            role: "user",
            parts: [
              { functionResponse: { id: "c1", name: "f", response: { plain: true } } },
              { functionResponse: { name: "g", response: "text payload" } },
              { functionResponse: { name: "h" } },
            ],
          },
        ],
        tools: [{ functionDeclarations: [] }, {}, { noDeclarations: 1 }],
        generationConfig: { maxOutputTokens: 100, tools: "ignored" },
      },
    },
    false,
  ],
  [
    "m",
    {
      request: {
        contents: [],
        tools: [
          {
            functionDeclarations: [
              { name: "a", parameters: {} },
              { name: "b", parameters: { type: "object", properties: {}, enumDescriptions: ["x"] } },
              { name: "c", parameters: [{ type: "STRING" }] },
              { name: "d", parameters: { type: "object", properties: "ab" } },
              { name: "e", parameters: { type: 5, items: { type: "BOOLEAN", enumDescriptions: ["y"] } } },
            ],
          },
        ],
      },
    },
    true,
  ],
  ["m", { request: "string" }, null],
  ["m", {}, true],
  [
    "m",
    {
      request: null,
      contents: [
        {
          role: "model",
          parts: [
            { thought: 1, text: "not thinking" },
            { thought: true },
            { thoughtSignature: "sig" },
            { functionCall: {} },
          ],
        },
        { role: "user", parts: [{ functionResponse: {} }] },
        { role: "model", parts: "not an array" },
        { role: "user" },
      ],
    },
    true,
  ],
  [
    "m",
    {
      request: {
        generationConfig: {
          maxOutputTokens: "500",
          thinkingConfig: { thinkingBudget: "9000" },
        },
        contents: [
          { role: "user", parts: [{ text: 0 }, { text: null }, { inlineData: { mimeType: 5, data: null } }] },
        ],
        tools: ["not a tool", { functionDeclarations: [{ name: "x", parameters: { type: "object" } }] }],
      },
    },
    true,
  ],
  [
    "m",
    {
      request: {
        generationConfig: { maxOutputTokens: 1000 },
        tools: [{ functionDeclarations: [{ name: "f" }] }],
        contents: [],
      },
    },
    null,
  ],
];

CASES.forEach(([model, body, stream], index) => {
  eq(
    `antigravityToOpenai[${index}]`,
    rust.antigravityToOpenai[index],
    mod.antigravityToOpenAIRequest(model, body, stream === null ? undefined : stream)
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
