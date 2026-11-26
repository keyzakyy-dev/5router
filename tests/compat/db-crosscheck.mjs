#!/usr/bin/env node
// db-core crosscheck: `parseJson`, `stringifyJson`, `stripNullBytes` against the
// live `src/lib/db/helpers/{jsonCol,nullBytes}.js`.
//
//   node tests/compat/db-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const { parseJson, stringifyJson } = await js("src/lib/db/helpers/jsonCol.js");
const { stripNullBytes } = await js("src/lib/db/helpers/nullBytes.js");

let fail = 0;
const eq = (name, a, b) => {
  // `undefined` and a missing key must not be conflated with `null`.
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

// Compare an `Option<Value>` from Rust ({some} | {none}) against a JS value.
const sameResult = (rustResult, jsValue) =>
  rustResult.none === true ? jsValue === null : JSON.stringify(rustResult.some) === JSON.stringify(jsValue);

// --- parseJson --------------------------------------------------------------
// The input text for each case; `null` here means "the Rust side passed None",
// which stands for BOTH JS `null` and `undefined` — ADR-013 measured them equal.
const PARSE_INPUTS = {
  nullNoFallback: [null, undefined],
  nullWithObjectFallback: [null, {}],
  nullWithArrayFallback: [null, []],
  nullWithStringFallback: [null, "FB"],
  emptyNoFallback: ["", undefined],
  emptyWithFallback: ["", "FB"],
  badJsonWithFallback: ["{nope", "FB"],
  validObject: ['{"a":1}', "FB"],
  validNull: ["null", "FB"],
  validZero: ["0", "FB"],
  validArray: ["[1,2]", []],
  validString: ['"x"', "FB"],
  validFalse: ["false", "FB"],
  orderPreserved: ['{"z":1,"a":2}', undefined],
  whitespace: ['  {"a": 1}  ', undefined],
  trailingGarbage: ['{"a":1} x', "FB"],
};
for (const row of rust.parseJson) {
  const [text, fallback] = PARSE_INPUTS[row.name];
  const jsOut = fallback === undefined ? parseJson(text) : parseJson(text, fallback);
  eq(`parseJson ${row.name}`, sameResult(row.result, jsOut), true);
}

// The equivalence ADR-013 relies on: null and undefined give the same answer.
for (const [textArg, fbArg] of [[null, undefined], [undefined, undefined], [null, {}], [undefined, {}]]) {
  const a = fbArg === undefined ? parseJson(textArg) : parseJson(textArg, fbArg);
  const b = fbArg === undefined ? parseJson(null, undefined) : parseJson(null, fbArg);
  eq(
    `null/undefined equivalence (text=${String(textArg)}, fb=${JSON.stringify(fbArg)})`,
    JSON.stringify(a),
    JSON.stringify(b)
  );
}

// The Rust API surface never sees a non-string; prove the JS branch exists only
// for callers Rust does not have.
eq("parseJson non-string passthrough (JS-only branch)", parseJson(42), 42);

// --- parseJsonOr ------------------------------------------------------------
const OR_INPUTS = {
  dataNull: [null, {}],
  dataValid: ['{"x":1}', {}],
  modelsNull: [null, []],
  modelsBad: ["[1,", []],
};
for (const row of rust.parseJsonOr) {
  const [text, fb] = OR_INPUTS[row.name];
  eq(`parseJsonOr ${row.name}`, row.result, parseJson(text, fb));
}

// --- stringifyJson ----------------------------------------------------------
const STRINGIFY_INPUTS = {
  missing: undefined,
  null: null,
  zero: 0,
  false: false,
  object: { a: 1 },
  string: "x",
  keyOrder: { z: 1, a: 2, m: 3 },
  nestedNul: { k: "a\u0000b" },
  array: [1, "two", null],
};
for (const row of rust.stringifyJson) {
  const jsOut = stringifyJson(STRINGIFY_INPUTS[row.name]);
  eq(`stringifyJson ${row.name}`, row.text, jsOut);
}
// undefined and null both serialise to the literal "null".
eq("stringifyJson undefined -> \"null\"", stringifyJson(undefined), "null");
eq("stringifyJson null -> \"null\"", stringifyJson(null), "null");

// --- stripNullBytes ---------------------------------------------------------
const NUL_INPUTS = {
  clean: "abc",
  oneNul: "a\u0000b",
  trailingNuls: "a\u0000b\u0000",
  leadingNul: "\u0000x",
  onlyNuls: "\u0000\u0000",
  empty: "",
  unicode: "héllo\u0000😀",
};
for (const row of rust.stripNullBytes) {
  const input = NUL_INPUTS[row.name];
  eq(`stripNullBytes ${row.name}`, row.output, stripNullBytes(input));
  // "changed" mirrors the source's reference check: a no-NUL string is returned as-is.
  eq(`stripNullBytes ${row.name} changed`, row.changed, stripNullBytes(input) !== input);
}

// --- non-recursion ----------------------------------------------------------
{
  const nested = ["a\u0000"];
  const repoSerialised = stringifyJson(nested);
  eq("non-recursive serialised text", rust.nonRecursive.serialised, repoSerialised);
  // JSON escapes the NUL, so there is no literal NUL for stripNullBytes to see —
  // the same reason the JS never cleans inside JSON columns.
  eq("non-recursive has no literal NUL", rust.nonRecursive.containsLiteralNul, repoSerialised.includes("\u0000"));
  eq("non-recursive JS strip on serialised", rust.nonRecursive.stripOnSerialised, stripNullBytes(repoSerialised));
  // And stripNullBytes on an *array* is a no-op in both languages.
  eq("non-recursive array untouched (JS)", stripNullBytes(nested), nested);
}

// --- dataDir ----------------------------------------------------------------
// `DATA_DIR` is resolved once at import time and the module writes to the disk,
// so every case runs in its own process with its own env — for both sides.
async function dataDirCase({ dataDir, home, platform, writable = true, appdata = "" }) {
  const env = {
    ...process.env,
    HOME: home,
    DD_HOME: home,
    DD_PLATFORM: platform,
    DD_APPDATA: appdata,
    DD_DATA_DIR: dataDir ?? "",
    DD_WRITABLE: writable ? "1" : "0",
    ...(dataDir != null ? { DATA_DIR: dataDir } : { DATA_DIR: "" }),
  };
  const jsDir = execFileSync(
    process.execPath,
    [
      "-e",
      `process.env.PLATFORM_OVERRIDE=${platform};import(${JSON.stringify(
        path.join(REPO, "src/lib/dataDir.js")
      )}).then((m) => console.log(JSON.stringify(m.DATA_DIR)))`,
    ],
    { env, encoding: "utf8" }
  ).trim();
  const rustDir = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      env,
      stdio: ["ignore", "pipe", "ignore"],
    })
  ).dataDir;
  return { jsDir: JSON.parse(jsDir), rustDir };
}

// The live module validates writability by calling mkdirSync, which cannot be
// faked from outside — so the non-writable and Windows cases are compared
// against the documented branch, not a re-run of the module.
const dataDirCases = [
  { name: "unset", dataDir: null, home: "/tmp/dd-home" },
  { name: "configured writable", dataDir: "/tmp/dd-cfg", home: "/tmp/dd-home" },
];
for (const c of dataDirCases) {
  const { jsDir, rustDir } = await dataDirCase(c);
  eq(`dataDir ${c.name}`, rustDir.path, jsDir);
}

{
  const env = {
    ...process.env,
    HOME: "/tmp/dd-home",
    DD_HOME: "/tmp/dd-home",
    DD_DATA_DIR: "/tmp/dd-cfg",
    DD_WRITABLE: "0",
  };
  const rustDir = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      env: { ...env, DD_PLATFORM: process.platform },
      stdio: ["ignore", "pipe", "ignore"],
    })
  ).dataDir;
  eq("dataDir not writable warning", rustDir.warning, "not-writable");
  eq("dataDir not writable falls back", rustDir.path, "/tmp/dd-home/.9router");
}

for (const [name, configured, expected] of [
  ["unix path on windows", "/var/lib/9r", "C:/h/AppData/Roaming/9router"],
  ["windows path kept", "D:/data", "D:/data"],
]) {
  const env = {
    ...process.env,
    DD_HOME: "C:/h",
    DD_APPDATA: "",
    DD_PLATFORM: "win32",
    DD_DATA_DIR: configured,
  };
  const rustDir = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      env,
      stdio: ["ignore", "pipe", "ignore"],
    })
  ).dataDir;
  eq(`dataDir ${name}`, rustDir.path, expected);
}
{
  const env = {
    ...process.env,
    DD_HOME: "C:/h",
    DD_APPDATA: "C:/h/AppData/Roaming",
    DD_PLATFORM: "win32",
    DD_DATA_DIR: "/var/lib/9r",
  };
  const rustDir = JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "db-core", "--example", "emit"], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      env,
      stdio: ["ignore", "pipe", "ignore"],
    })
  ).dataDir;
  eq("dataDir APPDATA fallback", rustDir.path, "C:/h/AppData/Roaming/9router");
  eq("dataDir unix-on-windows warning", rustDir.warning, "unix-on-windows");
}

// `src/lib/db/paths.js` imports the `@/` alias and is covered by
// `tests/compat/db-paths-crosscheck.mjs`, which registers the alias hook.

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
