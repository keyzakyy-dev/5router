#!/usr/bin/env node
// Focused crosscheck for the transport-independent half of
// `fetchImageAsBase64` (ADR-055).
//
//   node tests/compat/image-fetch-crosscheck.mjs
//
// The real function is exercised directly, with `node:dns/promises.lookup` and
// the global `fetch` replaced by deterministic stubs *in a child process*, so
// the code under test is the repository's own module. Each case pins what the
// resolver and the HTTP response return, and the Rust side gets the same
// resolver answer and byte payload through its `ImageTransport`.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "schema-translator", "--example", "emit"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"],
    }
  )
).imageFetch;

// Each case: what the resolver returns, and what the HTTP response is.
// `dns: null` means the lookup rejects (the source's `catch { return null }`).
const PROBE = `
import { register } from "node:module";

const CASES = JSON.parse(process.env.IF_CASES);

const HOOK = \`
export async function resolve(specifier, context, nextResolve) {
  if (specifier === "node:dns/promises") {
    return { url: "data:text/javascript,export async function lookup(){ return globalThis.__records(); }", shortCircuit: true };
  }
  return nextResolve(specifier, context);
}
\`;

const origFetch = globalThis.fetch;
globalThis.fetch = async (url, init) => {
  const c = globalThis.__case;
  if (c.http === "throw") throw new Error("boom");
  if (c.http === "status") return { ok: false, status: 302, body: null };
  const bytes = Uint8Array.from(c.body || []);
  return {
    ok: true,
    status: 200,
    body: {
      getReader() {
        let i = 0;
        return {
          async read() {
            // Deliver in fixed chunks so the cap check sees several reads.
            const size = c.chunk || 3;
            if (i >= bytes.length) return { done: true, value: undefined };
            const value = bytes.slice(i, i + size);
            i += size;
            return { done: false, value };
          },
          async cancel() {},
        };
      },
    },
  };
};

// Load the hook before the module graph resolves node:dns/promises.
const { register: reg } = await import("node:module");
reg("data:text/javascript," + encodeURIComponent(HOOK));

globalThis.__records = () => {
  if (globalThis.__case.dns === null) throw new Error("ENOTFOUND");
  return globalThis.__case.dns;
};

const mod = await import(process.env.IF_MODULE);
const out = [];
for (const c of CASES) {
  globalThis.__case = c;
  const r = await mod.fetchImageAsBase64(c.url, c.maxBytes != null ? { maxBytes: c.maxBytes } : {});
  out.push(r === null ? null : { url: r.url, mimeType: r.mimeType });
}
console.log(JSON.stringify(out));
`;

const probe = JSON.parse(
  execFileSync(process.execPath, ["--input-type=module", "-e", PROBE], {
    cwd: REPO,
    env: {
      ...process.env,
      IF_CASES: JSON.stringify(rust.cases),
      IF_MODULE: path.join(REPO, "open-sse/translator/concerns/image.js"),
    },
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
  })
);

let fail = 0;
const eq = (name, a, b) => {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  fail++;
  console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
};

rust.cases.forEach((c, i) => {
  eq(`case ${i} ${JSON.stringify({ url: c.url, dns: c.dns, http: c.http })}`, rust.results[i], probe[i]);
});

console.log(
  `\n${rust.cases.length} cases\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
