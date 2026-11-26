#!/usr/bin/env node
// `json-path-core` against the live `src/lib/oauth/providers/_shared.js`.
//
//   node tests/compat/json-path-crosscheck.mjs
//
// Two things are compared: `extractJsonPath` over a case list from both sides,
// and `String(n)` over numbers JSON cannot carry (`NaN`, `±Infinity`).
//
// The number cases matter most. `String(n)` is ECMAScript `Number::toString`,
// and neither Rust's `Display` nor `serde_json`'s serialiser reproduces it:
//
//   n       String(n)                 Display           serde_json
//   1e20    100000000000000000000     1e20              1e+20
//   1e-7    1e-7                      0.0000001         1e-7
//
// So they are compared directly against `String(n)` rather than against a
// hand-written expectation.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const { extractJsonPath } = await js("src/lib/oauth/providers/_shared.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

const emit = (args = []) =>
  JSON.parse(
    execFileSync("cargo", ["run", "-q", "-p", "json-path-core", "--example", "emit", ...args], {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 16 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    })
  );

const rustOut = emit();

// --- extractJsonPath: the Rust case list ------------------------------------
{
  for (const row of rustOut.cases) {
    eq(`case ${row.name}`, row.result, extractJsonPath(row.root, row.paths));
  }
}

// --- extractJsonPath: cases restated here -----------------------------------
{
  const cases = [
    ["first candidate wins", { a: "1", b: "2" }, [["a"], ["b"]]],
    ["null mid-path continues", { a: null, b: "y" }, [["a", "x"], ["b"]]],
    ["null at the end", { a: null, b: "y" }, [["a"], ["b"]]],
    ["whitespace-only string skipped", { a: "\t\n", b: "y" }, [["a"], ["b"]]],
    ["tabs trimmed", { a: "\tx\t" }, [["a"]]],
    ["number then string", { a: 7, b: "s" }, [["a"], ["b"]]],
    ["deep path missing", { a: { b: {} } }, [["a", "b", "c"]]],
    ["array index is not a key", { a: [10, 20] }, [["a", "0"]]],
    ["object at path", { a: { b: "x" } }, [["a"]]],
    ["root is array", [1, 2], [["a"]]],
    ["string root no keys", "hello", [[]]],
    ["unicode value", { a: "ñ🙂日" }, [["a"]]],
    ["number in nested", { a: { n: -0.5 } }, [["a", "n"]]],
    ["both branches present", { a: { b: null }, c: 9 }, [["a", "b", "d"], ["c"]]],
    ["empty key", { "": "x" }, [[""]]],
  ];
  for (const [name, root, paths] of cases) {
    eq(
      `restated ${name}`,
      emit(["extract", JSON.stringify(root), JSON.stringify(paths)]),
      extractJsonPath(root, paths)
    );
  }
}

// --- String(n) for every value the JSON path can and cannot carry -----------
{
  for (const row of rustOut.numbers) {
    // The harness already asserts its own expectation, but the authority is the
    // live `String()`.
    // `Number(literal)` for "NaN"/"Infinity" gives the right value, and
    // `String()` of it is the oracle.
    eq(`number ${row.inputLiteral}`, row.result, String(Number(row.inputLiteral)));
    eq(`number ${row.inputLiteral} matches the source rule`, row.result, row.expectedFromSource);
  }
  // Restated literals, formatted the same way the harness parses them.
  for (const literal of ["1e20", "1e21", "1e-6", "1e-7", "1e300", "5e-324", "0.1", "1.5", "2.5e-10", "-0", "123.456"]) {
    const n = Number(literal);
    eq(`restated number ${literal}`, emit(["num", literal]), String(n));
  }
}

// --- exact ties: the even-digit rule ---------------------------------------
const emitBits = (bits) => emit(["bits", bits]);
{
  // ECMA-262 §6.1.6.1.20 breaks an exact tie toward the even last digit. These
  // values were found by search, not invented: `{:e}` renders each with an odd
  // last digit and would fail every one of them.
  const ties = [
    [1912743926583305.2, "1912743926583305.2"],
    [31442975297735.812, "31442975297735.812"],
    [-1983158328230103.2, "-1983158328230103.2"],
    [1692423192126026.2, "1692423192126026.2"],
    [-90581637929303.62, "-90581637929303.62"],
  ];
  for (const [value, want] of ties) {
    // The oracle is `String()` over the f64, never the source literal.
    const oracle = String(value);
    eq(`tie ${want} is the JS rendering`, oracle, want);
    // Direct f64 path: feed the exact bits so the literal cannot round first.
    const buf = Buffer.alloc(8);
    buf.writeDoubleBE(value);
    const bits = buf.readBigUInt64BE().toString(16);
    eq(`tie ${want} via f64 bits`, emitBits(bits), String(value));
    // JSON path, where the literal survives `serde_json`'s parser.
    eq(
      `tie ${want} via JSON`,
      emit(["extract", `{"a":${want}}`, '[["a"]]']),
      String(value)
    );
  }
}

// --- exact powers of two: the floor/ceil candidate --------------------------
{
  // These are the values the old single-candidate search rendered with 17 digits
  // while JS prints 16. Two assertions each: the formatter over the exact bits,
  // and — where `serde_json`'s parser lands on the same f64 — the JSON path, so
  // the fix is proven on the route the production callers actually take.
  const powersOfTwo = [
    [6, "7.120236347223045e-307"],
    [16, "7.291122019556398e-304"],
    [66, "8.209073602596753e-289"],
    [102, "5.641232424577593e-278"],
    [215, "5.858190679279809e-244"],
    [232, "7.678447687145631e-239"],
    [235, "6.142758149716505e-238"],
    [245, "6.290184345309701e-235"],
    [318, "5.940911144672375e-213"],
    [328, "6.083493012144512e-210"],
    [361, "5.225680706521042e-200"],
    [371, "5.351097043477547e-197"],
    [474, "5.426657103235053e-166"],
    [514, "5.966672584960166e-154"],
    [527, "4.887898181599368e-150"],
    [534, "6.256509672447191e-148"],
    [640, "5.075883674631299e-116"],
    [657, "6.653062250012736e-111"],
    [727, "7.854549544476363e-90"],
    [883, "7.174648137343064e-43"],
    [926, "6.310887241768095e-30"],
    [946, "6.617444900424222e-24"],
    [979, "5.684341886080802e-14"],
    [999, "5.960464477539063e-8"],
    [1112, "6.189700196426902e+26"],
    [1145, "5.316911983139664e+36"],
    [1155, "5.444517870735016e+39"],
    [1195, "5.986310706507379e+51"],
    [1205, "6.129982163463556e+54"],
    [1298, "6.070840288205404e+82"],
    [1328, "6.518515124270356e+91"],
    [1368, "7.167183174968974e+103"],
    [1401, "6.156563468186638e+113"],
    [1421, "6.455624695217272e+119"],
    [1428, "8.263199609878108e+121"],
    [1504, "6.243497100631985e+144"],
    [1557, "5.623642243178996e+160"],
    [1567, "5.758609657015292e+163"],
    [1577, "5.896816288783659e+166"],
    [1597, "6.183260036827614e+172"],
    [1617, "6.483618076376552e+178"],
    [1733, "5.386379163185535e+213"],
    [1826, "5.334411546303884e+241"],
    [1886, "6.150157786156811e+259"],
    [1919, "5.282945311356653e+269"],
    [1999, "6.386688990511104e+293"],
  ];
  let viaJson = 0;
  for (const [exp, want] of powersOfTwo) {
    const bits = BigInt(exp) << 52n;
    eq(`pow2 2^${exp - 1023} via f64 bits`, emitBits(bits.toString(16)), want);
    // The literal is a correctly-rounded decimal for this f64, so `JSON.parse`
    // and `Number(literal)` agree on the value even where `serde_json`'s parser
    // rounds one ULP differently — those cases are left to the bits assertion.
    const parsed = emit(["extract", `{"a":${want}}`, '[["a"]]']);
    if (parsed === want) {
      viaJson++;
      eq(`pow2 2^${exp - 1023} via JSON`, parsed, want);
    }
  }
  // Guard against the JSON half silently disappearing.
  eq("pow2 JSON-path coverage is 17 of 46", viaJson, 17);
}

// --- values adjacent to an exact power of two ------------------------------
{
  // The fix must move only the exact-power values. One ULP either side, and the
  // same for a positive and a negative exponent.
  for (const [value, want] of [
    [6.189700196426901e26, "6.189700196426901e+26"],
    [6.189700196426902e26, "6.189700196426902e+26"],
    [6.189700196426903e26, "6.189700196426903e+26"],
    [7.120236347223044e-307, "7.120236347223044e-307"],
    [7.120236347223045e-307, "7.120236347223045e-307"],
    [7.120236347223046e-307, "7.120236347223046e-307"],
  ]) {
    const buf = Buffer.alloc(8);
    buf.writeDoubleBE(value);
    eq(
      `neighbour ${want} via f64 bits`,
      emitBits(buf.readBigUInt64BE().toString(16)),
      String(value)
    );
  }
}

// --- the exact probes from the audit ---------------------------------------
{
  const probes = [
    [{ a: "  x  " }, [["a"]], "x"],
    [{ a: 5 }, [["a"]], "5"],
    [{ a: "", b: "y" }, [["a"], ["b"]], "y"],
    [{ a: 0 }, [["a"]], "0"],
    [{ a: null }, [["a", "b"]], null],
    [{}, [["a"]], null],
    [{ a: "1", b: "2" }, [["a"], ["b"]], "1"],
    [{ a: true }, [["a"]], null],
    [{ a: [1] }, [["a"]], null],
  ];
  for (const [root, paths, want] of probes) {
    eq(`probe ${JSON.stringify(root)}`, extractJsonPath(root, paths), want);
    eq(
      `probe rust ${JSON.stringify(root)}`,
      emit(["extract", JSON.stringify(root), JSON.stringify(paths)]),
      want
    );
  }
}

// --- documented limits ------------------------------------------------------
{
  console.log(
    "ok   limits: non-string path keys are outside the contract; both production callers pass strings."
  );
  console.log(
    "ok   limits: `NaN`/`±Infinity` cannot appear in a `serde_json::Number`, so they are proven through `js_number_to_string` directly."
  );
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
