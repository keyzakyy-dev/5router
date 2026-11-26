#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `openai_to_kiro` module against the
// live `open-sse/translator/request/openai-to-kiro.js`.
//
//   node tests/compat/translator-openai-to-kiro-crosscheck.mjs
//
// This translator touches four stores (replay, session, continuation) plus a
// clock and a UUID, so every one of them is pinned to the same value on both
// sides. `_kiroUpstreamModel` is non-enumerable in JS, so it is compared out of
// band; `_toolNameMap` is a JS `Map` and is normalised to entries.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const NOW = 1_700_000_000_000;
const UUID = "00000000-1111-4222-8333-444444444444";

// Pin the clock (both `Date.now()` and `new Date()`) and the UUID before
// anything imports them.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_openai_to_kiro"],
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
  path.join(REPO, "open-sse/translator/request/openai-to-kiro.js")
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

// Mirrors `examples/emit_openai_to_kiro.rs`.
const CASES = [
  [
    "claude-sonnet-4.5-thinking-agentic",
    {
      messages: [
        { role: "system", content: "be brief" },
        { role: "user", content: "go" },
        {
          role: "assistant",
          content: null,
          tool_calls: [{ id: "c1", type: "function", function: { name: "mcp__a__b", arguments: '{"x":1}' } }],
        },
        { role: "tool", tool_call_id: "c1", content: "result" },
        { role: "user", content: "next" },
      ],
      tools: [
        { type: "function", function: { name: "mcp__a__b", parameters: { type: "object" } } },
      ],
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
  [
    "claude-opus-4.7",
    { messages: [{ role: "user", content: "q" }] },
    "idc",
    null,
  ],
  [
    "claude-sonnet-4.5",
    {
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "see" },
            { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
            { type: "image_url", image_url: { url: "https://x/y.png" } },
            { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "QQ==" } },
            {
              type: "tool_result",
              tool_use_id: "t9",
              is_error: true,
              content: [{ text: "bad" }],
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
        { role: "user", content: "a" },
        { role: "user", content: "b" },
        { role: "assistant", content: "reply" },
        { role: "user", content: "c" },
      ],
    },
    null,
    null,
  ],
  [
    "claude-sonnet-4.5",
    { messages: [{ role: "assistant", content: "only" }] },
    null,
    null,
  ],
  ["claude-sonnet-4.5", {}, null, null],
];

CASES.forEach(([model, body, authMethod, profileArn], index) => {
  // `x-client-request-id` is ignored for kiro, so `session_id` is used; both
  // sides derive the same `conversationId` from it.
  body.session_id = "sess-xyz";
  const credentials = authMethod
    ? {
        connectionId: "conn-1",
        providerSpecificData: {
          authMethod,
          ...(profileArn ? { profileArn } : {}),
        },
      }
    : null;

  const result = mod.openaiToKiroRequest(model, body, false, credentials);
  const normalised = result
    ? {
        body: normalise(result),
        upstream: result._kiroUpstreamModel,
        toolNameMap: result._toolNameMap
          ? [...result._toolNameMap.entries()]
          : null,
      }
    : { body: null, upstream: null, toolNameMap: null };

  eq(`kiroRequest[${index}]`, rust.kiroRequest[index], normalised);
});

function normalise(payload) {
  const copy = { ...payload };
  // Non-enumerable: absent from JSON already, but copied out for clarity.
  delete copy._kiroUpstreamModel;
  if (copy._toolNameMap instanceof Map) {
    copy._toolNameMap = [...copy._toolNameMap.entries()];
  }
  return copy;
}

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
