#!/usr/bin/env node
// Pre-publish gate for the npm release. Checks, for every package that ships:
//   - the main package is named exactly `5router` and its bin is `cli.js`
//   - every optionalDependency matches a platform package that exists on disk
//   - every version equals the main package version
//   - each platform package declares the right os/cpu and ships exactly one
//     binary for that platform (no foreign binaries, no missing index.js)
//   - the main tarball carries cli.js, src/, hooks/ and the built SPA, and no
//     backend binary (the binary is per-platform)
//   - every tarball stays under MAX_TARBALL_BYTES when packed
//
// Exits non-zero on the first failure. Run from anywhere.
const fs = require("fs");
const path = require("path");
const { execFileSync } = require("child_process");

const root = path.resolve(__dirname, "..", "..");
const cliDir = path.join(root, "cli");
const PLATFORMS = ["linux-x64", "linux-arm64", "darwin-x64", "darwin-arm64", "win32-x64"];
const MAX_TARBALL_BYTES = 40 * 1024 * 1024;

const errors = [];
const fail = (msg) => errors.push(msg);
const read = (f) => JSON.parse(fs.readFileSync(f, "utf8"));

const main = read(path.join(cliDir, "package.json"));

if (main.name !== "5router") fail(`cli/package.json name is "${main.name}", expected "5router"`);
if (!main.bin || main.bin["5router"] !== "./cli.js") fail("cli/package.json must map bin.5router -> ./cli.js");

const declared = main.optionalDependencies || {};
if (Object.keys(declared).length !== PLATFORMS.length) {
  fail(`expected ${PLATFORMS.length} optionalDependencies, found ${Object.keys(declared).length}`);
}

for (const plat of PLATFORMS) {
  const dir = path.join(root, "npm", plat);
  const pkgPath = path.join(dir, "package.json");
  if (!fs.existsSync(pkgPath)) {
    fail(`npm/${plat}/package.json is missing`);
    continue;
  }
  const pkg = read(pkgPath);
  const expectedName = `@keyzakyy/5router-${plat}`;
  if (pkg.name !== expectedName) fail(`${plat}: name is "${pkg.name}", expected "${expectedName}"`);
  if (declared[pkg.name] !== pkg.version) {
    fail(`${plat}: optionalDependencies["${pkg.name}"] is ${declared[pkg.name] ?? "absent"}, package version is ${pkg.version}`);
  }
  if (pkg.version !== main.version) fail(`${plat}: version ${pkg.version} != main ${main.version}`);
  const [wantOs, wantCpu] = plat.split("-");
  if (JSON.stringify(pkg.os) !== JSON.stringify([wantOs])) fail(`${plat}: os is ${JSON.stringify(pkg.os)}, expected ["${wantOs}"]`);
  if (JSON.stringify(pkg.cpu) !== JSON.stringify([wantCpu])) fail(`${plat}: cpu is ${JSON.stringify(pkg.cpu)}, expected ["${wantCpu}"]`);
  if (!fs.existsSync(path.join(dir, "index.js"))) fail(`${plat}: index.js is missing`);

  const binDir = path.join(dir, "bin");
  const bins = fs.existsSync(binDir) ? fs.readdirSync(binDir) : [];
  const want = wantOs === "win32" ? "5router-server.exe" : "5router-server";
  if (bins.length !== 1 || bins[0] !== want) {
    fail(`${plat}: bin/ must contain exactly ${want}, found [${bins.join(", ")}]`);
  } else {
    const size = fs.statSync(path.join(binDir, want)).size;
    if (size < 5 * 1024 * 1024) fail(`${plat}: ${want} is only ${size} bytes — not a built server binary`);
    if (wantOs !== "win32" && (fs.statSync(path.join(binDir, want)).mode & 0o111) === 0) {
      fail(`${plat}: ${want} is not executable`);
    }
  }
}

// Main package: everything the launcher needs, and nothing it must not ship.
const files = main.files || [];
for (const need of ["cli.js", "src", "hooks", "app", "README.md", "LICENSE"]) {
  if (!files.includes(need)) fail(`cli/package.json files[] is missing "${need}"`);
}
for (const need of ["cli.js", "src/cli/backendBinary.js", "hooks/postinstall.js", "app/web/index.html"]) {
  if (!fs.existsSync(path.join(cliDir, need))) fail(`cli/${need} is missing (run the build first)`);
}
const bundledServer = path.join(cliDir, "app", "bin");
if (fs.existsSync(bundledServer)) {
  fail("cli/app/bin/ exists — the published package must not bundle a backend binary");
}

function tarballSize(dir) {
  const out = execFileSync("npm", ["pack", "--dry-run", "--json", "--ignore-scripts"], {
    cwd: dir, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"],
  });
  return JSON.parse(out)[0].size;
}

for (const dir of [cliDir, ...PLATFORMS.map((p) => path.join(root, "npm", p))]) {
  const size = tarballSize(dir);
  const label = path.relative(root, dir) || ".";
  if (size > MAX_TARBALL_BYTES) fail(`${label}: tarball would be ${(size / 1e6).toFixed(1)} MB (limit 40 MB)`);
  console.log(`  ${label.padEnd(24)} ${(size / 1e6).toFixed(2)} MB`);
}

if (errors.length) {
  console.error(`\n❌ ${errors.length} problem(s):`);
  for (const e of errors) console.error(`  - ${e}`);
  process.exit(1);
}
console.log(`\n✅ ${main.name}@${main.version}: ${PLATFORMS.length} platform packages consistent`);
