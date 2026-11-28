// ESM mirror of src/mitm/antigravityIdeVersion.js (CommonJS). Vite's dev server cannot
// detect named exports on a project-local CJS module, and open-sse/providers/shared.js
// reaches this one from the client graph. Values are the upstream client identity; keep
// them in sync with the CJS original.
export const ANTIGRAVITY_IDE_VERSION = "2.33.0";

export function buildAntigravityUserAgent(version) {
  return `antigravity/hub/${version} darwin/arm64`;
}
