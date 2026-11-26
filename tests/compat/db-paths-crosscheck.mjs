#!/usr/bin/env node
// Crosscheck for `src/lib/{dataDir,db/paths}.js` against `db-core`'s
// `data_dir` / `paths` modules.
//
//   node tests/compat/db-paths-crosscheck.mjs
//
// Two things force the shape here:
//
// * `dataDir.js` resolves at import time and calls `mkdirSync`, so every case
//   needs a fresh process for the JS side (and the choice of directory must not
//   depend on whether an arbitrary path happens to be writable).
// * `db/paths.js` imports `@/lib/dataDir.js`; the alias is a bundler setting,
//   so an inline resolve hook maps it (same trick as key-access-crosscheck).
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const ALIAS_HOOKS = `
import { register } from "node:module";
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    return nextResolve(${JSON.stringify(pathToFileURL(path.join(REPO, "src")).href)} + "/" + specifier.slice(2), context);
  }
  return nextResolve(specifier, context);
}
`;

// The hook is registered in the child process that imports the module.
const RUN_JS = `
import { register } from "node:module";
import path from "node:path";
register(${JSON.stringify(`data:text/javascript,${encodeURIComponent(ALIAS_HOOKS)}`)});
const target = process.env.DD_TARGET;
const m = await import(path.join(${JSON.stringify(REPO)}, target));
console.log(JSON.stringify(target.endsWith("paths.js")
  ? { DB_DIR: m.DB_DIR, DATA_FILE: m.DATA_FILE, BACKUPS_DIR: m.BACKUPS_DIR, LEGACY_FILES: m.LEGACY_FILES }
  : { DATA_DIR: m.DATA_DIR }));
`;

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const emit = (env) =>
  JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      env: { ...process.env, ...env },
      stdio: ["ignore", "pipe", "ignore"],
    })
  );
const runJs = (env) =>
  JSON.parse(
    execFileSync(process.execPath, ["--input-type=module", "-e", RUN_JS], {
      env: { ...process.env, ...env },
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    })
  );

// --- dataDir ---------------------------------------------------------------
// A temp directory is created here and removed afterwards, so the writable
// case exercises the real `mkdirSync` branch instead of an assumption.
const scratch = mkdtempSync(path.join(tmpdir(), "9r-dd-"));
const fakeHome = path.join(scratch, "home");
try {
  for (const [name, dataDir, writable] of [
    ["unset", "", true],
    ["empty", "", false],
    ["configured", path.join(scratch, "cfg"), true],
    ["configured nested", path.join(scratch, "a", "b"), true],
  ]) {
    // `HOME` goes only to the JS child: cargo/rustup resolve the toolchain
    // through it, and pointing HOME at a fresh temp dir makes rustup try to
    // re-download the pinned toolchain. The Rust side takes the home as an
    // argument (`DD_HOME`), exactly as ADR-008 rule 5 intends.
    const jsOut = runJs({
      DD_TARGET: "src/lib/dataDir.js",
      DD_PLATFORM: process.platform,
      HOME: fakeHome,
      ...(dataDir ? { DATA_DIR: dataDir } : { DATA_DIR: "" }),
    });
    const rustOut = emit({
      DD_HOME: fakeHome,
      DD_PLATFORM: process.platform,
      DD_DATA_DIR: dataDir,
      DD_WRITABLE: writable ? "1" : "0",
    }).dataDir;
    eq(`dataDir ${name}`, rustOut.path, jsOut.DATA_DIR);
    eq(`dataDir ${name} warning`, rustOut.warning, null);
  }
} finally {
  rmSync(scratch, { recursive: true, force: true });
}

// Non-writable and Windows cases cannot be produced by running the live module
// here (rootless Linux, no Windows). They are compared against the branch the
// JS source documents, recorded in ADR-045.
{
  const rustOut = emit({
    DD_HOME: "/tmp/dd-home",
    DD_PLATFORM: "linux",
    DD_DATA_DIR: "/tmp/dd-cfg",
    DD_WRITABLE: "0",
  }).dataDir;
  eq("dataDir unwritable falls back", rustOut.path, "/tmp/dd-home/.9router");
  eq("dataDir unwritable warning", rustOut.warning, "not-writable");
}
{
  const rustOut = emit({
    DD_HOME: "C:/h",
    DD_APPDATA: "C:/h/AppData/Roaming",
    DD_PLATFORM: "win32",
    DD_DATA_DIR: "/var/lib/9r",
  }).dataDir;
  eq("dataDir windows unix path", rustOut.path, "C:/h/AppData/Roaming/9router");
  eq("dataDir windows warning", rustOut.warning, "unix-on-windows");
}
{
  const rustOut = emit({
    DD_HOME: "C:/h",
    DD_APPDATA: "",
    DD_PLATFORM: "win32",
    DD_DATA_DIR: "D:/data",
  }).dataDir;
  eq("dataDir windows native path", rustOut.path, "D:/data");
}

// --- paths -----------------------------------------------------------------
{
  const dataDir = path.join(path.dirname(REPO), "dummy") + "/.9router";
  const env = {
    DD_TARGET: "src/lib/db/paths.js",
    DD_PATH_CASE: dataDir,
    DATA_DIR: dataDir,
  };
  const jsOut = runJs(env);
  const rustOut = emit(env).paths;
  eq("paths dbDir", rustOut.dbDir, jsOut.DB_DIR);
  eq("paths dataFile", rustOut.dataFile, jsOut.DATA_FILE);
  eq("paths backupsDir", rustOut.backupsDir, jsOut.BACKUPS_DIR);
  eq("paths legacy main", rustOut.legacyMain, jsOut.LEGACY_FILES.main);
  eq("paths legacy usage", rustOut.legacyUsage, jsOut.LEGACY_FILES.usage);
  eq("paths legacy disabled", rustOut.legacyDisabled, jsOut.LEGACY_FILES.disabled);
  eq("paths legacy details", rustOut.legacyDetails, jsOut.LEGACY_FILES.details);
  // `ensureDirs()` order is asserted in Rust (`dirs_to_ensure`); the JS side has
  // no observable output without touching disk.
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
