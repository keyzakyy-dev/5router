#!/usr/bin/env node
// Crosscheck for `modality-core` against the live
// `open-sse/translator/concerns/modality.js`.
//
//   node tests/compat/modality-crosscheck.mjs
//
// Both the returned boolean and the *mutated* body are compared, so a port that
// removes the right blocks but appends placeholders in a different order fails.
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
    if (existsSync(candidate.href)) return nextResolve(candidate.href, context);
    if (existsSync(candidate)) return nextResolve(candidate.href, context);
  }
  return nextResolve(specifier, context);
}
`)}`
);

const { stripUnsupportedModalities } = await import(
  path.join(REPO, "open-sse/translator/concerns/modality.js")
);
const { FORMATS } = await import(path.join(REPO, "open-sse/translator/formats.js"));

const ALL = { vision: true, audioInput: true, pdf: true };
const NO_VISION = { vision: false, audioInput: true, pdf: true };
const NO_AUDIO = { vision: true, audioInput: false, pdf: true };
const NO_PDF = { vision: true, audioInput: true, pdf: false };

const CASES = [
  { name: "openai all supported", body: { messages: [{ role: "user", content: [{ type: "image_url", image_url: { url: "x" } }] }] }, format: FORMATS.OPENAI, caps: ALL },
  { name: "openai no vision current turn", body: { messages: [{ role: "user", content: [{ type: "text", text: "look" }, { type: "image_url", image_url: {} }, { type: "image_url", image_url: {} }] }] }, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "openai no vision previous turn", body: { messages: [{ role: "user", content: [{ type: "image_url", image_url: {} }] }, { role: "assistant", content: "ok" }, { role: "user", content: "next" }] }, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "openai images + attachments", body: { messages: [{ role: "user", images: ["a"], attachments: [{ contentType: "image/png" }, { contentType: "text/plain" }, { url: "data:image/png;base64,AA" }], experimental_attachments: [{ url: "data:image/x" }, { url: "https://x/y.txt" }], content: "plain" }] }, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "openai missing cap key keeps block", body: { messages: [{ role: "user", content: [{ type: "image_url", image_url: {} }] }] }, format: FORMATS.OPENAI, caps: { audioInput: false } },
  { name: "openai file then image order", body: { messages: [{ role: "user", content: [{ type: "file", file: {} }, { type: "image_url", image_url: {} }] }] }, format: FORMATS.OPENAI, caps: { vision: false, audioInput: true, pdf: false } },
  { name: "openai empty messages", body: { messages: [] }, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "openai string content", body: { messages: [{ role: "user", content: "hi" }] }, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "openai missing messages", body: {}, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "kiro same as openai", body: { messages: [{ role: "user", content: [{ type: "image", image: {} }] }] }, format: FORMATS.KIRO, caps: NO_VISION },
  { name: "cursor same as openai", body: { messages: [{ role: "user", content: [{ type: "input_audio" }] }] }, format: FORMATS.CURSOR, caps: NO_AUDIO },
  { name: "commandcode audio_url", body: { messages: [{ role: "user", content: [{ type: "audio_url" }] }] }, format: FORMATS.COMMANDCODE, caps: NO_AUDIO },
  { name: "ollama audio", body: { messages: [{ role: "user", content: [{ type: "input_audio" }] }] }, format: FORMATS.OLLAMA, caps: NO_AUDIO },
  { name: "claude document", body: { messages: [{ role: "user", content: [{ type: "document", source: {} }, { type: "image", source: {} }] }] }, format: FORMATS.CLAUDE, caps: NO_PDF },
  { name: "claude no vision", body: { messages: [{ role: "user", content: [{ type: "image", source: {} }] }, { role: "user", content: [{ type: "image", source: {} }] }] }, format: FORMATS.CLAUDE, caps: NO_VISION },
  { name: "responses input_image", body: { input: [{ role: "user", content: [{ type: "input_image" }, { type: "input_text", text: "keep" }] }] }, format: FORMATS.OPENAI_RESPONSES, caps: NO_VISION },
  { name: "responses input_file", body: { input: [{ content: [{ type: "input_file" }] }] }, format: FORMATS.OPENAI_RESPONSE, caps: NO_PDF },
  { name: "codex input_file", body: { input: [{ content: [{ type: "input_file" }] }] }, format: FORMATS.CODEX, caps: NO_PDF },
  { name: "gemini inlineData", body: { contents: [{ parts: [{ inlineData: { mimeType: "image/png" } }, { text: "keep" }] }] }, format: FORMATS.GEMINI, caps: NO_VISION },
  { name: "gemini fileData audio", body: { contents: [{ parts: [{ fileData: { mimeType: "audio/mp3" } }] }] }, format: FORMATS.GEMINI_CLI, caps: NO_AUDIO },
  { name: "gemini pdf", body: { contents: [{ parts: [{ inlineData: { mimeType: "application/pdf" } }] }] }, format: FORMATS.VERTEX, caps: NO_PDF },
  { name: "gemini unknown mime kept", body: { contents: [{ parts: [{ inlineData: { mimeType: "text/plain" } }] }] }, format: FORMATS.GEMINI, caps: NO_VISION },
  { name: "gemini non-string mime", body: { contents: [{ parts: [{ inlineData: { mimeType: 5 } }] }] }, format: FORMATS.GEMINI, caps: NO_VISION },
  { name: "gemini missing contents", body: {}, format: FORMATS.GEMINI, caps: NO_VISION },
  { name: "gemini parts not array", body: { contents: [{ parts: "x" }] }, format: FORMATS.GEMINI, caps: NO_VISION },
  { name: "antigravity request contents", body: { request: { contents: [{ parts: [{ inlineData: { mimeType: "audio/mp3" } }] }] }, contents: [{ parts: [{ inlineData: { mimeType: "image/png" } }] }] }, format: FORMATS.ANTIGRAVITY, caps: NO_AUDIO },
  { name: "antigravity without request", body: { contents: [{ parts: [{ inlineData: { mimeType: "image/png" } }] }] }, format: FORMATS.ANTIGRAVITY, caps: NO_VISION },
  { name: "unknown format falls back", body: { messages: [{ role: "user", content: [{ type: "image_url", image_url: {} }] }] }, format: "made-up", caps: NO_VISION },
  { name: "null body", body: null, format: FORMATS.OPENAI, caps: NO_VISION },
  { name: "null caps", body: { messages: [{ role: "user", content: [{ type: "image_url", image_url: {} }] }] }, format: FORMATS.OPENAI, caps: null },
];

const expected = CASES.map((testCase) => {
  const body = structuredClone(testCase.body);
  const stripped = stripUnsupportedModalities(body, testCase.format, testCase.caps);
  return { stripped, body };
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "modality-core", "--example", "emit_modality"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(
        CASES.map(({ body, format, caps }) => ({ body, format, caps }))
      ),
    }
  )
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const a = JSON.stringify(rustValue ?? null);
  const b = JSON.stringify(jsValue ?? null);
  if (a !== b) {
    fail++;
    let i = 0;
    while (i < Math.max(a.length, b.length) && a[i] === b[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${b.slice(Math.max(0, i - 100), i + 260)}\n  rust: ${a.slice(Math.max(0, i - 100), i + 260)}`
    );
  }
};

CASES.forEach((testCase, index) => {
  eq(`${testCase.name} — return`, rust.results[index].stripped, expected[index].stripped);
  eq(`${testCase.name} — body`, rust.results[index].body, expected[index].body);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
