#!/usr/bin/env node
// Crosscheck for `utils-core`'s `browser_profile_cache` against
// `open-sse/services/browserProfileCache.js`.
//
//   node tests/compat/browser-profile-cache-crosscheck.mjs
//
// `pruneProfileCaches` is a filesystem effect, so each side prunes its **own**
// temp copy of the same tree and the resulting tree is compared. That is the
// only way to check "session state survives" rather than "the call returned".
import path from "node:path";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, writeFileSync, readdirSync, rmSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const bpc = await import(path.join(REPO, "open-sse/services/browserProfileCache.js"));

const FORMAT_BYTES = [
  0, 1, 512, 1023, 1024, 1025, 1536, 10 * 1024, 1024 * 1024, 1536 * 1024,
  1024 * 1024 * 1024, 5 * 1024 * 1024 * 1024, 11 * 1024 * 1024, 9 * 1024,
];

const TREES = [
  {},
  { "Default/Cache/blob": 2048 },
  {
    "Default/Cache/blob": 2048,
    "Default/GPUCache/g": 100,
    "Default/Local Storage/x": 4,
  },
  {
    "Default/Code Cache/a": 1000,
    "Default/Service Worker/CacheStorage/deep/f": 512,
    "Default/Service Worker/ScriptCache/s": 64,
    "Default/Cookies": 300,
    "Default/Preferences": 50,
    "Default/IndexedDB/db/x": 10,
  },
  { "GraphiteDawnCache/x": 200, "Default/DawnGraphiteCache/y": 300, "Default/ShaderCache/z": 400 },
  { "Default/GPUCache/g": 0 },
];

function buildTree(root, tree) {
  for (const [relative, size] of Object.entries(tree)) {
    const full = path.join(root, relative);
    if (size === null) {
      mkdirSync(full, { recursive: true });
    } else {
      mkdirSync(path.dirname(full), { recursive: true });
      writeFileSync(full, Buffer.alloc(size));
    }
  }
}

function listTree(root) {
  const out = [];
  const walk = (dir) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      out.push(path.relative(root, full).split(path.sep).join("/"));
      if (entry.isDirectory()) walk(full);
    }
  };
  walk(root);
  return out.sort();
}

const cases = [
  ...FORMAT_BYTES.map((bytes) => ({ kind: "format", bytes })),
  ...TREES.map((tree) => ({ kind: "prune", tree })),
];

const expected = cases.map((testCase) => {
  if (testCase.kind === "format") {
    return { result: bpc.formatBytes(testCase.bytes) };
  }
  const root = mkdtempSync(path.join(tmpdir(), "9r-js-pc-"));
  buildTree(root, testCase.tree);
  const pruned = bpc.pruneProfileCaches(root);
  const remaining = listTree(root);
  rmSync(root, { recursive: true, force: true });
  return { freedBytes: pruned.freedBytes, removed: pruned.removed, remaining };
});

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "utils-core", "--example", "emit_profile_cache"],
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
    console.log(`FAIL ${name}\n  js  : ${b.slice(0, 400)}\n  rust: ${a.slice(0, 400)}`);
  }
};

// `CACHE_DIRS` is module-private in the source, so its values are pinned by
// reading the file itself: every path the source lists must be the same list,
// in the same order, as the Rust constant.
const sourceText = (await import("node:fs")).readFileSync(
  path.join(REPO, "open-sse/services/browserProfileCache.js"),
  "utf8"
);
const sourceDirs = [...sourceText.matchAll(/^\s{2}"([^"]+)",$/gm)].map((m) => m[1]);
eq("CACHE_DIRS", rust.cacheDirs, sourceDirs);

cases.forEach((testCase, index) => {
  const label =
    testCase.kind === "format"
      ? `formatBytes ${testCase.bytes}`
      : `prune ${JSON.stringify(testCase.tree).slice(0, 90)}`;
  eq(label, rust.results[index], expected[index]);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
