// Regenerates `rust/crates/provider-registry/src/aliases.rs`.
// Do not hand-edit that file: this script derives it from the live registry.
import path from "node:path";
import { fileURLToPath } from "node:url";
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const R = (await import(`${REPO}/open-sse/providers/registry/index.js`)).default;

const MEDIA = {
  el: "elevenlabs",
  jina: "jina-ai",
  "jina-ai": "jina-ai",
  polly: "aws-polly",
  "aws-polly": "aws-polly",
};
const seen = new Map();
// id -> its PROVIDER_MODELS key (`alias || id`), exactly `PROVIDER_ID_TO_ALIAS`.
const primary = new Map();
for (const e of R) {
  seen.set(e.id, e.id);
  primary.set(e.id, e.alias || e.id);
  if (e.alias) seen.set(e.alias, e.id);
  for (const a of e.aliases || []) seen.set(a, e.id);
}
const all = { ...MEDIA, ...Object.fromEntries(seen) };

const out = [
  "//! Generated from `open-sse/providers/registry/index.js` by",
  "//! `tests/compat/gen-provider-aliases.mjs`. Do not edit by hand.",
  "",
  "/// `ALIAS_TO_PROVIDER_ID` — every id, `alias` and `aliases[]` entry mapped to its id.",
  "pub const ALIAS_TO_PROVIDER_ID: &[(&str, &str)] = &[",
];
for (const [k, v] of Object.entries(all)) out.push(`    (${JSON.stringify(k)}, ${JSON.stringify(v)}),`);
out.push("];", "");
out.push("/// `PROVIDER_ID_TO_ALIAS` — registry `alias || id`, the key `PROVIDER_MODELS`");
out.push("/// is filed under. `aliases[]` entries are accepted for routing");
out.push("/// (`ALIAS_TO_PROVIDER_ID`) but are **not** model-table keys.");
out.push("pub const PROVIDER_ID_TO_ALIAS: &[(&str, &str)] = &[");
for (const [k, v] of primary) out.push(`    (${JSON.stringify(k)}, ${JSON.stringify(v)}),`);
out.push("];", "");
process.stdout.write(out.join("\n"));
