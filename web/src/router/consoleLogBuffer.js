// @/lib/consoleLogBuffer shim — the real module hooks the server's stdout on import.
// In the browser there is nothing to capture, so these are inert.
export function initConsoleLogCapture() {}
export function getConsoleLogs() { return []; }
export function clearConsoleLogs() {}
export function getConsoleEmitter() { return null; }
