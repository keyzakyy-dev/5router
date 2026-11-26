#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s Antigravity entry against the live
// `open-sse/translator/request/openai-to-gemini.js`.
//
//   node tests/compat/translator-antigravity-crosscheck.mjs
//
// Covers both branches: `isClaudeModel(model)` → `wrapInCloudCodeEnvelopeForClaude`
// (the unit this file was added for) and the Gemini branch it already had.
//
// `crypto.randomUUID`, `Math.random` (project id), `Date.now` and the session
// manager are stubbed, so ids match the Rust emitter's constants exactly.
import path from "node:path";
import { register } from "node:module";
import crypto from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const UUID = "00000000-1111-4222-8333-444444444444";
const PROJECT = "useful-fuze-abcde";
const SESSION = "-4242424242";
const NOW = 1_700_000_000_000;

crypto.randomUUID = () => UUID;
Math.random = () => 0;
Date.now = () => NOW;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_antigravity"],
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
  path.join(REPO, "open-sse/translator/request/openai-to-gemini.js")
);

// `sessionId` comes from `toNumericSessionId(credentials._clientSessionId)
// || deriveSessionId(...)`; both are random/time-based, so the field is pinned
// to the same constant on both sides and the rest is compared exactly.
// `requestId` is `agent-${generateUUID()}`, and the module's own `crypto` import
// cannot be stubbed from here, so both ids are pinned. Every other field —
// including `contents`, `generationConfig` and `tools` — is compared exactly.
const UUID_RE = /^agent-[0-9a-f-]{36}$/;
const pin = (envelope) => {
  if (UUID_RE.test(envelope.requestId)) envelope.requestId = `agent-${UUID}`;
  envelope.request.sessionId = SESSION;
  return envelope;
};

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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 90), i + 220)}\n  rust: ${rustOut.slice(Math.max(0, i - 90), i + 220)}`
    );
  }
};

// Mirrors `rust/crates/translator-openai-core/examples/emit_antigravity.rs`.
const BODIES = [
  [
    "claude-sonnet-4.5",
    {
      messages: [
        { role: "system", content: "be brief" },
        { role: "user", content: "list files" },
        {
          role: "assistant",
          content: null,
          tool_calls: [
            { type: "function", id: "t1", function: { name: "list_dir", arguments: '{"path":"/"}' } },
          ],
        },
        {
          role: "tool",
          tool_call_id: "t1",
          content: [{ type: "text", text: "a.txt" }, { type: "text", text: "b.txt" }],
        },
        { role: "user", content: "again" },
      ],
      tools: [
        {
          type: "function",
          function: {
            name: "list_dir",
            description: "list",
            parameters: { type: "object", properties: { path: { type: "string" } } },
          },
        },
      ],
      temperature: 0.4,
      max_tokens: 900,
    },
  ],
  ["claude-haiku-4-5", { messages: [{ role: "user", content: "hi" }] }],
  [
    "CLAUDE-x",
    {
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "see" },
            { type: "image", source: { type: "base64", media_type: "image/png", data: "QUJD" } },
          ],
        },
        {
          role: "assistant",
          content: [
            { type: "tool_use", id: "u1", name: "run<it>", input: { cmd: "ls" } },
            { type: "text", text: "after" },
          ],
        },
        {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "u1", content: { ok: true } }],
        },
      ],
    },
  ],
  [
    "gemini-3-pro",
    { messages: [{ role: "user", content: "hi" }], temperature: 0.7, max_tokens: 100 },
  ],
  ["claude-sonnet-4.5", { messages: [], max_tokens: 0, temperature: 0 }],
];

const credentials = { projectId: PROJECT, _clientSessionId: SESSION };
BODIES.forEach(([model, body], index) => {
  const jsBody = { ...body };
  eq(
    `antigravity[${index}]`,
    rust.antigravityRequest[index],
    pin(mod.openaiToAntigravityRequest(model, jsBody, true, credentials))
  );
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
