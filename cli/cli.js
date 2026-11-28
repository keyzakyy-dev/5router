#!/usr/bin/env node

const { spawn, exec, execSync, execFileSync } = require("child_process");
const path = require("path");
const fs = require("fs");
const https = require("https");
const net = require("net");
const os = require("os");

// Poll until the server accepts TCP connections on port, or timeout — avoids blind fixed waits.
function waitServerReady(port, { timeoutMs = 15000, intervalMs = 150 } = {}) {
  const deadline = Date.now() + timeoutMs;
  return new Promise((resolve) => {
    const tryConnect = () => {
      const socket = net.connect({ host: "127.0.0.1", port }, () => {
        socket.destroy();
        resolve(true);
      });
      socket.on("error", () => {
        socket.destroy();
        if (Date.now() >= deadline) return resolve(false);
        setTimeout(tryConnect, intervalMs);
      });
    };
    tryConnect();
  });
}

// Native spinner - no external dependency
function createSpinner(text) {
  const frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
  let i = 0;
  let interval = null;
  let currentText = text;
  return {
    start() {
      if (process.stdout.isTTY) {
        process.stdout.write(`\r${frames[0]} ${currentText}`);
        interval = setInterval(() => {
          process.stdout.write(`\r${frames[i++ % frames.length]} ${currentText}`);
        }, 80);
      }
      return this;
    },
    stop() {
      if (interval) {
        clearInterval(interval);
        interval = null;
      }
      if (process.stdout.isTTY) {
        process.stdout.write("\r\x1b[K");
      }
    },
    succeed(msg) {
      this.stop();
      console.log(`✅ ${msg}`);
    },
    fail(msg) {
      this.stop();
      console.log(`❌ ${msg}`);
    }
  };
}

const pkg = require("./package.json");
const {
  getPidFilePath,
  writePidRecord,
  readPidRecord,
  removePidRecordIfOwner,
  stopRecordedInstance,
  isPortInUse,
  waitForPortFree,
  waitForPidsExit,
} = require("./src/cli/utils/launcherProcess");
const { ensureTrayRuntime } = require("./hooks/trayRuntime");
const args = process.argv.slice(2);

// --- 5Router ---------------------------------------------------------------
// This checkout is 5Router. It runs beside the stock 9Router (port 20128,
// ~/.9router) and must never read, write or stop anything that belongs to it.
// Its own data dir holds the SQLite DB, launcher.pid and tray runtime deps.
// `FIVEROUTER_DATA_DIR` overrides it. The generic `DATA_DIR` is deliberately
// NOT inherited: a shell variable exported for the stock app would otherwise
// silently merge the two databases.
const DEFAULT_REBRAND_DIR = process.platform === "win32" ? "5router" : ".5router";

// Get app data dir (5Router's own, isolated from the stock app's ~/.9router)
function getAppDataDir() {
  if (process.env.FIVEROUTER_DATA_DIR) return process.env.FIVEROUTER_DATA_DIR;
  return process.platform === "win32"
    ? path.join(process.env.APPDATA || "", DEFAULT_REBRAND_DIR)
    : path.join(os.homedir(), DEFAULT_REBRAND_DIR);
}
const DATA_DIR = getAppDataDir();
// Read by the runtime self-heal hooks and passed to the server child.
process.env.DATA_DIR = DATA_DIR;

// One-time carry-over from the previous rebrand directory (`~/.9router-rebrand`).
// Additive and non-destructive: files are copied only into a `~/.5router` that
// holds no database yet, the source is left exactly as it was, and the DB is
// copied through SQLite's own backup API so a live WAL is consistent.
// `FIVEROUTER_SKIP_MIGRATE=1` opts out.
function migrateLegacyRebrandDir() {
  if (process.env.FIVEROUTER_SKIP_MIGRATE === "1") return;
  if (process.env.FIVEROUTER_DATA_DIR) return; // a caller-chosen dir is not ours to seed
  const legacy = process.platform === "win32"
    ? path.join(process.env.APPDATA || "", "9router-rebrand")
    : path.join(os.homedir(), ".9router-rebrand");
  const legacyDb = path.join(legacy, "db", "data.sqlite");
  const newDb = path.join(DATA_DIR, "db", "data.sqlite");
  if (!fs.existsSync(legacyDb) || fs.existsSync(newDb)) return;
  try {
    fs.mkdirSync(path.dirname(newDb), { recursive: true });
    // Small identity files first; `jwt-secret` keeps sessions working.
    for (const name of ["jwt-secret", "machine-id"]) {
      const src = path.join(legacy, name);
      if (fs.existsSync(src) && !fs.existsSync(path.join(DATA_DIR, name))) {
        fs.copyFileSync(src, path.join(DATA_DIR, name));
      }
    }
    // Online backup: `VACUUM INTO` writes one consistent file and never
    // touches the source. Run in a child so a Node without `node:sqlite`
    // (older than 22.5) degrades to the warning below instead of crashing.
    execFileSync(process.execPath, [
      "-e",
      `const { DatabaseSync } = require("node:sqlite");\n` +
        `const src = new DatabaseSync(${JSON.stringify(legacyDb)}, { readOnly: true });\n` +
        `src.prepare("VACUUM INTO ?").run(${JSON.stringify(newDb)});\n` +
        `src.close();`,
    ], { stdio: "ignore", timeout: 30000 });
    console.log(`📦 Carried 5Router data over from ${legacy} (source left untouched)`);
  } catch (err) {
    // A failed carry-over must not block startup: the new dir simply starts empty.
    console.error(`⚠️  Could not copy ${legacy} → ${DATA_DIR}: ${err?.message || err}`);
  }
}
migrateLegacyRebrandDir();
// autostart.js keys its desktop/plist entry off this, so the rebrand can never
// overwrite the stock app's ~/.config/autostart/9router.desktop.
process.env.FIVEROUTER_APP_NAME = "5router";

// The launcher starts the Rust front door — never the old Next server.
//   1. FIVERROUTER_BACKEND_BIN — explicit path
//   2. <pkg>/app/bin/server   — packaged
//   3. <repo>/rust/target/{release,debug}/server — source checkout
//   4. ~/.5router/bin/server-<version> — downloaded from the GitHub release
const PACKAGED_APP_DIR = path.join(__dirname, "app");
const PACKAGED_BACKEND = path.join(PACKAGED_APP_DIR, "bin", process.platform === "win32" ? "server.exe" : "server");
const backendBinary = require("./src/cli/backendBinary");

// Resolved in `main()`, not at module load: a global install has to fetch the
// binary first, and that is async. Every later read of `backendBin` sees the
// same path this sets.
let backendBin = null;
let backendCwd = null;

async function resolveBackendBin() {
  // npm-installed platform package first: that is the 9router-equivalent path,
  // where the binary is already on disk and the first start needs no network.
  const bundled = backendBinary.packagedBinary();
  const existing = [
    process.env.FIVERROUTER_BACKEND_BIN,
    bundled,
    PACKAGED_BACKEND,
    ...backendBinary.localBuildCandidates(),
  ].filter(Boolean).find(backendBinary.isFile);

  if (existing) {
    backendBin = existing;
    // A packaged binary (its own app/bin, or an @5router/<platform> package)
    // means this is an installed 5router: the SPA is in <pkg>/app/web.
    const packaged = existing === PACKAGED_BACKEND || existing === bundled;
    backendCwd = packaged ? PACKAGED_APP_DIR : path.join(__dirname, "..");
    return;
  }

  let downloadError = null;
  try {
    backendBinary.pruneStaleCache();
    backendBin = await backendBinary.ensureBackendBinary({
      log: (line) => { if (process.stdout.isTTY || process.env.DEBUG) console.log(line); },
    });
    backendCwd = PACKAGED_APP_DIR;
    return;
  } catch (err) {
    downloadError = err;
  }

  const repoRoot = path.join(__dirname, "..");
  const hasSource = (() => {
    try { return fs.statSync(path.join(repoRoot, "rust", "Cargo.toml")).isFile(); } catch { return false; }
  })();
  console.error("Error: could not obtain the 5Router backend binary.");
  if (downloadError) console.error(`  Download failed: ${downloadError.message}`);
  if (hasSource) {
    console.error("This is a source checkout. Build it first:");
    console.error("  cd \"" + path.join(repoRoot, "rust") + "\" && cargo build --release -p server");
    console.error("  (then rebuild the SPA: npm --prefix \"" + path.join(repoRoot, "web") + "\" install && npm run build)");
  }
  if (!backendBinary.assetName()) {
    console.error(`  No prebuilt binary exists for ${process.platform}-${process.arch}.`);
  }
  console.error("Or point at an existing binary: FIVERROUTER_BACKEND_BIN=/path/to/server 5router");
  process.exit(1);
}

// Built SPA to serve, if this checkout has one. `SPA_DIR` wins; without any
// directory the server stays API-only, which is the documented behaviour.
const spaDir = (() => {
  // `FIVEROUTER_WEB_DIST` is the documented switch; the generic `SPA_DIR`
  // stays as a fallback for existing scripts.
  if (process.env.FIVEROUTER_WEB_DIST) return process.env.FIVEROUTER_WEB_DIST;
  if (process.env.SPA_DIR) return process.env.SPA_DIR;
  const candidates = [
    process.env.FIVEROUTER_WEB_DIST,
    path.join(PACKAGED_APP_DIR, "web"),
    path.join(__dirname, "..", "web", "dist"),
  ].filter(Boolean);
  for (const dir of candidates) {
    try { if (fs.statSync(path.join(dir, "index.html")).isFile()) return dir; } catch { /* next */ }
  }
  return null;
})();

// Subcommands (`5router xai video …`) run against an already-running gateway
// and bypass the launcher flow (no runtime self-heal, no server spawn).
if (args[0] === "xai" && args[1] === "video") {
  const { run } = require("./src/cli/commands/xaiVideo");
  run(args.slice(2))
    .then((code) => process.exit(code))
    .catch((err) => {
      console.error(`❌ ${err?.message || err}`);
      process.exit(1);
    });
  return;
}

// `5router connect <url>` configures local CLI tools against a remote server, and
// `5router show` prints what they're currently set to — no local server, no
// runtime deps. Usable via `npx 5router …`.
if (args[0] === "connect" || args[0] === "show") {
  const { run } = require(args[0] === "show" ? "./src/cli/commands/show" : "./src/cli/commands/connect");
  run(args.slice(1))
    .then((code) => process.exit(code))
    .catch((err) => {
      console.error(`❌ ${err?.message || err}`);
      process.exit(1);
    });
  return;
}

// Self-heal tray runtime (systray for macOS/Linux only). Windows skipped.
try { ensureTrayRuntime({ silent: true }); } catch {}

// Configuration constants
const APP_NAME = pkg.name; // Use from package.json
const INSTALL_CMD_LATEST = `npm i -g ${APP_NAME}@latest --prefer-online`;

const DEFAULT_PORT = 60606;
// Loopback by default: the Rust server binds 127.0.0.1 unless HOSTNAME says
// otherwise (see rust/crates/server/src/config.rs). `--host` still overrides.
const DEFAULT_HOST = "127.0.0.1";

// First non-internal IPv4 — the address remote peers actually reach when bound to 0.0.0.0.
function getLanIp() {
  for (const ifaces of Object.values(os.networkInterfaces())) {
    for (const i of ifaces || []) {
      if (i.family === "IPv4" && !i.internal) return i.address;
    }
  }
  return null;
}

// Local URL stays "localhost"; warn separately when bound to all interfaces (network-exposed).
function getDisplayHost() {
  return host === DEFAULT_HOST ? "localhost" : host;
}
const MAX_PORT_ATTEMPTS = 10;
// Upper bounds for waiting on killed processes / a released port. Both waits
// return as soon as the condition holds, so the common case costs nothing.
const PROCESS_EXIT_WAIT_MS = 1000;
const PORT_RELEASE_WAIT_MS = 3000;
// Parse arguments
let port = DEFAULT_PORT;
let host = DEFAULT_HOST;
let noBrowser = false;
let skipUpdate = false;
let showLog = false;
let trayMode = false;

for (let i = 0; i < args.length; i++) {
  if (args[i] === "--port" || args[i] === "-p") {
    port = parseInt(args[i + 1], 10) || DEFAULT_PORT;
    i++;
  } else if (args[i] === "--host" || args[i] === "-H") {
    host = args[i + 1] || DEFAULT_HOST;
    i++;
  } else if (args[i] === "--no-browser" || args[i] === "-n") {
    noBrowser = true;
  } else if (args[i] === "--log" || args[i] === "-l") {
    showLog = true;
  } else if (args[i] === "--skip-update") {
    skipUpdate = true;
  } else if (args[i] === "--tray" || args[i] === "-t") {
    trayMode = true;
    process.env.TRAY_MODE = "1";
  } else if (args[i] === "--help" || args[i] === "-h") {
    console.log(`
Usage: ${APP_NAME} [options]

Options:
  -p, --port <port>   Port to run the server (default: ${DEFAULT_PORT})
  -H, --host <host>   Host to bind (default: ${DEFAULT_HOST})
  -n, --no-browser    Don't open browser automatically
  -l, --log           Show server logs (default: hidden)
  -t, --tray          Run in system tray mode (background)
  --skip-update       Skip auto-update check
  -h, --help          Show this help message
  -v, --version       Show version

Commands:
  connect <server-url> Configure Claude Code for a remote 5router server
                      (npx 5router connect http://host:60606 — no install needed)
  show [tool…]        Show each CLI tool's current 5router config and models
                      (e.g. 5router show claude)
  xai video --prompt "..." --output video.mp4
                      Generate a Grok Imagine video via the running gateway
                      (see: ${APP_NAME} xai video --help)
`);
    process.exit(0);
  } else if (args[i] === "--version" || args[i] === "-v") {
    console.log(pkg.version);
    process.exit(0);
  }
}

// Auto-relaunch after update: detached process has no TTY → fallback to tray
if (skipUpdate && !trayMode && !process.stdin.isTTY) {
  trayMode = true;
  process.env.TRAY_MODE = "1";
}

// Always use Node.js runtime with absolute path
const RUNTIME = process.execPath;

// Compare semver versions: returns 1 if a > b, -1 if a < b, 0 if equal
function compareVersions(a, b) {
  const partsA = a.split(".").map(Number);
  const partsB = b.split(".").map(Number);
  for (let i = 0; i < 3; i++) {
    if (partsA[i] > partsB[i]) return 1;
    if (partsA[i] < partsB[i]) return -1;
  }
  return 0;
}

// Kill PID from file (best-effort, removes file after)
function killByPidFile(pidFile) {
  try {
    if (!fs.existsSync(pidFile)) return;
    const pid = parseInt(fs.readFileSync(pidFile, "utf8").trim(), 10);
    if (!pid) return;
    try {
      if (process.platform === "win32") {
        execSync(`taskkill /F /T /PID ${pid}`, { stdio: "ignore", windowsHide: true, timeout: 3000 });
      } else {
        process.kill(pid, "SIGKILL");
      }
    } catch { }
    try { fs.unlinkSync(pidFile); } catch { }
  } catch { }
}

// Kill tunnel processes (cloudflared/tailscale) by their PID files
function killTunnelByPidFile() {
  const tunnelDir = path.join(getAppDataDir(), "tunnel");
  killByPidFile(path.join(tunnelDir, "cloudflared.pid"));
  killByPidFile(path.join(tunnelDir, "tailscale.pid"));
}

// Kill cloudflared whose --url targets this app's port (covers stale PID file case).
// Runs the process scan asynchronously so it never blocks launcher startup.
function killCloudflaredByAppPort(appPort) {
  if (!appPort) return;
  const portMatchers = [`localhost:${appPort}`, `127.0.0.1:${appPort}`];
  const isWin = process.platform === "win32";
  const scanCmd = isWin
    ? `powershell -NonInteractive -WindowStyle Hidden -Command "Get-WmiObject Win32_Process -Filter 'Name=\\"cloudflared.exe\\"' | Select-Object ProcessId,CommandLine | ConvertTo-Csv -NoTypeInformation"`
    : "ps -eo pid,command 2>/dev/null";
  exec(scanCmd, { encoding: "utf8", windowsHide: true, timeout: 5000 }, (err, output) => {
    if (err || !output) return;
    const pids = [];
    const lines = isWin ? output.split("\n").slice(1) : output.split("\n");
    lines.forEach(line => {
      if (!portMatchers.some(m => line.includes(m))) return;
      if (isWin) {
        const match = line.match(/^"(\d+)"/);
        if (match) pids.push(Number(match[1]));
      } else if (line.includes("cloudflared")) {
        const pid = Number(line.trim().split(/\s+/)[0]);
        if (Number.isSafeInteger(pid) && pid > 0) pids.push(pid);
      }
    });
    pids.forEach(pid => {
      try {
        if (isWin) execSync(`taskkill /F /T /PID ${pid}`, { stdio: "ignore", windowsHide: true, timeout: 3000 });
        else process.kill(pid, "SIGKILL");
      } catch { }
    });
  });
}

// Kill this rebrand's own launcher processes. Deliberately narrow: the stock
// 9Router runs the same `cli.js` name, so the scan matches our own script path
// (or our data dir) and nothing else — pattern-matching "9router" here would
// terminate the user's running stock install.
function killAllAppProcesses() {
  return new Promise((resolve) => {
    try {
      if (process.platform === "win32") {
        // Addressed by port, not by name. 60606 is this app's alone.
        resolve();
        return;
      }
      let out = "";
      try { out = execSync("ps -eo pid=,args= 2>/dev/null", { encoding: "utf8", timeout: 5000 }); } catch { resolve(); return; }
      const selfCli = path.resolve(__filename);
      const pids = [];
      for (const line of out.split("\n")) {
        if (!line.includes(selfCli) && !line.includes(backendBin)) continue;
        const pid = Number(line.trim().split(/\s+/)[0]);
        if (pid && pid !== process.pid) pids.push(pid);
      }
      for (const pid of pids) { try { process.kill(pid, "SIGKILL"); } catch { /* gone */ } }
      // Wait for processes to terminate — returns as soon as they are gone.
      waitForPidsExit(pids, { timeoutMs: PROCESS_EXIT_WAIT_MS }).then(() => resolve());
    } catch (err) {
      // Silent fail - continue anyway
      resolve();
    }
  });
}

// Sleep helper using SharedArrayBuffer wait (sync, no busy-loop)
function sleepSync(ms) {
  try { Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, ms); } catch { /* ignore */ }
}

// Wait until process dies or timeout reached
function waitForExit(pid, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try { process.kill(pid, 0); } catch { return true; }
    sleepSync(100);
  }
  return false;
}

// Kill MIT server by PID file (runs privileged, needs special handling)
// Sends SIGTERM first so MIT can clean up host entries before dying.
function killProxyByPidFile() {
  try {
    const pidFile = path.join(getAppDataDir(), "mitm", ".mitm.pid");
    if (!fs.existsSync(pidFile)) return;
    const pid = parseInt(fs.readFileSync(pidFile, "utf8").trim(), 10);
    if (!pid) return;

    if (process.platform === "win32") {
      // Graceful first (lets server cleanup hosts), then force
      try { execSync(`taskkill /T /PID ${pid}`, { stdio: "ignore", windowsHide: true, timeout: 2000 }); } catch { }
      if (!waitForExit(pid, 1500)) {
        try { execSync(`taskkill /F /T /PID ${pid}`, { stdio: "ignore", windowsHide: true, timeout: 3000 }); } catch { }
      }
      // Last-resort: PowerShell Stop-Process (sometimes succeeds where taskkill fails on admin processes)
      if (!waitForExit(pid, 500)) {
        try { execSync(`powershell -NonInteractive -WindowStyle Hidden -Command "Stop-Process -Id ${pid} -Force"`, { stdio: "ignore", windowsHide: true, timeout: 3000 }); } catch { }
      }
    } else {
      // SIGTERM via cached sudo token first
      try { execSync(`sudo -n kill -TERM ${pid} 2>/dev/null`, { stdio: "ignore", timeout: 2000 }); }
      catch { try { process.kill(pid, "SIGTERM"); } catch { } }
      if (!waitForExit(pid, 1500)) {
        try { execSync(`sudo -n kill -9 ${pid} 2>/dev/null`, { stdio: "ignore", timeout: 2000 }); }
        catch { try { process.kill(pid, "SIGKILL"); } catch { } }
      }
    }
    try { fs.unlinkSync(pidFile); } catch { }
  } catch { }
}

// Kill any process on specific port
function killProcessOnPort(port) {
  return new Promise((resolve) => {
    try {
      const platform = process.platform;
      let pid;

      if (platform === "win32") {
        try {
          const output = execSync(`netstat -ano | findstr :${port}`, {
            encoding: 'utf8',
            shell: true,
            windowsHide: true,
            timeout: 5000
          }).trim();
          const lines = output.split('\n').filter(l => l.includes('LISTENING'));
          if (lines.length > 0) {
            pid = lines[0].trim().split(/\s+/).pop();
            execSync(`taskkill /F /PID ${pid} 2>nul`, { stdio: 'ignore', shell: true, windowsHide: true, timeout: 3000 });
          }
        } catch (e) {
          // Port is free or error
        }
      } else {
        // macOS/Linux
        try {
          const pidOutput = execSync(`lsof -ti:${port}`, {
            encoding: 'utf8',
            stdio: ['pipe', 'pipe', 'ignore']
          }).trim();
          if (pidOutput) {
            pid = pidOutput.split('\n')[0];
            execSync(`kill -9 ${pid} 2>/dev/null`, { stdio: 'ignore', timeout: 3000 });
          }
        } catch (e) {
          // Port is free or error
        }
      }

      // Wait for the port only when something was killed; return once it is free.
      if (pid) waitForPortFree(port, { timeoutMs: PORT_RELEASE_WAIT_MS }).then(() => resolve());
      else resolve();
    } catch (err) {
      // Silent fail - continue anyway
      resolve();
    }
  });
}


// Detect if running in restricted environment (Codespaces, Docker)
function isRestrictedEnvironment() {
  // Check for Codespaces
  if (process.env.CODESPACES === "true" || process.env.GITHUB_CODESPACES_PORT_FORWARDING_DOMAIN) {
    return "GitHub Codespaces";
  }

  // Check for Docker
  if (fs.existsSync("/.dockerenv") || (fs.existsSync("/proc/1/cgroup") && fs.readFileSync("/proc/1/cgroup", "utf8").includes("docker"))) {
    return "Docker";
  }

  return null;
}

// Check if new version available, return latest version or null
function checkForUpdate() {
  return new Promise((resolve) => {
    if (skipUpdate) {
      resolve(null);
      return;
    }

    // Silent: runs in parallel with server startup, whose spinner owns the line.
    let resolved = false;

    const safetyTimeout = setTimeout(() => {
      if (!resolved) {
        resolved = true;
        resolve(null);
      }
    }, 8000);

    const done = (version) => {
      if (resolved) return;
      resolved = true;
      clearTimeout(safetyTimeout);
      resolve(version);
    };

    const req = https.get(`https://registry.npmjs.org/${pkg.name}/latest`, { timeout: 3000 }, (res) => {
      let data = "";
      res.on("data", chunk => data += chunk);
      res.on("end", () => {
        try {
          const latest = JSON.parse(data);
          if (latest.version && compareVersions(latest.version, pkg.version) > 0) {
            done(latest.version);
          } else {
            done(null);
          }
        } catch (e) {
          done(null);
        }
      });
    });

    req.on("error", () => done(null));
    req.on("timeout", () => { req.destroy(); done(null); });
  });
}

// Open browser
function openBrowser(url) {
  const platform = process.platform;
  let cmd;

  if (platform === "darwin") {
    cmd = `open "${url}"`;
  } else if (platform === "win32") {
    cmd = `start "" "${url}"`;
  } else {
    cmd = `xdg-open "${url}"`;
  }

  exec(cmd, { windowsHide: true }, (err) => {
    if (err) {
      console.log(`Open browser manually: ${url}`);
    }
  });
}

const launcherPidFile = getPidFilePath(DATA_DIR);

// Rebrand processes, identified by the absolute path of our own Rust binary or
// of this script. Both are unique to this checkout, so the stock 9Router — which
// runs the globally installed `9router/cli.js` and `next-server` — can never
// match. Pattern-matching the package name "9router" here would.
function findRebrandProcesses() {
  if (process.platform === "win32") return [];
  let out = "";
  try { out = execSync("ps -eo pid=,args= 2>/dev/null", { encoding: "utf8", timeout: 5000 }); } catch { return []; }
  const markers = [backendBin, path.resolve(__filename)];
  const pids = [];
  for (const line of out.split("\n")) {
    if (!markers.some((m) => line.includes(m))) continue;
    const pid = Number(line.trim().split(/\s+/)[0]);
    if (pid && pid !== process.pid) pids.push(pid);
  }
  return pids;
}

// Stop the previous rebrand instance by its PID record (fast path). Falling
// back to a process scan is scoped to our own binary + data dir — the generic
// "kill everything that looks like 9router" scan would take the stock app down.
async function stopPreviousInstance(appPort) {
  // MITM + tunnel run on separate ports/processes — killing them doesn't free the
  // app port, so keep them off the critical path.
  // Server-side MITM manager has stale-lock recovery and starts deferred (~3s).
  setImmediate(() => {
    try { killProxyByPidFile(); } catch {}
    try { killTunnelByPidFile(); } catch {}
    try { killCloudflaredByAppPort(appPort); } catch {}
  });

  const killed = stopRecordedInstance(readPidRecord(launcherPidFile));
  try { fs.unlinkSync(launcherPidFile); } catch { }
  if (killed.length > 0) await waitForPidsExit(killed, { timeoutMs: PROCESS_EXIT_WAIT_MS });

  if (!(await isPortInUse(appPort))) return;
  const own = findRebrandProcesses();
  for (const pid of own) { try { process.kill(pid, "SIGKILL"); } catch { /* gone */ } }
  if (own.length > 0) await waitForPidsExit(own, { timeoutMs: PROCESS_EXIT_WAIT_MS });
  // Scoped by port, not by process name: 60606 is ours alone.
  await killProcessOnPort(appPort);
}

// Show progress immediately; run update check in parallel (not on the critical path).
const startupSpinner = createSpinner(`Starting ${APP_NAME} v${pkg.version}...`).start();
const updatePromise = checkForUpdate();
// The binary may still need downloading (global npm install); resolve it before
// the spawn path so `startServer` never runs with a null path.
resolveBackendBin().then(() => {
  stopPreviousInstance(port).then(() => {
    startupSpinner.stop();
    startServer(updatePromise);
  });
});

// Show interface selection menu
async function showInterfaceMenu(latestVersion) {
  const { selectMenu } = require("./src/cli/utils/input");
  const { clearScreen } = require("./src/cli/utils/display");
  const { getEndpoint } = require("./src/cli/utils/endpoint");

  clearScreen();

  const displayHost = getDisplayHost();

  // Detect tunnel/local mode for server URL display
  let serverUrl;
  try {
    const { endpoint, tunnelEnabled } = await getEndpoint(port);
    serverUrl = tunnelEnabled ? endpoint.replace(/\/v1$/, "") : `http://${displayHost}:${port}`;
  } catch (e) {
    serverUrl = `http://${displayHost}:${port}`;
  }

  const subtitle = `🚀 Server: \x1b[32m${serverUrl}\x1b[0m`;

  const menuItems = [];

  if (latestVersion) {
    menuItems.push({ label: `Update to v${latestVersion} (current: v${pkg.version})`, icon: "⬆" });
  }

  menuItems.push(
    { label: "Web UI (Open in Browser)", icon: "🌐" },
    { label: "Terminal UI (Interactive CLI)", icon: "💻" },
    { label: "Hide to Tray (Background)", icon: "🔔" },
    { label: "Exit", icon: "🚪" }
  );

  const selected = await selectMenu(`Choose Interface (v${pkg.version})`, menuItems, 0, subtitle);

  const offset = latestVersion ? 1 : 0;

  if (latestVersion && selected === 0) return "update";
  if (selected === offset) return "web";
  if (selected === offset + 1) return "terminal";
  if (selected === offset + 2) return "hide";
  return "exit";
}

const MAX_RESTARTS = 2;
const RESTART_RESET_MS = 30000; // Reset counter if alive > 30s

function startServer(updatePromise) {
  // Accept either a Promise (parallel update check) or a resolved value.
  const latestVersionPromise = Promise.resolve(updatePromise);
  const displayHost = getDisplayHost();
  const url = `http://${displayHost}:${port}/dashboard`;
  // Surface real network exposure when bound away from loopback.
  if (host !== "127.0.0.1" && host !== "localhost" && host !== "::1") {
    const lanIp = getLanIp();
    if (lanIp) console.log(`\x1b[33m⚠ Network-exposed: reachable at http://${lanIp}:${port} (bound ${host}). Use --host 127.0.0.1 for local-only.\x1b[0m`);
  }

  let restartCount = 0;
  let serverStartTime = Date.now();

  const CRASH_LOG_LINES = 50;
  let crashLog = [];

  function spawnServer() {
    serverStartTime = Date.now();
    crashLog = [];
    const child = spawn(backendBin, [], {
      cwd: backendCwd,
      stdio: showLog ? "inherit" : ["ignore", "ignore", "pipe"],
      detached: true,
      windowsHide: true,
      env: {
        ...process.env,
        PORT: port.toString(),
        HOSTNAME: host,
        DATA_DIR,
        // A packaged install has no package.json next to the binary, so the
        // server would report its compiled-in fallback version instead of the
        // one npm installed. The launcher's own version is the product version.
        APP_VERSION: pkg.version,
        ...(spaDir ? { SPA_DIR: spaDir } : {})
      }
    });
    if (!showLog && child.stderr) {
      child.stderr.on("data", (data) => {
        const lines = data.toString().split("\n").filter(Boolean);
        crashLog.push(...lines);
        if (crashLog.length > CRASH_LOG_LINES) crashLog = crashLog.slice(-CRASH_LOG_LINES);
      });
    }
    // Lets the next launch stop exactly this instance without a process scan.
    try {
      writePidRecord(launcherPidFile, { cliPid: process.pid, serverPid: child.pid || null, port, exe: path.basename(backendBin) });
    } catch { /* non-fatal: next launch falls back to the port check */ }
    return child;
  }

  let server = spawnServer();
  const bootSpinner = createSpinner("Starting server...");

  // Cleanup function - force kill server process
  let isCleaningUp = false;
  function cleanup() {
    if (isCleaningUp) return;
    isCleaningUp = true;
    bootSpinner.stop();
    removePidRecordIfOwner(launcherPidFile, process.pid);
    try {
      // Kill tray if running
      try {
        const { killTray } = require("./src/cli/tray/tray");
        killTray();
      } catch (e) { }
      // Kill MIT server (privileged process) via PID file
      killProxyByPidFile();
      // Kill cloudflared/tailscale via PID file (only this app's tunnel)
      killTunnelByPidFile();
      // Kill server process directly
      if (server.pid) {
        process.kill(server.pid, "SIGKILL");
      }
      // Also try to kill process group
      process.kill(-server.pid, "SIGKILL");
    } catch (e) { }
  }

  // Suppress all errors during shutdown (systray lib throws JSON parse errors)
  let isShuttingDown = false;
  process.on("uncaughtException", (err) => {
    if (isShuttingDown) return;
    console.error("Error:", err.message);
  });

  // Handle all exit scenarios
  process.on("SIGINT", () => {
    if (isShuttingDown) return;
    isShuttingDown = true;
    console.log("\nExiting...");
    cleanup();
    setTimeout(() => process.exit(0), 100);
  });
  process.on("SIGTERM", () => {
    if (isShuttingDown) return;
    isShuttingDown = true;
    cleanup();
    setTimeout(() => process.exit(0), 100);
  });
  process.on("SIGHUP", () => {
    if (isShuttingDown) return;
    isShuttingDown = true;
    cleanup();
    setTimeout(() => process.exit(0), 100);
  });

  // Initialize tray icon (runs alongside TUI)
  const initTrayIcon = (callbacks = {}) => {
    try {
      const { initTray } = require("./src/cli/tray/tray");
      initTray({
        port,
        onQuit: () => {
          isShuttingDown = true;
          console.log("\n👋 Shutting down from tray...");
          cleanup();
          setTimeout(() => process.exit(0), 100);
        },
        onOpenDashboard: () => openBrowser(url),
        ...callbacks
      });
    } catch (err) {
      // Tray not available - continue without it
      if (typeof callbacks.onError === "function") callbacks.onError(err);
    }
  };

  // Tray-only mode: no TUI, just tray icon
  if (trayMode) {
    // Ignore SIGHUP so macOS terminal close doesn't kill the background tray process
    process.removeAllListeners("SIGHUP");
    process.on("SIGHUP", () => {});

    console.log(`\n🚀 ${pkg.name} v${pkg.version}`);
    console.log(`Server: http://${displayHost}:${port}`);

    bootSpinner.start();
    waitServerReady(port).then(() => {
      bootSpinner.stop();
      // Only claim the tray is running once the tray process actually became
      // ready. Reporting it up front hid every failure (missing
      // libappindicator, EACCES, wrong architecture) behind a success message.
      initTrayIcon({
        onReady: () => {
          console.log("\n💡 Router is now running in system tray. Close this terminal if you want.");
          console.log("   Right-click tray icon to open dashboard or quit.\n");
        },
        onError: (err) => {
          console.log("\n⚠️  No tray icon — the server keeps running.");
          if (err?.message) console.log(`   ${err.message.split("\n").join("\n   ")}`);
          console.log(`   Dashboard: http://${displayHost}:${port}\n`);
        }
      });
    });

    return;
  }

  // Wait for server to be ready, then show interface menu loop + tray
  bootSpinner.start();
  waitServerReady(port).then(async () => {
    bootSpinner.stop();
    // Resolve parallel update check (already running); don't block server start on it.
    const latestVersion = await latestVersionPromise;
    // Start tray icon alongside TUI
    initTrayIcon();

    try {
      while (true) {
        const choice = await showInterfaceMenu(latestVersion);

        if (choice === "update") {
          isShuttingDown = true;
          const { clearScreen } = require("./src/cli/utils/display");
          clearScreen();
          console.log(`\n⬆  Update v${pkg.version} → v${latestVersion}\n`);
          console.log(`Run this after exit:\n`);
          console.log(`   \x1b[33m${INSTALL_CMD_LATEST}\x1b[0m\n`);
          cleanup();
          await killAllAppProcesses(port);
          await killProcessOnPort(port);
          setTimeout(() => process.exit(0), 200);
          return;
        } else if (choice === "web") {
          openBrowser(url);
          // Wait for user to come back
          const { pause } = require("./src/cli/utils/input");
          await pause("\nPress Enter to go back to menu...");
        } else if (choice === "terminal") {
          // Start Terminal UI - it will return when user selects Back
          const { startTerminalUI } = require("./src/cli/terminalUI");
          await startTerminalUI(port);
          // Loop continues, show menu again
        } else if (choice === "hide") {
          const { clearScreen } = require("./src/cli/utils/display");
          clearScreen();

          // Enable auto startup on OS boot
          try {
            const { enableAutoStart } = require("./src/cli/tray/autostart");
            enableAutoStart(__filename);
          } catch (e) { }

          if (process.platform === "darwin") {
            // macOS: keep current process alive — spawning a detached child puts
            // it outside the login session so NSStatusItem silently fails.
            process.removeAllListeners("SIGHUP");
            process.on("SIGHUP", () => {});

            console.log(`\n⏳ Switching to tray mode... (icon already visible in menu bar)`);
            console.log(`🔔 9Router is running in tray (PID: ${process.pid})`);
            console.log(`   Server: http://${displayHost}:${port}`);
            console.log(`\n💡 You can close this terminal. Right-click tray icon to quit.\n`);

            // Tray already init'd at startup — just keep event loop alive.
            return;
          }

          // Windows/Linux: spawn detached bgProcess (systray works fine in child)
          console.log(`\n⏳ Starting background process... (tray icon will appear in ~3s)`);

          const bgProcess = spawn(process.execPath, [__filename, "--tray", "--skip-update", "-p", port.toString()], {
            detached: true,
            stdio: "ignore",
            windowsHide: true,
            env: { ...process.env }
          });
          bgProcess.unref();

          console.log(`🔔 9Router is now running in background (PID: ${bgProcess.pid})`);
          console.log(`   Server: http://${displayHost}:${port}`);
          console.log(`\n💡 You can close this terminal. Right-click tray icon to quit.\n`);

          // cleanup() kills server so bgProcess can claim the port fresh
          cleanup();
          process.exit(0);
        } else if (choice === "exit") {
          isShuttingDown = true;
          console.log("\nExiting...");
          cleanup();
          setTimeout(() => process.exit(0), 100);
        }
      }
    } catch (err) {
      console.error("Error:", err.message);
      cleanup();
      process.exit(1);
    }
  });

  function attachServerEvents() {
    server.on("error", (err) => {
      console.error("Failed to start server:", err.message);
      if (!isShuttingDown) tryRestart();
      else { cleanup(); process.exit(1); }
    });

    server.on("close", (code) => {
      if (isShuttingDown || code === 0) {
        process.exit(code || 0);
        return;
      }
      tryRestart(code);
    });
  }

  function tryRestart(code) {
    const aliveMs = Date.now() - serverStartTime;
    // Reset counter if last run was stable
    if (aliveMs >= RESTART_RESET_MS) restartCount = 0;

    if (restartCount >= MAX_RESTARTS) {
      // The old launcher disabled MITM by rewriting a legacy db.json here. The
      // Rust server keeps its state in SQLite under DATA_DIR; editing user
      // settings behind their back is not this launcher's job.
      console.error(`\n⚠️  Server crashed ${MAX_RESTARTS} times. Not restarting again.`);
      isShuttingDown = true;
      cleanup();
      setTimeout(() => process.exit(1), 100);
      return;
    }

    restartCount++;
    const delay = Math.min(1000 * restartCount, 10000);
    console.error(`\n⚠️  Server exited (code=${code ?? "unknown"}). Restarting in ${delay / 1000}s... (${restartCount}/${MAX_RESTARTS})`);
    if (crashLog.length) {
      console.error("\n--- Server crash log ---");
      crashLog.forEach(l => console.error(l));
      console.error("--- End crash log ---\n");
    }

    setTimeout(() => {
      server = spawnServer();
      attachServerEvents();
    }, delay);
  }

  attachServerEvents();
}
