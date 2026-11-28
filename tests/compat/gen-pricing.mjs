import path from "node:path";
import { fileURLToPath } from "node:url";
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const m = await import(path.join(REPO, "open-sse/providers/pricing.js"));

const FIELDS = ["input", "output", "cached", "reasoning", "cache_creation"];
const num = (v) => (v === undefined ? "None" : `Some(${String(v).includes(".") || String(v).includes("e") ? v : String(v) + ".0"})`);
const pricing = (p) => `Pricing { ${FIELDS.map((k) => `${k}: ${num(p[k])}`).join(", ")} }`;
// Exact JSON text, key order included — to_json() re-parses this.
const js = (p) => JSON.stringify(p);
const missing = [];
let out = "";
out += "/// (key, typed row, exact JSON text).\npub type Row = (&'static str, Pricing, &'static str);\n\npub const MODEL_PRICING: &[(&str, Pricing, &str)] = &[\n";
for (const [k, v] of Object.entries(m.MODEL_PRICING)) { FIELDS.forEach(f => { if (v[f] === undefined) missing.push(`MODEL_PRICING ${k} ${f}`); }); out += `        (${JSON.stringify(k)}, ${pricing(v)}, ${JSON.stringify(js(v))}),\n`; }
out += "    ];\n\n";
out += "pub type ProviderRow = (&'static str, &'static [Row]);\n\npub const PROVIDER_PRICING: &[ProviderRow] = &[\n";
for (const [prov, models] of Object.entries(m.PROVIDER_PRICING)) {
  out += `        (\n            ${JSON.stringify(prov)},\n            &[\n`;
  for (const [k, v] of Object.entries(models)) { FIELDS.forEach(f => { if (v[f] === undefined) missing.push(`PROVIDER_PRICING ${prov}/${k} ${f}`); }); out += `                (${JSON.stringify(k)}, ${pricing(v)}, ${JSON.stringify(js(v))}),\n`; }
  out += "            ],\n        ),\n";
}
out += "    ];\n\n";
out += "pub const PATTERN_PRICING: &[(&str, Pricing, &str)] = &[\n";
for (const { pattern, pricing: p } of m.PATTERN_PRICING) { FIELDS.forEach(f => { if (p[f] === undefined) missing.push(`PATTERN_PRICING ${pattern} ${f}`); }); out += `        (${JSON.stringify(pattern)}, ${pricing(p)}, ${JSON.stringify(js(p))}),\n`; }
out += "    ];\n\n";
out += `pub const FREE_MODEL_NAMESPACES: &[&str] = &[${m.FREE_MODEL_NAMESPACES.map((s) => JSON.stringify(s)).join(", ")}];\n`;
out += `\npub const ZERO_PRICING: Pricing = ${pricing(m.ZERO_PRICING)};\n    pub const ZERO_PRICING_JSON: &str = ${JSON.stringify(js(m.ZERO_PRICING))};\n`;
process.stderr.write(`missing fields: ${missing.length}\n${missing.slice(0, 20).join("\n")}\n`);
process.stdout.write(out);
