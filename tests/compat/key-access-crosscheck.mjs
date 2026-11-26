#!/usr/bin/env node
// key-access-core crosscheck against the live JS modules. Every row the Rust
// example emits carries its input, so this script makes the same call in JS and
// compares the JSON (key order included). Covers the Vitest helpers block and
// the casing / JSON-escaping / fail-closed edges the task calls out.
//
//   node tests/compat/key-access-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { register } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

// `keyAccess.js` imports `@/shared/constants/keyAccess.js`; the app's alias is
// a bundler setting, not a Node one. An inline hooks module maps it so the
// crosscheck imports the real source file, not a copy.
const ALIAS_HOOKS = `
export async function resolve(specifier, context, nextResolve) {
  if (specifier.startsWith("@/")) {
    return nextResolve(${JSON.stringify(pathToFileURL(path.join(REPO, "src")).href)} + "/" + specifier.slice(2), context);
  }
  return nextResolve(specifier, context);
}
`;
register(`data:text/javascript,${encodeURIComponent(ALIAS_HOOKS)}`);

const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "key-access-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const h = await js("src/shared/utils/keyAccess.js");
const c = await js("src/shared/constants/keyAccess.js");

let fail = 0;
let checked = 0;
const eq = (name, a, b) => {
  checked++;
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};

// --- constants -------------------------------------------------------------
eq("MAX_ENTRIES", rust.constants.maxEntries, c.KEY_ACCESS_MAX_ENTRIES);
eq("MAX_ENTRY_LENGTH", rust.constants.maxEntryLength, c.KEY_ACCESS_MAX_ENTRY_LENGTH);
eq("UNRESTRICTED", rust.constants.unrestricted, c.KEY_ACCESS_UNRESTRICTED);
eq(
  "PROVIDER_AS_MODEL_KINDS",
  rust.constants.providerAsModelKinds,
  c.KEY_ACCESS_PROVIDER_AS_MODEL_KINDS
);
eq("COMBO_OWNER", rust.constants.comboOwner, c.KEY_ACCESS_COMBO_OWNER);

for (const r of rust.deniedMessage) {
  eq(`deniedMessage ${JSON.stringify(r.requested)}`, r.out, c.keyAccessDeniedMessage(r.requested));
}

// --- normalizeAllowList ----------------------------------------------------
for (const [i, r] of rust.normalizeAllowList.entries()) {
  eq(`normalizeAllowList #${i}`, r.out, h.normalizeAllowList(r.list));
}

// --- keyAccessFromColumns --------------------------------------------------
for (const [i, r] of rust.keyAccessFromColumns.entries()) {
  eq(
    `keyAccessFromColumns #${i}`,
    r.out,
    h.keyAccessFromColumns(r.restrictedCol, r.allowCol)
  );
}

// --- keyAccessToColumns ----------------------------------------------------
for (const [i, r] of rust.keyAccessToColumns.entries()) {
  eq(`keyAccessToColumns #${i}`, r.out, h.keyAccessToColumns(r.access ?? undefined));
}

// --- validateKeyAccessInput ------------------------------------------------
for (const [i, r] of rust.validateKeyAccessInput.entries()) {
  eq(`validateKeyAccessInput #${i}`, r.out, h.validateKeyAccessInput(r.input));
}

// --- Vitest "helpers: storage + validation" block, verbatim ---------------
for (const [restricted, allow, allowed] of [
  [0, '["x"]', false],
  [null, null, false],
  [1, "not json", true],
  [1, '{"a":1}', true],
  [1, '[" a ", "A", "", 3, "b"]', true],
]) {
  const hit = rust.keyAccessFromColumns.find(
    (r) => r.restrictedCol === restricted && r.allowCol === allow
  );
  if (!hit) throw new Error(`fromColumns fixture missing: ${restricted} / ${allow}`);
  eq(`suite: fromColumns ${restricted}/${allow}`, hit.out, h.keyAccessFromColumns(restricted, allow));
  eq(`suite: fromColumns restricted ${restricted}/${allow}`, hit.out.restricted, allowed);
}

eq(
  "suite: fromColumns keeps first spelling",
  h.keyAccessFromColumns(1, '[" a ", "A", "", 3, "b"]'),
  { restricted: true, allow: ["a", "b"] }
);

const toCols = (a) => h.keyAccessToColumns(a);
eq("suite: toColumns undefined", toCols(undefined), { accessRestricted: 0, accessAllow: "[]" });
eq("suite: toColumns restricted", toCols({ restricted: true, allow: ["x", "X"] }), {
  accessRestricted: 1,
  accessAllow: '["x"]',
});
eq("suite: toColumns unrestricted", toCols({ restricted: false, allow: ["x"] }), {
  accessRestricted: 0,
  accessAllow: "[]",
});

const v = h.validateKeyAccessInput;
eq("suite: validate trims and dedupes", v({ restricted: true, allow: [" Main ", "main", "cx/gpt-5"] }), {
  ok: true,
  value: { restricted: true, allow: ["Main", "cx/gpt-5"] },
});
eq("suite: validate allow defaults", v({ restricted: false }), {
  ok: true,
  value: { restricted: false, allow: [] },
});
for (const bad of [
  null,
  [],
  { restricted: "yes", allow: [] },
  { restricted: true, allow: "Main" },
  { restricted: true, allow: [1] },
  { restricted: true, allow: [], mode: "deny" },
  { restricted: true, allow: Array.from({ length: 201 }, (_, i) => `m${i}`) },
  { restricted: true, allow: ["x".repeat(300)] },
]) {
  eq(`suite: validate rejects ${JSON.stringify(bad)?.slice(0, 40)}`, v(bad).ok, false);
}

// --- casing: the divergent code points, plus sigma/trim --------------------
// Rust's Unicode tables map the U+1DFxx/A7DD/etc code points; the JS runtime
// this port was verified against leaves them unchanged. The port pins the JS
// answer, so the crosscheck must agree — not "skip".
const casingCases = [
  ["ΑΣ", "ας"],
  ["ΣΣ", "σς"],
  ["ΑΣΑ", "ασα"],
  ["İ", "i̇"],
  ["İstanbul", "istanbul", "I", "i"],
  ["\u{feff}x\u{feff}"],
  ["\u{85}y\u{85}"],
  ["\u{a0}z\u{3000}"],
];
for (const [i, list] of casingCases.entries()) {
  const emitted = rust.normalizeAllowList.find(
    (r) => JSON.stringify(r.list) === JSON.stringify(list)
  );
  if (!emitted) throw new Error(`casing case not emitted: ${JSON.stringify(list)}`);
  eq(`casing #${i} ${JSON.stringify(list)}`, emitted.out, h.normalizeAllowList(list));
}

// --- JSON escaping text, byte for byte ------------------------------------
// The main loop compares `accessAllow` as a string value, so its escaping is
// already compared exactly; these rows state it explicitly for the control
// characters `serde_json` escapes differently from `JSON.stringify`.
for (const [i, r] of rust.keyAccessToColumns.entries()) {
  eq(`escaping text #${i}`, r.out.accessAllow, h.keyAccessToColumns(r.access ?? undefined).accessAllow);
}
eq(
  "escaping control bytes",
  rust.keyAccessToColumns.find((r) => r.access?.allow?.[0] === "\u0008").out.accessAllow,
  h.keyAccessToColumns({ restricted: true, allow: ["\u0008", "\u000c", "\u007f", "\u0085", " "] }).accessAllow
);

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
