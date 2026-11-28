# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

5Router (`5router-app`) — a local AI routing gateway. One Rust binary serves an
OpenAI-compatible API (`/v1/*`, `/v1beta/*`) and the dashboard SPA, routing traffic
across 40+ upstream providers with format translation, model-combo fallback,
multi-account fallback, OAuth/API-key credential management, token refresh, and
quota/usage tracking.

The product has exactly two runtime pieces:

- **`rust/`** — the backend. A Cargo workspace; the `server` crate is the binary
  (`main.rs`) that owns every HTTP route, the SQLite layer, background schedulers,
  and SPA asset serving.
- **`web/`** — the dashboard. Vite + React 19 SPA, built to `web/dist` and served by
  the Rust binary from the same origin.

Plus one published artifact:

- **`cli/`** — the `5router` npm launcher (separate `package.json`, version, build).
  It downloads/spawns the Rust binary and manages the tray.

There is **no Next.js and no JavaScript backend**. The former 9Router JS
implementation (`src/`, `open-sse/`, `custom-server.js`) and its parity test suite
(`tests/`) were removed after the port was verified against them. Git history keeps
them; the code does not.

## Commands

Backend (`rust/`):
```bash
cargo check -p server
cargo run -p server                 # PORT defaults to 60606
cargo test --workspace --offline
cargo clippy --workspace --all-targets --offline -D warnings
cargo fmt --all -- --check
```
Route parity (the frozen oracle inventory vs the live router):
```bash
cargo test --offline -p server --features test-hooks --test route_parity
```
`route-inventory.txt` is the record of the route families and verbs the removed JS
oracle served. Never edit it to match Rust — regenerate it from git history.

Dashboard (`web/`):
```bash
npm --prefix web install
npm --prefix web run dev            # Vite dev server on 127.0.0.1:20130
npm --prefix web run build          # → web/dist
```
Root convenience scripts: `npm run dev`, `npm run build`, `npm start`.

CLI package (`cli/`):
```bash
npm --prefix cli run pack:cli       # build + npm pack
cd cli && npm run dev
```

Lint: `npx eslint .` (config `eslint.config.mjs`).

## Architecture

Read `rust/MAP.md` for the crate map and `rust/DECISIONS.md` for the ADRs before
working in an area; they are the authoritative record of what each crate owns and
why. `docs/ARCHITECTURE.md` and `MIGRATION_PLAN.md` describe the **historical**
9Router design and the port plan — useful as background, not as current structure.

### Request flow
`rust/crates/server/src/app.rs` builds the axum router →
`routes/chat.rs` (parse, combo expansion, account-selection loop) →
`executor-core` / `executor-runtime` (per-provider upstream call) →
`translator-dispatch` + `schema-translator` (client format ↔ provider format) →
SSE back to the client.

### Crate layout
`rust/crates/` holds one crate per ported unit. Pure logic crates (`*-core`,
`schema-translator`, `config-core`, `rtk-*-core`) have no I/O and are covered by
their own `#[test]`s; `server` wires them into routes and owns persistence via
`db-sqlite` / `db-repos`; `executor-runtime` owns the transport.

- Provider registry: `provider-registry` (UI tables in `ui_tables.rs` are generated).
- Config constants: `config-core` (`*_generated.rs` files are generated — do not hand-edit).
- Persistence: SQLite through `rusqlite` (bundled). Data dir resolves via `DATA_DIR`,
  else `~/.5router/`.

### Dashboard (`web/`)
- Imports from the App Router era stay as they are; `next/*` specifiers are gone and
  route to `web/src/router/*`, which wraps `react-router-dom`.
- `web/src/lib/spa-data/` holds the provider/model/pricing/capability data tables the
  dashboard renders. They were copied out of the removed `open-sse/` and are now the
  SPA's own data.
- Styling is Tailwind 4 via `@tailwindcss/postcss`; entry CSS is `web/src/app/globals.css`
  imported from `web/src/main.jsx`. `web/src/app/font-vars.css` carries the
  `--font-inter` variable and fallback metrics.

## Conventions & gotchas

- Rust, edition 2021. JS in `web/` and `cli/` is plain ESM (plus JSX under `web/src`).
- `@/*` in `web/` resolves to `web/src/*` (see `web/vite.config.js` aliases).
- Client IP derivation and `X-Forwarded-For` stripping live in the Rust server now;
  forwarding headers are trusted only from a loopback reverse proxy. Preserve that
  when touching request/IP/rate-limit code.
- Security-sensitive env: `JWT_SECRET`, `INITIAL_PASSWORD` (default `123456` — must
  override), `API_KEY_SECRET`, `MACHINE_ID_SALT`. See `.env.example`.
- Binary/protobuf upstreams (kiro EventStream, cursor protobuf, commandcode NDJSON)
  don't round-trip through OpenAI — they are handled inside their own executor, not
  the translator.
- MITM proxy manager is not part of the binary: the routes answer
  `501 mitm_manager_unavailable`. `src/mitm/` no longer exists.
- **Security-first on PRs**: audit authentication, credential/token storage and
  leaks, header manipulation, and SSRF risks before functional logic. Always include
  explicit security notes when reporting reviews or changes.
- Versioning: root, `web/`, and `cli/` are independently versioned; `package.json`
  `version` is the product version's source of truth (`VERSIONING.md`). Changes are
  logged in `CHANGELOG.md`. Commit style is Conventional Commits.
