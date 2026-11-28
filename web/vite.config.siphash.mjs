// Rust `std::collections::hash_map::DefaultHasher` — SipHash-1-3 with zero keys —
// which SWC's `styled_jsx` crate uses for `jsx-<hash>`. Reimplemented so the SPA
// build keeps the class names the Next reference build produced.
const M = 0xffffffffffffffffn;
const rotl = (x, b) => ((x << BigInt(b)) | (x >> BigInt(64 - b))) & M;

function sipround(v) {
  v[0] = (v[0] + v[1]) & M; v[1] = rotl(v[1], 13); v[1] ^= v[0]; v[0] = rotl(v[0], 32);
  v[2] = (v[2] + v[3]) & M; v[3] = rotl(v[3], 16); v[3] ^= v[2];
  v[0] = (v[0] + v[3]) & M; v[3] = rotl(v[3], 21); v[3] ^= v[0];
  v[2] = (v[2] + v[1]) & M; v[1] = rotl(v[1], 17); v[1] ^= v[2]; v[2] = rotl(v[2], 32);
}

/** `DefaultHasher::new().write(bytes).finish()`. */
export function rustDefaultHash(bytes) {
  const v = [0x736f6d6570736575n, 0x646f72616e646f6dn, 0x6c7967656e657261n, 0x7465646279746573n];
  const len = bytes.length;
  let b = (BigInt(len) & 0xffn) << 56n;
  let i = 0;
  for (; i + 8 <= len; i += 8) {
    let m = 0n;
    for (let k = 7; k >= 0; k--) m = (m << 8n) | BigInt(bytes[i + k]);
    v[3] ^= m;
    sipround(v);
    v[0] ^= m;
  }
  for (let k = 0; i + k < len; k++) b |= BigInt(bytes[i + k]) << BigInt(8 * k);
  v[3] ^= b;
  sipround(v);
  v[0] ^= b;
  v[2] ^= 0xffn;
  sipround(v); sipround(v); sipround(v);
  return (v[0] ^ v[1] ^ v[2] ^ v[3]) & M;
}

const enc = new TextEncoder();
const hex = (n) => n.toString(16);

/** `styled_jsx::utils::hash_string`. */
export const hashString = (s) => hex(rustDefaultHash(enc.encode(s)));

/** `compute_class_names`: hash the css, then hash the resulting hex string. */
export const classHashForCss = (css) => hex(rustDefaultHash(enc.encode(hashString(css))));
