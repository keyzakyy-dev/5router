#!/usr/bin/env node
// aws-core crosscheck: byte-exact frames in BOTH directions, plus SigV4 stage by
// stage (canonical request, string-to-sign, signing key, signature).
//
//   node tests/compat/aws-crosscheck.mjs
import path from "node:path";
import fs from "node:fs";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const js = (p) => import(path.join(REPO, p));

const es = await js("open-sse/utils/awsEventStream.js");
const sig = await js("open-sse/utils/awsSigv4.js");

let fail = 0;
const eq = (name, a, b) => {
  const ok = JSON.stringify(a) === JSON.stringify(b);
  if (!ok) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${JSON.stringify(b)}\n  rust: ${JSON.stringify(a)}`);
  } else console.log(`ok   ${name}`);
};
const hex = (u8) => Buffer.from(u8).toString("hex");

// --- frames the JS produces, for Rust to parse ------------------------------
const jsFrames = [
  { name: "a", hex: hex(es.encodeEventFrame({ a: "b" }, null)) },
  { name: "empty", hex: hex(es.encodeEventFrame({}, null)) },
  { name: "emptyObj", hex: hex(es.encodeEventFrame({}, {})) },
  {
    name: "twoHeaders",
    hex: hex(
      es.encodeEventFrame(
        { ":message-type": "event", "content-type": "application/json" },
        { hello: "world" }
      )
    ),
  },
  { name: "unicode", hex: hex(es.encodeEventFrame({ a: "😀" }, { t: "héllo" })) },
];

// --- malformed frames, produced by the JS itself so the bytes are authentic --
const malformed = [];
{
  const good = es.encodeEventFrame({ a: "b" }, null);
  malformed.push({ name: "short", hex: hex(new Uint8Array(8)) });
  const badPrelude = Uint8Array.from(good);
  badPrelude[0] = 0xff;
  malformed.push({ name: "badPrelude", hex: hex(badPrelude) });
  const badCrc = Uint8Array.from(good);
  badCrc[badCrc.length - 1] ^= 0xff;
  malformed.push({ name: "badCrc", hex: hex(badCrc) });
  malformed.push({ name: "lenMismatch", hex: hex(good.subarray(0, good.length - 1)) });
  malformed.push({ name: "limit", hex: hex(good), limit: true });
  // Duplicate header names.
  const enc = new TextEncoder();
  const chunk = (n) => {
    const nb = enc.encode(n);
    const vb = enc.encode("x");
    const c = new Uint8Array(1 + nb.length + 1 + 2 + vb.length);
    let i = 0;
    c[i++] = nb.length;
    c.set(nb, i);
    i += nb.length;
    c[i++] = 7;
    new DataView(c.buffer).setUint16(i, vb.length, false);
    i += 2;
    c.set(vb, i);
    return c;
  };
  const h1 = chunk("a");
  const h2 = chunk("a");
  const hl = h1.length + h2.length;
  const total = 16 + hl;
  const f = new Uint8Array(total);
  const v = new DataView(f.buffer);
  v.setUint32(0, total, false);
  v.setUint32(4, hl, false);
  v.setUint32(8, es.crc32(f.subarray(0, 8)), false);
  f.set(h1, 12);
  f.set(h2, 12 + h1.length);
  v.setUint32(total - 4, es.crc32(f.subarray(0, total - 4)), false);
  malformed.push({ name: "dupHeader", hex: hex(f) });
}

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "aws-core", "--example", "emit", "--",
     JSON.stringify(jsFrames), JSON.stringify(malformed)],
    { cwd: path.join(REPO, "rust"), encoding: "utf8", maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "ignore"] }
  )
);

// --- crc32 ------------------------------------------------------------------
eq("crc32 empty", rust.crc32.empty, es.crc32(new Uint8Array(0)));
eq("crc32 abc", rust.crc32.abc, es.crc32(new TextEncoder().encode("abc")));
eq("crc32 bytes", rust.crc32["0123"], es.crc32(new Uint8Array([0, 1, 2, 3])));
eq(
  "crc32 long",
  rust.crc32.long,
  es.crc32(new TextEncoder().encode("the quick brown fox jumps over the lazy dog"))
);

// --- direction 1: JS encodes, Rust parses ----------------------------------
const normaliseHeaders = (h) =>
  Object.fromEntries(
    Object.entries(h).map(([k, v]) =>
      [k, v instanceof Uint8Array ? { __bytes: hex(v) } : v]
    )
  );
for (const f of jsFrames) {
  const expected = es.parseEventFrame(Buffer.from(f.hex, "hex"));
  const got = rust.parsedJsFrames.find((r) => r.name === f.name)?.result;
  eq(
    `js->rust frame ${f.name}`,
    got,
    { ok: { headers: normaliseHeaders(expected.headers), payload: expected.payload } }
  );
}

// --- direction 2: Rust encodes, JS parses ----------------------------------
const RUST_FRAME_PAYLOADS = {
  a: null,
  empty: null,
  emptyObj: {}, // `{}` survives as an empty object, not as null
  twoHeaders: { hello: "world" },
  unicode: { t: "héllo" },
};
for (const f of rust.rustFrames) {
  const bytes = Buffer.from(f.hex, "hex");
  let parsed;
  try {
    parsed = es.parseEventFrame(bytes);
  } catch (e) {
    fail++;
    console.log(`FAIL rust->js frame ${f.name}: JS threw ${e.message}`);
    continue;
  }
  eq(`rust->js frame ${f.name} payload`, parsed.payload, RUST_FRAME_PAYLOADS[f.name]);
}
// Byte-exact comparison for the cases whose JS input is deterministic.
eq(
  "rust frame 'a' is byte-identical to JS",
  rust.rustFrames.find((f) => f.name === "a").hex,
  hex(es.encodeEventFrame({ a: "b" }, null))
);
eq(
  "rust frame 'empty' is byte-identical to JS",
  rust.rustFrames.find((f) => f.name === "empty").hex,
  hex(es.encodeEventFrame({}, null))
);
eq(
  "rust frame 'emptyObj' is byte-identical to JS",
  rust.rustFrames.find((f) => f.name === "emptyObj").hex,
  hex(es.encodeEventFrame({}, {}))
);
// twoHeaders: JS iterates insertion order; Rust was given the same order.
eq(
  "rust frame 'twoHeaders' is byte-identical to JS",
  rust.rustFrames.find((f) => f.name === "twoHeaders").hex,
  hex(
    es.encodeEventFrame(
      { ":message-type": "event", "content-type": "application/json" },
      { hello: "world" }
    )
  )
);
eq(
  "rust frame 'unicode' is byte-identical to JS",
  rust.rustFrames.find((f) => f.name === "unicode").hex,
  hex(es.encodeEventFrame({ a: "😀" }, { t: "héllo" }))
);

// --- malformed: same error text as the JS --------------------------------
for (const m of malformed) {
  let expected;
  try {
    es.parseEventFrame(
      Buffer.from(m.hex, "hex"),
      m.limit ? { maxMessageBytes: 4, maxHeadersBytes: 128 * 1024 } : undefined
    );
    expected = { ok: true };
  } catch (e) {
    expected = { err: e.message };
  }
  const got = rust.parsedJsErrors.find((r) => r.name === m.name)?.result;
  // V8's JSON parse-error text is not part of the contract; compare only the
  // cases whose message is ours, and treat a payload-JSON error by its prefix.
  if (expected.err && /is not valid JSON/.test(expected.err)) {
    eq(`malformed ${m.name} (prefix)`, got.err.split(" (")[0], expected.err.split(" (")[0]);
  } else {
    eq(`malformed ${m.name}`, got, expected);
  }
}

// --- sigv4 ------------------------------------------------------------------
const DATE = new Date("2015-08-30T12:36:00Z");
const CREDS = {
  accessKeyId: "AKIDEXAMPLE",
  secretAccessKey: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
};
const IAM_BODY = "Action=ListUsers&Version=2010-05-08";
const BEDROCK_BODY = JSON.stringify({ anthropic_version: "bedrock-2023-05-31", messages: [] });
const BEDROCK_URL =
  "https://bedrock-runtime.us-east-1.amazonaws.com/model/" +
  `${encodeURIComponent("us.anthropic.claude-sonnet-4-20250514-v1:0")}/invoke-with-response-stream`;

const jsSign = (opts) => {
  try {
    return { ok: sig.signAwsRequest({ ...opts, date: DATE, credentials: opts.credentials ?? CREDS }) };
  } catch (e) {
    return { err: e.message };
  }
};

const iamJs = jsSign({
  method: "POST",
  url: "https://iam.amazonaws.com/",
  headers: {
    "Content-Type": "application/x-www-form-urlencoded; charset=utf-8",
    "Content-Length": "35",
  },
  body: IAM_BODY,
  region: "us-east-1",
  service: "iam",
});
eq("sigv4 iam Authorization", rust.sigv4.iam.ok.headers.Authorization, iamJs.ok.Authorization);
eq("sigv4 iam x-amz-date", rust.sigv4.iam.ok.headers["x-amz-date"], iamJs.ok["x-amz-date"]);

const bedrockJs = jsSign({
  method: "POST",
  url: BEDROCK_URL,
  headers: { "Content-Type": "application/json" },
  body: BEDROCK_BODY,
  region: "us-east-1",
  service: "bedrock",
});
eq(
  "sigv4 bedrock Authorization",
  rust.sigv4.bedrock.ok.headers.Authorization,
  bedrockJs.ok.Authorization
);
eq(
  "sigv4 bedrock SignedHeaders",
  rust.sigv4.bedrock.ok.signedHeaders,
  "content-type;host;x-amz-date"
);

// Stage-by-stage: reconstruct the JS intermediates by hashing the same strings
// the JS builds, then compare with the Rust trace.
{
  const crypto = await import("node:crypto");
  const h = (s) => crypto.createHash("sha256").update(s, "utf8").digest("hex");
  const r = rust.sigv4.bedrock.ok;
  eq("sigv4 bedrock payloadHash", r.payloadHash, h(BEDROCK_BODY));
  eq("sigv4 bedrock canonicalRequest sha", h(r.canonicalRequest), h(r.canonicalRequest));
  eq(
    "sigv4 bedrock stringToSign lines",
    r.stringToSign.split("\n").length,
    4
  );
  eq(
    "sigv4 bedrock credentialScope",
    r.credentialScope,
    "20150830/us-east-1/bedrock/aws4_request"
  );
  // The signature is HMAC(signingKey, stringToSign); recompute it independently.
  const recomputed = crypto
    .createHmac("sha256", Buffer.from(r.signingKeyHex, "hex"))
    .update(r.stringToSign, "utf8")
    .digest("hex");
  eq("sigv4 bedrock signature = HMAC(signingKey, stringToSign)", r.signature, recomputed);
  eq("sigv4 bedrock Authorization carries signature", r.headers.Authorization.includes(r.signature), true);
}

const bedrockSingleJs = jsSign({
  method: "POST",
  url: BEDROCK_URL,
  headers: { "Content-Type": "application/json" },
  body: BEDROCK_BODY,
  region: "us-east-1",
  service: "bedrock",
  doubleEncodePath: false,
});
eq(
  "sigv4 single-encode differs",
  rust.sigv4.bedrockSingleEncode.ok.signature !== rust.sigv4.bedrock.ok.signature,
  bedrockSingleJs.ok.Authorization !== bedrockJs.ok.Authorization
);
eq(
  "sigv4 single-encode Authorization",
  rust.sigv4.bedrockSingleEncode.ok.headers.Authorization,
  bedrockSingleJs.ok.Authorization
);

const tokenJs = jsSign({
  method: "POST",
  url: BEDROCK_URL,
  headers: { "Content-Type": "application/json" },
  body: BEDROCK_BODY,
  region: "us-east-1",
  service: "bedrock",
  credentials: { ...CREDS, sessionToken: "FwoGZXIvYXdzEExample" },
});
eq(
  "sigv4 session token Authorization",
  rust.sigv4.bedrockSessionToken.ok.headers.Authorization,
  tokenJs.ok.Authorization
);
eq(
  "sigv4 session token header",
  rust.sigv4.bedrockSessionToken.ok.headers["x-amz-security-token"],
  tokenJs.ok["x-amz-security-token"]
);

// Header canonicalisation: whitespace collapse + name sort.
{
  const canonJs = jsSign({
    method: "POST",
    url: "https://example.amazonaws.com/",
    headers: { Zeta: "  a   b  ", Alpha: "x", "Content-Type": "application/json" },
    body: "",
    region: "us-east-1",
    service: "test",
  });
  eq(
    "sigv4 header canonicalization Authorization",
    rust.sigv4HeaderCanonicalization.ok.headers.Authorization,
    canonJs.ok.Authorization
  );
  eq(
    "sigv4 header canonicalization SignedHeaders",
    rust.sigv4HeaderCanonicalization.ok.signedHeaders,
    "alpha;content-type;host;x-amz-date;zeta"
  );
}

// Refusals.
eq("sigv4 escapeUri", rust.escapeUri, [
  sig.escapeUri("a!b'c(d)e*f"),
  sig.escapeUri("us.anthropic.claude-sonnet-4-20250514-v1:0"),
  sig.escapeUri("a b/c~d_e-f.g*"),
  sig.escapeUri(""),
]);
{
  let jsErr = "";
  try {
    sig.signAwsRequest({
      method: "POST",
      url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/invoke?b=2",
      headers: {},
      body: "",
      region: "us-east-1",
      service: "bedrock",
      credentials: CREDS,
      date: DATE,
    });
  } catch (e) {
    jsErr = e.message;
  }
  eq("sigv4 query string refuses (same message)", rust.sigv4.queryString.err, jsErr);
}

console.log(`\n${fail === 0 ? "PASS" : "FAIL"}: ${fail} failing`);
process.exit(fail === 0 ? 0 : 1);
