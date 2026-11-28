// Why does every row of the server-routes compare say `dom:1`?
// Run after a compare: `node tests/ui-baseline/explain-dom-diff.mjs <candidate-run1-dir>`
//
// The harness normalizes what it can (see UI_CHANGELOG.md §10). Three things it cannot
// normalize are chosen by the bundler rather than by the UI, and each capture pair differs
// in exactly these. Mask them; if nothing is left, `dom:1` is a build artifact, not a
// rendering difference.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const GOLDEN = path.join(HERE, "golden-server-routes/run1");
const CANDIDATE = process.argv[2];
if (!CANDIDATE) {
  console.error("usage: node tests/ui-baseline/explain-dom-diff.mjs <candidate-run1-dir>");
  process.exit(2);
}

const STATES = ["dashboard", "endpoint", "cli-tools", "cli-tools-claude", "quota", "console-log"];
const VIEWPORTS = ["desktop", "tablet", "mobile"];
const THEMES = ["light", "dark"];

const masks = [
  // Next emits the CSS-module name of the font variable class; Vite's build emits its own.
  // Reachable only through the font CSS, so no markup difference.
  [/<body class="[^"]*"/g, '<body class="BODY_CLASS"'],
  // Next preloads its own entry chunk by hash; the SPA's entry is a <script> at body end.
  [/<link as="script" fetchpriority="low" href="[^"]*" rel="preload">/g, "PRELOAD_CHUNK"],
  // Next's /favicon.ico route appends its own content hash and advertises 16x16; the SPA
  // serves the file directly and the browser rewrites the href with a 256x256 size.
  [/<link href="\/favicon\.ico[^"]*" rel="icon"[^>]*>/g, "FAVICON"],
];

const mask = (html) => masks.reduce((s, [re, to]) => s.replace(re, to), html);

const read = (dir, vp, theme, state) =>
  JSON.parse(fs.readFileSync(path.join(dir, vp, theme, `${state}.json`), "utf8")).dom;

let same = 0;
let diff = 0;
for (const vp of VIEWPORTS) {
  for (const theme of THEMES) {
    for (const state of STATES) {
      const g = mask(read(GOLDEN, vp, theme, state));
      const c = mask(read(CANDIDATE, vp, theme, state));
      if (g === c) {
        same++;
        continue;
      }
      diff++;
      let i = 0;
      while (g[i] === c[i]) i++;
      console.log(`${vp}/${theme}/${state}`);
      console.log(`  golden: ${JSON.stringify(g.slice(Math.max(0, i - 60), i + 140))}`);
      console.log(`  cand:   ${JSON.stringify(c.slice(Math.max(0, i - 60), i + 140))}`);
    }
  }
}

console.log(`identical after masking build artifacts: ${same}/${same + diff}`);
process.exit(diff ? 1 : 0);
