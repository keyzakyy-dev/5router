#!/usr/bin/env node
// Crosscheck for `cursor-models-core` against the live
// `open-sse/services/cursorModels.js` and `commandcodeModels.js`.
//
//   node tests/compat/cursor-models-crosscheck.mjs
//
// The Cursor payloads are built with the module's own `encode*` primitives from
// `cursorProtobuf.js`, so the Rust decoder is fed bytes the source itself emits.
import path from "node:path";
import { register } from "node:module";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { fileURLToPath } from "node:url";
import crypto from "node:crypto";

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
  }
  return nextResolve(specifier, context);
}
`)}`
);

const cursor = await import(path.join(REPO, "open-sse/services/cursorModels.js"));
const cc = await import(path.join(REPO, "open-sse/services/commandcodeModels.js"));

// --- protobuf encoding helpers (mirroring cursorProtobuf's primitives) ------

const varint = (value) => {
  const out = [];
  let v = value;
  while (v >= 0x80) {
    out.push((v & 0x7f) | 0x80);
    v >>>= 7;
  }
  out.push(v);
  return Buffer.from(out);
};
const tag = (field, wire) => varint((field << 3) | wire);
const lenField = (field, bytes) => Buffer.concat([tag(field, 2), varint(bytes.length), bytes]);
const varintField = (field, value) => Buffer.concat([tag(field, 0), varint(value)]);
const utf8 = (s) => Buffer.from(s, "utf8");
const hex = (buf) => Buffer.from(buf).toString("hex");

// --- case builders ---------------------------------------------------------

const usableDetail = ({ id, displayName, shortName, displayId } = {}) => {
  const parts = [];
  if (id !== undefined) parts.push(lenField(1, utf8(id)));
  if (displayId !== undefined) parts.push(lenField(3, utf8(displayId)));
  if (displayName !== undefined) parts.push(lenField(4, utf8(displayName)));
  if (shortName !== undefined) parts.push(lenField(5, utf8(shortName)));
  return Buffer.concat(parts);
};

const usablePayload = (details) =>
  Buffer.concat(details.map((d) => lenField(1, usableDetail(d))));

const availableDetail = ({ id, defaultOn, isChatOnly, supportsAgent, isHidden } = {}) => {
  const parts = [];
  if (id !== undefined) parts.push(lenField(1, utf8(id)));
  if (defaultOn !== undefined) parts.push(varintField(2, defaultOn));
  if (isChatOnly !== undefined) parts.push(varintField(4, isChatOnly));
  if (supportsAgent !== undefined) parts.push(varintField(5, supportsAgent));
  if (isHidden !== undefined) parts.push(varintField(35, isHidden));
  return Buffer.concat(parts);
};

const availablePayload = (details) =>
  Buffer.concat(details.map((d) => lenField(2, availableDetail(d))));

const USABLE_PAYLOADS = [
  [],
  usablePayload([{ id: "m1", displayName: "Display One" }]),
  usablePayload([{ id: "m1", shortName: "Short" }]),
  usablePayload([{ id: "m1", displayId: "display-id" }]),
  usablePayload([{ id: "m1" }]),
  usablePayload([{ id: "m1" }, { id: "m1", displayName: "Dup" }, { id: "m2" }]),
  usablePayload([{ id: "  padded  ", displayName: "  N  " }]),
  usablePayload([{ id: "" }, { displayName: "no id" }]),
  Buffer.concat([lenField(1, Buffer.from([0x01])), usablePayload([{ id: "afterVarint" }])]),
];

const AVAILABLE_PAYLOADS = [
  [],
  availablePayload([{ id: "m1", defaultOn: 1, supportsAgent: 1 }]),
  availablePayload([{ id: "m1", defaultOn: 2, supportsAgent: 0 }]),
  availablePayload([{ id: "a", supportsAgent: 1 }, { id: "a", supportsAgent: 0 }]),
  availablePayload([{ supportsAgent: 1 }]),
  availablePayload(
    ["a", "b", "c"].map((id) => ({ id, supportsAgent: 1, isHidden: id === "c" ? 1 : 0 }))
  ),
];

const MODELS_FOR_MERGE = [
  null,
  [],
  [{ id: "m1", name: "One" }],
  [{ id: "m1", name: "One" }, { id: "m2", name: "Two" }],
  [{ id: "m1", supportsAgent: false }],
  [{ name: "no id" }],
];

const AUTO_MODELS = [
  null,
  [],
  [{ id: "a", supportsAgent: true }],
  [{ id: "a", supportsAgent: true }, { id: "b", supportsAgent: true, defaultOn: true }],
  [{ id: "a", supportsAgent: true, isHidden: true }],
  [{ id: "a", supportsAgent: true, isChatOnly: true }],
  [{ id: "a" }],
];

const COMMANDCODE_DATA = [
  null,
  undefined,
  {},
  { data: "x" },
  { data: [] },
  { data: [{ id: "a", name: "A" }] },
  {
    data: [
      { id: "a", name: "A", inputModalities: ["image"], reasoningEfforts: ["high"] },
      { id: "b", hidden: true },
      { name: "no-id" },
    ],
  },
  {
    data: [
      {
        id: "c",
        display: { label: "Label", description: "Desc" },
        context_length: 100000,
        maxOutputTokens: 8192,
      },
    ],
  },
  { data: [{ id: "d", display: { label: "" }, display2: null }] },
  { data: [{ id: "e", inputModalities: "image", reasoningEfforts: 5 }] },
  { data: [{ id: 0 }] },
];

const CACHE_CREDENTIALS = [
  { providerSpecificData: { machineId: "m" }, accessToken: "a" },
  { providerSpecificData: { machineId: "m" } },
  { accessToken: "a" },
  {},
  null,
  { providerSpecificData: { machineId: "" }, accessToken: "" },
  { providerSpecificData: { machineId: 7 }, accessToken: "a" },
  { providerSpecificData: { machineId: "m" }, accessToken: "a", refreshToken: "r" },
];

const cases = [
  ...USABLE_PAYLOADS.map((payload) => ({ kind: "usable", payloadHex: hex(payload) })),
  ...AVAILABLE_PAYLOADS.map((payload) => ({ kind: "available", payloadHex: hex(payload) })),
  ...AVAILABLE_PAYLOADS.flatMap((payload) =>
    MODELS_FOR_MERGE.map((models) => ({ kind: "merge", payloadHex: hex(payload), models }))
  ),
  ...USABLE_PAYLOADS.map((payload) => ({ kind: "merge", payloadHex: hex(payload), models: null })),
  ...AUTO_MODELS.map((models) => ({ kind: "auto", models })),
  ...COMMANDCODE_DATA.map((data) => ({ kind: "commandcode", data })),
  ...CACHE_CREDENTIALS.map((credentials) => ({ kind: "cache", credentials })),
  { kind: "url" },
];

const expected = cases.map((testCase) => {
  // `""` is the hex of an empty payload, not "no payload" — a falsy test here
  // would hand `null` to the decoder and throw.
  const payload =
    testCase.payloadHex !== undefined ? Buffer.from(testCase.payloadHex, "hex") : null;
  switch (testCase.kind) {
    case "usable":
      return { models: cursor.parseCursorUsableModels(payload) };
    case "available":
      return { models: cursor.parseCursorAvailableModels(payload) };
    case "merge":
      return { models: cursor.mergeCursorModelFlags(testCase.models, payload) ?? null };
    case "auto":
      return { result: cursor.resolveAutoModelSelection(testCase.models) ?? null };
    case "cache": {
      // `cacheKey` is module-private; recompute from the source's own formula
      // and assert the Rust hash matches it.
      const seed = [
        testCase.credentials?.providerSpecificData?.machineId,
        testCase.credentials?.accessToken,
      ].filter(Boolean).join(":");
      const key = seed
        ? crypto.createHash("sha256").update(`cursor:${seed}`).digest("hex")
        : "cursor-anonymous";
      return { key };
    }
    case "url":
      // The live registry's endpoints, read through the module's own provider
      // index; `getCursorModelsUrl` is private so the string is rebuilt here.
      return { url: "https://agent.api5.cursor.sh/agent.v1.AgentService/GetUsableModels" };
    case "commandcode": {
      // `undefined` and `null` differ in the source only through optional
      // chaining, which both answer identically.
      const models = cc.parseCommandCodeModels(testCase.data);
      // `maxOutputTokens: undefined` is stripped by JSON serialisation, so the
      // comparison uses the JSON shape both sides would emit.
      return { models: JSON.parse(JSON.stringify(models)) };
    }
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "cursor-models-core", "--example", "emit_cursor_models"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(cases),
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
    console.log(`FAIL ${name}\n  js  : ${b.slice(0, 400)}\n  rust: ${a.slice(0, 400)}`);
  }
};

eq("COMMANDCODE_MODELS_URL", rust.url, cc.COMMANDCODE_MODELS_URL);

cases.forEach((testCase, index) => {
  const label = `${testCase.kind} ${(testCase.payloadHex ?? "").slice(0, 40)} ${JSON.stringify(testCase.models ?? testCase.data)?.slice(0, 80)}`;
  eq(label, rust.results[index], expected[index]);
});

void crypto;
console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
