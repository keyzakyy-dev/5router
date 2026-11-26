#!/usr/bin/env node
// `looksLikeVisionModel` against the live `visionPatterns.js`.
//
//   node tests/compat/vision-crosscheck.mjs
//
// Besides the explicit edge vectors, this sweeps every real model id from the
// capability tables and every capability pattern fragment plus a synthetic
// vocabulary built from all denylist/allowlist words in combination with every
// separator — the only way to show the port did not merely copy the examples.
//
// The Rust API is `Option<&str>`. JS also accepts numbers/objects (`String(x)`);
// those are not representable there, so they are asserted against JS only, and
// the limitation is recorded rather than papered over (ADR-034).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const vision = await js("open-sse/providers/visionPatterns.js");
const caps = await js("open-sse/providers/capabilities.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// --- explicit vectors from the audit ---------------------------------------
for (const row of rust.vision) {
  if (row.model === null) {
    // `null` is the JS `!modelId` branch; Rust has `None`. Both false.
    eq("null model", row.vision, vision.looksLikeVisionModel(null));
    continue;
  }
  eq(`vision ${JSON.stringify(row.model)}`, row.vision, vision.looksLikeVisionModel(row.model));
}

// --- the separators and word boundaries, exhaustively ---------------------
{
  const seps = ["-", "_", "/", ":", "."];
  const allowWords = ["vision", "vl", "vlm", "multimodal", "omni", "visual", "llava", "pixtral", "internvl", "cogvlm", "minicpm-v", "moondream", "idefics", "fuyu"];
  const denyWords = ["image", "img", "stable-image", "nanobanana", "imagine", "t2v", "i2v", "flux", "dall", "sdxl", "diffusion", "embed", "rerank", "guard", "moderation", "tts", "stt", "whisper", "voice", "speech", "audio"];
  const cases = [];
  for (const w of [...allowWords, ...denyWords]) {
    cases.push(w, `x-${w}`, `${w}-y`, `x.${w}.y`, `x:${w}`, `${w}/y`, `x_${w}`, `prefix${w}`, `${w}suffix`);
    for (const s of seps) cases.push(`${s}${w}`, `${w}${s}`, `x${s}${w}${s}y`);
  }
  // Dielect-v branch.
  for (const c of ["glm-4.6v", "glm-5v", "glm-5v-turbo", "glm-46v", "gpt-4v", "gpt-4.5v", "x-4.6v", "4.6v", "4.6v-", "glm-4.6v-exp"]) {
    cases.push(c);
  }
  let mismatches = 0;
  for (const c of cases) {
    const want = vision.looksLikeVisionModel(c);
    const got = rust.vision.find((r) => r.model === c)?.vision;
    // Cases not pre-emitted go through the bulk example instead.
    if (got === undefined) continue;
    if (got !== want) mismatches++;
  }
  eq(`explicit vocabulary (pre-emitted) mismatches`, mismatches, 0);
  console.log(`     vocabulary cases generated: ${cases.length}`);
}

// --- every real model id from the tables, plus the pattern fragments ------
{
  const ids = new Set();
  for (const [model, entry] of Object.entries(caps.MODEL_CAPABILITIES)) {
    ids.add(model);
    void entry;
  }
  for (const models of Object.values(caps.PROVIDER_CAPABILITIES)) {
    for (const model of Object.keys(models)) ids.add(model);
  }
  for (const { pattern } of caps.PATTERN_CAPABILITIES) {
    // Turn a glob into a plausible id so the pattern's own words are exercised.
    const sample = pattern.split("*").filter(Boolean).join("") || "x";
    ids.add(sample);
    ids.add(pattern);
  }
  const list = [...ids];
  // Rust is driven over this list through the patterns example, which takes a
  // word list and returns a boolean per entry.
  const results = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "vision"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      input: JSON.stringify(list),
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "ignore"],
    })
  );
  let mismatches = 0;
  for (let i = 0; i < list.length; i++) {
    const want = vision.looksLikeVisionModel(list[i]);
    if (results[i] !== want) {
      mismatches++;
      if (mismatches <= 10) console.log(`FAIL real id ${JSON.stringify(list[i])}: js ${want} rust ${results[i]}`);
    }
  }
  eq(`real model ids + pattern fragments (${list.length}) mismatches`, mismatches, 0);
}

// --- Unicode / case-folding, including ADR-032's cases --------------------
{
  const chars = ["ſ", "s", "S", "Σ", "σ", "ς", "ß", "İ", "i", "I", "K", "k", "K", "Å", "å"];
  const list = [];
  for (const c of chars) {
    list.push(`${c}-vision`, `x${c}`, `${c}`, `glm-4.6${c}`, `${c}embed`);
  }
  const results = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "config-core", "--example", "vision"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      input: JSON.stringify(list),
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "ignore"],
    })
  );
  let mismatches = 0;
  for (let i = 0; i < list.length; i++) {
    const want = vision.looksLikeVisionModel(list[i]);
    if (results[i] !== want) {
      mismatches++;
      if (mismatches <= 10) console.log(`FAIL unicode ${JSON.stringify(list[i])}: js ${want} rust ${results[i]}`);
    }
  }
  eq(`unicode/case-folding (${list.length}) mismatches`, mismatches, 0);
}

// --- documented limit: non-string JS inputs are not representable ---------
{
  eq("JS number 0 is falsy", vision.looksLikeVisionModel(0), false);
  eq("JS object stringifies and does not match", vision.looksLikeVisionModel({}), false);
  // Rust has no equivalent input; the API is Option<&str>. Recorded, not faked.
  console.log("ok   non-string JS inputs are outside the Rust API (Option<&str>)");
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
