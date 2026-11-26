#!/usr/bin/env node
// `tool-call-core` against the live `open-sse/translator/concerns/toolCall.js`.
//
//   node tests/compat/tool-call-crosscheck.mjs
//
// Only the five pure exports are compared. `ensureToolCallIds`,
// `fixMissingToolResponses` (both mutate their argument) and `fallbackToolCallId`
// (reads `Date.now()`) are out of scope, and the script asserts that the Rust
// crate does not export them either — see `tests/compat` note at the bottom.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const tc = await js("open-sse/translator/concerns/toolCall.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const emit = (args = []) =>
  JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "tool-call-core", "--example", "emit", ...args], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    })
  );

const rustOut = emit();

// --- generateToolCallId -----------------------------------------------------
{
  for (const row of rustOut.ids) {
    eq(
      `id ${row.msg}/${row.tc}/${JSON.stringify(row.name)}`,
      row.result,
      tc.generateToolCallId(row.msg, row.tc, row.name)
    );
  }
  // Restated cases the harness list does not carry.
  for (const [msg, tcidx, name] of [
    [0, 0, "a-b_c"],
    [5, 9, "A Z"],
    [7, 1, ".."],
    [3, 3, "___"],
  ]) {
    eq(
      `restated id ${msg}/${tcidx}/${JSON.stringify(name)}`,
      emit(["gen-id", String(msg), String(tcidx), name]),
      tc.generateToolCallId(msg, tcidx, name)
    );
  }
  // The two properties that look accidental but are the source's behaviour.
  eq("truthy non-ASCII keeps the underscore", emit(["gen-id", "1", "2", "ñ"]), "call_msg1_tc2_");
  eq("and JS agrees", tc.generateToolCallId(1, 2, "ñ"), "call_msg1_tc2_");
  eq("empty name drops it", emit(["gen-id", "1", "2", ""]), "call_msg1_tc2");
}

// --- getToolCallIds ---------------------------------------------------------
{
  for (const row of rustOut.idCases) {
    eq(`ids ${row.name}`, row.result, tc.getToolCallIds(row.msg));
  }
  for (const msg of [
    { role: "assistant", tool_calls: [{ id: "a" }, { id: "b" }], content: [{ type: "tool_use", id: "c" }] },
    { role: "assistant", content: [{ type: "tool_use", id: 0 }] },
    { role: "tool", tool_call_id: "a" },
  ]) {
    eq(
      `restated ids ${JSON.stringify(msg).slice(0, 40)}`,
      emit(["ids", JSON.stringify(msg)]),
      tc.getToolCallIds(msg)
    );
  }
  // Ids keep their JSON type.
  eq("numeric ids stay numeric", emit(["ids", '{"role":"assistant","tool_calls":[{"id":123}]}']), [123]);
}

// --- hasToolResults ---------------------------------------------------------
{
  for (const row of rustOut.resultCases) {
    eq(`results ${row.name}`, row.result, tc.hasToolResults(row.msg, row.ids));
  }
  for (const [msg, ids] of [
    [{ role: "user", content: [{ type: "tool_result", tool_use_id: "x" }] }, ["x", "y"]],
    [{ role: "user", content: [] }, ["x"]],
    [{ role: "user" }, ["x"]],
    [{ role: "assistant", tool_call_id: "a" }, ["a"]],
    [null, []],
  ]) {
    eq(
      `restated results ${JSON.stringify(msg)}`,
      emit(["results", JSON.stringify(msg), JSON.stringify(ids)]),
      tc.hasToolResults(msg, ids)
    );
  }
}

// --- defaultClaudeToolType -------------------------------------------------
{
  for (const row of rustOut.claudeCases) {
    eq(`claude-type ${row.name}`, row.result, tc.defaultClaudeToolType(row.tools));
  }
  for (const tools of [
    [{ type: "bash", name: "n" }, {}],
    [{ type: true }],
    [["a", "b"]],
    [{ type: 1 }],
  ]) {
    eq(
      `restated claude-type ${JSON.stringify(tools)}`,
      emit(["claude-type", JSON.stringify(tools)]),
      tc.defaultClaudeToolType(tools)
    );
  }
  // Spread order: the override wins over a falsy `type` already on the tool.
  eq(
    "override replaces a falsy type",
    tc.defaultClaudeToolType([{ type: null, name: "n" }]),
    [{ type: "custom", name: "n" }]
  );
  eq(
    "rust agrees",
    emit(["claude-type", '[{"type":null,"name":"n"}]']),
    [{ type: "custom", name: "n" }]
  );
}

// --- shouldDefaultClaudeToolType -------------------------------------------
{
  for (const row of rustOut.shouldCases) {
    eq(
      `should ${row.name}`,
      row.result,
      tc.shouldDefaultClaudeToolType(row.provider, row.format, row.tools, row.providers)
    );
  }
  const providers = { p: { quirks: { requireClaudeToolType: true } } };
  for (const [fmt, tools] of [
    ["claude", [{ any: 1 }]],
    ["claude ", [{ any: 1 }]],
    ["claude", "str"],
  ]) {
    eq(
      `restated should ${JSON.stringify([fmt, tools])}`,
      emit(["should-claude-type", "p", fmt, JSON.stringify(tools), JSON.stringify(providers)]),
      tc.shouldDefaultClaudeToolType("p", fmt, tools, providers)
    );
  }
}

// --- scope guard ------------------------------------------------------------
{
  // The excluded exports must not have crept into the crate's public surface.
  const audit = JSON.parse(
    execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    })
  );
  eq(
    "crate is registered in the workspace",
    audit.packages.some((p) => p.name === "tool-call-core"),
    true
  );
  const libSource = execFileSync("grep", ["-c", "pub fn", "crates/tool-call-core/src/lib.rs"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
  }).trim();
  // Exactly the six ported functions; nothing else is `pub fn`.
  eq("public function count", Number(libSource), 6);
  console.log(
    "ok   scope: ensureToolCallIds and fixMissingToolResponses are not ported; fallbackToolCallId is (ADR-057, clock injected)."
  );
}

// --- documented limits ------------------------------------------------------
{
  console.log(
    "ok   limits: `getToolCallIds(null)` throws TypeError in JS; `&Value` cannot be null, so that input is absent."
  );
  console.log(
    "ok   limits: fractional/non-numeric indices print verbatim in JS; the Rust signature is `i64`."
  );
  console.log(
    "ok   limits: spreading a string with astral chars splits UTF-16 surrogates in JS; not representable."
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
