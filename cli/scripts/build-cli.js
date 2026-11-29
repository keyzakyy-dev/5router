#!/usr/bin/env node

const fs = require("fs");
const path = require("path");
const { execSync } = require("child_process");

const cliDir = path.resolve(__dirname, "..");
const appDir = path.resolve(cliDir, "..");
const rootDir = path.resolve(appDir, "..");
const cliAppDir = process.env.FIVEROUTER_CLI_APP_DIR || path.join(cliDir, "app");
const buildHomeDir = path.join(cliDir, ".build-home");

// Exclude patterns for files/folders we don't want to copy
const EXCLUDE_PATTERNS = [
  "@img",           // Sharp image processing (not needed with unoptimized images)
  "sharp",          // Sharp core lib (not needed with unoptimized images)
  "detect-libc",    // Sharp dependency
  ".env",           // Environment files
  ".env.local",
  ".env.*.local",
  "*.log",          // Log files
  "tmp",            // Temp files
  ".DS_Store",      // macOS files
];

function shouldExclude(name) {
  return EXCLUDE_PATTERNS.some(pattern => {
    if (pattern.includes("*")) {
      const regex = new RegExp("^" + pattern.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replace(/\*/g, ".*") + "$");
      return regex.test(name);
    }
    return name === pattern;
  });
}

function copyRecursive(src, dest) {
  if (!fs.existsSync(src)) {
    console.warn(`Warning: Source ${src} does not exist`);
    return;
  }
  
  if (!fs.existsSync(dest)) {
    fs.mkdirSync(dest, { recursive: true });
  }

  const entries = fs.readdirSync(src, { withFileTypes: true });
  for (const entry of entries) {
    if (shouldExclude(entry.name)) {
      continue;
    }

    const srcPath = path.join(src, entry.name);
    const destPath = path.join(dest, entry.name);

    // Skip broken symlinks (common in workspace setups)
    try {
      fs.accessSync(srcPath);
    } catch {
      continue;
    }

    if (entry.isDirectory()) {
      copyRecursive(srcPath, destPath);
    } else if (entry.isSymbolicLink()) {
      // Resolve and copy target (avoid linking outside bundle)
      try {
        const real = fs.realpathSync(srcPath);
        if (fs.statSync(real).isDirectory()) {
          copyRecursive(real, destPath);
        } else {
          fs.copyFileSync(real, destPath);
        }
      } catch {}
    } else {
      try {
        fs.copyFileSync(srcPath, destPath);
      } catch {}
    }
  }
}

/** Copy a file that may be locked/busy elsewhere: retry with a short backoff. */
function copyWithRetry(src, dest, attempts = 5) {
  for (let i = 1; i <= attempts; i++) {
    try {
      fs.copyFileSync(src, dest);
      return;
    } catch (err) {
      if (i === attempts) throw err;
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 200 * i);
    }
  }
}

/**
 * Package runtime artifacts into `cliAppDir`:
 *   <app>/bin/server   — the Rust backend `cli.js` spawns
 *   <app>/web/         — the built React SPA, served via `SPA_DIR`
 * Throws when either input is missing so a broken build fails loudly.
 */
function copyRuntimeArtifacts(rustBin, spaDistDir, cliAppDir) {
  if (rustBin) {
    if (!fs.existsSync(rustBin)) {
      throw new Error(`Rust backend binary not found: ${rustBin} (run cargo build --release -p server)`);
    }
    const binDir = path.join(cliAppDir, "bin");
    fs.mkdirSync(binDir, { recursive: true });
    copyWithRetry(rustBin, path.join(binDir, path.basename(rustBin)));
  }
  if (!fs.existsSync(path.join(spaDistDir, "index.html"))) {
    throw new Error(`SPA build missing: expected ${path.join(spaDistDir, "index.html")}`);
  }
  copyRecursive(spaDistDir, path.join(cliAppDir, "web"));
}

async function buildCliPackage() {
  console.log("📦 Building 5Router CLI package (Rust backend + React SPA)...\n");

  fs.mkdirSync(buildHomeDir, { recursive: true });
  fs.mkdirSync(path.join(buildHomeDir, "AppData", "Roaming"), { recursive: true });
  fs.mkdirSync(path.join(buildHomeDir, "AppData", "Local"), { recursive: true });

  // Step 0: Sync cli/package.json's own pin fields from its version.
  console.log("0️⃣  Syncing platform pins to cli/package.json version...");
  const cliPkgPath = path.join(cliDir, "package.json");
  const cliPkg = JSON.parse(fs.readFileSync(cliPkgPath, "utf8"));
  // The five @keyzakyy/5router-<platform> packages are always released in lockstep
  // with this one — verify-packages.js fails the release when they drift.
  let pinsChanged = false;
  const pins = cliPkg.optionalDependencies || {};
  for (const dep of Object.keys(pins)) {
    if (pins[dep] !== cliPkg.version) { pins[dep] = cliPkg.version; pinsChanged = true; }
  }
  if (pinsChanged) fs.writeFileSync(cliPkgPath, JSON.stringify(cliPkg, null, 2) + "\n");
  console.log(`✅ Platform pins: ${cliPkg.version}\n`);

  const appPkgPath = path.join(appDir, "package.json");
  const appPkg = JSON.parse(fs.readFileSync(appPkgPath, "utf8"));
  if (appPkg.version !== cliPkg.version) {
    appPkg.version = cliPkg.version;
    fs.writeFileSync(appPkgPath, JSON.stringify(appPkg, null, 2) + "\n");
    console.log(`✅ Version synced: ${cliPkg.version}\n`);
  } else {
    console.log(`✅ Version already synced: ${cliPkg.version}\n`);
  }

  // Step 1: Build the React SPA (Vite, output in web/dist).
  console.log("1️⃣  Building React SPA...");
  try {
    execSync("npm run build", { stdio: "inherit", cwd: appDir });
    console.log("✅ SPA build completed\n");
  } catch (error) {
    console.error("❌ SPA build failed");
    process.exit(1);
  }

  // Step 1b: Rust backend.
  //
  // `--no-backend` publishes the npm package: the binary is per-platform and is
  // downloaded on first start from the `cli-v<version>` GitHub release (see
  // src/cli/backendBinary.js), so it must NOT be bundled here.
  // Without the flag this is a local/offline build that ships the binary and
  // therefore needs cargo.
  const withBackend = !process.argv.includes("--no-backend");
  let rustBin = null;
  if (withBackend) {
    console.log("1️⃣ b Building Rust backend...");
    const rustDir = path.join(appDir, "rust");
    rustBin = path.join(rustDir, "target", "release", process.platform === "win32" ? "server.exe" : "server");
    try {
      execSync("cargo build --release -p server", { stdio: "inherit", cwd: rustDir });
      console.log("✅ Rust backend built\n");
    } catch (error) {
      console.error("❌ Rust backend build failed");
      process.exit(1);
    }
  } else {
    console.log("1️⃣ b Skipping the Rust binary (npm package downloads it on first start)\n");
  }

  // Step 2: Clean old app/cli/app if exists
  console.log("2️⃣  Cleaning old app/cli/app...");
  if (fs.existsSync(cliAppDir)) {
    fs.rmSync(cliAppDir, { recursive: true, force: true });
  }
  console.log("✅ Cleaned\n");

  // Step 3: Copy the SPA (and the binary, for a local build) into the package.
  console.log("3️⃣  Copying SPA" + (withBackend ? " and Rust backend" : "") + "...");
  try {
    copyRuntimeArtifacts(rustBin, path.join(appDir, "web", "dist"), cliAppDir);
  } catch (error) {
    console.error(`❌ ${error.message}`);
    process.exit(1);
  }
  console.log("✅ Copied" + (withBackend ? " Rust backend and SPA" : " SPA") + "\n");

  // Step 4: MITM helper (optional). Its source was removed with the JS oracle; the
  // Rust route answers `501 mitm_manager_unavailable`, so a package without it is
  // still complete. Run this only when the source is present.
  const mitmSrc = path.join(appDir, "src", "mitm");
  if (!fs.existsSync(mitmSrc)) {
    console.log("⏭️  No MITM source — skipping the optional helper\n");
  } else {
    console.log("4️⃣  Copying MITM server files...");
    copyRecursive(mitmSrc, path.join(cliAppDir, "src", "mitm"));
    console.log("✅ Copied MITM files\n");

    console.log("5️⃣  Building MITM server...");
    try {
      execSync("node scripts/buildMitm.js", { stdio: "inherit", cwd: cliDir });
      console.log("✅ MITM server build completed\n");
    } catch (error) {
      console.error("❌ MITM build failed");
      process.exit(1);
    }
  }

  console.log("✨ CLI package build completed!");
  console.log(`📁 Output: ${cliAppDir}`);

  try {
    const { execSync: exec } = require("child_process");
    const size = exec(`du -sh "${cliAppDir}"`, { encoding: "utf8" }).trim();
    console.log(`📊 Package size: ${size.split("\t")[0]}`);
  } catch (e) {
    // Silent fail on size check
  }
}

module.exports = {
  copyRuntimeArtifacts,
  copyWithRetry,
};

if (require.main === module) {
  buildCliPackage();
}
