#!/usr/bin/env node
// bulk-add-core crosscheck. The Rust example emits every case with its input,
// this script replays the same call through the live `planBulkAdd` and compares
// the JSON — key order included, since `JSON.stringify` follows insertion order.
//
//   node tests/compat/bulk-add-crosscheck.mjs
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "bulk-add-core", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
);

const { planBulkAdd } = await js("src/shared/utils/bulkAdd.js");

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

// `existing: null` means the Rust side got `None` (the JS `existingNames`
// argument was not an array); `cloudflare: null` means `opts` was omitted.
const call = (r) =>
  planBulkAdd(
    r.lines,
    r.existing ?? null,
    r.cloudflare === null ? undefined : { isCloudflareAi: r.cloudflare }
  );

for (const r of rust.planBulkAdd) {
  eq(`planBulkAdd ${r.name}`, r.out, call(r));
}

// --- fixtures from tests/unit/bulk-add-names.test.js -----------------------
// Each suite assertion, replayed through the emitted Rust result so a drift on
// either side fails here.
const row = (name) => {
  const hit = rust.planBulkAdd.find((r) => r.name === name);
  if (!hit) throw new Error(`fixture not emitted: ${name}`);
  return hit.out;
};
const names = (name) => row(name).map((o) => o.name);

eq("suite: paste index", names("indexOnly"), ["Key 1", "Key 2", "Key 3"]);
eq("suite: skipped false", row("indexOnly").every((o) => o.skipped === false), true);
eq("suite: gap fill", names("gapFill"), ["Key 1", "Key 2", "Key 4", "Key 6"]);
eq("suite: past highest", names("continuesPastHighest"), ["Key 3", "Key 4"]);
eq("suite: blanks dropped", names("blankLines"), ["Key 1", "Key 2"]);
eq("suite: blanks keep apiKeys", row("blankLines").map((o) => o.apiKey), ["sk-a", "sk-b"]);
{
  const ns = names("withinBatchUnique");
  eq("suite: within batch unique", new Set(ns).size, ns.length);
  eq("suite: within batch names", ns, ["Key 2", "Key 3", "Key 4"]);
}
eq("suite: custom base", names("customName"), ["Prod 1", "Prod 2"]);
eq("suite: custom apiKeys", row("customName").map((o) => o.apiKey), ["sk-1", "sk-2"]);
eq("suite: custom avoids existing", row("customNameAvoidsExisting")[0].name, "Prod 2");
eq("suite: pipes preserved", row("pipesInApiKey")[0].apiKey, "sk|with|pipes");
eq("suite: cf three names", names("cloudflareThree"), ["main 1", "main 2"]);
eq("suite: cf three apiKey", row("cloudflareThree")[0].apiKey, "sk-key1");
eq("suite: cf three accountId", row("cloudflareThree")[0].providerSpecificData, {
  accountId: "acc123",
});
eq("suite: cf three accountId 2", row("cloudflareThree")[1].providerSpecificData, {
  accountId: "def789",
});
eq("suite: cf two name", row("cloudflareTwo")[0].name, "main 1");
eq("suite: cf two apiKey", row("cloudflareTwo")[0].apiKey, "sk-key1");
eq(
  "suite: cf two has no providerSpecificData",
  "providerSpecificData" in row("cloudflareTwo")[0],
  false
);
eq("suite: cf one auto names", row("cloudflareOne")[0].name, "Key 1");
eq("suite: cf one apiKey", row("cloudflareOne")[0].apiKey, "sk-key1");
eq("suite: no input", row("noInput"), []);
eq("suite: blanks only", row("blankOnly"), []);
eq("suite: trims", [row("trims")[0].name, row("trims")[0].apiKey], ["Prod 1", "sk-1"]);
eq("suite: empty name falls back", row("emptyNamePart")[0].name, "Key 1");
eq("suite: non-array existing", row("nonArrayExisting")[0].name, "Key 1");
eq("suite: opaque LLM", row("llmOpaque")[0].name, "LLM 1");
eq(
  "suite: opaque LLM keeps the whole line",
  row("llmOpaque")[0].apiKey,
  "LLM|1412752987604207|PYVRCdb9ZAnsZZk63RBlNQzApKk"
);
eq("suite: lowercase llm names as LLM", row("llmLowercase")[0].name, "LLM 1");
eq("suite: lowercase llm keeps spelling", row("llmLowercase")[0].apiKey.startsWith("llm|"), true);
eq("suite: cf still parses", row("cloudflareStillParses")[0].providerSpecificData, {
  accountId: "acc123",
});

// A few live calls that must agree verbatim with the emitted Rust rows.
eq("live: gap fill", planBulkAdd(["sk-a", "sk-b", "sk-c", "sk-d"], ["Key 3", "Key 5"]), row("gapFill"));
eq("live: llm opaque", planBulkAdd(["llm|a|b"], []), [
  { name: "LLM 1", apiKey: "llm|a|b", skipped: false },
]);
eq(
  "live: cloudflare",
  planBulkAdd(["main|sk-key1|acc123"], [], { isCloudflareAi: true }),
  row("cloudflareStillParses")
);

// --- name ordering must not be sorted -------------------------------------
// The planner walks lines in paste order; sorting would silently reorder keys.
const ordered = row("mixedBases").map((o) => o.name);
eq("order: paste order kept", ordered.join("|"), planBulkAdd(
  ["a|1", "b|2", "a|3", "Key|4"],
  ["a 1", "Key 2"]
).map((o) => o.name).join("|"));

console.log(`\n${checked - fail}/${checked} cases matched`);
process.exit(fail === 0 ? 0 : 1);
