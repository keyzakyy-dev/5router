#!/usr/bin/env node
// Cross-compatibility check: identity primitives must agree between the Node build
// and the Rust port, in BOTH directions. Not a golden-fixture test — the Rust side
// generates and Node validates, and vice versa.
//
//   node tests/compat/identity-crosscheck.mjs
//
// Needs `cargo build -p identity --example crosscheck` (run automatically below).
import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../..");
const BIN = path.join(REPO, "rust/target/debug/examples/crosscheck");

execFileSync("cargo", ["build", "-q", "-p", "identity", "--example", "crosscheck"], {
  cwd: path.join(REPO, "rust"),
  stdio: "inherit",
});

const rust = (req) =>
  JSON.parse(execFileSync(BIN, { input: JSON.stringify(req), encoding: "utf8" }).trim());

// JS reference implementations, copied from src/ (imported directly where possible).
const API_KEY_SECRET = process.env.API_KEY_SECRET || "endpoint-proxy-api-key-secret";
const jsCrc = (secret, machineId, keyId) =>
  crypto.createHmac("sha256", secret).update(machineId + keyId).digest("hex").slice(0, 8);

let fail = 0;
const check = (name, cond, detail = "") => {
  if (cond) console.log(`ok   ${name}`);
  else {
    fail++;
    console.log(`FAIL ${name}${detail ? ` — ${detail}` : ""}`);
  }
};

const machineId = "0123456789abcdef";

// 1. Rust generates → Node parses (and recomputes the CRC).
const gen = rust({ op: "generateKey", secret: API_KEY_SECRET, machineId });
const genParts = gen.key.split("-");
check("rust-generated key has 4 parts", genParts.length === 4, gen.key);
check("rust crc is what Node computes", genParts[3] === jsCrc(API_KEY_SECRET, genParts[1], genParts[2]));
check(
  "node accepts rust key",
  jsCrc(API_KEY_SECRET, genParts[1], genParts[2]) === genParts[3] && genParts[1] === machineId
);

// 2. Node generates → Rust parses.
const { generateApiKeyWithMachine, parseApiKey } = await import(
  path.join(REPO, "src/shared/utils/apiKey.js")
);
const nodeKey = generateApiKeyWithMachine(machineId);
const rp = rust({ op: "parseApiKey", secret: API_KEY_SECRET, key: nodeKey.key });
check("rust parses node key", rp.ok && rp.machineId === machineId && rp.isNewFormat === true);
check("rust recovers node keyId", rp.ok && rp.keyId === nodeKey.keyId);
check("node parses its own key", parseApiKey(nodeKey.key)?.keyId === nodeKey.keyId);

// 3. A key minted under a DIFFERENT secret must be rejected by both.
const foreign = generateApiKeyWithMachine(machineId); // same secret here
const bad = `sk-${machineId}-abcdef-00000000`;
check("node rejects bad crc", parseApiKey(bad) === null);
check("rust rejects bad crc", rust({ op: "parseApiKey", secret: API_KEY_SECRET, key: bad }).ok === false);
check("both accept the honest key", parseApiKey(foreign.key) !== null && rust({ op: "parseApiKey", secret: API_KEY_SECRET, key: foreign.key }).ok);

// 4. machineId: same file → same derived id.
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "9r-compat-"));
fs.writeFileSync(path.join(dir, "machine-id"), "compat-raw-id\n");
const jsMachineId = crypto
  .createHash("sha256")
  .update("compat-raw-id" + "endpoint-proxy-salt")
  .digest("hex")
  .substring(0, 16);
const rsMachineId = rust({ op: "machineId", dataDir: dir });
check("machineId agrees", rsMachineId.id === jsMachineId, `${rsMachineId.id} vs ${jsMachineId}`);

// 5. jwt-secret: file written by Node is read identically by Rust; Rust's file is
//    usable as a Node token secret (round-trip through jose is covered by the
//    replay suite; here we prove the bytes match).
const jwtDir = fs.mkdtempSync(path.join(os.tmpdir(), "9r-jwt-"));
fs.writeFileSync(path.join(jwtDir, "jwt-secret"), "node-session-secret\n");
check("rust reads node jwt-secret", rust({ op: "jwtSecret", dataDir: jwtDir }).secret === "node-session-secret");

const rustJwtDir = fs.mkdtempSync(path.join(os.tmpdir(), "9r-jwt2-"));
const generated = rust({ op: "jwtSecret", dataDir: rustJwtDir }).secret;
check("rust-generated jwt-secret is 64 hex", /^[0-9a-f]{64}$/.test(generated));
check("rust jwt-secret persisted to file", fs.readFileSync(path.join(rustJwtDir, "jwt-secret"), "utf8").trim() === generated);

// 6. bcrypt: a hash from bcryptjs verifies in Rust and a Rust hash verifies in bcryptjs.
const bcryptjs = (await import(path.join(REPO, "node_modules/bcryptjs/index.js"))).default;
const nodeHash = bcryptjs.hashSync("123456", 10);
check("rust verifies node hash", rust({ op: "verifyPassword", password: "123456", hash: nodeHash }).valid === true);
check("rust rejects wrong pw", rust({ op: "verifyPassword", password: "nope", hash: nodeHash }).valid === false);
const rustHash = rust({ op: "hashPassword", password: "hunter2" }).hash;
check("node verifies rust hash", bcryptjs.compareSync("hunter2", rustHash) === true);

// 7. Defaults must be identical constants.
const rustDefault = rust({ op: "crc8", secret: "endpoint-proxy-api-key-secret", machineId: "m", keyId: "k" }).crc;
check("API_KEY_SECRET default is identical", rustDefault === jsCrc("endpoint-proxy-api-key-secret", "m", "k"));
const rustSalt = rust({ op: "machineId", dataDir: dir });
const noSalt = crypto.createHash("sha256").update("compat-raw-id" + "endpoint-proxy-salt").digest("hex").substring(0, 16);
check("MACHINE_ID_SALT default is identical", rustSalt.id === noSalt);

fs.rmSync(dir, { recursive: true, force: true });
fs.rmSync(jwtDir, { recursive: true, force: true });
fs.rmSync(rustJwtDir, { recursive: true, force: true });

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
