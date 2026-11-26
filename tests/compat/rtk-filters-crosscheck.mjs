#!/usr/bin/env node
// Crosscheck for `rtk-filters-core` against the live `open-sse/rtk/filters/*`.
//
//   node tests/compat/rtk-filters-crosscheck.mjs
//
// The corpus is emitted by the Rust example and read back here, so both sides
// run the *same* inputs and there is one source of truth for the list.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const DIR = path.join(REPO, "open-sse/rtk/filters");

const load = (name) => import(path.join(DIR, `${name}.js`));
const filters = {
  smartTruncate: (await load("smartTruncate")).smartTruncate,
  tree: (await load("tree")).tree,
  dedupLog: (await load("dedupLog")).dedupLog,
  readNumbered: (await load("readNumbered")).readNumbered,
  gitDiff: (await load("gitDiff")).gitDiff,
  gitStatus: (await load("gitStatus")).gitStatus,
  find: (await load("find")).find,
  grep: (await load("grep")).grep,
  searchList: (await load("searchList")).searchList,
  buildOutput: (await load("buildOutput")).buildOutput,
  ls: (await load("ls")).ls,
  gitLog: (await load("gitLog")).gitLog,
};

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "rtk-filters-core", "--example", "emit"],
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
  const show = (x) => (typeof x === "string" ? JSON.stringify(x.slice(0, 300)) : JSON.stringify(x));
  console.log(`FAIL ${name}\n  js  : ${show(b)}\n  rust: ${show(a)}`);
};

const inputs = rust.inputs;
const check = (key, fn) => {
  const results = rust[key];
  if (results.length !== inputs.length) {
    fail++;
    console.log(`FAIL ${key}: length ${results.length} != ${inputs.length}`);
    return;
  }
  inputs.forEach((input, i) => eq(`${key} #${i}`, results[i], fn(input)));
};

check("smartTruncate", filters.smartTruncate);
check("tree", filters.tree);
check("dedupLog", filters.dedupLog);
check("readNumbered", filters.readNumbered);
check("gitDiff", (i) => filters.gitDiff(i, 500));
check("gitDiffSmall", (i) => filters.gitDiff(i, 5));
check("gitStatus", filters.gitStatus);
check("find", filters.find);
check("grep", filters.grep);
check("searchList", filters.searchList);
check("buildOutput", filters.buildOutput);
check("ls", filters.ls);
check("gitLog", (i) => filters.gitLog(i, 200));
check("gitLogSmall", (i) => filters.gitLog(i, 3));

// --- autodetect + safeApply -------------------------------------------------
// Detection returns the filter function, whose `filterName` is the identity
// both sides compare; `safeApply` is the "detect then run" pair.
const { autoDetectFilter } = await import(path.join(REPO, "open-sse/rtk/autodetect.js"));
const { safeApply } = await import(path.join(REPO, "open-sse/rtk/applyFilter.js"));

check("detected", (input) => autoDetectFilter(input)?.filterName ?? null);
check("applied", (input) => {
  const fn = autoDetectFilter(input);
  return fn ? safeApply(fn, input) : input;
});

// --- rtk/index.js: compressMessages + formatRtkLog --------------------------
{
  const { compressMessages, formatRtkLog } = await import(path.join(REPO, "open-sse/rtk/index.js"));
  rust.compress.cases.forEach((raw, i) => {
    // The JS mutates in place and returns stats or null.
    const body = JSON.parse(JSON.stringify(raw));
    const stats = compressMessages(body, true);
    const want = stats === null ? null : { stats, log: formatRtkLog(stats), body };
    eq(`compress ${i}`, rust.compress.results[i], want);
  });
  eq("compress disabled", compressMessages(JSON.parse(JSON.stringify(rust.compress.cases[0])), false), null);
}

console.log(
  `\n${inputs.length} inputs × ${Object.keys(rust).length - 1} variants\n${
    fail === 0 ? "PASS" : "FAIL"
  }: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
