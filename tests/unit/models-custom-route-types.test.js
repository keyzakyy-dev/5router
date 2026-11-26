// POST /api/models/custom — identifier type contract.
//
// Every caller in the app sends `providerAlias` and `id` as strings, and the
// stored value is read back verbatim by the model list. Before this contract a
// number passed the truthiness check and was persisted as a JSON number, which
// stringifies differently from ECMAScript `String()` downstream (`1e20` →
// `"1e+20"` vs `"100000000000000000000"`). These tests pin the boundary: only
// strings get through, and the existing string behaviour is untouched.

import { describe, it, expect, beforeEach, afterEach, vi } from "vitest";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

let tempDir;
let originalDataDir;

beforeEach(() => {
  // paths.js freezes DATA_DIR at module load — re-evaluate the db chain per test.
  vi.resetModules();
  tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "9router-custom-types-"));
  originalDataDir = process.env.DATA_DIR;
  process.env.DATA_DIR = tempDir;
  delete global._dbAdapter;
});

afterEach(() => {
  try { global._dbAdapter?.instance?.close?.(); } catch { /* already closed */ }
  delete global._dbAdapter;
  if (tempDir) fs.rmSync(tempDir, { recursive: true, force: true });
  if (originalDataDir === undefined) delete process.env.DATA_DIR;
  else process.env.DATA_DIR = originalDataDir;
});

async function post(payload) {
  const { POST } = await import("@/app/api/models/custom/route.js");
  const res = await POST({ json: async () => payload });
  return { status: res.status, body: await res.json() };
}

async function storedRows() {
  const { getCustomModels } = await import("@/lib/db/repos/aliasRepo.js");
  return getCustomModels();
}

describe("POST /api/models/custom — id and providerAlias type", () => {
  it("accepts string identifiers", async () => {
    const { status, body } = await post({ providerAlias: "oc", id: "model-a" });
    expect(status).toBe(200);
    expect(body.success).toBe(true);
    const rows = await storedRows();
    expect(rows.some((m) => m.providerAlias === "oc" && m.id === "model-a")).toBe(true);
  });

  it("rejects a numeric id", async () => {
    const { status, body } = await post({ providerAlias: "oc", id: 456 });
    expect(status).toBe(400);
    expect(body.error).toMatch(/must be strings/);
    expect(await storedRows()).toHaveLength(0);
  });

  it("rejects a numeric providerAlias", async () => {
    const { status, body } = await post({ providerAlias: 123, id: "model-a" });
    expect(status).toBe(400);
    expect(body.error).toMatch(/must be strings/);
    expect(await storedRows()).toHaveLength(0);
  });

  for (const [label, value] of [
    ["null id", { providerAlias: "oc", id: null }],
    ["null providerAlias", { providerAlias: null, id: "model-a" }],
    ["object id", { providerAlias: "oc", id: { a: 1 } }],
    ["array id", { providerAlias: "oc", id: ["a"] }],
    ["object providerAlias", { providerAlias: { a: 1 }, id: "model-a" }],
    ["array providerAlias", { providerAlias: ["oc"], id: "model-a" }],
    ["boolean id", { providerAlias: "oc", id: true }],
  ]) {
    it(`rejects ${label}`, async () => {
      const { status, body } = await post(value);
      expect(status).toBe(400);
      expect(body.error).toBeTruthy();
      expect(await storedRows()).toHaveLength(0);
    });
  }

  it("keeps the pre-existing empty-string behaviour", async () => {
    // `""` is falsy, so the original "required" check rejects it — unchanged.
    const { status, body } = await post({ providerAlias: "oc", id: "" });
    expect(status).toBe(400);
    expect(body.error).toBe("providerAlias and id required");
    expect(await storedRows()).toHaveLength(0);
  });

  it("still accepts a string id with the optional fields", async () => {
    const { status, body } = await post({
      providerAlias: "gemini",
      id: "probe-custom-types-1",
      type: "stt",
      transport: "gemini-live",
      upstreamModelId: "upstream-1",
    });
    expect(status).toBe(200);
    expect(body.success).toBe(true);
    const row = (await storedRows()).find(
      (m) => m.providerAlias === "gemini" && m.id === "probe-custom-types-1"
    );
    expect(row).toBeTruthy();
    expect(row.transport).toBe("gemini-live");
    expect(row.upstreamModelId).toBe("upstream-1");
  });
});
