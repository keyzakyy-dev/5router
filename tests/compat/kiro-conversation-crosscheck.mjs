#!/usr/bin/env node
// Crosscheck for `schema-translator`'s `kiro_conversation` module against the
// live `open-sse/translator/concerns/kiroConversation.js`.
//
//   node tests/compat/kiro-conversation-crosscheck.mjs
//
// The canonicalizer is the risky unit: it merges same-role turns, repairs broken
// tool-use/result pairs, and falls back to flattening everything into text. Each
// case is run through both sides and the whole `{history, currentMessage,
// repairs, valid, errors}` result is compared, key order included.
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
    ["run", "-q", "-p", "schema-translator", "--example", "emit_kiro_conversation"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "inherit"],
    }
  )
);

const conv = await import(
  path.join(REPO, "open-sse/translator/concerns/kiroConversation.js")
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  let rustOut;
  try {
    rustOut = JSON.stringify(rustValue);
  } catch {
    rustOut = "<unserialisable>";
  }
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

// Mirrors `examples/emit_kiro_conversation.rs`.
const TOOL_INPUTS = [
  [
    {
      type: "function",
      function: {
        name: "read file",
        description: "d1",
        parameters: {
          type: "object",
          additionalProperties: false,
          properties: {
            p: { type: "string", additionalProperties: true },
            q: { type: "number" },
          },
          required: ["p", "missing", "p"],
        },
      },
    },
    { name: "claude_tool", description: "", input_schema: { type: "object", properties: { x: {} }, required: [] } },
    { function: { name: "read file", description: "dup" } },
    { function: { name: "   " } },
    { name: "name!", parameters: { type: "object", properties: {} } },
    { name: "name?", parameters: { type: "object", properties: {} } },
    { name: "no-schema" },
    5,
    { function: { name: "no-desc" } },
    { name: "__x__", parameters: {} },
    { name: "has desc", description: "explicit" },
  ],
  [],
  "not an array",
  null,
];

eq(
  "normalizedSpecs",
  rust.normalizedSpecs,
  TOOL_INPUTS.map((tools) => {
    const out = conv.normalizeKiroToolSpecs(tools);
    return { specs: out.specs, nameMap: [...out.nameMap.entries()] };
  })
);

const CASES = [
  {
    history: [],
    currentMessage: { userInputMessage: { content: "go", modelId: "m1" } },
    modelId: "m1",
    toolSpecs: [{ toolSpecification: { name: "read", description: "d", inputSchema: { json: { type: "object" } } } }],
    nameMap: [],
  },
  {
    currentMessage: {
      userInputMessage: {
        content: "  ",
        userInputMessageContext: { toolResults: [{ toolUseId: "t1", content: "x" }] },
      },
    },
    modelId: "m1",
    toolSpecs: [{ toolSpecification: { name: "read" } }],
  },
  {
    history: [
      { userInputMessage: { content: "q1", modelId: "m1" } },
      {
        assistantResponseMessage: {
          content: "a1",
          toolUses: [
            { toolUseId: "t1", name: "read", input: { p: 1 } },
            { toolUseId: "t2", name: "write", input: '{"q":2}' },
          ],
        },
      },
      {
        userInputMessage: {
          content: "",
          userInputMessageContext: {
            toolResults: [
              { toolUseId: "t1", content: [{ text: "a" }, { text: "b" }] },
              { toolUseId: "zzz", content: "orphan" },
            ],
          },
        },
      },
    ],
    currentMessage: { userInputMessage: { content: "next" } },
    modelId: "m1",
    toolSpecs: [{ toolSpecification: { name: "read" } }, { toolSpecification: { name: "write" } }],
    nameMap: [["readSrc", "read"]],
  },
  {
    history: [
      { assistantResponseMessage: { content: "early" } },
      { userInputMessage: { content: "u1" } },
      { userInputMessage: { content: "u2", userInputMessageContext: { tools: [{ t: 1 }] } } },
      { assistantResponseMessage: { content: "a1" } },
      { assistantResponseMessage: { content: "a2" } },
    ],
    currentMessage: { userInputMessage: { content: "done" } },
    modelId: "m1",
  },
  { history: [], modelId: "m1" },
  {
    history: [
      { userInputMessage: { content: "q" } },
      {
        assistantResponseMessage: {
          toolUses: [
            { toolUseId: "same id!", name: "read", input: [1] },
            { toolUseId: "same id!", name: "nope", input: {} },
            { toolUseId: "", name: "read", input: null },
            { toolUseId: "---", name: "read", input: "not json" },
          ],
        },
      },
      {
        userInputMessage: {
          userInputMessageContext: {
            toolResults: [
              { toolUseId: "same id!", status: "error", content: "e" },
              { toolUseId: "same id!", content: "ok" },
            ],
          },
        },
      },
    ],
    currentMessage: { userInputMessage: { content: "c" } },
    toolSpecs: [{ toolSpecification: { name: "read" } }],
  },
  {
    history: [
      { userInputMessage: { content: "q" } },
      { assistantResponseMessage: { toolUses: [{ toolUseId: "t1", name: "read", input: {} }] } },
    ],
    currentMessage: { userInputMessage: { content: "" } },
    toolSpecs: [{ toolSpecification: { name: "read" } }],
  },
  {
    history: [
      {
        userInputMessage: {
          content: "q",
          userInputMessageContext: { toolResults: [{ toolUseId: "lead", content: "L" }] },
        },
      },
      { assistantResponseMessage: { content: "a" } },
    ],
    currentMessage: { userInputMessage: { content: "c" } },
    toolSpecs: [],
  },
  { history: "nope", currentMessage: { userInputMessage: { content: "c" } } },
  {
    history: [
      { userInputMessage: { content: "a" }, assistantResponseMessage: { content: "b" } },
      { userInputMessage: { content: "q" } },
      { assistantResponseMessage: { content: "a1" } },
      {
        userInputMessage: {
          userInputMessageContext: { toolResults: [{ toolUseId: "x", content: { obj: 1 } }] },
        },
      },
    ],
    currentMessage: { userInputMessage: { content: "c" } },
  },
];

const jsCanonical = CASES.map((testCase) => {
  const out = conv.canonicalizeKiroConversation({
    history: testCase.history,
    currentMessage: testCase.currentMessage,
    modelId: testCase.modelId,
    toolSpecs: testCase.toolSpecs ?? [],
    nameMap: new Map(testCase.nameMap ?? []),
  });
  return {
    history: out.history,
    currentMessage: out.currentMessage,
    repairs: out.repairs,
    valid: out.valid,
    errors: out.errors,
  };
});

jsCanonical.forEach((result, index) => {
  eq(`canonical[${index}]`, rust.canonical[index], result);
  eq(
    `validated[${index}]`,
    rust.validated[index],
    conv.validateKiroConversation(
      result.history,
      result.currentMessage,
      CASES[index].toolSpecs ?? []
    )
  );
});

eq("emptyContent", rust.emptyContent, [
  conv.kiroEmptyUserContent(true),
  conv.kiroEmptyUserContent(false),
]);

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
