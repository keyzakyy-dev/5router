// User-writable runtime dir for the optional system tray (`systray2`).
//
// `~/.5router/runtime` — never the stock 9Router's `~/.9router`, which this
// launcher must not touch. Kept user-writable so a Windows `npm i -g` update
// never hits EBUSY on a locked native module.
//
// The database is no longer a Node module: the Rust backend links `rusqlite`
// (bundled SQLite) into the binary, so nothing here installs a SQLite engine.
const { spawnSync } = require("child_process");
const fs = require("fs");
const os = require("os");
const path = require("path");

function getDataDir() {
  if (process.env.FIVEROUTER_DATA_DIR) return process.env.FIVEROUTER_DATA_DIR;
  if (process.env.DATA_DIR) return process.env.DATA_DIR;
  return process.platform === "win32"
    ? path.join(process.env.APPDATA || os.homedir(), "5router")
    : path.join(os.homedir(), ".5router");
}

function getRuntimeDir() {
  return path.join(getDataDir(), "runtime");
}

function getRuntimeNodeModules() {
  return path.join(getRuntimeDir(), "node_modules");
}

function ensureRuntimeDir() {
  const dir = getRuntimeDir();
  if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });

  const pkgPath = path.join(dir, "package.json");
  if (!fs.existsSync(pkgPath)) {
    fs.writeFileSync(pkgPath, JSON.stringify({
      name: "5router-runtime",
      version: "1.0.0",
      private: true,
      description: "User-writable runtime deps for 5Router (system tray)",
    }, null, 2));
  }
  return dir;
}

// Extract a short, user-friendly reason from npm stderr.
function summarizeNpmError(stderr = "") {
  const text = String(stderr);
  if (/ENOTFOUND|ETIMEDOUT|EAI_AGAIN|network|getaddrinfo/i.test(text)) return "No internet connection or registry unreachable";
  if (/EACCES|EPERM|permission denied/i.test(text)) return "Permission denied (check folder permissions)";
  if (/ENOSPC|no space/i.test(text)) return "Not enough disk space";
  if (/node-gyp|gyp ERR|python|MSBuild|Visual Studio|Xcode/i.test(text)) return "Missing build tools (Xcode CLT / Python / VS Build Tools)";
  if (/ETARGET|version.*not found/i.test(text)) return "Package version not found on registry";
  const m = text.match(/npm ERR! (.+)/);
  if (m) return m[1].slice(0, 200);
  const lastLine = text.trim().split(/\r?\n/).filter(Boolean).pop();
  return lastLine ? lastLine.slice(0, 200) : "Unknown error";
}

function runNpmInstall({ cwd, pkgs, extraArgs = [], timeout = 180000 }) {
  // Global npm lifecycle hooks inherit npm_config_global=true; cwd alone cannot override it.
  const args = ["install", ...pkgs, "--global=false", "--no-audit", "--no-fund", "--prefer-online", ...extraArgs];
  const npmCmd = process.platform === "win32" ? "npm.cmd" : "npm";
  const res = spawnSync(npmCmd, args, {
    cwd,
    stdio: ["ignore", "pipe", "pipe"],
    timeout,
    shell: process.platform === "win32",
    encoding: "utf8",
  });
  return { ok: res.status === 0, code: res.status, stderr: res.stderr || "", stdout: res.stdout || "" };
}

module.exports = {
  getDataDir,
  getRuntimeDir,
  getRuntimeNodeModules,
  ensureRuntimeDir,
  runNpmInstall,
  summarizeNpmError,
};
