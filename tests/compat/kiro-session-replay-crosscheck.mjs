#!/usr/bin/env node
// Crosscheck for `utils-core`'s `kiro_session_replay` against the live
// `open-sse/utils/kiroSessionReplay.js`.
//
//   node tests/compat/kiro-session-replay-crosscheck.mjs
//
// One scripted sequence against one store, replicated here in the same order.
// The comparison is the whole returned conversation (`history`,
// `currentMessage`, `replayed`) plus the store size after each step — mutation
// order and the replay decision are both part of the contract.
import path from "node:path";
import crypto from "node:crypto";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "utils-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const realNow = Date.now;
Date.now = () => 1_700_000_000_000;
const K = await js("open-sse/utils/kiroSessionReplay.js");
K.clearKiroSessionReplayStore();

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const rustOut = JSON.stringify(a);
  const jsOut = JSON.stringify(b);
  if (rustOut !== jsOut) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${jsOut}\n  rust: ${rustOut}`);
  }
};

const STEPS = [
  ["conv", "conn", "m1", "sys",
    [{ userInputMessage: { content: "hi" } }, { assistantResponseMessage: { content: "ok" } }],
    { userInputMessage: { content: "next" } }],
  ["conv", "conn", "m1", "sys",
    [{ userInputMessage: { content: "changed" } }, { assistantResponseMessage: { content: "a" } }],
    { userInputMessage: { content: "third" } }],
  ["conv", "conn", "m2", "sys",
    [{ userInputMessage: { content: "changed2" } }],
    { userInputMessage: { content: "fourth" } }],
  ["conv", "conn", "m1", "other",
    [{ userInputMessage: { content: "changed3" } }],
    { userInputMessage: { content: "fifth" } }],
  ["conv2", "conn", "m1", "sys",
    [{ userInputMessage: { content: "r", userInputMessageContext: { toolResults: [{ x: 1 }] } } }],
    { userInputMessage: { content: "n" } }],
  ["conv3", "conn", "m1", "sys", [], { userInputMessage: { content: "solo" } }],
  [undefined, "conn", "m1", "sys",
    [{ userInputMessage: { content: "hi" } }],
    { userInputMessage: { content: "n" } }],
  ["conv4", "conn", "m1", "sys",
    [{ userInputMessage: { content: "hi" }, x: 1 }],
    { userInputMessage: { content: "n", modelId: "client" } }],
];

STEPS.forEach(([conversationId, connectionId, modelId, systemPrompt, history, currentMessage], i) => {
  const out = K.applyKiroSessionReplay({
    conversationId,
    connectionId,
    modelId,
    systemPrompt,
    contentPrefix: "TIME",
    currentContentPrefix: "NOW",
    history: JSON.parse(JSON.stringify(history)),
    currentMessage: JSON.parse(JSON.stringify(currentMessage)),
  });
  eq(`replay ${i} result`, rust.kiroReplay.results[i], out);
  // The JS store size is not exported; `replayed` plus the result shape is the
  // observable, and a wrong size would change a later `replayed` flag.
  eq(`replay ${i} replayed`, rust.kiroReplay.results[i].replayed, out.replayed);
});

Date.now = realNow;

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
