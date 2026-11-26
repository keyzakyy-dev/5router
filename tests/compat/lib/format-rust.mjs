// Shared by gen-config-core-tables.mjs and gen-config-core-literals.mjs.
//
// Formatter selection matters: the formatted bytes of `*_generated.rs` are
// committed, so whatever formats them here must be the same thing that
// `cargo fmt --check` runs, resolving the same pinned toolchain
// (`rust/rust-toolchain.toml`). Calling bare `rustfmt` from PATH breaks that
// guarantee — it may be a different channel than cargo's.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const RUST_DIR = path.join(REPO, "rust");

const HINT = [
  "The generator cannot produce bytes that `cargo fmt --check` would accept,",
  "so it refuses to continue rather than emit a file that will fail the gate.",
  "",
  "Fix the environment, then re-run:",
  "  rustup toolchain install 1.100.0 --component rustfmt   # version pinned in rust/rust-toolchain.toml",
  "  cargo --version && cargo fmt --version                  # both must resolve",
].join("\n");

/** Report a formatter problem as a plain message, not an unhandled rejection trace. */
export class FormatterUnavailable extends Error {
  constructor(message) {
    super(message);
    this.name = "FormatterUnavailable";
  }
}

// Installed on import: a generator that fails in formatRust() reports a plain
// message and exit 1 instead of an unhandled-rejection stack trace.
process.on("uncaughtException", (e) => {
  if (e instanceof FormatterUnavailable) {
    console.error(`ERROR: ${e.message}`);
    process.exit(1);
  }
  throw e;
});

/** Run a formatter binary, converting a missing binary into an actionable error. */
function run(file, args, toolName) {
  try {
    execFileSync(file, args, { cwd: RUST_DIR, stdio: "pipe" });
  } catch (e) {
    const missing = e.code === "ENOENT";
    const detail = missing
      ? `${toolName} not found (ENOENT).`
      : `${toolName} failed (exit ${e.status ?? "?"}):\n${(e.stderr?.toString() || e.message).trim()}`;
    throw new FormatterUnavailable(`${detail}\n\n${HINT}`);
  }
}

/**
 * Format `src` exactly as the gate's formatter would, without touching the repo.
 * Returns the formatted text. Never silently returns unformatted input.
 */
export function formatRust(src, label = "config-core") {
  const tmp = path.join(os.tmpdir(), `${label}-${process.pid}-${Date.now()}.rs`);
  fs.writeFileSync(tmp, src);
  try {
    // `cargo fmt -- <path>` goes through the workspace's toolchain resolution,
    // the same path `cargo fmt --check` uses. Bare `rustfmt` would not.
    run("cargo", ["fmt", "--", tmp], "cargo fmt");
    const out = fs.readFileSync(tmp, "utf8");
    if (!out.trim()) throw new FormatterUnavailable(`cargo fmt produced an empty ${label} file.\n\n${HINT}`);
    return out;
  } finally {
    fs.rmSync(tmp, { force: true });
  }
}

/** The pinned toolchain, for the generators' success message. */
export function formatterVersion() {
  try {
    return execFileSync("cargo", ["fmt", "--version"], { cwd: RUST_DIR, encoding: "utf8" }).trim();
  } catch {
    return "unknown";
  }
}
