# rust/MAP.md — peta migrasi 9Router → Rust

Diminta oleh `MIGRATION_PLAN.md` §12. Isinya peta navigasi: apa yang sudah ada di
`rust/`, apa yang belum, dan di mana buktinya. Bukan salinan plan/ADR, bukan
laporan gate.

**Snapshot:** setelah ADR-109. Angka di bawah reproducible dengan
perintah di §7. Angka `usage-report-core` (7.711 LOC / 99 test) dan total
(72.750 LOC / 1.203 test / 70 example / 39 crate) dihitung ulang setelah
ADR-109; baris lain belum diukur ulang.

**Legenda status.** `done` / `partial` / `blocked` / `pending` di sini =
**kesimpulan audit**, bukan hasil `gate`. Audit ini **tidak** menjalankan
`cargo`, `gate`, `app replay`, atau generator. Crate yang "done" tetap wajib
lulus `gate` sebelum dianggap selesai menurut definisi `rust-anything`.

---

## 1. Bentuk `rust/` saat ini

```
rust/
├── Cargo.toml            workspace, members = ["crates/*"], edition 2021
├── Cargo.lock
├── DECISIONS.md          ADR-001 … ADR-108 (6.2k baris) — sumber status
├── app-cases/            8 kasus HTTP rekaman (rust-anything) + replay-report.md
├── crates/               39 crate, semua library
└── target/               hanya debug/ + doc/ (tidak ada release)
```

Yang **tidak ada**:

| Tidak ada | Bukti |
|---|---|
| `rust/app/` (front door) | direktori tidak eksis |
| binary / `main.rs` | `find rust/crates -name main.rs` → 0 |
| crate server (`axum`, `tokio`, `reqwest`) | tidak ada di `Cargo.toml` mana pun |
| `rusqlite` / driver SQLite Rust | sama |
| `jsonwebtoken` / PKCE | sama; 0 hit `pkce` di `rust/crates` |
| registry provider (152 file JS) | belum ada crate-nya |
| repo DB, migrate, backup, driver | `db-core` hanya schema/paths/helpers |
| `open-sse/handlers/chatCore.js` padanan | belum ada |

`[workspace.dependencies]` = `serde_json` (preserve_order), `sha2`, `hmac`,
`hex`, `regex`. Itu saja.

## 2. Crate (39) — tanggung jawab, sumber JS, status

LOC = `src/**/*.rs`; test = jumlah `#[test]` di `src/` + `tests/`; ex = jumlah
`examples/*.rs` (harness uji silang `emit`).

| Crate | LOC | test | ex | Sumber JS | Status |
|---|---:|---:|---:|---|---|
| `aws-core` | 837 | 15 | 1 | `open-sse/utils/awsEventStream.js`, `awsSigv4.js` | done |
| `bulk-add-core` | 284 | 7 | 1 | `src/shared/utils/bulkAdd.js` | done |
| `claude-cloak-core` | 753 | 13 | 1 | `open-sse/utils/claudeCloaking.js` | done |
| `claude-message-core` | 309 | 8 | 1 | `open-sse/translator/concerns/claudeMessage.js` | done |
| `config-core` | 11.433 | 94 | 8 | bagian murni `open-sse/config/*` | partial — belum ada `providerModels`, `providers`, `selectableModels` |
| `cursor-checksum-core` | 251 | 8 | 1 | 3 ekspor `open-sse/utils/cursorChecksum.js` | partial — `buildCursorHeaders` belum |
| `cursor-models-core` | 864 | 25 | 1 | `open-sse/services/cursorModels.js`, `commandcodeModels.js`, decode `open-sse/utils/cursorProtobuf.js` | partial — encode protobuf belum |
| `db-core` | 849 | 29 | 1 | `src/lib/db/helpers/jsonCol.js`, `nullBytes.js`, `src/lib/db/schema.js`, `paths.js`, `dataDir` | partial — tanpa `repos/`, `migrate`, `backup`, `driver` |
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
| `schema-translator` | 8.160 | 154 | 3 | `open-sse/translator/schema/*` | partial — `concerns/prefetch.js`, `concerns/systemPrompt.js` belum |
| `sse-framing-core` | 1.122 | 16 | 2 | `open-sse/utils/streamHelpers.js`, `responsesStreamHelpers.js` | partial — penulis SSE/HTTP belum |
| `tool-call-core` | 456 | 7 | 1 | 6 dari 8 ekspor `concerns/toolCall.js` | partial |
| `tool-deduper-core` | 491 | 9 | 1 | `open-sse/utils/toolDeduper.js` | done |
| `translator-openai-core` | 12.737 | 157 | 14 | `open-sse/translator/request/*`, `response/*` | partial — `register(...)` (wiring) belum; lihat §4 |
| `usage-core` | 1.505 | 15 | 1 | `buildUsage` di `concerns/usage.js` | done |
| `usage-models-core` | 977 | 19 | 1 | `usage/shared.js`, `parseKiroQuotaData`, `tokenRefresh/providers.js` | done |
| `usage-report-core` | 7.711 | 99 | 1 | `usage/{opendesign,antigravity-weekly,google,codex,grok-cli,misc,claude,kimi,glm,clinepass,synthetic,commandcode,deeprelay,github,groq,opencode-go,opencode-zen}.js` | done |
| `utils-core` | 8.082 | 203 | 7 | bagian murni `open-sse/utils/*` | partial — `tag_blocks`, `claude_cli_version`, `request_logger` separuh; `webCookieAuth` lengkap (ADR-096) |

Total: **72.750 LOC** di `src/`, **1.203** `#[test]`, **70** example.
Rekap status crate: **22 done / 17 partial / 0 blocked / 0 pending** (semua crate
yang ada sudah berisi kode; yang pending ada di level modul JS, §3).

## 3. Yang belum punya padanan Rust (level modul)

| Area JS | LOC | Status | Kenapa |
|---|---:|---|---|
| `open-sse/handlers/chatCore.js` | — | blocked | butuh front door + executor + SSE writer |
| `open-sse/executors/*` (incl. `default.js`) | — | pending | tidak ada crate executor generik; hanya Kiro separuh |
| `open-sse/translator/index.js` (dispatcher + `register`) | — | pending | wiring hidup di front door (lihat doc `translator-openai-core/src/lib.rs`) |
| `open-sse/providers/registry/*` (152 file) + `providers/models/*` sisa | — | pending | registry auto-generate, belum diport |
| `src/lib/db/**` kecuali schema/paths/helpers | — | pending | `repos/`, `migrate.js`, `backup.js`, `driver.js` |
| `src/app/api/**` (176 `route.js`) | 19.152 | pending | tidak ada HTTP layer |
| `src/sse/**` | 3.713 | pending | handler app-side |
| `open-sse/services/*` sisa (`lazyRuntime`, `usage/kiro`/`antigravity`/`gemini`/`iflow`/`qwen` belum diaudit, `xiaomi-mimo`, `kiroModels` IO) | — | pending | butuh IO/fetch; shaping murni `usage/*` lain sudah di `usage-report-core` (ADR-108, ADR-109) |
| `src/lib/auth/**` (`loginLimiter`, JWT sign/verify, session cookie) | — | pending | `identity` baru primitif |
| `src/lib/oauth/**` (PKCE, provider OAuth) | — | pending | 0 kode PKCE di Rust |
| `src/shared/utils/{providerIcon,providerModelsFetcher,selectableModels,ssrfGuard}.js` | — | pending | `ssrfGuard` = kontrol keamanan, jangan dilewat |
| `src/lib/pxpipe/`, `custom-server.js`, `cli/cli.js` + tray | — | blocked | §1.2 plan: dynamic code / di luar binary (D-C) |
| Track B (Vite + React SPA, `rust-embed`) | — | pending | belum mulai; Next.js masih yang melayani |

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

Tidak ada binary. Satu-satunya cara kode Rust dijalankan sekarang:

1. **Harness uji silang** — `tests/compat/*crosscheck*.mjs` (93 file) menjalankan
   Node asli dan `cargo run --example emit…` (70 example) lalu membandingkan JSON.
   Ini satu-satunya "integrasi" JS↔Rust yang ada.
2. **`cargo test` per crate** — 1.126 `#[test]`.
3. **Rekaman HTTP `rust/app-cases/`** — 8 kasus, dijalankan oleh
   `rust-anything app replay` terhadap `sh tests/spike/provider-stub/run-harness.sh`.
   Status terakhir (replay-report.md, 2026-11-26 10:18): **2/8 lulus**; penyebab
   stub upstream `127.0.0.1:20999` mati + delta `--db-dump`. Laporan ini tentang
   server Node (build `sh …run-harness.sh`), **bukan** tentang Rust.

Jalur integrasi yang **belum** ada: front door, router, state DB hidup, dispatch
executor, SSE writer, embed aset. Jadi belum ada satu pun request `/v1/*` yang
dilayani Rust.

## 6. Dokumen & sumber verifikasi

| Dokumen | Isi |
|---|---|
| `MIGRATION_PLAN.md` | rencana 303 unit, Fase 0–10, D-A…D-G, metrik §8.1 |
| `rust/DECISIONS.md` | ADR-001…ADR-102 — **sumber status terkini**; ADR-001 (bind), ADR-003 (residu cloud), ADR-008…010 (deviasi identitas), ADR-096 (`webCookieAuth`), ADR-100…102 (quota/usage + konsolidasi kalender) |
| `docs/ARCHITECTURE.md` | sistem JS berjalan (catatan: bagian persistence di sana sudah basi) |
| `open-sse/AGENTS.md` | konvensi engine translator/executor |
| `tests/compat/` | 93 `*crosscheck*.mjs` + 5 `gen-*.mjs` (generator — jangan dijalankan kecuali menulis ulang output). `rust-anything` tercatat didukung, tapi `rust-anything.json` yang ada hanya untuk `app-cases`, bukan untuk crate. |

Regresi JS (bukan Rust): `tests/__baseline__/verify-{providers,alias,oauth-urls,no-regression}.mjs`.
UI: `tests/ui-baseline/capture.mjs` + `golden/run1..3` + `stability-report.md`
(3 run, flaky 0) + `compare-report.md` (192 state, differing 0 — membandingkan
**app Next.js**, kandidat `/tmp/9r-cand` yang kini hilang; bukan bukti frontend Rust).

## 7. Cara mengulang angka

```bash
ls -d rust/crates/*/ | wc -l
find rust/crates -name '*.rs' -path '*/src/*' -exec cat {} + | wc -l
grep -rho '#\[test\]' rust/crates --include=*.rs | wc -l
ls rust/crates/*/examples/*.rs | wc -l
grep -c '^## ADR-' rust/DECISIONS.md
ls tests/compat/*crosscheck*.mjs | wc -l
```

## 8. Selisih angka yang belum tuntas

Jangan pakai angka ini sebagai bukti selesai sampai sumbernya diperbaiki
(dokumen sumber **tidak** diubah oleh audit ini).

1. **Fase 0 "replay 5/5 stabil 3×" vs `replay-report.md` 2/8.** Artefak berbeda
   dan tanggal berbeda; tidak ada bukti ter-commit untuk 5/5. → **unverified**.
2. **UI "180" (§8.1 metrik 7) vs 192.** Plan ditulis untuk 30 state;
   `tests/ui-baseline/capture.mjs` sekarang 32 state → 32×3×2 = 192. Plan basi,
   harness benar. Metrik 8.1-7 perlu ditulis ulang jadi 192.
3. **Bind: ADR-001 (`HOSTNAME`, default `0.0.0.0`) vs plan §8.1 metrik 9
   (`127.0.0.1` selama transisi).** **Keamanan**: front door yang bind `0.0.0.0`
   saat transisi mengekspos route `LOCAL_ONLY` (`/api/auth/reset-password`,
   `/api/mcp/*`, `tunnel/*`) ke jaringan. ADR-001 sendiri menandai "menunggu
   review" — harus diselesaikan sebelum Fase 3, dan `isLocalRequest()` +
   `custom-server.js` (peer IP dari socket, `X-Forwarded-For` hanya dari loopback,
   `x-9r-real-ip` hanya bila `x-9r-peer-token == NINEROUTER_PEER_TOKEN`) wajib
   direplikasi apa adanya.
4. **Inventaris status fitur** (level unit plan, bukan level crate): 68 baris →
   16 done / 13 partial / 2 blocked / 37 pending. Roll-up "65 item" sebelumnya
   salah hitung; 68 yang benar. "Selesai" = 16/68 = **23,5%**; di luar blocked
   16/66 = **24,2%**. Kredit parsial bergantung aturan bobot (5,7 vs 6,9) →
   laporan harus menyebut aturannya, bukan satu angka.
5. ~~`crates/config-core/` nyasar di root repo~~ — **sudah dikarantina** 2026-11-26
   22:33 WIB ke `~/.9router-quarantine/crates-config-core-20261126-2233/`
   (salinan `config-core/` + asli `source-original/`, checksum identik). Stub itu
   tidak pernah anggota workspace: manifest-nya `edition.workspace = true` tanpa
   induk sehingga `cargo metadata` gagal. Workspace tetap **39 paket** dan
   `config-core` resolve ke `rust/crates/config-core/Cargo.toml`. Tidak dihapus
   permanen; tidak ada commit.
