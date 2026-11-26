#!/usr/bin/env node
// Visual/DOM baseline for the 9Router dashboard (original Next.js app).
//
//   node tests/ui-baseline/capture.mjs                 # golden capture (3 runs, flakiness report)
//   node tests/ui-baseline/capture.mjs --runs 1        # fast single capture
//   node tests/ui-baseline/capture.mjs --compare <dir> # diff a candidate build against golden
//
// Writes <out>/runN/<viewport>/<theme>/<state>.png + .json (dom, styles, network, title, icon).
// Deterministic by construction: fixed clock, fixed TZ, blocked off-origin requests, seeded
// Math.random, animations/transitions/caret killed, fonts awaited.
import { chromium } from "playwright-core";
import sharp from "sharp";
import fs from "node:fs/promises";
import fsSync from "node:fs";
import { existsSync } from "node:fs";
import path from "node:path";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../..");
const argv = process.argv.slice(2);
const arg = (name, def) => {
  const i = argv.indexOf(`--${name}`);
  return i === -1 ? def : argv[i + 1];
};
const OUT = path.resolve(arg("out", path.join(HERE, "golden")));
const RUNS = Number(arg("runs", 3));
const BASE_URL = arg("base-url", null);
const COMPARE = arg("compare", null);
const ONLY_STATES = arg("states", null)?.split(",");
const DATA_SRC = path.join(REPO, "tests/spike/data");
const WORK = "/tmp/9r-ui-baseline";
const PORT = 20130;
const ORIGIN = `http://127.0.0.1:${PORT}`;
const FIXED_TIME = new Date("2026-11-25T13:26:00Z");
const PASSWORD = "spike-test-pw";

const VIEWPORTS = [
  { name: "desktop", width: 1440, height: 900 },
  { name: "tablet", width: 768, height: 1024 },
  { name: "mobile", width: 390, height: 844 },
];
const THEMES = ["light", "dark"];

// ---------------------------------------------------------------------------
// Pages and states. `actions` run after load, before the capture.
// ---------------------------------------------------------------------------
const STATES = [
  { name: "login", path: "/login", auth: false },
  // One failed submit. `recordSuccess` resets the limiter, so "1 attempt used" is the same
  // in every run. The lockout banner (>=5 fails) is deliberately NOT a baseline state: the
  // limiter is per-process and lockLevel persists, so its text depends on run history.
  { name: "login-fail", path: "/login", auth: false, actions: submitEmptyLogin },
  { name: "landing", path: "/landing", auth: false },
  { name: "callback", path: "/callback", auth: false },
  // Sidebar probes /api/version on a 2500 ms timer; whether it fires before the capture is a
  // scheduler race, not page state.
  { name: "dashboard", path: "/dashboard", ignoreApi: [/^\/api\/version/] },
  { name: "basic-chat", path: "/dashboard/basic-chat" },
  { name: "cli-tools", path: "/dashboard/cli-tools" },
  { name: "cli-tools-claude", path: "/dashboard/cli-tools/claude" },
  { name: "combos", path: "/dashboard/combos" },
  { name: "combos-modal", path: "/dashboard/combos", actions: clickCreateCombo },
  { name: "console-log", path: "/dashboard/console-log" },
  { name: "endpoint", path: "/dashboard/endpoint" },
  { name: "media-embedding", path: "/dashboard/media-providers/embedding" },
  { name: "media-web", path: "/dashboard/media-providers/web" },
  { name: "mitm", path: "/dashboard/mitm" },
  { name: "profile", path: "/dashboard/profile" },
  { name: "providers", path: "/dashboard/providers" },
  { name: "providers-new", path: "/dashboard/providers/new" },
  { name: "provider-detail", path: "/dashboard/providers/claude" },
  { name: "media-nebius", path: "/dashboard/media-providers/embedding/nebius" },
  // combo/[id] needs a combos row with a media kind in the fixture DB.
  { name: "media-combo-tts", path: "/dashboard/media-providers/combo/dddddddd-0000-0000-0000-000000000001" },
  { name: "media-combo-image", path: "/dashboard/media-providers/combo/dddddddd-0000-0000-0000-000000000002" },
  { name: "proxy-pools", path: "/dashboard/proxy-pools" },
  { name: "pxpipe", path: "/dashboard/pxpipe" },
  { name: "quota", path: "/dashboard/quota" },
  { name: "skills", path: "/dashboard/skills" },
  { name: "token-saver", path: "/dashboard/token-saver" },
  { name: "translator", path: "/dashboard/translator" },
  { name: "usage", path: "/dashboard/usage" },
  { name: "pricing", path: "/dashboard/settings/pricing" },
  { name: "not-found", path: "/dashboard/does-not-exist" },
  { name: "not-found-root", path: "/no-such-page" },
];

async function clickCreateCombo(page) {
  await page.getByRole("button", { name: "Create Combo" }).first().click();
  // The modal filters /api/models, so wait for that traffic rather than a timer.
  await page.waitForLoadState("networkidle", { timeout: 10_000 }).catch(() => {});
  await page.waitForTimeout(300);
}

async function submitEmptyLogin(page) {
  const input = page.locator('input[type="password"]').first();
  await input.fill("");
  const submit = page.locator('form button[type="submit"]').first();
  if (await submit.count()) await submit.click();
  await page.waitForTimeout(300);
}

// ---------------------------------------------------------------------------
// Server lifecycle
// ---------------------------------------------------------------------------
function copyData(dest) {
  return fs
    .rm(dest, { recursive: true, force: true })
    .then(() => fs.cp(DATA_SRC, dest, { recursive: true }));
}

async function startServer(dataDir) {
  const child = spawn("node", ["custom-server.js"], {
    cwd: REPO,
    env: {
      ...process.env,
      DATA_DIR: dataDir,
      PORT: String(PORT),
      HOSTNAME: "127.0.0.1",
      TZ: "UTC",
      INITIAL_PASSWORD: PASSWORD,
      JWT_SECRET: "spike-jwt-secret-0123456789abcdef",
      API_KEY_SECRET: "spike-api-key-secret",
      DISABLE_BACKGROUND_TOKEN_REFRESH: "1",
      NEXT_TELEMETRY_DISABLED: "1",
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", () => {});
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${ORIGIN}/api/health`);
      if (res.ok) return child;
    } catch {}
    await new Promise((r) => setTimeout(r, 250));
  }
  child.kill("SIGKILL");
  throw new Error("server did not become healthy in 60s");
}

async function stopServer(child) {
  if (!child) return;
  child.kill("SIGTERM");
  await new Promise((r) => {
    child.once("exit", r);
    setTimeout(() => {
      child.kill("SIGKILL");
      r();
    }, 5000);
  });
}

async function loginCookie() {
  const res = await fetch(`${ORIGIN}/api/auth/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ password: PASSWORD }),
  });
  const raw = res.headers.getSetCookie?.() || [res.headers.get("set-cookie")];
  const token = raw.map((c) => /auth_token=([^;]+)/.exec(c || "")?.[1]).find(Boolean);
  if (!token) throw new Error("login failed");
  return { name: "auth_token", value: token, domain: "127.0.0.1", path: "/", httpOnly: true, sameSite: "Lax" };
}

// ---------------------------------------------------------------------------
// Determinism
// ---------------------------------------------------------------------------
const INIT_SCRIPT = (theme, tz) => `
(() => {
  // Fixed timezone view for Intl/Date formatting.
  "${tz}";
  // Seeded Math.random so any id/jitter is stable across runs.
  let s = 0x9e3779b9;
  Math.random = () => { s |= 0; s = (s + 0x6d2b79f5) | 0; let t = Math.imul(s ^ (s >>> 15), 1 | s);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  try { localStorage.setItem("theme", JSON.stringify({ state: { theme: ${JSON.stringify(theme)} }, version: 0 })); } catch {}
  try { localStorage.setItem("locale", "en"); } catch {}
})();`;

const KILL_MOTION_CSS = `*,*::before,*::after{animation:none!important;transition:none!important;caret-color:transparent!important;scroll-behavior:auto!important}`;

const NORMALIZE = (html) =>
  html
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "<script/>")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/gi, "<style/>")
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/\b_[a-z0-9]{4,}_[A-Za-z0-9_-]*/g, "_hash_")
    // Next streams a nondeterministic number of script placeholders; collapse runs of them.
    .replace(/(?:<script\/>)+/g, "<script/>")
    .replace(/\bclass="([^"]*)"/g, (_, c) =>
      `class="${c.split(/\s+/).filter(Boolean).sort().join(" ")}"`)
    .replace(/\s+/g, " ")
    .trim();

const STYLE_PROPS = [
  "display", "position", "width", "height", "margin", "padding", "color", "background-color",
  "border", "border-radius", "font-family", "font-size", "font-weight", "line-height",
  "letter-spacing", "text-align", "flex-direction", "justify-content", "align-items", "gap",
  "grid-template-columns", "opacity", "box-shadow", "overflow", "z-index",
];
const STYLE_SELECTORS = ["html", "body", "header", "nav", "aside", "main", "h1", "h2", "button", "table", "input"];

async function captureStyles(page) {
  return page.evaluate(
    ({ selectors, props }) => {
      const out = {};
      for (const sel of selectors) {
        const el = document.querySelector(sel);
        if (!el) continue;
        const cs = getComputedStyle(el);
        out[sel] = Object.fromEntries(props.map((p) => [p, cs.getPropertyValue(p)]));
      }
      return out;
    },
    { selectors: STYLE_SELECTORS, props: STYLE_PROPS }
  );
}

// ---------------------------------------------------------------------------
// One capture
// ---------------------------------------------------------------------------
async function capture(browser, state, viewport, theme, cookie, dir) {
  const context = await browser.newContext({
    viewport: { width: viewport.width, height: viewport.height },
    deviceScaleFactor: 1,
    colorScheme: theme,
    reducedMotion: "reduce",
    locale: "en-US",
    timezoneId: "UTC",
    serviceWorkers: "block",
  });
  await context.clock?.setFixedTime?.(FIXED_TIME).catch(() => {});
  await context.addInitScript(INIT_SCRIPT(theme, "UTC"));
  if (state.auth !== false) await context.addCookies([cookie]);

  const blocked = [];
  await context.route("**/*", (route) => {
    const url = route.request().url();
    // Live event streams append whatever the server logged so far: nondeterministic by nature.
    if (/^\/api\/translator\/console-logs\/stream/.test(url.slice(ORIGIN.length))) {
      blocked.push(url);
      return route.abort();
    }
    if (url.startsWith("data:") || url.startsWith("blob:") || url.startsWith(ORIGIN)) return route.continue();
    blocked.push(url);
    return route.abort();
  });

  const page = await context.newPage();
  await page.clock.setFixedTime(FIXED_TIME);

  const network = [];
  page.on("request", (req) => {
    const url = req.url();
    if (url.startsWith(ORIGIN)) network.push({ method: req.method(), url: url.slice(ORIGIN.length) });
  });

  await page.goto(ORIGIN + state.path, { waitUntil: "domcontentloaded", timeout: 45_000 });
  await page.waitForLoadState("networkidle", { timeout: 20_000 }).catch(() => {});
  await page.evaluate(() => document.fonts && document.fonts.ready).catch(() => {});
  await page.waitForFunction(
    () => document.documentElement.classList.contains("fonts-loaded") || document.fonts.status === "loaded",
    null,
    { timeout: 10_000 }
  ).catch(() => {});
  await page.addStyleTag({ content: KILL_MOTION_CSS });
  await page.waitForTimeout(400);
  if (state.actions) await state.actions(page);

  const file = path.join(dir, `${state.name}.png`);
  await page.screenshot({ path: file, fullPage: true, animations: "disabled", caret: "hide", scale: "css" });

  const dom = NORMALIZE(await page.content());
  const styles = await captureStyles(page);
  const title = await page.title();
  const meta = await page.evaluate(() => ({
    favicon: [...document.querySelectorAll('link[rel~="icon"]')].map((l) => l.getAttribute("href")),
    manifest: document.querySelector('link[rel="manifest"]')?.getAttribute("href") || null,
    themeColor: document.querySelector('meta[name="theme-color"]')?.content || null,
    htmlClass: document.documentElement.className,
    fontsLoaded: document.documentElement.classList.contains("fonts-loaded"),
    images: [...document.images].map((i) => ({
      src: i.getAttribute("src"),
      naturalWidth: i.naturalWidth,
      naturalHeight: i.naturalHeight,
      complete: i.complete,
    })),
    fontFaces: [...document.fonts].map((f) => `${f.family}|${f.weight}|${f.style}|${f.status}`).sort(),
  }));

  // API traffic is compared by content; static chunks by file name (bundler hashes may differ).
  // Set semantics, not a request log: the page's own set of calls is stable, the order and
  // count of duplicate refetches is not (lazy chunks / a timer already due at capture time).
  const api = [
    ...new Set(
      network
        .filter((n) => /^\/(api|v1|i18n)\//.test(n.url))
        .filter((n) => !state.ignoreApi?.some((r) => r.test(n.url)))
        .map((n) => `${n.method} ${n.url.split("?")[0]}`)
    ),
  ].sort();
  const assets = [...new Set(network.filter((n) => n.url.startsWith("/_next/") || n.url.startsWith("/icons/") || n.url.startsWith("/images/")).map((n) => n.url.split("/").pop().replace(/\.[a-f0-9]{8,}\./, ".")))].sort();

  await context.close();

  const json = {
    name: state.name,
    path: state.path,
    viewport: viewport.name,
    theme,
    title,
    meta: {
      ...meta,
      // Lazy `<img loading="lazy">` sits outside the viewport on some layouts, so whether the
      // browser ever fetched it is a scheduling race. Record only images that resolved.
      images: meta.images.filter((i) => i.complete && i.naturalWidth > 0),
    },
    styles,
    api,
    assets,
    blocked: [...new Set(blocked)].sort(),
    dom,
  };
  await fs.writeFile(file.replace(/\.png$/, ".json"), JSON.stringify(json, null, 1));
  return json;
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------
async function pixelDiff(a, b) {
  const A = await sharp(a).raw().ensureAlpha().toBuffer({ resolveWithObject: true });
  const B = await sharp(b).raw().ensureAlpha().toBuffer({ resolveWithObject: true });
  if (A.info.width !== B.info.width || A.info.height !== B.info.height) {
    return { sizeMismatch: true, a: `${A.info.width}x${A.info.height}`, b: `${B.info.width}x${B.info.height}`, diffPixels: -1, totalPixels: -1 };
  }
  let diff = 0;
  const pa = A.data, pb = B.data;
  for (let i = 0; i < pa.length; i += 4) {
    if (Math.abs(pa[i] - pb[i]) > 8 || Math.abs(pa[i + 1] - pb[i + 1]) > 8 || Math.abs(pa[i + 2] - pb[i + 2]) > 8) diff++;
  }
  return { sizeMismatch: false, diffPixels: diff, totalPixels: pa.length / 4, ratio: diff / (pa.length / 4) };
}

function jsonDiff(a, b) {
  const diffs = [];
  const walk = (x, y, p) => {
    if (JSON.stringify(x) === JSON.stringify(y)) return;
    if (typeof x !== "object" || typeof y !== "object" || x === null || y === null) {
      diffs.push(p);
      return;
    }
    const keys = new Set([...Object.keys(x), ...Object.keys(y)]);
    for (const k of keys) walk(x[k], y[k], `${p}.${k}`);
  };
  walk(a, b, "");
  return diffs;
}

async function compareDirs(goldenDir, candidateDir) {
  const rows = [];
  const viewports = (await fs.readdir(goldenDir)).filter((v) => !v.startsWith("run"));
  for (const vp of viewports) {
    for (const theme of THEMES) {
      let files = [];
      try {
        files = (await fs.readdir(path.join(goldenDir, vp, theme))).filter((f) => f.endsWith(".png"));
      } catch {
        continue;
      }
      for (const f of files) {
        const g = path.join(goldenDir, vp, theme, f);
        const c = path.join(candidateDir, vp, theme, f);
        if (!existsSync(c)) {
          rows.push({ vp, theme, state: f.replace(/\.png$/, ""), pixels: "missing" });
          continue;
        }
        const px = await pixelDiff(g, c);
        const gj = JSON.parse(await fs.readFile(g.replace(/\.png$/, ".json"), "utf8"));
        const cj = JSON.parse(await fs.readFile(c.replace(/\.png$/, ".json"), "utf8"));
        const domDiff = jsonDiff(gj.dom, cj.dom).length;
        const apiDiff = jsonDiff(gj.api, cj.api).length;
        const styleDiff = jsonDiff(gj.styles, cj.styles).length;
        const titleDiff = gj.title === cj.title ? 0 : 1;
        rows.push({ vp, theme, state: f.replace(/\.png$/, ""), pixels: px.sizeMismatch ? `size ${px.a} vs ${px.b}` : px.diffPixels, pixelRatio: px.ratio, domDiff, apiDiff, styleDiff, titleDiff });
      }
    }
  }
  return rows;
}

// ---------------------------------------------------------------------------
// Toolchain pinning — a golden captured with a different browser build is not
// comparable, so the version is recorded next to the images and enforced.
// ---------------------------------------------------------------------------
const PKG = (p) => JSON.parse(fsSync.readFileSync(path.join(REPO, "node_modules", p, "package.json"), "utf8"));
function toolchain() {
  const browsers = JSON.parse(fsSync.readFileSync(path.join(REPO, "node_modules/playwright-core/browsers.json"), "utf8"));
  const c = browsers.browsers.find((b) => b.name === "chromium");
  return {
    node: process.version,
    platform: `${process.platform}-${process.arch}`,
    playwright: PKG("playwright-core").version,
    chromiumRevision: c.revision,
    chromiumVersion: c.browserVersion,
    chromiumExecutable: chromium.executablePath(),
    sharp: PKG("sharp").version,
    createdAt: new Date().toISOString(),
    states: STATES.map((s) => s.name),
    viewports: VIEWPORTS,
    themes: THEMES,
    fixedTime: FIXED_TIME.toISOString(),
  };
}

function assertToolchain(meta, what) {
  const now = toolchain();
  const drift = ["playwright", "chromiumRevision", "chromiumVersion", "sharp"].filter((k) => meta[k] !== now[k]);
  if (!drift.length) return;
  const line = `${what}: toolchain drift — golden ${JSON.stringify(pick(meta, drift))} vs now ${JSON.stringify(pick(now, drift))}`;
  if (process.env.UI_ALLOW_TOOLCHAIN_DRIFT === "1") {
    console.error(`WARN ${line}`);
    return;
  }
  throw new Error(`${line}\nSet UI_ALLOW_TOOLCHAIN_DRIFT=1 only if you are re-baselining.`);
}

const pick = (o, keys) => Object.fromEntries(keys.map((k) => [k, o[k]]));

// ---------------------------------------------------------------------------
// Runner
// ---------------------------------------------------------------------------
async function captureRun(browser, runDir, cookie) {
  const states = ONLY_STATES ? STATES.filter((s) => ONLY_STATES.includes(s.name)) : STATES;
  for (const vp of VIEWPORTS) {
    for (const theme of THEMES) {
      const dir = path.join(runDir, vp.name, theme);
      await fs.mkdir(dir, { recursive: true });
      for (const state of states) {
        if (!process.env.UI_QUIET) process.stderr.write(`  ${vp.name}/${theme}/${state.name}\n`);
        await capture(browser, state, vp, theme, cookie, dir);
      }
    }
  }
}

async function stabilityReport(runs) {
  const base = runs[0];
  const flaky = [];
  const walk = async (dir) => {
    const out = [];
    let entries = [];
    try {
      entries = await fs.readdir(dir, { withFileTypes: true });
    } catch {
      return out;
    }
    for (const e of entries) {
      const full = path.join(dir, e.name);
      if (e.isDirectory()) out.push(...(await walk(full)));
      else out.push(full);
    }
    return out;
  };
  const files = (await walk(base)).filter((f) => f.endsWith(".png"));
  for (const f of files) {
    const rel = path.relative(base, f);
    const gj = JSON.parse(await fs.readFile(f.replace(/\.png$/, ".json"), "utf8"));
    for (const other of runs.slice(1)) {
      const c = path.join(other, rel);
      if (!existsSync(c)) {
        flaky.push({ rel, why: "missing in a later run" });
        continue;
      }
      const px = await pixelDiff(f, c);
      if (px.diffPixels !== 0) flaky.push({ rel, why: `${px.diffPixels} px differ` });
      const cj = JSON.parse(await fs.readFile(c.replace(/\.png$/, ".json"), "utf8"));
      const d = jsonDiff(gj, cj);
      if (d.length) flaky.push({ rel, why: `json differs: ${d.slice(0, 4).join(", ")}` });
    }
  }
  return flaky;
}

async function main() {
  if (COMPARE) {
    // Golden images live in <out>/run1; <out> itself only holds run1..N + meta.json.
    // Resolving <out> directly would scan zero state dirs and report a false "differing: 0".
    const goldenDir = existsSync(path.join(OUT, "run1/meta.json")) || existsSync(path.join(OUT, "run1"))
      ? path.join(OUT, "run1")
      : OUT;
    const goldenMeta = JSON.parse(await fs.readFile(path.join(OUT, "meta.json"), "utf8"));
    assertToolchain(goldenMeta, "compare");
    const rows = await compareDirs(goldenDir, path.resolve(COMPARE));
    if (!rows.length) throw new Error(`compare: no state directories under ${goldenDir} — nothing was compared`);
    const bad = rows.filter((r) => r.pixels === "missing" || (typeof r.pixels === "number" && r.pixels > 0) || r.domDiff || r.apiDiff || r.styleDiff || r.titleDiff);
    const want = goldenMeta.states.length * goldenMeta.viewports.length * goldenMeta.themes.length;
    if (rows.length !== want) throw new Error(`compare: compared ${rows.length}/${want} captures — golden or candidate is incomplete`);
    const lines = ["# UI compare", "", `golden: ${goldenDir}`, `candidate: ${path.resolve(COMPARE)}`, "", `states: ${rows.length}`, `differing: ${bad.length}`, ""];
    for (const r of bad) lines.push(`- ${r.vp}/${r.theme}/${r.state} — px:${r.pixels}${r.pixelRatio !== undefined ? ` (${(r.pixelRatio * 100).toFixed(3)}%)` : ""} dom:${r.domDiff} api:${r.apiDiff} style:${r.styleDiff} title:${r.titleDiff}`);
    await fs.writeFile(path.join(HERE, "compare-report.md"), lines.join("\n") + "\n");
    console.log(lines.slice(4).join("\n"));
    process.exit(bad.length ? 1 : 0);
  }

  await fs.mkdir(WORK, { recursive: true });
  const browser = await chromium.launch({
    headless: true,
    args: [
      "--force-color-profile=srgb",
      "--font-render-hinting=none",
      "--hide-scrollbars",
      // Software raster + grayscale AA: GPU tile rasterization and LCD subpixel
      // AA differ by a few pixels between identical runs.
      "--disable-gpu",
      "--disable-lcd-text",
      "--disable-partial-raster",
      "--disable-threaded-animation",
      "--disable-threaded-scrolling",
      "--run-all-compositor-stages-before-draw",
    ],
  });
  const runDirs = [];
  try {
    for (let i = 1; i <= RUNS; i++) {
      const runDir = path.join(OUT, `run${i}`);
      runDirs.push(runDir);
      await fs.rm(runDir, { recursive: true, force: true });
      let child;
      let dataDir = null;
      if (!BASE_URL) {
        // Same path every run: the DB path is rendered on the console-log page.
        dataDir = path.join(WORK, "data");
        await copyData(dataDir);
        child = await startServer(dataDir);
      }
      try {
        const cookie = await loginCookie();
        console.error(`run ${i}/${RUNS}`);
        await captureRun(browser, runDir, cookie);
        // A run killed mid-capture must fail loudly: a partial run dir would be
        // reported as "flaky: 0" for every file that happens to exist.
        const want = STATES.length * VIEWPORTS.length * THEMES.length;
        const got = (await fs.readdir(runDir, { recursive: true })).filter((f) => f.endsWith(".png")).length;
        if (got !== want) throw new Error(`run ${i}: captured ${got}/${want} PNGs — run incomplete`);
      } finally {
        await stopServer(child);
      }
    }
  } finally {
    await browser.close();
  }

  await fs.rm(path.join(OUT, "latest"), { recursive: true, force: true });
  await fs.symlink(runDirs[0], path.join(OUT, "latest"));
  await fs.writeFile(path.join(OUT, "meta.json"), JSON.stringify(toolchain(), null, 1) + "\n");

  if (RUNS > 1) {
    const flaky = await stabilityReport(runDirs);
    const lines = ["# UI baseline stability", "", `runs: ${RUNS}`, `states: ${STATES.length} x ${VIEWPORTS.length} viewports x ${THEMES.length} themes`, "", `flaky: ${flaky.length}`, ""];
    for (const f of flaky) lines.push(`- ${f.rel} — ${f.why}`);
    await fs.writeFile(path.join(HERE, "stability-report.md"), lines.join("\n") + "\n");
    console.log(`stability: ${flaky.length} flaky of ${(await fs.readdir(path.join(runDirs[0], "desktop", "light"))).length * VIEWPORTS.length * THEMES.length} captures`);
  }
  console.log(`golden: ${path.join(OUT, "run1")}`);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
