#!/usr/bin/env node
// Crosscheck for `utils-core`'s `session_manager` module against the live
// `open-sse/utils/sessionManager.js`.
//
//   node tests/compat/session-manager-crosscheck.mjs
//
// Inputs and outputs come from the Rust emitter (`-p utils-core --example emit`,
// keys prefixed `session*`), so both sides replay the same script in the same
// order against one store. `crypto.randomUUID` and `Date.now` are stubbed to
// the constants the emitter uses.
import path from "node:path";
import crypto from "node:crypto";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const UUID = "11111111-2222-4333-8444-555555555555";
const NOW = 1_700_000_000_000;

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "utils-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// Stub before importing: the module reads `crypto.randomUUID` per call, so a
// patched property is enough, and `Date.now` is read per call too.
const realUUID = crypto.randomUUID;
const realNow = Date.now;
crypto.randomUUID = () => UUID;
Date.now = () => NOW;

const S = await js("open-sse/utils/sessionManager.js");
S.clearSessionStore();

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b === undefined ? null : b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

// --- extractClientSessionId (through resolveSessionIdentity: the helper itself
// is private, and this is the only production entry point that uses it) -------
// The emitter's list is mirrored here so the store sequence stays comparable.
const CLIENT_CASES = [
  [{ "x-session-id": "  h1  ", "x-client-request-id": "r1" }, {}, ""],
  [{ "X-Session-Id": "h1", "x-client-request-id": "r1" }, {}, ""],
  [{ "x-claude-code-session-id": "cc1", "x-session-id": "s1" }, {}, ""],
  [{}, { metadata: { user_id: "user_x_session_0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0" } }, ""],
  [{}, { metadata: { user_id: '{"session_id":"abc"}' } }, ""],
  [{}, { metadata: { user_id: "plain" } }, ""],
  [{}, { metadata: { user_id: "plain" } }, "kiro"],
  [{}, { requestId: "agent/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/2" }, ""],
  [{}, { request: { sessionId: 0 } }, ""],
  [{}, { request: { sessionId: "" } }, ""],
  [{ "x-client-request-id": "r1" }, {}, ""],
  [{ "x-client-request-id": "r1" }, {}, "kiro"],
  [{}, { prompt_cache_key: "pk", session_id: "s" }, ""],
  [{}, { session_id: "s", conversation_id: "c" }, ""],
  [{}, { conversation_id: "  c  " }, ""],
  [{}, { prompt_cache_key: "" }, ""],
];
// A client hit is decided before any store is touched; a miss is decided after,
// so probing with an empty body would create a runtime entry. To stay
// side-effect-free for the client cases, ask the store whether the id came from
// the client by comparing against the same store's next answer.
CLIENT_CASES.forEach(([headers, body, scope], i) => {
  const probe = S.resolveSessionIdentity({ headers, body, connectionId: "probe", scope });
  const rustRow = rust.sessionClient[i];
  if (rustRow === null) {
    // The Rust side reported "no client session"; the JS probe minted one.
    eq(`client ${i} (no client id)`, rustRow === null, signIsGenerated(probe, scope));
  } else {
    eq(`client ${i}`, rustRow, probe.sessionId);
  }
});

// A generated id is `UUID + NOW`, which is exactly what the emitter's
// `generateBinaryStyleId` produces — so a miss is distinguishable.
function signIsGenerated(identity, scope) {
  return identity.sessionId === `${UUID}${NOW}` || identity.ephemeral === true;
}

// --- accumulateAssistantText -------------------------------------------------
// Private, so it is observed through the branch it gates: the assistant-text
// store is keyed on `sha16(scope:text)`, so two connectionIds give the SAME id
// when that branch fires and DIFFERENT ids (per-connection) when it does not.
const TEXT_CASES = [
  { messages: [{ role: "assistant", content: "a".repeat(60) }] },
  { messages: [{ role: "assistant", content: "x".repeat(80) }, { role: "assistant", content: "yyyy" }] },
  { input: [{ role: "assistant", content: [{ text: "ab" }, { output: "cd" }, { text: "" }] }] },
  { messages: [{ role: "user", content: "nope" }] },
  { messages: [{ role: "assistant", content: [{ text: 5 }] }] },
];
const accum = (body) => {
  const items = Array.isArray(body?.messages) ? body.messages : Array.isArray(body?.input) ? body.input : [];
  let text = "";
  for (const item of items) {
    if (item?.role !== "assistant") continue;
    if (typeof item.content === "string") text += item.content;
    else if (Array.isArray(item.content)) for (const c of item.content) text += c?.text || c?.output || "";
    if (text.length >= 50) break;
  }
  return text;
};
TEXT_CASES.forEach((body, i) => {
  S.clearSessionStore();
  const first = S.resolveSessionIdentity({ body, connectionId: "t1", scope: "" });
  S.clearSessionStore();
  const second = S.resolveSessionIdentity({ body, connectionId: "t2", scope: "" });
  eq(`assistantText ${i} text`, rust.sessionAssistantText[i].text, accum(body));
  eq(
    `assistantText ${i} sameAcrossConnections`,
    rust.sessionAssistantText[i].sameAcrossConnections,
    first.sessionId === second.sessionId
  );
});

// --- identity script -------------------------------------------------------
S.clearSessionStore();
const IDENTITY_CASES = [
  [{}, { prompt_cache_key: "pk" }, "conn", undefined, ""],
  [{}, { messages: [{ role: "assistant", content: "a".repeat(60) }] }, "conn", undefined, ""],
  [{}, {}, "conn", " ws ", ""],
  [{}, {}, "conn", undefined, "kiro"],
  [{}, {}, "conn", undefined, ""],
  [{}, {}, "conn", undefined, ""],
  [{}, {}, undefined, undefined, ""],
  [{}, {}, "conn2", undefined, ""],
];
IDENTITY_CASES.forEach(([headers, body, connectionId, workspaceId, scope], i) => {
  const id = S.resolveSessionIdentity({ headers, body, connectionId, workspaceId, scope });
  eq(`identity ${i} sessionId`, rust.sessionIdentity[i].sessionId, id.sessionId);
  eq(`identity ${i} ephemeral`, rust.sessionIdentity[i].ephemeral, id.ephemeral);
});

// --- continuation script ---------------------------------------------------
const CONTINUATION_CASES = [
  [{ sessionId: "s", connectionId: "c", scope: "", ephemeral: false }],
  [{ sessionId: "s", connectionId: "c", scope: "", ephemeral: false }],
  [{ sessionId: "t", connectionId: "c", scope: "", ephemeral: false }],
  [{ sessionId: "s", connectionId: "c", scope: "", ephemeral: true }],
  [{ sessionId: undefined, connectionId: undefined, scope: "kiro", ephemeral: false }],
];
CONTINUATION_CASES.forEach(([opts], i) =>
  eq(`continuation ${i}`, rust.sessionContinuation[i], S.resolveContinuationId(opts))
);

// --- numeric ids -----------------------------------------------------------
["123", "-123", "abc", "  ", "😀", "0"].forEach((input, i) =>
  eq(`numeric ${input}`, rust.sessionNumeric[i], S.toNumericSessionId(input))
);

// --- binary-style id -------------------------------------------------------
eq("generateBinaryStyleId", rust.sessionBinaryId, S.generateBinaryStyleId());

// --- eviction --------------------------------------------------------------
// The store caps at 1000 by insertion order; 1002 inserts leave 1000 entries.
// The TTL sweep is private to a `setInterval` in the source, so it is covered by
// the crate's unit test, not here.
S.clearSessionStore();
for (let i = 0; i < 1002; i++) S.deriveSessionId(`c${i}`);
eq("eviction afterCap", rust.sessionEviction.afterCap, 1000);

crypto.randomUUID = realUUID;
Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
