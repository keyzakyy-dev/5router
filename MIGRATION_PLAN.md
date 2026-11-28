# Rencana Migrasi 9Router → Rust

Status: **FINAL** — semua keputusan sudah dikunci user (2026-11-25). Tidak ada kode Rust dan tidak ada kode frontend baru ditulis; tidak ada file asli diubah.
Basis: `rust-anything analyze` (schema `rust-anything/analyze@1`), baca kode `src/`, `open-sse/`, `src/lib/db/`, `custom-server.js`, `next.config.mjs`, `docs/whole-apps.md`, `docs/faq.md`, plus Fase 0 spike (replay 5/5 stabil ×3) dan baseline visual UI (180 capture per run × 3 run).

---

> **Status implementasi (2026-11-27).** Bagian 0–10 di bawah adalah **rencana**
> yang dikunci sebelum kode ditulis; angka di dalamnya (303 unit, "0 kode Rust",
> estimasi 5–7 wave) adalah keadaan saat itu, bukan status sekarang. Status
> nyata hari ini ada di `rust/MAP.md` §5 dan `rust/DECISIONS.md`:
>
> * **176/176 route backend JS punya padanan Rust** (dihitung dari
>   `src/app/api/**/route.js` terhadap `.route()` di `rust/crates/server/src`);
>   tidak ada route yang hilang.
> * `/v1/*` + `/v1beta/*` dilayani penuh, termasuk kontrol akses per-API-key
>   (ADR-137…141).
> * Scheduler latar (refresh token OAuth, watchdog tunnel) dan CLI `9router show`
>   hidup di binary yang sama (ADR-144/145).
> * Gap audit penutupan ditutup (ADR-146): refresh token di semua jalur
>   inferensi, retry sekali pada 401/403, buffer log konsol dengan stream nyata,
>   method yang hilang, kontrak `POST /providers/{id}/test`, `mask_key`.
> * Parity route dijaga test otomatis yang **menjalankan router**
>   (`crates/server/tests/route_parity.rs`, ADR-147), bukan menghitung path.
> * `cargo test --workspace` 1853 lulus / 0 gagal; `cargo fmt --check` dan
>   `cargo clippy --workspace --all-targets -D warnings` bersih.
> * **Sisa yang disengaja** (bukan stub tersembunyi, lihat `rust/MAP.md` §5):
>   MITM proxy manager (501 eksplisit `mitm_manager_unavailable`), proxy
>   halaman login Xiaomi, embed aset frontend (SPA), dan launcher/tray Node
>   (`cli/cli.js`). Executor web
>   (`muse`/`chatgpt`/`gemini`/`grok`/`uc`/`veoaifree`), jalur video
>   `executorDriven`, `/api/providers/web-login`, dan `pruneProfileCaches`
>   **sudah diport** (ADR-153, ADR-154, ADR-155).
> * **Batas RAM browser**: `NINEROUTER_BROWSER=off` mematikan semua lane browser
>   (503). Teardown memakai group-kill dan Chromium dijalankan dengan flag hemat
>   (ADR-155). Bagian ini **belum diuji runtime** — hanya diport dari semantik
>   sumber, karena menjalankan Chromium dilarang pada pekerjaan ini.

## 0. Ringkasan

Hasil akhir yang dituju: **satu binary Rust** yang melayani API **dan** UI.

- Backend: axum + tokio. Kontrak HTTP, auth, schema SQLite, env, port 20128, format error, path data — **identik byte-per-byte** dengan yang sekarang.
- Frontend: **Next.js TIDAK dipertahankan**. UI dipindah ke Vite + React SPA, aset di-embed ke binary (rust-embed) dan disajikan dari origin yang sama dengan API (`index.html` fallback). Tampilan harus **100% identik** (§10).
- `analyze`: 303 unit, 149.555 LOC, 4 package. 216 `ready`, 80 `caution`, 6 `blocked`, 1 `keep`. 170 parse error (kebanyakan file `.jsx`/dashboard — diport manual sebagai Track B, bukan sebagai unit port baris-per-baris).
- rust-anything **mendukung** server: `app record --http` merekam di level HTTP, `app front-door` membuat axum yang mem-proxy route yang belum diport, `app wire --route` memindahkan route satu per satu, `app lift` mencabut proxy. Tidak ada auto-rewrite — kode Rust ditulis di `port.rs`/glue, diverifikasi `diff` + `gate` + `app replay`.
- Dua track berjalan **paralel** setelah Fase 0 lulus: **Track A** (backend) dan **Track B** (frontend). Keduanya bertemu di Fase 10.
- Estimasi realistis: 5–7 wave, tiap wave berhenti untuk checkpoint. Wave 2 (`open-sse/translator` + `executors`) adalah 38% LOC dan bagian paling berisiko.

### 0.1 Keputusan final (ringkas; detail §9)

| ID | Keputusan |
|---|---|
| D-A | **cli-tools diport ke Rust** di Fase 9 (bukan tetap JS). |
| D-B | Cloud sync **memang sudah dihapus** dari repo (bukti `git log -S`). Tidak masuk scope. |
| D-C | MITM, tunnel Tailscale, updater, tray = **helper JS opsional di luar binary Rust**; route-nya membalas error eksplisit atau meneruskan ke helper. `lift` fallback-0 hanya menghitung route in-scope. |
| D-D | **Direvok.** Frontend masuk scope: Next dibuang, diganti Vite + React SPA, UI 100% identik. |
| D-E | Framing biner (kiro/cursor/commandcode) diport di **Fase 5c** dengan fixture biner byte-exact. |
| D-F | `tests/` JS dipertahankan sebagai suite paralel + sumber `--inputs`/baseline. |
| D-G | Pengecualian bar `gate` 3× LOC untuk `chatCore`/translator, dicatat di ADR. |

---

## 1. Fakta `analyze` (task 1)

### 1.1 Unit per kategori

| Kategori | Jumlah | Arti |
|---|---|---|
| ready | 216 | Port langsung, dependensi jelas |
| caution | 80 | Ada risiko (regex dinamis, refleksi, class inheritance) |
| blocked | 6 | Dynamic code (`eval`/`new Function`/import komputasi) |
| keep | 1 | `src/shared/hooks/` (kode UI, tetap di JS) |

### 1.2 Unit `blocked` dan keputusannya

| Unit | Alasan | Rencana |
|---|---|---|
| `custom-server.js` | dynamic code | **Tidak diport sebagai unit** — digantikan `rust/app` (axum) yang mengambil alih entry point. Semantik IP/peer-token dipindah ke middleware Rust (§7). |
| `open-sse/services/` | dynamic code | Ditelusuri saat wave 2; executor yang memakai `eval` di-rewrite idiomatik (bukan port baris-per-baris). |
| `src/lib/pxpipe/` | dynamic code | Fitur opsional pre-translate. Fase 5; jika blocker tidak terurai, tetap di JS lewat fallback sampai lift. |
| `cli/cli.js`, `cli/src/cli/tray/` | dynamic code | **Di luar scope** (paket CLI tetap JS). Tray = helper JS opsional (D-C). |
| `scripts/` | dynamic code | **Di luar scope** (tooling dev). |

### 1.3 Wave (urutan port yang disarankan analyze)

| Wave | Unit | LOC | Isi |
|---|---|---|---|
| w0 | 183 | 21.489 | Leaf murni: config, schema, translator helpers, utils, repos DB, auth primitives |
| w1 | 22 | 16.079 | Registry provider (152 file), executor `default.js`, capabilities |
| w2 | 23 | 56.795 | `open-sse/translator/*` (direct routes), executor provider-specific, `chatCore.js` |
| w3 | 8 | 6.123 | `src/sse/handlers`, account selection, token refresh, usage/request-details |
| w4 | 4 | 4.329 | Route `/api/*` dashboard, OAuth flows, tunnel/MITM |
| w5 | 2 | 1.594 | Bootstrap/instrumentation, scheduler, wiring akhir |

Catatan: wave dari `analyze` murni berdasarkan graf import. Urutan eksekusi di §8 memecah w0 jadi dua (murni → I/O) supaya kriteria selesai terukur lebih awal.

### 1.4 Fit dependensi (ringkas; detail §6)

`good`: uuid, better-sqlite3→rusqlite, undici→reqwest, bcryptjs, jose→jsonwebtoken, ajv→jsonschema, chalk, enquirer, ora.
`unknown` (wajib diputuskan): next, open-sse (internal), confbox (TOML/YAML/JSON parse), node-machine-id, @aws-sdk/credential-providers, @node-saml/node-saml, node-forge, socks-proxy-agent, sql.js, open, esbuild, figlet/chalk-animation/gradient-string, systray/systray2, zustand.

---

## 2. Dukungan rust-anything untuk server Next.js (task 2)

**Verdict: didukung penuh, tanpa perlu alternatif.** `docs/whole-apps.md` §Servers menyatakan persis kebutuhan kita:

- `--http` menandai command yang menyalakan server; port dari `PORT` atau `{port}`.
- Request direkam dari baris `curl` di docs, `--inputs` JSONL (`{"name","method","path","headers","body"}`), dan trap otomatis. Case disimpan di `rust/app-cases/http/<case>.toml` + `.body`.
- `--fresh <file|folder>` menyalin snapshot ke workdir baru tiap start → aman untuk `data.sqlite`.
- `--effects http` menjalankan sink HTTP lokal (via `HTTP_PROXY`/`http_proxy`/`RUST_ANYTHING_HTTP_SINK`) dan merekam setiap request keluar: **inilah stub upstream provider yang diminta di task 5**, dengan `--effect-response 'METHOD /path=STATUS BODY'` untuk membekukan respons provider.
- `--db-dump "sqlite3 <db> .dump"` merekam state DB setelah tiap request; `--db-reset` mengembalikan ke state awal. Ini memberi bukti schema-identik secara otomatis.
- `app front-door` = axum yang menjalankan Next di port lain dan mem-proxy semua route yang belum diport. `app wire --route 'GET /api/x/{id}'` memindahkan route. `RUST_ANYTHING_UNIT_<NAME>=original` = kill switch per unit.
- `--ready-timeout 180` untuk start Next yang lambat; `--pace 50` untuk kerja pasca-respons.

Satu hal yang **tidak** disediakan: `app record` tidak menyalakan server Next lewat `npm run start` secara langsung pada `custom-server.js` — kita rekam lewat `node custom-server.js` (lihat §2.1), karena itu entry point yang sebenarnya dipakai user.

### 2.1 Command Fase 0 yang sudah dijalankan (hasil: GO)

```bash
# spike: DATA_DIR sementara, DB dibangun oleh app sendiri, upstream stub di 127.0.0.1:20999
rust-anything app record . --http --inputs tests/spike/inputs.jsonl --no-traps \
  --normalize timestamps \
  --db-dump 'sqlite3 "$(find "$PWD" -name data.sqlite -print -quit)" .dump' \
  -- sh tests/spike/run-original.sh
rust-anything app replay .                     # 5/5, stabil 3× berturut-turut
```

Pelajaran yang mengikat semua fase berikutnya:

- `--normalize timestamps` **wajib**. Tanpa itu wildcard `[..]` dari dua run original tidak cocok dengan run ketiga (menit berbeda), replay gagal 3 dari 5 case.
- `$DATA_DIR` tidak diekspor ke shell `--db-dump`/`--db-reset`. Pakai `find "$PWD" -name data.sqlite`, jangan `"$DATA_DIR/..."`.
- `--db-dump` berjalan di folder case, **tidak** melihat `$DATA_DIR` asli.
- `--fresh tests/spike/data` menyalin dataset ke `<cwd>/tests/spike/data`; `run-original.sh` menolak start (exit 64) jika tidak menemukan `db/data.sqlite`, sehingga skrip tidak pernah bisa menyentuh `~/.9router` asli.

Loop per unit setelah Fase 3:

```bash
rust-anything app front-door .                 # rust/app: axum, semua route di-proxy
rust-anything app wire . <unit> --route 'POST /v1/chat/completions'
# tulis glue rust/app/src/units/<unit>.rs, lalu:
rust-anything app wire . <unit>                # 100%, fallback turun
rust-anything app lift .                       # Fase 10
```

### 2.2 Batasan yang perlu diterima

- `app replay` membandingkan body respons dengan wildcard `[..]` untuk nilai yang berbeda antar dua run original (timestamp, id). Header `Date`/`Server` otomatis dibuang.
- SSE: case HTTP menyimpan body penuh; karena itu urutan chunk harus deterministik → stub upstream wajib membalas chunk dengan urutan dan delay tetap (§5.2).
- Error JS menjadi teks/nama error; port harus mengembalikan `Err("TypeError: ...")` yang sama, bukan pesan karangan.

---

## 3. Inventaris endpoint (task 3)

176 route file di `src/app/api/**/route.js`. Permukaan eksternal juga mencakup rewrite di `next.config.mjs`: `/v1/*`, `/v1`, `/codex/*`, `/responses`, `/systemone`, `/v1beta*` → `/api/*`. Kolom **Auth**:

- `public (key in handler)` — tidak dijaga dashboardGuard; kunci API diperiksa di handler (`requireApiKey` dari DB settings).
- `JWT` — butuh cookie `auth_token`.
- `JWT/CLI` — ada di `ALWAYS_PROTECTED` (JWT **atau** CLI token `x-9r-cli-token`), tidak pernah terbuka dari LAN.
- `LOCAL+JWT` — `LOCAL_ONLY` dulu (hanya loopback / CLI token), lalu JWT. 403 `Local only: CLI token required`.
- Kolom **Host** = route menjalankan proses/shell (`child_process`) atau membuka server sendiri (`createServer`) → butuh keputusan §9.


### 3.1 Tabel lengkap (176 route)

| # | Path | Methods | Auth | Stream | Host | Notes |
|---|------|---------|------|--------|------|-------|
| 1 | `/api/auth/login` | POST | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/dashboardSession |
| 2 | `/api/auth/logout` | POST | public (key in handler) | - | - | imports @/lib/auth/dashboardSession |
| 3 | `/api/auth/oidc/callback` | GET | public (key in handler) | - | - | imports @/lib/auth/oidc, @/lib/auth/dashboardSession |
| 4 | `/api/auth/oidc/start` | GET | public (key in handler) | - | - | imports @/lib/auth/oidc, @/lib/auth/dashboardSession |
| 5 | `/api/auth/oidc/test` | POST | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/oidc |
| 6 | `/api/auth/reset-password` | POST | LOCAL+JWT | - | - | Reset dashboard password to default by clearing the stored hash. |
| 7 | `/api/auth/saml/acs` | POST | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/saml.js |
| 8 | `/api/auth/saml/metadata` | GET | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/saml |
| 9 | `/api/auth/saml/start` | GET | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/saml.js |
| 10 | `/api/auth/saml/test` | POST | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/saml.js |
| 11 | `/api/auth/status` | GET | public (key in handler) | - | - | imports @/lib/localDb, @/lib/auth/oidc |
| 12 | `/api/cli-tools/all-statuses` | GET | JWT | - | - | Batch endpoint: gather all CLI tool statuses in one round-trip |
| 13 | `/api/cli-tools/antigravity-mitm` | DELETE,GET,PATCH,POST | LOCAL+JWT | - | spawn | GET - Full MITM status (server + per-tool DNS) |
| 14 | `/api/cli-tools/antigravity-mitm/alias` | GET,PUT | LOCAL+JWT | - | - | GET - Get MITM aliases for a tool |
| 15 | `/api/cli-tools/claude-settings` | DELETE,GET,POST | JWT | - | spawn | Exa MCP def — reuse from coworkPlugins (DRY). |
| 16 | `/api/cli-tools/cline-settings` | DELETE,GET,POST | JWT | - | spawn | cline-settings |
| 17 | `/api/cli-tools/codewhale-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js |
| 18 | `/api/cli-tools/codex-profiles` | DELETE,GET,POST | JWT | - | - | GET - List all custom profiles from ~/.codex/*.config.toml |
| 19 | `/api/cli-tools/codex-settings` | DELETE,GET,POST | JWT | - | spawn | Flatten confbox-parsed TOML into a writable object, preserving nested  |
| 20 | `/api/cli-tools/copilot-settings` | DELETE,GET,POST | JWT | - | - | Resolve chatLanguageModels.json path per OS |
| 21 | `/api/cli-tools/cowork-mcp-registry` | GET | JWT | - | - | Filter out claude.ai-mediated servers (broken in 3p) and tenant-requir |
| 22 | `/api/cli-tools/cowork-mcp-tools` | POST | JWT | SSE | - | Probe MCP server: initialize + tools/list. No auth header — works for  |
| 23 | `/api/cli-tools/cowork-settings` | DELETE,GET,POST | LOCAL+JWT | - | spawn | Inject CLI token header into entries pointing at our local /api/mcp/ b |
| 24 | `/api/cli-tools/crush-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js |
| 25 | `/api/cli-tools/deepseek-tui-settings` | DELETE,GET,POST | JWT | - | spawn | Simple TOML parser for key = "value" and [section] patterns |
| 26 | `/api/cli-tools/devin-settings` | GET | JWT | - | spawn | Mirror the executor's resolveDevinBin discovery so the dashboard's sta |
| 27 | `/api/cli-tools/droid-settings` | DELETE,GET,POST | JWT | - | spawn | Check if droid CLI is installed (via which/where or config file exists |
| 28 | `/api/cli-tools/forge-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js |
| 29 | `/api/cli-tools/grok-build-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js, open-sse/providers/capabilities.js |
| 30 | `/api/cli-tools/hermes-profiles` | GET | JWT | - | - | GET - List every Hermes profile on this machine (default home + ~/.her |
| 31 | `/api/cli-tools/hermes-settings` | DELETE,GET,POST | JWT | - | spawn | Profile comes from ?profile= on GET (all-statuses calls GET() with no  |
| 32 | `/api/cli-tools/jcode-settings` | DELETE,GET,POST | JWT | - | spawn | jcode-settings |
| 33 | `/api/cli-tools/kilo-settings` | DELETE,GET,POST | JWT | - | spawn | kilo-settings |
| 34 | `/api/cli-tools/omp-settings` | DELETE,GET,POST | JWT | - | spawn | Build standard 9Router provider block for models.yml |
| 35 | `/api/cli-tools/openclaw-settings` | DELETE,GET,POST | JWT | - | spawn | OpenClaw 2026.5.x writes agents[].model as either a plain string |
| 36 | `/api/cli-tools/opencode-settings` | DELETE,GET,PATCH,POST | JWT | - | spawn | opencode "variants" built from the levels 9Router itself offers for a  |
| 37 | `/api/cli-tools/pi-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js, @/shared/utils/piModels |
| 38 | `/api/cli-tools/smelt-settings` | DELETE,GET,POST | JWT | - | spawn | imports ../resolveApiKey.js |
| 39 | `/api/combos` | GET,POST | JWT | - | - | Validate combo name: only a-z, A-Z, 0-9, -, _ |
| 40 | `/api/combos/[id]` | DELETE,GET,PUT | JWT | - | - | Validate combo name: only a-z, A-Z, 0-9, -, _ |
| 41 | `/api/combos/presets` | GET,POST | JWT | - | - | GET /api/combos/presets?source=cursor/claude — preview items |
| 42 | `/api/headroom/extras` | DELETE,GET,POST | JWT | - | - | imports @/lib/headroom/detect, @/lib/headroom/process |
| 43 | `/api/headroom/proxy/[...path]` | ANY | LOCAL+JWT | - | - | imports @/lib/localDb, @/lib/headroom/detect |
| 44 | `/api/headroom/restart` | POST | JWT | - | - | imports @/lib/localDb, @/lib/headroom/process |
| 45 | `/api/headroom/start` | POST | LOCAL+JWT | - | - | imports @/lib/localDb, @/lib/headroom/process |
| 46 | `/api/headroom/status` | GET | JWT | - | - | imports @/lib/localDb, @/lib/headroom/detect |
| 47 | `/api/headroom/stop` | POST | LOCAL+JWT | - | - | imports @/lib/headroom/process |
| 48 | `/api/health` | GET,OPTIONS | public (key in handler) | - | - | health |
| 49 | `/api/init` | GET | public (key in handler) | - | - | This API route is called automatically to initialize app |
| 50 | `/api/keys` | GET,POST | JWT | - | - | GET /api/keys - List API keys |
| 51 | `/api/keys/[id]` | DELETE,GET,PUT | JWT | - | - | GET /api/keys/[id] - Get single key |
| 52 | `/api/locale` | POST | public (key in handler) | - | - | imports @/i18n/config |
| 53 | `/api/mcp/[plugin]/message` | POST | LOCAL+JWT | - | - | imports @/lib/mcp/stdioSseBridge |
| 54 | `/api/mcp/[plugin]/sse` | GET | LOCAL+JWT | SSE | - | imports @/lib/mcp/stdioSseBridge |
| 55 | `/api/media-providers/tts/deepgram/voices` | GET | JWT | - | - | imports @/lib/localDb |
| 56 | `/api/media-providers/tts/elevenlabs/models` | GET | JWT | - | - | imports @/lib/localDb, open-sse/handlers/ttsCore.js |
| 57 | `/api/media-providers/tts/elevenlabs/voices` | GET | JWT | - | - | imports @/lib/localDb, open-sse/handlers/ttsCore.js |
| 58 | `/api/media-providers/tts/inworld/voices` | GET | JWT | - | - | imports @/lib/localDb |
| 59 | `/api/media-providers/tts/minimax/voices` | GET | JWT | - | - | imports @/lib/localDb |
| 60 | `/api/media-providers/tts/voices` | GET | JWT | - | - | imports @/lib/ttsVoices.js |
| 61 | `/api/models` | GET,PUT | JWT | - | - | GET /api/models - Get models with aliases |
| 62 | `/api/models/alias` | DELETE,GET,PUT | JWT | - | - | GET /api/models/alias - Get all aliases |
| 63 | `/api/models/availability` | GET,POST | JWT | - | - | imports @/lib/localDb |
| 64 | `/api/models/catalog-sync` | GET,POST | JWT | - | - | GET /api/models/catalog-sync - Sync status and what the catalog curren |
| 65 | `/api/models/custom` | DELETE,GET,POST | JWT | - | - | Whitelist capability keys to boolean values — ignore anything else |
| 66 | `/api/models/disabled` | DELETE,GET,POST | JWT | - | - | GET /api/models/disabled?providerAlias=xxx |
| 67 | `/api/models/test` | POST | JWT | - | - | POST /api/models/test - Ping a single model via internal completions o |
| 68 | `/api/oauth/[provider]/[action]` | GET,POST | JWT | - | - | GET /api/oauth/[provider]/authorize - Generate auth URL |
| 69 | `/api/oauth/codex/bulk-import` | POST | JWT | - | - | imports @/models, @/lib/oauth/providers |
| 70 | `/api/oauth/codex/import-token` | POST | JWT | - | - | imports @/models, @/lib/oauth/providers |
| 71 | `/api/oauth/commandcode/auto-import` | GET | JWT | - | - | auto-import |
| 72 | `/api/oauth/cursor/auto-import` | GET | LOCAL+JWT | - | spawn | auto-import |
| 73 | `/api/oauth/cursor/import` | GET,POST | JWT | - | - | imports @/lib/oauth/services/cursor, @/models |
| 74 | `/api/oauth/gitlab/pat` | POST | JWT | - | - | imports @/models |
| 75 | `/api/oauth/grok-cli/bulk-import` | POST | JWT | - | - | imports @/models, @/lib/oauth/providerHelpers |
| 76 | `/api/oauth/iflow/cookie` | POST | JWT | - | - | imports @/models |
| 77 | `/api/oauth/kiro/api-key` | POST | JWT | - | - | imports @/lib/oauth/services/kiro, @/models |
| 78 | `/api/oauth/kiro/auto-import` | GET | LOCAL+JWT | - | - | auto-import |
| 79 | `/api/oauth/kiro/import` | POST | JWT | - | - | imports @/lib/oauth/services/kiro, @/models |
| 80 | `/api/oauth/kiro/import-cli-proxy` | POST | JWT | - | - | imports @/models, @/lib/oauth/kiroExternalIdp |
| 81 | `/api/oauth/kiro/social-authorize` | GET | JWT | - | - | imports @/lib/oauth/utils/pkce, @/lib/oauth/services/kiro |
| 82 | `/api/oauth/kiro/social-exchange` | POST | JWT | - | - | imports @/lib/oauth/services/kiro, @/models |
| 83 | `/api/oauth/xiaomi-mimo/api-key` | POST | JWT | - | - | imports @/models |
| 84 | `/api/oauth/xiaomi-mimo/auto-import` | GET | JWT | - | - | imports open-sse/shared/mimoAccount.js |
| 85 | `/api/oauth/xiaomi-mimo/login/start` | POST | JWT | - | - | imports @/lib/mimoLoginSession |
| 86 | `/api/oauth/xiaomi-mimo/login/status` | GET | JWT | - | - | imports @/lib/mimoLoginSession |
| 87 | `/api/oauth/zed/auto-import` | GET | LOCAL+JWT | - | - | imports @/lib/oauth/utils/zedCredentials |
| 88 | `/api/oauth/zed/import` | POST | JWT | - | - | imports @/models, open-sse/shared/zedAuth.js |
| 89 | `/api/pricing` | DELETE,GET,PATCH | JWT | - | - | imports @/lib/localDb.js, open-sse/providers/pricing.js |
| 90 | `/api/provider-nodes` | GET,POST | JWT | - | - | GET /api/provider-nodes - List all provider nodes |
| 91 | `/api/provider-nodes/[id]` | DELETE,PUT | JWT | - | - | PUT /api/provider-nodes/[id] - Update provider node |
| 92 | `/api/provider-nodes/validate` | POST | JWT | - | - | Fetch with timeout wrapper |
| 93 | `/api/providers` | GET,POST | JWT | - | - | GET /api/providers - List all connections |
| 94 | `/api/providers/[id]` | DELETE,GET,PUT | JWT | - | - | GET /api/providers/[id] - Get single connection |
| 95 | `/api/providers/[id]/models` | GET | JWT | - | - | Model discovery must identify as the same Codex CLI version as inferen |
| 96 | `/api/providers/[id]/overrides` | GET,PUT | JWT | - | - | Validation at the trust boundary — the UI also validates, but this is  |
| 97 | `/api/providers/[id]/test` | POST | JWT | - | - | POST /api/providers/[id]/test - Test connection |
| 98 | `/api/providers/[id]/test-models` | POST | JWT | - | - | imports @/lib/localDb, open-sse/config/providerModels.js |
| 99 | `/api/providers/client` | GET | JWT | - | - | imports @/lib/localDb, @/lib/oauth/providers |
| 100 | `/api/providers/kilo/free-models` | GET | JWT | - | - | In-memory cache with TTL |
| 101 | `/api/providers/suggested-models` | GET | JWT | - | - | suggested-models |
| 102 | `/api/providers/test-batch` | POST | JWT | - | - | POST /api/providers/test-batch - Test multiple connections by group |
| 103 | `/api/providers/validate` | POST | JWT | SSE | - | Probe a webSearch/webFetch provider using its searchConfig/fetchConfig |
| 104 | `/api/providers/web-login` | DELETE,GET,POST | JWT | - | - | GET /api/providers/web-login            → supported provider list |
| 105 | `/api/proxy-pools` | GET,POST | JWT | - | - | GET /api/proxy-pools - List proxy pools |
| 106 | `/api/proxy-pools/[id]` | DELETE,GET,PUT | JWT | - | - | GET /api/proxy-pools/[id] - Get proxy pool |
| 107 | `/api/proxy-pools/[id]/test` | POST | JWT | - | - | POST /api/proxy-pools/[id]/test - Test proxy pool entry |
| 108 | `/api/proxy-pools/cloudflare-deploy` | POST | JWT | - | - | Relay worker source code deployed to Cloudflare |
| 109 | `/api/proxy-pools/deno-deploy` | POST | JWT | - | - | imports @/models |
| 110 | `/api/proxy-pools/netlify-deploy` | POST | JWT | - | - | POST /api/proxy-pools/netlify-deploy |
| 111 | `/api/proxy-pools/vercel-deploy` | POST | JWT | - | - | Relay function source code deployed to Vercel |
| 112 | `/api/pxpipe/health` | POST | JWT | - | - | GET mirrors POST so the card can probe on page load without a mutation |
| 113 | `/api/pxpipe/install` | POST | JWT | - | - | npm install can legitimately take minutes on a cold cache. |
| 114 | `/api/pxpipe/logs` | GET | JWT | - | - | imports @/lib/pxpipe/install.js, @/lib/pxpipe/events.js |
| 115 | `/api/pxpipe/restart` | POST | JWT | - | - | Reload the in-process module (picks up an upgraded install without a s |
| 116 | `/api/pxpipe/start` | POST | JWT | - | - | "Start" in library mode = warm the in-process transform module. |
| 117 | `/api/pxpipe/stats` | GET | JWT | - | - | imports @/lib/pxpipe/events.js |
| 118 | `/api/pxpipe/status` | GET | JWT | - | - | imports @/lib/localDb, @/lib/pxpipe/service.js |
| 119 | `/api/pxpipe/stop` | POST | JWT | - | - | "Stop" in library mode = drop the in-process module; requests fail ope |
| 120 | `/api/settings` | GET,PATCH | JWT | - | - | Secrets must never be mass-assigned from request body (CWE-915) |
| 121 | `/api/settings/database` | GET,POST | JWT/CLI | - | - | CLI token requests are already trusted (local machine); skip password  |
| 122 | `/api/settings/proxy-test` | POST | JWT | - | - | imports @/lib/network/proxyTest |
| 123 | `/api/settings/require-login` | GET | public (key in handler) | - | - | imports @/lib/localDb |
| 124 | `/api/shutdown` | POST | JWT/CLI | - | - | shutdown |
| 125 | `/api/tags` | GET,OPTIONS | JWT | - | - | imports open-sse/config/ollamaModels.js |
| 126 | `/api/translator/console-logs` | DELETE,GET | JWT | - | - | imports @/lib/consoleLogBuffer |
| 127 | `/api/translator/console-logs/stream` | GET | JWT | SSE | - | imports @/lib/consoleLogBuffer |
| 128 | `/api/translator/load` | GET | JWT | - | - | load |
| 129 | `/api/translator/save` | POST | JWT | - | - | save |
| 130 | `/api/translator/send` | POST | JWT | SSE | - | imports @/lib/localDb.js, open-sse/index.js |
| 131 | `/api/translator/translate` | POST | JWT | - | - | imports open-sse/services/provider.js, open-sse/translator/index.js |
| 132 | `/api/tunnel/disable` | POST | LOCAL+JWT | - | - | imports @/lib/tunnel, @/lib/localDb |
| 133 | `/api/tunnel/enable` | POST | LOCAL+JWT | - | - | imports @/lib/tunnel, @/lib/localDb |
| 134 | `/api/tunnel/status` | GET | JWT | - | - | Survive hot reload; one cache per process. Only tunnel/tailscale probe |
| 135 | `/api/tunnel/tailscale-check` | GET | LOCAL+JWT | - | spawn | imports @/lib/tunnel, @/mitm/manager |
| 136 | `/api/tunnel/tailscale-disable` | POST | LOCAL+JWT | - | - | imports @/lib/tunnel, @/lib/localDb |
| 137 | `/api/tunnel/tailscale-enable` | POST | LOCAL+JWT | - | - | imports @/lib/tunnel, @/lib/localDb |
| 138 | `/api/tunnel/tailscale-install` | POST | LOCAL+JWT | SSE | spawn | imports @/lib/tunnel, @/mitm/manager |
| 139 | `/api/usage/[connectionId]` | GET | JWT | - | - | Ensure proxyFetch is loaded to patch globalThis.fetch |
| 140 | `/api/usage/[connectionId]/claude-reset` | POST | JWT | - | - | Ensure proxyFetch is loaded to patch globalThis.fetch |
| 141 | `/api/usage/[connectionId]/codex-reset-credits` | GET,POST | JWT | - | - | Ensure proxyFetch is loaded to patch globalThis.fetch |
| 142 | `/api/usage/chart` | GET | JWT | - | - | imports @/lib/usageDb |
| 143 | `/api/usage/history` | GET | JWT | - | - | imports @/lib/usageDb |
| 144 | `/api/usage/logs` | GET | JWT | - | - | imports @/lib/usageDb |
| 145 | `/api/usage/providers` | GET | JWT | - | - | imports @/lib/requestDetailsDb, @/lib/localDb |
| 146 | `/api/usage/request-details` | GET | JWT | - | - | imports @/lib/usageDb |
| 147 | `/api/usage/request-logs` | GET | JWT | - | - | imports @/lib/usageDb |
| 148 | `/api/usage/stats` | GET | JWT | - | - | imports @/lib/usageDb |
| 149 | `/api/usage/stream` | GET | JWT | SSE | - | imports @/lib/usageDb |
| 150 | `/api/v1` | GET,OPTIONS | public (key in handler) | - | - | v1 |
| 151 | `/api/v1/api/chat` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/chat.js, open-sse/translator/index.js |
| 152 | `/api/v1/audio/speech` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/tts.js |
| 153 | `/api/v1/audio/transcriptions` | OPTIONS,POST | public (key in handler) | - | - | Allow large audio uploads — 5min for processing large files |
| 154 | `/api/v1/audio/voices` | GET,OPTIONS | public (key in handler) | - | - | Provider → internal voices API. Edge/local-device share the generic en |
| 155 | `/api/v1/chat/completions` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/chat.js, open-sse/translator/index.js |
| 156 | `/api/v1/embeddings` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/embeddings.js |
| 157 | `/api/v1/images/generations` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/imageGeneration.js |
| 158 | `/api/v1/messages` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/chat.js, open-sse/translator/index.js |
| 159 | `/api/v1/messages/count_tokens` | OPTIONS,POST | public (key in handler) | - | - | count_tokens |
| 160 | `/api/v1/models` | GET,OPTIONS | public (key in handler) | - | - | Qoder shares one live resolver across intl (qoder) and CN (qoder-cn);  |
| 161 | `/api/v1/models/[...model]` | GET,OPTIONS | public (key in handler) | - | - | URL slug → service kind(s). `web` covers both webSearch and webFetch. |
| 162 | `/api/v1/models/info` | GET,OPTIONS | public (key in handler) | - | - | id format: "{alias}/{modelId}" - alias may also be providerId |
| 163 | `/api/v1/responses` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/chat.js, open-sse/translator/index.js |
| 164 | `/api/v1/responses/compact` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/chat.js, open-sse/translator/index.js |
| 165 | `/api/v1/search` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/search.js |
| 166 | `/api/v1/systemone` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/systemone.js |
| 167 | `/api/v1/videos/[id]` | GET,OPTIONS | public (key in handler) | - | - | imports @/sse/handlers/videoGeneration.js |
| 168 | `/api/v1/videos/edits` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/videoGeneration.js |
| 169 | `/api/v1/videos/extensions` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/videoGeneration.js |
| 170 | `/api/v1/videos/generations` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/videoGeneration.js |
| 171 | `/api/v1/web/fetch` | OPTIONS,POST | public (key in handler) | - | - | imports @/sse/handlers/fetch.js |
| 172 | `/api/v1beta/models` | GET,OPTIONS | public (key in handler) | - | - | imports @/shared/constants/models |
| 173 | `/api/v1beta/models/[...path]` | OPTIONS,POST | public (key in handler) | SSE | - | Gemini model id charset (matches sanitizeGeminiFunctionName); blocks p |
| 174 | `/api/version` | GET | public (key in handler) | - | - | Survive hot reload; one cache per process |
| 175 | `/api/version/shutdown` | POST | JWT/CLI | - | - | Shutdown app to release file locks for manual update |
| 176 | `/api/version/update` | POST | JWT/CLI | - | spawn | imports @/lib/appUpdater |

---

## 4. Schema SQLite (task 4)

Lokasi (identik, wajib): `$DATA_DIR/db/data.sqlite`. `DATA_DIR` default `~/.9router` (Windows `%APPDATA%/9router`; path Unix diabaikan di Windows; EACCES → default). Turunan: `$DATA_DIR/db/backups/`, `$DATA_DIR/jwt-secret`. File legacy `db.json`, `usage.json`, `disabledModels.json`, `request-details.json` di `$DATA_DIR`.

PRAGMA saat buka (wajib sama): `journal_mode=WAL`, `synchronous=NORMAL`, `temp_store=MEMORY`, `mmap_size=30000000`, `cache_size=-64000`, `foreign_keys=ON`, `busy_timeout=5000`.

`SCHEMA_VERSION = 2`.

| Tabel | Kolom | Index |
|---|---|---|
| `_meta` | `key TEXT PK`, `value TEXT NOT NULL` | — |
| `settings` | `id INTEGER PK CHECK(id=1)`, `data TEXT NOT NULL` (JSON) | — |
| `providerConnections` | `id TEXT PK`, `provider`, `authType`, `name`, `email`, `priority INTEGER`, `isActive INTEGER DEFAULT 1`, `data TEXT NOT NULL` (JSON sisa), `createdAt`, `updatedAt` | `idx_pc_provider`, `idx_pc_provider_active(provider,isActive)`, `idx_pc_priority` |
| `providerNodes` | `id`, `type`, `name`, `data TEXT`, `createdAt`, `updatedAt` | `idx_pn_type` |
| `proxyPools` | `id`, `isActive`, `testStatus`, `data TEXT`, `createdAt`, `updatedAt` | `idx_pp_active`, `idx_pp_status` |
| `apiKeys` | `id`, `key TEXT UNIQUE NOT NULL`, `name`, `machineId`, `isActive`, `createdAt`, `accessRestricted INTEGER DEFAULT 0`, `accessAllow TEXT` | `idx_ak_key` |
| `combos` | `id`, `name TEXT UNIQUE NOT NULL`, `kind`, `models TEXT NOT NULL` (JSON), `createdAt`, `updatedAt` | `idx_combo_name` |
| `kv` | `scope`, `key`, `value TEXT`, `PRIMARY KEY(scope,key)` | `idx_kv_scope` |
| `usageHistory` | `id INTEGER PK AUTOINCREMENT`, `timestamp`, `provider`, `model`, `connectionId`, `apiKey`, `endpoint`, `promptTokens INTEGER DEFAULT 0`, `completionTokens INTEGER DEFAULT 0`, `cost REAL DEFAULT 0`, `status`, `tokens TEXT`, `meta TEXT` | `idx_uh_ts(timestamp DESC)`, `idx_uh_provider`, `idx_uh_model`, `idx_uh_conn` |
| `usageDaily` | `dateKey TEXT PK`, `data TEXT NOT NULL` | — |
| `requestDetails` | `id`, `timestamp`, `provider`, `model`, `connectionId`, `status`, `data TEXT NOT NULL` | `idx_rd_ts(timestamp DESC)`, `idx_rd_provider`, `idx_rd_model`, `idx_rd_conn` |

Scope `kv` yang dipakai: `modelAliases`, `customModels` (kunci `providerAlias|id|type`), `mitmAlias`, `pricing`, `disabledModels`.

### 4.1 Mekanik yang harus direplikasi

1. **Boot sequence** (`migrate.js`): deteksi fresh (`_meta` kosong) → `pruneOldBackups()` → buat `_meta` → baca `backupSchemaVersion`; jika bukan fresh dan versi lebih rendah → `backupDbLite` ke `backups/schema-<from>-to-<to>-<ver>-<YYYYMMDD-HHMMSS>/` (gagal backup = lanjut dengan warning) → jalankan migrasi berversi (`MIGRATIONS` per `version`, dalam transaksi, set `schemaVersion`) → `syncSchemaFromTables` (CREATE TABLE IF NOT EXISTS, `ALTER TABLE ADD COLUMN` untuk kolom baru dengan PK/UNIQUE di-strip, index idempotent) → set `backupSchemaVersion` → impor legacy JSON sekali jika fresh+ada legacy dan marker `.migrated-from-json` belum ada → set `appVersion`, `migratedAt`.
2. **Impor legacy** memakai `importWithAssertion`: insert baris satu-satu, lalu `SELECT COUNT(*)`; jika jumlah tidak sama → `MigrationAborted`, transaksi rollback, `db.json` dipertahankan, marker tidak ditulis, boot berikutnya mencoba lagi. Ini **harus** dipertahankan (data-loss guard).
3. **Backup** `backupDbLite`: `ATTACH DATABASE '<dest>' AS bak`, untuk tiap tabel di `sqlite_master` **kecuali `requestDetails`**: `CREATE TABLE bak.<t>` (SQL asli dengan `CREATE TABLE` diganti) + `INSERT INTO bak.<t> SELECT * FROM main.<t>`, lalu `DETACH`. `KEEP_BACKUPS = 3`, prune berdasarkan mtime.
4. **Adapter chain** (driver.js) memilih: `bun:sqlite` → `better-sqlite3` (dilewati di Bun dan Node ≥ 24 karena SIGSEGV) → `node:sqlite` (Node ≥ 22.5) → `sql.js`. Di Rust hanya satu jalur: `rusqlite` (bundled). Perbedaan yang terlihat user: `sql.js` tidak punya WAL nyata — bukan masalah karena Rust selalu punya sqlite asli. Yang harus **sama**: file harus dibaca/ditulis sqlite biasa, tanpa kolom tambahan.
5. **NUL byte**: `withNullByteSafeParams` membuang `\0` dari parameter string di boundary bind untuk semua driver. Rust: lakukan di lapisan repo (`sanitize_param`), bukan di driver, supaya perilakunya identik.
6. **Verifikasi**: `app record --db-dump 'sqlite3 ... .dump'` pada fixture → `app replay` membandingkan dump. Kriteria: dump identik byte-per-byte (kecuali urutan baris yang di-wildcard). Tambahan: golden DB dari user nyata dibuka Rust tanpa error dan CRUD menghasilkan dump yang sama.

---

## 5. Panggilan keluar + stub lokal (task 5)

### 5.1 Inventaris

| Keluar | Sumber | Protokol | Catatan |
|---|---|---|---|
| 148+ provider upstream | `open-sse/providers/registry/*.js` (152 file), `open-sse/executors/*` | HTTPS REST / SSE / protobuf / EventStream | Mayoritas OpenAI-compatible; kiro/cursor/commandcode punya framing biner sendiri |
| OAuth authorize/token/refresh | `src/lib/oauth/*`, `src/app/api/oauth/*` | HTTPS + PKCE, redirect lokal | Google, xAI, Kiro, Cursor, Qoder, Zed, Minimax, Cline, dll |
| OAuth discovery | `*.well-known/openid-configuration` | HTTPS JSON | OIDC login dashboard |
| SAML IdP | `@node-saml/node-saml` | redirect + POST form | Opsional, env-driven |
| Katalog model | `src/lib/modelCatalog/sync.js` | `GET https://models.dev/api.json` harian | delay 60s saat boot, retry 30m, tulis atomik |
| Cek versi | `src/app/api/version/route.js` | `GET https://registry.npmjs.org/<pkg>/latest` | |
| Updater | `src/lib/updater/updater.js` | spawn `npm i -g`, server lokal `/update/status` | |
| Tunnel Tailscale | `src/lib/tunnel/tailscale/*` | spawn `tailscale`; unduh `pkgs.tailscale.com/stable/*`, `tailscale.com/install.sh` | |
| SearXNG | `open-sse/config/runtimeConfig.js` `SEARXNG_URL` (default `http://localhost:8888/search`) | HTTP | Provider pencarian web |
| Cloud sync | — | — | **Dihapus dari repo** (D-B): commit `3cca2252` mencabut `src/app/api/cloud/*` + scheduler + util. Tidak ada panggilan keluar. Sisa: settings `cloudUrl`/`isCloudEnabled` (nilai tersimpan, tanpa I/O) dan kartu `NEXT_PUBLIC_CLOUD_URL`. |
| SwiftBar/notifikasi | `src/lib/updater`, tray | lokal | |
| Proxy keluar | `src/lib/network/*`, `open-sse/utils/proxyFetch.js` | SOCKS/HTTP CONNECT | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY` (+huruf kecil) dan `NINE_ROUTER_PROXY_URL`/`NINE_ROUTER_NO_PROXY`/`NINE_ROUTER_PROXY_MANAGED` |

### 5.2 Stub lokal

| Stub | Cara | Yang dibekukan |
|---|---|---|
| **Upstream provider** | `app record --effects http` → sink HTTP lokal, plus `--effect-response 'POST /v1/messages=200 @fixtures/anthropic.json'`; karena HTTPS tidak bisa dibaca sink, arahkan `HTTPS_PROXY`/base URL provider ke sink via `--effect-env` | Status, header penting, body JSON; request yang dikirim (method/URL/body) ikut direkam |
| **SSE upstream** | server stub kecil (satu file) yang membalas `text/event-stream` dengan chunk tetap: `message_start` → `content_block_start` → `content_block_delta` (×N tetap) → `content_block_stop` → `message_delta` → `message_stop`, tanpa delay acak | Urutan byte chunk identik; dipakai sebagai target `--effect-response` (body dari file) |
| **Translator/SSE keluar** | Fixture byte-exact di `tests/fixtures/sse/`, dibandingkan langsung: `data: {json}\n\n` dengan urutan kunci chunk yang sudah dipatok `open-sse/utils/sse.js`: `id, object, created, model, choices[].{index,delta,finish_reason}` | Urutan kunci & pemisah `\n\n` |
| **Katalog model** | `--effect-env` arahkan ke file/lokal URL, atau `MODEL_CATALOG_URL`-style override baru (butuh ADR) | JSON `models.dev` |
| **Cek versi / updater** | Sink HTTP + `--effect-response` | Versi & log updater |
| **SearXNG** | `SEARXNG_URL` → stub lokal yang mengembalikan hasil pencarian tetap | Body hasil |
| **OAuth** | Authorization endpoint tidak dipanggil di test; token/refresh lewat `--effect-response` (200 dengan token tetap). PKCE diverifikasi unit-test (base64url + SHA-256) | Token JSON |
| **Cloud sync** | Tidak ada yang perlu distub — fitur sudah dihapus (D-B) | — |
| **Tailscale/MITM** | Di luar `app replay` (spawn proses sistem). Unit murninya (parse status, pilih URL installer) diuji unit-test | — |

Catatan penting: `--effects http` merekam **request keluar**, jadi port yang mengirim body berbeda (mis. urutan field JSON, header hilang) akan gagal replay. Ini bukti bagus, bukan gangguan.

---

### 5.3 Stub upstream: cara yang dipakai dan alternatifnya

**Dipilih (tanpa patch kode produksi):** koneksi provider bertipe `openai-compatible` menyimpan `baseUrl` di DB (`providerConnections.data`). Isi `baseUrl = http://127.0.0.1:20999/v1` pada fixture spike → executor `default.js` memanggil stub. Ini jalur kelas satu, bukan hook test: tidak ada modifikasi `src/` atau `open-sse/`, dan `ssrfGuard` tidak memblokir loopback pada jalur chat.

Tidak ada env var yang meng-override base URL executor chat (dicek: `HTTP_STATUS`, proxy env hanya mengatur proxy, bukan target).

**Alternatif yang ditolak:**

| Alternatif | Kenapa tidak |
|---|---|
| Patch hook khusus-test di salinan repo | Menyimpang dari "file asli tidak diubah" untuk verifikasi; hasil rekaman tidak membuktikan build asli. Hanya dipakai jika suatu provider tidak punya `baseUrl` yang bisa dikonfigurasi. |
| `HTTPS_PROXY` + CA lokal (MITM test) | Membutuhkan sertifikat root di trust store, rapuh, dan `proxyFetch` sendiri punya jalur proxy — menggandakan risiko. Tidak perlu selama jalur `baseUrl` ada. |

Provider yang **tidak** punya `baseUrl` (kiro/cursor/commandcode dengan framing biner, OAuth provider hardcoded): di Fase 5c rekam dengan `--effects http` bila memungkinkan; jika tidak, fixture byte-exact direkam lewat salinan khusus-test dan dicatat di ADR fase itu.

---

## 6. npm → crate (task 6)

| npm | Crate | Fit | Catatan |
|---|---|---|---|
| next | `axum` + `tokio` + `tower-http` | none (diganti) | Rewrite Next → router axum eksplisit; `custom-server.js` → `axum::serve` + middleware |
| better-sqlite3 / sql.js / `node:sqlite` | `rusqlite` (feature `bundled`) | good | Satu jalur; `sql.js` tidak diperlukan |
| undici | `reqwest` (rustls) + `reqwest::Proxy` | good | Proxy HTTP/HTTPS; SOCKS via feature `socks` |
| socks-proxy-agent | `reqwest` feature `socks` | good | |
| jose | `jsonwebtoken` | good | HS256, cookie `auth_token` |
| bcryptjs | `bcrypt` atau `argon2` | good | **Harus bcrypt** — hash password user lama harus tetap valid |
| ajv | `jsonschema` | good | Untuk validasi request provider |
| uuid | `uuid` (v4) | good | Id harus tetap format uuid v4 |
| node-machine-id | `machine-uid` atau baca langsung (`/etc/machine-id`, `IOPlatformUUID`, registry) | partial | **Nilai harus identik**; machineId ikut ke format API key → salah = semua key user invalid. Default salt hardcoded `endpoint-proxy-salt` (`src/shared/utils/machineId.js:50`), `API_KEY_SECRET` default `endpoint-proxy-api-key-secret` (`src/shared/utils/apiKey.js:3`) — keduanya harus dipakai huruf-per-huruf |
| node-forge | `rcgen` + `rustls` | partial | Sertifikat MITM self-signed |
| @node-saml/node-saml | `samael` | partial | Login dashboard opsional; route SAML in-scope, diuji dengan stub IdP |
| @aws-sdk/credential-providers | `aws-config` | partial | Hanya beberapa provider; bisa ditunda |
| confbox | `serde_json` + `toml` + `serde_yaml` | good | Parse config CLI (codex TOML, opencode JSON…) |
| open | `open` crate | good | |
| chalk / ora / enquirer / figlet / chalk-animation / gradient-string | `owo-colors`/`indicatif`/`dialoguer` | good | Hanya `cli/` (di luar scope) |
| ws | `tokio-tungstenite` | good | Dipakai provider tertentu |
| zustand / react / monaco / recharts / dnd-kit | — | — | Dashboard (out of scope) |
| esbuild | — | — | Build-time (out of scope) |
| systray / systray2 | `tray-icon` | partial | `cli/` (out of scope) |
| node:child_process (exec/spawn) | `tokio::process::Command` | good | CLI-tools routes, updater, tailscale, mitm |
| node:crypto | `ring`/`sha2`,`hmac`,`rand`,`getrandom` | good | API key CRC HMAC-SHA256, PKCE |
| node:fs | `std::fs` + `tokio::fs` | good | |
| node:http (createServer) | `axum`/`hyper` | good | Server OAuth callback, updater status, MITM |

Tambahan yang dipakai arsitektur Rust (tidak ada padanan npm, memang perlu): `tower` (middleware), `tracing` + `tracing-subscriber`, `serde`/`serde_json` dengan `preserve_order` (urutan kunci JSON!), `anyhow`/`thiserror`, `bytes`, `futures` (`StreamExt` untuk SSE), `indexmap` (urutan kunci/kolom), `dashmap`/`parking_lot` (state global), `tokio-cron-scheduler` atau `tokio::time` untuk scheduler.

**Penting**: `serde_json` default mengurutkan kunci secara alfabetis hanya jika tanpa `preserve_order`; fitur `preserve_order` (via `indexmap`) wajib untuk respons yang urutan kuncinya bermakna (`choices`, chunk SSE, body provider).

---

## 7. Risiko perilaku JS vs Rust (task 7)

Hitungan risiko dari `analyze`: async 221, exceptions 206, ordered-collections 98, json 86, string-offsets 75, clock-and-random 72, regex-syntax 31, number-semantics 31, dynamic-regex 10, dynamic-typing 9, class-inheritance 8, reflection 5, dynamic-code 3, generators 1.

| # | Risiko | Di mana | Aturan port |
|---|---|---|---|
| R1 | **Urutan kunci JSON** | body respons `/v1/*`, chunk SSE, body provider, `settings.data` | `serde_json` + `preserve_order`; struct dengan `#[serde(rename)]` dan urutan field = urutan JS. Bukti: fixture byte-exact + `--effects http`. |
| R2 | **Angka** | token counts, cost REAL, `created` unix detik | JS number = f64. Gunakan `i64` hanya untuk penghitung bulat; `created` = `i64` detik. `cost` = `f64`. Jangan pernah format float dengan `{}` Rust (menulis `0.1` beda); pakai jalur serialisasi serde. Hindari `usize` untuk nilai yang masuk JSON. |
| R3 | **String offset** | translator memotong string berdasar indeks | JS = UTF-16 code unit. Rust = byte. Untuk potongan yang dihitung JS, gunakan helper `utf16` (port `src/utf16.rs` ala rust-anything) atau bekerja dengan `Vec<u16>` lalu encode ulang. |
| R4 | **Unicode** | sanitasi nama model, regex provider, header | `to_lowercase()` Rust ≈ `toLowerCase()` JS kecuali karakter langka; untuk pencocokan nama provider pakai lowercase ASCII eksplisit. Validasi header: byte ASCII. |
| R5 | **Tanggal / zona waktu** | `usageDaily.dateKey`, timestamp di DB, log | Kunci tanggal JS = **tanggal lokal** (`toLocaleDateString`/manual getFullYear…). Rust: `chrono::Local`. Timestamp = ISO-8601 UTC via `toISOString()` → `chrono::Utc` + format `%Y-%m-%dT%H:%M:%S%.3fZ` (milidetik **selalu 3 digit**). |
| R6 | **Regex** | 31 unit; 10 regex dinamis | `regex` crate tidak mendukung lookaround/backref. Pakai `fancy-regex` untuk pola yang butuh. `\w`/`\b`/`\d`/case-insensitive Rust Unicode-aware; JS tanpa flag `u` ASCII-only → set `unicode(false)` atau kelas eksplisit. 10 regex dinamis: port dengan menyusun pola dari konstanta, jangan `Regex::new` dari input user (ReDoS). |
| R7 | **Async / event loop** | seluruh `open-sse`, route handler | JS single-thread = tidak ada data race, urutan efek deterministik. Rust: satu tokio runtime multi-thread. Aturan: **state bersama** dijaga `Arc<Mutex<...>>`/`DashMap`; operasi yang di JS atomik-by-default (read-modify-write counter usage) wajib di dalam satu lock. Jangan `tokio::spawn` untuk pekerjaan yang di JS berurutan. |
| R8 | **Singleton global** | `usageRepo` buffer, `consoleLogBuffer`, mutex seleksi akun, scheduler token refresh, katalog | JS module-level state = satu instance proses. Rust: satu `AppState` di `axum::State`, dibuat sekali; timer = task tokio dengan `unref`-like shutdown (batal saat sinyal berhenti). Perilaku flush: usage buffer 5 detik/20 batch, console log 100ms/50 baris, requestDetails 200 records/20 batch/5 detik/5KB — pertahankan angkanya. |
| R9 | **Exception vs Result** | 206 unit | Setiap `throw` menjadi `Err`. Nama error: `Err("TypeError: ...")` agar `gate` cocok. Route handler: error tak tertangkap di JS → 500; di Rust `Result` → 500 dengan bentuk `{error:{message,type,code}}` yang sama. |
| R10 | **Clock & random** | `created`, id request, `Math.random` keyId | `Math.random` → `rand`; hasil berbeda, jadi id di-wildcard di record. Format keyId (6 char `a-z0-9`) tetap. `now()` dipakai di banyak tempat → lewat satu modul `clock` supaya bisa dipin saat record (`--pin-clock` tidak tersedia untuk server; andalkan wildcard). |
| R11 | **Ordered collections** | 98 unit, registry provider, combo fallback | JS `Map`/objek mempertahankan urutan sisip; Rust `HashMap` tidak. Gunakan `IndexMap`/`BTreeMap` sesuai urutan asli. Urutan koneksi provider (`priority`, `createdAt`) menentukan fallback → harus deterministik dan sama. |
| R12 | **Dynamic typing** | body provider JSON, `data TEXT` di DB | Port bertipe, tapi DB tetap JSON opaque: simpan sebagai `serde_json::Value` dengan `preserve_order` dan tulis ulang persis. Jangan normalisasi `null`/`undefined` → key hilang di JS, jangan tulis `null`. |
| R13 | **Header / IP** | `custom-server.js`, `dashboardGuard`, limiter | Pertahankan: `X-Forwarded-For` hanya dipercaya bila peer loopback; token peer (`NINEROUTER_PEER_TOKEN`) dicap lalu di-strip sebelum handler; IP asli dipakai limiter lewat `x-9r-real-ip`. Di axum ini middleware (ambil peer dari `ConnectInfo<SocketAddr>`, **bukan** dari header). **Wajib:** `isLocalRequest()` direplikasi 1:1 (`x-9r-via-proxy` absen + peer loopback + Origin loopback bila ada). Uji: XFF palsu dan peer non-loopback ke `/api/auth/reset-password` → **403**. **Selama transisi front door bind `127.0.0.1`.** |
| R14 | **Timeout & retry** | upstream fetch, refresh token | `reqwest` tanpa timeout default = menggantung; set timeout dari `HTTP_STATUS`/timeout runtime config. JS `AbortController` → `tokio::time::timeout`. |
| R15 | **SSE flush** | semua stream | JS menulis chunk segera; Rust `axum::response::sse` juga. Jangan buffer (`BufWriter` tanpa flush). Keepalive `data: ping` bila ada di route lama → tetap. |
| R16 | **NUL byte di binding sqlite** | semua repo | `sanitize_param` membuang `\0` sebelum bind (sama seperti `withNullByteSafeParams`). |
| R17 | **JSON number → string** | token usage dari provider | JS `Number` bisa presisi hilang >2^53; Rust `i64` lebih presisi. Jangan "memperbaiki" nilai; parsing harus mengikuti jalur JS (f64 → i64 bila bulat). |
| R18 | **Class inheritance / reflection** (13 unit) | executor base class | Rust: trait + enum dispatch. Reflection (5) biasanya dynamic import executor → tabel statis di Rust. |
| R19 | **process.env saat runtime** | proxy, config, auth | Rust membaca env sekali di boot ke `Config`, kecuali yang di JS dibaca per-request (proxy managed, `DISABLE_BACKGROUND_TOKEN_REFRESH`). Yang per-request: baca ulang, sama seperti JS. |

---

## 8. Urutan port bertahap + kriteria selesai (task 8)

Aturan umum tiap fase: **lulus `gate`** untuk setiap crate, `app replay` tetap **100%**, **fallback rate turun**, dan tidak ada perubahan kontrak (endpoint, body, error, schema).

### Fase 0 — Prasyarat (tanpa kode Rust) — **SELESAI, GO**
- Data spike: `DATA_DIR` sementara di `/tmp`, DB dibangun oleh app sendiri (API key palsu + node `openai-compatible` palsu). `~/.9router` asli **tidak** disentuh. Tidak ada kredensial nyata.
- Upstream di-stub di `127.0.0.1:20999` lewat `baseUrl` koneksi `openai-compatible` di DB — jalur stub tanpa patch kode produksi (lihat §5.2).
- Case: `GET /api/health`, `GET /v1/models`, `POST /v1/chat/completions` (non-stream), + case tambahan. `app replay` = **5/5, stabil 3× berturut-turut** dengan `--normalize timestamps`.
- Baseline visual UI: 30 state × 3 viewport × 2 tema = 180 capture per run, 3 run (540 total), harness `tests/ui-baseline/capture.mjs`.
- **Gate**: original 100% lulus replay & baseline stabil (flaky 0). Keduanya terpenuhi → **GO**.

### Fase 1 — Leaf murni (wave 0, ±21k LOC)
Unit: `open-sse/config/*`, `open-sse/translator/schema/*`, `open-sse/utils/*`, `src/shared/utils/*`, `src/lib/db/{schema,paths,version,helpers}`, `src/lib/auth/{loginLimiter,dashboardSession-crypto}`, `open-sse/providers/capabilities`, `providerModels`.
- **Selesai bila**: setiap crate `gate` hijau; `cargo test` di `rust/app` lulus; helper murni (API key HMAC, crc8, JWT sign/verify, PKCE, dateKey, sanitize) punya test Rust yang mencocokkan fixture JS; `app replay` tak berubah (belum ada route).
- Catatan: `providerModels.js` ikut di sini supaya baseline provider bisa diverifikasi lewat `tests/__baseline__/verify-providers.mjs`.

### Fase 2 — DB layer + repos
Unit: `src/lib/db/index.js`, `migrate.js`, `backup.js`, `driver`-equivalent, `repos/*` (settings, connections, nodes, proxyPools, apiKeys, combos, kv, usage, usageDaily, requestDetails).
- **Selesai bila**: buka DB fixture → `app replay` dengan `--db-dump` identik; impor legacy JSON menghasilkan dump yang sama; `backupDbLite` menghasilkan file dengan tabel sama dan tanpa `requestDetails`; `ALTER TABLE` additive sama; row-count assertion memicu abort pada kasus buatan.
- Ini **tidak** memerlukan server: crate unit + test.

### Fase 3 — Front door + route baca-saja (wave 0–1 parsial)
Unit: `src/dashboardGuard.js` semantik → middleware axum; `custom-server.js` semantik → bootstrap axum; route: `/api/health`, `/api/init`, `/api/version`, `/api/settings`, `/api/providers` (GET), `/api/combos` (GET), `/api/keys` (GET), `/v1/models`, `/api/auth/*`.
- **Selesai bila**: `app front-door` + `app replay` 100% dengan fallback turun untuk route tersebut; `RUST_ANYTHING_UNIT_<X>=original` mengembalikan ke JS; header/cookie/status sama; guard order terbukti (403/401 dan pesannya sama).
- **Kritis keamanan**: middleware IP/peer-token lebih dulu; tanpa itu jangan wire route apa pun. **Selama transisi front door bind `127.0.0.1`** — jangan expose dua server ke LAN.
- Uji wajib: request ber-`X-Forwarded-For` palsu dan request dari peer non-loopback ke route `LOCAL_ONLY` (`/api/auth/reset-password`, `tunnel/*`, `headroom/start|stop|proxy`, `/api/mcp/*`) harus **403** lewat front door. Semantik `isLocalRequest()` (`x-9r-via-proxy` absen + peer loopback + Origin loopback) direplikasi 1:1.
  - **Baseline perilaku yang sudah diukur di Node asli** (Fase 0, server di-bind `0.0.0.0`, route `POST /api/auth/reset-password`): (A) loopback + JWT + `X-Forwarded-For: 8.8.8.8` + `x-9r-real-ip: 8.8.8.8` palsu → **403**; (B) peer non-loopback (IP LAN) + JWT → **403**; (C) peer non-loopback + `X-Forwarded-For: 127.0.0.1` → **403**; (D) loopback tanpa auth → **403**; (E) kontrol positif loopback + JWT tanpa spoof → **200** `{"success":true}`. Rust harus mereproduksi kelima hasil ini persis.
  - Dua kunci yang membuat spoof gagal dan tidak boleh hilang di port: `x-9r-real-ip` hanya dipercaya bila `x-9r-peer-token` sama dengan `NINEROUTER_PEER_TOKEN` proses (`src/lib/auth/trustedPeer.js`), dan peer diambil dari socket TCP di `custom-server.js` — bukan dari header mana pun.
  - **Catatan keamanan**: pengujian ini mengganti password pada DB sementara (`DATA_DIR=/tmp/...`), bukan `~/.9router`.
  - **Temuan keamanan (terukur)**: `HOSTNAME=127.0.0.1` **diabaikan** oleh `next start` — socket mendengarkan `*:PORT` (`ss -ltnp` → `*:20133`), dan `GET http://<IP-LAN>:<PORT>/api/health` → **200**. Jadi server lama terbuka ke LAN apa pun nilai `HOSTNAME`. Port Rust **wajib** bind eksplisit dari `HOSTNAME` (default `127.0.0.1` bila tidak diset), dan ini harus diuji (`ss` menunjukkan alamat yang benar), bukan diasumsikan. Proteksi `LOCAL_ONLY` tetap menahan (LAN `POST /api/auth/reset-password` → 403), tapi itu lapisan kedua, bukan pengganti bind.

### Fase 4 — Registry provider + executor default (wave 1)
Unit: 152 file `open-sse/providers/registry/*` (bulk, bisa beberapa subagent per wave), `executors/default.js`, `executors/base` trait, proxyFetch/proxy.
- **Selesai bila**: `verify-providers.mjs`, `verify-aliases.mjs`, `verify-oauth-urls.mjs` hijau terhadap crate Rust (bandingkan tabel yang diekspor, bukan JS); `--effects http` membuktikan request keluar identik (URL, method, header wajib, body).

### Fase 5 — Translator + chatCore + SSE (wave 2, ±57k LOC — fase terberat)

Dipecah tiga supaya tiap bagian punya bukti sendiri.

**Fase 5a — OpenAI-compatible (jalur mayoritas).**
Unit: `open-sse/translator/*` direct route `openai:*`, `handlers/chatCore.js`, non-streaming/streaming, `utils/sse.js`, `/v1/chat/completions`, `/v1/models`, `/v1/responses`.
- **Selesai bila**: fixture SSE byte-exact untuk jalur OpenAI-compatible; non-stream body identik; `--effects http` identik; tool-calls lulus fixture; `/v1/models` identik.

**Fase 5b — Anthropic.**
Unit: translator `claude:*` + `anthropic:*` direct routes, `/v1/messages`, thinking blocks, `is_error`, tool ids.
- **Selesai bila**: fixture SSE Anthropic byte-exact (thinking + tool_use), non-stream identik, konversi gambar non-base64 lulus.

**Fase 5c — Framing biner (D-E).**
Unit: executor kiro (EventStream), cursor (protobuf), commandcode (NDJSON).
- **Selesai bila**: fixture biner byte-exact direkam **dulu** sebelum port; tanpa fixture fase ini tidak dimulai; `--effects http` identik di level request upstream.

### Fase 6 — Orchestrasi (wave 3)
Unit: `src/sse/handlers/chat.js` (requireApiKey, combo expansion, bypass), `src/sse/services/auth.js` (strategi, mutex, sticky round-robin), `backgroundTokenRefresh`, `usage`/`requestDetails` write path, `/api/usage/*`, `/api/usage/stream`.
- **Selesai bila**: uji fallback multi-akun (429 → akun berikut, semua rate-limited → bentuk `{allRateLimited,retryAfter,...}` sama); combo fallback urutannya sama; refresh timer berhenti saat shutdown; usage counter bertambah sama setelah N request (cek dump).

### Fase 7 — OAuth + route dashboard sisa (wave 4)
Unit: `src/lib/oauth/*`, route `/api/oauth/*`, settings tulis, keys tulis, providers test/validate, headroom. MITM/tunnel/updater → helper (D-C): route membalas error eksplisit atau meneruskan ke helper.
- **Selesai bila**: flow OAuth start→callback dengan stub token 200 menghasilkan koneksi tersimpan identik (dump); `verify-oauth-urls.mjs` hijau.

### Fase 8 — Bootstrap, scheduler (wave 5)
Unit: `instrumentation.js`, `bootstrap.js`, `initializeApp.js`, katalog sync, token-refresh scheduler, usage flush.
- **Selesai bila**: semua crate `gate` hijau; timer berhenti bersih saat shutdown; usage buffer flush dengan angka yang sama (5 dtk/20 batch, console log 100 ms/50 baris, requestDetails 200 record/20 batch/5 dtk/5KB).

### Fase 9 — cli-tools (D-A)
Unit: 27 route `src/app/api/cli-tools/*`, parser config (`toml`, `serde_json`, `serde_yaml`), `resolveApiKey`, penulisan file config tool lain lewat `tokio::process`/`std::fs`.
- **Selesai bila**: untuk tiap tool, file config hasil tulis Rust **byte-identik** dengan hasil JS untuk input yang sama (fixture per tool: codex TOML, claude JSON, opencode, crush, droid, omp, kilo, …); `all-statuses` mengembalikan status yang sama; path per-OS sama.
- Keamanan: path file berasal dari home user, bukan input request; tidak ada shell string interpolation (pakai `Command` arg array).

### Fase 10 — Cabut Next, lift, satu binary
1. Sajikan SPA dari binary Rust (rust-embed, `index.html` fallback), hapus `src/app/**`, `src/proxy.js`, `next.config.mjs` dari jalur runtime.
2. Ganti semua route/stub front door dengan handler Rust.
3. `app lift` — hapus proxy Next & kill switch; `app replay --build target/release/<bin>` 100% dengan **fallback 0 pada route in-scope** (route helper D-C dikecualikan, dicatat di ADR).
4. **Selesai bila**: (a) replay 100%/stabil 3× pada binary Rust; (b) `capture.mjs --compare` = `differing: 0` untuk 180 capture; (c) port default 20128, `$DATA_DIR` sama, schema dump identik; (d) `node_modules`/Next tidak dibutuhkan saat runtime; (e) `npm run start` lama dan binary baru menerima API key, JWT, dan bcrypt hash yang sama (uji silang).

### Track B — Fase frontend (paralel Track A setelah Fase 0)

| Fase | Isi | Selesai bila |
|---|---|---|
| **B0** | Scaffold Vite + React 19 + Tailwind 4; salin `globals.css`, semua komponen `src/shared`, `src/components`, halaman apa adanya; `index.html` dengan title/meta/favicon/manifest/inline script identik; self-host font Inter dari `.next/static/media/*.woff2` yang sama. | Dev server SPA me-render halaman login & dashboard tanpa error; harness `--compare` bisa dijalankan terhadapnya. |
| **B1** | Ganti lapisan framework: `next/link`→router, `next/image`→`<img>` atribut identik, `next/dynamic`→`React.lazy`, `usePathname/useRouter/useSearchParams/useParams`→react-router; `NEXT_PUBLIC_*`→`window.__9R_ENV__`. | `--compare`: pixel 0 untuk halaman tanpa server component. |
| **B2** | Halaman server-component: `machineId` pre-inject, `notFound()`, `Suspense`/`CardSkeleton` quota, `console-log` tanpa `force-dynamic`. | `--compare` pixel 0 untuk dashboard/endpoint/cli-tools/quota/console-log/404. |
| **B3** | Semua state baseline: modal, dropdown, tooltip, validasi error, loading, 404, light+dark, 3 viewport. | 180/180 capture `differing: 0`, DOM/api/style/title/favicon sama. |
| **B4** | Embed ke binary (rust-embed), `index.html` fallback untuk route SPA, aset dari origin yang sama. | Capture terhadap binary Rust (bukan dev server) masih `differing: 0`. |



### 8.1 Metrik per checkpoint (wajib dilaporkan)
1. `app replay`: passed/total (harus 100%).
2. Fallback rate (harus monoton turun).
3. Jumlah crate `gate` hijau / total unit wave.
4. Diff schema: `--db-dump` identik.
5. Baseline: `verify-providers`, `verify-aliases`, `verify-oauth-urls`, `verify-no-regression` (tests/__baseline__).
6. Jumlah route dijawab Rust / 176.
7. (Track B) `capture.mjs --compare`: `differing` / 180 harus 0, per fase B1…B4.
   **Status 2026-11-28:** belum. Verifikasi fungsional 28 route + state berdata
   sintetis ada di `rust/DECISIONS.md` ADR-162; ia tidak menghasilkan
   screenshot/diff, jadi metrik ini **tetap belum terpenuhi**. Trailing-slash
   `308` sudah diport (ADR-166) tetapi ia bukan bagian dari metrik ini.
8. Uji silang identitas: API key dibuat Rust valid di Node & sebaliknya; `$DATA_DIR/jwt-secret` dibaca sama; hash bcrypt lama lulus di crate `bcrypt`; default `MACHINE_ID_SALT`/`API_KEY_SECRET` sama.
9. Uji keamanan transisi: front door bind `127.0.0.1`; request dengan `X-Forwarded-For` palsu **atau** dari non-loopback ke route `LOCAL_ONLY` (`/api/auth/reset-password`) tetap **403**.

---

## 9. Keputusan final (dikunci user)

| ID | Keputusan | Konsekuensi |
|---|---|---|
| **D-A** | cli-tools **diport ke Rust** di **Fase 9**. | 27 route `src/app/api/cli-tools/*` + parser TOML/JSON/YAML → `tokio::process` + `toml`/`serde_json`. Ditulis ke disk user: perilaku file harus identik (fixture byte-exact). |
| **D-B** | Cloud sync **sudah dihapus** dari repo. | Bukti: `3cca2252` menghapus `src/app/api/cloud/*`, `src/lib/initCloudSync.js`, `src/shared/services/cloudSyncScheduler.js`, `src/shared/services/initializeCloudSync.js`, `src/shared/utils/cloud.js`; `0baa2997` lebih awal. Branch: hanya `master`, `origin/master`, dua dependabot. **Residu** yang tetap harus dibawa: `settingsRepo.isCloudEnabled`/`getCloudUrl`, kartu `NEXT_PUBLIC_CLOUD_URL`, entri `.env.example`. Tidak ada logika sync untuk diport. |
| **D-C** | MITM, tunnel Tailscale, updater, tray = **helper JS opsional di luar binary**. | Route in-scope membalas error eksplisit (`helper not running`) atau meneruskan HTTP ke helper. `app lift` fallback-0 **hanya** menghitung route in-scope; route helper dikecualikan dan dicatat di ADR §cutover. |
| **D-D** | ~~Frontend di luar scope~~ **DICABUT.** Frontend masuk scope (§10). | Next.js dibuang sepenuhnya. Vite + React SPA, di-embed, satu origin. |
| **D-E** | Framing biner di **Fase 5c**, fixture biner byte-exact dulu. | Jangan mulai 5c tanpa fixture. |
| **D-F** | `tests/` JS tetap ada sebagai suite paralel + sumber `--inputs`/baseline. | Bukan target hijau. |
| **D-G** | Pengecualian bar `gate` 3× LOC untuk `chatCore.js`/translator. | Catat di `rust/DECISIONS.md`. |

---

## 10. Track B — Frontend (Vite + React SPA, UI 100% identik)

### 10.0 Batasan yang mengikat

Yang **boleh** berubah hanya lapisan framework: routing, data fetching, impor `next/*`. Yang **tidak boleh** berubah: markup, `className`, CSS, teks, ikon, gambar, font, urutan elemen, jarak, warna, animasi, perilaku interaksi, `<title>`, favicon, responsivitas.

Komponen & stylesheet **disalin apa adanya**. Versi library tidak berubah: React 19, Tailwind 4, zustand, recharts, monaco, dnd-kit. Setiap perubahan komponen yang terpaksa dilakukan → catat di `UI_CHANGELOG.md` (file, alasan, before/after) dan **wajib** lulus visual diff. Endpoint API baru hanya aditif, dicatat di ADR, dan hanya di tempat halaman memakai server component yang membaca data langsung.

### 10.1 (a) Halaman + endpoint `/api` yang dipanggilnya

31 file halaman/layout non-`api` di `src/app`. 14 server component, 17 client.

| Halaman | File | Tipe | Endpoint `/api` utama |
|---|---|---|---|
| root | `src/app/page.js` | server, `redirect('/dashboard')` | — |
| root layout | `src/app/layout.js` | server | — (font, theme script, metadata) |
| login | `src/app/login/page.js` | client | `/api/auth/login`, `/api/auth/status` |
| landing | `src/app/landing/page.js` | client | `/api/auth/status` |
| callback | `src/app/callback/page.js` | client | `/api/oauth/*` |
| dashboard layout | `src/app/(dashboard)/layout.js` | server | — (bungkus `DashboardLayout`) |
| dashboard | `.../dashboard/page.js` | **server** (`getMachineId()`) | `/api/keys`, `/api/models*`, `/api/combos*`, `/api/providers*`, `/api/provider-nodes*`, `/api/proxy-pools*`, `/api/oauth/*`, `/api/tunnel/*`, `/api/headroom/*`, `/api/pxpipe/*`, `/api/translator/*`, `/api/usage/*`, `/api/settings*`, `/api/cli-tools/*`, `/api/auth/*`, `/api/version/shutdown`, `/api/dashboard/chat/completions`, `/api/v1/embeddings`, `/api/v1/audio/transcriptions` |
| basic-chat | `.../basic-chat/page.js` | server (tipis) | `/api/dashboard/chat/completions`, `/api/models` |
| cli-tools | `.../cli-tools/page.js` | **server** (`getMachineId()`) | `/api/cli-tools/all-statuses`, `/api/cli-tools/<tool>-settings` |
| cli-tools detail | `.../cli-tools/[toolId]/page.js` | **server** (`params` + `notFound()` + `getMachineId()`) | `/api/cli-tools/*` |
| combos | `.../combos/page.js` | client | `/api/combos*`, `/api/models` |
| console-log | `.../console-log/page.js` | **server**, `dynamic = "force-dynamic"` | `/api/translator/console-logs`, `.../stream` |
| endpoint | `.../endpoint/page.js` | **server** (`getMachineId()`) | `/api/keys`, `/api/settings` |
| media-providers/[kind] | 4 file (`[kind]`, `[kind]/[id]`, `combo/[id]`, `web`) | client | `/api/providers`, `/api/provider-nodes`, `/api/combos`, `/api/settings`, `/api/tunnel/status` (terukur di baseline `media-nebius`) |
| mitm | `.../mitm/page.js` | server (tipis) | `/api/cli-tools/antigravity-mitm*` |
| profile | `.../profile/page.js` | client | `/api/settings*`, `/api/auth/*` |
| providers | 3 file | client | `/api/providers*`, `/api/models*` |
| proxy-pools | `.../proxy-pools/page.js` | client | `/api/proxy-pools*` |
| pxpipe | `.../pxpipe/page.js` | server (tipis) | `/api/pxpipe/*` |
| quota | `.../quota/page.js` | **server**, `Suspense` + `CardSkeleton` | `/api/usage/*`, `/api/providers*` |
| skills | `.../skills/page.js` | client | `/api/settings` |
| token-saver | `.../token-saver/page.js` | server (tipis) | `/api/translator/*` |
| translator | `.../translator/page.js` | client + `next/dynamic` | `/api/translator/*` |
| usage | `.../usage/page.js` | client | `/api/usage/*`, `/api/usage/stream` |
| pricing | `src/app/dashboard/settings/pricing/page.js` | client | `/api/pricing` |
| manifest | `src/app/manifest.js` | metadata route | — |

**Not found**: tidak ada `not-found.js`/`error.js`/`loading.js`/`template.js` di repo → Next memakai halaman 404 bawaan. Baseline visual sudah menangkapnya (`not-found`, `not-found-root`).

**Cakupan baseline vs halaman** (30 state; lihat `tests/ui-baseline/capture.mjs`):

| Halaman | State baseline | Catatan |
|---|---|---|
| `/login` | `login`, `login-error` | dua state: kosong dan submit gagal |
| `/landing` | `landing` | |
| `/callback` | `callback` | tanpa query OAuth → state `manual`; state `success` butuh query + `window.close` |
| `/dashboard` | `dashboard` | |
| `/dashboard/basic-chat` | `basic-chat` | |
| `/dashboard/cli-tools`, `/cli-tools/claude` | `cli-tools`, `cli-tools-claude` | |
| `/dashboard/combos` | `combos`, `combos-modal` | + buka modal Create Combo |
| `/dashboard/console-log` | `console-log` | stream SSE diblokir di harness (nondeterministik) |
| `/dashboard/endpoint` | `endpoint` | |
| `/dashboard/media-providers/{embedding,web}` | `media-embedding`, `media-web` | 2 dari 10 kind |
| `/dashboard/media-providers/embedding/nebius` | `media-nebius` | halaman dinamis `[kind]/[id]` |
| `/dashboard/media-providers/combo/[id]` | **belum tercakup** | butuh row `combos` dengan `kind` media di fixture DB; tambahkan di Fase B1 sebelum halaman ini dinyatakan selesai |
| `/dashboard/mitm` | `mitm` | |
| `/dashboard/profile` | `profile` | |
| `/dashboard/providers`, `/providers/new`, `/providers/claude` | `providers`, `providers-new`, `provider-detail` | halaman dinamis `[id]` diwakili `claude` |
| `/dashboard/proxy-pools` | `proxy-pools` | |
| `/dashboard/pxpipe` | `pxpipe` | |
| `/dashboard/quota` | `quota` | |
| `/dashboard/skills` | `skills` | |
| `/dashboard/token-saver` | `token-saver` | |
| `/dashboard/translator` | `translator` | |
| `/dashboard/usage` | `usage` | |
| `/dashboard/settings/pricing` | `pricing` | |
| 404 | `not-found`, `not-found-root` | dalam dashboard dan root |

### 10.2 (b) Dependensi fitur Next server + penggantinya

| Fitur Next | Pemakaian | Pengganti tanpa ubah tampilan |
|---|---|---|
| **Server component baca data** | `dashboard`, `endpoint`, `cli-tools`, `cli-tools/[toolId]` memanggil `getMachineId()` langsung | SPA tidak punya server render. Ganti dengan `machineId` dari **endpoint aditif** `GET /api/machine-id` (ADR) yang mengembalikan nilai yang sama, lalu render setelah fetch. Untuk 100% identik: skeleton/placeholder tidak boleh muncul bila sebelumnya tidak ada → pakai nilai awal kosong yang sama dengan render pertama Next, atau pre-inject `machineId` ke `index.html` saat penyajian (lebih disukai: tidak ada kedip, tidak ada endpoint baru). |
| **`dynamic = "force-dynamic"`** (console-log) | mencegah cache | Tidak relevan di SPA; hilangkan. |
| **`Suspense` + `CardSkeleton`** (quota) | fallback streaming | Pertahankan komponen `CardSkeleton` apa adanya; SPA merender loading yang sama secara eksplisit. |
| **`redirect()` / `notFound()`** (51 / 4 pemakai) | `src/app/page.js` redirect, `cli-tools/[toolId]` `notFound()` | `react-router` `<Navigate replace>` (URL akhir harus sama) dan `NotFound` route. |
| **`next/navigation`** (19 file): `useRouter` 12, `usePathname` 5, `useSearchParams` 4, `useParams` 4 | navigasi + i18n | `react-router` (`useNavigate`, `useLocation`, `useSearchParams`, `useParams`). Semantik URL wajib sama. |
| **`src/proxy.js` (middleware)** + matcher | guard dashboard, proxy mimo login | Pindah ke **backend Rust** sebagai middleware axum (§7 R13). Tidak ada padanan di SPA. |
| **`next/image`** (20 pemakaian, `width/height=32`, `sizes="32px"`, `loading="lazy"`, `decoding="async"`, `onError` sembunyikan) | ikon tool/provider | `images: { unoptimized: true }` → next/image **tidak** mengubah `src`. Ganti `<img>` dengan atribut identik: `width`, `height`, `sizes`, `loading`, `decoding`, `className`, `onError`. `next/image` menambahkan `style`/`srcset` kosong karena unoptimized — verifikasi di baseline bahwa markup `<img>` identik (sudah terekam di `.dom`). |
| **`next/font/google` (Inter)** | `--font-inter` di `<body className>` | **Wajib** self-host woff2 yang **sama**. Terukur di build sekarang: 8 file `.next/static/media/*.woff2`, `@font-face{font-family:Inter;font-weight:100 900;font-display:swap;unicode-range:…}` per subset, plus `@font-face{font-family:Inter Fallback;src:local(Arial);ascent-override:90.44%;descent-override:22.52%;line-gap-override:0.0%;size-adjust:107.12%}` dari `next/font` **yang ikut dirender** — tanpa fallback bertuning itu metrik teks berubah. Nilai persis: `--font-inter:"Inter", "Inter Fallback"` di kelas variabel yang dipasang di `<body>` (bukan `:root`). Baseline merekam `meta.fontFaces` (family\|weight\|style\|status) sebagai pembanding. `--font-sans` di `globals.css` tidak berubah → rantai fallback (`-apple-system`, `SF Pro Text`, …) tetap. |
| **`next/dynamic`** (2) | lazy chart/editor | `React.lazy` + `Suspense`; nama chunk berbeda tapi visual sama. |
| **`next/link`** (13) | navigasi | `react-router` `<Link>`; atribut `href` sama. |
| **`metadata`/`viewport`** | title `9Router - AI Infrastructure Management`, description, `icons.icon=/favicon.svg`, `themeColor=#0a0a0a` | `index.html` statis dengan `<title>`, `<meta>`, `<link rel=icon>`, `<meta name=theme-color>` **identik**. `manifest.js` → `manifest.webmanifest` statis dengan isi sama (name 9Router, start_url `/`, colors `#0a0a0a`, icons `/icons/icon-192.svg`). |
| **Inline pre-paint scripts** | theme + `fonts-loaded` | Disalin apa adanya ke `index.html`. **Kritis**: `fonts-loaded` menggerakkan `.material-symbols-outlined { opacity }` — menghilangkannya = ikon tak terlihat. |
| **`NEXT_PUBLIC_*`** (build-time) | `NEXT_PUBLIC_BASE_URL` (oidc/saml), `NEXT_PUBLIC_CLOUD_URL` (3 kartu + settingsRepo) | **Runtime**, bukan build-time: binary Rust menyuntik `<script>window.__9R_ENV__={...}</script>` ke `index.html` saat melayani, nilainya dari env proses. Kode memakai `window.__9R_ENV__` dengan fallback ke nilai lama. |
| **i18n** (`RuntimeI18nProvider`, cookie `locale`, DOM rewrite + double RAF pada `usePathname`) | semua halaman | `usePathname` → `useLocation`; perilaku rewrite + double RAF dipertahankan persis. Cookie `locale` dan `/api/locale` tidak berubah. |
| **`next/headers` (11, semua di route API)** | cookies/headers handler | Tidak ada di SPA; handler pindah ke Rust (`axum` extractor). |
| **`"use server"` (24, semua di route API)** | sebenarnya route handler, bukan server action | Hilang bersama route-nya. |
| **`next/server` import (141 file)** | `NextRequest`/`NextResponse` di route | Hilang bersama route; digantikan handler axum. |

### 10.3 (c) Beda render awal: SSR vs SPA

Halaman yang **bergantung SSR** dan berisiko beda tampilan saat pertama render:

| Halaman | Risiko | Cara menyamakan |
|---|---|---|
| `dashboard` | `machineId` dirender langsung (dipakai di contoh curl/endpoint) | Pre-inject `machineId` ke HTML, atau render dengan state awal identik sampai fetch selesai; **tidak boleh** ada flash "loading" yang di Next tidak ada. |
| `endpoint` | idem | idem |
| `cli-tools`, `cli-tools/[toolId]` | idem + `notFound()` | idem + route 404 sebelum render |
| `quota` | `Suspense` + `CardSkeleton` muncul singkat | Pertahankan skeleton dengan durasi/urutan yang sama; ukur dengan baseline `networkidle` |
| `console-log` | `force-dynamic`, isi log berubah | baseline sudah membekukan stream (`/api/translator/console-logs/stream` diblokir di harness) |
| semua | `fonts-loaded` gating ikon | Script pre-paint wajib ada sebelum bundle dieksekusi |

Kriteria penyamaan: setiap state baseline (loading, data kosong, ada data) harus dicapai di SPA dengan **kondisi pemicu yang sama**, dan screenshot-nya sama dengan golden.

### 10.4 (d) Konfigurasi runtime (bukan build-time)

`NEXT_PUBLIC_BASE_URL` dan `NEXT_PUBLIC_CLOUD_URL` sekarang di-inline saat build. Di SPA:
- `<script>window.__9R_ENV__ = {"baseUrl": "...", "cloudUrl": "..."}</script>` disuntik binary Rust dari env proses saat menyajikan `index.html`.
- Nilai default **identik** dengan default Next sekarang (kosong → fallback ke `location.origin` / `https://9router.com` sesuai kode yang ada).
- Diuji: ubah env, restart binary, UI memakai nilai baru tanpa rebuild.

### 10.5 (e) Kriteria selesai per halaman

Untuk **setiap** halaman × state × viewport × tema di baseline:

1. **Pixel diff 0** terhadap golden (`node tests/ui-baseline/capture.mjs --compare <dir>` → `differing: 0`).
2. **DOM ternormalisasi setara** (`.dom` sama setelah normalisasi hash build/script).
3. **Daftar request API sama** (`.api` sama persis: method + path).
4. **Title & favicon sama** (`.title`, `.meta.favicon`, `.meta.manifest`, `.meta.themeColor`).
5. **Computed style elemen kunci sama** (`.styles`: header/nav/main/h1/button/table/input).
6. **Font face sama** (`.meta.fontFaces`: family|weight|style|status).

Halaman dinyatakan selesai hanya bila keenam kriteria lulus.

---

## 11. Yang TIDAK termasuk

- `cli/` (paket launcher npm) — tetap JS.
- Helper opsional D-C (MITM, tunnel Tailscale, updater, tray) — di luar binary Rust.
- `scripts/`, deploy Cloudflare Workers.
- Perubahan API contract, format API key, cookie, port, schema, env, path file.
- Kode Rust & kode frontend: **belum ditulis**. Dokumen ini hanya rencana.

---

## 12. Langkah berikut setelah review

1. Tulis `rust/DECISIONS.md` (ADR: D-A…D-G + ADR endpoint aditif frontend) + `rust/MAP.md` dari dokumen ini.
2. Fase 1 (Track A) dan Fase B0 (Track B: scaffold Vite, salin komponen/CSS apa adanya, pasang harness `--compare`) dimulai paralel.
3. Checkpoint per fase; laporan wajib memuat metrik §8.1 + status `--compare`.

---

## 13. Rebrand 5Router (2026-11-28)

Identitas produk migrasi kini **5Router** (`FIVEROUTER`). Ini menyimpang dari target
parity di §1 secara sengaja, dan hanya pada identitas — kontrak perilaku tetap.

| Item | Original 9Router | 5Router |
|---|---|---|
| Port default | `20128` | `60606` |
| Bind default tanpa `HOSTNAME` | `0.0.0.0` | `127.0.0.1` |
| Data directory | `~/.9router` | `~/.5router` |
| Env SPA dist | `SPA_DIR` | `FIVEROUTER_WEB_DIST` (fallback `SPA_DIR`) |
| Launcher/tray | Next standalone | binary Rust `rust/target/*/server` |

**Konsekuensi terhadap §1/§4:**

- Paritas `getDataDir()` dipertahankan untuk nama upstream (`db_core::data_dir`
  tetap menghasilkan `.9router` bila `app_name` tidak diberikan), sedangkan
  `RuntimeConfig` server memberi `app_name = "5router"`. Crosscheck
  (`tests/compat/db-crosscheck.mjs`) tetap memakai oracle upstream.
- Port 20128 bukan lagi default binary Rust. Baris §1/§4/§9 yang menyebut
  "port identik" berlaku untuk *kontrak HTTP*, bukan nilai default.
- `~/.9router` **tidak** dibaca, ditulis, atau dihapus oleh 5Router.
  `~/.9router-rebrand` hanya dibaca sekali oleh launcher untuk disalin
  (SQLite `VACUUM INTO`), sumbernya tidak dihapus.
- Saklar env rebrand: `FIVEROUTER_*`, dengan `NINEROUTER_*` sebagai fallback baca
  untuk beberapa saklar (browser, peer token).
- Identifier wire yang dipertahankan: header `x-9router-token-saver`,
  `x-9router-connection-id`, `x-9r-*`, key `sk_9router`, field `has9Router`,
  provider key `9router` di config tool pihak ketiga, `~/.pi`, state
  `globalThis.__9R_*`. Semua ini kontrak yang dibaca tool lain atau oracle
  sumber; menggantinya memutus kompatibilitas.
