#!/usr/bin/env node
// Crosscheck for `grok-quota-frame-core` against the live
// `open-sse/services/usage/grokCliQuotaFrame.js`.
//
//   node tests/compat/grok-quota-frame-crosscheck.mjs
//
// Both exports are public in the source, so the module is imported as-is.
// Buffers are built with the module's own protobuf shape and the real captured
// timestamps from the unit suite, then handed to the Rust decoder as hex.
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const m = await import(path.join(REPO, "open-sse/services/usage/grokCliQuotaFrame.js"));

// --- encoders mirroring the protobuf shape the decoder reads ----------------
const varint = (value) => {
  let v = BigInt(value);
  const out = [];
  while (v >= 0x80n) {
    out.push(Number(v & 0x7fn) | 0x80);
    v >>= 7n;
  }
  out.push(Number(v));
  return Buffer.from(out);
};
const tag = (field, wire) => varint((BigInt(field) << 3n) | BigInt(wire));
const lenField = (field, bytes) =>
  Buffer.concat([tag(field, 2), varint(bytes.length), bytes]);
const varintField = (field, value) => Buffer.concat([tag(field, 0), varint(value)]);
const fixed32Field = (field, value) => {
  const b = Buffer.alloc(4);
  b.writeFloatLE(value, 0);
  return Buffer.concat([tag(field, 5), b]);
};
const fixed64Field = (field, value) => {
  const b = Buffer.alloc(8);
  b.writeDoubleLE(value, 0);
  return Buffer.concat([tag(field, 1), b]);
};
const frameData = (payload) => {
  const header = Buffer.alloc(5);
  header[0] = 0x00;
  header.writeUInt32BE(payload.length, 1);
  return Buffer.concat([header, payload]);
};
const frameTrailer = (flag = 0x80) => {
  const header = Buffer.alloc(5);
  header[0] = flag;
  header.writeUInt32BE(0, 1);
  return header;
};

const creditsInfo = ({ ratio, seconds = 0, nanos = 0, ratio64 } = {}) => {
  const parts = [];
  if (ratio !== undefined) parts.push(fixed32Field(1, ratio));
  if (ratio64 !== undefined) parts.push(fixed64Field(1, ratio64));
  const ts = Buffer.concat([varintField(1, seconds), varintField(2, nanos)]);
  parts.push(lenField(5, ts));
  return Buffer.concat(parts);
};
const topLevel = (info) => lenField(1, info);

const REAL = { seconds: 1784825940, nanos: 867850000 };

const BUFFERS = [
  // Framed, data + trailer.
  Buffer.concat([frameData(topLevel(creditsInfo({ ratio: 1.0, ...REAL }))), frameTrailer()]),
  // Framed, data only.
  frameData(topLevel(creditsInfo({ ratio: 0.5, ...REAL }))),
  // Unframed raw protobuf.
  topLevel(creditsInfo({ ratio: 0.75, ...REAL })),
  // Ratio above 1 caps percentUsed at 100.
  topLevel(creditsInfo({ ratio: 3.0, ...REAL })),
  // fixed64 double ratio.
  topLevel(creditsInfo({ ratio64: 0.25, ...REAL })),
  // Zero ratio.
  topLevel(creditsInfo({ ratio: 0, ...REAL })),
  // No ratio field at all → 0%.
  topLevel(Buffer.concat([lenField(5, Buffer.concat([varintField(1, 0), varintField(2, 0)]))])),
  // No reset timestamp.
  topLevel(fixed32Field(1, 0.5)),
  // Negative ratio → null.
  topLevel(fixed32Field(1, -1.0)),
  // Empty.
  Buffer.alloc(0),
  // Truncated frame: length runs past the buffer.
  Buffer.from([0x00, 0x00, 0x00, 0x01, 0x00]),
  // Bad flag.
  Buffer.from([0x02, 0x00, 0x00, 0x00, 0x00]),
  // Only a trailer, no data frame.
  frameTrailer(),
  // Repeated ratio field: the Map keeps the last (0.25).
  topLevel(Buffer.concat([fixed32Field(1, 0.5), fixed32Field(1, 0.25)])),
  // Truncated varint.
  Buffer.from([0x08, 0x80]),
  // No credits-info field at all.
  varintField(2, 1),
  // A ratio with the wrong wire type (varint) → null.
  topLevel(varintField(1, 1)),
  // Large nanos that round into the next second.
  topLevel(creditsInfo({ ratio: 0.5, seconds: 1784825940, nanos: 999_999_999 })),
  // An absurd timestamp → Date is invalid → resetAt null.
  topLevel(creditsInfo({ ratio: 0.5, seconds: 99_999_999_999_999, nanos: 0 })),
];

const cases = BUFFERS.map((buffer) => ({
  bufferHex: buffer.toString("hex"),
  // `null` fields the source returns must survive JSON round-tripping.
  expected: JSON.parse(JSON.stringify(m.decodeGrokCreditsFrame(buffer))),
}));

const HEADERS = [
  { offset: 0, bufferHex: frameData(Buffer.from([1, 2, 3])).toString("hex") },
  { offset: 0, bufferHex: frameTrailer().toString("hex") },
  { offset: 0, bufferHex: Buffer.from([0x00, 0x00, 0x00]).toString("hex") },
  { offset: 0, bufferHex: Buffer.from([0x02, 0x00, 0x00, 0x00, 0x00]).toString("hex") },
  { offset: 0, bufferHex: Buffer.from([0x00, 0x00, 0x00, 0x00, 0xff]).toString("hex") },
];

for (const header of HEADERS) {
  const buffer = Buffer.from(header.bufferHex, "hex");
  cases.push({
    bufferHex: header.bufferHex,
    offset: header.offset,
    kind: "header",
    expected: m.probeFrameHeader(buffer, header.offset),
  });
}

const rust = JSON.parse(
  execFileSync(
    "cargo",
    ["run", "-q", "-p", "grok-quota-frame-core", "--example", "emit_grok_quota_frame"],
    {
      cwd: path.join(REPO, "rust"),
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["pipe", "pipe", "inherit"],
      input: JSON.stringify(cases),
      env: { ...process.env, CARGO_TARGET_DIR: "/tmp/rt-target", CARGO_INCREMENTAL: "0" },
    }
  )
);

let fail = 0;
let checked = 0;
const eq = (name, rustValue, jsValue) => {
  checked++;
  const a = JSON.stringify(rustValue ?? null);
  const b = JSON.stringify(jsValue ?? null);
  if (a !== b) {
    fail++;
    console.log(`FAIL ${name}\n  js  : ${b.slice(0, 300)}\n  rust: ${a.slice(0, 300)}`);
  }
};

cases.forEach((c, i) => {
  eq(`${c.kind ?? "decode"} ${c.bufferHex.slice(0, 40)}`, rust.results[i], c.expected);
});

console.log(`${checked - fail}/${checked} checks passed`);
process.exit(fail ? 1 : 0);
