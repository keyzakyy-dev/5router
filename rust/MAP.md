# rust/MAP.md — peta migrasi 9Router → Rust

Diminta oleh `MIGRATION_PLAN.md` §12. Isinya peta navigasi: apa yang sudah ada di
`rust/`, apa yang belum, dan di mana buktinya. Bukan salinan plan/ADR, bukan
laporan gate.

**Snapshot:** setelah ADR-178 (penyambungan Vertex + forced-SSE-to-JSON). Angka di §2–§4 adalah angka ADR-109/123 yang belum diukur
ulang baris per baris; total di bawah ini diukur ulang 2026-11-28 dengan perintah
§7 dan **menggantikan** angka total lama.

| Metrik | Nilai (2026-11-28) |
|---|---|
| Crate di `rust/crates/` | **68** |
| LOC `crates/**/src/**/*.rs` | **177.651** |
| Fungsi uji (`#[test]` + `#[tokio::test]`) | **2.441** |
| Hasil `cargo test --workspace --offline` | **2.276 lulus, 0 gagal, 0 ignored, 160 suite** (diukur ulang 2026-11-28, sesudah ADR-179) |
| `examples/*.rs` | **98** |
| ADR | **ADR-001 … ADR-179** |

**Legenda status.** `done` / `partial` / `blocked` / `pending` di §2 = kesimpulan
audit per crate. Yang **sudah** terverifikasi untuk workspace secara keseluruhan:
`cargo test --workspace --offline` (2.276 lulus, 0 gagal),
`cargo clippy --workspace --all-targets --offline -D warnings` bersih,
`cargo fmt --all -- --check` bersih, dan `route_parity` (3 test, via
`-p server --features test-hooks`) hijau — 176 route sumber, 0 hilang. Route
terdaftar **bukan** bukti handler setara sumber; itu diuji per-fitur lewat wire
test (`--features test-hooks`).

---

## 1. Bentuk `rust/` saat ini

```
rust/
├── Cargo.toml            workspace, members = ["crates/*"], edition 2021
├── Cargo.lock
├── DECISIONS.md          ADR-001 … ADR-167 — sumber status
├── app-cases/            8 kasus HTTP rekaman (rust-anything) + replay-report.md
├── crates/               65 crate, termasuk binary `server` (main.rs)
└── target/               hanya debug/ + doc/ (tidak ada release)
```

Yang **sudah ada** (dikoreksi 2026-11-27 — §1 versi lama salah):

| Ada | Bukti |
|---|---|
| binary front door | `crates/server/src/main.rs`, `cargo run -p server` |
| router axum lengkap | `crates/server/src/app.rs` + `routes/` (~40 submodul) |
| registry provider | `crates/provider-registry` |
| `chatCore` padanan | `crates/server/src/routes/chat.rs` + `chat/` (ADR-128) |
| PKCE / OAuth flows | `crates/oauth-core` (ADR-129), refresh per provider (ADR-150) |
| eksekutor provider | `executor-core`, `executor-runtime`, `kiro-executor-core`, `codex-executor-core`, `*-web-core` |
| translator wiring | `crates/translator-dispatch` (ADR-125) |
| SPA serving | `crates/server/src/spa.rs` (ADR-157/158/159/160/161); rute di-generate ke `spa_routes.rs` |

Yang **belum / dikecualikan**: lihat §3 dan §5 "Belum — dan mengapa".

`[workspace.dependencies]` sekarang juga: `rusqlite` (bundled), `uuid` (v4),
`chrono`, `tempfile`, `tokio`, `axum`, `tower`, `reqwest`
(rustls-native-roots), `http`, `bytes`, `futures`. `tower-http` hanya masuk lewat
`reqwest`, bukan dependensi langsung.

## 2. Crate (61) — tanggung jawab, sumber JS, status

LOC = `src/**/*.rs`; test = jumlah `#[test]` di `src/` + `tests/`; ex = jumlah
`examples/*.rs` (harness uji silang `emit`).

| Crate | LOC | test | ex | Sumber JS | Status |
|---|---:|---:|---:|---|---|
| `vertex-executor-core` | — | 11 | 1 (`emit`) | `open-sse/executors/vertex.js` (bagian murni) | done untuk bagian murni + wired (ADR-177/178) |
| `bedrock-executor-core` | — | 13 | 1 (`emit`) | `open-sse/executors/bedrock.js` (bagian murni) + `shared/awsCredentials.js` (statis) | done (static keys) — ADR-174/175/176 |
| `aws-core` | 837 | 23 | 2 | `open-sse/utils/awsEventStream.js`, `awsSigv4.js` | done |
| `bulk-add-core` | 284 | 7 | 1 | `src/shared/utils/bulkAdd.js` | done |
| `claude-cloak-core` | 753 | 13 | 1 | `open-sse/utils/claudeCloaking.js` | done |
| `claude-message-core` | 309 | 8 | 1 | `open-sse/translator/concerns/claudeMessage.js` | done |
| `config-core` | 11.433 | 94 | 8 | bagian murni `open-sse/config/*` | partial — belum ada `providerModels`, `providers`, `selectableModels` |
| `cursor-checksum-core` | 251 | 8 | 1 | 3 ekspor `open-sse/utils/cursorChecksum.js` | partial — `buildCursorHeaders` belum |
| `cursor-models-core` | 864 | 25 | 1 | `open-sse/services/cursorModels.js`, `commandcodeModels.js`, decode `open-sse/utils/cursorProtobuf.js` | partial — encode protobuf belum |
| `db-core` | 849 | 29 | 1 | `src/lib/db/helpers/jsonCol.js`, `nullBytes.js`, `src/lib/db/schema.js`, `paths.js`, `dataDir` | done (permukaan murni) |
| **`db-sqlite`** | — | 21 | 0 | `adapters/betterSqliteAdapter.js`, `driver.js`, `migrate.js`, `backup.js`, `version.js`, `migrations/001` | done — ADR-112/113 |
| **`db-repos`** | — | 91 | 0 | `src/lib/db/repos/*` kecuali `usageRepo` | done — ADR-111…113 |
| **`auth-core`** | — | 27 | 0 | `dashboardGuard.js`, `auth/dashboardSession.js`, `auth/loginLimiter.js`, `auth/trustedPeer.js` | done — ADR-114 |
| **`pricing-core`** | — | 12 | 1 | `open-sse/providers/pricing.js` | done — ADR-111 |
| **`server`** | — | 47 | 3 (`crud`, `ag_quota_probe`, `usage_proxy_probe`) | front door + route health/init/locale/settings/auth/combos/keys | partial — ADR-115/116/120/168/169 |
| **`executor-core`** | — | 47 | 1 (`emit`) | `executors/default.js` (URL/header/transform) | done — ADR-123 |
| **`capabilities-core`** | — | 11 | 0 | `providers/capabilities.js`, `thinkingLevels.js`, `thinkingUnified.js`, `formats/openai.js`, `prepareClaudeRequest`, `ensureTrailingUserTurn` | done — ADR-123 |
| **`usage-repo`** | — | 22 | 0 | `src/lib/db/repos/usageRepo.js` | done (timer/emitter ke Fase 8) — ADR-123 |
| **`ssrf-guard-core`** | — | 5 | 1 (`emit`) | `src/shared/utils/ssrfGuard.js` | done — ADR-122 |
| `db-version-core` | 263 | 9 | 1 | bagian murni `src/lib/db/version.js` | partial — `getAppVersion()` belum |
| `error-core` | 371 | 9 | 1 | bagian murni `open-sse/utils/error.js` | partial — `errorResponse`, `createErrorResult`, `writeStreamError`, `parseUpstreamError` belum |
| `finish-reason-core` | 283 | 10 | 1 | `open-sse/translator/concerns/finishReason.js` | done |
| `formats-core` | 633 | 16 | 3 | `open-sse/translator/formats.js` | done |
| `grok-quota-frame-core` | 447 | 7 | 1 | `open-sse/services/usage/grokCliQuotaFrame.js` | done |
| `identity` | 484 | 12 | 1 | `src/shared/utils/apiKey.js`, `machineId.js`, `loadJwtSecret` (`src/lib/auth/dashboardSession.js`), verifikasi bcrypt | partial — tanpa JWT sign/verify, tanpa PKCE |
| `js-date-core` | 184 | 3 | 0 | kalender sipil dipakai bersama (ADR-101/102) | done |
| `js-number-core` | 457 | 7 | 0 | semantik Number→String ECMAScript | done |
| `json-path-core` | 749 | 12 | 1 | `extractJsonPath` di `src/lib/oauth/providers/_shared.js` | done |
| `key-access-core` | 477 | 7 | 1 | `src/shared/utils/keyAccess.js` + konstanta | partial — separuh engine belum |
| `kiro-executor-core` | 3.053 | 39 | 3 | separuh murni `open-sse/executors/kiro.js` | partial — transport/stream belum |
| `kiro-models-core` | 587 | 13 | 1 | separuh murni `open-sse/services/kiroModels.js` | partial — fetch/IO belum |
| `modality-core` | 603 | 15 | 1 | `open-sse/translator/concerns/modality.js` | done |
| `model-helpers-core` | 276 | 7 | 1 | subset `open-sse/providers/models/helpers.js` | partial |
| `model-schema-core` | 226 | 6 | 1 | subset `providers/models/schema.js` | partial |
| `name-patterns-core` | 367 | 7 | 1 | `providers/models/namePatterns.js` | done |
| `opencode-fingerprint-core` | 986 | 13 | 1 | `open-sse/utils/opencodeFingerprint.js` | done |
| `pi-models-core` | 783 | 6 | 1 | `src/shared/utils/piModels.js` | done |
| `provider-custom-models-core` | 414 | 6 | 1 | `src/shared/utils/providerCustomModels.js` | done |
| `proxy-pool-selection-core` | 323 | 7 | 1 | `src/shared/utils/proxyPoolSelection.js` | done |
| `rtk-filters-core` | 2.624 | 81 | 1 | `open-sse/rtk/filters/*` | done |
| `rtk-system-inject-core` | 1.339 | 33 | 1 | `open-sse/rtk/systemInject.js` + caveman/ponytail/customPrompt | done |
| `schema-translator` | 8.160 | 154 | 3 | `open-sse/translator/schema/*` | partial — `concerns/prefetch.js` belum (butuh `fetchImageAsBase64`); `concerns/systemPrompt.js` selesai di `rtk-system-inject-core::rea_allow` (ADR-050) |
| `sse-framing-core` | 1.122 | 16 | 2 | `open-sse/utils/streamHelpers.js`, `responsesStreamHelpers.js` | partial — penulis SSE/HTTP belum |
| `tool-call-core` | 791 | 19 | 1 | 8 dari 8 ekspor `concerns/toolCall.js` | done |
| `tool-deduper-core` | 491 | 9 | 1 | `open-sse/utils/toolDeduper.js` | done |
| `translator-openai-core` | 13.496 | 166 | 15 | `open-sse/translator/request/*`, `response/*` | partial — `register(...)` (wiring) belum; lihat §4. `openai-to-claude.js` port selesai (ADR-124) |
| `usage-core` | 1.505 | 15 | 1 | `buildUsage` di `concerns/usage.js` | done |
| `usage-models-core` | 977 | 19 | 1 | `usage/shared.js`, `parseKiroQuotaData`, `tokenRefresh/providers.js` | done |
| `usage-report-core` | 7.711 | 99 | 1 | `usage/{opendesign,antigravity-weekly,google,codex,grok-cli,misc,claude,kimi,glm,clinepass,synthetic,commandcode,deeprelay,github,groq,opencode-go,opencode-zen}.js` | done — **terhubung ke server** untuk groq/opencode-go/opencode-zen/github/kimi/deeprelay (ADR-151) |
| `utils-core` | 8.082 | 203 | 7 | bagian murni `open-sse/utils/*` | partial — `tag_blocks`, `claude_cli_version`, `request_logger` separuh; `webCookieAuth` lengkap (ADR-096) |

Tabel di atas hanya daftar kurasi; **bukan** seluruh workspace. Angka total yang
berlaku ada di header dokumen (61 crate / 166.939 LOC / 2.243 fungsi uji / 88
example). Baris LOC/test per crate di tabel ini masih snapshot ADR-109/123 dan
belum diukur ulang; jangan dipakai sebagai bukti ukuran.

Status per baris = kesimpulan audit crate, bukan hasil `gate`. Yang sudah
terverifikasi untuk workspace: `cargo test --workspace` (137 suite / 2.134
lulus / 0 gagal), clippy `-D warnings` bersih, fmt bersih, `route_parity` hijau.

## 3. Yang belum punya padanan Rust (level modul)

| Area JS | LOC | Status | Kenapa |
|---|---:|---|---|
| `open-sse/handlers/chatCore.js` | — | **done untuk jalur utama** | spine routing `server::routes::chat` (ADR-128), multi-akun (ADR-146), combo + smart router (ADR-167), override `stream` 148-168 (ADR-179). Pre-filter kuota Antigravity + strike breaker selesai (ADR-168) |
| `open-sse/executors/*` (incl. `default.js`) | — | **done** | `executor-runtime` (ADR-127) + `kiro`/`cursor`/`codex` + `muse/chatgpt/gemini/grok/uc/veoaifree-web`, `perplexity`, `deepseek-web` (ADR-152…155) |
| `open-sse/translator/index.js` (dispatcher + `register`) | — | **done** | `translator-dispatch` (ADR-125); 2 pasangan Responses belum |
| `open-sse/providers/registry/*` (152 file) + `providers/models/*` sisa | — | pending | registry auto-generate, belum diport |
| `src/lib/db/repos/usageRepo.js` | 815 | **done (jalur inferensi)** | ADR-149: chat/messages/responses/compact/v1beta/ollama/embeddings menulis usage + request-detail; `appendRequestLog` sumber no-op |
| `src/app/api/**` (176 `route.js`) | 19.152 | **done untuk path+verb** | Seluruh 176 route terdaftar dengan verb-nya, diuji `route_parity.rs` (ADR-147) yang **menjalankan** router. 4 pasangan sengaja 501 (lihat §5). |
| `src/sse/**` | 3.713 | **sebagian besar done** | handler chat/embeddings/search/stt/tts/systemone/video ada di `server::routes`; `services/systemoneRouter` diport ADR-167. `src/sse/services/antigravityQuota.js` — fungsi murni done, state machine (cache/strike) belum |
| `open-sse/services/*` sisa (`lazyRuntime`, `usage/kiro`/`antigravity`/`gemini`/`iflow`/`qwen` belum diaudit, `kiroModels` IO) | — | pending | butuh IO/fetch; `usage/xiaomi-mimo` **selesai**, envelope lain sudah di `usage-report-core` dan 6 provider kini terhubung (ADR-151) |
| `src/lib/auth/**` (JWT sign/verify, session cookie, `loginLimiter`, `trustedPeer`) | — | **done** di `auth-core` (ADR-114); OIDC/SAML belum |
| `src/lib/oauth/**` (PKCE, provider OAuth) | — | **partial** | `oauth-core` (ADR-129): PKCE, auth URL, token exchange/refresh, flow store; refresh github/kiro/vertex ditutup ADR-150; alur interaktif CLI + callback proxy (`start-proxy` dll.) belum |
| `src/shared/utils/{providerIcon,providerModelsFetcher,selectableModels}.js` | — | **done** | `provider-icon-core` (51 LOC sumber), `suggested-models-core` (30), `selectable-models-core` (411) — ADR-164. Ketiganya util dashboard; belum dipakai route Rust mana pun (tidak ada yang membutuhkannya). Crosscheck: 61/61, 61/61, 27/27 terhadap JS asli. |
| `src/shared/utils/ssrfGuard.js` | — | **done** di `ssrf-guard-core` (ADR-122) | kontrol keamanan |
| `src/lib/pxpipe/`, `custom-server.js`, `cli/cli.js` + tray | — | blocked | §1.2 plan: dynamic code / di luar binary (D-C) |
| Track B (Vite + React SPA) | — | **partial — batch 1–3 selesai** | `web/` di worktree `stoic-kare-976d43` (Vite build 953 ms). `server::spa` menyajikan `web/dist` + injeksi boot `machineId`/`cloudUrl` (ADR-157); 248/248 berkas tersaji 200. Rewrite `next.config.mjs` diport sehingga `/codex`, `/responses`, `/systemone`, `/v1/v1/*`, `/api/v1/*`, `/api/v1beta/*` menjawab (ADR-158); shell SPA hanya untuk prefix SPA (path ber-titik di dashboard tidak lagi 404). Kontrak transport ditutup ADR-160: `toolId` tak dikenal → **404 dengan shell yang sama** (satu segmen, percent-decode seperti Next, daftar id di-generate dari `cliTools.js`), redirect auth → **307**, dan gate `tunnelDashboardAccess` kini ada sebelum shortcut `requireLogin`. Kompresi gzip ada (ADR-159). **Belum**: embed ke binary (`rust-embed`), capture visual terhadap binary — UI parity **belum terbukti**. |

## 4. Ketergantungan antar-crate (edge nyata dari `Cargo.toml`)

```
js-number-core   ← claude-message, cursor-models, db-version, kiro-executor, kiro-models,
                   schema-translator, sse-framing, tool-call, translator-openai,
                   usage-core, usage-models, usage-report, utils-core
js-date-core     ← error-core, grok-quota-frame, translator-openai, usage-models,
                   usage-report, utils-core
schema-translator← claude-cloak, claude-message, finish-reason, kiro-executor,
                   rtk-system-inject, sse-framing, tool-deduper, translator-openai
config-core      ← aws-core, error-core, kiro-executor, kiro-models, schema-translator,
                   translator-openai, utils-core
formats-core     ← modality-core, rtk-system-inject, sse-framing, translator-openai, usage-core
utils-core       ← kiro-executor, translator-openai
usage-core       ← translator-openai
usage-models-core← usage-report-core, utils-core
tool-call-core   ← sse-framing, translator-openai
finish-reason    ← claude-message, sse-framing, translator-openai
model-helpers    ← tool-deduper
key-access-core  ← bulk-add-core
aws-core         ← kiro-executor-core
```

Akar (`js-number-core`, `js-date-core`, `formats-core`, `config-core`) aman
dulu; `utils-core` dan `translator-openai-core` adalah dua simpul terberat.

## 5. Entry point & jalur integrasi yang **benar-benar ada**

Ada binary. Cara kode Rust dijalankan sekarang:

1. **Binary `server`** (ADR-115) — `cargo run -p server`. Ini front door
   produksi: DB + migrasi saat boot, guard, seluruh `/api/**` dan `/v1/**`, dan
   (ADR-157) SPA dari `SPA_DIR`/`web/dist` bila ada.
2. **Harness uji silang** — `tests/compat/*crosscheck*.mjs` (112 file) menjalankan
   Node asli dan `cargo run --example emit…` (88 example) lalu membandingkan JSON.
3. **`cargo test` per crate** — `cargo test --workspace`: 137 suite, 2.134 test.
4. **Rekaman HTTP `rust/app-cases/`** — 8 kasus, dijalankan oleh
   `rust-anything app replay` terhadap `sh tests/spike/provider-stub/run-harness.sh`.
   Status terakhir (replay-report.md, 2026-11-26 10:18): **2/8 lulus**; penyebab
   stub upstream `127.0.0.1:20999` mati + delta `--db-dump`. Laporan ini tentang
   server Node (build `sh …run-harness.sh`), **bukan** tentang Rust.

Jalur integrasi yang **sudah** ada (sejak ADR-115): binary `server`, router axum,
state DB hidup (migrasi berjalan saat boot), guard sebelum route. `/v1/*` **dilayani
Rust** (ADR-128, ADR-133, ADR-141): chat/completions, messages, responses (+compact),
count_tokens, models (+`/v1/models/{kind|provider/model}`), embeddings, images,
audio (speech/transcriptions/voices), search, web/fetch, systemone, videos
(generations/edits/extensions + poll), `/v1beta/models/{model}:{action}`, dan
`/v1/api/chat`. Kontrol akses per-API-key (`enforceKeyAccess*`/`filterModelsListForKey`)
ada di `server/src/key_access.rs` dan dipakai semua jalur itu.
Scheduler latar juga hidup (ADR-144): refresh token OAuth berkala + watchdog
tunnel, dimulai `main.rs` dan dibatalkan saat shutdown. CLI `9router show`
(ADR-145) jalan dari binary yang sama.

Gap audit penutupan sudah ditutup (ADR-146): refresh token satu helper dipakai
semua jalur inferensi + retry sekali pada 401/403, buffer log konsol 200 baris
dengan stream nyata, method yang hilang (web-login GET/DELETE, cursor import GET,
codex-reset-credits GET, mitm PATCH/DELETE, tags OPTIONS), kontrak
`POST /providers/{id}/test` = `{valid,error,refreshed}`, dan `mask_key` disamakan.
Helper itu kini dipakai juga oleh `/v1/systemone` dan scheduler; refresh per
koneksi diserialisasi lock yang sama untuk request-path dan scheduler
(`tests/token_refresh_lock.rs`), dan respons token OAuth dipetakan ke bentuk
kredensial sebelum merge sehingga rotasi benar-benar tersimpan.
Parity route dijaga `crates/server/tests/route_parity.rs` yang menjalankan router
(ADR-147), bukan menghitung path.

**Baru (ADR-151):** `/api/usage/{id}` kini memakai envelope murni
`usage-report-core` untuk groq, opencode-go, opencode-zen, github, kimi, dan
deeprelay — sebelumnya jalur itu meneruskan body upstream mentah. Verifikasi:
`crates/server/tests/usage_shaped.rs` (9 test, mock loopback).

**Baru (ADR-152):** `/api/usage/{id}` kini memakai `crates/server/src/usage/`
untuk **seluruh** tabel `USAGE_HANDLERS`: claude (cache 5 menit + cooldown 429 +
fallback legacy), codex, cursor (2–3 hop), minimax + minimax-code (tanda tangan
MD5), codebuddy, commandcode (3 hop), zed, deepseek, kimi, github, groq,
opencode, deeprelay, glm, clinepass, synthetic, vercel-ai-gateway, qoder, ollama
(3 hop), kiro (3 endpoint), antigravity/gemini-cli (+ cache weekly 3 menit),
opendesign. Route juga memakai gating authType + retry `AUTH_EXPIRED_PATTERNS`
seperti `route.js`.

Executor `perplexity-web` **diport penuh** (`perplexity-web-core` +
`routes/chat/perplexity_web.rs`): POST SSE, state machine `extractContent`,
`cleanResponse`, session cache TTL+LRU, respons streaming dan non-stream.

**Baru (ADR-157):** `server::spa` adalah fallback router yang menyajikan
`web/dist`. `index.html` tidak ditulis ulang — skrip boot
(`machineId` + `cloudUrl`) disisipkan sebelum `</head>`, sesudah fallback build.
`/assets/*` immutable, sisanya `no-cache`, traversal ditolak, ekstensi tak dikenal
404 alih-alih jatuh ke shell. Tanpa `web/dist`, server tetap API-only.

**Saklar browser.** `FIVEROUTER_BROWSER=off` mematikan seluruh lane browser
(chatgpt/gemini/grok/muse/veoaifree-web/web-login) dengan menjawab 503; lihat
ADR-155. Disarankan pada mesin dengan RAM kecil.

**Belum — dan mengapa:**
- ~~*Executor web / `generateMedia`*~~ — **ditutup**: `muse-web`, `chatgpt-web`,
  `gemini-web`, `grok-web`, `uc-web` diport penuh di atas `browser-cdp-core`
  (Chromium lewat CDP); `veoaifree-web` (tanpa auth, WordPress AJAX) diport di
  ADR-154. `generateMedia` melayani chat, gambar dan video, dan jalur video
  `executorDriven` meneruskan keempat provider bertanda itu — tidak ada lagi
  501 di cabang itu.
- ~~*Refresh token Vertex (SA JSON)*~~ — **ditutup ADR-150**: github lewat
  jalur generik, kiro tiga cabang (external_idp/idc/social + profileArn
  patch), vertex mint JWT RS256 dari SA JSON + cache 5 menit.
- ~~*`web-login` provider*~~ — **ditutup ADR-153**: `POST` membuka Chromium
  headed dengan profil persisten, `harvest` membaca cookie lewat
  `Network.getAllCookies` + localStorage, `GET ?provider=` menjalankan probe
  identitas (`services/web_identity.rs`) lalu menyimpan/memperbarui baris
  koneksi. `pruneProfileCaches` kini dipanggil setelah browser ditutup
  (ADR-155), jadi profil tidak lagi tumbuh tanpa batas.
- *Proxy halaman login Xiaomi* (`src/proxy.js` → `runTakeover`) — middleware
  penerus lalu lintas browser, bukan endpoint backend.
- *Track B lanjutan* — penyajian `web/dist` (ADR-157), rewrite prefix (ADR-158),
  gzip (ADR-159), kontrak `toolId`→404 + auth→307 (ADR-160), tabel rute
  dashboard dari `src/app` sehingga path tak dikenal → 404 + shell (ADR-161), dan
  405 `Allow: GET, HEAD` untuk non-GET pada halaman prerender + `Cache-Control`
  404 yang sama dengan Next (ADR-163) sudah ada. Sisa: aset masih dibaca dari
  disk (belum `rust-embed`; bukan blocker); trailing slash `308` **belum** ditiru
  karena di Next ia terjadi sebelum guard auth (**ditutup ADR-166**: hanya
  aturan slash yang dijalankan sebelum guard, dot-segment tetap mentah); dan
  **tidak ada** capture visual
  terhadap binary Rust — UI parity **belum terbukti**, bukan gagal. Verifikasi
  fungsional (28 route dirender, state berdata sintetis) ada di ADR-162: itu
  membuktikan UI tidak blank/error, **bukan** parity visual.

## 6. Dokumen & sumber verifikasi

| Dokumen | Isi |
|---|---|
| `MIGRATION_PLAN.md` | rencana 303 unit, Fase 0–10, D-A…D-G, metrik §8.1 |
| `rust/DECISIONS.md` | ADR-001…ADR-179 — **sumber status terkini**; ADR-128/133/137–141 (`/v1/*` + kontrol akses per-key), ADR-142–145 (auto-import, endpoint OAuth per provider, scheduler/refresh token, CLI `show`), ADR-146–148 (penutupan gap audit, guard parity route, dedupe refresh per token + seam test bebas env), ADR-149 (usage + request-detail), ADR-150 (refresh github/kiro/vertex), ADR-151–152 (usage envelope + orkestrasi penuh), ADR-153–155 (web-login CDP, veoaifree/video, batas RAM Chromium), ADR-156 (crosscheck veoaifree), ADR-157 (SPA serving + boot data), ADR-158 (rewrite prefix), ADR-159 (gzip), ADR-160 (toolId 404 + auth 307 + gate tunnel), ADR-161 (tabel rute dashboard → 404 + cabang 404 subresource), ADR-162 (verifikasi UI fungsional: 28 route dirender, state sintetis — bukan parity pixel), ADR-163 (405 non-GET pada halaman prerender + Cache-Control 404), ADR-164 (selectableModels + providerIcon + providerModelsFetcher diport, 3 crate baru), ADR-166 (trailing-slash 308 di depan guard; dot-segment sengaja tidak diport), ADR-167 (smart combo router + reset kuota Antigravity), ADR-178 (penyambungan Vertex ke `routes/chat` + forced-SSE-to-JSON), **ADR-179 (override `stream` pasca-`chatCore`, route parity 176 route, batas live-verify Vertex)** |
| `web/BOOT_DATA_DESIGN.md` | kontrak boot data SPA; §5a/§5b ditutup ADR-160 (§5b poin guard auth tetap di luar, lihat catatan di DR) |
| `docs/ARCHITECTURE.md` | sistem JS berjalan (catatan: bagian persistence di sana sudah basi) |
| `open-sse/AGENTS.md` | konvensi engine translator/executor |
| `tests/compat/` | 112 `*crosscheck*.mjs` + 5 `gen-*.mjs` (generator — jangan dijalankan kecuali menulis ulang output). `rust-anything` tercatat didukung, tapi `rust-anything.json` yang ada hanya untuk `app-cases`, bukan untuk crate. |

Regresi JS (bukan Rust): `tests/__baseline__/verify-{providers,alias,oauth-urls,no-regression}.mjs`.
UI: `tests/ui-baseline/capture.mjs` + `golden/run1..3` + `stability-report.md`
(3 run, flaky 0) + `compare-report.md` (192 state, differing 0 — membandingkan
**app Next.js**, kandidat `/tmp/9r-cand` yang kini hilang; bukan bukti frontend Rust).

## 7. Cara mengulang angka

```bash
ls -d rust/crates/*/ | wc -l                                            # 68
find rust/crates -name '*.rs' -path '*/src/*' -exec cat {} + | wc -l    # 177.651
grep -rho '#\[test\]\|#\[tokio::test\]' rust/crates --include=*.rs | wc -l  # 2.441
ls rust/crates/*/examples/*.rs | wc -l                                  # 98
grep -c '^## ADR-' rust/DECISIONS.md                                    # 173 headings (ADR-001…179)
ls tests/compat/*crosscheck*.mjs | wc -l                                # 123
cd rust && cargo test --workspace --offline 2>&1 | grep '^test result' \
  | awk '{p+=$4; f+=$6} END {print "passed="p, "failed="f}'              # passed=2276 failed=0 (2026-11-28)
```

`cargo test --workspace` menjalankan 160 suite. `route_parity` (3 test) hanya
ikut bila `--features test-hooks` aktif; ia **menjalankan** router, jadi hijau di
sana berarti setiap `route.js` punya handler + verb yang benar-benar terdaftar.

## 8. Selisih angka yang belum tuntas

Jangan pakai angka ini sebagai bukti selesai sampai sumbernya diperbaiki
(dokumen sumber **tidak** diubah oleh audit ini).

1. **Fase 0 "replay 5/5 stabil 3×" vs `replay-report.md` 2/8.** Artefak berbeda
   dan tanggal berbeda; tidak ada bukti ter-commit untuk 5/5. → **unverified**.
2. **UI "180" (§8.1 metrik 7) vs jumlah state sebenarnya.** Plan ditulis untuk 30
   state. Harness sekarang jauh lebih besar (`compare-report.md` terakhir: 114
   state / 36 beda terhadap kandidat SPA; `compare-server-routes.raw.md`: 36/36
   beda pada `.dom`). **Tidak satu pun** laporan itu membandingkan binary Rust —
   kandidatnya dev/preview Vite dengan `/api` diproksi ke Next. Metrik 8.1-7 harus
   ditulis ulang setelah ada capture terhadap binary Rust.
   **Tambahan 2026-11-28 (ADR-162):** verifikasi fungsional (28 route dirender,
   state berdata sintetis) **bukan** metrik ini — tidak ada screenshot maupun
   diff, jadi angka metrik 7 tetap belum terpenuhi.
3. ~~**Bind: ADR-001 (`HOSTNAME`, default `0.0.0.0`) vs plan §8.1 metrik 9.**~~
   **Selesai** (`crates/server/src/config.rs`): `HOSTNAME` tak diset/kosong →
   `127.0.0.1`; diset eksplisit → dihormati dengan peringatan startup. `HOSTNAME`
   yang tak bisa diparse adalah **error fatal**, bukan fallback diam-diam. Peer IP
   diambil dari socket lewat `ConnectInfo`, `x-forwarded-for` hanya dipakai bila
   peer socket loopback, `x-9r-real-ip` hanya bila `x-9r-peer-token` cocok
   (`guard.rs` + `auth-core::is_local_request`), diuji
   `app::tests::lan_peer_cannot_reach_local_only_route`.
4. **Inventaris status fitur** (level unit plan, bukan level crate): 68 baris →
   16 done / 13 partial / 2 blocked / 37 pending. Roll-up "65 item" sebelumnya
   salah hitung; 68 yang benar. "Selesai" = 16/68 = **23,5%**; di luar blocked
   16/66 = **24,2%**. Kredit parsial bergantung aturan bobot (5,7 vs 6,9) →
   laporan harus menyebut aturannya, bukan satu angka.
5. ~~`crates/config-core/` nyasar di root repo~~ — **sudah dikarantina** 2026-11-26
   22:33 WIB ke `~/.9router-quarantine/crates-config-core-20261126-2233/`
   (salinan `config-core/` + asli `source-original/`, checksum identik). Stub itu
   tidak pernah anggota workspace: manifest-nya `edition.workspace = true` tanpa
   induk sehingga `cargo metadata` gagal. Workspace sekarang **61 paket** dan
   `config-core` resolve ke `rust/crates/config-core/Cargo.toml`. Tidak dihapus
   permanen; tidak ada commit.
