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
const NEXT_ORIGIN = process.env.NEXT_ORIGIN || "http://127.0.0.1:20141";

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

export default defineConfig({
  // Sources are plain `.js` carrying JSX (App Router convention), so the JSX transform has
  // to be told to accept them; `moduleTypes` (below) has the parser read `.js` as JSX.
  // The React plugin only handles real `.jsx` files — its config hook would otherwise
  // overwrite `oxc.include` and leave the `.js` sources unparsed.
  oxc: { include: /\.(js|jsx|mjs)$/, jsx: { runtime: "automatic" } },
  plugins: [
    react({ jsxRuntime: "automatic", include: /\.jsx$/ }),
    styledJsxBabel(),
    entryScriptToBody(),
  ],
  resolve: {
    alias: [
      // next/* → shims (components stay byte-identical)
      { find: /^next\/link$/, replacement: r("src/shims/next-link.jsx") },
      { find: /^next\/navigation$/, replacement: r("src/shims/navigation.js") },
      { find: /^next\/image$/, replacement: r("src/shims/next-image.jsx") },
      { find: /^next\/dynamic$/, replacement: r("src/shims/next-dynamic.js") },
      { find: /^next\/font\/google$/, replacement: r("src/shims/next-font-google.js") },
      { find: /^@next\/third-parties\/google$/, replacement: r("src/shims/third-parties-google.js") },

      // server-only modules reachable from the client graph
      { find: /^@\/lib\/consoleLogBuffer$/, replacement: r("src/shims/consoleLogBuffer.js") },
      { find: /^@\/lib\/network\/initOutboundProxy$/, replacement: r("src/shims/initOutboundProxy.js") },
      { find: /^@\/lib\/network\/connectionProxy$/, replacement: r("src/shims/connectionProxy.js") },
      { find: /^@\/lib\/localDb$/, replacement: r("src/shims/localDb.js") },
      { find: /^@\/lib\/tunnel$/, replacement: r("src/shims/tunnel.js") },
      { find: /^@\/lib\/mitmAliasCache$/, replacement: r("src/shims/mitmAliasCache.js") },
      { find: /^@\/lib\/mcp\/stdioSseBridge$/, replacement: r("src/shims/stdioSseBridge.js") },
      { find: /^@\/shared\/services\/initializeApp$/, replacement: r("src/shims/initializeApp.js") },
      { find: /^@\/shared\/utils\/machineId$/, replacement: r("src/shims/machineId.js") },

      // node builtins the registry modules touch at import time (browser placeholders)
      { find: /^(?:node:)?os$/, replacement: r("src/shims/os.js") },

      // `src/shared/constants/config.js` reads the version from `../../../package.json`.
      // Copied into web/src, that path lands on web/package.json (0.0.0). Point it at the
      // real app version without touching the component.
      { find: /^\.\.\/\.\.\/\.\.\/package\.json$/, replacement: r("../package.json") },

      // engine shared with the server
      { find: /^open-sse\//, replacement: r("../open-sse") + "/" },
      // open-sse/providers/shared.js imports this CommonJS module; Vite cannot read named
      // exports from CJS in the client graph. Aliases see the raw specifier, so match the
      // relative form the importer actually writes.
      { find: /^(?:\.\.\/)+src\/mitm\/antigravityIdeVersion\.js$/, replacement: r("src/shims/antigravityIdeVersion.js") },
      { find: /^@\//, replacement: r("src") + "/" },
    ],
  },
  // Source files are plain `.js` carrying JSX (App Router convention) — teach rolldown's
  // built-in JSX transform that, instead of renaming every component to .jsx.
  build: { rolldownOptions: { moduleTypes: { ".js": "jsx" } } },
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
    port: 20130,
    strictPort: true,
    proxy: Object.fromEntries(
      ["/api", "/v1", "/i18n"].map((p) => [p, { target: NEXT_ORIGIN, changeOrigin: false }])
    ),
  },
  // Same proxy for `vite preview`: captures run against the production bundle (the dev
  // server injects two module scripts into <head>, which the golden head does not have).
  preview: {
    host: "127.0.0.1",
    port: 20130,
    strictPort: true,
    proxy: Object.fromEntries(
      ["/api", "/v1", "/i18n"].map((p) => [p, { target: NEXT_ORIGIN, changeOrigin: false }])
    ),
  },
});
