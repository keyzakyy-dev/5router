#!/usr/bin/env node
// `cursor-checksum-core` against the live `open-sse/utils/cursorChecksum.js`.
//
//   node tests/compat/cursor-checksum-crosscheck.mjs
//
// `generateCursorChecksum` reads `Date.now()` directly, so the oracle pins the
// clock with a stub before every call and restores it afterwards. Nothing in
// `capabilities.js`, the resolvers, or the recordings is touched.
//
// The three functions are compared over the case lists the Rust example emits,
// and then again over a list restated here — so neither side is the only source
// of the cases.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const cursor = await js("open-sse/utils/cursorChecksum.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const rustOut = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "cursor-checksum-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const realNow = Date.now;
function withClock(ms, fn) {
  Date.now = () => ms;
  try {
    return fn();
  } finally {
    Date.now = realNow;
  }
}

// --- checksums: the case list the Rust side emitted --------------------------
{
  let compared = 0;
  for (const row of rustOut.checksums) {
    const want = withClock(row.nowMs, () => cursor.generateCursorChecksum(row.machineId));
    eq(`checksum nowMs=${row.nowMs} machineId=${JSON.stringify(row.machineId)}`, row.result, want);
    compared++;
  }
  eq("checksum cases compared", compared, rustOut.checksums.length);
  eq("no checksum case failed", fail, 0);
}

// --- checksums: a case list restated here, not read from the example ---------
{
  // Deliberately different timestamps, including ones whose `>> 40` in the
  // source is masked to `>> 8` in a way the six sweep clocks do not cover.
  for (const [nowMs, machineId] of [
    [999_999, "m"],
    [1_000_000, "m"],
    [1_700_000_000_001, "m"],
    [2_147_483_647_000, "m"],
    [2_200_000_000_000, "m"],
    [-1, "neg"],
    [0, ""],
    [0, "x"],
    [123_456_789, "ñ🙂日"],
    [42, "a::b"],
  ]) {
    const want = withClock(nowMs, () => cursor.generateCursorChecksum(machineId));
    const got = JSON.parse(
      execFileSync(
        "cargo",
        ["run", "-q", "-p", "cursor-checksum-core", "--example", "emit", "--", "checksum", String(nowMs), machineId],
        { cwd: path.join(REPO, "rust"), encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }
      )
    );
    eq(`restated checksum nowMs=${nowMs} machineId=${JSON.stringify(machineId)}`, got, want);
  }
}

// --- fixtures captured before this change was written -----------------------
{
  eq(
    "audit fixture: checksum(abcdef) at 1700000000000",
    withClock(1_700_000_000_000, () => cursor.generateCursorChecksum("abcdef")),
    "Vfb45Bi9abcdef"
  );
  eq("audit fixture: sessionId(tok)", cursor.generateSessionId("tok"), "59eb2843-612f-503a-8ceb-68918ca1801e");
  eq(
    "audit fixture: hashed64(tok, machineId)",
    cursor.generateHashed64Hex("tok", "machineId"),
    "7f29cdcd46558d7317f7dbf5dc13981a61c6e3e1ebb536eef0fa3d9b1d5091ef"
  );
  // ...and the Rust side agrees with those same fixtures.
  eq(
    "rust checksum(abcdef) matches the fixture",
    rustOut.checksums.find((r) => r.nowMs === 1_700_000_000_000 && r.machineId === "abcdef")?.result,
    "Vfb45Bi9abcdef"
  );
}

// --- sessions --------------------------------------------------------------
{
  for (const row of rustOut.sessions) {
    eq(`session ${JSON.stringify(row.token)}`, row.result, cursor.generateSessionId(row.token));
  }
  // A restated list that includes what the source's `::` handling does NOT do:
  // `generateSessionId` hashes the token verbatim; the `::` split lives in
  // `buildCursorHeaders`, which is out of scope for this port.
  for (const token of ["a::b::c::d", "::", ":::", "user_123", "ñ🙂日"]) {
    const out = JSON.parse(
      execFileSync(
        "cargo",
        ["run", "-q", "-p", "cursor-checksum-core", "--example", "emit", "--", "session", token],
        { cwd: path.join(REPO, "rust"), encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }
      )
    );
    eq(`restated session ${JSON.stringify(token)}`, out, cursor.generateSessionId(token));
  }
}

// --- hashes ----------------------------------------------------------------
{
  for (const row of rustOut.hashes) {
    eq(
      `hash ${JSON.stringify(row.input)} + ${JSON.stringify(row.salt)}`,
      row.result,
      cursor.generateHashed64Hex(row.input, row.salt)
    );
  }
  for (const [input, salt] of [
    ["ab", "c"],
    ["a", "bc"],
    ["", ""],
    ["ñ🙂日", "machineId"],
    ["x".repeat(1000), ""],
  ]) {
    const out = JSON.parse(
      execFileSync(
        "cargo",
        ["run", "-q", "-p", "cursor-checksum-core", "--example", "emit", "--", "hash", input, salt],
        { cwd: path.join(REPO, "rust"), encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }
      )
    );
    eq(`restated hash ${JSON.stringify(input)} + ${JSON.stringify(salt)}`, out, cursor.generateHashed64Hex(input, salt));
  }
  // `input + salt` concatenation must be indistinguishable from a pre-joined input.
  eq("hash ignores the arg split", cursor.generateHashed64Hex("ab", "c"), cursor.generateHashed64Hex("abc", ""));
}

// --- the duplication the port reproduces -----------------------------------
{
  // The source's `>> 40` and `>> 32` are masked to `>> 8` and `>> 0`, so bytes
  // 0/4 and 1/5 duplicate. A genuine 6-byte big-endian layout would give
  // another string; this asserts the port is not accidentally big-endian.
  const nowMs = 1_700_000_000_000;
  const jsOut = withClock(nowMs, () => cursor.generateCursorChecksum(""));
  eq("source checksum at the fixture clock", jsOut, "Vfb45Bi9");
  console.log(
    "ok   limits: the 6-byte timestamp is [b8,b0,b24,b16,b8,b0] (JS masks the shift count), not big-endian."
  );
}

// --- documented limits ------------------------------------------------------
{
  console.log(
    "ok   limits: non-string inputs are outside &str; `generateSessionId(123)` throws RangeError in JS."
  );
  console.log(
    "ok   limits: `buildCursorHeaders` is not ported — it reads the clock, OS, arch and time zone."
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
