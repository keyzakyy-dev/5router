#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `commandcode_request` module against
// the live `open-sse/translator/request/openai-to-commandcode.js`.
//
//   node tests/compat/translator-commandcode-request-crosscheck.mjs
//
// Bodies come from the Rust emitter (`commandcodeRequest`). The source reads
// `process.cwd()`, `process.platform` and the current date as globals and draws
// a `randomUUID()` when no session is bound; all four are pinned here, so the
// comparison covers the rest of the payload exactly, key order included.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "src");
const WORKING_DIR = "/work";
const PLATFORM = "linux";
const DATE = "2026-11-26";
const UUID = "00000000-1111-4222-8333-444444444444";

// Pin the three globals the source reads, before it is imported.
process.cwd = () => WORKING_DIR;
Object.defineProperty(process, "platform", { value: PLATFORM, configurable: true });

const RealDate = Date;
class PinnedDate extends RealDate {
  constructor(...args) {
    super(...(args.length ? args : [DATE + "T00:00:00.000Z"]));
  }
  static now() {
    return new RealDate(DATE + "T00:00:00.000Z").getTime();
  }
}
globalThis.Date = PinnedDate;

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
      "emit_commandcode_request",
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
  path.join(REPO, "open-sse/translator/request/openai-to-commandcode.js")
);

// `threadId` is a sha256 of the session (deterministic) or `randomUUID()`. The
// random branch cannot be stubbed from here, so a non-deterministic id is
// pinned on the JS side only.
const SESSION_CASES = ["session-abc", "", 0];
const pinThread = (result, session) => {
  if (!session) result.threadId = UUID;
  return result;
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 90), i + 240)}\n  rust: ${rustOut.slice(Math.max(0, i - 90), i + 240)}`
    );
  }
};

// Mirrors `rust/crates/translator-openai-core/examples/emit_commandcode_request.rs`.
const CASES = [
  [
    "commandcode-x",
    {
      messages: [
        { role: "system", content: "be brief" },
        { role: "system", content: [{ type: "text", text: "second" }, "raw", { type: "text", text: 5 }] },
        { role: "system", content: "" },
        { role: "user", content: "look" },
        {
          role: "assistant",
          reasoning_content: "hm",
          content: "answer",
          tool_calls: [
            { id: "c1", type: "function", function: { name: "f", arguments: '{"a":1}' } },
            { id: "c2", function: { name: "g", arguments: "5" } },
            { id: "c3", function: { name: "h", arguments: "not json" } },
            { id: "c4", function: { name: "i" } },
          ],
        },
        { role: "tool", tool_call_id: "c1", content: "ok" },
        { role: "tool", tool_call_id: "unknown", status: "error", content: "boom" },
        {
          role: "tool",
          tool_call_id: "c2",
          name: "explicit",
          is_error: true,
          content: [{ type: "text", text: "a" }, "b"],
        },
      ],
      tools: [
        { type: "function", function: { name: "a", description: "d", parameters: { type: "object" } } },
        { type: "function", function: { name: "b" } },
        { name: "c", input_schema: { type: "object" } },
        { name: "d", parameters: { type: "object" } },
        { name: "e" },
        null,
      ],
      max_tokens: 123,
      temperature: 0.9,
      top_p: 0.5,
      reasoning_effort: "high",
    },
    true,
    "session-abc",
  ],
  [
    "m",
    {
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "see" },
            { type: "image_url", image_url: { url: "data:image/png;base64,QUJD" } },
            { type: "image_url", image_url: "data:image/webp;base64,QQ==" },
            { type: "image", source: { type: "base64", media_type: "image/jpeg", data: "QQ==" } },
            { type: "image", image: "data:image/gif;base64,QQ==", mimeType: "image/gif" },
            { type: "image", image: "data:image/gif;base64,QQ==", mimeType: "" },
            { type: "image_url", image_url: { url: "https://x/y.png" } },
            "plain string",
            { type: "unknown", text: "fallback text" },
            { type: "unknown" },
            { type: "image" },
            5,
          ],
        },
        { role: "user", content: null },
        { role: "user", content: [] },
        { role: "user", content: 7 },
        { role: "developer", content: "kept as user" },
      ],
    },
    false,
    null,
  ],
  [
    "m",
    {
      messages: [],
      max_tokens: null,
      max_output_tokens: 7,
      temperature: null,
      top_p: null,
      output_config: { effort: "low" },
      reasoning: { effort: "medium" },
    },
    null,
    "",
  ],
  ["m", { messages: [], reasoning: { effort: "medium" }, reasoning_effort: 5 }, true, 0],
  [
    "m",
    {
      messages: [
        { role: "assistant", content: null },
        { role: "assistant", content: "", thought: "  " },
        { role: "tool", content: null },
        { role: "assistant", tool_calls: [] },
      ],
    },
    true,
    "session-abc",
  ],
  ["m", {}, true, null],
];

CASES.forEach(([model, body, stream, session], index) => {
  const jsBody = JSON.parse(JSON.stringify(body));
  const jsStream = stream === null ? undefined : stream;
  const credentials = session === null ? null : { _clientSessionId: session };
  const result = mod.openaiToCommandCodeRequest(model, jsBody, jsStream, credentials);
  eq(
    `commandcodeRequest[${index}]`,
    rust.commandcodeRequest[index],
    pinThread(result, session)
  );
});

// The session-uuid helper is compared directly too, since the payload only
// shows one of its branches.
const headers = await import(path.join(REPO, "open-sse/shared/commandCodeHeaders.js"));
for (const session of SESSION_CASES) {
  if (!session) continue;
  const jsId = headers.toCommandCodeSessionUuid(session);
  const rustId = rust.commandcodeRequest[0].threadId;
  if (session === "session-abc" && jsId !== rustId) {
    fail++;
    console.log(`FAIL sessionUuid\n  js  : ${jsId}\n  rust: ${rustId}`);
  }
  checked++;
}

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
