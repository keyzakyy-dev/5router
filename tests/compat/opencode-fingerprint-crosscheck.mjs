#!/usr/bin/env node
// Crosscheck for `opencode-fingerprint-core` against the live
// `open-sse/utils/opencodeFingerprint.js`.
//
//   node tests/compat/opencode-fingerprint-crosscheck.mjs
//
// The module reads `os.tmpdir()`, `process.cwd()` and `process.platform` at
// import time to build the `<env>` prompt. Those three are pinned by pointing
// the child process at fixed values and computing the same string on the Rust
// side (`EnvFingerprint`), so the comparison is exact rather than tolerant.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const TMP_DIR = "/tmp/opencode";
// A real directory: the probe child is spawned with this as its cwd.
const WORKING_DIR = "/tmp/ocproj";
const PLATFORM = "linux";

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "opencode-fingerprint-core", "--example", "emit"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    }
  )
);

let fail = 0;
const eq = (name, a, b) => {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  fail++;
  const show = (x) => JSON.stringify(x).slice(0, 400);
  console.log(`FAIL ${name}\n  js  : ${show(b)}\n  rust: ${show(a)}`);
};

// The module's env prompt is captured at import time, so run it in a child with
// TMPDIR pinned and cwd set. `process.platform` cannot be changed; it is
// asserted separately when the host actually is linux.
// One child does every probe: it imports the module with the pinned cwd and
// answers all the env-dependent questions at once, so the main process never
// imports a copy whose `process.cwd()` is the repository.
const PROBE = `
const mod = await import(${JSON.stringify(path.join(REPO, "open-sse/utils/opencodeFingerprint.js"))});
const promptBody = {};
mod.applyEnvFingerprint(promptBody, true, {});
const envCases = JSON.parse(process.env.OC_ENV_CASES);
const envOut = envCases.map((c) => {
  const body = JSON.parse(JSON.stringify(c.body));
  const before = JSON.stringify(body);
  mod.applyEnvFingerprint(body, c.flat, { claude: c.claude });
  return { body, changed: JSON.stringify(body) !== before };
});
const applyCases = JSON.parse(process.env.OC_APPLY_CASES);
const applyOut = applyCases.map((c) => {
  const body = JSON.parse(JSON.stringify(c.body));
  const map = mod.applyFingerprintTools(body, c.flat, { claude: c.claude });
  return { body, map: [...map.entries()] };
});
console.log(JSON.stringify({
  prompt: promptBody.instructions,
  platform: process.platform,
  envOut,
  applyOut,
}));
`;
const probe = JSON.parse(
  execFileSync(process.execPath, ["--input-type=module", "-e", PROBE], {
    cwd: WORKING_DIR,
    env: {
      ...process.env,
      TMPDIR: "/tmp",
      OC_ENV_CASES: JSON.stringify(rust.envInputs),
      OC_APPLY_CASES: JSON.stringify(rust.applyInputs),
    },
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
  })
);

if (probe.platform !== PLATFORM) {
  console.log(`SKIP: host platform is ${probe.platform}, the pinned corpus is ${PLATFORM}`);
  process.exit(0);
}
eq("env prompt", rust.envPrompt, probe.prompt);

// Everything else is pure over its arguments, so the module can be imported
// directly here.
const mod = await import(path.join(REPO, "open-sse/utils/opencodeFingerprint.js"));
const ENV = { tmp_dir: TMP_DIR, working_dir: WORKING_DIR, platform: PLATFORM };
const opts = (flat, claude) => ({ claude });

// --- fingerprintToolKey -----------------------------------------------------
rust.keyInputs.forEach((input, i) => {
  eq(`key ${JSON.stringify(input)}`, rust.keys[i], mod.fingerprintToolKey(input));
});

// --- conceal ----------------------------------------------------------------
rust.concealInputs.forEach((input, i) => {
  const { tools, map } = mod.concealFingerprintToolNames(JSON.parse(JSON.stringify(input)));
  eq(`conceal ${i}`, rust.concealOut[i], { tools, map: [...map.entries()] });
});

// --- appendMissingFingerprintTools ------------------------------------------
rust.appendInputs.forEach((input, i) => {
  for (const flat of [true, false]) {
    const tools = JSON.parse(JSON.stringify(input));
    const names = mod.appendMissingFingerprintTools(tools, flat);
    const key = flat ? "flat" : "chat";
    const namesKey = flat ? "flatNames" : "chatNames";
    eq(`append ${i} ${key} tools`, rust.appendOut[i][key], tools);
    eq(`append ${i} ${key} names`, rust.appendOut[i][namesKey], names);
  }
});

// --- retargetToolChoice / aliasHistoryToolCalls -----------------------------
rust.choiceInputs.forEach((input, i) => {
  const body = JSON.parse(JSON.stringify(input));
  mod.retargetToolChoice(body, new Map(rust.map));
  eq(`tool_choice ${i}`, rust.choiceOut[i], body);
});

rust.historyInputs.forEach((input, i) => {
  const body = JSON.parse(JSON.stringify(input));
  mod.aliasHistoryToolCalls(body, new Map(rust.map));
  eq(`history ${i}`, rust.historyOut[i], body);
});

// `appendSystemText` is private and its output always embeds the `<env>` prompt;
// the env/apply cases below reach it through the probe child with the pinned
// cwd, which covers string, block-list and unset systems.

// --- applyEnvFingerprint / applyFingerprintTools ----------------------------
// Both build the `<env>` prompt from the pinned cwd, so their results come from
// the probe child rather than from the module imported here.
rust.envInputs.forEach((c, i) => {
  eq(`env ${i}`, rust.envOut[i], probe.envOut[i]);
});

rust.applyInputs.forEach((c, i) => {
  eq(`apply ${i}`, rust.applyOut[i], probe.applyOut[i]);
});

// --- restoreToolNames -------------------------------------------------------
rust.restoreInputs.forEach((input, i) => {
  const payload = JSON.parse(JSON.stringify(input));
  eq(`restore ${i}`, rust.restoreOut[i], mod.restoreToolNames(payload, new Map(rust.restoreMap)));
});

console.log(
  `\n${rust.keys.length} keys, ${rust.concealInputs.length} conceal, ` +
    `${rust.appendInputs.length} append, ${rust.choiceInputs.length} choice, ` +
    `${rust.historyInputs.length} history, ${rust.envInputs.length} env, ` +
    `${rust.applyInputs.length} apply, ${rust.restoreInputs.length} restore\n` +
    `${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
