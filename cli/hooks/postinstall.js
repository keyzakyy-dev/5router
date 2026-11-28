#!/usr/bin/env node

// Postinstall: warm up the optional system-tray runtime into ~/.5router so the
// first start does not need network. Failure is non-fatal.
// `npx 5router …` (npm_command=exec) is a one-shot command — skip the warm-up.
if (process.env.npm_command === "exec") process.exit(0);

// No SQLite warm-up: the database is the Rust backend's own `rusqlite` (compiled
// into the binary), so no native Node module is loaded at runtime any more.
const { ensureTrayRuntime } = require("./trayRuntime");

try {
  ensureTrayRuntime({ silent: false });
} catch (e) {
  console.warn(`[5router] tray runtime skipped: ${e.message}`);
}

process.exit(0);
