// @/shared/utils/machineId shim — reads node-machine-id and writes under DATA_DIR.
// The browser has no machine identity; the Rust server injects the hash at boot
// (`window.__5R_BOOT__.machineId`). Without it the value stays "" — same as a build
// whose server never computed one.
export function isBrowser() { return true; }

export function getMachineIdSync() {
  return window.__5R_BOOT__?.machineId ?? "";
}

export async function getConsistentMachineId() { return getMachineIdSync(); }
export async function getRawMachineId() { return ""; }
