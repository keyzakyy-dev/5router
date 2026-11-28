# 5Router Architecture

_Last updated: 2026-11-28 (after the JS backend was removed)_

## Executive Summary

5Router is a local AI routing gateway. **One Rust binary** serves both an
OpenAI-compatible API (`/v1/*`, `/v1beta/*`) and the dashboard SPA from the same
origin, routing traffic across 40+ upstream providers with format translation,
model-combo fallback, multi-account fallback, OAuth/API-key credential management,
token refresh, and quota/usage tracking.

Core capabilities:

- OpenAI-compatible API surface for CLI/tools (`/v1/chat/completions`,
  `/v1/messages`, `/v1/responses`, embeddings, STT/TTS, video)
- Request/response translation across provider formats
- Model combo fallback (multi-model sequence) and account-level fallback
- OAuth + API-key provider connection management
- Local SQLite persistence for providers, keys, aliases, combos, settings, pricing
- Usage/cost tracking and request logging

There is no Next.js and no JavaScript backend. The dashboard is a Vite + React SPA
built into `web/dist` and served by the Rust binary.

## Scope and Boundaries

| Component | Location | Ships as |
|---|---|---|
| Backend (API + SPA host + schedulers) | `rust/` (`server` crate) | the `server` binary |
| Dashboard | `web/` (Vite + React 19) | `web/dist`, served by the binary |
| Launcher | `cli/` | npm package `5router` |
| Documentation site | `gitbook/` | separate static site (not the product) |

Out of scope in this build, by decision (see `rust/MAP.md` §5):

- **MITM proxy manager** — the routes answer `501 mitm_manager_unavailable`.
  Starting the proxy needs a privileged helper process that is not shipped.
- **Browser lanes** — `NINEROUTER_BROWSER=off` disables every browser-driven
  executor (503). When enabled they need Chromium and are RAM-heavy.
- **Cloud sync** — removed from this repository before the Rust port began.

## High-Level System Context

```
client (Claude Code, Cursor, Cline, …)
        │  OpenAI / Anthropic / Gemini shapes
        ▼
┌─────────────────────────────────────────────┐
│ rust/crates/server  (axum + tokio)          │
│  app.rs ─ routes/*  ─ chat/ ─ executors      │
│         └ spa.rs ─ web/dist                  │
│         └ services/ schedulers + usage       │
└─────────────────────────────────────────────┘
        │  provider-specific HTTP / SSE / protobuf
        ▼
   40+ upstream providers
```

Default bind is `127.0.0.1:60606` (`PORT`, `HOSTNAME` override). The loopback
default is deliberate: only an explicit non-loopback `HOSTNAME` exposes the
dashboard.

## Core Runtime Components

### 1) API and routing layer — `rust/crates/server/src/routes/`

`app.rs` builds the axum router from ~36 route modules. Paths mirror the API
surface the dashboard and CLI clients call (`/api/health`, `/api/keys`,
`/api/combos`, `/api/providers/*`, `/api/usage/*`, `/api/cli-tools/*`, …), and
`/v1/*` + `/v1beta/*` are served directly (no path rewrite layer).

`rust/crates/server/tests/route_parity.rs` asserts, per path family and HTTP
verb, that every route the product is contracted to serve is registered — and
that the set of 501 routes is exactly the documented list.

### 2) Chat spine and translation — `routes/chat/`, `translator-dispatch`, `schema-translator`

`routes/chat.rs` owns the request lifecycle: parse, combo expansion, account
selection loop, then dispatch. `translator-dispatch` selects a translator for
the client→provider format pair; `schema-translator` and the `*-core` crates hold
the pure translation logic. Binary/protobuf upstreams (kiro EventStream, cursor
protobuf, commandcode NDJSON) are handled inside their own executor and do not
round-trip through an intermediate JSON format.

### 3) Executors — `executor-core`, `executor-runtime`, `*-executor-core`

`executor-core` builds URL, headers and body transforms per provider;
`executor-runtime` performs the upstream call and stream handling. Dedicated
crates exist where a provider needs non-OpenAI transport (kiro, codex, cursor,
vertex, bedrock, and the web-cookie executors).

### 4) Persistence — `db-sqlite`, `db-repos`, `db-core`, `usage-repo`

SQLite through `rusqlite` (bundled — the binary never needs a system libsqlite3).
`db-core` holds schema/paths/migrations and JSON column helpers; `db-repos`
holds per-entity repositories. The data directory resolves from `DATA_DIR`, else
`~/.5router/`. Usage and request logs live under the same data directory.

### 5) Auth and security surfaces — `auth-core`, `identity`, `server::guard`

Session cookies (JWT), the initial-password flow, login rate limiting, API-key
access control per model/provider, and peer-token handling. Client IP is derived
from the TCP socket; `X-Forwarded-For` is stripped unless the peer is a loopback
reverse proxy. SSRF guard lives in `ssrf-guard-core`.

### 6) SPA hosting — `server/src/spa.rs`, `spa_routes.rs`

Resolves the asset root from `FIVEROUTER_WEB_DIST`, then `SPA_DIR`, else
`web/dist`. Serves hashed assets with long-lived caching, everything else with
revalidation, and falls back to `index.html` for client-side routes. A checkout
with no built SPA still serves the API and answers 404 for pages.

## Request Lifecycle (`/v1/chat/completions`)

1. `routes/chat` parses the body and detects the client format.
2. Combo expansion replaces the requested model with the combo's member sequence.
3. An account is selected for the chosen provider (multi-account fallback order).
4. `translator-dispatch` converts the request to the provider's format.
5. The executor performs the upstream call; streaming responses are framed back
   to the client format.
6. Failures advance to the next account/member; 401/403 retries once after a
   token refresh.
7. Usage and a request detail row are recorded before the stream closes.

## Data Model and Storage Map

All state is SQLite (`<DATA_DIR>/db/data.sqlite`): provider connections, API
keys and per-key model access, combos, proxy pools, settings, usage daily
rollups, usage history and request details. `_meta` holds the schema version and
migration markers.

## Deployment Topology

- **Docker** — multi-stage `Dockerfile`: a Node stage builds the SPA, a Rust
  stage compiles `server`, and a small Alpine runtime ships the binary, the
  built SPA and Node (only for the optional pxpipe helper). Defaults:
  `PORT=60606`, `DATA_DIR=/app/data`.
- **Bare binary** — `cargo build --release -p server`, with `SPA_DIR` pointing
  at a built `web/dist`.
- **CLI** — the `5router` npm package ships the release binary plus the SPA and
  spawns it with the same env contract.

## Failure Modes and Resilience

- An unbuilt or missing SPA degrades to API-only; pages 404 rather than error.
- A provider 5xx/429 advances the fallback chain; tokens refresh once on 401/403.
- MITM and browser lanes answer explicit 501/503 rather than pretending to work.
- Corrupt or absent config files fall back to documented defaults; the DB layer
  re-runs migrations on open.
