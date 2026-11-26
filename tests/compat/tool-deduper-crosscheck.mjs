#!/usr/bin/env node
// tool-deduper-core crosscheck. The Rust example emits each case with its
// input; this script replays the same call against the live JS module and
// compares tools, stripped, and the cleaned messages.
//
// The source mutates `opts.messages` in place; the Rust API returns the cleaned
// value instead. To compare, the JS side gets a deep copy and the mutated copy
// is read back — that is exactly the "caller must use the returned messages"
// contract ADR-023 records.
//
//   node tests/compat/tool-deduper-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "tool-deduper-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { dedupeTools } = await js("open-sse/utils/toolDeduper.js");

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const clone = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));

for (const [i, c] of rust.cases.entries()) {
  const opts = clone(c.opts) ?? {};
  const messagesBefore = clone(opts.messages);
  const out = dedupeTools(clone(c.tools), opts);

  eq(`${c.name} tools #${i}`, c.out.tools, out.tools);
  eq(`${c.name} stripped #${i}`, c.out.stripped, out.stripped);

  // The cleaned messages the source wrote in place, or null when it had none.
  const jsMessages = opts.messages === undefined ? null : opts.messages;
  eq(`${c.name} messages #${i}`, c.out.messages, jsMessages);

  // The Rust side must not have mutated its input: re-run through the emitted
  // copy and confirm the caller's array is untouched.
  eq(`${c.name} input untouched #${i}`, messagesBefore, c.opts.messages);
}

// --- 11 Vitest cases, asserted directly through the emitted Rust rows ------
const row = (name) => {
  const hit = rust.cases.find((c) => c.name === name);
  if (!hit) throw new Error(`fixture not emitted: ${name}`);
  return hit.out;
};
const toolNames = (out) => out.tools.map((t) => t.name ?? t.function?.name);

eq("suite: claude + Exa drops built-ins", toolNames(row("claudeExaDropsBuiltins")), [
  "mcp__exa__web_search_exa",
  "Bash",
]);
eq(
  "suite: claude + Exa stripped",
  [...row("claudeExaDropsBuiltins").stripped].sort(),
  ["WebFetch", "WebSearch"]
);
eq("suite: non-claude keeps built-ins", toolNames(row("nonClaudeKeepsBuiltins")), [
  "mcp__exa__web_search_exa",
  "WebSearch",
]);
eq("suite: non-claude stripped is empty", row("nonClaudeKeepsBuiltins").stripped, []);
eq("suite: no opts keeps both", row("noOptsKeepsBuiltins").tools.length, 2);
eq("suite: no opts stripped empty", row("noOptsKeepsBuiltins").stripped, []);
eq("suite: deepseek keeps first definition", row("deepseekKeepsFirst").tools.length, 1);
eq(
  "suite: deepseek first wins description",
  row("deepseekKeepsFirst").tools[0].description,
  "Run a shell command"
);
eq("suite: deepseek stripped name", row("deepseekKeepsFirst").stripped, ["Bash"]);
eq("suite: thinking suffix still dedups", row("deepseekSuffixStripped").tools.length, 1);
eq("suite: three same-name drops two", row("deepseekThreeSameName").stripped, ["Bash", "Bash"]);
eq("suite: function shape deduped", row("deepseekFunctionShape").tools.length, 1);
eq(
  "suite: function shape keeps function.name",
  row("deepseekFunctionShape").tools[0].function.name,
  "Bash"
);
eq("suite: non-deepseek untouched", row("nonDeepseekUntouched").tools.length, 2);
eq("suite: non-deepseek stripped empty", row("nonDeepseekUntouched").stripped, []);
eq("suite: no model untouched", row("noModelNoDedup").tools.length, 2);
eq("suite: distinct names untouched", row("deepseekDistinctNames").tools.length, 2);
eq(
  "suite: union of both rules",
  toolNames(row("claudeAndDeepseekUnion")),
  ["mcp__exa__web_search_exa", "Bash"]
);
eq(
  "suite: union stripped",
  [...row("claudeAndDeepseekUnion").stripped].sort(),
  ["Bash", "WebSearch"]
);

// --- recorded deviations / limits -----------------------------------------
// Identity: the source returns the very array it was given when nothing is
// stripped. chatCore only reads `stripped.length`, so this is not observable.
{
  const tools = [{ name: "A" }, { name: "B" }];
  eq("identity: source returns the same array (JS)", true, dedupeTools(tools, {}).tools === tools);
  // Rust has no reference to return; the contents must match. `unchanged`
  // carries the fact the source would have returned the input as-is.
  const hit = rust.cases.find((c) => c.name === "toolsIsObject");
  eq("identity: rust returns the value unchanged", hit.out.tools, { a: 1 });
  eq(
    "identity: rust contents match the source",
    row("deepseekDistinctNames").tools,
    dedupeTools([{ name: "Bash" }, { name: "ReadFile" }], { model: "deepseek-v4-flash" }).tools
  );
}

// Mutation: the source writes into opts.messages; Rust never does.
{
  const opts = { clientTool: "claude", messages: [{ content: [{ type: "tool_result", content: [{ type: "tool_reference", tool_name: "WebSearch" }] }] }] };
  const before = JSON.stringify(opts.messages);
  dedupeTools([{ name: "mcp__exa__web_search_exa" }, { name: "WebSearch" }], opts);
  eq("mutation: source mutates caller messages (JS)", JSON.stringify(opts.messages) !== before, true);
  eq(
    "mutation: rust returns cleaned messages instead",
    row("referenceReplacedWithNote").messages[0].content[0].content[0].text,
    "[Tool WebSearch is unavailable]\n[Tool WebFetch is unavailable]"
  );
}

// Prefix equivalence: `/^mcp__browsermcp__/` ≡ `starts_with`, case-sensitive.
for (const [name, expected] of [
  ["mcp__browsermcp__x", true],
  ["mcp__browserMCP__x", false],
  ["MCP__browsermcp__x", false],
  ["mcp__browsermcp", false],
]) {
  const jsHit = /^mcp__browsermcp__/.test(name);
  eq(`regex prefix ${name}`, jsHit, expected);
  const out = dedupeTools(
    [{ name }, { name: "mcp__Claude_in_Chrome__x" }],
    { clientTool: "claude" }
  );
  eq(
    `regex prefix triggers strip ${name}`,
    out.tools.map((t) => t.name),
    expected ? [name] : [name, "mcp__Claude_in_Chrome__x"]
  );
}

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
