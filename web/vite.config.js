import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const r = (...p) => path.resolve(here, ...p);

// DEV ONLY. Used solely by `server.proxy` / `preview.proxy` below, so a local dev or
// capture run talks to the JS reference server; it is never referenced by `build` and
// never reaches the bundle or `index.html`. Production serves the SPA from the Rust
// binary, which answers `/api` and `/v1` itself.
const NEXT_ORIGIN = process.env.NEXT_ORIGIN || "http://127.0.0.1:60607";

// `stringHash` from styled-jsx: DJB2 over the string's UTF-16 code units, applied in
// reverse. The Babel plugin runs it twice (css → hex → id).
function babelStringHash(str) {
  let hash = 5381;
  let i = str.length;
  while (i) hash = (hash * 33) ^ str.charCodeAt(--i);
  return hash >>> 0;
}
const babelStyleId = (css) => babelStringHash(String(babelStringHash(css)));

// styled-jsx compiled by its own Babel plugin; `web/` depends on `styled-jsx` and
// `@babel/core` directly, so nothing reaches into the main checkout's Next install.
// Babel hashes a style block with its own 32-bit function, so each generated id is
// rewritten to the SipHash id SWC produced — the class names stay byte-identical.
function styledJsxBabel() {
  let babel, plugin, siphash;
  return {
    name: "styled-jsx-babel",
    enforce: "post",
    async configResolved() {
      babel = await import("@babel/core");
      plugin = (await import("styled-jsx/babel")).default;
      siphash = await import("./vite.config.siphash.mjs");
    },
    async transform(code, id) {
      // Only the `<style jsx>` components need this pass.
      if (!/\/src\/.*\.(jsx?|mjs)$/.test(id) || !code.includes("<style jsx")) return null;
      const out = (babel.default || babel).transformSync(code, {
        filename: id,
        babelrc: false,
        configFile: false,
        sourceMaps: false,
        parserOpts: { plugins: ["jsx"] },
        plugins: [plugin],
      });
      let js = out.code;
      for (const block of code.matchAll(/<style jsx[^>]*>\{`([\s\S]*?)`\}<\/style>/g)) {
        const css = block[1];
        js = js.replaceAll(`jsx-${babelStyleId(css)}`, `jsx-${siphash.classHashForCss(css)}`);
      }
      return { code: js, map: null };
    },
  };
}

// The reference document has no module-entry script in <head>. Vite always injects one
// for the single entry; move it to the end of <body> so the head stays byte-shape identical.
function entryScriptToBody() {
  return {
    name: "entry-script-to-body",
    enforce: "post",
    transformIndexHtml: {
      order: "post",
      handler(html) {
        const m = html.match(/\s*<script type="module"[^>]*src="\/assets\/[^"]*"[^>]*><\/script>\s*(?=<\/head>)/);
        if (!m) return html;
        const tag = m[0].match(/<script[^>]*><\/script>/)[0];
        return html.replace(m[0], "").replace("</body>", tag + "</body>");
      },
    },
  };
}

export default defineConfig(({ command }) => ({
  // In dev (`serve`), oxc transforms JSX in plain `.js` files for the browser.
  // In `build`, rolldown handles JSX natively via `moduleTypes: { ".js": "jsx" }`.
  ...(command === "serve"
    ? {
        oxc: {
          include: /\.(js|jsx|mjs)$/,
          exclude: [],
          lang: "jsx",
          jsx: { runtime: "automatic" },
        },
      }
    : {}),
  plugins: [
    ...(command === "serve" ? [react({ jsxRuntime: "automatic" })] : []),
    styledJsxBabel(),
    entryScriptToBody(),
  ],
  resolve: {
    alias: [
      // server-only modules reachable from the client graph
      { find: /^@\/lib\/consoleLogBuffer$/, replacement: r("src/router/consoleLogBuffer.js") },
      { find: /^@\/lib\/network\/initOutboundProxy$/, replacement: r("src/router/initOutboundProxy.js") },
      { find: /^@\/lib\/network\/connectionProxy$/, replacement: r("src/router/connectionProxy.js") },
      { find: /^@\/lib\/localDb$/, replacement: r("src/router/localDb.js") },
      { find: /^@\/lib\/tunnel$/, replacement: r("src/router/tunnel.js") },
      { find: /^@\/lib\/mitmAliasCache$/, replacement: r("src/router/mitmAliasCache.js") },
      { find: /^@\/lib\/mcp\/stdioSseBridge$/, replacement: r("src/router/stdioSseBridge.js") },
      { find: /^@\/shared\/utils\/machineId$/, replacement: r("src/router/machineId.js") },

      // node builtins the registry modules touch at import time (browser placeholders)
      { find: /^(?:node:)?os$/, replacement: r("src/router/os.js") },

      // `src/shared/constants/config.js` reads the version from `../../../package.json`.
      // Copied into web/src, that path lands on web/package.json (0.0.0). Point it at the
      // real app version without touching the component.
      { find: /^\.\.\/\.\.\/\.\.\/package\.json$/, replacement: r("../package.json") },

      { find: /^@\//, replacement: r("src") + "/" },
    ],
  },
  // Source files are plain `.js` carrying JSX (App Router convention) — teach rolldown's
  // built-in JSX transform that, instead of renaming every component to .jsx.
  build: { rolldownOptions: { moduleTypes: { ".js": "jsx" }, transform: { jsx: { runtime: "automatic" } } } },
  optimizeDeps: { rolldownOptions: { moduleTypes: { ".js": "jsx" } } },
  define: {
    "process.env.NODE_ENV": JSON.stringify(process.env.NODE_ENV || "production"),
    // `NEXT_PUBLIC_CLOUD_URL` in the Next build is a build-time literal; here the value is
    // per-host, so it is read from the boot script the server (or `index.html`) writes before
    // the bundle runs. Empty when nothing injects it — the three components already guard it.
    "process.env.NEXT_PUBLIC_CLOUD_URL": "(globalThis.__9R_ENV__||{}).cloudUrl",
  },
  server: {
    host: "127.0.0.1",
    port: 40404,
    strictPort: true,
    proxy: Object.fromEntries(
      ["/api", "/v1", "/i18n"].map((p) => [p, { target: NEXT_ORIGIN, changeOrigin: false }])
    ),
  },
  // Same proxy for `vite preview`: captures run against the production bundle (the dev
  // server injects two module scripts into <head>, which the golden head does not have).
  preview: {
    host: "127.0.0.1",
    port: 40404,
    strictPort: true,
    proxy: Object.fromEntries(
      ["/api", "/v1", "/i18n"].map((p) => [p, { target: NEXT_ORIGIN, changeOrigin: false }])
    ),
  },
}));
