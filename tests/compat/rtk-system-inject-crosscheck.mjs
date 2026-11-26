#!/usr/bin/env node
// Crosscheck for `rtk-system-inject-core` against the live
// `open-sse/rtk/{systemInject,caveman,ponytail,customPrompt}.js`.
//
//   node tests/compat/rtk-system-inject-crosscheck.mjs
//
// The Rust example emits the case list *and* its results, so both sides run the
// same inputs. Whole mutated bodies are compared — a single missed write shows.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const { injectSystemPrompt } = await import(path.join(REPO, "open-sse/rtk/systemInject.js"));
const { injectCaveman } = await import(path.join(REPO, "open-sse/rtk/caveman.js"));
const { injectPonytail } = await import(path.join(REPO, "open-sse/rtk/ponytail.js"));
const { injectCustomPrompt } = await import(path.join(REPO, "open-sse/rtk/customPrompt.js"));
const {
  stripSystemPromptSegments,
  applyReaAllow,
  SAFETY_RULE_SIGNATURES,
} = await import(path.join(REPO, "open-sse/translator/concerns/systemPrompt.js"));

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "rtk-system-inject-core", "--example", "emit"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 32 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    }
  )
);

let fail = 0;
const eq = (name, a, b) => {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  fail++;
  console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
};

rust.cases.forEach((c, i) => {
  // Deep-clone through JSON so the JS side mutates its own copy, like Rust does.
  const body = JSON.parse(JSON.stringify(c.body));
  injectSystemPrompt(body, c.format, c.prompt);
  eq(`case ${i} (${c.format}) ${JSON.stringify(c.body)}`, rust.applied[i], body);
});

// Wrappers, on the same bodies the Rust example uses.
{
  const body = { instructions: "base" };
  injectCaveman(body, "openai-responses", "full");
  eq("caveman full", rust.caveman, body);
}
{
  const body = { instructions: "base" };
  injectPonytail(body, "openai-responses", "ultra");
  eq("ponytail ultra", rust.ponytail, body);
}
{
  const body = { instructions: "base" };
  injectCaveman(body, "openai-responses", "nope");
  injectCaveman(body, "openai-responses", undefined);
  eq("unknown/absent level is a no-op", rust.unknownLevel, body);
}
{
  const body = { instructions: "base" };
  const injected = injectCustomPrompt(body, "openai-responses", "  hi  ");
  eq("custom prompt body", rust.custom, body);
  eq("custom prompt return", rust.customTrue, !!injected);
}
{
  const body = { instructions: "base" };
  const injected = injectCustomPrompt(body, "openai-responses", "   ");
  eq("blank custom prompt body", rust.customBlank, body);
  eq("blank custom prompt return", rust.customFalse, !!injected);
}

// --- REA allow --------------------------------------------------------------
rust.reaCases.forEach((c, i) => {
  const body = JSON.parse(JSON.stringify(c.body));
  // The source defaults `signatures` when the field is falsy, so an empty
  // array must be omitted rather than passed through.
  const options = { replacement: c.replacement };
  if (c.signatures.length) options.signatures = c.signatures;
  const changed = stripSystemPromptSegments(body, c.format, options);
  eq(`rea ${i} (${c.format}) ${JSON.stringify(c.body)}`, rust.reaResults[i], { body, changed });
});

rust.reaApplied.forEach((r, i) => {
  const body = JSON.parse(JSON.stringify(r.pre));
  const format = body && body.system !== undefined ? "claude" : "openai-responses";
  const processed = applyReaAllow(body, format);
  eq(`rea apply ${i}`, { body: r.body, r: r.r }, { body, r: processed });
});

// The signature list itself is data that must not drift.
eq(
  "rea signatures",
  SAFETY_RULE_SIGNATURES,
  rust.reaCases[0].signatures
);

console.log(
  `\n${rust.cases.length} bodies + ${rust.reaCases.length} REA + 5 wrapper checks\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
