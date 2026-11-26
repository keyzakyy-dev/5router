#!/usr/bin/env node
// Crosscheck for `utils-core`'s `kiro_create_response` against
// `open-sse/utils/kiroCreateResponse.js`.
//
//   node tests/compat/kiro-create-response-crosscheck.mjs
//
// The stream transformer (`transformCreateResponseStreamToSSE`) is not ported
// and is not compared here. The three pure builders are.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const {
  buildKiroCreateResponseUrl,
  buildKiroCreateResponseBody,
  buildKiroCreateResponseHeaders,
} = await import(path.join(REPO, "open-sse/utils/kiroCreateResponse.js"));

const REGIONS = [
  null,
  "",
  "us-east-1",
  "eu-central-1",
  "  eu-central-1  ",
  "ap-south-1",
  "US-EAST-1",
  "-us-east-1",
  "a".repeat(31),
  "a".repeat(32),
  "us_east_1",
];

const BODIES = [
  {
    name: "full",
    body: {
      conversationState: {
        conversationId: "c1",
        currentMessage: {
          userInputMessage: {
            content: "hello",
            modelId: "claude-sonnet-4.5",
            origin: "AI_EDITOR",
            images: [{ format: "PNG", source: { bytes: "QUJD" } }],
            userInputMessageContext: {
              toolResults: [{ toolUseId: "t1", content: [{ text: "a" }, { text: "b" }] }],
              tools: [
                { toolSpecification: { name: "f", inputSchema: { json: { type: "object" } } } },
                { toolSpecification: {} },
                {},
              ],
            },
          },
        },
        history: [],
      },
      profileArn: "arn:body",
      additionalModelRequestFields: {
        thinking: { type: "enabled", display: "summarized" },
        output_config: { effort: "high" },
        reasoning: { effort: "low" },
      },
    },
    model: "fallback",
  },
  {
    name: "no-images",
    body: { conversationState: { currentMessage: { userInputMessage: { content: "hi" } } } },
    model: "m",
  },
  {
    name: "assistant-history",
    body: {
      conversationState: {
        currentMessage: { userInputMessage: { content: "q" } },
        history: [
          {
            assistantResponseMessage: {
              content: "thinking",
              toolUses: [
                { toolUseId: "t1", name: "f", input: { a: 1 } },
                { toolUseId: "t2", name: "g", input: "{\"b\":2}" },
                { toolUseId: "t3", name: "h" },
              ],
            },
          },
        ],
      },
    },
    model: "m",
  },
  { name: "empty", body: {}, model: "m" },
  { name: "no-current", body: { conversationState: { history: [] } }, model: "m" },
  {
    name: "blank-reasoning",
    body: {
      additionalModelRequestFields: { thinking: { type: "" }, reasoning: { effort: "" } },
      conversationState: { currentMessage: { userInputMessage: { content: "x" } } },
    },
    model: "m",
  },
  {
    name: "reasoning-only",
    body: {
      additionalModelRequestFields: { reasoning: { effort: "low" } },
      conversationState: { currentMessage: { userInputMessage: { content: "x" } } },
    },
    model: "m",
  },
  {
    name: "image-without-format",
    body: {
      conversationState: {
        currentMessage: {
          userInputMessage: {
            images: [{ source: { bytes: "QQ==" } }, { format: "jpeg" }],
            userInputMessageContext: {
              toolResults: [{ toolUseId: "t1", content: [] }, { toolUseId: "t2" }],
            },
          },
        },
      },
    },
    model: "m",
  },
  {
    name: "null-current",
    body: { conversationState: { currentMessage: null, history: null } },
    model: "m",
  },
];

const CREDENTIAL_CASES = [
  null,
  { accessToken: "AT" },
  { apiKey: "KEY", providerSpecificData: { authMethod: "api_key" } },
  { accessToken: "AT", providerSpecificData: { authMethod: "api_key" } },
  { accessToken: "AT", providerSpecificData: { authMethod: "external_idp", profileArn: "arn:c" } },
  { accessToken: "", apiKey: "KEY", providerSpecificData: { authMethod: "api_key" } },
  { providerSpecificData: { authMethod: "api_key" } },
  { accessToken: "AT", providerSpecificData: { profileArn: "" } },
];

const cases = [
  ...REGIONS.map((region) => ({ kind: "url", region })),
  ...BODIES.map(({ body, model }) => ({ kind: "body", body, model, credentials: null })),
  ...BODIES.slice(0, 2).map(({ body, model }) => ({
    kind: "body",
    body: { ...body, profileArn: undefined },
    model,
    credentials: { profileArn: "arn:cred" },
  })),
  ...CREDENTIAL_CASES.flatMap((credentials) =>
    [
      { kind: "headers", credentials, body: null },
      { kind: "headers", credentials, body: { profileArn: "arn:body" } },
    ]
  ),
];

const expected = cases.map((testCase) => {
  switch (testCase.kind) {
    case "url":
      return { url: buildKiroCreateResponseUrl(testCase.region ?? undefined) };
    case "body":
      return {
        body: buildKiroCreateResponseBody({
          body: structuredClone(testCase.body),
          credentials: testCase.credentials,
          model: testCase.model,
        }),
      };
    case "headers":
      return {
        headers: Object.entries(
          buildKiroCreateResponseHeaders({ credentials: testCase.credentials, body: testCase.body })
        ),
      };
    default:
      return null;
  }
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_kiro_create_response"],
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
    let i = 0;
    while (i < Math.max(a.length, b.length) && a[i] === b[i]) i++;
    console.log(
      `FAIL ${name} (first diff at ${i})\n  js  : ${b.slice(Math.max(0, i - 110), i + 300)}\n  rust: ${a.slice(Math.max(0, i - 110), i + 300)}`
    );
  }
};

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "url"
      ? `url ${JSON.stringify(testCase.region)}`
      : testCase.kind === "body"
        ? `body case ${index}`
        : `headers ${JSON.stringify(testCase.credentials)} body=${JSON.stringify(testCase.body)}`;
  const fromRust = rust.results[index];
  if (testCase.kind === "url") eq(label, fromRust.url, expected[index].url);
  else if (testCase.kind === "body") eq(label, fromRust.body, expected[index].body);
  else eq(label, fromRust.headers, expected[index].headers);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
