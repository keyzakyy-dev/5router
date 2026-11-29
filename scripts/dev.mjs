// One-command development: Rust backend on 60607 with its own store, Vite on 40404
// proxying to it. Backend data lives at ~/.5router-dev — never ~/.5router.
//
//   npm run dev            # start both, stop both on Ctrl-C
//   npm run dev -- --check # start both, verify the backend opened the dev DB, exit
import { spawn } from "node:child_process";
import { existsSync, mkdirSync } from "node:fs";
import { createRequire } from "node:module";
const require = createRequire(import.meta.url);
import { homedir } from "node:os";
import { join } from "node:path";

const here = new URL("..", import.meta.url).pathname;
const DATA_DIR = process.env.DEV_DATA_DIR || join(homedir(), ".5router-dev");
const BACKEND_PORT = process.env.DEV_BACKEND_PORT || "60607";
const WEB_PORT = process.env.DEV_WEB_PORT || "40404";
const check = process.argv.includes("--check");

const env = {
  ...process.env,
  DATA_DIR,
  PORT: BACKEND_PORT,
  HOSTNAME: "127.0.0.1",
  NEXT_ORIGIN: `http://127.0.0.1:${BACKEND_PORT}`,
  // Keep dev from refreshing production OAuth credentials.
  DISABLE_BACKGROUND_TOKEN_REFRESH: "1",
};

// The backend's `/api/cli-tools/*` handlers write $HOME-relative config files
// (~/.claude, ~/.codex, …). Point them at a throwaway home so dev never
// rewrites the user's real CLI config. Cargo keeps its own homes.
const devHome = process.env.DEV_HOME || join(DATA_DIR, "home");
mkdirSync(devHome, { recursive: true });
const backendEnv = { ...env, HOME: devHome };

const children = [];
function run(name, cmd, args, cwd) {
  const childEnv = name === "backend" ? backendEnv : env;
  const child = spawn(cmd, args, { cwd, env: childEnv, stdio: ["ignore", "inherit", "inherit"] });
  child.on("exit", (code, signal) => {
    if (!shuttingDown) {
      console.error(`[dev] ${name} exited (${code ?? signal}); stopping the other`);
      shutdown(1);
    }
  });
  children.push(child);
  return child;
}

let shuttingDown = false;
function shutdown(code = 0) {
  if (shuttingDown) return;
  shuttingDown = true;
  for (const child of children) if (child.exitCode === null) child.kill("SIGTERM");
  setTimeout(() => process.exit(code), 300).unref();
}
// SIGHUP (terminal closed) and SIGQUIT would otherwise leave the Rust child running.
for (const sig of ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"]) {
  process.on(sig, () => shutdown(0));
}

run("backend", "cargo", ["run", "-p", "server"], join(here, "rust"));
run("web", "npm", ["--prefix", "web", "run", "dev", "--", "--port", WEB_PORT], here);

// `devDbOpen()`: existence of the file proves nothing. We require the live
// backend process to actually hold an open descriptor on the **dev** SQLite
// file (`/proc/<pid>/fd` resolves to `DATA_DIR/db/data.sqlite`), which is the
// closest thing to a canonical file identity for the open handle.
const CANONICAL_DB = join(DATA_DIR, "db", "data.sqlite");

function backendPid() {
  const backend = children.find((c) => c.spawnargs?.some((a) => a.includes("server")));
  return backend?.pid ?? null;
}

function readlinkFds(pid) {
  const out = [];
  const dir = `/proc/${pid}/fd`;
  let names;
  try {
    names = require("node:fs").readdirSync(dir);
  } catch {
    return out;
  }
  for (const n of names) {
    try {
      out.push(require("node:fs").readlinkSync(`${dir}/${n}`));
    } catch {}
  }
  return out;
}

async function verifyDb() {
  for (let i = 0; i < 240; i++) {
    if (shuttingDown) return false;
    const pid = backendPid();
    if (pid) {
      const fds = readlinkFds(pid);
      const openedDev = fds.some((f) => f === CANONICAL_DB);
      const openedProd = fds.some((f) => f.includes("/.5router/db/data.sqlite"));
      if (openedDev && !openedProd) {
        const res = await fetch(`http://127.0.0.1:${BACKEND_PORT}/api/health`).catch(() => null);
        if (res?.ok) {
          const out = await (await fetch(`http://127.0.0.1:${WEB_PORT}/api/health`)).text();
          if (!out.includes('"ok":true')) throw new Error("vite proxy is not reaching the backend");
          console.log(`[dev] ok: backend ${BACKEND_PORT} holds fd ${CANONICAL_DB}; web ${WEB_PORT}`);
          return true;
        }
      } else if (openedProd) {
        throw new Error("backend opened the PRODUCTION db (~/.5router) — aborting");
      }
    }
    await new Promise((r) => setTimeout(r, 500));
  }
  throw new Error(`backend did not open ${CANONICAL_DB} (fd check)`);
}

if (check) {
  verifyDb()
    .then((ok) => {
      shutdown(ok ? 0 : 1);
    })
    .catch((e) => {
      console.error(`[dev] ${e.message}`);
      shutdown(1);
    });
}
