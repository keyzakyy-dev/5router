#!/usr/bin/env node
// Crosscheck for `schema-translator`'s `image` module (the pure half of
// `open-sse/translator/concerns/image.js`).
//
//   node tests/compat/image-pure-crosscheck.mjs
//
// `encodeDataUri` and `parseDataUri` are exported and imported directly.
// `isPrivateIp` and `detectImageMime` are module-private, so they are reached
// through a re-exported copy appended at import time: the module text is read
// once and the two functions are exposed via a temporary ES module, so the code
// under test is the repository's own source, not a re-implementation.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";
import { readFileSync, writeFileSync, rmSync } from "node:fs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const SRC = path.join(REPO, "open-sse/translator/concerns/image.js");

const rust = JSON.parse(
  execFileSync("cargo", ["run", "-q", "-p", "schema-translator", "--example", "emit"], {
    cwd: path.join(REPO, "rust"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "ignore"],
  })
).imagePure;

let fail = 0;
const eq = (name, a, b) => {
  if (JSON.stringify(a) === JSON.stringify(b)) return;
  fail++;
  console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
};

// A shadow module next to the real source (`undici` must resolve from the repo,
// so it cannot live in /tmp). It is removed in the `finally`; nothing in the
// repository is modified, only a temporary sibling file is added and deleted.
const shadowPath = path.join(path.dirname(SRC), ".image-shadow.mjs");
try {
  const source = readFileSync(SRC, "utf8");
  writeFileSync(shadowPath, `${source}\nexport { isPrivateIp, detectImageMime };\n`);
  const mod = await import(pathToFileURL(shadowPath).href);

  // --- encodeDataUri --------------------------------------------------------
  const encodedCases = [
    ["image/png", "QUJD"],
    ["", ""],
    ["a;b", "x,y"],
  ];
  encodedCases.forEach(([mime, b64], i) => {
    eq(`encode ${i}`, rust.encoded[i], mod.encodeDataUri(mime, b64));
  });

  // --- parseDataUri ---------------------------------------------------------
  rust.dataUriInputs.forEach((input, i) => {
    eq(`parse ${i} ${JSON.stringify(input)}`, rust.parsed[i], mod.parseDataUri(input));
  });

  // --- isPrivateIp ----------------------------------------------------------
  rust.ipInputs.forEach((ip, i) => {
    eq(`isPrivateIp ${JSON.stringify(ip)}`, rust.privateIps[i], mod.isPrivateIp(ip));
  });

  // --- detectImageMime ------------------------------------------------------
  rust.mimeInputs.forEach((bytes, i) => {
    eq(`detectImageMime ${JSON.stringify(bytes)}`, rust.detected[i], mod.detectImageMime(Uint8Array.from(bytes)));
  });
} finally {
  rmSync(shadowPath, { force: true });
}

console.log(
  `\n${rust.dataUriInputs.length} data URIs, ${rust.ipInputs.length} IPs, ` +
    `${rust.mimeInputs.length} magic-byte cases\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`
);
process.exit(fail === 0 ? 0 : 1);
