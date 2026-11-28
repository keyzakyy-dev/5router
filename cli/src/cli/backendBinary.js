// Resolves the Rust `server` binary the launcher spawns.
//
// Order:
//   1. FIVERROUTER_BACKEND_BIN      — explicit path, no download
//   2. <pkg>/app/bin/server         — shipped inside an npm package
//   3. <repo>/rust/target/{release,debug}/server — source checkout
//   4. ~/.5router/bin/server-<ver>  — downloaded once from the GitHub release
//
// Step 4 is what makes `npm install -g 5router && 5router` work: the binary is
// 28 MB per platform, too big to ship in one tarball for every OS, so the
// matching release asset is fetched on first start and cached under the data
// dir. The download is atomic (tmp + rename) and checksum-verified against the
// release's SHA256SUMS so a truncated or tampered file never gets executed.
const crypto = require("crypto");
const fs = require("fs");
const os = require("os");
const path = require("path");
const http = require("http");
const https = require("https");

const pkg = require("../../package.json");

const REPO = "keyzakyy-dev/5router";
const CACHE_TTL_MS = 24 * 60 * 60 * 1000;

const PLATFORM_ASSETS = {
  "linux-x64": "5router-server-linux-x64",
  "linux-arm64": "5router-server-linux-arm64",
  "darwin-x64": "5router-server-darwin-x64",
  "darwin-arm64": "5router-server-darwin-arm64",
  "win32-x64": "5router-server-windows-x64.exe",
};

function assetName() {
  return PLATFORM_ASSETS[`${process.platform}-${process.arch}`] || null;
}

function dataDir() {
  if (process.env.FIVERROUTER_DATA_DIR) return process.env.FIVERROUTER_DATA_DIR;
  if (process.env.DATA_DIR) return process.env.DATA_DIR;
  return process.platform === "win32"
    ? path.join(process.env.APPDATA || os.homedir(), "5router")
    : path.join(os.homedir(), ".5router");
}

function isFile(p) {
  try { return fs.statSync(p).isFile(); } catch { return false; }
}

function sha256File(file) {
  return crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
}

// Small synchronous GET: SHA256SUMS is a few hundred bytes, and staying
// synchronous keeps the launcher's bootstrap free of an async refactor.
// `http` is only reachable through FIVERROUTER_RELEASE_BASE (a mirror or a test);
// the default release URL is https.
function clientFor(url) {
  return url.startsWith("http://") ? http : https;
}

function fetchText(url, timeoutSec = 20) {
  return new Promise((resolve, reject) => {
    const req = clientFor(url).get(url, { headers: { "user-agent": `5router/${pkg.version}` } }, (res) => {
      if (res.statusCode !== 200) {
        res.resume();
        return reject(new Error(`HTTP ${res.statusCode} for ${url}`));
      }
      let body = "";
      res.setEncoding("utf8");
      res.on("data", (c) => { body += c; });
      res.on("end", () => resolve(body));
    });
    req.setTimeout(timeoutSec * 1000, () => req.destroy(new Error("timeout")));
    req.on("error", reject);
  });
}

function download(url, dest, timeoutSec = 300) {
  return new Promise((resolve, reject) => {
    const tmp = `${dest}.${process.pid}.tmp`;
    const file = fs.createWriteStream(tmp);
    const fail = (err) => {
      file.destroy();
      try { fs.rmSync(tmp, { force: true }); } catch { /* best effort */ }
      reject(err);
    };
    const req = clientFor(url).get(url, { headers: { "user-agent": `5router/${pkg.version}` } }, (res) => {
      if (res.statusCode !== 200) {
        res.resume();
        return fail(new Error(`HTTP ${res.statusCode} for ${url}`));
      }
      res.pipe(file);
      file.on("finish", () => {
        file.close(() => {
          try {
            if (process.platform !== "win32") fs.chmodSync(tmp, 0o755);
            fs.renameSync(tmp, dest);
            resolve(dest);
          } catch (err) { fail(err); }
        });
      });
    });
    req.setTimeout(timeoutSec * 1000, () => req.destroy(new Error("timeout")));
    req.on("error", fail);
  });
}

/// Parsed `<sha256>  <filename>` lines from the release's SHA256SUMS.
function parseSums(text) {
  const out = new Map();
  for (const line of text.split("\n")) {
    const m = line.trim().match(/^([0-9a-f]{64})\s+\*?(.+)$/i);
    if (m) out.set(m[2].trim(), m[1].toLowerCase());
  }
  return out;
}

/// Download (or reuse) the platform binary. Returns its path.
async function ensureBackendBinary({ log = () => {} } = {}) {
  const asset = assetName();
  if (!asset) {
    throw new Error(
      `No 5Router build for ${process.platform}-${process.arch}. ` +
      "Build from source instead: cargo build --release -p server, then set FIVERROUTER_BACKEND_BIN."
    );
  }

  const dir = path.join(dataDir(), "bin");
  const cached = path.join(dir, `server-${pkg.version}${process.platform === "win32" ? ".exe" : ""}`);
  if (isFile(cached)) return cached;

  fs.mkdirSync(dir, { recursive: true });
  // FIVERROUTER_RELEASE_BASE lets a mirror (or a test) serve the assets instead
  // of github.com; the path layout after it is identical.
  const base = (process.env.FIVERROUTER_RELEASE_BASE
    || `https://github.com/${REPO}/releases/download/cli-v${pkg.version}`).replace(/\/+$/, "");

  log(`⏳ Downloading the 5Router backend for ${process.platform}-${process.arch}...`);
  const sums = parseSums(await fetchText(`${base}/SHA256SUMS`));
  const expected = sums.get(asset);
  if (!expected) throw new Error(`SHA256SUMS in release cli-v${pkg.version} has no entry for ${asset}`);

  await download(`${base}/${asset}`, cached);
  const actual = sha256File(cached);
  if (actual !== expected) {
    try { fs.rmSync(cached, { force: true }); } catch { /* best effort */ }
    throw new Error(`checksum mismatch for ${asset}: expected ${expected.slice(0, 12)}…, got ${actual.slice(0, 12)}…`);
  }
  log("✅ Backend ready");
  return cached;
}

/// Where a source checkout keeps its locally built binary, if any.
function localBuildCandidates() {
  const repoRoot = path.join(__dirname, "..", "..", "..");
  const exe = process.platform === "win32" ? "server.exe" : "server";
  return [
    path.join(repoRoot, "rust", "target", "release", exe),
    path.join(repoRoot, "rust", "target", "debug", exe),
  ];
}

/// Best-effort re-download check: the cached binary is per version, so a new
/// release lands in a new path automatically; nothing to prune here.
function pruneStaleCache() {
  const dir = path.join(dataDir(), "bin");
  let entries;
  try { entries = fs.readdirSync(dir); } catch { return; }
  const keep = `server-${pkg.version}${process.platform === "win32" ? ".exe" : ""}`;
  for (const name of entries) {
    if (name.startsWith("server-") && name !== keep) {
      try { fs.rmSync(path.join(dir, name), { force: true }); } catch { /* best effort */ }
    }
  }
}

module.exports = {
  assetName,
  ensureBackendBinary,
  localBuildCandidates,
  pruneStaleCache,
  isFile,
  CACHE_TTL_MS,
};
