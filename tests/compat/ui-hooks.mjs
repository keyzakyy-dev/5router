// Resolve the app's `open-sse/` and `@/` specifiers for the generator scripts
// run outside vitest (which has its own alias config).
import { pathToFileURL } from "node:url";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
export async function resolve(spec, ctx, next) {
  if (spec.startsWith("open-sse")) return next(pathToFileURL(REPO + "/" + spec).href, ctx);
  if (spec.startsWith("@/")) {
    const base = REPO + "/src/" + spec.slice(2);
    const file = existsSync(base) ? base : existsSync(base + ".js") ? base + ".js" : base;
    return next(pathToFileURL(file).href, ctx);
  }
  return next(spec, ctx);
}
