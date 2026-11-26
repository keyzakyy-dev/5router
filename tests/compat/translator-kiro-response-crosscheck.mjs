#!/usr/bin/env node
// Crosscheck for `translator-openai-core`'s `kiro_response` module against the
// live `open-sse/translator/response/kiro-to-openai.js`.
//
//   node tests/compat/translator-kiro-response-crosscheck.mjs
//
// Four streams: structured events, raw SSE strings, a passthrough OpenAI chunk
// with a cloak map, and the same without. The translator is stateful, so each
// sequence is driven through one live state object exactly as the emitter does,
// and the final state (finish reason, usage, chunk index, tool-use flag) is
// compared too.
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
    ["run", "-q", "-p", "translator-openai-core", "--example", "emit_kiro_response"],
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
  path.join(REPO, "open-sse/translator/response/kiro-to-openai.js")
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
      `FAIL ${name} (first diff at ${i})\n  js  : ${jsOut.slice(Math.max(0, i - 80), i + 220)}\n  rust: ${rustOut.slice(Math.max(0, i - 80), i + 220)}`
    );
  }
};

const drive = (chunks, namePairs) => {
  const state = namePairs ? { toolNameMap: new Map(namePairs) } : {};
  const steps = chunks.map(
    (chunk) => mod.kiroToOpenAIResponse(chunk ?? undefined, state) ?? null
  );
  return {
    steps,
    finishReason: state.finishReason ?? null,
    usage: state.usage ?? null,
    // `undefined` stays `undefined` in JS; only a real initialised index is
    // reported.
    ...(state.chunkIndex === undefined ? {} : { chunkIndex: state.chunkIndex }),
    hadToolUse: state.hadToolUse ?? false,
  };
};

// Mirrors `examples/emit_kiro_response.rs`.
const EVENTS = [
  { _eventType: "assistantResponseEvent", content: "He" },
  { assistantResponseEvent: { content: "llo" } },
  { _eventType: "reasoningContentEvent", text: "thinking" },
  { reasoningContentEvent: "raw reasoning" },
  { _eventType: "usageEvent", inputTokens: 3, outputTokens: 2 },
  { _eventType: "toolUseEvent", toolUseId: "t1", name: "read_ide", input: { p: 1 } },
  { _eventType: "assistantResponseEvent", content: "after" },
  { _eventType: "messageStopEvent" },
  { _eventType: "supplementaryWebLinksEvent" },
  { _eventType: "done" },
  { _eventType: "assistantResponseEvent" },
  { event: "assistantResponseEvent", content: "via event key" },
  null,
];

const STRINGS = [
  'event: assistantResponseEvent\ndata: {"content":"from sse"}',
  ':event-type: reasoningContentEvent\n:content-type: application/json\ndata: {"text":"r"}',
  '{"_eventType":"assistantResponseEvent","content":"bare json"}',
  "data: not json at all",
  "event: usageEvent\n:content-type: application/json",
  '{"choices":[{"delta":{"content":"x"}}]}',
];

const PASSTHROUGH = [
  {
    object: "chat.completion.chunk",
    id: "c1",
    choices: [
      {
        index: 0,
        delta: {
          tool_calls: [
            { index: 0, id: "t1", function: { name: "read_ide", arguments: "{}" } },
            { index: 1, function: { arguments: "{}" } },
          ],
        },
      },
      { index: 1, delta: { content: "no calls" } },
      { index: 2 },
    ],
  },
  { object: "chat.completion", choices: [{ index: 0 }] },
  { object: "chat.completion.chunk" },
];

eq("events", rust.events, drive(EVENTS, [["read_ide", "read"]]));
eq("strings", rust.strings, drive(STRINGS, null));
eq("passthroughWithMap", rust.passthroughWithMap, drive(PASSTHROUGH, [["read_ide", "read"]]));
eq("passthroughWithoutMap", rust.passthroughWithoutMap, drive(PASSTHROUGH, null));
eq(
  "emptyMapIsPassthrough",
  rust.emptyMapIsPassthrough,
  drive([{ object: "chat.completion.chunk", id: "c", choices: [] }], [])
);

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
