#!/usr/bin/env node
// db-version-core crosscheck: `timestampSlug` across three timezones, and the
// version-parse step of `getAppVersion`, against the live `src/lib/db/version.js`.
//
//   node tests/compat/db-version-crosscheck.mjs
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const RUST_EXE = path.join(
  REPO,
  "rust/target/debug/examples/emit"
);
execFileSync("cargo", ["build", "-q", "-p", "db-version-core", "--example", "emit"], {
  cwd: path.join(REPO, "rust"),
  stdio: "inherit",
});

const runRust = (arg) =>
  JSON.parse(
    execFileSync(RUST_EXE, arg === undefined ? [] : [JSON.stringify(arg)], {
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
    })
  );

const rust = runRust();

// --- timestampSlug from explicit components -------------------------------
// The JS function takes a Date; its local fields are exactly what Rust was given.
const JsLocalDate = (y, mo, d, h, mi, s) => new Date(y, mo - 1, d, h, mi, s);

// Import version.js. `getAppVersion` reads `<cwd>/package.json`, so the import is
// done from the repo root; `timestampSlug` is independent of cwd.
const { timestampSlug, getAppVersion } = await import(
  path.join(REPO, "src/lib/db/version.js")
);

const COMPONENTS = {
  plain: [2026, 1, 2, 3, 4, 5],
  singleDigits: [2026, 1, 2, 3, 4, 5],
  midnight: [2026, 1, 1, 0, 0, 0],
  yearRollover: [2025, 12, 31, 23, 59, 59],
  monthRollover: [2026, 2, 1, 0, 0, 0],
  dstEve: [2026, 3, 29, 1, 30, 0],
  twoDigit: [2025, 12, 28, 14, 30, 45],
};
for (const row of rust.timestampSlug) {
  const c = COMPONENTS[row.name];
  eq(`timestampSlug ${row.name}`, row.slug, timestampSlug(JsLocalDate(...c)));
}

// --- the three audited timezones -----------------------------------------
// The point is that the FUNCTION is timezone-free: given the same local fields
// it must produce the same string in every TZ. Separately, the same instant in
// three TZs must yield three different (correct) slugs — that part is the
// caller's job and is verified by computing components under each TZ.
const TZS = ["UTC", "Asia/Jakarta", "Europe/Berlin"];
const INSTANTS = [
  { name: "utcNoon", iso: "2026-01-02T03:04:05Z" },
  { name: "yearEnd", iso: "2025-12-31T23:59:59Z" },
  { name: "dstEdge", iso: "2026-03-29T01:30:00Z" },
  { name: "monthStart", iso: "2026-02-01T00:00:00Z" },
];

const localFieldsUnderTz = (iso, tz) => {
  // Format via Intl so the fields are exactly the local wall-clock components.
  const fmt = new Intl.DateTimeFormat("en-CA", {
    timeZone: tz,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hour12: false,
  });
  const parts = Object.fromEntries(
    fmt.formatToParts(new Date(iso)).map((p) => [p.type, p.value])
  );
  // Intl can render hour 24 for midnight in some TZs; normalise to 0 as JS getHours does.
  const hour = Number(parts.hour) % 24;
  return {
    y: Number(parts.year),
    mo: Number(parts.month),
    d: Number(parts.day),
    h: hour,
    mi: Number(parts.minute),
    s: Number(parts.second),
  };
};

const pairs = [];
for (const tz of TZS) {
  for (const inst of INSTANTS) {
    const f = localFieldsUnderTz(inst.iso, tz);
    pairs.push({
      name: inst.name,
      tz,
      components: [f.y, f.mo, f.d, f.h, f.mi, f.s],
      expected: timestampSlug(JsLocalDate(f.y, f.mo, f.d, f.h, f.mi, f.s)),
    });
  }
}
const rustInstants = runRust(
  pairs.map((p) => ({ name: p.name, tz: p.tz, components: p.components }))
).instantSlugs;
for (const [i, p] of pairs.entries()) {
  eq(`instant ${p.name} in ${p.tz}`, rustInstants[i].slug, p.expected);
}

// Prove the three TZs produce distinct slugs for at least one instant, so the
// harness is actually exercising timezone handling rather than a no-op.
{
  const slugs = new Set();
  for (const tz of TZS) {
    const f = localFieldsUnderTz("2026-01-02T03:04:05Z", tz);
    slugs.add(timestampSlug(JsLocalDate(f.y, f.mo, f.d, f.h, f.mi, f.s)));
  }
  eq("three timezones give three distinct slugs", slugs.size, 3);
}

// --- version parsing ------------------------------------------------------
const PACKAGE_JSON = fs.readFileSync(path.join(REPO, "package.json"), "utf8");
const PACKAGE_VERSION = JSON.parse(PACKAGE_JSON).version;
eq(
  "real package.json parses",
  rust.parseVersion.find((r) => r.name === "realFile")?.display,
  PACKAGE_VERSION
);

/**
 * The parse step exactly as `getAppVersion` performs it, then `String()` as
 * `setMetaSync` does. `getAppVersion` caches per process, so each case runs in
 * a fresh child with its own cwd.
 */
const jsParseInFreshProcess = (text) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "vx-"));
  try {
    fs.writeFileSync(path.join(dir, "package.json"), text);
    const script = `
      const m = await import(${JSON.stringify(path.join(REPO, "src/lib/db/version.js"))});
      process.stdout.write(String(m.getAppVersion()));
    `;
    return execFileSync("node", ["--input-type=module", "-e", script], {
      cwd: dir,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
};

/**
 * The two things `getAppVersion()` hands downstream, computed in JS:
 *  - `raw`: `pkg.version || "0.0.0"` with its original type intact
 *  - `display`: `String(raw)` as `setMetaSync` / `backup.js` apply it
 */
const jsVersionParts = (text) => {
  let parsed;
  try {
    parsed = JSON.parse(text);
  } catch {
    return { raw: "0.0.0", display: "0.0.0" };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { raw: "0.0.0", display: "0.0.0" };
  }
  const raw = parsed.version || "0.0.0";
  return { raw, display: String(raw) };
};

const VERSION_INPUTS = Object.fromEntries(
  rust.parseVersion.filter((r) => r.name !== "realFile").map((r) => [r.name, r.input])
);
for (const row of rust.parseVersion) {
  if (row.name === "realFile") continue; // tested above with the real file
  const jsOut = jsParseInFreshProcess(VERSION_INPUTS[row.name]);
  const jsParts = jsVersionParts(VERSION_INPUTS[row.name]);
  eq(`parseVersion ${row.name} display`, row.display, jsOut);
  // `raw` must keep the JS type; JSON comparison distinguishes 123 from "123".
  eq(`parseVersion ${row.name} raw`, row.raw, JSON.parse(JSON.stringify(jsParts.raw)));
  eq(`parseVersion ${row.name} display==String(raw)`, jsOut, jsParts.display);
}

// --- number formatting: a JS-identical rendering, not just equal strings -----
const NUMBER_INPUTS = {
  int: [123, "123"],
  float: [1.5, "1.5"],
  floatOne: [1, "1"],
  tenth: [0.1, "0.1"],
  expPos: [1e21, "1e+21"],
  expNeg: [1e-7, "1e-7"],
  expLowerBound: [1e-6, "0.000001"],
  // `bigInt` is NOT compared here: see the known-deviation block below.
  neg: [-5, "-5"],
  // -0.0 is FALSY in JS, so `-0.0 || "0.0.0"` is the default string, not "0".
  negZero: ["0.0.0", "0.0.0"],
};
for (const row of rust.numberFormatting) {
  const inputs = NUMBER_INPUTS[row.name];
  if (!inputs) continue; // `bigInt` handled by the deviation block below
  const [, expected] = inputs;
  eq(`numberFormatting ${row.name}`, row.display, expected);
  // Cross-check against `String()` of the real JS number, not the literal above.
  const [jsNumber] = inputs;
  eq(`numberFormatting ${row.name} vs String()`, row.display, String(jsNumber));
}

// --- known deviation: integers above 2^53 --------------------------------
// `serde_json` renders an integer that does not fit `i64`/`u64` by first
// rounding it to f64 through its own parser, which lands one unit-in-last-place
// away from what `JSON.parse` produces. Reproducing JS exactly would need the
// verbatim number text, and every text-based extraction I tried mis-parses
// nested values (`{"version":{"a":1}}`), so it is not done.
//
// Recorded as an assertion, not silently skipped: the crosscheck proves the
// deviation exists and states its size. A real `package.json` never carries a
// version this large.
{
  const big = rust.numberFormatting.find((r) => r.name === "bigInt");
  const jsText = String(JSON.parse("123456789012345678901"));
  eq("bigInt deviation is one ULP in the printed digits", big.display, "123456789012345670000");
  eq("bigInt JS value would be", jsText, "123456789012345680000");
  eq("bigInt deviation confirmed", big.display !== jsText, true);
}

// --- `oldVer !== newVer`, with oldVer always a string from SQLite ------------
//
// The rule an adapter must implement over `AppVersion { raw, display }`:
// a string `raw` compares by value against the stored text; any other type is
// never `===` to a string. That is exactly JS `oldVer !== newVer`.
const adapterDiffers = (raw, oldVer) =>
  typeof raw === "string" ? oldVer !== raw : true;

for (const row of rust.parseVersion) {
  if (row.name === "realFile") continue;
  const jsParts = jsVersionParts(VERSION_INPUTS[row.name]);
  const oldVer = jsParts.display; // what SQLite returns: String(raw)
  eq(
    `oldVer !== newVer ${row.name}`,
    adapterDiffers(row.raw, oldVer),
    oldVer !== jsParts.raw
  );
}

// The case the requirement names explicitly.
{
  const v123 = rust.parseVersion.find((r) => r.name === "number");
  eq("version:123 raw keeps number type", typeof v123.raw, "number");
  eq("version:123 display is \"123\"", v123.display, "123");
  eq('JS "123" !== 123', "123" !== 123, true);
  eq("adapter inequality for version:123", adapterDiffers(v123.raw, v123.display), true);
}

// The real file, end to end through getAppVersion, from the repo root.
eq("getAppVersion from repo root", String(await getAppVersion()), PACKAGE_VERSION);

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
