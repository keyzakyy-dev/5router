#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `claude_to_kiro` module against the
// live `open-sse/translator/request/claude-to-kiro.js`.
//
//   node tests/compat/translator-claude-to-kiro-crosscheck.mjs
//
// Four stores plus a clock and a UUID shape this translator, so all of them are
// pinned on both sides. `_kiroUpstreamModel` is non-enumerable in JS, so it is
// compared out of band; `_toolNameMap` is a JS `Map`, normalised to entries.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const NOW = 1_700_000_000_000;
const UUID = "00000000-1111-4222-8333-444444444444";

Date.now = () => NOW;
const RealDate = Date;
class PinnedDate extends RealDate {
  constructor(...args) {
    super(...(args.length ? args : [NOW]));
  }
  static now() {
    return NOW;
  }
}
globalThis.Date = PinnedDate;
crypto.randomUUID = () => UUID;

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_claude_to_kiro"],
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
  path.join(REPO, "open-sse/translator/request/claude-to-kiro.js")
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

// Mirrors `examples/emit_claude_to_kiro.rs`.
const CASES = [
  [
    "claude-sonnet-4.5-thinking-agentic",
    {
      system: [{ type: "text", text: "be brief" }, { text: "and quiet" }],
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "go" },
            { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "QQ==" } },
          ],
        },
        {
          role: "assistant",
          content: [
            { type: "text", text: "call" },
            { type: "tool_use", id: "tu1", name: "mcp.a/b", input: { x: 1 } },
          ],
        },
        {
          role: "user",
          content: [
            { type: "tool_result", tool_use_id: "tu1", content: [{ text: "ok" }] },
            { type: "text", text: "then" },
          ],
        },
      ],
      tools: [{ name: "mcp.a/b", input_schema: { type: "object" } }],
      max_tokens: 512,
      temperature: 0.4,
      top_p: 0.9,
    },
    "builder-id",
    null,
  ],
  [
    "gpt-5.6",
    { messages: [{ role: "user", content: "q" }], reasoning_effort: "high" },
    "google",
    null,
  ],
  [
    "claude-opus-4.7",
    { messages: [{ role: "user", content: "q" }] },
    "api_key",
    "arn:aws:codewhisperer:us-east-1:1:profile/XYZ",
  ],
  ["claude-opus-4.7", { messages: [{ role: "user", content: "q" }] }, "idc", null],
  [
    "claude-sonnet-4.5",
    {
      messages: [
        {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "t1",
              content: [
                { type: "image", source: { type: "base64", media_type: "image/png", data: "QQ==" } },
              ],
            },
          ],
        },
      ],
    },
    null,
    null,
  ],
  [
    "claude-sonnet-4.5",
    {
      messages: [
        {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "t1", content: [{ type: "weird" }] }],
        },
      ],
    },
    null,
    null,
  ],
  [
    "claude-sonnet-4.5",
    {
      messages: [
        { role: "user", content: "q" },
        {
          role: "assistant",
          content: [
            { type: "text", text: "ab" },
            { type: "text", text: "cd" },
          ],
        },
        { role: "user", content: "next" },
      ],
    },
    null,
    null,
  ],
  [
    "claude-sonnet-4.5",
    {
      messages: [
        { role: "user", content: "  a  " },
        { role: "user", content: " b " },
        { role: "assistant", content: "r" },
        { role: "user", content: "c" },
      ],
    },
    null,
    null,
  ],
  [
    "claude-sonnet-4.5",
    { messages: [{ role: "assistant", content: "only" }], max_tokens: 0 },
    null,
    null,
  ],
  ["claude-sonnet-4.5", {}, null, null],
  ["claude-sonnet-4.5", { system: "plain", messages: [{ role: "user", content: "q" }] }, null, null],
];

// `_toolNameMap` is a JS `Map`; normalise it to entries in place, keeping its
// position in the key order (it is added after `inferenceConfig` upstream).
const normalise = (payload) => {
  if (!payload) return null;
  const copy = { ...payload };
  delete copy._kiroUpstreamModel;
  if (copy._toolNameMap instanceof Map) copy._toolNameMap = [...copy._toolNameMap.entries()];
  return copy;
};

CASES.forEach(([model, body, authMethod, profileArn], index) => {
  body.session_id = "sess-xyz";
  const credentials = authMethod
    ? { connectionId: "conn-1", providerSpecificData: { authMethod, ...(profileArn ? { profileArn } : {}) } }
    : null;

  const result = mod.claudeToKiroRequest(model, body, false, credentials);
  const jsValue = result
    ? {
        body: normalise(result),
        upstream: result._kiroUpstreamModel,
        toolNameMap: result._toolNameMap ? [...result._toolNameMap.entries()] : null,
      }
    : { body: null, upstream: null, toolNameMap: null };

  eq(`case ${index}`, rust.claudeRequest[index], jsValue);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
