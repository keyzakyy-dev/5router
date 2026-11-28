# ADR — 9Router → Rust

Semua keputusan di bawah dikunci pada Tahap 0.5 (2026-11-25). Nomor ADR dipakai
sebagai rujukan di `MIGRATION_PLAN.md` dan di laporan fase.

---

## ADR-001 — Bind address: hormati `HOSTNAME`, default `0.0.0.0`

**Konteks.** `MIGRATION_PLAN.md` §8 Fase 3 mencatat temuan bahwa `HOSTNAME`
diabaikan. Pengukuran Tahap 0.5 (`tests/spike/measure-bind.sh`,
`ss -ltnp`) memperlihatkan tiga jalur produksi berperilaku berbeda:

| Jalur | `HOSTNAME=127.0.0.1` | tanpa `HOSTNAME` | `HOSTNAME=0.0.0.0` |
|---|---|---|---|
| `node custom-server.js` (repo; dipakai `npm start`) | `*:PORT` ❌ | `*:PORT` ❌ | `*:PORT` ❌ |
| `.next/standalone/custom-server.js` (CMD Dockerfile) | `127.0.0.1:PORT` ✅ | `0.0.0.0:PORT` ✅ | `0.0.0.0:PORT` ✅ |
| `next start` | `*:PORT` ❌ | `*:PORT` ❌ | `*:PORT` ❌ |

Akar: `custom-server.js` meneruskan ke `next start` tanpa `-H`; Next 16 memakai
default `0.0.0.0` dan **tidak** membaca env `HOSTNAME` (hanya `server.js`
standalone yang membacanya). Konsekuensi: `npm start` membuka semua interface
apa pun nilai `HOSTNAME`; image Docker aman karena memakai standalone.

**Keputusan.**

1. Binary Rust membaca `HOSTNAME` dari env saat boot dan memanggil
   `axum::serve` pada alamat itu secara eksplisit. `HOSTNAME` kosong/tidak diset
   → `0.0.0.0` (sama dengan default Next, sama dengan `ENV HOSTNAME=0.0.0.0`
   di Dockerfile).
2. `PORT` default `20128` — tidak berubah.

   > **Diperbarui (2026-11-28).** Default port proyek rebrand kini **`60606`**
   > (`server::config::DEFAULT_PORT`), supaya dapat berjalan berdampingan dengan
   > 9Router asli di `20128`. `PORT` tetap menang bila diset. Launcher
   > (`cli/cli.js`) memakai `60606` dan `DATA_DIR` terpisah (`~/.5router`);
   > `~/.9router-rebrand` disalin sekali oleh launcher (sumber tidak dihapus).

   > **Konflik yang belum ditutup.** `MIGRATION_PLAN.md` Fase 3 menulis default
   > `127.0.0.1` bila `HOSTNAME` tidak diset; instruksi Tahap 0.5 menulis default
   > `0.0.0.0`. ADR ini mengikuti instruksi terakhir (`0.0.0.0`) karena juga sama
   > dengan `ENV HOSTNAME=0.0.0.0` di Dockerfile dan default Next. Konsekuensinya
   > kompatibel tetapi **lebih terbuka**: server tanpa `HOSTNAME` mendengarkan LAN.
   > Bila ingin sikap aman, ubah default ke `127.0.0.1` — itu satu konstanta di
   > bootstrap Rust, tidak menyentuh apa pun yang lain, dan tidak mengubah
   > kontrak HTTP. Keputusan ini menunggu review.

3. Nilai `HOSTNAME` divalidasi sebagai host/IP; nilai tak valid = boot gagal
   dengan pesan jelas (bukan diam-diam jatuh ke `0.0.0.0`, yang akan
   memperluas permukaan serangan).
4. **Selama transisi** (`app front-door`, Fase 3–9), front door Rust **wajib**
   bind `127.0.0.1` hard-coded, apa pun nilai `HOSTNAME`, supaya tidak ada dua
   server terbuka ke LAN.
5. Bukti wajib per fase: `ss -ltnp` menunjukkan alamat yang diminta, dan
   `GET http://<IP-LAN>:<PORT>/api/health` gagal saat bind loopback.

**Catatan keamanan.** Eksposur terukur hari ini dengan bind `*`: dari IP LAN
`/api/health` → 200, `/v1/models` tanpa key → 401, `POST /api/auth/reset-password`
tanpa JWT / dengan `X-Forwarded-For: 127.0.0.1` / dengan `x-9r-real-ip` palsu →
403. Artinya lapisan `LOCAL_ONLY` memang menahan (peer token di
`src/lib/auth/trustedPeer.js` + peer dari socket TCP), tapi itu lapisan kedua;
bind adalah lapisan pertama dan tidak boleh digantikan oleh guard.

---


**Diperbarui ADR-115 (Fase 3):** default bind server Rust adalah `127.0.0.1`;
`0.0.0.0` hanya bila `HOSTNAME` diset eksplisit. Lihat ADR-115 untuk alasannya.

## ADR-002 — Tanpa SSRF guard di jalur chat (dipertahankan)

**Konteks.** `assertPublicUrl`/`assertPublicUrlResolved` ada di
`src/shared/utils/ssrfGuard.js` dan dipakai hanya oleh `src/sse/handlers/fetch.js`
(web fetch), `open-sse/handlers/search/callers.js`, dan
`src/app/api/provider-nodes/validate/route.js`. Jalur
`/v1/chat/completions` → `src/sse/handlers/chat.js` → `open-sse/handlers/chatCore.js`
→ `open-sse/executors/default.js` **tidak** memanggilnya.

Alasan desain yang berlaku: `baseUrl` koneksi `openai-compatible` bisa menunjuk
loopback/LAN (Ollama, LM Studio, vLLM, gateway internal) — ini fitur, bukan
celah, karena yang mengisi `baseUrl` adalah pemilik dashboard (JWT), bukan
pengguna API key.

**Keputusan.** Port Rust mempertahankan perilaku ini **persis**: tidak ada
pemeriksaan alamat di jalur chat/executor. Stub upstream Fase 0 (dan semua fase
berikutnya) bergantung pada kebebasan ini (`baseUrl = http://127.0.0.1:20999/v1`).

**Batas yang harus tetap ada di Rust** (jangan ikut hilang):

- `webFetch`, `search`, dan `provider-nodes/validate` **tetap** memanggil guard
  yang setara (`assertPublicUrlResolved` + resolusi DNS + cek IP privat).
- Pengecualian di kode saat ini yang harus direplikasi: `callers.js` membiarkan
  `baseUrl` provider yang dikonfigurasi owner lolos guard, sedangkan `override`
  dari request tidak. Jangan "memperbaiki" asimetri ini tanpa ADR baru.
- Header `X-Forwarded-For` tetap hanya dipercaya dari peer loopback
  (`custom-server.js`), dan `x-9r-real-ip` hanya dari peer token yang cocok.

---

## ADR-003 — `/api/cloud` dipertahankan (sebagai residu, bukan fitur)

**Konteks.** `MIGRATION_PLAN.md` D-B menyimpulkan cloud sync sudah dihapus dari
repo (commit `3cca2252`). Verifikasi Tahap 0.5: **tidak ada** `src/app/api/cloud/`
di checkout ini (`ls` → tidak ada), dan tidak ada pemanggilan keluar ke cloud.
Yang tersisa hanya:

- `src/lib/db/repos/settingsRepo.js:130` `isCloudEnabled()` dan `:138`
  `getCloudUrl()` (nilai tersimpan; `NEXT_PUBLIC_CLOUD_URL` sebagai default),
- 3 kartu dashboard (`ToolDetailClient.js:15`, `ClaudeToolCard.js:12`,
  `DroidToolCard.js:11`).

**Keputusan.**

1. Tidak ada handler `/api/cloud/*` yang diport (tidak ada yang bisa diport).
   Jika muncul kebutuhan, itu ADR baru — bukan pekerjaan migrasi.
2. **Residu tetap dibawa** supaya kontrak dashboard tidak berubah:
   `GET /api/settings` tetap mengembalikan `cloudUrl`/`isCloudEnabled`,
   `PATCH /api/settings` tetap menerima keduanya, dan ketiga kartu tetap
   dirender dengan nilai yang sama.
3. Tidak ada tugas scheduler/timer cloud di Rust.

**Catatan.** Menghapus residu akan mengubah respons `/api/settings` dan tampilan
dashboard → melanggar aturan "kontrak identik". Jadi residu dipertahankan sampai
ada keputusan produk tersendiri.

---

## ADR-004 — `NEXT_PUBLIC_CLOUD_URL` (dan `NEXT_PUBLIC_BASE_URL`) jadi konfigurasi runtime

**Konteks.** Di Next, `NEXT_PUBLIC_*` di-inline saat `next build`, jadi
mengubahnya butuh rebuild. Di binary Rust dengan SPA ter-embed, aset tidak lagi
dibangun pada waktu deploy.

**Keputusan.**

1. Binary menyuntik satu blok ke `index.html` saat menyajikan:
   `<script>window.__9R_ENV__={"baseUrl":"…","cloudUrl":"…"}</script>`,
   nilainya dibaca dari env proses **saat request** (bukan saat compile).
2. Frontend memakai `window.__9R_ENV__?.cloudUrl ?? <nilai build lama>`.
   Fallback-nya harus **identik** dengan default Next sekarang:
   - `cloudUrl`: `settingsRepo.getCloudUrl()` → `settings.cloudUrl` →
     `process.env.NEXT_PUBLIC_CLOUD_URL`.
   - `baseUrl`: kosong → `location.origin` di klien, sesuai kode yang ada.
3. Nama env **tidak berubah** (`NEXT_PUBLIC_CLOUD_URL`, `NEXT_PUBLIC_BASE_URL`),
   supaya `.env` dan `docker-compose.yml` pengguna tetap jalan. Nama baru hanya
   ditambahkan kalau suatu saat perlu override tingkat server; bukan sekarang.
4. Uji terima: ubah env → restart binary → dashboard memakai nilai baru tanpa
   rebuild; baseline visual tidak berubah untuk nilai default.

**Alasan memilih runtime.** Tujuan akhirnya satu binary yang dikonfigurasi lewat
env (sama seperti PORT/DATA_DIR). Membekukan nilai ini saat build akan
mengembalikan masalah yang sama sekali lagi di tahap paket.

---

## ADR-005 — Baseline UI: pin toolchain, cakup combo media, bisa dijalankan di container

**Konteks.** Golden Fase 0 (180 capture) belum mencakup
`/dashboard/media-providers/combo/[id]` dan tidak mengunci versi browser, sehingga
run di mesin/versi lain tidak bisa dibandingkan.

**Keputusan.**

1. Fixture `tests/spike/data` diberi dua baris `combos` ber-`kind` media
   (`tts`, `image`). Dua state baseline baru: `media-combo-tts`,
   `media-combo-image` → 32 state × 3 viewport × 2 tema = **192 capture/run**.
2. `tests/ui-baseline/golden/meta.json` merekam node, platform, versi
   `playwright-core`, revisi + versi Chromium, path executable, versi `sharp`,
   daftar state, viewport, tema, dan waktu tetap. `--compare` **menolak** jalan
   bila toolchain berbeda (override eksplisit: `UI_ALLOW_TOOLCHAIN_DRIFT=1`,
   hanya untuk re-baseline).
3. `tests/ui-baseline/Dockerfile` menyediakan runner yang dapat direproduksi
   (node 24.21.0, playwright-core 1.65.1, chromium r1255, sharp 0.35.5, font
   Liberation/DejaVu + fontconfig).
4. Kriteria lulus tidak berubah: `flaky: 0` untuk 3 run, dan
   `--compare` `differing: 0`.

**Status (2026-11-25): SELESAI — `flaky: 0` dan `--compare 192/192, differing: 0`.**

Golden Fase 0 yang lama melaporkan `flaky: 31`. Akar masalahnya ada di harness,
bukan di aplikasi; tidak ada satu baris `src/` yang diubah.

| Akar | Gejala | Perbaikan (harness) |
|---|---|---|
| Limiter login in-memory per proses, dan `lockLevel` **tidak** reset saat sukses | `login-error` kadang 401 "3 attempt(s) left", kadang 429 "Too many failed attempts…". Juga `POST /api/auth/login` hilang dari `.api` saat tombol masih disabled | State `login-error` diganti `login-fail` dengan **satu** submit gagal; `recordSuccess` mereset penghitung sebelum tiap run, jadi generasi selalu sama. Banner lockout (≥5 gagal) sengaja **tidak** dijadikan state: teksnya bergantung riwayat proses |
| `<img>` provider yang tidak ada (`/providers/<uuid>.png`) di luar viewport dengan `loading="lazy"` | `meta.images` kadang 1, kadang 2 entri | `.meta.images` hanya merekam gambar yang benar-benar resolve (`complete && naturalWidth > 0`) |
| `Sidebar` memanggil `/api/version` pada timer 2500 ms | `.api` kadang 7, kadang 9 entri (+2 `GET /api/version`) | `.api` jadi **himpunan** (bukan log duplikat), dan state `dashboard` mengabaikan `/api/version` lewat `ignoreApi` |

Dua bug harness lain yang ditemukan sambil itu dan sudah diperbaiki:

- `--compare` menunjuk `golden/` (berisi `run1..3`) alih-alih `golden/run1` → memindai
  nol direktori state dan melaporkan **`differing: 0` palsu**. Sekarang resolve ke
  `golden/run1`, dan menolak jalan bila jumlah state ≠ `states × viewports × themes`.
- `clickCreateCombo` menunggu 300 ms tetap; modal memfilter `/api/models`, jadi
  sekarang menunggu `networkidle` setelah klik.

Dampak: jumlah state 33 → **32** (`login-error` → `login-fail`, lalu `login-locked`
dibuang setelah terbukti tidak bisa deterministik), jadi tetap 192 capture/run.

**Menjalankan di container.** `tests/ui-baseline/Dockerfile` mengunci node
24.21.0 / playwright-core 1.65.1 / chromium r1255 / sharp 0.35.5 + font Debian.
`meta.json` merekam semuanya, dan `--compare` **menolak** jalan bila berbeda
(`UI_ALLOW_TOOLCHAIN_DRIFT=1` hanya untuk re-baseline). Jalankan dengan `--out`
di luar repo supaya golden tidak tertimpa.

---

## ADR-006 — Stub provider bawaan: `HTTPS_PROXY` + CA lokal (mini-spike, TERBUKTI)

**Konteks.** `MIGRATION_PLAN.md` §5.3 menolak MITM untuk provider ber-`baseUrl`.
Yang belum terjawab: provider yang URL-nya hardcoded di registry
(`api.anthropic.com`, `api.openai.com`) tidak punya `baseUrl` di DB. Tanpa jawaban,
Fase 5a/5b tidak bisa direkam dengan build asli.

**Hasil spike (Tahap 0.5).** Berhasil, tanpa patch kode produksi:

- CA + leaf lokal (`tests/spike/provider-stub/ca.crt`, `leaf.pem`) di-*trust* lewat
  `NODE_EXTRA_CA_CERTS`,
- `HTTPS_PROXY=http://127.0.0.1:20998` ditangani `undici.ProxyAgent` di
  `open-sse/utils/proxyFetch.js:368` — CONNECT di-ack, TLS diterminasi lokal,
  request direkam, respons stub dikembalikan.
- Bukti: `POST /v1/messages` (host `api.anthropic.com`) dan
  `POST /v1/chat/completions` (host `api.openai.com`) terekam lengkap
  (method, path, header, body); body keluar **identik 12×** per provider.
- `app record` + `app replay`: **8/8 lulus, stabil 3×** (termasuk dump DB).
- Runner: `tests/spike/provider-stub/run-harness.sh`, input:
  `tests/spike/provider-stub/inputs.jsonl`, proxy: `tests/spike/provider-stub/mitm.mjs`.

**Keputusan.**

1. Untuk provider non-`baseUrl`, rekaman memakai `HTTPS_PROXY` + CA lokal.
   `NO_PROXY` harus **tidak** memuat host provider.
2. `proxyFetch` punya fallback `rejectUnauthorized:false` bila TLS gagal dan
   `STRICT_SSL` tidak diset. Di spike ini tidak terpakai. Saat merekam, set
   `STRICT_SSL=true` supaya jalur yang terekam adalah jalur verifikasi normal,
   bukan fallback diam-diam.
3. Batas: hanya HTTP/1.1 + TLS. Framing biner provider (kiro EventStream, cursor
   protobuf, commandcode NDJSON) juga lewat TLS, jadi ikut bisa ditangkap — tapi
   `app replay` membandingkan **respons klien**, bukan frame upstream; fixture
   byte-exact untuk 5c tetap wajib (D-E).
4. Temuan sampingan yang harus diingat: saat boot app memanggil
   `GET https://opencode.ai/zen/v1/models` (28× dalam satu sesi rekam). Artinya
   rekaman apa pun yang memakai proxy global akan menangkap panggilan ini dan
   harus di-*ignore* secara eksplisit, atau `NO_PROXY=opencode.ai` dipakai.

**Alternatif yang tetap ditolak:** patch hook test di salinan repo (hasil rekaman
tidak membuktikan build asli). Untuk provider yang sama sekali tidak bisa
di-proxy, itu jalur terakhir dan harus dicatat di ADR fase 5c.

---

## ADR-007 — Pengecualian bar `gate` 3× LOC untuk `chatCore.js`/translator

Diadopsi dari `MIGRATION_PLAN.md` D-G. Alasannya: `chatCore.js` dan
`open-sse/translator/*` memegang percabangan format yang panjang dan datar
(switch atas pasangan `source:target`), sehingga port idiomatik Rust memang lebih
panjang dari sumber JS. Batas 3× LOC berlaku **hanya** untuk dua area itu; crate
lain wajib memenuhi bar normal. Setiap pengecualian dicatat per crate saat gate
dijalankan.

---

## ADR-008 — Struktur crate Rust dan aturan bukti per unit (Fase 1)

**Konteks.** `rust/` sebelumnya hanya berisi `app-cases/` (rekaman Fase 0). Fase 1
mulai menulis kode Rust.

**Keputusan.**

1. Satu Cargo workspace di `rust/`, satu crate per klaster unit (bukan per file).
   Crate pertama: `schema-translator` (`open-sse/translator/schema/*`) dan
   `identity` (`apiKey`, `machineId`, `jwt-secret`, verifikasi password).
2. `serde_json` dipakai dengan `preserve_order` (R1) di seluruh workspace.
3. **Aturan vektor uji**: setiap nilai harapan di test Rust harus dihitung dari
   implementasi Node asli (perintah `node -e` dicatat di komentar test). Tidak ada
   vektor yang dikarang. Dua kesalahan vektor terjadi saat menulis klaster ini dan
   keduanya tertangkap karena aturan itu.
4. Uji kompatibilitas identitas hidup di `tests/compat/identity-crosscheck.mjs`,
   bukan sebagai fixture statis: Rust membuat → Node memvalidasi, dan sebaliknya.
   Crate `identity` menyediakan `examples/crosscheck.rs` sebagai jembatan JSON.
5. Env dibaca di pembungkus tipis (`load_jwt_secret`, `secret()`), logika murni
   menerima nilainya sebagai argumen. Ini yang membuat test tidak balapan pada
   variabel proses global — kegagalan nyata pertama di klaster ini.

**Deviasi dari rencana.** `src/lib/auth/dashboardSession-crypto.js` **tidak ada**
di checkout ini (yang ada `dashboardSession.js`; kripto JWT-nya pakai `jose`).
Yang diport dari berkas itu adalah `loadJwtSecret` dan `verifyDashboardPassword`'s
cabang bcrypt. Penandatanganan/verifikasi JWT (HS256) belum diport — masuk Fase 3
bersama route `/api/auth/*`.

**Skipped:** `node-machine-id`'s platform probing. `$DATA_DIR/machine-id` adalah
sumber otoritatif setelah host pernah menjalankan build Node; bila file tidak ada,
Rust membuat UUID dan menyimpannya (sama seperti cabang `catch` JS). Tambahkan
probe per-OS hanya bila ada host yang belum pernah menjalankan build Node.

`loginLimiter` belum diport: ia bergantung pada header permintaan, jadi masuk
Fase 3 saat ada middleware-nya.

---

## ADR-009 — Pemetaan ulang unit Fase 1, dan tabel yang digenerate dari JS

**Konteks.** `MIGRATION_PLAN.md` §8 Fase 1 mendaftar `open-sse/config/*` dan
`providerModels` sebagai leaf murni. Verifikasi impor (bukan asumsi) menunjukkan
sebagian tidak begitu. Rencana juga menyebut `src/lib/db/helpers.js` yang tidak
ada (yang ada direktori `helpers/`).

**Keputusan.**

1. **Pindah fase** (dasar: impor aktual, bukan ukuran berkas):

   | Unit | Fase | Alasan |
   |---|---|---|
   | `config/{appConstants,constants,providerModels}` | 4 | impor `providers/index.js` → registry 152 berkas |
   | `config/kiroConstants` | 4–5 | impor `translator/concerns/thinkingUnified` → `capabilities`, `thinkingLevels`, registry |
   | `providers/capabilities` | 4 | impor `providers/pricing.js` + `visionPatterns.js` |
   | `db/helpers/{kvStore,metaStore}` | 2 | impor `../driver.js` |
   | `auth/loginLimiter` | 3 | header permintaan + `trustedPeer` |
   | `shared/utils/selectableModels` | 4 | impor `@/shared/constants/models` |
   | `shared/utils/ssrfGuard` | 5 | `node:dns`; ADR-002 mewajibkan padanannya |

2. **Tambahan ke Fase 1**: `src/lib/dataDir.js`, karena `db/paths.js` bergantung
   padanya; tanpa itu path `$DATA_DIR` tidak bisa disamakan.

3. **Tabel dan literal tidak diketik ulang.** Untuk klaster yang isinya semata
   data (`googleTtsLanguages`, `ttsModels`, `codexInstructions`,
   `defaultThinkingSignature`) nilai Rust **digenerate** dari modul JS yang
   benar-benar dijalankan Node:

   - `tests/compat/gen-config-core-tables.mjs` → `src/tables_generated.rs`
   - `tests/compat/gen-config-core-literals.mjs` → `src/literals_generated.rs`

   Keduanya mendukung `--check` (exit 1 bila melenceng). Generator menjalankan
   `cargo fmt -- <file>` pada hasilnya lewat `tests/compat/lib/format-rust.mjs`,
   supaya `cargo fmt --check` dan `--check` tidak bisa saling bertentangan. Ini
   memperkuat ADR-008 butir 3: untuk tabel besar, "dihitung dari Node" berarti
   dihasilkan oleh Node, bukan dibaca lalu disalin.

   **Toolchain dipin** di `rust/rust-toolchain.toml` → `1.100.0`, yaitu versi
   yang menjalankan seluruh gate Cluster 1a (`rustc 1.100.0 (0ef1bc386)`,
   `rustfmt 1.11.0-stable (0ef1bc3860)` — hash commit sama, jadi formatter
   memang milik toolchain itu). Alasan dipin: byte hasil format ikut di-commit,
   sehingga `rustfmt` dari rilis stabil lain bisa menulis ulang berkas generated
   dan membuat `--check` gagal permanen tanpa ada perubahan data. Generator
   memanggil `cargo fmt` (bukan `rustfmt` dari PATH) agar resolusi toolchain
   sama dengan gate. Bila formatter tidak tersedia, kedua generator berhenti
   dengan pesan yang sama dan **exit 1** — tidak pernah melewati pemeriksaan
   dan tidak pernah menulis berkas; `--check` sendiri murni baca-saja.

4. **Bukti perilaku tetap dari runtime, bukan dari generator.** Crosscheck
   menjalankan `cargo run -p config-core --example emit` dan membandingkan JSON
   hasil Rust dengan modul JS asli untuk: nilai AWS/Bedrock/EventStream, paritas
   regex `AWS_REGION_PATTERN`/`AWS_PROFILE_PATTERN`/`modelFamilyPatterns`,
   identitas Kiro, batas media, `ollamaModels`, seluruh `TTS_MODELS_CONFIG`,
   `getTtsVoicesForModel`, dan teks penuh `codexInstructions` +
   `defaultThinkingSignature`.

**Temuan yang tertangkap aturan bukti.** Perbandingan pertama memakai
`String.length` JS vs `str::len()` Rust dan melaporkan selisih 26 untuk
`codexInstructions`. Itu bukan bug: 13 karakter non-ASCII di berkas itu
memakan 2 byte masing-masing di UTF-8 tapi 1 unit di UTF-16 — persis risiko R3.
Perbaikannya: bandingkan **teks penuhnya**, dan sertakan kedua ukuran
(`codexBytes` = byte Rust, `codexUtf16Length` = `.length` JS). Perbandingan
panjang saja tidak akan pernah menangkap karakter yang tertukar.

**Skipped.** `get_model_info` menerima tabel override sebagai parameter walau
`MODEL_INFO` kosong di sumber; tanpa itu tanda tangan berubah saat entri pertama
ditambahkan. `kiroConstants` sengaja **tidak** ikut klaster ini walau berkasnya
sama-sama konstanta, karena impornya menyeret `capabilities` — memportnya
sekarang berarti memport Fase 4 lebih dulu.

---

## ADR-010 — Cluster 1b tahap 1: 11 unit penuh, 4 unit sebagian

**Konteks.** Verifikasi impor menunjukkan kelima belas unit `open-sse/utils/*`
tidak mengimpor modul proyek mana pun, jadi semuanya layak Fase 1. Namun
sebagian perilakunya bukan "nilai murni": ada regex dinamis, decoder base64
milik Node, I/O filesystem, `fetch` ke npm, dan probe runtime `zlib`.

**Keputusan.** Crate baru `utils-core`. Sebelas unit dipindahkan penuh; empat
dipindahkan **sebagian** dan sisanya ditunda dengan fase tujuan eksplisit.

### Dipindahkan penuh

| Unit | Modul Rust | Bukti |
|---|---|---|
| `sseConstants` | `sse` | konstanta + urutan header |
| `sse` | `sse` | `sseChunk`, `chatChunkSse` (urutan kunci JSON) |
| `modelMarkers` | `model_markers` | marker `[1m]` ber-anchor, trim dulu |
| `upstreamHeaders` | `upstream_headers` | hanya `retry-after`, `x-should-retry`, `anthropic-ratelimit-*` |
| `clientDetector` | `client_detector` | 11 vektor deteksi + 5 aturan passthrough |
| `codexToolSchema` | `codex_tool_schema` | penghapusan `pattern` `\p{…}`, `properties` tidak diperlakukan sebagai keyword |
| `geminiCookies` | `gemini_cookies` | termasuk kuirk `{"cookies":[]}` |
| `claudeSignature` | `claude_signature` + `base64_node` | E-form/R-form, strip `#` |
| `ollamaTransform` | `ollama_transform` | state machine `push`/`flush` |
| `debugLog` + `zstdCompat` | `debug_log` | `DebugLog::new(enabled)`, timestamp diinjeksi, `ACCEPT_ENCODING` konstan |

### Dipindahkan sebagian

| Unit | Dipindahkan | Ditunda | Alasan | Fase |
|---|---|---|---|---|
| `tagBlocks` | `find_tag_blocks`, `find_attr_tag_blocks` | `findTagBlocks` yang menerima `RegExp` apa pun | API Rust memakai teks tag (keputusan D-1); pemanggil produksi selalu literal | — (cukup) |
| `webCookieAuth` | 8 fungsi: strip prefix, JSON cookies, normalize, Playwright, extract, Grok, multi-header | — | Dynamic `RegExp` diganti pemindaian literal; tidak perlu dependensi regex | — (cukup) |
| `claudeCliVersion` | `cmp`, `is_version`, `set_fallback`, `get`, `apply_headers` | `lookup`, `ensureClaudeCliVersion`, `fetch` npm, timer TTL/retry, `AbortController` | Butuh HTTP client + clock; bukan logika murni | **Fase 5** |
| `requestLogger` | `format_timestamp`, `mask_sensitive_headers`, `session_folder_name` | `createRequestLogger`, `createLogSession`, `writeJsonFile`, append chunk, legacy `logError` | Seluruhnya I/O filesystem (`fs`, `path`, `process.cwd()`) | **Fase 6** |

### Deviasi dan keputusan implementasi

1. **`upstreamHeaders` — urutan.** JS `Headers.forEach` mengiterasi dalam urutan
   terurut; `upstream_response_headers` mempertahankan urutan sumber. Crosscheck
   membandingkan **urutan kunci** kedua sisi, bukan hanya isinya.
2. **`codexToolSchema` — identitas objek.** JS mengembalikan referensi yang sama
   bila tidak berubah. Rust mengembalikan `(Value, usize)`; `removed > 0` adalah
   sinyal "berubah" (D-4).
3. **`claudeCliVersion` — pola tidak ber-anchor.** `/claude-cli\/\d+\.\d+\.\d+/g`
   juga cocok di dalam `notclaude-cli/1.1.1`, dan itu direplikasi. Versi awal
   port saya mensyaratkan batas token; crosscheck menangkapnya.
4. **`ollamaTransform` — dua baris `done:true`.** `finish_reason: "stop"` tanpa
   tool call memancarkan `done:true`, lalu `flush()` memancarkan lagi. Ini
   perilaku JS dan dipertahankan; dua test menegaskannya.
5. **`debugLog` — `NODE_ENV` dibaca saat impor.** Rust menerima `enabled` dari
   pemanggil (ADR-008 butir 5) dan timestamp sebagai argumen, sehingga bisa
   diuji tanpa membekukan jam global.
6. **`zstdCompat` — deviasi runtime diketahui.** JS mengiklankan `zstd` hanya di
   Node ≥ 22.15 (probe `zlib.createZstdDecompress`). Rust selalu memakai
   `"gzip, deflate, br, zstd"`; deteksi runtime tidak ditambahkan (D-8).
7. **`requestLogger::format_timestamp` tidak di-glob re-export** dari `lib.rs`
   karena bertabrakan dengan `debug_log::format_timestamp` (formatnya berbeda:
   `HH:MM:SS` vs `YYYYMMDD_HHmmss_SSS`). Keduanya tetap dijangkau lewat jalur modul.

**Bukti.** `tests/compat/utils-crosscheck.mjs`: 69 pembandingan, semuanya
membandingkan **teks/objek hasil**, bukan jumlah atau panjang. Tiga bug nyata
tertangkap olehnya selama penulisan (urutan `Headers`, `[DONE]` setelah tool
call, dan bentuk tag tanpa atribut).

---

## ADR-011 — Crate `aws-core`: EventStream framing + SigV4

**Konteks.** `open-sse/utils/awsEventStream.js` (195 LOC) dan
`open-sse/utils/awsSigv4.js` (172 LOC) adalah satu-satunya dua modul AWS yang
murni: tidak ada network, filesystem, timer, atau state global. Keduanya akan
dipakai bersama oleh `executors/kiro.js`, `executors/bedrock.js`, dan
`shared/awsCredentials.js` di Fase 4/5.

**Keputusan.**

1. Crate terpisah `aws-core`, bukan bagian dari `utils-core`. Alasan: nanti
   `awsCredentials` (Fase 4) butuh tempat yang sama, dan mencampurnya ke util
   umum akan memaksa pemecahan crate saat itu.
2. Konstanta protokol dibaca dari `config-core::aws` — `AWS_EVENTSTREAM_*`,
   `AWS_SIGV4_*`. Tidak ada nilai yang diduplikasi.
3. Kriptografi memakai `sha2`, `hmac`, `hex` yang **sudah ada** di workspace
   (dipakai `identity`). Tidak ada dependency baru.
4. **HEADERS sebagai `BTreeMap`.** `canonicalizeHeaders` JS mengurutkan nama,
   jadi `BTreeMap` menghasilkan urutan yang sama tanpa langkah sort terpisah.
   Input tetap `&BTreeMap` supaya pemanggil tidak bisa mengandalkan urutan sisip
   yang JS pun tidak pakai.
5. **`encode_event_frame` menerima slice `(&str, &str)`**, bukan map. `Object.entries`
   JS memakai urutan sisip, dan `BTreeMap` akan mengurutkannya — urutan header
   memengaruhi byte frame. Pemanggil Rust bertanggung jawab atas urutan, sama
   seperti objek JS.
6. **`sign_aws_request` mengembalikan `SigningTrace`.** Crosscheck membandingkan
   canonical request, string-to-sign, payload hash, signing key, dan signature
   secara terpisah, bukan hanya `Authorization`. Tanpa ini, dua bug yang saling
   meniadakan tidak akan terlihat.
7. **Jam disuntik**: `SignRequest` membawa `amz_date`/`date_stamp` yang sudah
   diformat. Tidak ada `Date::now()` di crate.

**Deviasi yang diketahui.**

- **Teks error JSON.** JS menyisipkan pesan parse V8
  (`Unexpected token 'o', "notjson" is not valid JSON`); Rust memakai teks serde.
  Prefiks `AWS EventStream payload is not valid JSON` sama; isi dalam kurung
  berbeda. Crosscheck membandingkan hanya prefiks untuk kasus itu.
- **Header tipe 5/8/9.** JS melewati header tipe 5 dan 8 (`offset += 8` tanpa
  assignment) sehingga key-nya hilang dari objek hasil. Port memakai
  `HeaderValue::Skipped` lalu tidak memasukkannya ke map, jadi hasilnya identik.
- **`HeaderValue::Bytes`.** Tipe 6 mengembalikan `Uint8Array` di JS; di Rust
  `Vec<u8>`. Crosscheck menormalkan keduanya ke `{"__bytes": "<hex>"}`.

**Tidak diuji.** Frame dengan header tipe 2/3/4/5/6/8/9 (angka, bool, bytes,
timestamp) — `encodeEventFrame` JS hanya menulis tipe 7, jadi tidak ada jalur
produksi yang menghasilkannya. Parser Rust menanganinya dan diuji unit, tetapi
tidak dibandingkan byte-per-byte dengan JS karena tidak ada fixture sumber.
Tambahkan bila ada provider yang benar-benar mengirim header non-string.

---

## ADR-012 — `error-core`: tiga fungsi murni, empat ditunda

**Konteks.** `open-sse/utils/error.js` (150 LOC) mencampur pembentukan body JSON
dengan pembuatan `Response`, writer stream, dan parsing respons upstream.

**Keputusan.**

| Fungsi JS | Status | Alasan |
|---|---|---|
| `buildErrorBody` | **diport** | murni setelah `errorConfig` diport |
| `unavailableResponse` | **diport**, clock diinjeksi | satu-satunya ketergantungan waktu adalah `Date.now()` |
| `formatProviderError` | **diport** | membaca `Error.message`/`.code`/`.cause`; dipetakan ke `JsError` |
| `createErrorResult` | **tidak diport** | hasilnya wajib memuat `.response`; setiap pemanggil memakai `if (result.success) return result.response`, jadi struct tanpa response akan menjadi port palsu |
| `errorResponse` | **tidak diport** | membangun `Response` + header |
| `writeStreamError` | **tidak diport** | butuh `WritableStreamDefaultWriter` |
| `parseUpstreamError` | **tidak diport** | butuh `response.text()` dan `executor.parseError` |

Fungsi yang ditunda tidak muncul sebagai stub di crate — tidak ada yang bisa
disalahartikan sebagai port penuh.

**Temuan: `Response` menormalkan header.** Crosscheck pertama membandingkan
urutan sisip internal Rust dengan `[...response.headers]` dan gagal. Penyebabnya
bukan port, tapi `Headers`:

- nama di-*lowercase*,
- daftar diurutkan,
- nama yang sama dengan kapitalisasi berbeda **digabung** dengan `", "`.

Karena `unavailableResponse` sengaja memakai `retry-after` huruf kecil
berdampingan dengan `Content-Type` berhuruf besar, posisi sortir header extra
bisa berbeda dari urutan sisip. `UnavailableResponse::headers` karena itu
menyimpan **urutan sumber**, dan crosscheck membandingkan bentuk yang benar-benar
dilihat klien (`normaliseAsResponse`). Layer HTTP Rust di Fase 3 wajib melakukan
normalisasi yang sama; ADR ini mencatatnya supaya tidak hilang.

**Deviasi yang diketahui.**

- **`provider`/`model` tidak menjadi parameter.** JS menyertakannya di tanda
  tangan tetapi tidak pernah membacanya; meneruskannya akan menyarankan efek
  yang tidak ada.
- **`statusCode` falsy.** JS memakai `statusCode || error.code || "FETCH_FAILED"`.
  Rust menerima `Option<&str>` dan memperlakukan `None`/`""`/`"0"` sebagai falsy.
  `0` di JS adalah falsy; memetakannya eksplisit mencegah perbedaan.
- **`retryAfter` non-ISO.** `parse_iso8601_ms` hanya menerima format
  `toISOString` dengan sufiks `Z`; offset waktu ditolak (mengembalikan `None`)
  alih-alih ditebak. Tidak ada pemanggil yang mengirim offset.

**Tidak diuji.** `createErrorResult`, `errorResponse`, `writeStreamError`,
`parseUpstreamError` — sengaja di luar cakupan. Crosscheck mencatat bahwa
`.response` memang ada di JS, sebagai bukti mengapa `createErrorResult`
dikeluarkan.

---

## ADR-013 — `db-core`: jsonCol + nullBytes, dan mengapa tidak ada `undefined`

**Konteks.** Dua helper `src/lib/db/helpers/*` adalah satu-satunya bagian
Cluster 1c yang murni. `db/version`, `dataDir`, dan `db/paths` ditunda: dua yang
terakhir karena filesystem dan evaluasi saat impor, `version` karena
`getAppVersion` membaca `process.cwd()` lalu meng-cache hasilnya selamanya.

**Keputusan 1 — `undefined` tidak direpresentasikan terpisah.**

Diukur terhadap modul asli, `null` dan `undefined` **tidak terbedakan** di kedua
fungsi:

| Panggilan | `null` | `undefined` |
|---|---|---|
| `parseJson(x)` | `null` | `null` |
| `parseJson(x, FB)` | `FB` | `FB` |
| `stringifyJson(x)` | `"null"` | `"null"` |

Penyebabnya `str == null` (longgar) dan `value ?? null`. Karena itu API Rust
memakai `Option`: `None` berarti "tidak ada argumen, `null`, atau `undefined`",
dan crosscheck membuktikan ketiganya sepakat lewat 4 pembandingan pasangan.
Menambah `JsValue::Undefined` akan menyiratkan perbedaan yang kontraknya tidak
punya.

**Keputusan 2 — `parse_json_or` ada karena pemanggil nyata memakainya begitu.**

`index.js` memanggil `parseJson(r.data, {})` dan `parseJson(r.models, [])`, jadi
varian yang menerima `Value` fallback langsung menghindari `clone` di jalur baca
DB. Keduanya diuji terpisah.

**Keputusan 3 — `strip_null_bytes` mengembalikan `String`, plus
`strip_null_bytes_text` yang mengembalikan `Option<String>`.**

Varian `Option` meniru pemeriksaan referensi JS (`r === v`): `None` berarti tidak
ada NUL dan pemanggil boleh memakai nilai aslinya. `driver.js` memakai hasilnya
per-parameter; `Array.map` di sana **tidak** diport (di luar unit).

**Deviasi yang diketahui.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | `parseJson` pada input non-string (mis. `42`) mengembalikan nilai itu; Rust tidak punya parameter untuk itu | Pemanggil bertipe hanya meneruskan string/`None`; cabang ini tidak terjangkau |
| 2 | `NaN`/`Infinity` tidak bisa direpresentasikan | `serde_json::Number::from_f64` menolak keduanya (`None`). `JSON.stringify(NaN)` di JS menghasilkan `"null"`. Tidak ada kolom DB yang menyimpan angka non-hingga — token/cost selalu berasal dari `parseInt`/`parseFloat` upstream. **Belum diuji**; jika muncul, perlu keputusan baru |
| 3 | `undefined` bersarang di dalam objek (`{a: undefined}` → JS membuang key) | Tidak bisa muncul dari pemanggil Rust bertipe. Tidak diuji dengan sengaja |

**Tidak diuji.** Cabang deviasi 1–3 di atas, karena tidak terjangkau dari API
Rust. Crosscheck membandingkan 54 kasus yang benar-benar dipakai.

---

## ADR-014 — `db-version-core`: slug dan parse versi, tanpa filesystem

**Konteks.** `src/lib/db/version.js` mencampur dua hal: `timestampSlug(date)`
yang murni, dan `getAppVersion()` yang membaca `<cwd>/package.json` dengan `fs`
lalu meng-cache hasil pertama di variabel modul. Hanya yang pertama diport.

**Keputusan.**

1. **`timestamp_slug(year, month, day, hour, minute, second)`** menerima
   komponen waktu **lokal** yang sudah dihitung pemanggil. Tidak ada konversi
   zona waktu, tidak ada `chrono`, tidak ada `OnceLock`. Pemanggil Rust di Fase 2
   memakai `chrono::Local` untuk mendapatkan komponen tersebut.
2. **`parse_package_version(&str) -> AppVersion`** adalah langkah parse di dalam
   `getAppVersion`, bukan `getAppVersion` itu sendiri. Teks file diberikan
   pemanggil; crate tidak menyentuh `fs`, `cwd`, atau cache.
3. **`AppVersion` menyimpan `String`**, yaitu hasil `String(pkg.version ||
   "0.0.0")` — nilai yang benar-benar masuk `_meta.appVersion` dan nama folder
   backup.

**Temuan: versi tidak divalidasi dan tidak diubah tipenya.** Sumber hanya
`pkg.version || "0.0.0"`. Diukur:

| input | JS `getAppVersion()` | tipe |
|---|---|---|
| `{"version":"abc"}` | `"abc"` | string — **bukan** semver, tetap diterima |
| `{"version":123}` | `123` | **number** |
| `{"version":["1"]}` | `["1"]` | **object** |
| `{"version":0}` / `false` / `""` / `null` / tidak ada | `"0.0.0"` | string |
| JSON rusak, `null`, `[]`, `"hello"`, `123` di akar | `"0.0.0"` | string |

Karena itu parser Rust **tidak** memakai validasi semver; ia meniru rangkaian
falsy JS lalu `String()`. `{"version":["a","b"]}` → `"a,b"`,
`{"version":{"a":1}}` → `"[object Object]"`, `["a",null]` → `"a,"` sesuai
`Array.prototype.join`.

**`AppVersion { raw, display }` — ADR ini direvisi.** Versi pertama menyimpan
hanya `String` dan dicatat sebagai deviasi. Audit lanjutan menunjukkan deviasi
itu menghilangkan satu perilaku: `migrate.js:296` melakukan
`oldVer !== newVer` dengan `oldVer` (dari SQLite `TEXT`) yang **selalu string**,
sedangkan `newVer` mempertahankan tipe `package.json`. Untuk `{"version":123}`
itu berarti `"123" !== 123` → `true`, sehingga `appVersion` ditulis ulang setiap
boot. Menirunya butuh tipe asli, bukan stringnya.

Jadi `parse_package_version` mengembalikan:

- `raw`: `pkg.version || "0.0.0"` **sebelum** stringifikasi — `{"version":123}`
  menyimpan number 123.
- `display`: `String(raw)` — yang diterima `_meta.appVersion` dan nama folder
  backup.

Adapter Fase 2 meniru JS dengan membandingkan `old_ver != version.raw`
(bukan `version.display`): string dibandingkan per nilai, tipe non-string tidak
pernah `===` terhadap string.

**Stringifikasi angka.** `serde_json::Value::to_string()` **tidak** setara
dengan `String()`. Diukur: float `1.0` → serde `"1.0"`, JS `"1"`; `-0.0` →
serde `"-0.0"`, JS `"0"`; `u64` `9007199254740993` → serde utuh, JS
`"9007199254740992"`. Port karena itu memakai `js_number_to_string`, implementasi
ECMAScript `Number::toString`: notasi biasa untuk `1e-6 ≤ |x| < 1e21`, eksponen
di luarnya, digit terpendek, `e+21`/`e-7` dengan tanda eksplisit. 15 vektor
dibandingkan langsung dengan `String()` JS.

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | Integer > 2^53 (mis. `123456789012345678901`) tercetak satu digit beda: Rust `"123456789012345670000"`, JS `"123456789012345680000"` | `serde_json` membulatkan integer yang tidak muat `i64`/`u64` ke f64 lewat parser-nya sendiri, satu ULP di atas pembulatan `JSON.parse`. Menirunya butuh teks angka verbatim; setiap ekstraksi berbasis teks yang saya coba salah untuk nilai bertingkat (`{"version":{"a":1}}`), jadi tidak dilakukan. `package.json` nyata tidak pernah berisi versi sebesar ini. Crosscheck menegaskan deviasi ini sebagai asersi eksplisit, bukan melewatinya diam-diam. |
| 2 | Komponen di luar rentang (mis. bulan 13) diformat apa adanya | Sumber juga tidak memvalidasi; `padStart(2)` hanya menambah nol di kiri. Pemanggil Rust selalu memberi komponen valid dari `chrono::Local`. |

**Tidak diuji.** `getAppVersion()` membaca file dan cache-nya — sengaja di luar
cakupan; diuji kelak di adapter Fase 2 bersama `dataDir`/`db/paths`. Komponen
waktu di luar rentang tidak diuji karena tidak terjangkau dari pemanggil.
Perbandingan `oldVer !== newVer` yang sebenarnya berada di `migrate.js`; yang
diuji sekarang adalah aturan adapter di atas pasangan `{raw, display}`, bukan
`migrate.js` itu sendiri.

---

## ADR-015 — `pi-models-core`: seluruh modul, tanpa filesystem

**Konteks.** `src/shared/utils/piModels.js` adalah modul murni: ia membangun dan
membaca entri `models.json` Pi dari nilai yang sudah dipegang pemanggil. I/O-nya
(route `pi-settings`, `GenericCliToolCard`) ada di pemanggil, bukan di modul.
17 ekspor diperiksa satu per satu; **semuanya murni** dan diport.

**Keputusan.**

1. **API berbasis `serde_json::Value`.** `caps`/`info`/`cfg` di JS adalah objek
   bebas bentuk, bukan struct tetap; struct Rust akan menolak nilai yang sumber
   terima dan mengubah urutan kunci. `pi_model_caps` mengembalikan `Map<String,
   Value>` dengan urutan sisip `PI_DEFAULT_CAPS` lalu kunci pemanggil, persis
   spread `{ ...PI_DEFAULT_CAPS, ...caps }`.
2. **`num()` menserialisasi angka seperti `JSON.stringify`** — integral di dalam
   2^53 menjadi `Number` integer (bukan `400000.0`), non-hingga menjadi `null`.
   Tanpa ini `capsFromModelInfo` menghasilkan `400000.0` dan crosscheck gagal
   pada perbandingan string.
3. **Semantik angka JS diport, bukan didekati.** `Number(v)` lengkap (string
   numerik, `0x`/`0b`/`0o`, `Infinity`, `[]`→0, `[x]`→x, `[a,b]`→NaN),
   `Math.round` (setengah ke +∞), `toFixed(2)` (pembulatan pada digit ke-40 dari
   ekspansi desimal eksak, jadi kasus batas seperti `1.005` benar), dan
   `Number::toString` (`1M`, bukan `1.0M`; eksponen di luar `1e21`).
4. **`capOptions` memakai `includes` (SameValueZero) dan sort stabil** dengan
   pembanding `a - b`; selisih `NaN` dianggap sama, seperti di JS.
5. **`readPiModels` memakai `String(entry.id)` sebagai kunci `caps`**; id yang
   hilang menjadi kunci `"undefined"` (seperti JS), sementara `ids` membawa
   `null` untuknya.

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | Men-spread `caps` non-objek (`{...[1,2]}` → `{0:1,1:2}`) tidak ditiru | Hanya objek JSON yang menimpa default. Kunci yang bisa muncul dari spread itu selalu numerik dan tidak pernah dibaca `buildPiModelEntry`, jadi entri keluarannya identik; hanya `piModelCaps` itu sendiri yang akan berbeda. Tidak pernah dipanggil dengan nilai seperti itu oleh pemanggil bertipe. |

**Tidak diuji.** Deviasi 1. Crosscheck membandingkan 183 kasus terhadap modul
JS asli, termasuk 15 asersi yang dinyatakan `tests/unit/cli-tools-pi-model-caps.test.js`
dan empat pemeriksaan urutan kunci.

---

## ADR-016 — `provider-custom-models-core`: identitas referensi dan `Object.entries`

**Konteks.** `src/shared/utils/providerCustomModels.js` hanya mengekspor dua
fungsi: `applyQoderModelNames` dan `getProviderCustomModelRows`. Keduanya murni
(tidak ada fs/env/network/state); keduanya diport, tidak ada yang dikecualikan.
Pemanggil: `page.js`, `CompatibleModelsSection.js`, `PassthroughModelsSection.js`,
`ModelsCard.js`, `ModelSelectModal.js`, `selectableModels.js`.

**Keputusan.**

1. **Identitas referensi dipertahankan.** `applyQoderModelNames` mengembalikan
   array **asli** untuk alias selain `qd`/`qdcn`, dan suite sumber menguji
   `toBe(models)`. `Vec<Value>` tidak bisa membawa perbedaan itu, jadi API Rust
   mengembalikan `Option<Vec<Value>>`: `None` = referensi yang sama, `Some` =
   array baru (walau isinya identik). Crosscheck membandingkan `sameRef`
   terhadap `result === models`, bukan sekadar isinya.
2. **Opsi dibaca sebagai `Value`, bukan struct.** Sumber melakukan destructuring
   dengan default dan tidak memvalidasi bentuk; struct Rust akan menolak opsi
   yang sumber terima. Default yang ditiru: `customModels: []`, `modelAliases:
   {}`, `builtInModels: []`, `type: "llm"`, `includeLegacyAliases: true`.
3. **`modelType` memakai `||`, bukan `??`.** `model.kind || model.type ||
   "llm"` berarti kind falsy (`""`, `0`, `false`) jatuh ke `type`, dan hasilnya
   bisa bukan string. `js_truthy` dipakai apa adanya.
4. **`Object.entries` diurutkan seperti JS.** Kunci ber-indeks array naik lebih
   dulu, lalu sisanya menurut urutan sisip. Tanpa ini alias `"0"`/`"1"` muncul
   di posisi yang salah. `js_object_entries` meniru aturan itu (indeks < 2^32-1,
   bukan nol di depan).
5. **`providerAlias` yang tidak ada ≠ `null`.** `model.providerAlias !==
   undefined` bernilai `false` bila keduanya tidak ada, jadi model tanpa alias
   tetap cocok saat opsi juga tanpa alias; `fullModel` lalu menjadi
   `"undefined/<id>"` seperti template literal JS. `Option<Value>` menyimpan
   perbedaan ini.
6. **Urutan kunci baris** dipertahankan: `id, name, fullModel, source, type`
   (custom) dan `id, alias, fullModel, source, type` (legacy).

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | `===` pada dua objek yang sama-sama `type`/`kind` objek: JS membandingkan identitas referensi, Rust struktural | Tidak terjangkau — kedua pemanggil selalu memberi string; crosscheck tidak memberi kasus ini |
| 2 | Entri `null` di `customModels`/`builtInModels`/`models`: JS melempar (`model.id`), Rust melewatinya | Pemanggil nyata meneruskan array berbentuk API; meniru throw berarti membuat API Rust yang panik |

**Tidak diuji.** Kedua deviasi, karena tidak terjangkau dari pemanggil.
Crosscheck membandingkan 69 kasus terhadap modul JS asli, termasuk seluruh
fixture `tests/unit/provider-custom-models.test.js`, empat pemeriksaan identitas
referensi, dan satu pemeriksaan urutan kunci.

---

## ADR-017 — `key-access-core`: casing, JSON, dan fail-closed

**Konteks.** `src/shared/utils/keyAccess.js` mengekspor empat helper murni; satu-
satunya impor adalah `src/shared/constants/keyAccess.js`, yang tidak mengimpor
apa pun. Keempatnya diport, tidak ada yang dikecualikan. Setengah engine
(`src/sse/services/keyAccess.js` — resolusi combo/alias/node dari DB) **tidak**
termasuk dan tetap di JS.

**Keputusan.**

1. **Nilai konstanta ikut diport** (`KEY_ACCESS_MAX_ENTRIES = 200`,
   `KEY_ACCESS_MAX_ENTRY_LENGTH = 256`, `KEY_ACCESS_UNRESTRICTED`,
   `KEY_ACCESS_PROVIDER_AS_MODEL_KINDS`, `KEY_ACCESS_COMBO_OWNER`,
   `keyAccessDeniedMessage`) karena modul sumber bergantung padanya dan
   crosscheck membandingkannya langsung.
2. **`restricted` hanya dari kolomnya.** `restrictedCol === 1 || === true`;
   string `"1"` tidak dihitung. `allow` yang bukan string, kosong, atau bukan
   JSON menjadi `[]`. Tidak ada jalur yang membuat key restricted jadi
   unrestricted.
3. **`validateKeyAccessInput` menolak, tidak memperbaiki.** `null`, array,
   `restricted` non-boolean, `allow` non-array, entri non-string, field tak
   dikenal, >200 entri, entri >256 karakter — semuanya `Err`. Panjang dihitung
   dalam UTF-16 code unit seperti `String.prototype.length`.
4. **`Option` membedakan "kolom tidak ada" dari `null`** hanya di
   `key_access_to_columns`, karena di sana JS memakai `access || KEY_ACCESS_UNRESTRICTED`
   dan keduanya bernilai sama.

**Temuan terukur — casing.**

`normalizeAllowList` men-dedup dengan `String.prototype.toLowerCase()`. Rust
`str::to_lowercase` dibandingkan dengan JS untuk **setiap** scalar value Unicode
dan untuk 3.000 string sigma-berat. Hasilnya:

- **Final_Sigma cocok.** Awalnya saya menulis ulang aturan conditional ini;
  pengukuran menunjukkan `str::to_lowercase` sudah menerapkannya persis
  (`"ΑΣ"` → `ας`, `"ΣΣ"` → `σς`, `"ΑΣΑ"` → `ασα`, `"ΟΣ,"` → `ος,`). Kode
  buatan tangan dihapus.
- **20 code point berbeda.** Rust (Unicode 16) memetakan `U+A7DD → U+0277`,
  `U+A7E2 → U+027C`, `U+AB6C → U+AB4B`, `U+AB6D → U+AB4C`, dan
  `U+1DF40/48/4A/4D/51/68/6A/6C/6E/72/74/76/78/7A/7C/7E → +1`; runtime
  Node 24.21.0 (ICU 78.3, Unicode 17 tables tanpa pemetaan ini) membiarkannya.
  Port memaku jawaban JS. Daftarnya diekspor sebagai `casing_deviation()` dan
  crosscheck membandingkannya secara eksplisit.
- **Trim.** `String.prototype.trim` membuang `U+FEFF` dan mempertahankan
  `U+0085`; `str::trim` sebaliknya. `js_trim` memakai set WhiteSpace +
  LineTerminator JS, diuji dua arah.

**Temuan terukur — JSON.**

`JSON.stringify` dan `serde_json::to_string` dibandingkan untuk U+0000..U+00FF
plus `U+2028/9`, `U+FEFF`, astral, dan `U+10FFFF`: **identik byte-per-byte**,
termasuk `\b`/`\f`, `U+007F..U+009F` mentah, dan `U+2028` yang tidak di-escape.
Escaper buatan tangan yang saya tulis lebih dulu dihapus; `serialize_string_array`
memanggil `serde_json`.

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | `U+1DF80` dst. | Di luar rentang yang punya pemetaan di salah satu runtime; tidak ada perbedaan |
| 2 | `JSON.parse` menerima `"1"`, `"true"`, `"null"` sebagai allow list — Rust juga, lalu `normalize_allow_list` membuang non-array | keduanya menghasilkan `[]`; diuji |

**Catatan harness.** `keyAccess.js` mengimpor lewat alias `@/`. Node tidak
mengenalnya, jadi crosscheck memasang resolve hook inline (`register` dengan
data URL) yang memetakan `@/…` ke `src/…`. Itu satu-satunya cara membandingkan
modul asli tanpa menyalinnya; tidak ada jalur lain di repo yang mengimpor
`@/…` dari Node langsung.

**Tidak diuji.** Tidak ada cabang yang tidak terjangkau. Crosscheck membandingkan
117 kasus, termasuk seluruh blok "helpers: storage + validation" dari
`tests/unit/key-access.test.js`.

---

## ADR-018 — `bulk-add-core`: satu ekspor, dua helper pinjaman

**Konteks.** `src/shared/utils/bulkAdd.js` mengekspor satu fungsi,
`planBulkAdd(lines, existingNames, opts)`, dengan nol impor. Satu-satunya
pemanggil adalah `AddApiKeyModal.js` (`bulkText.split("\n")`,
`existingNames`, `{ isCloudflareAi }`). Fungsi privat `parseLine` tetap privat.

**Keputusan.**

1. **Dua helper dipinjam dari `key-access-core`**, bukan disalin:
   `js_to_lower_case` dan `js_trim`. Keduanya sudah diukur menyeluruh terhadap
   JS di ADR-017 (Final_Sigma, 20 code point Unicode 16, set trim JS). Menyalin
   berarti dua salinan aturan yang sama dan dua kesempatan untuk menyimpang.
   Ini satu-satunya dependency internal crate ini; tidak ada yang baru.
2. **`BulkAddOptions` adalah `Copy` default-false**, dan `plan_bulk_add`
   menerima `Option<BulkAddOptions>`. `planBulkAdd(lines, names)` tanpa `opts`
   sama dengan `opts = {}`; `opts` eksplisit `null` **melempar** di JS, tidak
   bisa direpresentasikan, dan tidak pernah dikirim pemanggil.
3. **`PlannedKey` + `to_json()`**, bukan `Value` mentah. Urutan kunci
   `name, apiKey, skipped`, lalu `providerSpecificData` hanya bila ada —
   sama dengan urutan sisip sumber; `serde_json` `preserve_order` menjaganya.
4. **Gap-fill `used` menyimpan nama yang sudah di-lowercase**, seperti
   `Set` di sumber. `existingNames` non-array → `[]`; entri non-string → `""`
   (yang tidak pernah cocok dengan `"<base> <n>"`).

**Perilaku yang dipertahankan dan nilainya.**

| Input | Hasil | Kenapa penting |
|---|---|---|
| `"llm|x"` | nama `"LLM 1"`, apiKey `"llm|x"` | `^LLM\|/i` cocok, dan nama part-nya literal `"LLM"` — bukan ejaan pemanggil |
| `"LLMX|a"` | nama `"LLMX 1"`, apiKey `"a"` | regex butuh `\|` tepat setelah `LLM` |
| `"a|"` | **dibuang** | apiKey kosong bukan error |
| `"a||c"` (cloudflare) | **dibuang** | apiKey kosong setelah rejoin |
| `"a|b|"` (cloudflare) | nama `"a 1"`, accountId `""` | part terakhir kosong tetap jadi accountId |
| `1`, `null`, `true` di `lines` | dibuang | sumber mengubah non-string jadi `""` |
| `"sk"` (string sebagai `lines`) | dua entri | string JS diiterasi per karakter; `plan_bulk_add` menerima slice, jadi bentuk ini hanya mungkin dari pemanggil yang salah |

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | `opts` eksplisit `null` | JS melempar `TypeError`; API Rust memakai `Option` dan memperlakukannya sebagai default. Tidak terjangkau — pemanggil selalu mengirim objek literal. |
| 2 | `lines` berupa string (bukan array) | JS mengiterasi per karakter; `plan_bulk_add` bertipe `&[Value]`. Pemanggil mengirim `bulkText.split("\n")`, selalu array. |

**Tidak diuji.** Kedua deviasi; keduanya di luar tipe pemanggil. Crosscheck
membandingkan 67 kasus, termasuk seluruh 18 kasus `tests/unit/bulk-add-names.test.js`
dan 13 kasus batas (pip kosong, `LLMX`, mode cloudflare tanpa cukup part,
`existingNames` non-string, urutan sisip).

---

## ADR-019 — `proxy-pool-selection-core`: dua aturan kesetaraan dan identitas

**Konteks.** `src/shared/utils/proxyPoolSelection.js` mengekspor tiga fungsi
murni dengan nol impor. Satu-satunya pemanggil adalah
`src/app/(dashboard)/dashboard/proxy-pools/page.js`. Semua diport.

**Keputusan.**

1. **Identitas referensi tidak dipertahankan.** `filterProxyPools` mengembalikan
   array **asli** untuk status `"all"` dan status tak dikenal. Tidak ada
   pemanggil yang membandingkan referensi — `page.js` hanya membaca `.length`,
   `.map`, `.filter`, dan `visiblePoolsRef` — jadi Rust mengembalikan `Vec`
   dengan isi yang sama. Crosscheck mencatat fakta identitas JS secara eksplisit
   agar deviasi ini tetap terlihat, bukan tersembunyi.
2. **Dua aturan kesetaraan, dipisah.** `Set#has` (SameValueZero) dipakai saat
   menyaring seleksi terhadap id pool; `Array#indexOf` (strict) dipakai saat
   mencari indeks klik dan anchor. Perbedaannya terlihat: `NaN` cocok lewat
   `Set` tetapi **tidak** lewat `indexOf` (klik pada id `NaN` mengembalikan
   seleksi yang sudah direkonsiliasi, bukan range); `1` cocok dengan `1.0` tetapi
   tidak dengan `"1"`. Keduanya diimplementasikan terpisah dan diuji.
3. **`isActive === true` ketat.** `1` dan `"true"` **bukan** aktif; setiap nilai
   lain — `false`, `null`, field tidak ada, `"false"` — masuk filter `"disabled"`.
4. **Hasil diurutkan menurut urutan pool, bukan urutan seleksi.** Sumber
   mengembalikan `ids.filter(...)`, jadi id duplikat di `pools` muncul duplikat
   juga; ini direproduksi dan diuji.
5. **Opsi sebagai argumen eksplisit.** `update_proxy_pool_selection` menerima
   `id`/`anchor_id` sebagai `Option<&Value>` karena destructuring JS
   membiarkannya `undefined` saat tidak ada — dan `undefined` tidak cocok dengan
   id mana pun di bawah strict equality. `update_from_options` adalah pembungkus
   yang membaca `{ id, anchorId, checked, shiftKey }` dari satu objek.

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | Identitas array untuk status `"all"`/tak dikenal | Tidak ada pemanggil yang mengamatinya; memaksa identitas akan membuat API Rust menyimpan slot, bukan menyederhanakan apa pun |
| 2 | Entri `null` di `pools` (atau `selectedIds` bukan array) — JS melempar `TypeError`, Rust memakai `Null` | Tidak terjangkau: `page.js` memberi array objek dari `/api/proxy-pools` dan array state React |
| 3 | `opts` tidak ada — JS melempar saat destructuring, Rust memperlakukannya sebagai opsi kosong | Pemanggil selalu mengirim objek literal |

**Tidak diuji.** Ketiga deviasi, karena di luar tipe pemanggil. Crosscheck
membandingkan 72 kasus, termasuk seluruh 7 blok `tests/unit/proxy-pool-selection.test.js`
dan 20 kasus batas (id duplikat, id hilang, `isActive` non-boolean, `checked`
falsy, anchor tidak terlihat, klik pada baris yang sudah dihapus).

---

## ADR-020 — `name-patterns-core`: regex tanpa mesin regex

**Konteks.** `open-sse/providers/models/namePatterns.js` mengekspor
`NAME_PATTERNS` (8 pasangan regex+formatter, berurutan) dan `deriveModelName(id)`.
Nol impor. Pemanggil tunggal: `open-sse/providers/models/schema.js:normalizeModel`,
yang dipakai `open-sse/providers/index.js:39`
(`entry.models.map(normalizeModel)`) saat membangun `PROVIDER_MODELS` dari
registry. Jadi jalur pemanggilnya nyata: setiap entri model registry yang tidak
menulis `name` sendiri mendapat namanya dari sini.

**Keputusan 1 — parser manual, bukan crate `regex`.**

Kedelapan pola hanya memakai: anchor `^…$`, prefix literal ASCII, `\d+`,
`(?:\.\d+)?`, satu atau dua alternatif literal ber-case-fold, dan `(.+)`.
Semuanya dapat ditulis sebagai pemindai tangan yang lebih kecil dari dependency
baru. Workspace belum memakai `regex` di crate mana pun (`Cargo.lock` tidak
memuatnya), jadi menambahkannya demi delapan pola tetap adalah biaya tanpa
bukti kebutuhan.

**Keputusan 2 — semantik regex JS yang direproduksi (dan diukur).**

| Fitur JS | Perilaku yang diport | Bukti |
|---|---|---|
| `$` tanpa flag `m` | hanya cocok di akhir string — **tidak** sebelum `\n` di ujung | `/^gpt-(.+)$/.test("gpt-5\n")` → `false`; `deriveModelName("gpt-5\n")` → `"gpt-5\n"` |
| `.` | tidak melintasi `\n`, `\r`, `U+2028`, `U+2029` | keempat terminator diuji di `gpt-a<T>b` |
| `/i` | lipat huruf efektif **ASCII saja**: Canonicalize ECMAScript menolak melipat karakter ≥ U+0080 yang bentuk uppercasenya ASCII | `/s/i` tidak cocok `ſ` (`U+017F`); `/k/i` tidak cocok `K` Kelvin (`U+212A`); `deriveModelName("Kimi-k2.5")` cocok, `"Kimi-k2.5"` tidak |
| `\d` | ASCII `[0-9]` | `deriveModelName("gpt-٤x")` menganggap `٤` bukan digit |
| `\s` di `titleCase` | WhiteSpace + LineTerminator JS: **termasuk `U+FEFF`**, **tidak** `U+0085` | `gpt-a\u{feff}b` → `"GPT A B"`, `gpt-a\u{85}b` → `"GPT A\u{85}b"` |
| `w.charAt(0)` | satu **code unit UTF-16**; karakter astral menjadi surrogate tunggal yang `toUpperCase()`-nya no-op | `deriveModelName("gpt-𐐨x")` → `"GPT 𐐨x"` (bukan `𐐀`) |

`char::is_whitespace` Rust **tidak** dipakai: setnya kebalikan pada dua code
point di atas. `is_js_whitespace` di crate memakai set JS.

**Keputusan 3 — input non-string dikembalikan apa adanya.**

Sumber: `if (typeof id !== "string") return id`. Termasuk `undefined`, `null`,
number, boolean, array, object.

API Rust: `derive_model_name(&Value) -> Value`, mengembalikan `id.clone()` untuk
apa pun selain `Value::String`. Pemetaannya:

| JS | `serde_json::Value` |
|---|---|
| `undefined` | `Value::Null` (tidak terpisahkan di boundary ini) |
| `null` | `Value::Null` |
| number/boolean/array/object | nilai yang sama |

`undefined` dan `null` keduanya dikembalikan apa adanya oleh sumber, jadi
menggabungkannya tidak menghilangkan perilaku yang dapat diamati. Ini selaras
dengan ADR-013.

**Keputusan 4 — `titleCase` diekspos sebagai fungsi, `NAME_PATTERNS` sebagai data.**

`titleCase` privat di sumber. Di Rust ia publik karena crosscheck perlu
membandingkannya langsung pada kata yang tidak dapat dicapai lewat prefix
keluarga (string kosong, atau kata yang memuat line terminator — `(.+)` tidak
melintasinya). `NAME_PATTERNS` mempertahankan isi yang dapat diamati dari
konstanta sumber: urutan, teks `source`, dan `flags`. Formatter JS adalah
perilaku, bukan data, jadi ia hidup di `derive_model_name`, bukan di tabel.

**Deviasi.**

| # | Deviasi | Alasan | Terjangkau? |
|---|---|---|---|
| 1 | `undefined` ↦ `null` | `serde_json` tidak punya `undefined` | Sumber mengembalikan keduanya apa adanya, jadi hasilnya identik. Diperiksa: tidak ada pemanggil yang membedakan keduanya — `normalizeModel` hanya memakai hasilnya sebagai `name`. |
| 2 | `titleCase` publik | Crosscheck butuh membandingkannya pada kasus yang tak terjangkau prefix keluarga | Tidak ada perubahan perilaku; ini penambahan API yang dibutuhkan bukti |
| 3 | `NAME_PATTERNS` tanpa fungsi formatter | Fungsi bukan data; tabel Rust mempertahankan urutan/source/flags | Tidak ada pemanggil yang membaca tabel langsung — hanya `deriveModelName` yang mengiterasinya |

**Temuan saat implementasi.** Versi pertama `strip_prefix_ci` mengiris byte
`prefix.len()` dan panik pada input dengan karakter multibyte setelah prefix
(`"gpt-5\u{2028}"`). Diperbaiki dengan berjalan per karakter; unit test
`line_terminators_break_the_generic_families` menangkapnya.

**Tidak diuji.** Tidak ada cabang yang tidak terjangkau. Crosscheck
membandingkan 152 kasus: 70 id lewat tabel delapan pola (termasuk semua contoh
audit, overlap prioritas, variasi kapitalisasi/pemisah, terminator baris,
whitespace `U+FEFF`/`U+0085`/`U+00A0`/`U+3000`, astral, dan digit non-ASCII),
6 input non-string, dan 20 kata `titleCase`.

---

## ADR-021 — `model-schema-core`: subset murni, `normalizeModel` sengaja ditinggal

**Konteks.** `open-sse/providers/models/schema.js` punya **9 ekspor** (dihitung
ulang dari sumber; laporan audit sebelumnya menulis "7" tetapi mendaftar 8 —
angka 8 yang benar untuk subset). Delapan diport; `normalizeModel` dikecualikan.

Pemanggil langsung: `open-sse/config/providerModels.js` memakai
`normalizeModelId`, `modelParams`, `modelQuotaFamily`, `modelStrip`,
`modelTargetFormat`, `modelSupportedFormats`; `open-sse/providers/index.js`
memakai `normalizeModel`. `modelKind` dan `MODEL_DEFAULTS` tidak punya pemanggil
eksternal — `getModelType` di `providerModels.js` menulis ulang aturan `kind ||
type` sendiri, dan itu tetap di JS.

**Keputusan 1 — `normalizeModel` tidak diport.**

Ia bukan transformasi nilai. Bila entri sudah punya `name !== undefined`, ia
mengembalikan **objek yang sama** (`=== raw`), dan `PROVIDER_MODELS` menyimpan
referensi itu lalu membagikannya lewat `getModelMeta`/`findModel`. Ia juga
memindahkan `name` ke akhir urutan kunci. Keduanya kontrak, bukan detail
implementasi, jadi port-nya menuntut keputusan representasi yang tidak diambil
di sini. Konsekuensinya: crate ini tidak punya konsumen sampai `PROVIDER_MODELS`
ada di Rust.

**Keputusan 2 — delapan ekspor yang diport.**

| Ekspor | Aturan | Perilaku yang diukur |
|---|---|---|
| `normalizeModelId` | `/(\d)-(\d)/g` → `$1.$2` | `\d` ASCII: `"a٣-٤b"` tidak berubah. Non-overlapping: `"1-2-3"`→`"1.2-3"`, `"12-34-56"`→`"12.34.56"`. Non-string dikembalikan apa adanya. |
| `MODEL_DEFAULTS` | literal | `{kind:"llm", quotaFamily:"normal", strip:[], targetFormat:null}`, urutan itu. **Tidak di-`freeze`** di sumber; Rust mengembalikan nilai baru setiap panggilan. |
| `modelKind` | `kind \|\| type \|\| "llm"` | `""`/`0`/`false`/`null` jatuh ke `type`; model `null`/string → `"llm"` |
| `modelParams` | `Array.isArray(params) ? params : []` | `"a"`, `{}`, `false` → `[]`; array apa pun (termasuk `[]`) diteruskan |
| `modelQuotaFamily` | `quotaFamily \|\| "normal"` | `""`, `0`, `[]` → `"normal"` |
| `modelStrip` | `strip \|\| []` | memakai literal `[]` **miliknya sendiri**, bukan `MODEL_DEFAULTS.strip` — diverifikasi dengan `===` (`false`) |
| `modelTargetFormat` | `targetFormat \|\| null` | `""`, `false`, `0` → `null` |
| `modelSupportedFormats` | `supportedFormats \|\| null` | **`[]` tetap `[]`**; hanya nilai falsy menjadi `null` |

**Deviasi: identitas referensi.**

JS mengembalikan array milik pemanggil (`modelParams`, `modelStrip`,
`modelSupportedFormats`) atau nilai bersama (`MODEL_DEFAULTS`). Rust
mengembalikan nilai baru setiap panggilan.

Bukti keterjangkauan dari pemanggil yang diaudit — semuanya hanya **membaca**:

| Pemanggil | Pemakaian | Mutasi? |
|---|---|---|
| `providerModels.js:187` → `chatCore.js:114` `stripList` | `.length`, `.includes(...)` di `translator/index.js:38-44` | tidak |
| `providerModels.js:98` → `chatCore.js` | diteruskan sebagai `params` | tidak |
| `providerModels.js` `getModelSupportedFormats` → `chatCore.js:104` | `!x \|\| x.includes(sourceFormat)` | tidak |
| `providerModels.js:64` → `chatCore.js:112` | string/null, dibandingkan dengan `\|\|` | tidak |

Jadi deviasi ini **tidak mengubah perilaku pemanggil yang ada**, tetapi itu klaim
tentang pemanggil hari ini, bukan kontrak universal — dicatat sebagai batas,
bukan sebagai jaminan.

**Temuan saat implementasi.** Versi pertama `normalize_model_id` memajukan
indeks dua karakter setelah penggantian, sehingga `"1-2-3"` menjadi `"1.2.3"`
(digit kedua hilang dari keluaran lalu muncul kembali). Perbaikan: konsumsi tiga
karakter dan pancarkan tiga (`$1`, `.`, `$2`). Unit test
`normalize_model_id_is_ascii_and_non_overlapping` menangkapnya sebelum crosscheck.

**Tidak diuji.** `normalizeModel` (di luar cakupan). Crosscheck membandingkan
274 kasus: 23 id `normalizeModelId`, 5 input non-string untuk fungsi itu, 38
model × 6 getter, dan 6 asersi eksplisit untuk `[]` vs `null`, default `strip`,
serta identitas referensi yang sengaja direkam sebagai deviasi.

---

## ADR-022 — `model-helpers-core`: empat item, satu transform dasar

**Konteks.** `open-sse/providers/models/helpers.js` mengekspor enam item.
Empat diport; dua sengaja ditinggal.

| Ekspor | Verdict |
|---|---|
| `CODEX_REVIEW_SUFFIX` | diport |
| `isMuseSparkModel` | diport |
| `isDeepSeekModel` | diport |
| `isOpencodeFreeTierModel` | diport |
| `withCodexReviewModels` | **tidak** — menggandakan entri dan **melempar** `TypeError` pada model tanpa `id` string; status throw sebagai kontrak belum diputuskan |
| `opencodeFamilyFormats` | **tidak** — mengembalikan entri tabel bersama yang `match`-nya objek `RegExp` hidup; nilai kembaliannya punya identitas dan membawa regex |

**Keputusan 1 — satu transform, tiga predikat.**

Ketiga predikat menjalankan urutan yang sama:

```js
const clean = modelId.replace(/\([^()]+\)\s*$/, "").trim();
const base  = clean.includes("/") ? clean.split("/").pop() : clean;
```

Urutan ini yang menentukan dua perilaku yang sulit ditebak:

1. **`(suffix)` dibuang sebelum split slash**, lalu `trim()` sesudahnya.
2. `\([^()]+\)\s*$` butuh **tepat satu** isi non-paren: `"a()"` tetap, `"a((b))"` tetap, `"a( )"` terpotong.

`base_model_of` mereproduksi keduanya, termasuk `\s*$` (whitespace ekor ikut match) dan `[^()]+` yang tidak boleh berisi kurung.

**Keputusan 2 — `"mimo-free\n"` adalah `true`.**

Laporan audit sempat menyatakan sebaliknya. Diukur terhadap sumber:
`baseModelId("mimo-free\n")` → `"mimo-free"` karena `trim()` berjalan setelah replace, jadi `/-free$/i` cocok. Hasil eksekusi JS dijadikan acuan:
`true` untuk `\n`, `\r`, `\r\n`, `\t`, spasi, `U+00A0`, `U+2028/9`, `U+3000`, `U+FEFF`;
`false` untuk `U+0085` dan `U+200B` (bukan whitespace JS, dan `$` menolak karakter sisa).

**Keputusan 3 — whitespace dan case folding.**

`\s` di kelas `[-_:.\s]` (`isMuseSparkModel`) memakai set JS: `U+FEFF` cocok,
`U+0085` tidak. `char::is_whitespace` Rust kebalikannya pada dua code point itu,
jadi tidak dipakai. `/i` tidak dapat melipat karakter non-ASCII ke huruf ASCII
pola (Canonicalize ECMAScript), sehingga semua pencocokan memakai
`eq_ignore_ascii_case`. Diverifikasi: `U+FF4D` (Ｍ fullwidth) tidak cocok `muse`.

**Keputusan 4 — tipe input.**

Ketiga predikat memeriksa `typeof modelId !== "string"` → `false`. Rust menerima
`&Value` dan mengembalikan `false` untuk apa pun selain `Value::String`, termasuk
`null`, angka, boolean, array, objek.

**Deviasi.** Tidak ada yang teramati. Ketiga predikat mengembalikan `bool`, tidak
ada nilai yang dibagikan, dan tidak ada identitas yang dapat diamati pemanggil.
`CODEX_REVIEW_SUFFIX` adalah `&str`.

**Temuan saat implementasi.** Assertion unit test saya sendiri salah tulis:
`"deepseek-pro"` memang cocok `^deepseek-` (hyphen adalah satu-satunya syarat);
diperbaiki. Crosscheck juga menangkap satu asersi harness yang salah (mencari
baris yang tidak di-emit), bukan bug port.

**Tidak diuji.** `withCodexReviewModels` dan `opencodeFamilyFormats`, di luar
cakupan. Crosscheck membandingkan 309 kasus: 78 id × tiga predikat, 6 input
non-string × tiga predikat, 4 nilai falsy, klaim `mimo-free\n`/`U+0085`, batas
case folding, dan penjaga cakupan (dua ekspor yang tidak diport tidak muncul).

---

## ADR-023 — `tool-deduper-core`: hasil, bukan mutasi

**Konteks.** `open-sse/utils/toolDeduper.js` mengekspor satu fungsi,
`dedupeTools(tools, opts)`. Pemanggil produksi tunggal:
`open-sse/handlers/chatCore.js:234`. Dua impor, keduanya sudah punya padanan
Rust yang dipakai ulang — `schema-translator` (`CLAUDE_BLOCK_TOOL_RESULT`,
`_TOOL_REFERENCE`, `_TEXT`) dan `model-helpers-core` (`is_deepseek_model`).
Tidak ada implementasi atau konstanta yang diduplikasi.

**Keputusan 1 — tidak memutasi `messages`; hasil dikembalikan.**

Sumber menulis `block.content = kept` pada objek pemanggil. API Rust
mengembalikan [`DedupeResult`] berisi `tools`, `stripped`, `messages`, dan
`unchanged`. Pemanggil wajib memakai `messages` hasilnya; itulah kontrak yang
diuji crosscheck (`input untouched` untuk setiap kasus).

`messages` bertipe `Option<Value>`: `None` ketika sumber tidak punya array
`messages` untuk dibersihkan, sehingga tidak ada nilai palsu yang dikarang.

**Keputusan 2 — dua regex prefix diganti `starts_with`.**

`/^mcp__browsermcp__/` (trigger) dan `/^mcp__Claude_in_Chrome__/` (strip)
adalah prefix literal tanpa metakarakter, tanpa flag. `starts_with` pada string
yang dikoersi setara `RegExp.test`. Crosscheck membuktikannya dengan empat nama
(termasuk huruf besar yang tidak cocok) di kedua sisi, dan `DEDUP_RULES`
menyimpan keduanya sebagai `*_prefixes` terpisah dari entri `*_exact`.

**Keputusan 3 — `getToolName` mengembalikan nilai, bukan string.**

`t?.name || t?.function?.name || ""` menghasilkan **nilai** apa adanya. Karena
itu:
* `name: 7` didedup terhadap `7` tetapi **tidak** terhadap `"7"`;
* `name: 7` tidak pernah sama dengan pola string `WebSearch`;
* nama falsy (`""`, `0`, `null`, hilang) membuat dedup melewati tool itu, jadi
  dua tool tanpa nama keduanya dipertahankan.

`matches` memakai `starts_with` atas hasil koersi hanya di cabang prefix;
cabang string memakai `===` ketat, sama seperti sumber.

**Keputusan 4 — `tools` bertipe `Value`, bukan `Vec`.**

`dedupeTools(null)` mengembalikan `{ tools: null, stripped: [] }`. `Vec<Value>`
tidak bisa menyatakan itu, jadi hasilnya `Value`: array yang diberikan ketika
masukan bukan array atau tidak ada yang dibuang.

**Deviasi.**

| # | Deviasi | Bukti keterjangkauan |
|---|---|---|
| 1 | Identitas array tidak dipertahankan: sumber mengembalikan array masukan apa adanya saat tidak ada yang dibuang | `chatCore.js:235` hanya membaca `stripped.length`; `dedupeTools` lain di test (`tool-deduper.test.js:73,80`) memakai `toBe(tools)`, tetapi itu test, bukan pemanggil produksi. Crosscheck mencatat fakta identitas JS dan membandingkan isinya |
| 2 | `messages` dikembalikan alih-alih dimutasi | Pemanggil produksi meneruskan `translatedBody.messages` lalu memakai `translatedBody` yang sama; integrasi Rust wajib menetapkan hasilnya. Belum ada konsumen Rust, jadi tidak ada pemanggil yang berubah |

**Temuan saat implementasi.** Versi pertama tabel aturan mencampur trigger
string dan prefix; browsermcp **trigger**-nya ternyata juga regex. Tabel
diperbaiki menjadi `trigger_exact`/`trigger_prefixes` terpisah. Crosscheck
menangkap satu asersi harness yang salah (membandingkan objek hasil alih-alih
`.tools`) — bug harness, bukan port.

**Tidak diuji.** Tidak ada cabang yang tidak terjangkau. Crosscheck
membandingkan 160 kasus: 11 kasus Vitest, aturan Exa/Tavily/browsermcp (termasuk
kesalahan huruf besar pada trigger dan strip), bentuk nama (kosong, hilang,
angka via `function.name`, angka vs string), urutan `stripped` (drop lalu strip,
duplikat), lima skenario `messages` (referensi dibuang, catatan pengganti,
dedup-saja tidak menyentuh, referensi tanpa nama, blok bukan `tool_result`), dan
empat bentuk masukan (`[]`, `null`, objek, string).

---

## ADR-024 — `finish-reason-core`: `Option<Value>` dan truthiness

**Konteks.** `open-sse/translator/concerns/finishReason.js` (68 LOC) mengekspor
dua pemetaan: `toOpenAIFinish(reason, format)` dan
`fromOpenAIFinish(reason, format)`. Satu impor — konstanta dari
`schema/finishReasons.js`, yang **sudah** diport ke `schema-translator` dan
dipakai ulang; crate ini tidak mendefinisikan satu konstanta pun sendiri.
Empat belas pemanggil di jalur respons translator; 9 kasus Vitest.

**Keputusan 1 — `Option<Value>` untuk reason, `Option<Value>` untuk hasil.**

`None` adalah JavaScript `undefined`; `Some(Value::Null)` adalah `null`.
Parameter `reason` bertipe `Option<&Value>` karena sumber menerima `undefined`
dan membedakannya:

| Panggilan | JS |
|---|---|
| `toOpenAIFinish(undefined, "openai")` | `"stop"` (`undefined \|\| "stop"`) |
| `fromOpenAIFinish(undefined, "openai")` | **`undefined`** (cabang default mengembalikan `reason`) |
| `fromOpenAIFinish(null, "openai")` | `null` |
| `fromOpenAIFinish(undefined, "claude")` | `"end_turn"` |

`&Value` tidak dapat menyatakan baris kedua, jadi API memakai `Option`.

**Keputusan 2 — truthiness, bukan `as_str()`.**

`reason || OPENAI_FINISH_STOP` mengembalikan fallback untuk setiap nilai falsy
(`undefined`, `null`, `""`, `0`, `false`) dan **meneruskan nilai truthy apa
adanya**. Terukur: `toOpenAIFinish({a:1}, "openai")` → objek itu, `5` → `5`,
`0` → `"stop"`, `[]` → `[]`. `reason_or_stop` memakai `js_truthy`.

**Keputusan 3 — format tidak di-case-fold.**

`switch (format)` adalah `===`; `"Claude"` dan `"GEMINI"` jatuh ke cabang
default. Diverifikasi dan diuji.

**Keputusan 4 — gemini men-stringify sebelum fold.**

Sumber: `switch (String(reason).toUpperCase())`. Akibatnya `["SAFETY"]` →
`"SAFETY"` → `content_filter`, sedangkan `{a:1}` → `"[object Object]"` →
`stop`; `undefined` → `"undefined"` → `stop`. `js_to_string` mereproduksi
`String()` untuk `None`, `null`, angka, boolean, array (join `,`) dan objek.

**Deviasi.**

| # | Deviasi | Alasan |
|---|---|---|
| 1 | `String.prototype.toUpperCase` diganti `char::to_uppercase` per karakter | Konstanta pola seluruhnya ASCII, dan ECMAScript tidak melipat karakter non-ASCII ke ASCII, sehingga cabang yang dipilih sama. Fold ekspansif (`ß`→`SS`) tetap benar |

**Temuan saat implementasi.** Crosscheck pertama (612 kasus) lulus, tetapi
menyembunyikan celah: emit mengubah `None` menjadi `null` JSON, sehingga
`fromOpenAIFinish(undefined, "openai")` tampak cocok padahal API `&Value` tidak
bisa menerima `undefined` sama sekali. Perbaikan: parameter menjadi
`Option<&Value>`, dan emit memakai sentinel `"__undefined__"` agar `None` dan
`Some(null)` dapat dibedakan melintasi JSON. Tabel `undefinedReason` ditambahkan
untuk sembilan format.

**Tidak diuji.** Tidak ada cabang yang tidak terjangkau. Crosscheck
membandingkan 630 kasus: 9 format × 33 reason × dua arah, 9 format ×
`undefined` × dua arah, sembilan kasus Vitest, dan tiga blok literal enum yang
dibandingkan langsung dengan konstanta JS.

---

## ADR-025 — `usage-core`: `buildUsage` saja, dan `undefined` yang membuang key

**Konteks.** `open-sse/translator/concerns/usage.js` mengekspor `buildUsage`
dan `toOpenAIUsage`. Hanya `buildUsage` yang diport.

**`toOpenAIUsage` sengaja ditinggal.** Dua perilakunya belum punya kontrak
Rust yang disepakati:

1. `NaN`/`Infinity` dari `USAGE_EXTRACTORS` bocor ke keluaran; `JSON.stringify`
   menjadikannya `null`, sementara nilainya di objek tetap non-hingga. `serde_json`
   tidak dapat menyimpan keduanya.
2. `USAGE_EXTRACTORS[kind]` adalah akses properti JS biasa, jadi `kind` yang
   menyentuh prototipe menemukan nilai bukan-fungsi (`"constructor"` → `{}`,
   `"toString"` → `{}`, `"valueOf"` → **throw**).

Keduanya terukur dan tercatat; tidak satu pun diputuskan di sini.

**Keputusan 1 — guard mengoersi, nilai tidak.**

`cachedTokens > 0` adalah perbandingan relasional, yang menjalankan ToNumber —
tetapi yang disimpan adalah **nilai aslinya**. Terukur:

| `cachedTokens` | details? | nilai tersimpan |
|---|---|---|
| `"5"` | ya | `"5"` |
| `"0"`, `"abc"`, `""` | tidak | — |
| `true` | ya | `true` |
| `[3]` | ya | `[3]` |
| `[]`, `[0]` | tidak | — |
| `{}` | tidak | — |
| `-1`, `0`, `NaN` | tidak | — |
| `"0x10"` | ya | `"0x10"` |

`js_to_number` mereproduksi ToNumber untuk guard; nilai yang ditulis adalah
klon dari input.

**Keputusan 2 — `undefined` membuang key, `null` mempertahankannya.**

Sumber menulis ketiga token tanpa syarat, jadi properti yang hilang menjadi
`undefined`. `JSON.stringify` **membuang** key bernilai `undefined` tetapi
menulis `null` untuk `null`:

```text
buildUsage({})                                -> {}
buildUsage({promptTokens:null, ...})          -> {"prompt_tokens":null,...}
```

Karena itu `prompt_tokens`/`completion_tokens`/`total_tokens` bertipe
`Option<&Value>`: `None` tidak menulis key, `Some(Value::Null)` menulisnya
sebagai `null`. Ini juga sebabnya `build_usage(None, None, None, ...)`
mengembalikan `{}`, bukan tiga `null`.

**Keputusan 3 — opsi cache adalah `Option<&Value>`.**

Parameter dengan default `0` di sumber menjadi `Option<&Value>`: `None` adalah
`undefined`, yang falsy, sehingga tidak pernah membuka objek details. Nilai
eksplisit `0` juga tidak membuka — hasilnya sama, dan perbedaannya hanya
terlihat bila pemanggil ingin membedakan "tidak dikirim" dari "dikirim 0",
yang tidak pernah terjadi di sumber (`cached_tokens` hanya ditulis bila > 0).

**Urutan kunci keluaran** dipertahankan: `prompt_tokens`, `completion_tokens`,
`total_tokens`, lalu `prompt_tokens_details` (berisi `cached_tokens` sebelum
`cache_creation_tokens`), lalu `completion_tokens_details`. `serde_json`
`preserve_order` menjaganya; crosscheck membandingkan `JSON.stringify`, bukan
hanya isi.

**Deviasi.** Tidak ada yang ditemukan. Nilai non-number diteruskan apa adanya
di kunci output maupun di dalam details.

**Temuan saat implementasi.** Versi pertama menulis `Value::Null` untuk token
yang tidak dikirim, sehingga `buildUsage({})` menghasilkan tiga `null`
alih-alih `{}`. Crosscheck menangkapnya pada kasus `{}`, `{completionTokens,…}`
dan `{promptTokens, totalTokens}`. Diperbaiki dengan melewati key saat `None`.

**Tidak diuji.** `toOpenAIUsage`, `USAGE_EXTRACTORS`, dan nilai non-hingga di
dalam `buildUsage` (tidak ada jalur yang menghasilkannya — guard hanya membaca,
dan nilai `Infinity` yang dikirim eksplisit tetap disimpan sebagai
`Value::Number` yang `serde_json` tolak; pemanggil tidak pernah mengirimnya).
Crosscheck membandingkan 95 kasus: 38 objek argumen termasuk cache nol/negatif/
positif sendiri-sendiri dan bersama, seluruh bentuk non-number untuk guard,
properti hilang, dan `null` eksplisit.

---

## ADR-026 — `toOpenAIUsage`: non-finite dihitung, `null` hanya di batas JSON

**Konteks.** `toOpenAIUsage(raw, kind)` adalah ekspor kedua
`open-sse/translator/concerns/usage.js`. Audit sebelumnya berhenti karena
asumsi "raw produksi berasal dari JSON, jadi tidak mungkin non-finite" **salah**.

**Bukti bahwa asumsi itu salah.**

`serde_json` menolak `1e400` saat parse (`number out of range`), tetapi
JavaScript tidak: `JSON.parse("1e400")` → `Infinity`. Dan bahkan tanpa literal
seperti itu, dua nilai **hingga** bisa meluap:

```js
toOpenAIUsage({ input_tokens: 1e308, output_tokens: 1,
                cache_read_input_tokens: 1e308 }, "claude")
// object: { prompt_tokens: Infinity, completion_tokens: 1, total_tokens: Infinity }
// JSON.stringify: {"prompt_tokens":null,"completion_tokens":1,"total_tokens":null}
```

`Infinity + (-Infinity)` juga menghasilkan `NaN`, yang lebih lewat
`typeof === "number"` dan mengalir ke aritmetika.

**Keputusan 1 — `f64` di dalam, `Value` di tepi.**

`UsageArgs` menyimpan hasil extractor sebagai `f64`, bukan `Value`. Semua
perhitungan (penjumlahan claude, fallback gemini, rantai `||` kiro, guard cache)
berjalan pada `f64`, sehingga `NaN`/`Infinity` mempertahankan efeknya:

| Kasus | Perilaku |
|---|---|
| `Infinity > 0` | benar → objek details dibuka |
| `-Infinity > 0`, `NaN > 0` | salah → details tidak dibuka |
| `NaN \|\| 5` di kiro | jatuh ke `5` |
| `total - prompt - thoughts` dengan `Infinity` | `NaN`, lalu `NaN < 0` salah, jadi tidak di-clamp |

`js_number_value` mengubah ke `Value` hanya saat `build_usage` dipanggil:
non-hingga → `Value::Null`, integral di rentang aman → integer JSON, sisanya
float round-trip terpendek. `doc` di crate mencatat ini eksplisit.

**Keputusan 2 — target kesetaraan adalah `JSON.stringify`.**

Crosscheck membandingkan `JSON.parse(JSON.stringify(jsResult))` dengan `Value`
Rust. Itu **bukan** klaim identitas objek internal: objek JS memegang
`Infinity` sebagai number, objek Rust memegang `null`. Yang dibandingkan
adalah bentuk terserialisasi, dan komentar di harness menyatakannya.

**Keputusan 3 — `kind` di luar lima nilai produksi → `None`.**

`UsageKind::parse` hanya mengenali `claude`, `gemini`, `kiro`, `ollama`,
`commandcode`. Lookup prototipe JavaScript (`constructor` → `{}`, `toString` →
`{}`, `valueOf` → throw) berada di luar cakupan: pemanggil produksi mengirim
lima literal tetap dari `switch` pada format respons, bukan input pengguna.
Deviasi tercatat di sini dan diuji eksplisit (`unknown_kind_is_none_…`).

**Deviasi.**

| # | Deviasi | Bukti keterjangkauan |
|---|---|---|
| 1 | Non-hingga menjadi `null` di objek Rust, tetap number di objek JS | Hanya `Infinity`/`NaN`; bentuk JSON sama. `serde_json` tidak punya representasi lain |
| 2 | `kind` prototipe → `None`, bukan `{}`/throw | Pemanggil produksi hanya lima literal; tidak terjangkau |
| 3 | Nilai `f64` integral di rentang aman ditulis sebagai integer JSON | Cocok dengan `JSON.stringify` (`1`, bukan `1.0`); diverifikasi di crosscheck |

**Temuan saat implementasi.** Percobaan pertama memakai `Value` di seluruh
extractor, yang akan mengubah `Infinity` menjadi `null` **sebelum** guard
membacanya (`null > 0` salah), sehingga objek details tidak akan terbuka
padahal JS membukanya. Crosscheck menangkapnya pada kasus
`input_tokens: 1e308, cache_read_input_tokens: 1e308`: JS membuka
`prompt_tokens_details.cached_tokens`, representasi `Value` tidak. Perbaikan:
`f64` di dalam, konversi di tepi.

**Tidak diuji.** `Infinity`/`NaN` yang datang **sebagai input `Value`** — tidak
bisa dibuat, karena `serde_json` menolaknya saat parse. Semua kasus non-hingga
di crosscheck berasal dari aritmetika atas nilai hingga. Crosscheck
membandingkan 452 kasus: 38 baris `buildUsage`, 42 raw × 7 kind untuk
`toOpenAIUsage`, 25 kasus Vitest, dan asersi batas non-hingga, rantai kiro,
fallback gemini, serta `totalTokens` commandcode.

---

## ADR-027 — `db-core` ikut memuat `schema.js`: slice, bukan map

**Konteks.** Fase 1 mendaftar `src/lib/db/schema.js` sebagai leaf murni, dan
audit memastikan berkas itu tanpa impor, tanpa I/O, dan belum punya penjaga
regresi. Tiga urutan yang terlihat di luar — urutan tabel, urutan kolom, urutan
indeks — semuanya berasal dari urutan sisip JS dan semuanya tercetak ke
`sqlite_master.sql` lewat `CREATE TABLE`.

**Keputusan.**

1. Modul baru `db-core/src/schema.rs` di crate yang sudah ada (keputusan user:
   tidak ada crate baru). Crate ini sekarang memuat tiga unit Fase 1:
   `jsonCol.js`, `nullBytes.js`, `schema.js`.
2. `TABLES` adalah `&[(&str, TableDef)]`, bukan `HashMap`. Urutan tabel dan kolom
   jadi benar secara konstruksi; `HashMap` akan mengacak keduanya. Lookup by name
   (`table("_meta")`) karena `migrate.js:59` memanggilnya dengan kunci literal,
   bukan posisi.
3. `indexes` disimpan `Option<&[&str]>` supaya "kunci absen" (`_meta`, `settings`,
   `usageDaily`) tetap bisa dibedakan dari "array kosong". Pemanggil JS memakai
   `|| []` sehingga perilaku produksi sama, tapi data tidak dinormalkan.
4. `PRAGMA_SQL` disalin **dengan newline pembuka** dari template literal sumber.
   `cargo fmt` tidak boleh menggeser isi string; karena itu literal ditulis
   dengan `\n\` continuation, bukan blok mentah berindentasi.
5. `build_create_table_sql` menambahkan `primaryKey` **setelah** kolom
   (`kv` → `..., PRIMARY KEY (scope, key))`) dan mempertahankan cek truthiness
   (`if (def.primaryKey)`): string kosong tidak ditambahkan. Tidak ada
   normalisasi spasi — `CHECK (id = 1)` tetap ber-spasi.
6. `SCHEMA_VERSION` bertipe `i32 = 2`, integer, seperti sumber.

**Deviasi.** `buildCreateTableSql` di JS **tidak** mengakhiri perintah dengan
`;` (pemanggilnya `db.exec` menerima satu statement). Crosscheck dump nyata
menambahkan `;` sendiri dan melakukannya identik di kedua sisi; teks SQL itu
sendiri sudah dibandingkan lebih dulu tanpa `;`, jadi penambahan di harness tidak
menyembunyikan perbedaan.

**Bukti.** `tests/compat/db-schema-crosscheck.mjs`: `SCHEMA_VERSION`; `PRAGMA_SQL`
sebagai string penuh `===`; seluruh `TABLES` (urutan tabel, urutan + teks kolom,
flag `hasIndexes`/`hasPrimaryKey` terpisah dari nilainya, isi `indexes`); SQL penuh
per tabel; lookup case-sensitive; plus dump `sqlite3 .dump` byte-identik dari DB
yang dibangun Rust dan DB yang dibangun JS (di `mkdtemp`, `DATA_DIR` asli tidak
disentuh). Gate: `cargo fmt --check`, `clippy -D warnings`, `cargo test` (18 test
`db-core`, 8 di antaranya baru), 19 crosscheck hijau, dua generator `--check`
hijau, `app replay` 8/8.

**Skipped.** `migrate.js`, `syncSchemaFromTables`, `runVersionedMigrations`, dan
keempat adapter SQLite. Semuanya butuh adapter/transaksi dan masuk Fase 2.

---

## ADR-028 — `schema-translator::concerns::reasoning`: identitas, dan `String()` di dalam `join`

**Konteks.** `open-sse/translator/concerns/reasoning.js` tiga fungsi murni, 13
pemanggil produksi. `liftReasoningAliases` dipakai `open-sse/utils/stream.js:236`
di hot path, dan pemanggilnya memutuskan dengan `lifted !== choice.delta`.

**Keputusan.**

1. Modul baru `schema-translator/src/concerns/reasoning.rs`, submodul baru
   `concerns/`. Bukan crate baru (keputusan user). Crate ini sebelumnya hanya
   konstanta `&str`; sekarang `serde_json` ditambahkan ke `[dependencies]`.
2. `lift_reasoning_aliases` mengembalikan `Option<Value>`: `None` = **argumen
   dipakai apa adanya** (non-objek, sudah punya `reasoning_content` non-kosong,
   atau tak ada teks). Itulah satu-satunya bentuk yang bisa mengekspresikan
   `lifted !== delta`; `Cow` atau struct hasil selalu-clone akan lolos
   perbandingan JSON tapi mengubah `fieldsInjected` di stream.
3. `extract_text_content` (7 baris dari `formats/gemini.js`) diport ke modul yang
   sama karena `reasoning.js` memakainya untuk cabang Mistral. Modul
   `formats/gemini.js` sendiri **tidak** diport: ia menyeret `capabilities.js`.
4. Konstanta Mistral tetap `MISTRAL_THINKING_PART = "thinking"` — bukan alias
   `CLAUDE_BLOCK_THINKING`, walau nilainya sama.

**Temuan yang mengubah implementasi.** `reasoning_details` memakai
`Array#join`, dan `join` men-stringify **setiap** elemen. Jadi
`{text: 5}` → `"5"`, `{text: {}}` → `"[object Object]"`, `{text: [1,[2,3]]}` →
`"1,2,3"`. Implementasi pertama memakai `Value::to_string()` dan **salah** untuk
angka: serde mempertahankan presisi `u64` (`123456789012345678` tetap persis)
sementara JS melewatkan semua JSON number melalui f64 (`123456789012345680`), dan
serde tidak pernah menulis `e+N`. `js_number_to_string` disalin dari
`db-version-core` (ADR-014); konvensi repo memang salinan lokal per crate
(`pi-models-core`, `provider-custom-models-core`, `usage-core`, `finish-reason-core`
semuanya punya sendiri), dan menautkan crate db ke layar translator lebih buruk.

**Vektor uji yang tertangkap aturan bukti.** Test pertama memasukkan `-0` lewat
`reasoning_details` dan mengharapkan `"0"`. Hasil sebenarnya `""`: `-0` falsy, jadi
`d?.text || d?.content || ""` melewati formatter sepenuhnya. `-0` hanya mencapai
`String()` lewat cabang Mistral, yang tidak punya `||` di depan. Test dibagi jadi
dua jalur sesuai itu.

**Deviasi.** Tidak ada. `reasoningDelta` memakai `Option<bool>`: `None` adalah
`undefined` dan mengambil default `false`, sama seperti parameter default JS.

**Skipped.** `message.js` (kandidat berikutnya), `formats/gemini.js`,
`capabilities.js`. Tidak ada integrasi ke jalur produksi.

**Bukti.** `tests/compat/reasoning-crosscheck.mjs`: 7 baris `reasoningDelta`
(dibandingkan sebagai teks JSON, jadi urutan kunci ikut diuji), 25 baris
`extractReasoningText`, 10 baris `liftReasoningAliases` dengan `changed` =
perbandingan referensi JS, 7 asersi identitas eksplisit, 6 baris
`extractTextContent`. Gate: fmt, clippy, `cargo test` (18 test
`schema-translator`), 21 crosscheck, dua generator `--check`, `app replay` 8/8,
plus `tests/translator/thinking-unified.test.js` + `tests/unit/opencode-free-mimo-reasoning.test.js`
(82 test Vitest) di sisi JS.

---

## ADR-029 — `concerns::message`: regex tanpa mesin regex, dan `Option` di dua tempat

**Konteks.** `open-sse/translator/concerns/message.js` dua ekspor murni. Regex-nya
`^x-anthropic-billing-header:[^\n]*(?:\r?\n)?/i` tidak butuh lookaround, jadi
tidak perlu menambah dependensi `regex`.

**Keputusan.**

1. Modul baru `schema-translator/src/concerns/message.rs`, sejajar `reasoning.rs`.
   `js_truthy` dipindah ke `concerns/mod.rs` supaya kedua modul memakai satu salinan.
2. Regex diport sebagai pemindaian byte: prefix ASCII dibandingkan dengan
   `eq_ignore_ascii_case`, lalu `[^\n]*` sampai `\n` pertama, lalu `\n` itu
   (beserta `\r` sebelumnya, yang sudah termakan `[^\n]*`) dibuang. Semua
   karakter yang bisa cocok adalah ASCII, jadi pemindaian byte tidak pernah
   memotong sekuens UTF-8 — input Unicode aman tanpa penanganan khusus.
3. `collapse_text_parts` mengembalikan enum `CollapsedParts`:
   `Text(Option<Value>)` atau `Unchanged`. `None` di dalam `Text` adalah JS
   `undefined` (`parts[0]` tanpa key `text`), yang **bukan** `null` — dua bentuk
   itu punya representasi berbeda di JS dan di crosscheck.
4. `preserve_cache_control: Option<&Value>` dengan truthiness, bukan `bool`:
   sumber memakai `opts.preserveCacheControl && parts[0].cache_control`, jadi
   `"yes"` dan `{}` mengaktifkan, sedangkan `0`, `""`, `null` tidak. Cache_control
   `{}` dan `[]` truthy (tidak collapse), `null`/`false`/`0`/`""` falsy (collapse).

**Divergensi yang disengaja.** Sumber **melempar** `TypeError` bila `parts` adalah
`null`/`undefined` (membaca `.length`) atau elemen pertamanya `null` (membaca
`.type`). Tanda tangan Rust menerima `&Value` dan mengembalikan `Unchanged` untuk
kasus itu. Terukur: setiap pemanggil produksi (`claude-to-openai`, `gemini-to-openai`,
`antigravity-to-openai`) membangun array-nya sendiri dan hanya memanggil ketika
`parts.length > 0`, jadi jalur lempar itu tidak terjangkau. Crosscheck mencatat
lemparan itu sebagai asersi terpisah alih-alih menyamarkannya.

**Vektor uji yang tertangkap aturan bukti.** Percobaan pertama memakai
`present`/`value` dengan `null` sebagai pengganti `undefined`, dan crosscheck
gagal pada `oneTextMissingText`. Itu benar: `parts[0].text` yang tidak ada
menghasilkan `undefined`, bukan `null`. Perbaikan: `Text(Option<Value>)`.

**Bukti.** `tests/compat/message-crosscheck.mjs`: 17 baris `strip` (termasuk
`\r\n`, `\r` tunggal, kapitalisasi, header tidak di awal, dua header, Unicode,
prefix mirip), 4 baris input non-string, 4 asersi regex eksplisit, 24 baris
`collapse` dengan `changed` = perbandingan referensi JS dan `present` terpisah
dari `value`, plus 6 asersi identitas. Gate: fmt, clippy, `cargo test` (26 test
`schema-translator`), 22 crosscheck, dua generator `--check`, `app replay` 8/8.
Tes Vitest pemanggil: 5 berkas, 38 lulus, 1 gagal yang **sudah** tercatat di
`tests/__baseline__/known-fails.txt` (`openai-to-claude.test.js :: omits empty Read
pages tool argument`) dan tidak menyentuh `message.js`.

**Skipped.** Tidak ada integrasi ke jalur produksi, tidak ada crate baru.

---

## ADR-030 — `concerns::thinking`: empat normalisasi berbeda, satu deviasi prototipe

**Konteks.** `open-sse/translator/concerns/thinking.js` (59 LOC) adalah peta data
yang `thinkingUnified.js` (486 LOC, Fase 5) dan `config/kiroConstants.js` tunggu.
Nol impor.

**Keputusan.**

1. Modul baru `schema-translator/src/concerns/thinking.rs`. Crate sama, tanpa
   dependensi baru.
2. **Empat fungsi, empat normalisasi** — tidak disatukan:

   | fungsi | normalisasi |
   |---|---|
   | `effortToBudget` | `String(x).toLowerCase()`, **tanpa** `trim` |
   | `effortToThinkingLevel` | `String(x).toLowerCase().trim()` |
   | `budgetToLevel` | `Number(x)` |
   | `budgetToEffort` | nilai mentah, dibandingkan `<=` (coerce) |

   Akibat terukur: `effortToBudget(" high ")` → `undefined` sedangkan
   `effortToThinkingLevel(" high ")` → `"high"`; `budgetToEffort({})` → `"high"`
   (NaN melewati semua `<=`) sedangkan `budgetToLevel({})` → `null` (`!NaN`).

3. `LEVEL_TO_BUDGET` tetap `&[(&str, i64)]` dan `effort_to_budget` memakai `match`
   langsung (keputusan user): tabel tidak bisa diubah urutannya dan tidak ada
   jalur lookup yang bisa salah.

4. Dua tabel ambang **berbeda** dan tidak digabung: `budgetToLevel` memakai
   midpoint `LEVEL_TO_BUDGET` (768/4096/16384/28672/80384), `budgetToEffort`
   memakai 2048/16384.

5. `Number()`/`String()` ditulis lokal (pola repo: `usage-core`, `pi-models-core`,
   `db-version-core` masing-masing punya salinan), termasuk kasus `0x`/`0b`/`0o`,
   `Infinity`, dan `Array#toString` satu-elemen.

**Deviasi eksplisit: properti prototipe.** `LEVEL_TO_BUDGET[name]` menelusuri
rantai prototipe. Diukur:

| nama | JS | Rust |
|---|---|---|
| `constructor` | fungsi `Object` | `None` |
| `__proto__` | `{}` | `None` |
| `toString`, `valueOf`, `hasOwnProperty` | `undefined` | `None` (**sama**, bukan deviasi) |

Hanya dua yang pertama benar-benar berbeda. Crosscheck mengasersi perbedaan itu
secara eksplisit (`rust === (js ?? null)` harus `false`) dan mengecualikannya dari
loop perbandingan sejajar — tidak disamarkan sebagai kecocokan.

**Vektor uji yang tertangkap aturan bukti.** Crosscheck pertama mendaftarkan
`toString`/`valueOf` sebagai deviasi; gagal karena JS memang mengembalikan
`undefined` untuk keduanya. Batas deviasi jadi dipatok persis dua nama.

**Bukti.** `tests/compat/thinking-crosscheck.mjs`: konstanta, 52 probe × 4 fungsi,
asimOrsi `null`/`undefined`, `" high "` vs `"HIGH"`, batas 80384, perbedaan tabel,
coercion `"8192"`/`[9000]`/`"Infinity"`, dan blok deviasi. Gate: fmt, clippy,
`cargo test` (37 test `schema-translator`), 23 crosscheck, dua generator `--check`,
`app replay` 8/8. Tes sumber: `thinking-budget-max-level` (6) + 6 berkas
`applyThinking` (63), semuanya lulus.

**Skipped.** `thinkingUnified.js`, `formats/gemini.js`, integrasi produksi.

---

## ADR-031 — `thinkingUnified` dipecah: Grup A (ekstraksi) sekarang, `applyThinking` menyusul

**Konteks.** `open-sse/translator/concerns/thinkingUnified.js` (486 LOC) punya lima
ekspor, tapi dua kelas dependensi yang berbeda tajam:

- `stripThinkingSuffix`, `parseSuffix`, `extractThinking`, `captureThinking` — nol
  impor proyek di luar `thinking.js`, yang sudah diport.
- `applyThinking` + sepuluh helper privat — `providers/capabilities.js` (936 LOC),
  `providers/thinkingLevels.js` (136), `providers/index.js` (registry 152 berkas),
  `config/providerModels.js` (188). Semuanya Fase 4 menurut ADR-009.

`applyThinking` pada model tanpa entri capabilities mengembalikan body kosong
(diukur: `applyThinking("openai","gpt-5.6",{})` dengan provider `codex` → `{}`),
jadi crosscheck-nya tanpa capabilities hanya akan membuktikan dua implementasi
sama-sama mengembalikan `{}`. Pembagian ini karena itu mengikuti aturan leaf-first,
bukan LOC.

**Keputusan.**

1. Modul baru `schema-translator/src/concerns/thinking_unified.rs` berisi Grup A
   saja. `applyThinking` tidak muncul sebagai stub — sama seperti ADR-012.
2. `ThinkingConfig { mode, budget, level, display }` dan `ThinkingOverride`
   (`None`/`Auto`/`Level`/`Budget`) bertipe; `to_json()` menghasilkan bentuk dan
   urutan key JS (`mode`, `budget`/`level`, `display`; `display` hanya bila ada).
3. `strip_thinking_suffix` menerima dan mengembalikan `Value`: `stripThinkingSuffix(5)`
   → `5` dan `parseSuffix(null)` → `{cleanModel:null, override:null}`. Memaksakan
   `String` akan mengubah kontrak.
4. `regex` tidak dipakai. `/^(.*)\(([^()]+)\)\s*$/` direplikasi dengan pemindaian
   byte: `)` harus karakter non-spasi terakhir, lalu `(` terakhir sebelum itu,
   isi tidak boleh kosong dan tidak boleh memuat kurung. `trim` hanya hasil.
5. Angka budget diserialisasi sebagai integer JSON bila bulat dan < 2^53, karena
   `serde_json::Number::from_f64(8192.0)` mencetak `8192.0` sementara `JSON.stringify`
   mencetak `8192`.

**Bug yang tertangkap crosscheck.** `Number(undefined)` adalah `NaN`, sedangkan
`Number(null)` adalah `0` — dan itu membedakan hasil. `{thinkingConfig:{}}` di JS
mengembalikan `null`, implementasi pertama mengembalikan `{"mode":"none"}` karena
mengganti key yang absen dengan `Value::Null`. Diperbaiki dengan `number_or_nan`:
key absen → `NaN`, key `null` eksplisit → `0` (yang memang berarti `none` untuk
Gemini, `auto` untuk Claude karena `> 0` false). Ketiga cabang memakainya.

**Deviasi eksplisit (melanjutkan ADR-030).** `parseSuffix` memakai
`LEVEL_TO_BUDGET[raw] !== undefined`, jadi `m(constructor)` dan `m(__proto__)`
membentuk `{mode:"level", level:"constructor"|"__proto__"}` di JS. Rust
mengembalikan `override: null`. `toString`/`valueOf` resolve ke `undefined` di
literal itu, jadi keduanya sudah sepakat. Crosscheck mengasersi dua kasus yang
berbeda sebagai perbedaan eksplisit.

**Bukti.** `tests/compat/thinking-unified-crosscheck.mjs`: 23 probe suffix
(strip + parse), 4 probe deviasi prototipe, 48 probe `extractThinking`, 14 probe
`captureThinking` dibandingkan sebagai teks JSON (urutan key ikut diuji), plus
asersi prioritas, `??`-vs-`||`, ambang Gemini, dan urutan key per mode. Gate: fmt,
clippy, `cargo test` (48 test `schema-translator`), 24 crosscheck, dua generator
`--check`, `app replay` 8/8. Tes sumber: `thinking-unified` (73 lulus),
`thinking-levels-kiro` + `glm53-thinking-cannot-disable` (12 lulus).

**Skipped.** `applyThinking` dan seluruh helper privatnya; `capabilities.js`,
`thinkingLevels.js`, registry. Tidak ada integrasi ke jalur produksi.

---

## ADR-032 — `config-core::patterns`: matcher glob manual, dibuktikan terhadap regex JS

**Konteks.** Tiga helper murni dibutuhkan langkah capability berikutnya:
`matchPattern` (dari `providers/pricing.js`), `isGemini4Model` dan
`capabilitiesFromServiceKind` (dari `providers/capabilities.js`). Tabel capability
(114 pattern, `MODEL_CAPABILITIES`, `PROVIDER_CAPABILITIES`), `refine`,
`getCapabilitiesForModel`, `setCatalogSource`, `looksLikeVisionModel` dan
`getThinkingLevels` **tidak** diport.

**Keputusan.**

1. `config-core/src/patterns.rs`. Tidak ada dependensi baru; `regex` crate
   ditolak karena crosscheck sudah membuktikan matcher manual ekuivalen.
2. `match_pattern` adalah matcher glob backtracking atas `Vec<char>` (`*` =
   nol-atau-lebih karakter). `capabilities_from_service_kind` mengembalikan
   **delta** `Option<&'static [(&'static str, bool)]>`, bukan objek penuh.

**Tiga perilaku regex yang terukur dan mengubah implementasi.**

1. `.` **tidak** cocok dengan line terminator. Ditelusuri batas persisnya:
   LF, CR, LS (U+2028), PS (U+2029) → gagal; sedangkan VT, FF, TAB, NUL, NEL
   → cocok. Implementasi pertama hanya memeriksa `\n` dan gagal pada `\r`.
2. `^`/`$` adalah anchor teks (tanpa `m`), jadi model yang memuat salah satu
   dari empat terminator itu tidak pernah cocok — bahkan dengan pola `*`.
3. **Case folding non-`u` bukan `to_uppercase()`.** ECMAScript
   `Canonicalize` memakai mapping uppercase *sederhana* lalu **mempertahankan
   karakter asli bila mapping-nya keluar dari ASCII**:

   | pola | model | JS | catatan |
   |---|---|---|---|
   | `ſ` | `s` | **false** | `ſ`.toUpperCase()=`S` (ASCII) → karakter asli dipertahankan |
   | `Σ` | `ς` | true | uppercase `Σ` (non-ASCII) |
   | `Å` | `å` | true | |
   | `ß` | `SS` | false | mapping ekspansi tidak dipakai |

   `js_canonicalize` mereproduksi aturan itu. Hipotesisnya divalidasi lebih dulu
   terhadap `RegExp` hidup atas 441 pasangan dari 21 karakter (0 mismatch),
   baru kemudian dijadikan implementasi.

**Deviasi eksplisit (melanjutkan ADR-030).** `SERVICE_KIND_CAPABILITIES[kind]`
menelusuri rantai prototipe: `"toString"`, `"constructor"`, `"valueOf"`,
`"hasOwnProperty"` mengembalikan fungsi native dan `"__proto__"` mengembalikan
`{}`. Rust mengembalikan `None` untuk semuanya. Tidak ada pemanggil yang
mengirim nama selain lima kunci, dan sebuah fungsi bukan delta capability, jadi
cabang itu tak terjangkau; crosscheck mengasersi perbedaannya.

**Bukti.** `tests/compat/patterns-crosscheck.mjs`:
- 52 probe `matchPattern` (pola kosong, `*`, banyak wildcard, metakarakter regex
  literal, empat line terminator dan bukan-terminator, case folding, Unicode,
  id model nyata);
- **2394 pasangan** dari seluruh 114 `PATTERN_CAPABILITIES` nyata × 20 id model,
  dijalankan lewat `examples/patterns.rs` (pola dibaca dari JS, tidak disalin ke
  Rust) — 0 mismatch;
- **441 pasangan** sweep case-folding — 0 mismatch;
- 13 vektor `isGemini4Model` termasuk `gemini-40`/`gemini-4x`/`gemini-4_` dan
  input non-string;
- 12 baris `capabilitiesFromServiceKind` termasuk lima kunci, kunci tak dikenal,
  dan lima nama prototipe sebagai deviasi.

Gate: fmt, clippy, `cargo test` (38 test `config-core`), 25 crosscheck, dua
generator `--check`, `app replay` 8/8.

**Skipped.** Tabel capability, `refine`, resolver, catalog source, registry.
Tidak ada integrasi ke jalur produksi.

---

## ADR-033 — Tabel capability digenerate; resolver sengaja tidak ada

**Konteks.** `capabilities.js` mencampur empat tabel data statis dengan satu
resolver yang bergantung pada state runtime (`refine` membaca
`globalThis.__9rCatalogSource`, lalu `looksLikeVisionModel`). Unit ini hanya
memindahkan **data dan tipe**-nya.

**Keputusan.**

1. `tests/compat/gen-capabilities-tables.mjs` mengimpor modul JS hidup dan
   menulis `config-core/src/capabilities_generated.rs`:
   `DEFAULT_CAPABILITIES`, `MODEL_CAPABILITIES` (84), `PROVIDER_CAPABILITIES`
   (178 nama×model), `PATTERN_CAPABILITIES` (114). Tidak ada nilai yang diketik
   tangan; `--check` membandingkan byte hasil `formatRust` dengan berkas.
2. Provider ditulis **per nama**, bukan per objek unik. Sumbernya punya 23 nama
   atas 18 objek (`codex`/`cx`, `qoder`/`qoder-cn`, `minimax-code`/
   `minimax-code-global`, `devin-cli`/`dv`/`devin`). Duplikasi ~15% lebih besar
   tapi satu nama yang diedit tidak bisa diam-diam membuat aliasnya desync.
   Crosscheck membandingkan tiap grup alias.
3. `CapValue { Bool, Num, Str, Null, Range }` menutup seluruh bentuk nilai
   terukur (1002 bool, 673 num, 309 str, 2 null, 1 range). `thinkingRange`
   disimpan `Option<(i64,i64)>` — hanya ada satu nilai `{min:0,max:24576}` di
   seluruh tabel, dan crosscheck memetakan objek JSON-nya kembali.
4. `Caps` mengetik 15 field default plus tiga extras sebagai `Option`:
   `thinking_off_type`, `forced_tool_choice`, `long_decode`. `to_json`
   memancarkan 15 key pertama dalam urutan `DEFAULT_CAPABILITIES`, lalu extras
   dalam urutan global terukur (`thinkingOffType`, `forcedToolChoice`,
   `longDecode`). `Null` tetap `null`, `Some(false)` tetap `false`, dan `None`
   berarti key absen.
5. `Caps::apply` **panic** pada key yang tidak dikenal. Tabel JS yang tumbuh
   tanpa port mengikuti harus gagal keras, bukan diam-diam membuang field.

**Batas unit (eksplisit).**

- **Tidak ada** `resolve_table_caps`, `getCapabilitiesForModel`, `refine`,
  `looksLikeVisionModel`, catalog slot, atau cabang `commandcode`/`cmc`.
- `Caps::from_fields` hanya melakukan merge yang sama dengan
  `{...DEFAULT, ...entry}` untuk **satu** baris; ia bukan resolver.
- Deviasi tercatat: `getCapabilitiesForModel(non-string model)` melempar
  `TypeError` di JS. Tipe Rust menerima tabel, bukan model, jadi unit ini tidak
  perlu memutuskan; resolver kelak harus mencatatnya.

**Generator menolak data yang tidak bisa diwakili.** `gen-capabilities-tables.mjs`
melempar bila menemukan `provider` pada `PATTERN_CAPABILITIES` (tabel Rust tidak
punya kolom itu) atau nilai yang bukan bool/number/string/null/range.

**Bukti.** `tests/compat/capabilities-tables-crosscheck.mjs`: `DEFAULT` penuh +
urutan key; 84 baris MODEL, 178 baris PROVIDER, 114 baris PATTERN dibandingkan
sebagai teks JSON (jadi urutan key ikut diuji), urutan nama/pattern sama, lima
grup alias identik, `thinkingOffType`+`forcedToolChoice` pada `claude-sonnet-5.5`
dengan urutan dan `false` dipertahankan, `longDecode` terakhir di hydrogen,
`thinkingRange` utuh, dan dua `null` tetap ada sebagai key.

Gate: fmt, clippy, `cargo test` (42 test `config-core`), 26 crosscheck, tiga
generator `--check`, `app replay` 8/8.

---

## ADR-034 — `looksLikeVisionModel`: `regex` crate, tapi case-SENSITIVE

**Konteks.** `open-sse/providers/visionPatterns.js` (42 LOC) adalah sisa terakhir
`refine` yang murni. Tiga pola memakai alternasi, kelas karakter, dan
`[0-9]\.[0-9]+v` — cukup kompleks sehingga matcher manual (pola ADR-032) menjadi
150+ baris yang jauh lebih mudah salah daripada regex sungguhan.

**Dependensi baru.** `regex = "1"` ditambahkan ke `[workspace.dependencies]` dan
hanya `config-core` yang memakainya. Polanya **statis** (bukan dibangun dari
input pengguna), jadi tidak ada risiko ReDoS yang membuat pendekatan manual
diperlukan di `matchPattern`.

**Temuan yang mengubah implementasi: flag `i` tidak portabel.**

```text
^s$ /i  vs "ſ"    JS: false    Rust (?i): true
^ſ$ /i  vs "s"    JS: false    Rust (?i): true
```

ECMAScript `Canonicalize` non-`u` mempertahankan karakter asli bila uppercase-nya
keluar dari ASCII; Rust mengikuti Unicode `simple_case_fold` yang menyamakan
`ſ`/`s`. Memakai `(?i)` akan membuat port berbeda pada input yang memang mungkin
datang dari provider.

**Keputusan.** Reproduksi pipeline sumber persis: `to_lowercase()` dulu, lalu
cocokkan **case-sensitive** terhadap pola yang sudah ditulis huruf kecil. `i`
flag dihapus dari kedua pola. Pendekatan ini benar karena:

- JS `String(x).toLowerCase()` dan Rust `str::to_lowercase()` sepakat untuk semua
  karakter yang lowercase-nya ASCII **kecuali** U+212A (Kelvin sign) — dan keduanya
  sama-sama memetakannya ke `k`. Diukur dengan menyapu seluruh U+0080–U+2FFFF:
  hanya `K` yang cocok kategori itu.
- Setelah input di-lowercase, perbedaan fold `i` tidak lagi bisa muncul, karena
  semua pola ASCII dan karakter seperti `ſ`/`Σ` tidak turun ke ASCII.

**Deviasi eksplisit.** `looksLikeVisionModel` JS menerima nilai apa pun:
`!modelId` membuat `null`/`0`/`""`/`false` → `false`, dan sisanya di-`String()`.
API Rust adalah `Option<&str>`, yang menutup semua pemanggil (`refine` meneruskan
id model) tetapi **tidak merepresentasikan** `{}` atau angka. Crosscheck
mengasersi sisi JS-nya dan menyatakan batas itu, bukan mengklaim kesetaraan.

**Bukti.** `tests/compat/vision-crosscheck.mjs`:
- 46 vektor eksplisit dari audit (`123-vision`, `vision-`, `-vision`, `foo:vision`,
  `foo.vision.bar`, `glm-4.6v`, `gpt-4v`, `vision-embed`, seluruh kata denylist
  dan allowlist, variasi kapitalisasi);
- **850** kasus kosakata yang dibangkitkan (setiap kata × setiap separator ×
  posisi awal/tengah/akhir) — 850 dibangkitkan, yang sudah di-emit dibandingkan,
  0 mismatch;
- **414** id model nyata dari `MODEL_CAPABILITIES` + `PROVIDER_CAPABILITIES` +
  fragmen `PATTERN_CAPABILITIES`, dibandingkan ke JS hidup — 0 mismatch;
- **75** kasus Unicode/case-folding termasuk `ſ`, `Σ`/`ς`, `İ`, `ß`, `K` — 0 mismatch.

Gate: fmt, clippy, `cargo test` (48 test `config-core`), 27 crosscheck, tiga
generator `--check`, `app replay` 8/8.

**Skipped.** `refine`, `CatalogSource`, resolver tabel, `getCapabilitiesForModel`,
catalog state. Tidak ada integrasi ke jalur produksi.

---

## ADR-035 — `refine` murni: `CatalogSource` sebagai parameter, limits disimpan mentah

**Konteks.** `refine` adalah satu-satunya bagian kapabilitas yang menyatukan tabel,
catalog, dan heuristic. Prasyaratnya sudah ada: `Caps`, `Caps::from_fields`,
tabel generated, `looks_like_vision_model`.

**Keputusan.**

1. Trait `CatalogSource` dengan **tepat dua** method — diukur dengan `Proxy` atas
   objek sumber hidup: `refine` memanggil `getModalities` dan `getLimits` dan tidak
   membaca apa pun selain itu. Slot `globalThis`, pembacaan file, cache mtime, dan
   `invalidateCatalog` semuanya di luar trait.
2. `refine(base: Option<&Caps>, provider, model, catalog: Option<&dyn CatalogSource>) -> Caps`.
   Mengembalikan `Caps` baru; `base` tidak dimutasi (JS menyalin di langkah pertama).
3. Nilai catalog bertipe `Value`, bukan `i64`. JS menulis
   `result.contextWindow = limits.contextWindow` **tanpa coercion**, jadi
   `"50000"` dan `123.5` harus selamat. `Caps` tetap menyimpan `i64` untuk nilai
   tabel/default, ditambah `context_window_raw`/`max_output_raw` yang menang di
   `to_json`.
4. Heuristic hanya setelah catalog, dan hanya bila `vision` masih falsy.
5. Modalities hanya diterapkan pada JSON `true` **ketat** — `"true"`, `1`, `null`
   tidak. Dan tidak pernah menulis `false`.

**Bug yang tertangkap crosscheck.** Tabel uji pertama saya mengasumsikan
`true > 0` adalah `false`. Terukur: **`true > 0` adalah `true`** (`1 > 0`), jadi
limits `{contextWindow: true}` benar-benar diterapkan JS. Implementasi diperbaiki
(`Value::Bool(b) => *b`), bukan diakali di test.

**Batas yang tidak diklaim.** Di JS, `refine` hanya pernah menerima baris tabel
(`MODEL_CAPABILITIES[...]`, pattern `caps`, provider override) atau `null` — tidak
pernah objek sembarang. Crosscheck karena itu memakai `getCapabilitiesForModel`
dengan catalog dipatok sebagai oracle (tidak ada ekspor sementara di
`capabilities.js`), dan `base` di sisi Rust diambil dari baris generated yang sama.
Kasus yang memerlukan base yang **tidak** dapat dicapai JS tidak diuji sebagai
parity; ia hanya ada sebagai unit test Rust.

**Belum dicakup.** Resolver (`getCapabilitiesForModel`), lookup tabel, jalur
`commandcode`/`cmc`, `isCommandCodeTextOnly`, I/O catalog, global state. Tidak ada
integrasi produksi.

**Bukti.** `tests/compat/refine-crosscheck.mjs`: 14 kasus (tanpa catalog, heuristic,
modalities ketat, limits string/float/0/negatif/NaN/bool/null/1, catalog+heuristic,
dua kasus baris nyata `sensenova-6.8-flash-lite` dan `claude-sonnet-5.5`), masing-masing
dibandingkan sebagai JSON penuh **dan** urutan key, plus 6 properti yang dinyatakan
ulang. Gate: fmt, clippy, `cargo test` (`config-core` 55 test), 28 crosscheck, tiga
generator `--check`, `app replay` 8/8.

---

## ADR-036 — `is_command_code_text_only`: suffix pada batas segmen, bukan substring

**Konteks.** Satu-satunya logika (bukan data) di cabang `commandcode`/`cmc` dari
`getCapabilitiesForModel`. Prasyarat lookup tabel belum ada, jadi hanya helper ini
yang dipindahkan.

**Keputusan.** `config-core/src/patterns.rs`, berdampingan dengan
`is_gemini_4_model` dan `COMMANDCODE_TEXT_ONLY` sebagai `pub const [&str; 23]`.
Tiga aturan pencocokan pada id yang sudah di-lowercase:

1. sama persis dengan salah satu 23 id;
2. sama dengan segmen terakhirnya (`"glm-5"` untuk `"zai-org/glm-5"`);
3. berakhiran `"/" + <segmen itu>`.

Aturan 3 adalah **suffix pada batas `/`**, bukan substring. Terukur:
`"hy3x"` dan `"xhy3"` bukan text-only; `"x/hy3"` text-only. `"glm-5.3"` **adalah**
text-only karena ia segmen terakhir `"zai-org/glm-5.3"`.

**Dua koreksi dari test saya sendiri**, keduanya dari pengukuran:

- Saya mengasumsikan `"glm-5.3"` bukan text-only. Salah — helper cocok lewat aturan 2.
- Saya mengasumsikan `[]` falsy sehingga short-circuit ke DEFAULT. Salah — `[]`
  truthy, cabang `commandcode` berjalan, `String([])` adalah `""`, dan helper
  menjawab "bukan text-only". `0`/`false`/`null` memang short-circuit.

**Oracle dan batasnya.** Helper privat di `capabilities.js`, jadi oracle adalah
`getCapabilitiesForModel("commandcode", m).vision` dengan catalog mati. Dua kasus
**tidak** menguji helper:

- `claude-haiku-5-5` — satu-satunya entri `PROVIDER_CAPABILITIES.commandcode`,
  mengembalikan `vision: true` dari tabel sebelum fallback berjalan.
- `""`, `0`, `false`, `null` — falsy, jadi resolver kembali ke DEFAULT sebelum
  cabang commandcode.

Keduanya diuji sebagai **batas** (tabel/DEFAULT menang), bukan sebagai parity
helper. `{}` melempar `.includes is not a function`; tidak direpresentasikan
`Option<&str>`.

**Bukti.** `tests/compat/commandcode-crosscheck.mjs`: 37 perbandingan helper
(23 id verbatim + bentuk `vendor/…`, `x/y/…`, segmen akhir, huruf besar) + 8
negatif + 6 kasus batas + 1 batas tabel + 3 asersi input falsy/non-string.
Gate: fmt, clippy, `cargo test` (`config-core` 57 test), 29 crosscheck, tiga
generator `--check`, `app replay` 8/8.

**Skipped.** Cabang `commandcode`/`cmc` utuh, lookup tabel, resolver, `refine`
integration. Tidak ada integrasi produksi.

---

## ADR-037 — `model_row` / `provider_model_row`: lookup persis, prototipe = miss

**Konteks.** Resolver akan butuh dua pembacaan tabel yang persis seperti JS:
`MODEL_CAPABILITIES[model]` (langkah C/D) dan `PROVIDER_CAPABILITIES[provider][model]`
(langkah B). Sebelumnya hanya ada `provider_rows()` yang mengembalikan seluruh
tabel.

**Keputusan.** Dua helper murni di `capabilities.rs`:

```rust
pub fn model_row(model: &str) -> Option<Fields>;
pub fn provider_model_row(provider: &str, model: &str) -> Option<Fields>;
```

Keduanya **hanya** melakukan pembacaan tabel. Tidak men-strip vendor prefix
(itu `baseModel`, urusan pemanggil), tidak menjalankan `refine`, tidak jatuh ke
provider/pattern.

**Semantik yang diukur:**

- 84 kunci `MODEL_CAPABILITIES`, semuanya lowercase, unik, ASCII.
- Pencocokan **case-sensitive**: `"Claude-Opus-4.8"` → miss; `"claude-opus-4.8"` → hit.
- **Tidak ada stripping prefix**: `"anthropic/claude-opus-4.8"` → miss.
- `"gpt-5.6"` bukan kunci provider `codex` — yang ada `gpt-5.6-sol`,
  `gpt-5.6-terra`, `gpt-5.6-luna`, varian `-review`, dan varian `[1m]`.
- Empat grup alias provider (`codex`/`cx`, `qoder`/`qoder-cn`,
  `minimax-code`/`minimax-code-global`, `devin-cli`/`dv`/`devin`) membawa baris
  identik.

**Prototipe.** `MODEL_CAPABILITIES["toString"]` lewat bracket read **mencapai**
prototipe (`Object.prototype.toString`), sedangkan `Object.hasOwn` false. Resolver
JS lalu melakukan `{...DEFAULT, ...function}` → objek yang identik dengan DEFAULT.
Jadi `None` di Rust **setara secara observasi**, bukan divergensi. Crosscheck
mengasersi kedua fakta itu (`bracket read !== undefined`, `hasOwn === false`) agar
klaim "setara dengan miss" berdasar pengukuran, bukan asumsi.

**Bukti.** `tests/compat/capability-lookup-crosscheck.mjs`:
- 84 kunci `MODEL_CAPABILITIES` (hit + fields identik dengan sumber);
- 8 probe miss/tepi (case, prefix, `""`, empat nama prototipe, id tak dikenal);
- 178 baris `PROVIDER_CAPABILITIES` (hit + fields identik);
- miss provider (case, tak dikenal) dan kelima grup alias.

Gate: fmt, clippy, `cargo test` (`config-core` 60 test), 30 crosscheck, tiga
generator `--check`, `app replay` 8/8.

**Batas yang tidak diklaim.** JS menerima key non-string lewat `ToPropertyKey`
(angka menjadi string). Tanda tangan Rust `&str` tidak merepresentasikan itu.

**Skipped.** `baseModel`, pattern first-match, cabang `commandcode`/`cmc`,
resolver, integrasi `refine`. Tidak ada integrasi produksi.

---

## ADR-038 — `base_model`: segmen setelah slash terakhir, tanpa normalisasi

**Konteks.** Resolver menghitung `baseModel` sebelum lookup apa pun:
`model.includes("/") ? model.split("/").pop() : model` (`capabilities.js:891`).
Ungkapan itu dipakai enam kali di resolver dan tidak diekspor.

**Keputusan.** Satu fungsi di `config-core::capabilities`:

```rust
pub fn base_model(model: &str) -> &str;   // meminjam dari input
```

Implementasi `model.rfind('/')` + potong, atau input utuh. Tidak ada trim,
lowercase, atau normalisasi lain.

**Kasus batas terukur** (semuanya diuji):

| input | hasil |
|---|---|
| `"a/b"` / `"a/b/c"` | `"b"` / `"c"` |
| `"a/"`, `"a//"`, `"/"`, `"///"` | `""` — segmen kosong adalah hasil nyata |
| `"/a"` | `"a"` |
| `"a//b"` | `"b"` |
| `"no-slash"` | `"no-slash"` |
| `" vendor / model "` | `" model "` — spasi tidak di-trim |
| `"A/B"` | `"B"` — tanpa lowercase |

**Batas parity.** Ungkapan JS hanya aman untuk string: `null` dan angka
**melempar**, sedangkan array dikembalikan utuh karena `Array#includes` menguji
*elemen* (`["x/y"].includes("/")` adalah `false`). Tanda tangan `&str` tidak diberi
input seperti itu, jadi ketiganya di luar cakupan — bukan diklaim setara.

**Bukti.** `tests/compat/base-model-crosscheck.mjs`: 17 probe eksplisit
dibandingkan ke ungkapan sumber **apa adanya** (disalin satu baris, bukan diekspor
sementara), 10 kasus batas dinyatakan ulang, dan **192 id model nyata** dari
kedua tabel dalam bentuk `vendor/<id>` lewat `examples/base-model.rs` — 0 mismatch.
Gate: fmt, clippy, `cargo test` (`config-core` 62 test), 31 crosscheck, tiga
generator `--check`, `app replay` 8/8.

**Skipped.** Resolver, urutan cabang, pattern first-match, integrasi `refine`.
Tidak ada integrasi produksi.

---

## ADR-039 — `pattern_for_model`: indeks tabel yang menang, bukan input

**Konteks.** Langkah 3 resolver adalah satu loop terurut:

```js
for (const { pattern, caps } of PATTERN_CAPABILITIES) {
  if (matchPattern(pattern, baseModel) || matchPattern(pattern, model)) return refine(caps, …);
}
```

**Keputusan.** Satu fungsi di `config-core::capabilities`:

```rust
pub fn pattern_for_model(model: &str, base_model: &str) -> Option<(&'static str, Fields)>;
```

`base_model` adalah parameter, bukan dihitung di dalam, karena pemanggilnya
(`base_model` helper) sudah punya nilainya dan resolver JS memakai nilai yang sama
untuk semua cabang.

**Dua kesalahan yang mudah terjadi, keduanya terukur:**

1. **"baseModel didahulukan" bukan berarti "cocok lewat baseModel menang".**
   `baseModel` hanya diuji lebih dulu *di dalam satu iterasi*; pemenangnya tetap
   **indeks tabel terkecil**. Terukur: `"claude-host/gemini-4-hydrogen"` memilih
   `*claude*` (indeks 17, cocok lewat `model` penuh) dan bukan
   `*gemini-4-hydrogen*` (indeks 19, cocok lewat `baseModel`).
2. **Semua 114 pattern tidak memuat `/`**, jadi nilai `baseModel` adalah bagian
   yang membedakan. Satu-satunya konsekuensi praktis: pattern yang ber-anchor awal
   (`hy3*`) tetap hanya bisa cocok lewat `baseModel` ketika input punya prefix
   vendor. Itu konsisten dengan loop sumber, bukan penyimpangan.

**Bukti.** `tests/compat/pattern-selection-crosscheck.mjs`:
- 12 probe eksplisit: hit, miss, base-only, model-only, dan dua kasus di mana
  `baseModel` dan `model` cocok dengan pattern **berbeda**;
- hit dan miss dihitung terpisah dan dibandingkan dengan oracle;
- **192 id model nyata** lewat `examples/pattern.rs`, dibandingkan ke loop sumber
  apa adanya — 0 mismatch.

Gate: fmt, clippy, `cargo test` (`config-core` 65 test), 32 crosscheck, tiga
generator `--check`, `app replay` 8/8.

**Batas parity.** JS menerima model non-string lewat coercion; `&str` tidak.
`pattern_for_model("", "")` mengembalikan `None` (tidak ada pattern yang cocok
dengan string kosong).

**Skipped.** Resolver, urutan cabang, provider override, `commandcode`/`cmc`,
integrasi `refine`. Tidak ada integrasi produksi.

---

## ADR-040 — `resolve_capabilities`: urutan cabang apa adanya, prototipe = cabang yang menang

**Konteks.** `getCapabilitiesForModel` adalah satu-satunya fungsi yang menyatukan
seluruh unit yang sudah diport (`base_model`, `provider_model_row`, `model_row`,
`pattern_for_model`, `refine`, `is_command_code_text_only`). Yang bisa salah di
sini bukan helper-nya, melainkan **urutan** cabangnya.

**Keputusan.** Satu fungsi di `config-core::capabilities`, catalog sebagai
parameter (bukan global seperti `globalThis.__9rCatalogSource`):

```rust
pub fn resolve_capabilities(
    provider: Option<&str>,
    model: Option<&str>,
    catalog: Option<&dyn CatalogSource>,
) -> Caps;
```

Urutan, dinilai persis seperti sumber:

0. **Model falsy** → `Caps::default()`, **tanpa** `refine`. Di JS `""` juga
   falsy, jadi `Some("")` ikut jalur ini (terukur: `getCapabilitiesForModel`
   dengan model `""` mengembalikan DEFAULT meski catalog terpasang).
1. **`commandcode`/`cmc`** — dibandingkan **sebelum** cek truthiness provider,
   persis seperti `provider === "commandcode" || provider === "cmc"`: tabel
   provider exact lalu base model, lalu fallback tetap (`reasoning`,
   `thinkingFormat: "commandcode"`, `thinkingEffortSupported`, `vision:
   !isCommandCodeTextOnly`, 1M/384k). Tidak ada `refine` di cabang ini.
2. **Provider override** — hanya bila provider truthy (`Some("")` = absen).
   Exact lalu base model; tidak ada `refine`.
3. **`MODEL_CAPABILITIES[baseModel]`** lalu **`[model]`**, masing-masing lewat
   `refine`.
4. **Pattern pertama yang cocok** lewat `refine`.
5. **`refine(None, …)`**.

**Temuan yang mengubah desain: prototype, bukan miss.** JS membaca tabel dengan
bracket (`T[key]`), jadi dua belas nama milik `Object.prototype`
(`toString`, `valueOf`, `constructor`, `__proto__`, …) tidak pernah miss — mereka
membaca fungsi warisan yang **truthy**. Cabang yang memakai `if (T[key]) return
{...DEFAULT, ...T[key]}` lalu **masuk dan berhenti**, dan spread fungsi tidak
menambah key apa pun, jadi hasilnya DEFAULT. Terukur:

| ekspresi | hasil JS |
|---|---|
| `getCapabilitiesForModel("cmc","toString")` | DEFAULT (`reasoning:false`, bukan `true` punya fallback) |
| `getCapabilitiesForModel("codex","toString")` | DEFAULT **meski catalog terpasang** (`contextWindow:200000`) |
| `getCapabilitiesForModel(null,"toString")` | `refine(null)`: catalog **diterapkan** |
| `getCapabilitiesForModel(p,"caller")` (p truthy) | melempar `TypeError` |

Karena itu resolver Rust memeriksa `is_object_prototype_name(base)` di cabang 1,
2, dan 3 dan berhenti di situ dengan hasil yang sesuai. Pengecekan cukup pada
`base`: `model` hanya bisa berupa salah satu nama itu bila `base` juga
(segmen terakhir atau model utuh). Di cabang 3 hasilnya `refine(None, …)` — sama
dengan membaca fungsi warisan sebagai base.

**Di mana pun perilaku aman tanpa pengecekan.** `MODEL_CAPABILITIES` di cabang 3
sebenarnya tidak butuh pengecekan khusus; ia hanya mempercepat dan menjaga
struktur cabang. Kesetaraan dengan jalur prototype dibuktikan oleh crosscheck,
bukan diasumsikan.

**Batas parity.**

- Model non-string: `[]` truthy dan `String([])` = `""` (setara `Some("")`,
  tercakup); `{}`/angka memanggil `.includes`/`.split` dan melempar. Tipe Rust
  `Option<&str>` tidak mewakili input itu.
- Provider non-string: `Some(other)` setara di semua cabang nyata, tapi nilainya
  bukan string; parity tidak diklaim.
- Nama model `caller`/`arguments` melempar di JS; tidak direpresentasikan.
- `refine` tetap menerima catalog sebagai parameter; pemasangan global
  (`setCatalogSource`) dan pembacaan berkas tetap di luar crate.

**Bukti.** `tests/compat/resolver-crosscheck.mjs` (oracle: `getCapabilitiesForModel`
dengan `setCatalogSource` dipasang; tidak ada ekspor sementara di
`capabilities.js`):
- 31 kasus eksplisit yang membandingkan **seluruh objek JSON dan urutan key**:
  model falsy (null dan `""`) dengan catalog; commandcode exact/base/fallback
  (termasuk text-only dan non-text-only) dan prototype-nya; provider override
  exact/base/miss/prototype dan provider `""`; model table exact/base dengan dan
  tanpa catalog; pattern hit, pattern base-vs-model bolak-balik, dan dengan
  catalog; floor dengan/tanpa catalog dan heuristik vision; prototype tanpa
  provider;
- empat blok urutan yang berdiri sendiri: commandcode mendahului provider
  override (`cmc`/`claude-haiku-5-5` memakai baris commandcode, bukan baris
  models.dev), provider override melewati `refine` (model yang sama memberi 777
  tanpa provider), model falsy kembali DEFAULT walau catalog terpasang, dan
  pattern dipilih berdasarkan indeks (`claude-host/gemini-4-hydrogen` = baris
  `*claude*`, bukan `*gemini-4-hydrogen*`);
- sweep atas setiap id tabel yang juga tercantum di `emit.rs`.

Gate: fmt (bersih setelah satu perbaikan format), clippy `--workspace
--all-targets -D warnings`, `cargo test --workspace` (318 test, `config-core`
72), 33 crosscheck, tiga generator `--check`, `app replay` 8/8.

**Skipped.** Tidak ada call site produksi; resolver belum dipanggil dari jalur
aplikasi, dan `capabilities.js`, registry provider, `src/`, `open-sse/`, serta
baseline tidak berubah.

---

## ADR-041 — `cursor-checksum-core`: tiga fungsi deterministik, dan bug shift yang harus direplikasi

**Konteks.** `open-sse/utils/cursorChecksum.js` mengekspor lima hal. Tiga di
antaranya deterministik setelah clock diinjeksi; `buildCursorHeaders`
memanggil `Date.now()`, `crypto.randomUUID()`, `process.platform`,
`process.arch` dan `Intl.DateTimeFormat().resolvedOptions().timeZone` sekaligus,
jadi ia tidak bisa dibandingkan dengan oracle JS tanpa menstub empat hal.

**Keputusan.** Crate baru `cursor-checksum-core` dengan tiga fungsi:

```rust
pub fn generate_hashed64_hex(input: &str, salt: &str) -> String;
pub fn generate_session_id(auth_token: &str) -> String;
pub fn generate_cursor_checksum(machine_id: &str, now_ms: i64) -> String;
```

`now_ms` adalah parameter, bukan pembacaan `Date.now()` di dalam fungsi (pola
ADR-010: jam selalu diinjeksi). `uuid` 1.29 dipakai dengan fitur `v5` sesuai
instruksi; implementasi UUIDv5 manual tidak ditulis.

**Temuan: array 6-byte itu bukan big-endian.** Sumber menulis

```js
(timestamp >> 40) & 0xFF, (timestamp >> 32) & 0xFF, (timestamp >> 24) & 0xFF,
(timestamp >> 16) & 0xFF, (timestamp >> 8) & 0xFF, timestamp & 0xFF
```

dengan komentar "6 bytes, big-endian". JavaScript mem-mask shift count `>>` ke
lima bit, jadi ekspresi yang benar-benar dievaluasi adalah `>> 8` dan `>> 0`.
Array-nya `[b8, b0, b24, b16, b8, b0]` — byte 0/4 dan 1/5 duplikat. Diukur:

```text
ts        oracle JS   true 6-byte BE
1700000   Vfb45Bi9    paaotEjt
```

Port mempertahankan layout duplikat itu **apa adanya**, termasuk `ToInt32` yang
dijalankan `>>` sebelum masking — nilai `now_ms` di luar `i32` membungkus sama
seperti JS. Ini terdokumentasi di doc-comment fungsi dan diuji
(`checksum_bytes_are_duplicated_not_big_endian`), bukan "diperbaiki".

**Batas parity.** Ketiga signature menerima `&str`. Perilaku JS untuk input
non-string di luar port dan dicatat, bukan dicoerce: `generateHashed64Hex(null)`
menghash `"null"`, `generateCursorChecksum({})` menempelkan `"[object Object]"`,
`generateSessionId(123)` melempar `RangeError` dan `generateSessionId(null)`
melempar `TypeError`. Satu-satunya pemanggil produksi
(`open-sse/executors/cursor.js`) mengirim string di ketiga posisi.

**Bukti.** `tests/compat/cursor-checksum-crosscheck.mjs` (70 assertion):
- 24 kasus checksum dari harness Rust (6 clock × 4 machine id), plus 10 kasus
  yang dideklarasikan ulang di skrip (clock melewati batas `>= 2^31` termasuk
  `2147483647000`, `2200000000000`, dan `-1`);
- 7 token dari harness plus 6 restated (`a::b::c::d`, `::`, `:::`, unicode);
- 8 hash dari harness plus 5 restated (termasuk `"ab"+"c"` vs `"a"+"bc"`);
- tiga fixture audit (`Vfb45Bi9abcdef`, `59eb2843-…`, `7f29cd…91ef`) diuji dari
  kedua sisi;
- oracle JS memakai `Date.now` yang distub dan dipulihkan di `finally`.

Gate: fmt, clippy `--workspace --all-targets -D warnings`, `cargo test
--workspace` (326 test, +8), 33 crosscheck, tiga generator `--check`,
`app replay` 8/8.

**Skipped.** `buildCursorHeaders` dan `open-sse/executors/cursor.js` tidak
disentuh. Tidak ada call site produksi; tidak ada bridge.

---

## ADR-042 — `formats-core`: `detectFormatByEndpoint` murni, urutan cabang adalah semantik

**Konteks.** `open-sse/translator/formats.js` (36 LOC) mengekspor 13 id format dan
satu fungsi. Nol impor, nol I/O, nol state — satu-satunya unit Fase 1 yang tersisa
tanpa ketergantungan apa pun.

**Keputusan.** Crate `formats-core`:

```rust
pub const FORMATS: [(&str, &str); 13];            // urutan sumber
pub fn detect_format_by_endpoint(
    pathname: &str,
    body: Option<&serde_json::Value>,
) -> Option<&'static str>;
```

**Dua detail yang mudah salah, keduanya terukur:**

1. **`/v1/responses` diuji sebelum `/v1/messages`.** Pathname yang memuat
   keduanya (`"/v1/messages/v1/responses"`) kembali `openai-responses`, bukan
   `claude` — `return` pertama menang, bukan substring yang paling kiri.
2. **`includes` peka huruf besar dan tidak di-trim.** `"/V1/RESPONSES"` miss;
   `"/v1/responses "` tetap hit.

Cabang ketiga membaca `Array.isArray(body?.input)`: `null` dan `"x"` bukan array,
`[]` adalah array. `body` absen dan `body: null` adalah input yang sama di kedua
bahasa, jadi `Option<&Value>` cukup.

**Batas parity.** `&str` untuk `pathname`; nama non-string di luar port. Tabel
dibandingkan sebagai pasangan `(key, value)` supaya konstanta yang di-*rename*
gagal, bukan hanya nilai yang berubah.

**Bukti.** `tests/compat/formats-crosscheck.mjs`: urutan key dan nilai 13 entri;
18 kasus deteksi dari harness Rust; 12 kasus yang dideklarasikan ulang di skrip
(termasuk `"//v1//messages"`, `"/v1/chat/completionss"`, `{"Input": []}` yang
peka huruf besar, dan `"/v1/messages\n"`); dua properti urutan/kasus yang
ditegaskan terpisah.

Gate: fmt, clippy, `cargo test --workspace`, crosscheck, tiga generator,
`app replay` 8/8.

**Skipped.** Tidak ada call site produksi yang diubah; `chat.js:346` tetap
memanggil versi JavaScript.

---

## ADR-043 — `tool-call-core`: lima fungsi murni, tiga ekspor sengaja absen

**Konteks.** `open-sse/translator/concerns/toolCall.js` (182 LOC) mengekspor
delapan fungsi. Dua di antaranya — `ensureToolCallIds` dan
`fixMissingToolResponses` — **memutasi** argumen `body` lalu mengembalikannya;
`fallbackToolCallId` membaca `Date.now()`. Kontrak mutasi dan clock injection
belum diputuskan, jadi keduanya tidak diport.

**Keputusan.** Crate `tool-call-core` dengan lima fungsi:

| JS | Rust |
|---|---|
| `generateToolCallId(msgIndex, tcIndex, toolName)` | `generate_tool_call_id(i64, i64, &str) -> String` |
| `getToolCallIds(msg)` | `get_tool_call_ids(&Value) -> Vec<Value>` |
| `hasToolResults(msg, toolCallIds)` | `has_tool_results(&Value, &[Value]) -> bool` |
| `defaultClaudeToolType(tools)` | `default_claude_tool_type(&Value) -> Value` |
| `shouldDefaultClaudeToolType(provider, fmt, tools, PROVIDERS)` | `should_default_claude_tool_type(&str, &str, &Value, &Value) -> bool` |

`FORMATS.CLAUDE` adalah literal `"claude"`, jadi `formats-core` tidak dijadikan
dependensi untuk satu konstanta.

**Empat perilaku yang diukur, bukan disimpulkan:**

1. **Sufiks `_` dikunci pada nama *mentah* yang non-kosong, bukan hasil
   sanitasi.** `"ñ"` truthy → `_` tercetak, sanitasinya membuang karakternya →
   `"call_msg1_tc2_"` dengan sufiks kosong. Nama yang sudah kosong tidak
   menghasilkan `_` sama sekali.
2. **Hanya `[A-Za-z0-9_-]` yang bertahan.** `"a.b c/d"` → `"abcd"`.
3. **`defaultClaudeToolType` menaruh spread lebih dulu, override terakhir.**
   `{...tool, type: "custom"}` adalah alasan `type: null`/`""`/`0`/`false`
   tergantikan. Urutan sebaliknya akan mempertahankan `null`.
4. **Spread non-objek mengikuti semantik object-spread JS:** array menyebar ke
   indeks (`[[1,2]]` → `{"0":1,"1":2}`), string menyebar ke *unit UTF-16*
   (`"ab"` → `{"0":"a","1":"b"}`), `null`/boolean/angka menyebar ke kosong.

`getToolCallIds` mengembalikan id **apa adanya**: `{"id": 123}` → `[123]`, bukan
`["123"]`. `hasToolResults` memakai SameValueZero, jadi `"1"` tidak cocok dengan
`1` — dan itu tidak akan terlihat kalau id di-coerce ke string.

**Batas parity.** `generate_tool_call_id` memakai `i64`; JS menginterpolasi
indeks tanpa validasi (`(1.7, -2, "t")` → `"call_msg1.7_tc-2_t"`). Seluruh call
site produksi mengirim counter loop. `getToolCallIds(null)` melempar `TypeError`
di JS; `&Value` tidak bisa null. Spread string ber-astral memecah surrogate di JS
dan tidak dapat direpresentasikan di `String` Rust; produksi tidak pernah
mengirim string mentah sebagai elemen `tools`.

**Bukti.** `tests/compat/tool-call-crosscheck.mjs`: 88 assertion — 8 kasus
`generateToolCallId` dari harness + 6 dideklarasikan ulang; 9 kasus
`getToolCallIds` + 3; 10 kasus `hasToolResults` + 5; 17 kasus
`defaultClaudeToolType` + 4; 14 kasus `shouldDefaultClaudeToolType` + 3. Di
dalamnya tiga properti yang ditegaskan terpisah (sufiks `_` unicode, override
menimpa `type` falsy, id numerik tetap numerik), plus **scope guard** yang
menghitung `pub fn` di crate = 5 sehingga ekspor yang ditunda tidak bisa masuk
tanpa membuat gate merah.

Gate: fmt, clippy `--workspace --all-targets -D warnings`, `cargo test
--workspace`, seluruh crosscheck, tiga generator `--check`, `app replay` 8/8.

**Skipped.** Tidak ada call site produksi yang diubah; `translator/index.js`,
`chatCore.js`, dan `streamHelpers.js` tetap memanggil versi JavaScript. Tidak ada
integrasi.

---

## ADR-044 — `json-path-core`: `String(n)` ECMAScript, dan indeks array

**Konteks.** `extractJsonPath` di `src/lib/oauth/providers/_shared.js` (14 LOC)
membaca satu field dari respons upstream OAuth (Trae 11 situs, Windsurf 6 situs).
Kontraknya sederhana tetapi memuat dua hal yang tidak akan muncul kalau hanya
contoh umum yang diuji.

**Keputusan.** Crate `json-path-core`:

```rust
pub fn extract_json_path(root: &Value, paths: &[&[&str]]) -> Option<String>;
pub fn js_number_to_string(n: f64) -> String;  // public: NaN/Infinity butuh ini
```

**Temuan 1 — `String(n)` bukan `Display` dan bukan `serde_json`.** Ketiganya
berbeda pada nilai yang sama:

| n | `String(n)` | Rust `Display` | `serde_json` |
|---|---|---|---|
| `1e20` | `100000000000000000000` | `1e20` ✗ | `1e+20` ✗ |
| `1e21` | `1e+21` | `1000…` ✗ | ✓ |
| `1e-6` | `0.000001` | ✓ | `1e-6` ✗ |
| `1e-7` | `1e-7` | `0.0000001` ✗ | ✓ |
| `-0` | `0` | `-0` ✗ | `-0.0` ✗ |
| `5e-324` | `5e-324` | angka 324 digit ✗ | ✓ |

`js_number_to_string` mengimplementasikan algoritma ECMA-262 §6.1.6.1.20 di atas
digit shortest-roundtrip dari `{:e}`. Ini bukan optimasi atau penyederhanaan:
tanpa itu, `{"a": 1e20}` mengembalikan string yang berbeda dari sumber.

**Temuan 2 — indeks array.** `cur[key]` pada array bekerja di JS dan tidak di
`Value::get`:

```text
[10,20]["0"]  -> 10        [10,20]["length"] -> 2
[10,20]["01"] -> undefined [10,20]["-1"]     -> undefined
```

Hanya bentuk kanonik (desimal tanpa nol depan, tanpa tanda) yang menunjuk elemen;
`"length"` adalah angka sintetis. `Node::{Ref,Length}` di crate ini membawa kedua
kemungkinan itu, karena `length` tidak ada di dalam dokumen JSON.

**Batas parity.** `paths: &[&[&str]]` — key non-string di luar kontrak; pemanggil
produksi hanya mengirim string (objek dengan key non-string tidak muncul di
respons OAuth ini). `NaN`/`±Infinity` tidak dapat dipegang `serde_json::Number`,
jadi paritasnya dibuktikan lewat `js_number_to_string` langsung, bukan lewat jalur
JSON.

**Bukti.** `tests/compat/json-path-crosscheck.mjs`: **102 assertion** — 24 kasus
dari harness Rust, 15 kasus yang dideklarasikan ulang di skrip (termasuk
`{"a":[10,20]}` dengan `"0"`, `{"a":{"b":null}}` lalu fallback, `""` sebagai key),
16 kasus `String(n)`, 11 literal restated, dan 9 probe audit yang diuji dari kedua
sisi. Ditambah 7 unit test crate.

Gate: fmt, clippy, `cargo test --workspace`, seluruh crosscheck, tiga generator
`--check`, `app replay` (lihat catatan kegagalan pra-ada).

**Skipped.** Tidak ada pemakai produksi yang diubah; `trae.js` dan `windsurf.js`
tetap memanggil versi JavaScript.

### ADR-044 addendum — tie-break, dan batas `serde_json` yang bukan bug crate

Audit READ-ONLY terhadap crate ini menemukan dua hal; keduanya dicatat di sini
karena satu di antaranya mengubah implementasi.

**1. `{:e}` tidak mengimplementasikan aturan tie ECMAScript.** Pada nilai yang
tepat di titik tengah antara dua representasi shortest, `{:e}` membulatkan ke
atas (digit terakhir ganjil), sedangkan ECMA-262 §6.1.6.1.20 memilih kandidat
**genap**. Terukur: 21 dari 300 tie yang dikonstruksi sistematis salah, semuanya
berpola sama.

```
bits = 431b2e8599294025
String(n) = "1912743926583305.2"     ← JS (genap)
{:e}      = "1.9127439265833053e15"  ← digit terakhir 3 (ganjil)
```

Perbaikan: digit tidak lagi diambil dari `{:e}`. `shortest_digits` sekarang
menurunkan **ekspansi desimal eksak** dari `mantissa × 2^exp2` dengan
aritmetika bilangan bulat (`mantissa × 5^scale` untuk eksponen negatif,
`mantissa << exp2` untuk positif), lalu memilih panjang signifikan terpendek
yang membaca balik ke `f64` yang sama, dengan pembulatan half-to-even pada
ekspansi eksak itu. Tidak ada pembulatan `f64` di dalam keputusan.

Mengganti batas loop dari "panjang dari `format!("{}", n)`" menjadi konstanta 17,
karena 17 digit signifikan selalu mengidentifikasi `f64` secara unik.

**2. `serde_json` mem-parse beberapa literal satu ULP di bawah `Number()` JS.**

```
literal            serde_json bits     JS Number() bits
24367890735856.562 42b6299778a2f08f    42b6299778a2f090   ← berbeda
```

Itu menjelaskan laporan "digit hilang" (`"24367890735856.56"`): crate menerima
`f64` yang berbeda, dan `"…56.56"` adalah pembulatan yang **benar** untuk nilai
itu. Bukan bug `js_number_to_string`, dan tidak diperbaiki di crate — perbaikannya
akan berada di parser JSON, di luar cakupan unit ini. Crosscheck menghindari
kasus semacam ini dengan menguji tie lewat bit pattern (`bits` subcommand) di
samping jalur JSON.

**Bukti setelah perbaikan.**

| sweep | nilai | mismatch sebelum | sesudah |
|---|---|---|---|
| tie terkonstruksi | 300 | 21 | **0** |
| bit pattern acak + sweep eksponen | 25.038 | 5 | **0** |
| sweep lebar (acak, subnormal, tetangga pangkat 10) | 126.484 | — | **0** |

Unit test crate: 9 (2 baru: `exact_ties_pick_the_even_digit`,
`numbers_near_the_notation_boundaries`). Crosscheck: 130 assertion (dari 102),
dengan lima nilai tie diuji lewat `f64` bit pattern **dan** jalur JSON.

---

## ADR-045 — `dataDir` + `db/paths`: resolver, bukan pembuat direktori

**Konteks.** `MIGRATION_PLAN.md` ADR-009 butir 2 menambahkan `src/lib/dataDir.js`
ke Fase 1 karena `db/paths.js` bergantung padanya. Kedua modul murni secara
perilaku tetapi menyentuh disk di sumbernya: `getDataDir()` memanggil
`fs.mkdirSync(configured, { recursive: true })` dan menyimpulkan keter-tulisan
dari keberhasilan panggilan itu (`catch` `EACCES`/`EPERM` → fallback);
`ensureDirs()` membuat tiga direktori.

**Keputusan.**

1. **`resolve_data_dir` tidak menyentuh disk.** Ia mengembalikan path yang
   dipilih plus alasan penolakan (`DataDirWarning`). Pembuatan direktori dan
   probe keter-tulisan menjadi tugas pemanggil (bootstrap Fase 3), yang
   meneruskan hasil probe sebagai `configured_writable`.
2. **`ensureDirs()` tidak diport sebagai fungsi I/O.** Yang diport adalah
   `dirs_to_ensure(&DbPaths) -> [&str; 3]` — urutan dan daftar yang harus
   dibuat, sehingga pemanggil tidak bisa mengarang urutan lain. Ini satu-satunya
   bagian `ensureDirs` yang bisa diamati.
3. **Input platform/OS adalah argumen.** `Platform`, `appdata`, `home` masuk
   lewat `DataDirEnv` (ADR-008 butir 5), bukan `cfg!(windows)` + `env::var`
   langsung, supaya cabang Windows bisa diuji di Linux.
4. **Path disusun tanpa mesin path.** `path.join` Node menormalkan `.`, `..`,
   dan separator ganda. Pemanggil hanya memberi nama literal + `DATA_DIR` yang
   sudah di-resolve, dan untuk bentuk itu konkatenasi biasa menghasilkan string
   yang sama. Bila kelak ada pemanggil dengan segmen `..`, ganti ke
   `std::path` per platform — jangan tambahkan normalisasi sendiri.

**Temuan yang ditangkap crosscheck.** Kasus `DATA_DIR=""` awalnya gagal: JS
memakai `if (!configured)`, sehingga **string kosong dianggap tidak diset** dan
jatuh ke default, sedangkan Rust hanya memeriksa `None`. Diperbaiki dengan
`.filter(|s| !s.is_empty())`; ini perilaku sumber, bukan tambahan.

**Tidak diuji terhadap modul JS hidup.** Tiga cabang tidak dapat diproduksi
mesin ini: `EACCES`/`EPERM` (proses berjalan sebagai uid 1000), jalur Windows,
dan `mkdirSync` yang melempar error selain keduanya. Ketiganya dibandingkan
dengan cabang yang didokumentasikan sumbernya (dicatat di crosscheck), dan
unit test Rust menutup `Platform::Windows`, `APPDATA` kosong, serta
`writable = false`. Bila ada host non-root/Windows, tambahkan kasus nyata.

**Bukti.** `tests/compat/utils-crosscheck.mjs` (+24 assertion `cn` /
`connectionStatus` / `clineAuth`) dan `tests/compat/db-paths-crosscheck.mjs`
(+20 assertion `dataDir` / `paths`), keduanya PASS. `cargo test -p db-core`
29 lulus, `-p utils-core` 98 lulus, `clippy -D warnings` bersih.

**Catatan `clineAuth`.** `open-sse/shared/clineAuth.js` adalah modul backend
yang dipakai `open-sse/executors/default.js`, `services/clinepass.js`, dan
`tests/.../testUtils.js`. Empat nilai proses (`process.platform`,
`process.version`, versi paket) masuk sebagai `ClineEnv`. Crosscheck meneruskan
nilai proses **nyata** lewat env, sehingga perbandingan tetap oracle dan tidak
memaku `v24.21.0` ke dalam test.

---

## ADR-046 — SSE framing, `js-number-core`, dan `claude-message-core`

**Konteks.** `open-sse/utils/responsesStreamHelpers.js` butuh `formatSSE`, yang
belum diport. `formatSSE` memanggil `JSON.stringify`, dan `serde_json::to_string`
**tidak** setara: ia menulis `-0.0` untuk nol negatif dan `1.0` untuk float
integral, sedangkan JS menulis `0` dan `1`. Karena frame SSE adalah kontrak byte,
selisih itu terlihat langsung (tertangkap kasus `big-numbers`).

**Keputusan.**

1. **`js-number-core` (baru)**: `js_number_to_string` + `js_json_stringify` +
   `js_string`, dipindahkan dari `db-version-core` yang sudah memilikinya. Dua
   salinan aturan `Number::toString` akan melenceng, jadi hanya ada satu.
   `db-version-core` sekarang mengimpornya; test numeriknya pindah bersama
   implementasinya ke crate baru (vektor sama, dari `node -e`).
2. **`sse-framing-core` (baru)**: `formatSSE` + `cleanUsagePayload` (privat,
   hanya teramati lewat `formatSSE`), `getOpenAIResponsesEventName`,
   `isOpenAIResponsesTerminalEvent`,
   `formatIncompleteOpenAIResponsesStreamFailure`, dan bagian teks dari
   `buildAbortedResponsesTerminalBytes`. `TextEncoder` tidak diport — pemanggil
   yang memiliki buffer byte. `SSE_DONE` disalin sebagai konstanta lokal alih-alih
   menyeret `utils-core` demi satu string.
3. **`claude-message-core` (baru)**: `openAICompletionToClaudeMessage`. Ia butuh
   `schema-translator` **dan** `finish-reason-core`, sedangkan
   `finish-reason-core` sudah bergantung pada `schema-translator` — menaruhnya di
   salah satu crate itu membuat siklus. Crate kecil di atas keduanya adalah satu-
   satunya susunan tanpa siklus.

**Temuan yang ditangkap oracle.**

- `JSON.stringify(-0)` → `"0"`; `serde_json` → `-0.0`. Perbaikan: pakai
  `js_json_stringify` di `formatSSE`.
- `for (const tc of message.tool_calls || [])` menerima **string** sebagai
  iterable: `tool_calls: "notarray"` menghasilkan satu blok `tool_use` **per
  karakter** (8 blok untuk 8 karakter), masing-masing `name: ""`, `input: {}`.
  Direplikasi, bukan dibuang — ia output yang teramati.
- Cabang `typeof message.reasoning === "string"` mengabaikan `reasoning` non-string
  (angka/objek), jadi `reasoning: 7` tidak menghasilkan blok thinking.

**Blocked, dicatat.** `reasoningContentInjector.js` bergantung pada
`PROVIDERS[provider].reasoningInject` (registry, Fase 4). Aturan model
(`kimi-*`/`deepseek`) dan alias `deepseek-v4-pro` bisa diport sekarang, tetapi
mengeluarkannya sebagai fungsi terpisah akan mengubah tanda tangan publik sumber;
lebih baik menunggu Fase 4 dan memport satu fungsi utuh.

**Bukti.** `tests/compat/sse-framing-crosscheck.mjs` (33 kasus `formatSSE` +
32 kasus event/terminal + dua frame terminal) dan
`tests/compat/claude-message-crosscheck.mjs` (30 kasus badan penuh), keduanya
PASS. Workspace: 52 suite `test result: ok`, `clippy -D warnings` bersih,
39/39 crosscheck PASS.

---

## ADR-047 — `rtk-filters-core`: dua belas filter RTK dalam satu crate

**Konteks.** `open-sse/rtk/filters/*` adalah transformasi string murni yang
dipakai token saver sebelum translate. `MIGRATION_PLAN.md` menempatkan RTK di
Fase 1 (leaf murni), dengan syarat fail-open: error mengembalikan null dan body
tidak tersentuh.

**Keputusan.**

1. **Satu crate, dua belas modul** (satu per berkas sumber), bukan dua belas
   crate. Tiap filter punya nol dependensi selain `regex`, dan batas antar
   berkas bukan batas publik — pemanggilnya satu (`applyFilter.js`), jadi
   pemisahan crate tidak membeli apa pun.
2. **Konstanta cap disalin sebagai konstanta Rust** di crate ini, bukan
   diparse dari `constants.js`. Nilainya dibuktikan oleh crosscheck (input yang
   melewati cap), bukan oleh asumsi.
3. **`filterName` tidak diport.** Nilai itu label untuk `registry.js`, bukan
   perilaku filter; konsumennya Fase 5.
4. **`READ_NUMBERED_LINE_RE` dan `SEARCH_LIST_HEADER_RE` tidak didefinisikan.**
   Keduanya diekspor hanya untuk `autodetect.js`; menambahkannya sekarang berarti
   memport regex yang tidak punya pemanggil di Rust.
5. **`ls` dan `git_log` memakai `regex`**, bukan matcher manual: pola tanggal
   `ls` dan bentuk header commit cukup kompleks sehingga matcher tangan menjadi
   risiko drift tanpa manfaat. `build_output` juga memakai regex agar urutan
   cabang sumber tersalin harfiah.

**Temuan yang ditangkap crosscheck (semuanya salah-tulis ekspektasi di test
Rust, bukan bug port — port sudah benar sejak awal, oracle yang membuktikannya).**
Sembilan ekspektasi unit test saya ditulis dari bacaan kode, bukan dari
`node -e`, dan sembilan itu salah:

- `smart_truncate`: di bawah minimum string dikembalikan **verbatim**
  (termasuk `\n` di ujung); ekspektasi saya membandingkan pola yang berbeda.
- `dedup_log`: baris kosong **mem-flush run lebih dulu**, jadi penanda
  `... (N duplicate lines)` muncul *setelah* baris kosong, bukan sebelum.
- `git_diff`: `diff --git` kedua menutup file pertama dan mencetak `+N -N`
  di titik itu (bukan hanya di akhir); baris konteks pertama sesudah `@@`
  dibuang oleh guard `hunkShown > 0`.
- `git_status`: `AU` dianggap staged (kolom pertama `A`), bukan konflik —
  konflik hanya bila kolom **pertama** `U`. `""` dan `"   "` keduanya satu
  elemen hasil `split("\n")`, jadi keduanya kena early-return
  `"Clean working tree"`; `"\n"` tidak.
- `git_log`: guard `result.length > input.length` mengembalikan input verbatim
  untuk blok pendek, sehingga test harus memakai body yang cukup panjang agar
  rewrite benar-benar lebih pendek.

Aturan ADR-008 butir 3 (vektor dari runtime, bukan dari bacaan) sudah ada
persis untuk mencegah ini; pelajarannya adalah menerapkannya juga pada unit
test internal, bukan hanya pada crosscheck.

**Bukti.** `tests/compat/rtk-filters-crosscheck.mjs`: 48 input × 14 varian
(`gitDiff` dan `gitLog` diuji pada dua nilai `maxLines`), 0 gagal. Sebagai
pemeriksaan tambahan di luar suite, sebuah driver diferensial sementara
menjalankan 400 input acak (deterministik, gabungan potongan baris git/npm/ls/
diff/tree) lewat kedua implementasi untuk 12 filter: 4800 perbandingan, 0
menyimpang. Driver itu dihapus setelah dipakai — ia bukan deliverable.

---

## ADR-048 — `autodetect` + `safeApply`: deteksi mengembalikan nama, bukan pointer

**Konteks.** `open-sse/rtk/autodetect.js` mengembalikan **fungsi filter** (atau
`null`); `applyFilter.js` menjalankannya dengan try/catch. Pemanggil bersama
keduanya ada di `open-sse/rtk/index.js` (`compressMessages`).

**Keputusan.**

1. **`auto_detect_filter` mengembalikan `Option<Detected>`**, sebuah enum, bukan
   `fn` pointer. Rust bisa saja memakai pointer, tetapi enum membuat urutan
   cabang terbaca di satu tempat dan membuat `safe_apply` satu-satunya titik
   dispatch. `Detected::filter_name()` mengembalikan string label sumber
   (`"git-log"`, …) supaya perbandingan dengan JS memakai identitas yang sama.
2. **`safe_apply` tidak menangkap panic.** Sumber menangkapnya (`catch (err)`)
   dan meneruskan output mentah; panic Rust bukan error yang bisa dipulihkan
   secara rapi di sini. Bila kelak dipakai di jalur produksi, bungkus dengan
   `catch_unwind` di pemanggil RTK — bukan di crate filter, dan bukan dengan
   `panic = "abort"` yang diam-diam menonaktifkannya.
3. **`^{}`/`$` multiline JS tidak sama dengan `(?m)` Rust.** Ini kelas bug yang
   tidak terlihat tanpa input CRLF:

   | | JS `/m` | Rust `(?m)` |
   |---|---|---|
   | `\n` | baris baru | baris baru |
   | `\r`, U+2028, U+2029 | baris baru | **bukan** |

   Perbaikan: pola tidak memakai `(?m)`; helper `js_lines` memecah teks pada
   keempat terminator JS lalu pola diuji per baris (`matches_line_start`,
   `matches_whole_line`). Divergensi terukur sebelum perbaikan: dokumen CRLF
   berisi `commit abc1234` terdeteksi `git-diff` oleh Rust dan `git-log` oleh JS.
4. **`SEARCH_LIST_HEADER_RE` tidak ber-`m`.** Ia berjangkar ke awal string,
   bukan awal baris; port awal saya salah mengasumsikannya multiline. Tertangkap
   oleh sweep diferensial (`Result of search …` di baris kedua: JS → `dedup-log`,
   Rust → `search-list`).
5. **`matches_whole_line` tidak memakai `$`.** `$` di JS juga cocok sebelum
   newline di ujung; di Rust ia diuji dengan `m.start()==0 && m.end()==len`,
   yang sama untuk baris yang sudah dipecah.

**Jebakan build.** Dua upaya `python3 - <<EOF` dijalankan dari
root repo alih-alih `rust/`, sehingga berkas tidak
berubah tanpa pesan jelas; kedua kali build tetap memakai kode lama sampai
diedit dari direktori yang benar. Tidak ada kerusakan, tetapi itu alasan
`autodetect.rs` sempat gagal dikompilasi dua putaran.

**Bukti.** `tests/compat/rtk-filters-crosscheck.mjs` kini mencakup
`detected` dan `applied` untuk seluruh 48 input (16 varian total) — PASS.
Sweep diferensial sementara (dihapus setelahnya) menjalankan 500 input acak ×
7 seed = 3500 kasus lewat `autoDetectFilter` + `safeApply` di kedua
implementasi: 0 menyimpang setelah tiga perbaikan di atas (16, 7, dan 5
kegagalan berturut-turut sebelum tiap perbaikan — setiap putaran menutup bug
nyata, bukan menyesuaikan test).

---

## ADR-049 — `rtk-system-inject-core`: fail-open yang dipetakan ke Rust, dan tabel prompt hasil generate

**Konteks.** `open-sse/rtk/systemInject.js` menulis instruksi ke system message
body final, bercabang per format. Pemanggilnya berlapis: tiga pembungkus tipis
(`caveman.js`, `ponytail.js`, `customPrompt.js`), `chatCore.js` (Fase 6), dan
`translator/concerns/systemPrompt.js` (REA). Semua dependensinya sudah tersedia:
`formats-core` dan konstanta blok/role dari `schema-translator`.

**Keputusan.**

1. **Fail-open dipetakan ke no-op, bukan `Result`.** Sumber membungkus setiap
   cabang dengan `try { … } catch {}`. Di Rust bentuk body yang tidak cocok
   memang tidak menulis apa pun, jadi semua `catch` itu berkolaps menjadi
   "tidak ada yang cocok → tidak ada yang berubah". Tidak ada `unwrap` yang bisa
   panic pada input normal.
2. **`try`/`catch` di sekitar penulisan properti tidak punya padanan.** Sumber
   menjaganya untuk objek beku/Proxy; `serde_json::Value` yang sudah di-parse
   selalu bisa ditulis. Ini dicatat supaya tidak dikira terlewat.
3. **Tabel prompt digenerate**, bukan disalin: `tests/compat/gen-rtk-prompts.mjs`
   → `src/prompts_generated.rs` (~16 KB teks instruksi). Generator mendukung
   `--check` (exit 1 bila melenceng) dan memakai `formatRust` yang sama dengan
   generator config-core, sehingga `cargo fmt --check` dan `--check` tidak bisa
   saling bertentangan.
4. **Level tidak dikenal = no-op.** JS memakai `CAVEMAN_PROMPTS[level]` yang
   `undefined` untuk level asing, lalu `injectSystemPrompt` berhenti di
   `!prompt`. Rust memetakan `Option<&str>` yang tidak ditemukan ke `None`.
5. **`inject_custom_prompt` mengembalikan `bool`** (`text.trim()` kosong →
   `false`), karena `chatCore` memakai nilai baliknya untuk label
   `CUSTOMPROMPT:<n>c`. Teks yang di-inject tetap **verbatim**, termasuk spasi
   (yang di-trim hanya untuk uji kosong).

**Temuan saat implementasi.** `get_mut` mengembalikan `None` ketika key **tidak
ada**, sehingga tiga cabang "tidak ada → buat" (`system` Claude, `systemInstruction`
Gemini, dan wrapper Antigravity) awalnya tidak pernah menulis apa pun. Tiga unit
test menangkapnya; perbaikannya menulis lewat `as_object_mut().insert(..)`.
Pelajaran yang sama dengan ADR-047: ekspektasi test harus dari oracle, tetapi
*bug* seperti ini memang tugas test Rust menangkapnya lebih dulu.

**Bukti.** `tests/compat/rtk-system-inject-crosscheck.mjs`: 60 body melintasi
delapan format (instructions, chat, Responses input, Claude string/array dengan
dan tanpa `cache_control`, Gemini camel+snake, wrapper Antigravity, Kiro history/
current), plus lima pemeriksaan pembungkus — PASS pada percobaan pertama. Sweep
diferensial sementara (dihapus setelahnya): 400 body acak × 3 seed = 1200 kasus,
0 menyimpang.

---

## ADR-050 — REA allow: `systemPrompt.js` masuk crate injeksi yang sama

**Konteks.** `open-sse/translator/concerns/systemPrompt.js` menghapus paragraf
kebijakan keamanan bawaan Claude Code dari setiap lokasi system prompt, lalu
menambahkan teks REA lewat `injectSystemPrompt`. Dengan `systemInject` sudah
diport (ADR-049), satu-satunya dependensi yang tersisa (`FORMATS`, konstanta
blok/role) juga sudah ada — jadi unit ini siap. Pemanggilnya satu:
`chatCore.js:303`.

**Keputusan.**

1. **Modul `rea_allow` di dalam `rtk-system-inject-core`**, bukan crate baru.
   Keduanya satu kanal: pass strip mengosongkan segmen, pass inject menambah
   yang baru, dan `apply_rea_allow` memanggil keduanya. Crate terpisah cuma
   menambah satu hop dependensi.
2. **`strip_system_prompt_segments` menerima `signatures` sebagai parameter**,
   bukan konstanta. Sumber punya default (`SAFETY_RULE_SIGNATURES`) yang dipakai
   bila field tidak diberikan; di Rust `&[&str]` kosong berarti "tidak ada yang
   diganti", sedangkan daftar default adalah konstanta terpisah yang diekspor.
3. **`changed` dan "blok dibuang" adalah dua hal berbeda**, persis seperti
   sumber: memetakan `content` array selalu menyalin lalu memfilter blok yang
   teksnya kosong, jadi blok kosong **dibuang tanpa** menyalakan `changed`.
   Terukur di JS: `[{type:"text",text:""},{type:"text",text:"keep"}]` → blok
   pertama hilang, tapi fungsi mengembalikan `false`.

**Bug yang ditangkap sweep diferensial (bukan unit test).** Pada blok Claude,
sumber memakai `!b.cache_control` — **nilai**, bukan keberadaan key. Port awal
memakai `contains_key`, sehingga `cache_control: null` mempertahankan blok yang
teksnya sudah kosong. Kasus `{"system":[{"type":"text","text":"","cache_control":null}]}`
menghasilkan `{}` di JS dan blok utuh di Rust. Diperbaiki ke uji truthiness;
unit test baru mengunci kasus itu.

**Batasan pengujian yang jujur.** Daftar `signatures: []` eksplisit tidak bisa
dibedakan dari "field tidak diberikan" lewat kanal JSON (JS memberi default pada
nilai falsy). Crosscheck memakai daftar tak-cocok untuk kasus itu; perilaku
`[]` yang sebenarnya dikunci oleh unit test crate yang memanggil fungsi langsung.
Ini celah kecil di bukti, bukan di port.

**Bukti.** `tests/compat/rtk-system-inject-crosscheck.mjs` naik dari 60 body
menjadi 60 body + 30 kasus REA (strip + replacement + signatures kustom + semua
format) + 3 kasus `applyReaAllow` + 5 pembungkus — PASS. Sweep diferensial
sementara (dihapus): 400 body acak × 6 seed = 2400 kasus, 0 menyimpang setelah
perbaikan `cache_control`. Workspace: 56 suite `test result: ok`,
`clippy -D warnings` bersih.

---

## ADR-051 — `claude-cloak-core`: entropi disuntik, dan dua quirk UUID yang harus direplikasi

**Konteks.** `open-sse/utils/claudeCloaking.js` (240 LOC) membentuk trafik
Claude OAuth: tool klien diberi sufiks `_ide`, 20 nama tool Claude Code
ditambahkan sebagai decoy "unavailable", dan sufiks dilepas lagi dari respons.
Pemanggilnya ada tiga jalur nyata — `executors/default.js`,
`translator/formats/claude.js` (`applyCloaking`), dan `translator/index.js`
(`cloak`/`decloak` di kedua arah streaming).

**Keputusan.**

1. **Crate sendiri (`claude-cloak-core`)**, bukan modul di `utils-core`: ia
   butuh konstanta blok Claude (adalah `schema-translator`, yang `utils-core`
   tidak impor) dan `sha2`. Menuangkannya ke `utils-core` akan membuat crate
   utilitas umum bergantung pada konstanta translator.
2. **Semua entropi disuntik** (ADR-008 butir 5): `build_hash` untuk
   `randomBytes(2)`, `FakeUserIdEntropy`/`CloakingEntropy` untuk
   `randomBytes(32)`/`randomUUID()`, dan `cli_version` untuk
   `getClaudeCliVersion()` (yang sudah diport dengan nilai dipatok). Tidak ada
   pembacaan env atau RNG di dalam crate.
3. **`CC_DEFAULT_TOOLS` + `CC_DECOY_TOOLS` disalin sebagai dua literal** (20
   nama, daftar decoy dibangun dari daftar yang sama). Ini bukan "tabel besar"
   yang wajib digenerate: 20 string pendek, dan generator akan menambah
   dependensi Node untuk data yang bisa dibaca dalam satu layar. Crosscheck
   membandingkan daftar hasil akhirnya, jadi drift tetap tertangkap.
4. **`toolNameMap` dikembalikan sebagai `Vec<(String, String)>`, bukan map
   hash.** Urutan sisipan `Map` JS adalah yang dibaca pemanggil, dan `Map.set`
   pada nama yang sama **menimpa**, bukan menambah entri kedua.

**Bug yang ditangkap crosscheck/sweep (bukan tebakan).**

| # | Perilaku sumber | Implementasi awal |
|---|---|---|
| 1 | `"4" + h.slice(13,16)` — karakter indeks **12** hilang; varian = nibble `parseInt(h[16],16) & 0x3 \| 0x8` | saya menyalin indeks 12 dan memakai varian byte-wide → UUID 37 karakter |
| 2 | `tools` bertipe **string** diiterasi per karakter; tiap karakter jadi `{ "0": "n", name: "undefined_ide" }` | saya menolak non-array |
| 3 | tool tanpa `name` → `suffix(undefined)` = `"undefined_ide"`, dan `clientToolNames` menyimpan `undefined` sehingga `tool_choice` tanpa nama ikut dicocokkan | saya memakai `""` |
| 4 | tool duplikat menimpa entri `Map` | saya mendorong dua entri |
| 5 | `tool_use` tanpa `name` tetap ditulis `"undefined_ide"` | saya melewatinya |

Kelima kasus ini hanya muncul pada input yang tidak lazim, tetapi semuanya
observable; dua di antaranya (1 dan 4) bahkan muncul di jalur produksi untuk
konfigurasi yang sah.

**Deviasi eksplisit.** `cloakClaudeTools` pada `messages` non-array (objek atau
string) **melempar** di JS; jalur itu tidak direplikasi dan tidak masuk korpus —
pemanggil selalu memberi array atau tidak memberi key.

**Bukti.** `tests/compat/claude-cloak-crosscheck.mjs`: 12 input session-id, 10
body cloak (termasuk `tools` string dan tool tanpa nama), 4 body decloak, 8
chunk streaming, 9 `applyCloaking` — PASS. Dua field volatil di
`applyCloaking` (build hash di header billing, dan blob `metadata.user_id` yang
memang acak di sumber) dinormalisasi di kedua sisi; sisanya dibandingkan
literal. Sweep diferensial sementara (dihapus): 500 body acak × 5 seed = 2500
kasus, 0 menyimpang setelah lima perbaikan di atas. Workspace: 58 suite
`test result: ok`, `clippy -D warnings` bersih.

---

## ADR-052 — `opencode-fingerprint-core`: gate upstream direplikasi, env disuntik

**Konteks.** `open-sse/utils/opencodeFingerprint.js` (511 LOC) membentuk body
agar lolos gerbang free-tier OpenCode: `tools[]` wajib memuat `read` dan `shell`
dengan deskripsi/parameter persis milik CLI, system prompt wajib memuat penanda
`<env>`, dan tool yang namanya mengandung `terminal` (case-insensitive) dijawab
429 apa pun isi body. Satu-satunya impor non-lokal adalah `node:os`/`node:path`
untuk tiga nilai (`tmpdir`, `cwd`, `platform`) — semuanya jadi parameter.

**Keputusan.**

1. **Crate sendiri** (`opencode-fingerprint-core`), bukan modul di
   `utils-core`: definisi tool-nya milik domain ini dan crate ini tidak perlu
   `regex` (substring `terminal` cukup dengan `to_lowercase().contains`).
2. **Definisi tool digenerate** (`tests/compat/gen-opencode-fingerprint.mjs` →
   `src/definitions_generated.rs`), sesuai ADR-009 butir 3: dua deskripsi prosa
   panjang yang dibandingkan upstream byte-per-byte tidak boleh diketik ulang.
   Generator punya `--check` (exit 1 bila melenceng).
3. **`WeakMap` → peta yang dikembalikan.** Sumber menyimpan `body → Map` di
   `WeakMap` dan `takeRenamedToolNames(body)` mengambilnya kembali. Rust tidak
   punya identitas objek untuk `Value`, jadi `apply_fingerprint_tools`
   **mengembalikan** `RenameMap` dan pemanggil memegangnya selama request. Ini
   pemetaan yang sama dengan `toolNameMap` di `claudeCloakTools` (ADR-051), jadi
   tidak ada konsep baru.
4. **Nama via `undefined`.** Tool tanpa nama menjadi `"undefined"` (sufiks
   `_client` atau alias `read_client`), sama seperti ADR-051 — perilaku JS yang
   terukur, bukan pelonggaran.

**Temuan proses yang perlu dicatat.**

- Generator gagal dulu karena crate baru belum punya `src/lib.rs`, sehingga
  `cargo metadata` gagal dan `cargo fmt` (dipakai `formatRust`) ikut gagal.
  Pesannya menunjuk ke toolchain, bukan ke manifest — menyesatkan. Perbaikan:
  buat `lib.rs` dulu, baru generate.
- `appendSystemText` privat dan selalu menyisipkan prompt `<env>` yang dibangun
  dari `cwd` saat modul diimpor, jadi tidak bisa dibandingkan langsung dari
  proses utama. Semua kasus yang bergantung env (`applyEnvFingerprint`,
  `applyFingerprintTools`) dijalankan di child dengan `cwd` dipatok, dan hasilnya
  dibandingkan utuh; `appendSystemText` tidak diuji terpisah karena selalu
  tercakup lewat dua fungsi itu.
- Crosscheck diuji dengan mutasi sengaja (`GATED_TOOL_ALIAS` → `run_commandX`):
  gagal 3 kasus, lalu hijau setelah dipulihkan. Harness-nya peka, bukan kosong.

**Bukti.** `tests/compat/opencode-fingerprint-crosscheck.mjs`: 8 `fingerprintToolKey`,
10 `conceal` (termasuk tool duplikat, campuran bentuk chat/flat, dan
`function` non-objek), 5 `append` × dua bentuk, 6 `tool_choice`, 3 riwayat,
16 `applyEnvFingerprint`, 8 `applyFingerprintTools`, 12 `restoreToolNames` —
PASS. Crate: 13 unit test. Workspace: 60 suite `test result: ok`,
`clippy -D warnings` bersih, generator `--check` bersih.

---

## ADR-053 — `adjustMaxTokens`: nilai dikembalikan apa adanya, tipe JS dipertahankan

**Konteks.** `open-sse/translator/formats/maxTokens.js` (33 LOC) dipakai enam
translator request. Dependensinya hanya `DEFAULT_MAX_TOKENS`/`DEFAULT_MIN_TOKENS`,
yang sudah ada di `config-core::defaults`. Ia sempat terlewat: empat helper
translator lainnya (`collapseTextParts`, `stripAnthropicBillingHeader`,
`budgetToEffort`, `parseDataURI`) sudah diport, jadi ini satu-satunya lubang di
lapisan itu.

**Keputusan.**

1. **Modul di `schema-translator`**, bukan crate sendiri: 33 LOC dan satu
   fungsi. `schema-translator` mendapat dependensi baru ke `config-core`, arah
   yang sah (config-core tidak bergantung pada apa pun di workspace).
2. **Kembaliannya `Value`, bukan `i64`.** Ini bukan kehati-hatian berlebih:
   `body.max_tokens || DEFAULT_MAX_TOKENS` mempertahankan nilai truthy apa
   adanya, dan JS hanya meng-coerce pada perbandingan. Untuk
   `{max_tokens: "5000"}` tanpa tools dan tanpa budget, tidak ada perbandingan
   yang pernah dievaluasi, jadi fungsinya mengembalikan **string** `"5000"`.
   Port `i64` mengembalikan `64000` dan crosscheck menangkapnya.
3. **Perbandingan memakai operan `Number(v)`.** `Number("abc")` adalah `NaN`,
   dan setiap perbandingan dengan `NaN` bernilai `false` — jadi string
   non-numerik juga lolos tanpa diubah, bahkan dengan `tools` yang seharusnya
   menaikkan floor. Terukur: `adjustMaxTokens({max_tokens:"abc", tools:[{}]})`
   → `"abc"`. Dua ekspektasi unit test saya sempat salah di sini dan diperbaiki
   dari hasil modul, bukan dari bacaan.
4. **Integer JSON untuk hasil bump.** `budget + 1024` dihitung sebagai `f64`;
   `Value::from(3024.0)` menyerialisasi `3024.0` sedangkan JS menulis `3024`.
   Helper `js_int` mengubahnya ke `i64` sebelum dibungkus.

**Catatan lingkungan.** Build sementara di `/tmp` (tmpfs 7.7 GB) kehabisan kuota
di tengah verifikasi: `cargo test` gagal, dan perintah `df`/`mkdir` sendiri ikut
gagal menulis output. Bukan kegagalan kode. Ruang dibebaskan dengan menghapus
`debug/deps`, `debug/build`, dan `debug/incremental` di
`/tmp/rt-target` (bukan `rust/target` milik repo), lalu build dijalankan ulang
dengan `CARGO_INCREMENTAL=0` dan output dialihkan ke berkas di dalam repo.
Tidak ada artefak sesi lain yang disentuh.

**Bukti.** `tests/compat/max-tokens-crosscheck.mjs`: 20 body × (default + dua
nilai ceiling) — PASS. Unit test crate: 11 untuk modul ini. Workspace: 60 suite
`test result: ok`, `cargo fmt --check` bersih, `clippy --workspace -D warnings`
bersih.

---

## ADR-054 — Bagian murni `concerns/image.js`: empat fungsi, satu gerbang SSRF

**Konteks.** Enam translator request mengimpor `concerns/image.js`, dan
`prefetch.js` menunggu `fetchImageAsBase64` darinya. Modul itu mencampur dua
hal: empat fungsi murni (`encodeDataUri`, `parseDataUri`, `isPrivateIp`,
`detectImageMime`) dan satu jalur I/O (`fetchImageAsBase64` + `resolvePinnedIps`
lewat `node:dns`/`undici`). Kontraknya memang dapat dipisah, jadi bagian murni
diport dan jalur I/O tetap di JS.

**Keputusan.**

1. **Modul `concerns::image` di `schema-translator`.** Tidak ada crate baru dan
   tidak ada `undici` di Rust. `IMAGE_SIGNATURES` dipakai ulang dari
   `config-core::media`, bukan disalin (ADR-009 semangat yang sama: satu tabel,
   satu tempat).
2. **`isPrivateIp` diport apa adanya, termasuk keanehannya.** Ini predikat
   keamanan, jadi *setiap* cabang harus sama, bukan "lebih benar":
   - string kosong → privat;
   - string non-IPv4 yang **mengandung `:`** → **tidak** privat (pilihan
     eksplisit sumber; IPv6 nyata seperti `2001:4860::8888` memang lolos);
   - string rusak tanpa `:` → privat;
   - `parseInt` per komponen, sehingga `" 12abc"` → 12 dan `"1.2.3.4x"` → 4.
   Crosscheck membandingkan 42 alamat, termasuk batas tiap rentang
   (`172.15/172.16/172.32`, `100.63/100.64/100.128`, `169.254/169.255`).
3. **`parseDataUri` memakai `[\s\S]+`.** Payload boleh memuat newline, mime
   harus non-kosong dan berhenti di `;` pertama, dan segmen kedua harus persis
   `base64`. `"data:a/b;param;base64,xx"` → `null`, bukan mime `a/b`.
4. **`detectImageMime` butuh fourcc WEBP.** `RIFF` saja tidak cukup; byte 8..11
   harus `WEBP`, dan buffer di bawah 12 byte ditolak meski `RIFF` cocok.

**Cara menguji fungsi privat.** `isPrivateIp` dan `detectImageMime` tidak
diekspor. Crosscheck membaca teks sumber asli, menambahkan satu baris
`export { isPrivateIp, detectImageMime };`, menulis salinan sebagai
`.image-shadow.mjs` **di sebelah sumber** (harus di dalam repo agar `undici`
resolve), mengimpornya, lalu menghapusnya di `finally`. Yang dijalankan tetap
kode sumber repo, bukan re-implementasi; tidak ada berkas repo yang diubah.

**Bukti.** `tests/compat/image-pure-crosscheck.mjs`: 3 `encodeDataUri` + 14
`parseDataUri` + 42 `isPrivateIp` + 11 `detectImageMime` — PASS. Unit test
crate: 12. Workspace 60 suite `test result: ok`; `cargo fmt --check` dan
`clippy --workspace -D warnings` bersih.

**Yang masih terblokir setelah ini.** `fetchImageAsBase64` (butuh DNS + HTTP,
Fase 5), lalu `prefetch.js` di atasnya. `sessionManager.js` dan
`kiroSessionReplay.js` tetap utuh; keduanya keadaan/IO, bukan fungsi murni yang
bisa dipisah dengan cara yang sama.

---

## ADR-055 — `fetchImageAsBase64`: urutan validasi diport, transport jadi parameter

**Konteks.** `fetchImageAsBase64` membuka `prefetch.js` dan dipakai
`executors/codex.js`. Ia adalah **urutan** pemeriksaan keamanan mengelilingi
satu panggilan jaringan: skema → parse URL → resolve DNS (semua record harus
publik) → pin koneksi ke alamat pertama → `redirect: "manual"` → baca streaming
dengan cap byte → verifikasi magic byte → base64.

**Keputusan.**

1. **Tidak ada klien HTTP di crate ini.** `reqwest`/`tokio` belum ada di
   dependency workspace, dan menambahkannya demi satu call-site memasukkan
   runtime async ke crate yang sekarang murni. Sebagai gantinya, fungsi menjadi
   `fetch_image_as_base64<T: ImageTransport>`: transport adalah parameter, dan
   seluruh urutan validasi tetap di Rust.
2. **Kontrak keamanan dinyatakan di tipe, bukan di komentar.** `plan_fetch`
   menghasilkan `FetchRequest` yang membawa `pinned: Option<PinnedAddress>` dan
   `follow_redirects: false` secara eksplisit. Transport tidak bisa diminta
   melakukan fetch tanpa pin atau dengan redirect diikuti, karena itu bukan
   bentuk yang bisa dibangun fungsi ini.
3. **`resolvePinnedIps` tidak diport.** Ia butuh DNS. Pemanggil Rust
   menyerahkan hasilnya (`Option<&[PinnedAddress]>`) — `None` untuk lookup yang
   melempar atau host terblokir, `Some([])` untuk lookup tanpa record. Keduanya
   ditolak, persis seperti sumber.
4. **Urutan dan keanehan dipertahankan:**
   - host terblokir diperiksa **sebelum** resolve (terbukti: dengan `resolved =
     None`, `localhost` → `BlockedHost`, bukan `PrivateOrUnresolved`);
   - satu record privat meracuni seluruh host (melawan trik multi-A);
   - cap byte **inklusif**: body tepat `max_bytes` diterima, `max_bytes + 1`
     ditolak — dan pembacaan mengakumulasi dulu, memeriksa sesudah, sama seperti
     sumber;
   - payload yang bukan gambar dikenali dari magic byte, bukan dari header;
   - redirect/non-2xx adalah kegagalan transport, bukan hop yang diikuti.
5. **`base64_encode` lokal, bukan crate `base64`.** Satu fungsi 20 baris
   menghindari dependensi baru; alfabet standar + padding, diuji terhadap
   `Buffer.toString("base64")`.

**Bukti.** `tests/compat/image-fetch-crosscheck.mjs`: 17 kasus. Sisi JS
menjalankan **modul asli** di child dengan `node:dns/promises` dan `fetch`
diganti stub deterministik (resolver menjawab/melempar, respons 200/302/throw,
body kosong/bukan gambar/tepat cap/lebih cap, potongan baca 3–4 byte); sisi Rust
menjalankan `ImageTransport` yang mengembalikan byte yang sama. PASS. Uji mutasi:
mengubah `>` menjadi `>=` pada cek cap menggagalkan tepat satu kasus, lalu hijau
lagi setelah dipulihkan — harness-nya peka pada batas yang paling mudah salah.
Unit test crate: 12 untuk modul ini. Workspace 60 suite `test result: ok`,
`fmt --check` dan `clippy -D warnings` bersih.

**Yang masih terblokir.** `prefetch.js` kini hanya menunggu `fetchImageAsBase64`
yang bisa di-`await` — di Rust itu berarti transport `reqwest` (Fase 5) atau
menjalankan jalur ini lewat JS sampai lift. Tidak ada DNS/HTTP yang diport di
sini.

---

## ADR-056 — `compressMessages`: pemanggil bersama RTK, bukan transport

**Konteks.** Setelah ADR-055, pertanyaannya adalah apakah transport DNS/HTTP
boleh diangkat ke Rust. Jawabannya **belum**: `MIGRATION_PLAN.md` menempatkan
`undici→reqwest` sebagai pemetaan dependensi (Fase 4), dan §8 Fase 1–3 tidak
memuat klien HTTP. Menambahkan `reqwest`+`tokio` sekarang hanya untuk
`prefetch.js` akan memasukkan runtime async ke workspace yang seluruhnya masih
sinkron dan murni.

**Unit yang diambil sebagai gantinya.** `open-sse/rtk/index.js` —
`compressMessages` + `formatRtkLog`. Ini pemanggil bersama RTK: satu-satunya
konsumen `autodetect`/`safeApply`/filter, dipakai `chatCore.js` dua kali. Tanpa
port ini, dua belas filter sudah ada tetapi tidak ada yang memanggilnya.

**Keputusan.**

1. **`bytesBefore`/`bytesAfter` dalam unit UTF-16**, bukan byte UTF-8.
   `text.length` di JS adalah jumlah code unit UTF-16 dan `saved` diturunkan
   dari dua angka itu; `str::len()` akan melaporkan angka berbeda untuk teks
   non-ASCII. `char::len_utf16` membuat emoji terhitung 2, seperti JS.
2. **`is_error === true` adalah perbandingan ketat.** `"true"` (string) tetap
   dikompresi; hanya boolean `true` yang dilewati. Sama untuk `status === "error"`
   di jalur Kiro.
3. **Dua pengaman dipertahankan:** keluaran kosong atau **tidak lebih pendek**
   (`>=`) membatalkan kompresi field itu, dan hit tidak dicatat.
4. **Semantik `null` dipertahankan.** `None` untuk `enabled` falsy, body bukan
   objek, atau tanpa `messages`/`input`; `Some(stats kosong)` ketika body valid
   tetapi tidak ada yang perlu dikompres.
5. **`formatRtkLog` memakai urutan kemunculan pertama** untuk daftar filter
   (`Set` di JS), dan `0` mentah ketika `bytesBefore` nol.

**Perubahan dependensi.** `serde_json` di `rtk-filters-core` naik dari
`dev-dependencies` ke `dependencies`, karena `compress` menerima dan menulis
`serde_json::Value`.

**Bukti.** `tests/compat/rtk-filters-crosscheck.mjs` bertambah 16 kasus
`compress` (empat bentuk body, jalur Kiro dengan `status: "error"`, `is_error`
boolean vs string, teks kecil, body tanpa `messages`, teks ber-emoji, dan teks
di atas `RAW_CAP`) plus `enabled = false`, membandingkan **stats, baris log, dan
body hasil mutasi**. PASS. Unit test crate: 10 untuk modul ini (81 total).
Workspace 60 suite `test result: ok`, `fmt --check` dan `clippy -D warnings`
bersih.

**Blocker tersisa (konkret).** Transport DNS/HTTP (`reqwest` + `tokio`, Fase 4)
→ lalu `prefetch.js` dan `fetchImageAsBase64` async. `chatCore` (Fase 6) —
satu-satunya pemanggil `compressMessages` — juga belum bisa diport sebelum itu.

---

## ADR-057 — Sisa `streamHelpers.js`: line parser, tool-call id, error frame

**Konteks.** ADR-046 memport separuh `streamHelpers.js` (`formatSSE`) dan
meninggalkan `parseSSELine`, `hasValuableContent`, `ensureStreamToolCallIds`,
`fixInvalidId`, `buildStreamErrorBytes`. Alasannya waktu itu: `buildStreamErrorBytes`
butuh `buildErrorBody` (belum dipakai crate lain) dan sisanya dinilai "stream
state, Fase 5". Setelah ADR-056 ternyata tidak ada yang tertinggal yang benar-benar
terblokir: `error-core` sudah ada, `fallbackToolCallId` hanya butuh jam, dan
`ensureStreamToolCallIds` adalah `Map` in-memory, bukan I/O.

**Mengapa unit ini, bukan yang lain.** Ia satu-satunya modul tersisa di
`open-sse/utils/` + `translator/concerns/` yang **semua** dependensinya sudah
diport. Ia juga pemanggil bersama dengan lima konsumen produksi
(`translator/index.js`, `utils/stream.js`, `chatCore/streamingHandler.js`,
`services/emptyFailover.js`, executor `default`/`github`), sehingga memportnya
membuka jalur stream untuk Fase 5. Kandidat lain yang sekilas mudah
(`modality.js`, `paramSupport.js`) justru **lebih** terblokir: keduanya impor
`providers/capabilities.js`, yang masuk Fase 4 (ADR-009).

**Keputusan.**

1. **`stream_lines` modul di crate yang sama**, bukan crate baru: `formatSSE`
   dan `buildStreamErrorBytes` saling memanggil, dan `SSE_DONE` sudah ada di sini.
   Crate baru akan membuat siklus atau duplikasi string.
2. **`fallbackToolCallId` dipindah ke tempat asalnya**, `tool-call-core`, dengan
   jam disuntik (`now_ms`) — pola yang sama dengan `unavailableResponse`
   (ADR-012) dan `openAICompletionToClaudeMessage` (ADR-046). Ini memperbarui
   catatan ADR-043 ("clock injection is a separate decision"): keputusannya
   adalah menyuntik jam.
3. **`buildStreamErrorBytes` mengembalikan `String`.** JS mengembalikan
   `Uint8Array`; pemanggil Rust yang memiliki buffer byte, sama seperti
   `formatSSE` (ADR-046) dan dua fungsi `responsesStreamHelpers`.
4. **Urutan kunci frame error dipertahankan**: `type` dulu lalu `error` untuk
   Claude; `error` saja untuk format lain. `error` diambil dari
   `buildErrorBody`, bukan dibentuk ulang.
5. **`ensureStreamToolCallIds` menerima state eksplisit.** `StreamToolCallIds`
   mereplikasi `Map` ber-key `tc.index` (perbandingan nilai JSON, bukan
   referensi). Deviasi kecil: elemen array di dalam `tool_calls` dilewati — di JS
   ia menerima properti `id` yang tidak pernah muncul di `JSON.stringify` dan
   tetap melaporkan `changed = true`; perilaku itu tidak bisa diamati klien.
6. **`base36` untuk `Date.now().toString(36)`** ditulis lokal (12 baris) alih-alih
   menambah dependensi. Vektor uji dari `node -e '(1700000000000).toString(36)'`
   → `loyw3v28`.
7. **`js_trim` disalin lokal** (set WhiteSpace + LineTerminator JS, termasuk
   `U+FEFF`), mengikuti aturan "satu helper tidak layak satu crate" dari
   ADR-008 butir 1. `key_access_core::js_trim` akan menambah edge dependensi ke
   crate DB/keamanan hanya untuk memangkas spasi SSE.
8. **Pesan `[WARN]` konsol tidak diport.** Ia menulis ke stdout, bukan ke
   stream; bukan kontrak yang bisa diamati klien.

**Bug parity yang tertangkap oracle.** Versi pertama `fix_invalid_id`
memperlakukan `id: ""` sebagai "terlalu pendek" dan menulis ulang menjadi
`chatcmpl-…`. JS menulis `if (parsed.id && (…))`, jadi string kosong **falsy**
dan tidak disentuh. Kasus `fixInvalidId changed 6 / result 6` di crosscheck
menangkapnya; perbaikannya satu guard `if !s.is_empty()`.

**Bukti.** `tests/compat/sse-framing-crosscheck.mjs` bertambah 22 kasus
`parseSSELine` (NDJSON Ollama, `data:` dengan/tanpa spasi, `[DONE]`, `null`
literal, JSON terpotong, escape surrogate), 24 `hasValuableContent` (cabang
OpenAI/Claude/Ollama), 8 langkah skrip `ensureStreamToolCallIds` dengan satu
`Map` bersama (id dipertahankan, index baru di-mint, lalu dipakai ulang), 19
kasus `fixInvalidId` (termasuk non-objek dan emoji), 9 `fallbackToolCallId`
(`undefined`/`null`/angka/string/array), dan 7 `buildStreamErrorBytes` (Claude
vs OpenAI vs Ollama, `null` dan `""` sebagai pesan). Semua membandingkan string
utuh. PASS.

`tests/compat/tool-call-crosscheck.mjs` juga diperbarui: penjaga jumlah
`pub fn` naik 5 → 6 dan pesan cakupannya tidak lagi menyebut
`fallbackToolCallId` sebagai belum diport.

Workspace: 60 suite `test result: ok`, `cargo fmt --check` dan
`clippy -D warnings` bersih. Tidak ada perubahan pada `src/` atau `open-sse/`.

**Blocker tersisa (konkret).** Konsumen yang memanggil fungsi-fungsi ini
(`utils/stream.js`, `chatCore/streamingHandler.js`) baru bisa diport setelah
`chatCore` (Fase 6) dan transport `reqwest` (Fase 4). `hasValuableContent`
mengembalikan `bool` di Rust sedangkan JS mengembalikan operand itu sendiri;
semua pemanggil memakainya sebagai kondisi, jadi tidak ada perilaku yang hilang.

---

## ADR-058 — `usageTracking.js`: satu modul, dua crate yang sudah ada

**Konteks.** Setelah ADR-057, `open-sse/utils/usageTracking.js` adalah modul
berikutnya yang seluruh dependensinya sudah ada: hanya `FORMATS` dan
aritmetika. Ia dipakai empat tempat produksi (`utils/stream.js`,
`chatCore/nonStreamingHandler.js`, `chatCore/requestDetail.js`,
`executors/cursor.js`) dan menjadi sumber angka usage yang masuk DB, jadi
selisih satu token pun terlihat di dashboard.

**Keputusan.**

1. **Masuk `usage-core`, bukan crate baru.** Crate itu sudah memegang
   `buildUsage` dari klaster yang sama; `tracking` adalah modul keduanya.
2. **`undefined` adalah kunci yang tidak ada, `null` adalah nilai.** Ini
   perbedaan yang menentukan: `normalizeUsage` melewati keduanya
   (`value == null`), tetapi `filterUsageForFormat` mempertahankan `null` dan
   `addBufferToUsage` menambahkan buffer ke `null` (`null + 2000` = `2000`).
   Extractor membangun raw object lewat `raw_usage(vec![(key, Option<Value>)])`
   sehingga `None` benar-benar absen, bukan `Value::Null`.
3. **Aritmetika `+` JS direplikasi.** `addBufferToUsage` melakukan
   `result.prompt_tokens += 2000`; dengan `prompt_tokens: "5"` hasilnya string
   `"52000"`, bukan angka. `js_add` menangani angka+angka, `null`, boolean, dan
   jatuh ke konkatenasi string (`primitive_string`) untuk sisanya.
4. **Total dihitung dari nilai yang sudah dibuffer.** Ini bug yang tertangkap
   unit test sendiri: `{prompt_tokens: 10, completion_tokens: 5}` harus menjadi
   total `2015`, karena sumber membaca `result.prompt_tokens` setelah `+= 2000`.
   Versi pertama menghitung `10 + 5`.
5. **Array diperlakukan sebagai objek** di dua tempat: `addBufferToUsage([1,2])`
   di-spread JS menjadi `{"0":1,"1":2}` (direplikasi sebagai objek ber-indeks),
   dan `estimateInputTokens([])` menghitung `JSON.stringify([])` = 2 karakter,
   bukan `0`. Keduanya tertangkap crosscheck, bukan asumsi.
6. **`estimateInputTokens` memakai panjang UTF-16** dari `js_json_stringify`,
   bukan `str::len()`: `JSON.stringify({s:"😀"})` panjangnya 10 unit → 3 token.
7. **`logUsage` dan `COLORS` tidak diport.** `logUsage` adalah `console.log` di
   balik `LOG_USAGE_VERBOSE`; tidak ada yang sampai ke klien.

**Bukti.** `tests/compat/usage-tracking-crosscheck.mjs` (baru): 10
`addBufferToUsage`, 11 `normalizeUsage`, 11 `canonicalizeUsage`, 8
`hasValidUsage`, 20 `extractUsage` (Claude start/delta, Responses, OpenAI,
DeepSeek `prompt_cache_hit_tokens`, Gemini termasuk bentuk `response.usageMetadata`,
Ollama, dan input yang harus `null`), 9 `mergeUsage`, 8 blok estimasi
(masing-masing 4 pembanding), 10 `filterUsageForFormat` — **111/111 cocok**.
`tests/compat/usage-crosscheck.mjs` lama tetap 452/452. Emitter Rust diperluas
di `usage-core/examples/emit.rs`. Unit test crate ini 15 (bertambah 5).

**Blocker tersisa.** Tidak ada yang baru: pemanggil (`stream.js`, handler
chatCore) tetap menunggu Fase 5/6.

---

## ADR-059 — `paramSupport.js`: tabel aturan, dan `delete` yang menggeser kunci

**Konteks.** `stripUnsupportedParams` membuang/mengganti nama parameter yang
ditolak provider tertentu, dan menjepit `max_tokens` ke plafon model. Ia
dipanggil oleh `executors/default.js` dan `executors/github.js` — dua executor
yang dipakai sebagian besar provider OpenAI-compatible — sehingga memportnya
adalah prasyarat langsung executor `default` (Fase 4) tanpa menyentuh transport.

Sebelumnya diperkirakan terblokir oleh `providers/capabilities.js` (catatan
ADR-056). Ternyata `schema-translator` **sudah** bergantung pada `config-core`,
yang memuat `resolve_capabilities`; jadi tidak ada dependensi baru selain
`regex` (sudah ada di workspace).

**Keputusan.**

1. **`STRIP_RULES` menjadi tabel Rust** yang urutannya identik dengan sumber,
   bukan rantai `if`. Urutan adalah semantik: aturan pertama yang menghapus
   membuat aturan berikutnya melihat `undefined`.
2. **Dua jenis matcher**: regex case-insensitive (via `LazyLock<Regex>`) dan
   satu predikat `claude`-kecuali-`opus/sonnet 4.6` yang ditulis sebagai regex
   gabungan. Vektor `claude-SONNET-4.6` memastikan case-insensitive.
3. **`getCapabilitiesForModel(provider, model)` → `resolve_capabilities(Some(provider), Some(model), None)`.**
   Katalog tidak dioper: `stripUnsupportedParams` tidak memberikannya, dan
   default-nya sama dengan jalur tanpa katalog.
4. **`delete` memakai `shift_remove`, bukan `remove`.** Ini bug nyata yang
   tertangkap crosscheck: `serde_json::Map::remove` adalah `swap_remove` di
   balik `preserve_order`, sehingga menghapus `reasoning` dari
   `{role, reasoning, keep}` memindahkan `keep` ke posisi `reasoning`. JS
   `delete` menggeser sisanya. Urutan kunci objek adalah urutan byte body HTTP,
   jadi perbedaannya terlihat di upstream. Semua penghapusan di modul ini lewat
   `js_delete`.
5. **Bug yang sama diperbaiki di `sse-framing-core`** (`cleanUsagePayload`
   menghapus `usage`/`perf_metrics`), walau tidak tertangkap crosscheck karena
   kasusnya hanya pernah menghapus kunci terakhir. Test regresi ditambahkan
   (`deleting_usage_keeps_the_remaining_key_order`), karena `formatSSE` membandingkan
   byte frame.
6. **`renameParams` mempertahankan nilai target yang sudah dikirim klien**
   (`max_completion_tokens: 5` menang atas `max_tokens: 10`), dan
   `renameMessageFields` menimpa hanya bila target absen, `null`, atau string
   kosong/spasi — persis syarat sumber.
7. **`clampNumber` hanya menjepit angka finite di atas plafon.** `"999999"`
   (string) dan `null` tidak disentuh.

**Bukti.** `tests/compat/param-support-crosscheck.mjs` (baru): 21
provider/model/body, termasuk kasus `nvidia` dengan enam bentuk pesan
(`reasoning` saja, target sudah terisi, target spasi, target `null`, pesan
`null`, `role` bukan assistant), flatten Cloudflare dengan blok non-teks,
plafon VolcEngine (min dari 262144 dan 32768), `opencode-go` regex `^deepseek`,
`openai` rename, dan provider kosong. **21/21 cocok**, membandingkan body utuh
termasuk urutan kunci. Unit test crate: 7 untuk modul ini (109 total di crate
`schema-translator`).

**Skipped.** Tidak ada; seluruh modul diport.

**Blocker tersisa.** Executor `default.js`/`github.js` (Fase 4) — pemanggil
kedua fungsi ini — menunggu transport `reqwest`.

---

## ADR-060 — `sessionManager.js`: state jadi nilai, jam dan uuid disuntik

**Konteks.** `open-sse/utils/sessionManager.js` menyimpan tiga `Map` di scope
modul (`runtimeSessionStore`, `assistantSessionStore`, `continuationStore`) dan
mengosongkannya lewat dua `setInterval(...).unref()`. Penggunanya luas
(8 executor, `translator/index.js`, tiga translator request, dan
`src/sse/handlers/chat.js`), dan nilainya masuk ke header upstream sebagai kunci
prompt-cache — jadi stabilitas dan bentuknya adalah kontrak.

**Keputusan.**

1. **`SessionStore` adalah nilai, bukan `static`.** Pemanggil memilikinya, jadi
   test, guard multiple-instance, dan shutdown tidak berbagi state global. Tiga
   map mereplikasi `Map` JS secara berurutan (`Vec<(String, StoredId)>`), karena
   eviksi memakai `keys().next().value` — **urutan penyisipan**, bukan LRU.
2. **Timer jadi `sweep_expired(now_ms)`.** Sumber menjalankan
   `setInterval(..., 30 menit).unref()`; Rust tidak membuat timer sendiri.
   `SESSION_TTL_MS`/`SESSION_CLEANUP_INTERVAL_MS` diekspor supaya pemanggil
   memakai angka yang sama.
3. **Jam dan `crypto.randomUUID()` disuntik** (`now_ms`, `uuid: &str`), pola yang
   sama dengan `claude-cloak-core` (ADR-051) dan `unavailableResponse`
   (ADR-012). Alasan konkret: `generateBinaryStyleId` **menggabungkan** uuid dan
   jam menjadi satu string, jadi id yang deterministik hanya bisa diuji kalau
   keduanya bisa dikendalikan.
4. **`headerValue` hanya membaca kunci persis dan versi lowercase-nya.** Sumber
   menulis `headers[key] ?? headers[key.toLowerCase()]`; kedua literal sudah
   lowercase, jadi header berhuruf campuran (`X-Session-Id`) **tidak** ditemukan
   dan sumber berikutnya menang. Vektor ini sempat salah di unit test dan
   diperbaiki dari oracle (bukan sebaliknya).
5. **`assistantTextSessionId` dijaga threshold 50 unit UTF-16**, dan cap 50
   diperiksa **setelah** tiap pesan, sehingga satu pesan 80 karakter
   menghasilkan 80 karakter (tidak dipotong). Hash `sha16` dihitung dari
   `scope:text.slice(0,50)`.
6. **`toNumericSessionId` memakai `readBigUInt64BE(0) & 0x7fff…`**, diformat dari
   `u64` (hasilnya bisa mencapai `i64::MAX`). Vektor `"abc"` dan `"😀"` direkam
   dari Node.
7. **`continuationStore` melakukan LRU re-insert pada hit** (`delete` lalu `set`
   di JS): entri yang dipakai pindah ke belakang, jadi eviksi kapasitas
   berikutnya mengambil entri lain. Direplikasi dengan `remove` + `push`.

**Bukti.** `tests/compat/session-manager-crosscheck.mjs` (baru): 16 kasus
`extractClientSessionId` (lewat `resolveSessionIdentity`, karena helper-nya
privat), 5 bentuk akumulasi teks assistant yang dibedakan lewat
"id sama lintas `connectionId`" (bukti cabang hash aktif, karena `sha16` hanya
memakai teks+scope), 8 langkah skrip identitas dengan satu store, 5
`resolveContinuationId`, 6 `toNumericSessionId`, `generateBinaryStyleId`, dan
batas kapasitas 1000 — **55/55 cocok**. `crypto.randomUUID` dan `Date.now`
di-stub ke konstanta yang sama di kedua sisi. Utils-crosscheck lama tetap PASS.
Unit test crate: 9 baru (118 total di `utils-core`).

**Skipped.** `clearSessionStore` tetap ada; sweep TTL tidak dioracle-kan karena
timer-nya privat di sumber, jadi dibuktikan oleh unit test Rust
(`ttl_sweep_drops_stale_entries`).

---

## ADR-061 — `geminiLongDecode.js`: bagian murni, loop hop ditunda

**Konteks.** `continueGeminiJson`/`continueGeminiStream` menjalankan loop hop
HTTP (`fetch`, `Response`, `ReadableStream`) — transport Fase 4. Tetapi tiga
ekspor lain murni dan dipakai di jalur yang sama: `supportsGeminiLongDecode`,
`wantsGeminiLongDecode`, dan `addGeminiUsage`. Keduanya dipakai
`executors/default.js` dan `executors/antigravity.js`.

**Keputusan.**

1. **Hanya bagian murni yang diport.** Loop hop tidak diport dan tidak dipalsukan;
   dokumen modul mencatat kebijakannya (`MAX_HOPS`, `MAX_TOKENS` pada hop gagal,
   penjumlahan usage) agar port transport nanti tidak menebak.
2. **`wantsGeminiLongDecode` memakai `Number(...)` ECMAScript**, bukan
   `as_f64()`: `"70000"` (string) lolos, `"abc"` → `NaN` → `false`. Ini butuh
   `js_to_number`, yang sampai sekarang hanya ada privat di `usage-core`;
   salinannya ditaruh di `session_manager` (crate `utils-core` yang sama) dengan
   komentar asal-usulnya. `ToNumber` identik, jadi tidak ada aturan ganda.
3. **`addGeminiUsage` menjumlahkan hanya angka finite dan mengganti sisanya.**
   Angka di akumulator yang bukan angka memulai ulang dari `0` (persis
   `typeof out[key] === "number" ? out[key] : 0`), dan `usage` non-objek
   mengembalikan `total` apa adanya.
4. **Konstanta diekspor** (`GEMINI_HOP_OUTPUT_TOKENS`,
   `GEMINI_LONG_DECODE_MAX_OUTPUT`, `GEMINI_FINISH_CONTINUATION`,
   `GEMINI_FINISH_MAX_TOKENS`, `MAX_HOPS`) karena translator/executor perlu
   membandingkan `finishReason` dengan literal yang sama.

**Bukti.** `tests/compat/gemini-long-decode-crosscheck.mjs` (baru): 7 pasangan
`addGeminiUsage` (termasuk `null` di akumulator, string di update, `usage` nol),
8 `wantsGeminiLongDecode` (budget angka/string/NaN, di bawah dan di atas hop,
tanpa config), 3 `supportsGeminiLongDecode`, plus tiga konstanta —
**23/23 cocok**. Unit test crate: 3 baru.

**Blocker tersisa.** `continueGeminiJson`/`continueGeminiStream`/
`withGeminiLongDecode` menunggu transport `reqwest` (Fase 4); pemanggilnya
(`executors/default.js`, `antigravity.js`) juga.

---

## ADR-062 — `kiroSessionReplay.js`: state sebagai nilai, dan urutan mutasi

**Konteks.** Kiro mem-cache prefiks byte-stabil. `applyKiroSessionReplay`
membekukan `msg0` sebuah percakapan dan memutarnya ulang di turn berikutnya,
sementara konteks waktu yang volatil hanya masuk ke turn saat ini. Dipanggil
`translator/request/{claude,openai}-to-kiro.js` tepat sebelum request disusun,
jadi ia menentukan byte yang dikirim ke upstream — termasuk **urutan kunci**.

**Keputusan.**

1. **`KiroSessionStore` adalah nilai**, seperti `SessionStore` (ADR-060). Sumber
   menyimpan `sessionStartStore` di scope modul dan membersihkannya lewat
   `setInterval(...).unref()`; di Rust pemanggil memilikinya dan memanggil
   `sweep_expired`.
2. **Jam disuntik** dan hanya mengisi `lastUsed`; tidak ada bagian dari output
   yang bergantung padanya, jadi nilai output tetap deterministik.
3. **Replay hanya bila tiga kunci cocok**: percakapan ada, `modelId` sama, dan
   `systemPrompt` sama. Model atau system prompt berbeda me-re-freeze `msg0`
   dari history turn ini dan melaporkan `replayed: false`.
4. **Urutan mutasi dipertahankan.** `canReplaceSessionStart` mensyaratkan
   `firstUserIndex === 0` **dan** tanpa `toolResults`; selain itu start baru
   **disisipkan** di depan dan turn lama bergeser ke indeks 1. `history` kosong
   memakai pesan saat ini sebagai start sekaligus sebagai current message.
5. **`prefixUserMessage` memakai `content || ""`** lalu menyambung dengan
   `\n\n` hanya bila ada isi; `contentPrefix` kosong (falsy) melewati
   penyambungan sepenuhnya. Pesan tanpa `userInputMessage` mendapat
   `{ content: "" }`.
6. **`ensureHistoryModelIds` berjalan di akhir**, setelah pemutaran/penyisipan,
   jadi start yang diputar ulang ikut mendapat `modelId` yang hilang.
   `currentMessage` **tidak** melewati jalur itu — hanya `prefixUserMessage`.
7. **`conversationId` kosong/`undefined` tidak pernah disimpan**, sehingga
   panggilan berikutnya selalu dianggap turn pertama.

**Bukti.** `tests/compat/kiro-session-replay-crosscheck.mjs` (baru): 8 langkah
bersambung pada satu store — turn pertama, replay dengan `msg0` yang berubah,
model berbeda, system prompt berbeda, `toolResults` di indeks 0, history kosong,
tanpa `conversationId`, dan `modelId` yang sudah dikirim klien — masing-masing
membandingkan `history`, `currentMessage`, dan `replayed` utuh —
**16/16 cocok**. Unit test crate: 8 baru (126 total di `utils-core`).

**Skipped.** Ukuran store internal tidak diekspos JS, jadi tidak dioracle-kan;
efeknya teramati lewat `replayed` pada langkah berikutnya.

---

## ADR-063 — Ringkasan sesi: `utils-core` sebagai rumah tiga modul sesi

Setelah ADR-060/061/062, delapan modul di `open-sse/utils/` yang tersisa dapat
dikelompokkan berdasarkan dependensi nyata (bukan label fase):

| Modul | Dependensi yang belum ada | Fase |
|---|---|---|
| `stream.js`, `streamHandler.js`, `usageTracking.logUsage` | `ReadableStream`/`Response` | 5 |
| `bypassHandler.js` | `translateResponse`, `initState`, `detectFormat` | 5 |
| `claudeCloaking.js`, `requestLogger.js` | `fetch` npm, `fs` | 5/6 |
| `writableDataDir.js` | `fs`/`os`/`path` | 2 (bersama DB) |
| `cursorProtobuf.js` | `uuid` + `zlib` (framing biner) | 5c |
| `proxyFetch.js` | `undici`/TLS | 4 |

Tidak ada lagi unit murni di direktori itu yang belum diport. `utils-core`
sekarang memuat empat modul sesi (`session_manager`, `gemini_long_decode`,
`kiro_session_replay`, ditambah `claude_cli_version` dari ADR-010) yang berbagi
`js_to_number`, `js_trim`, dan eviksi ber-TTL; pemisahan crate tidak membeli
apa pun karena tidak ada satu pun dari mereka yang bergantung pada
`config-core`-nya sendiri selain lewat `resolve_capabilities`.

---

## ADR-064 — Crate `translator-openai-core`, dan pasangan Ollama

**Konteks.** `open-sse/translator/{request,response}/*` adalah unit berikutnya
yang membuka pemanggil produksi, tetapi tidak semuanya siap. Ada dua belas
berkas `request/` dan sepuluh `response/`; sebagian bergantung pada hal yang
belum ada (`thoughtSignatureStore`, `services/provider`, framing biner,
registry). Kriteria pemilihan di sini **dependensi nyata**, dicek per berkas
lewat `import`.

Pasangan Ollama (`request/openai-to-ollama.js` + `response/ollama-to-openai.js`)
lolos tanpa satu pun dependensi baru: `buildChunk`, `parseDataUri`,
`safeParseJSON`, `toOpenAIFinish`, `toOpenAIUsage`, `fallbackToolCallId`,
`ROLE.*`, `OPENAI_BLOCK.*` semuanya sudah diport. Ia juga satu-satunya upstream
non-SSE (NDJSON), jadi memportnya menutup satu kategori transport translator.

**Keputusan.**

1. **Crate baru `translator-openai-core`**, bukan tambahan ke
   `schema-translator`. `schema-translator` adalah lapisan konstanta + helper
   yang dipakai *oleh* translator; menaruh translator di sana membalik arah
   dependensi.
2. **`register(...)` tidak diport.** Registrasi adalah tabel engine
   (`open-sse/translator/index.js`), yaitu front door Fase 5. Yang diport adalah
   fungsi-fungsinya, yaitu kontrak sebenarnya.
3. **Jam disuntik** (`now_ms`), karena `ollamaToOpenAIResponse` memakai
   `Date.now()` untuk `chatcmpl-…` dan `created`.
4. **`state` adalah nilai** (`OllamaResponseState`), bukan objek bebas: id dan
   `created` dibekukan pada chunk pertama, jadi `state.model` adalah fallback
   model dan `accumulated_*`/`had_tool_calls` adalah state yang dibaca aturan
   `finish_reason`.
5. **`index: tc.function?.index ?? i` memakai nullish, bukan falsy.** `index: 0`
   dipertahankan; hanya `undefined`/`null` jatuh ke posisi array.
6. **`options` memakai `!== undefined`.** Vektor `temperature: null` tertangkap
   crosscheck: `null` **disalin** ke `options.temperature`, bukan dibuang.
7. **`normalizeContent` menggabung potongan teks dengan `"\n"`** dan membuang
   blok yang `text`-nya falsy sebelum join.

**Bukti.** `tests/compat/translator-ollama-crosscheck.mjs`: 7 request (termasuk
`messages` non-array, `options` dengan `null`, tool result tanpa pasangan,
`arguments` sebagai string/objek/tidak ada, image `data:` vs URL http vs kosong,
blok teks berangka) dan 13 langkah response + 5 body + 2 kasus state —
**25/25 cocok**, membandingkan objek utuh termasuk urutan kunci.

---

## ADR-065 — CommandCode: tiga bentuk kembalian, dan `throw` sebagai `Err`

**Konteks.** `commandCodeToOpenAIResponse` mengembalikan **tiga** bentuk berbeda:
`null` (tidak ada output), satu objek chunk (passthrough OpenAI), atau array
chunk. Ia juga `throw` pada event `error` supaya handler hilir menandai stream
gagal — bukan menulis konten palsu dengan `finish_reason: "stop"`.

**Keputusan.**

1. **`enum CommandCodeOutput { None, Single(Value), Many(Vec<Value>) }`**, bukan
   `Vec<Value>`. Vektor pertama yang saya tulis melipat `Single` menjadi array
   satu elemen dan crosscheck menangkapnya: pemanggil yang meneruskan satu objek
   tidak sama dengan pemanggil yang mem-fan-out array.
2. **`return out.length ? out : null`** — event yang menghasilkan nol chunk
   adalah `None`, bukan `Many([])`. Tertangkap crosscheck pada `start` dan
   `finish-step`.
3. **`throw` menjadi `Err(String)`** dengan teks yang sama persis
   (`[CommandCode error: …]`); `JSON.stringify` untuk error non-string.
4. **State eksplisit** (`CommandCodeState`): `toolIndexById` dan `openTools`
   menjadi `Vec` — urutannya tidak teramati pada output, hanya lookup-nya.
5. **`finish` memakai `state.finishReason` lebih dulu**, baru
   `event.finishReason`, baru `"stop"` — rantai `||` di sumber.
6. **`usage` hanya ditulis bila `toOpenAIUsage` mengembalikan nilai**; kalau
   tidak, chunk final tetap dikirim tanpa key `usage`.

**Bukti.** `tests/compat/translator-commandcode-crosscheck.mjs`: 20 event
berurutan (start, teks string/`data:`-framed/garbage/`[DONE]`, reasoning kosong,
tool-input start/delta dengan id tak dikenal, tool-call konsolidasi yang harus
dilewati, finish-step + finish dengan usage, passthrough, error yang melempar)
dan satu stream kedua tanpa `finish-step` — **21/21 cocok**.

---

## ADR-066 — Claude ↔ OpenAI: urutan kunci `messages`, dan alias di dalam chunk

**Konteks.** Pasangan `claude-to-openai` (request 302 LOC, response 196 LOC)
adalah jalur Anthropic-as-source yang paling sering dipakai dan seluruh
dependensinya sudah diport (`collapseTextParts`, `stripAnthropicBillingHeader`,
`encodeDataUri`, `adjustMaxTokens`, `reasoningDelta`, `toOpenAIFinish`).

**Keputusan.**

1. **`messages` disisipkan sebagai placeholder di posisi kedua lalu ditimpa.**
   Bug pertama yang tertangkap: saya menaruh `messages` di akhir, sehingga
   request terkirim sebagai `model, stream, max_tokens, messages, …`. Urutan itu
   adalah byte body ke upstream. Placeholder di awal + `insert` ulang
   mempertahankan posisi (`serde_json` tidak memindahkan key yang sudah ada),
   jadi hasilnya `model, messages, stream, …` seperti sumber.
2. **`fixMissingToolResponsesOpenAI` berjalan sekali pada seluruh daftar**,
   setelah semua pesan dikonversi — bukan per pesan.
3. **`state.usage` adalah `Map`**, bukan struct, karena urutan kuncinya adalah
   kontrak: `prompt_tokens, completion_tokens, total_tokens, input_tokens,
   output_tokens`, lalu dua kunci cache yang kondisional.
4. **`server_tool_block_index` dibandingkan sebelum `-1` direset**, persis
   sumbernya, sehingga `content_block_stop` untuk blok server-tool hanya
   mereset indeks tanpa menyentuh flag blok teks.
5. **Refusal menambahkan chunk konten lebih dulu**, lalu chunk final — sumber
   mengirim penjelasan Anthropic supaya klien tidak melihat balasan kosong.
6. **`content_block_delta`/`content_block_start`/`content_block_stop` yang
   menghasilkan nol chunk mengembalikan `None`**, bukan `Some([])` — sumber
   memakai `results.length > 0 ? results : null` di semua jalur keluar.

**Deviasi yang disengaja dan didokumentasikan (harness, bukan port).** Sumber
menyimpan **alias** ke objek `toolCall` yang sudah ada di dalam chunk yang
dikembalikan; `input_json_delta` kemudian menambahkan ke `toolCall.arguments`,
sehingga chunk yang **sudah dikirim** ikut berubah. Di produksi chunk itu sudah
diserialisasi saat di-enqueue, jadi klien menerima `arguments: ""` pada fragmen
pertama — dan itu yang dibandingkan. Crosscheck men-snapshot tiap langkah
(`JSON.parse(JSON.stringify(...))`) untuk mereproduksi perilaku itu; port Rust
mengembalikan nilai jadi dan tidak punya aliasing.

**Bukti.** `tests/compat/translator-claude-crosscheck.mjs`: 6 request (system
string/array dengan `cache_control` dan blok billing-only, tool result dengan
gambar, `max_tokens: 0`, rantai `reasoning_effort`) dan 13 langkah response +
refusal + `message_stop` tanpa `message_delta` — **22/22 cocok**. Unit test crate
ini tetap 13 lulus.

**Blocker tersisa.** `gemini-to-openai.js` butuh `thoughtSignatureStore`
(service dengan state proses); `openai-to-claude.js`, `kiro-*`, `cursor-*`,
`openai-responses.js` butuh store/registry/framing biner yang belum ada.

---

## ADR-067 — `openai-responses.js`: kedua arah dalam satu modul

**Konteks.** Sebelum memilih, dua kandidat diperiksa terhadap dependensi nyata:

- **`gemini-to-openai.js` (response) tetap terblokir.**
  `thoughtSignatureStore.js` mengimpor `makeKv` dari
  `src/lib/db/helpers/kvStore.js`, yang memakai `../driver.js` (SQLite/fs).
  TTL-nya plus dua tingkat penyimpanan (memori + KV persisten) berarti
  memportnya bukan unit murni: state-nya sendiri bisa dimiliki pemanggil,
  tetapi sisi persistennya adalah Fase 2. Jadi blocker bukan "state proses"
  melainkan **DB**. Dicatat, tidak dipaksakan.
- **`openai-responses.js` siap sepenuhnya.** Seluruh impornya
  (`buildChunk`, `buildUsage`, `fallbackToolCallId`, `reasoningDelta`,
  `extractReasoningText`, `RESPONSES_ITEM`, `MODEL_FALLBACK`) sudah diport, dan
  ia menutup **dua** arah (`openai:openai-responses` dan sebaliknya) untuk
  Codex CLI — jalur yang paling sering memakai `state.seq`.

**Keputusan.**

1. **Satu modul, dua fungsi**, karena keduanya berbagi bentuk state dan
   konstanta item. Tidak dipecah: pemecahan akan menggandakan definisi state.
2. **`ResponsesState` memuat kedua sisi.** Sumber memang berbagi satu objek
   (`initState` mengisi field kedua arah), dan `stream.js` mengoper objeknya
   sendiri; setiap field karena itu `Option`/`Default`.
3. **`seq` pre-increment per event**, di urutan emisi, dan `sequence_number`
   ditulis ke `data` sebelum `push` — persis `emit()` sumber. Nilai `seq`
   akhir dibandingkan lintas langkah, bukan hanya per panggilan.
4. **`for (const i in obj)` menjadi indeks terurut menaik.** Kunci objek JS
   untuk indeks integer diiterasi menaik; `Vec` penyisipan Rust tidak, jadi
   `sorted()` dipakai di setiap tempat yang mengiterasi (`flushEvents`,
   `finish_reason`, `collectCompletedOutputItems`).
5. **`toResponsesUsage` memakai `find(Number.isInteger)`**: nilai integer
   **pertama** menang, sehingga `input_tokens: 0` mengalahkan
   `prompt_tokens: 5`. Placeholder nol (`input + output <= 0`) tidak menandai
   completion sudah selesai.
6. **Aturan `completionPending` dipertahankan apa adanya**: completion ditunda
   hanya ketika `state.targetFormat === FORMATS.OPENAI` **dan** usage belum ada.
   Di jalur pivot, `flushEvents` tidak pernah dipanggil, jadi menunda akan
   menelan event terminal — komentar sumber itu diport sebagai komentar.
7. **`currentToolCallId` melekat per turn**, sehingga `computeFinishReason`
   menghasilkan `tool_calls` walau call sudah ditutup sebelum stream berakhir.
8. **Arah balik memakai item id sebagai korelator**, bukan posisi stream:
   `respToolChatIndex` memetakan `item.id` → indeks chat, jadi panggilan paralel
   yang interleaved tetap terpisah.

**Bug yang tertangkap unit test sendiri.** `build_usage` menerima `json!(f64)`,
sehingga token count `2` serialisasi sebagai `2.0`. JS menulis `2`. Perbaikannya:
token count integral dikonversi ke `i64` sebelum masuk `build_usage`.
Crosscheck tidak menangkapnya karena token count di kasus uji lewat jalur lain;
unit test `reverse_starts…` yang menangkapnya.

**Bukti.** `tests/compat/translator-responses-crosscheck.mjs`: dua arah,
termasuk `sequence_number` dan `state.seq` akhir, penundaan completion pada
rute langsung, `error`+`response.failed` beruntun, `custom_tool_call`, dan
`response.completed` kedua yang harus `null` — **5/5 cocok**. Unit test crate:
9 baru (22 total), termasuk seq berurutan, state tersemai dari jam yang
disuntik, blok reasoning yang menutup tepat sekali, dan atribusi tool-call
paralel lewat item id.

**Blocker tersisa (konkret).** `gemini-to-openai.js` menunggu `kvStore` +
`driver.js` (Fase 2). `openai-to-claude.js`, `kiro-*`, `cursor-*` menunggu
store/registry/framing biner.

---

## ADR-068 — `formats/gemini.js`: enam fase pembersih skema, apa adanya

**Konteks.** `openai-to-gemini.js` mengimpor sepuluh helper dari
`translator/formats/gemini.js`. Berkas itu sendiri tidak mengimpor apa pun
selain `safeParseJSON`, `DEFAULT_IMAGE_MIME`, dan `isGemini4Model`, jadi seluruh
bagian murninya bisa diport tanpa rantai dependensi baru.

**Keputusan.**

1. **Modul baru `schema-translator::concerns::gemini_format`.** Bukan crate baru:
   ia hanya memakai `safeParseJSON`, `DEFAULT_IMAGE_MIME`, dan
   `js-number-core`, yang semuanya sudah ada di crate itu.
2. **Enam fase `cleanJSONSchemaForAntigravity` ditranskripsi berurutan**:
   `const`→`enum`, enum→string, `allOf`, `prefixItems`, `anyOf`/`oneOf`
   (dengan `selectBest`), array tipe, `ensureObjectType`, `ensureArrayItems`,
   hapus keyword, `cleanupRequired`, placeholder, `enforceTypeConstraints`.
   Urutannya adalah semantik: `enforceTypeConstraints` **berekursi dulu** baru
   menghapus, sehingga anak dibersihkan dengan bentuk induk yang lama.
3. **Placeholder `reason` hanya masuk ketika `properties` benar-benar kosong.**
   Vektor pertama saya salah mengira objek dengan satu properti ikut mendapat
   `required: ["reason"]`; oracle JS membuktikan sebaliknya dan vektor
   diperbaiki — bukan implementasinya.
4. **`for (const key of Object.keys(obj))` + `delete` memakai `shift_remove`**
   di semua tempat, karena urutan kunci skema ikut terserialisasi ke body
   upstream (pelajaran ADR-059).
5. **`normalizeGeminiContents` menerima `is_gemini4` sebagai parameter**, bukan
   model, karena itulah satu-satunya hal yang dibacanya dari model.
6. **Generator id (`generateRequestId`/`generateSessionId`/`generateProjectId`)
   tidak diport.** Ketiganya memakai `crypto.randomUUID()` dan `Math.random()`;
   pemanggil menyuplai string-nya (konvensi `claude-cloak-core`, ADR-051).

**Bukti.** Unit test crate `schema-translator`: 10 kasus baru, termasuk konversi
semua jenis blok konten, penggabungan `anyOf`/`allOf`, `prefixItems`, array
tipe, placeholder kosong, dan `sanitizeFunctionResponsePayload`. `cargo test -p
schema-translator`: 119 lulus.

---

## ADR-069 — `thoughtSignatureStore`: hanya separuh RAM yang diport

**Konteks.** Blocker `gemini-to-openai` (ADR-067) adalah `makeKv` →
`driver.js` (SQLite). Tetapi translator sinkron tidak pernah memakai jalur itu:
`getGeminiThoughtSignatureSync` hanya membaca `memorySignatures`, sebuah `Map`
di memori dengan TTL satu jam dan cap 2000. Jalur async
(`getGeminiThoughtSignature`) yang memakai `signatureKv` dipakai modul lain.

**Keputusan.**

1. **`utils-core::thought_signature` memport kemungkinan RAM saja**:
   `signatureFamily`, `get_sync`, penulisan memori, dan `pruneMemoryExpired`.
   Sisi SQLite tetap di JS sampai Fase 2 — dan karena translator sinkron tidak
   menyentuhnya, jalur itu **tidak** terblokir.
2. **Store adalah nilai** (`MemorySignatures`) dengan jam disuntik, seperti
   `session_manager` (ADR-060). Eviksi memakai urutan penyisipan
   (`Map.keys().next()`), bukan LRU.
3. **`isCompatible`**: entri tanpa `family` melayani semua model; `family` yang
   berbeda ditolak. Vektor `claude` vs `gemini` membuktikan pemisahan itu.
4. **`expiresAt > now` ketat**, dan pencarian selalu memangkas dulu — persis
   urutan sumber.

**Bukti.** 6 unit test baru di `utils-core` (132 total), termasuk session-key
yang diprioritaskan, mismatch family, entri tanpa family, dan cap 2000.

---

## ADR-070 — `openai-to-gemini.js`: jalur Gemini, CLI, dan envelope

**Konteks.** Target sesi ini. Setelah ADR-068/069 seluruh dependensi jalur
Gemini tersedia. Dua hal masih di luar jangkauan:

- **`openaiToAntigravityRequest` cabang Claude** memanggil
  `openaiToClaudeRequestForAntigravity` dari `request/openai-to-claude.js`, unit
  yang belum diport. Cabang itu tidak diport; cabang Gemini-nya diport.
- **`register(...)`** adalah wiring engine (Fase 5), bukan kontrak fungsi.

**Keputusan.**

1. **`translator-openai-core::gemini`** memuat `openai_to_gemini_base`,
   `openai_to_gemini_request`, `openai_to_gemini_cli_request`,
   `wrap_in_cloud_code_envelope`, dan `openai_to_antigravity_gemini_request`.
2. **Dua signature default diimpor dari `config-core::literals_generated`**,
   bukan disalin. Vektor pertama saya memakai placeholder
   `"skip_thought_signature_validator"`; crosscheck langsung menangkapnya karena
   signature aslinya literal ~1000 karakter. CLI memakai
   `DEFAULT_THINKING_GEMINI_CLI_SIGNATURE`, Gemini/AG memakai
   `DEFAULT_THINKING_AG_SIGNATURE`.
3. **`stream` tidak ditulis ke body.** Sumber menerimanya sebagai parameter tetapi
   tidak pernah memasukkannya ke `result` (streaming dipilih endpoint);
   parameter tetap ada di tanda tangan untuk paritas.
4. **Uniquifier id per kemunculan**, dengan pencarian signature tetap pada id
   **asli**, sehingga cache signature tidak hilang saat id di-rewrite.
5. **Antrean tool result per id** dikonsumsi dari yang tertua; nama tool diambil
   dari call **ini**, bukan dari peta id→nama percakapan (yang bisa tertimpa
   duplikat).
6. **`isGemini4Model` diimplementasikan sebagai pemindaian batas** (`^` atau `/`
   sebelum, `$`/`-`/`.` sesudah, case-insensitive), bukan mesin regex, mengikuti
   pola `name-patterns-core`.
7. **Klaim idempotensi `openaiToGeminiCliRequest` dibuktikan, bukan diasumsikan**:
   ia memanggil `cleanJSONSchemaForAntigravity` sekali lagi pada skema yang sudah
   bersih; seluruh fase adalah idempoten, dan crosscheck envelope membandingkan
   hasil akhir, bukan jumlah lintasan.

**Bukti.** `tests/compat/translator-gemini-crosscheck.mjs`: 10 body (sampling
parameter termasuk kasus Gemini 4, system tunggal vs ganda, semua jenis blok
konten, reasoning + signature, pasangan tool dengan dua call, id duplikat lintas
turn, kedua bentuk deklarasi tool, dan skema `parameters: {}`) plus envelope
CLI dan cabang Antigravity-Gemini — **16/16 cocok**, membandingkan objek utuh
termasuk urutan kunci dan signature 1000 karakter. Unit test crate: 12 baru
(33 total). Crosscheck translator lama tetap PASS.

**Blocker tersisa (konkret).** `openai-to-claude.js` (427 LOC) — dibutuhkan dua
jalur: `openai:claude` dan cabang Claude `openaiToAntigravityRequest`. Ia hanya
butuh `adjustMaxTokens`, `safeParseJSON`, `parseDataUri`,
`stripAnthropicBillingHeader`, `extractTextContent`, dan `getCapabilitiesForModel`
— semuanya sudah ada, jadi ia kandidat siap berikutnya.


---

## ADR-071 — `openai-to-claude.js`: `undefined` sebagai "kunci tidak ada"

**Konteks.** Target sesi ini. Sumber membangun blok dengan nilai yang dibaca
langsung dari input (`id`, `tool_use_id`, `input`, `name`, `content`). Kalau
kunci itu **tidak ada**, objek JS memegang `undefined` dan `JSON.stringify`
menghapus kuncinya; `null` eksplisit tetap `null`. Dua jalur terbuka:
`openai:claude` dan separuh request dari cabang Claude `openaiToAntigravityRequest`.

**Keputusan.**

1. **`translator-openai-core::claude_request`** memuat
   `openai_to_claude_request` dan `openai_to_claude_request_for_antigravity`.
2. **Kunci yang tidak ada tidak ditulis** (`insert_if_present`), jadi
   `tool_result` tanpa `content` benar-benar tanpa kunci itu — bukan
   `content: null`.
3. **`_toolNameMap`** dibawa sebagai `[[prefixedName, originalName], …]`.
   `Map.set` pada nama yang berulang menimpa di tempat, jadi entri muncul sekali
   dengan posisi pertama (bukan entri ganda).
4. **`tool.function ?? tool`** memakai nullish, bukan truthy: `function: null`
   jatuh ke bentuk bare-function (perilaku #2435).
5. **`shift_remove`, bukan `remove`.** `serde_json::Map::remove` adalah
   `swap_remove` — ia memindahkan kunci terakhir ke slot yang dihapus. Itu
   terlihat di crosscheck sebagai `tools`/`_toolNameMap` bertukar posisi setelah
   `delete result.system`. `delete` JS mempertahankan posisi kunci lain.
6. **Pemisahan: `openai-to-claude.js` vs `openai-to-gemini.js`.** Paritas
   mensyaratkan urutan `messages` → `system` → `tools` → `tool_choice` →
   `_toolNameMap`, dan penggantian array `messages` di jalur Antigravity harus
   ditulis sebelum `tools` supaya slotnya dipertahankan.
7. **`CLAUDE_SYSTEM_PROMPT` masuk lewat generator**, bukan disalin:
   `gen-config-core-literals.mjs` kini membaca `open-sse/config/appConstants.js`,
   jadi literal hanya bisa masuk Rust dengan dibaca dari modul yang Node jalankan.
   `--check` tetap hijau.
8. **`js_json_stringify_indent`** ditambahkan ke `js-number-core` untuk
   `JSON.stringify(schema, null, 2)` pada `response_format` — keluaran `serde_json`
   tidak cocok (pemisah `": "`, empty container satu baris).
9. **Aliasing.** Sumber memutasi `body.tools[*]` untuk tool bawaan yang
   di-passthrough (objek yang sama mendapat `cache_control`); port meng-clone,
   jadi `body` tidak tersentuh. Bedanya tidak teramati karena pemanggil
   membuang `body` setelahnya.
10. **`getCapabilitiesForModel(null, model).maxOutput || undefined`** dipetakan
    ke `resolve_capabilities(None, Some(model), None)` tanpa catalog, dengan
    fallback `DEFAULT_MAX_TOKENS` bila `maxOutput` 0.

**Bukti.** `tests/compat/translator-claude-request-crosscheck.mjs` — 9 body
(di antaranya header billing `\r\n` + huruf besar, `tool_result` tanpa
`content`, `image_url` `ftp://` yang harus dibuang, `file` PDF vs PNG,
`content` objek, `messages` bukan array, `content: {}` di part, `max_tokens`
string, dan `thinking.budget_tokens` di atas ceiling tool) × dua jalur
(`openaiToClaudeRequest` dan `...ForAntigravity`) — **18/18 cocok**, termasuk
urutan kunci dan `_toolNameMap`. Unit test crate: 15 baru (47 total di crate,
72 di `config-core`, 5 di `js-number-core`). Crosscheck bersama yang tersentuh
tetap PASS: `translator-gemini` 16/16, `translator-claude` 22/22,
`max-tokens` 0 gagal, `capabilities-tables` 0 gagal,
`gen-config-core-literals --check` 0.

**Blocker tersisa (konkret).** `wrapInCloudCodeEnvelopeForClaude` (di
`openai-to-gemini.js`, ~110 LOC) belum diport, jadi
`openai_to_antigravity_request` untuk model Claude belum bisa dipanggil penuh
dari Rust. Ia butuh `sanitizeGeminiFunctionName`, `cleanJSONSchemaForAntigravity`,
`tryParseJSON`, `getGeminiThoughtSignatureSync`, `deriveSessionId`, dan
`generateProjectId` — lima di antaranya sudah ada di crate ini;
`thoughtSignature` sudah tersedia lewat `utils-core::thought_signature`.

---

## ADR-072 — `openai-to-vertex.js`: satu lintasan di atas badan Gemini

**Konteks.** Kandidat independen berikutnya setelah ADR-071: 42 LOC, dan satu-
satunya dependensi adalah `openaiToGeminiRequest` yang sudah ada di
`translator-openai-core::gemini`.

**Keputusan.**

1. **`translator-openai-core::vertex`** memuat `openai_to_vertex_request` dan
   `post_process_for_vertex`.
2. **`stream` dan `credentials` tidak ada di tanda tangan.** Sumber menerimanya
   dan tidak pernah membacanya; konverter Gemini di bawahnya juga mengabaikan
   keduanya.
3. **`part.thoughtSignature !== undefined` diperlakukan sebagai kehadiran kunci**
   (`contains_key`), jadi `thoughtSignature: null` ikut diganti. Ini yang
   membedakannya dari `if (part.thoughtSignature)`.
4. **`delete part.functionCall.id` → `shift_remove`**, bukan `remove`, supaya
   kunci `functionCall` yang tersisa tidak bertukar posisi (lihat ADR-071 §5).
5. **`if (!body?.contents) return body`.** `[]` truthy di JS, jadi hanya
   `contents` yang hilang/`null`/string kosong yang lolos tanpa diproses;
   `contents` non-array dikembalikan apa adanya alih-alih ditebak.

**Bukti.** `tests/compat/translator-vertex-crosscheck.mjs` — 3 body (pasangan
tool dengan dua call, tanpa tool, reasoning + gambar) — **3/3 cocok**, objek utuh
termasuk urutan kunci dan signature Vertex. Unit test crate: 4 baru (51 total).
`translator-gemini` 16/16 dan `translator-claude-request` 18/18 tetap PASS.

**Catatan.** Jalur `openai:vertex` kini bisa dipanggil penuh dari Rust
(`openai_to_vertex_request` + `register` masih urusan Fase 5).

---

## ADR-073 — `openai-to-cursor.js`: metadata tool call → nama tool

**Konteks.** Kandidat independen berikutnya: 185 LOC, tanpa dependensi yang
belum ada (`DEFAULT_MIN_TOKENS`, `ROLE`/blok, `js_json_stringify`).

**Keputusan.**

1. **`translator-openai-core::cursor`** memuat `openai_to_cursor_request` dan
   `convert_messages`. `model`, `stream`, `credentials` tidak ada di tanda
   tangan — sumber menerimanya dan tidak pernah membacanya.
2. **`toolCallMetaMap` dibangun di dua jalur**: `msg.tool_calls[*]` (OpenAI) dan
   part `tool_use` di `msg.content` (Claude-berbentuk). Setiap id didaftarkan
   dua kali — apa adanya dan versi baris-pertama (`normalizeToolCallId`) — supaya
   lookup `tool_result` tetap menemukan nama saat id memuat newline.
3. **Pembersihan field memakai `shift_remove`**, bukan `remove`, karena
   `const { …rest }` mempertahankan posisi kunci lain (lihat ADR-071 §5).
4. **`index` dibuang dari setiap `tool_call`** (`const { index, ...rest }`), dan
   entri non-objek menjadi `{}` — bukan dilewati.
5. **`sanitizeToolResultText`** membuang `U+0000–U+0008`, `U+000B`, `U+000C`,
   `U+000E–U+001F`, `U+007F`; tab dan newline dipertahankan.
6. **`escapeXml` mengikuti urutan sumber** (`&` dulu), jadi `&lt;` di input
   menjadi `&amp;lt;` — bukan `&lt;` setelah dua lintasan lain.
7. **`max_tokens: DEFAULT_MIN_TOKENS` selalu menimpa** nilai pemanggil.

**Bukti.** `tests/compat/translator-cursor-crosscheck.mjs` — 7 body (semua kunci
yang dibuang, system/assistant/`tool` dengan dan tanpa `name`, `tool_use` +
`tool_result` dengan id ber-newline dan id tak dikenal, karakter kontrol di
`<result>`, `messages` bukan array, `tool_calls` tanpa `function`) — **7/7
cocok**, objek utuh termasuk urutan kunci. Unit test crate: 6 baru (57 total).

---

## ADR-074 — `wrapInCloudCodeEnvelopeForClaude`: envelope Gemini dari request Claude

**Konteks.** Blocker ADR-071. Tanpa fungsi ini, jalur `openai:antigravity` untuk
model Claude tidak bisa dipanggil penuh dari Rust.

**Keputusan.**

1. **`translator-openai-core::gemini::wrap_in_cloud_code_envelope_for_claude`**
   memuat konversi `contents`, `systemInstruction`, function declarations,
   `generationConfig`, dan `toolConfig`.
2. **`openai_to_antigravity_request`** kini ada dan memilih cabang lewat
   `is_claude_model`. Tanda tangannya menerima `stream` eksplisit (sumber
   meneruskannya ke `openaiToClaudeRequestForAntigravity`), bukan membaca
   `body.stream`.
3. **`thoughtSignature` hanya pada functionCall pertama per turn** kecuali ada
   signature cache untuk id itu; sibling tetap tanpa signature. Lookup memakai
   `block.id` asli, bukan id yang di-emit.
4. **`response.result`**: `tryParseJSON(content) || content` — hasil parse yang
   falsy (mis. `""`, `0`, `false`, `null`) jatuh kembali ke konten mentah, jadi
   `0` tetap `"0"` bukan `0`.
5. **`generationConfig` memakai `||`**: `max_tokens: 0` sudah diganti
   `adjustMaxTokens` menjadi 64000 di request Claude, jadi `|| 4096` hanya
   berlaku saat kuncinya benar-benar tidak ada.
6. **`requestId` tidak deterministik** (`agent-${randomUUID()}`), jadi crosscheck
   mem-pin-nya di kedua sisi lewat `pin()`; seluruh field lain dibandingkan persis.
7. **`safetySettings` tidak pernah ditambahkan** di cabang Claude, dan
   `toolConfig` mengikuti ada/tidaknya declarations — bukan `tools` di body.

**Bukti.** `tests/compat/translator-antigravity-crosscheck.mjs` — 5 body
(campuran dua cabang: Claude dengan tools+system+temperature, Claude tanpa
keduanya, Claude dengan image + `tool_use` + `tool_result` objek, Gemini, dan
Claude dengan nilai falsy) — **5/5 cocok**. Unit test crate: 3 baru. Crosscheck
`translator-gemini` tetap 16/16.

---

## ADR-075 — `openai-to-commandcode.js`: environment sebagai parameter

**Konteks.** Sisi response CommandCode sudah ada (ADR-065); sisi request belum.
Sumber membaca tiga nilai proses sebagai global dan memakai `randomUUID()`.

**Keputusan.**

1. **`translator-openai-core::commandcode_request`** memuat
   `openai_to_command_code_request`, `to_command_code_session_uuid`, dan salinan
   lokal `safe_parse_json`.
2. **`CommandCodeEnv`** menyuntikkan `working_dir` (`process.cwd()`),
   `platform` (`process.platform`), `date` (`toISOString().slice(0,10)`), dan
   `uuid` (fallback `randomUUID()`). Tidak ada pembacaan env global, tidak ada
   `reqwest`/`tokio`.
3. **`safeParseJson` CommandCode BUKAN `safeParseJSON` milik concerns**: ia
   memangkas spasi, membungkus skalar sebagai `{value}`, dan parse error sebagai
   `{raw}` dengan string **belum dipangkas**. Diport terpisah, bukan memakai
   yang sudah ada.
4. **`description` yang tidak ada tidak ditulis.** Crosscheck menangkap
   `"description": null` yang seharusnya hilang — `undefined` di JS.
5. **`content == null` mencakup `null` dan key yang hilang** (bukan hanya key
   hilang). Ini juga ditemukan oleh unit test, bukan oleh review.
6. **`to_command_code_session_uuid`** memakai `sha2` + `hex` (sudah ada di
   workspace), `h[12]` dibuang dan diganti literal `4`, varian diambil dari
   nibble `h[16]` di-mask `0x3` lalu di-OR `0x8`.

**Bukti.** `tests/compat/translator-commandcode-request-crosscheck.mjs` — 6 body
(system berganda + `tool_calls` dengan argumen objek/skalar/rusak/kosong, semua
bentuk gambar termasuk URL remote dan `mimeType` kosong, konten `null`/`[]`/
angka, precedence `reasoning_effort`/`output_config`/`reasoning`, `max_tokens`
null → `max_output_tokens`, dan body kosong) — **7/7 cocok** (6 body + 1
perbandingan `threadId` langsung). Unit test crate: 10 baru (70 total).
Workspace build bersih; `cargo clippy -D warnings` bersih.

**Kandidat siap berikutnya.** `openai-to-kiro.js` (449 LOC) dan
`claude-to-kiro.js` (366 LOC) — keduanya belum tersentuh dan dependensinya
(`tool-deduper-core`, `kiro-session-replay`, `name-patterns-core`) sudah ada.

---

## ADR-076 — `antigravity-to-openai.js`: arah balik envelope Antigravity

**Konteks.** Menutup pasangan arah-balik untuk ADR-074. Semua dependensi
(`adjustMaxTokens`, `encodeDataUri`, `budgetToEffort`, `collapseTextParts`)
sudah ada.

**Keputusan.**

1. **`translator-openai-core::antigravity_request`** memuat
   `antigravity_to_openai_request`.
2. **`body.request || body` adalah truthiness**, jadi `request: 0`/`""`/`null`
   jatuh ke `body`. Kunci `request` yang truthy tapi bukan objek dipakai apa
   adanya dan setiap pembacaan di atasnya meleset — seperti JS.
3. **Tidak ada `continue` di antara cabang teks, `inlineData`, `functionCall`,
   dan `functionResponse`.** Satu part bisa menghasilkan blok teks **dan** tool
   call. Hanya dua cabang `thought` yang melompat ke part berikutnya.
4. **`thought === true`** (boolean), bukan truthiness: `thought: 1` adalah teks
   biasa.
5. **Template literal men-stringify kunci yang hilang sebagai `"undefined"`**,
   jadi fallback id adalah `call_undefined`, bukan `call_null`. `name` yang tidak
   ada **hilang** dari payload; `null` eksplisit tetap `null`. Crosscheck yang
   menangkap keduanya.
6. **`{}` truthy**, jadi `parameters: {}` lolos apa adanya — hanya schema yang
   hilang atau `null` yang jatuh ke `{type:"object",properties:{}}`.
7. **`maxOutputTokens` selalu lewat `adjustMaxTokens` dengan ceiling default
   modul**, bukan ceiling model, dan `req.tools` ikut menentukan floor 32000.
8. **`temperature`/`topP`/`topK` memakai `!== undefined`**, jadi `null` dan `0`
   tetap ditulis; `thinkingBudget` yang falsy (`0`) tidak menghasilkan effort.
9. **`normalizeSchemaTypes` hanya rekursi ke objek**; array hanya di-copy
   dangkal, persis seperti sumber.

**Bukti.** `tests/compat/translator-antigravity-request-crosscheck.mjs` — 9 body
(envelope lengkap dengan thought/signature/functionCall/functionResponse,
`request` falsy, satu part menghasilkan teks+call, `thought: 1`, `{}` vs schema
hilang, schema array/`properties` string, tipe angka, floor tools, dan body
kosong) — **9/9 cocok**, objek utuh termasuk urutan kunci. Unit test crate: 15
baru (85 total). Crosscheck `translator-antigravity` tetap 5/5.

**Catatan.** Tiga kegagalan unit test awal semuanya ekspektasi test yang salah,
bukan bug runtime — crosscheck sudah membuktikan parity lebih dulu; test
dikoreksi agar mencerminkan perilaku sumber.

---

## ADR-077 — `openai-to-antigravity.js` (response): akumulasi tool call lintas chunk

**Konteks.** Setelah ADR-074/076, satu-satunya sisi yang tersisa dari jalur
Antigravity adalah translator response OpenAI → Antigravity (128 LOC). Seluruh
dependensinya (`extractReasoningText`, konstanta `OPENAI_FINISH`/`GEMINI_FINISH`)
sudah ada.

**Keputusan.**

1. **`translator-openai-core::openai_to_antigravity`** memuat
   `openai_to_antigravity_response` dan `AntigravityResponseState`.
2. **`Date.now()` disuntik** sebagai `now_ms` untuk fallback `resp_${Date.now()}`;
   waktu tidak dibaca dari global.
3. **Tool call diakumulasi, bukan di-emit per chunk.** Argumen yang datang
   bertahap (`{"a":` lalu `1}`) digabung, dan seluruh `functionCall` baru
   dikeluarkan saat `finish_reason` muncul. `JSON.parse` yang gagal menjadi
   `{}` — termasuk akumulator kosong, karena `JSON.parse("")` juga gagal.
4. **`state._toolCallAccum` adalah objek berkunci index**, jadi `Object.keys`
   memberi urutan menaik. Rust menyimpannya sebagai `Vec<(u64, …)>` dengan
   pencarian per kunci; urutan sisip sama dengan urutan `Object.keys` untuk kunci
   mirip array-index.
5. **Chunk tanpa `choices`** hanya menyimpan `usage` (ekor `include_usage`) dan
   mengembalikan `None`. Chunk tanpa konten dan tanpa `finish_reason` juga
   `None`.
6. **`finish_reason` tanpa konten** menghasilkan satu part `{"text": ""}`.
7. **`finishReason` tak dikenal jatuh ke `STOP`** (`reasonMap[x] || STOP`).
8. **`usageMetadata`**: `promptTokenCount`/`candidatesTokenCount`/
   `totalTokenCount` memakai `|| 0`, sedangkan `thoughtsTokenCount` dan
   `cachedContentTokenCount` hanya ditulis bila nilainya truthy — `0` hilang.
9. **`responseId`/`modelVersion` di-set sekali** dari chunk pertama yang membawa
   `choices`, dan tidak pernah ditimpa.

**Bukti.** `tests/compat/translator-openai-to-antigravity-crosscheck.mjs` — dua
aliran skrip (teks + reasoning alias + ekor usage + `finish_reason` ganda; dan
tool bertahap dengan nama ber-prefix cloak, argumen rusak, `content_filter`,
serta chunk tool-call tanpa finish) dijalankan lewat state JS yang sama —
**2/2 cocok**, tiap langkah dibandingkan. Unit test crate: 10 baru (95 total).
Crosscheck Antigravity lain tetap PASS (`antigravity-request` 9/9,
`antigravity` 5/5). Workspace build bersih, `cargo clippy -D warnings` bersih.

---

## ADR-078 — `cursor-to-openai.js` (response): passthrough apa adanya

**Konteks.** `CursorExecutor` sudah mengeluarkan chunk OpenAI, jadi translator
response-nya adalah passthrough. 30 LOC, dependensi nol.

**Keputusan.**

1. **`translator-openai-core::cursor_response`** memuat `cursor_to_openai_response`.
2. **Tiga cabang sumber semuanya mengembalikan `chunk` yang sama.** Diukur
   langsung dari modul JS: `null`/`undefined`/`0`/`""`/`false` → `null`;
   `{}` → `{}`; objek apa pun (dengan atau tanpa `object`/`choices`) → objek itu
   sendiri. Jadi satu-satunya perilaku yang tersisa adalah guard falsy.
3. **Tidak disederhanakan menjadi "selalu kembalikan chunk"** — guard falsy
   adalah satu-satunya perilaku, dan `state` tidak disentuh sama sekali.

**Bukti.** `tests/compat/translator-cursor-response-crosscheck.mjs` — 10 input
(semua falsy, `{}`, dan setiap bentuk yang disebut cabang sumber plus satu yang
tidak) — **10/10 cocok**. Unit test crate: 2 baru (97 total).

**Kandidat siap berikutnya.** `gemini-to-openai.js` (response, 163 LOC): butuh
`buildChunk`, `toOpenAIUsage`, `reasoningDelta`, `encodeDataUri`,
`toOpenAIFinish`, dan `storeGeminiThoughtSignature` — lima pertama sudah ada;
yang terakhir ada di `utils-core::thought_signature` sebagai store yang
disuntik, sama seperti `MemorySignatures` di jalur request.

---

## ADR-079 — `gemini-to-openai.js` (response): satu translator, empat format

**Konteks.** Translator response Gemini (163 LOC). Sumber mendaftarkannya untuk
empat format (`gemini`, `gemini-cli`, `antigravity`, `vertex`), dan badannya
tidak pernah bercabang berdasarkan format — jadi satu fungsi Rust melayani
keempatnya.

**Keputusan.**

1. **`translator-openai-core::gemini_response`** memuat
   `gemini_to_openai_response` dan `GeminiResponseState`.
2. **`Date.now()` disuntik** sebagai `now_ms`, dipakai tiga tempat: `created`
   chunk, fallback `msg_${Date.now()}`, dan fallback id tool call.
3. **`state.messageId`/`model` di-set sekali**, bersama chunk pembuka
   `role: "assistant"`. Chunk berikutnya tidak pernah menimpa, dan tidak
   memancarkan pembuka kedua.
4. **`geminiToolCallCount` terpisah dari `state.toolCalls`.** Komentar sumber
   eksplisit: peta `state.toolCalls` milik translator OpenAI → Claude, dan
   mengisinya di sini membuat delta tool Anthropic kehilangan index. Rust hanya
   menambah `gemini_tool_call_count`, yang dipakai untuk menaikkan `stop` menjadi
   `tool_calls`.
5. **`pendingThoughtSignature` terbawa antar part**: part yang hanya berisi
   signature tidak memancarkan apa pun, dan signature itu dipakai oleh
   `functionCall` berikutnya lalu disimpan ke `MemorySignatures` (disuntik, bukan
   global store).
6. **`hasThoughtSig` adalah truthiness**, sedangkan yang disimpan sebagai pending
   hanya bila `typeof === "string"`; `thoughtSignature: 0` tetap masuk cabang
   signature tetapi tidak menjadi pending.
7. **`thought: true`** menjadi `reasoningDelta`; `thought: 1` menjadi konten
   biasa.
8. **`inlineData || inline_data`**, `mimeType || mime_type || DEFAULT_IMAGE_MIME`.

**Bukti.** `tests/compat/translator-gemini-response-crosscheck.mjs` — tiga aliran
skrip (teks lewat wrapper Antigravity + usage/finish; signature tunggal,
signature+teks, tool call ber-prefix cloak, `inlineData`/`inline_data`/kosong,
`STOP` → `tool_calls`; dan jalur tanpa signature) dijalankan lewat state JS yang
sama — **3/3 cocok** per langkah. Unit test crate: 10 baru (107 total). Workspace
build bersih, `cargo clippy -D warnings` bersih.

**Status seluruh translator response setelah ADR-079.** Delapan dari sepuluh
sudah diport: `claude-to-openai` (`claude`), `commandcode-to-openai`
(`commandcode`), `cursor-to-openai` (`cursor_response`), `gemini-to-openai`
(`gemini_response`), `ollama-to-openai` (`ollama`, ADR-064),
`openai-responses` (`openai_responses`, ADR-067), `openai-to-antigravity`
(ADR-077), dan `openai-to-claude` (`claude` + `claude_request`).

**Blocker tersisa (konkret).** Hanya `kiro-to-openai.js` (185 LOC) dan
`kiro-to-claude.js` (285 LOC) yang belum bisa dimulai. Keduanya menunggu
prasyarat Kiro yang belum diport — lihat ADR-074's predecessor note dan batasan
sesi: `open-sse/config/kiroConstants.js` (482 LOC) dan
`open-sse/translator/concerns/kiroConversation.js` (449 LOC). Selama dua modul
itu belum ada, tidak ada translator response yang siap dikerjakan.

---

## ADR-080 — `kiroConstants.js`: modul berpindah ke `schema-translator`

**Konteks.** Blocker `kiro-to-openai.js` dan `kiro-to-claude.js`. Modul ini
memanggil `extractThinking`/`parseSuffix` (di `schema-translator::concerns`) dan
`effortToBudget`. `schema-translator` sudah bergantung pada `config-core`, jadi
menaruhnya di `config-core` akan menciptakan siklus.

**Keputusan.**

1. **Modul hidup di `schema-translator::concerns::kiro_constants`**, bukan
   `config-core`. Ini deviasi dari konvensi "config ke config-core" yang
   sengaja diambil karena edge `schema-translator → config-core` sudah ada.
2. **Dua literal masuk lewat generator**: `KIRO_AGENTIC_SYSTEM_PROMPT`,
   `KIRO_DEFAULT_PROFILE_ARN_{BUILDER_ID,SOCIAL}`, dan `KIRO_CODEWHISPERER_TARGET`
   ditambahkan ke `gen-config-core-literals.mjs`, sesuai aturan proyek bahwa
   literal hanya masuk Rust dengan dibaca dari modul JS. `--check` tetap hijau.
3. **`normalizeKiroUpstreamModelId`** mengembalikan input **apa adanya** untuk
   id yang tidak cocok keyword — termasuk bentuk asli (`GPT-5.5` tidak menjadi
   `gpt-5.5`). Snapshot suffix `-\d{8}$` dibuang sebelum pencarian.
4. **`resolveKiroEffortPath` punya polaritas yang mudah terbalik**: predicate-nya
   adalah kondisi **legacy** yang mengembalikan `null`. Saya sempat membalikkannya
   dan crosscheck menangkapnya lewat `claude-sonnet-5` / `claude-opus-4.7`.
5. **`parseClaudeVersion` ditulis tangan**, bukan regex mesin: bentuknya urutan
   segmen tetap (`claude` lalu run kata alfabet lalu major/minor).
6. **`buildThinkingSystemPrefix` merender `2.7` sebagai `"2.7"`**, bukan `2` —
   template literal memakai `Number#toString`. Saya sempat memotong ke integer
   dan crosscheck menangkapnya.

**Bukti.** `tests/compat/kiro-constants-crosscheck.mjs` — 13 grup, termasuk 42
model id (setiap cabang keyword, snapshot suffix, non-string), 7 body effort ×
13 model, semua bentuk thinking budget, keempat bentuk override, dan clamp
budget — **13/13 cocok**. Unit test crate: 15 baru.

---

## ADR-081 — `kiroConversation.js`: repair pass dan dua aturan clonenya

**Konteks.** Prasyarat kedua. Modul ini memutasi turn dan `nameMap` di tempat,
serta memperbaiki pasangan tool-use/result yang rusak.

**Keputusan.**

1. **Modul di `schema-translator::concerns::kiro_conversation`**, satu paket
   dengan `kiro_constants`.
2. **`clone(value)` dan `text(value)` berbeda**, dan perbedaannya dipertahankan:
   `clone` mengembalikan `null` apa adanya; `text` mengubahnya menjadi `""`.
3. **`modelId ||= modelId` tidak menulis kunci bila keduanya `undefined`.**
   Ini bug nyata: saya menulis `null`. JS `undefined ||= undefined` tidak
   menghasilkan kunci, dan crosscheck menangkap `"modelId": null` yang seharusnya
   hilang.
4. **`cleanUserContext` membiarkan objek konteks kosong** (`{}`) alih-alih
   menghapusnya — perilaku sumber, terverifikasi lewat probe JS.
5. **Urutan repair**: orphan dulu di turn 0, lalu per pasangan; fallback
   `flattenAllStructuredTools` hanya saat validasi gagal.
6. **`reserveToolId`** menyaring karakter non-`[A-Za-z0-9_-]` lalu memberi suffix
   `_2`, `_3` saat bentrok; id kosong menjadi `call_msg{turn}_tc{call}_{name}`.
7. **`normalizeToolInput`**: string JSON yang gagal parse → `None` (invalid),
   string yang parse jadi array → `None`, `null`/absen → `{}`.

**Bukti.** `tests/compat/kiro-conversation-crosscheck.mjs` — 10 kasus (happy
path, placeholder, pasangan rusak + orphan, merge same-role, konversi kosong,
id bentrok + input invalid, trailing assistant, orphan di turn 0, history
non-array, turn berisi kedua kunci) dengan hasil `{history, currentMessage,
repairs, valid, errors}` dibandingkan utuh — **22/22 cocok**. Unit test crate:
20 baru.

**Catatan.** Enam kegagalan unit test awal semuanya ekspektasi test yang salah;
crosscheck (22/22) sudah membuktikan runtime lebih dulu, dan setiap ekspektasi
diperbaiki setelah diprobe ke modul JS.

---

## ADR-082 — `kiro-to-openai.js` (response): tiga bentuk input, satu state

**Konteks.** Setelah ADR-080/081, translator response Kiro ternyata **tidak**
memakai kedua prasyarat itu — ia hanya butuh `buildChunk`, `toOpenAIUsage`,
`fallbackToolCallId`, `reasoningDelta`, `toOpenAIFinish`, semuanya sudah ada.
Prasyarat itu sebenarnya memblokir translator **request**, bukan response.

**Keputusan.**

1. **`translator-openai-core::kiro_response`** memuat
   `kiro_to_openai_response` dan `KiroResponseState`.
2. **Tiga bentuk input, urutan cabang adalah kontrak**: chunk OpenAI
   (`object === "chat.completion.chunk"` dengan `choices`) → passthrough dengan
   nama tool dipulihkan; string → SSE `event:`/`:event-type:`/`data:`/baris
   JSON mentah; selain itu → objek event.
3. **Inisialisasi state hanya di jalur non-passthrough**, jadi `chunkIndex`
   tetap `undefined` setelah passthrough. Ini ditandai eksplisit sebagai
   `chunk_index_initialised` supaya harness tidak salah melaporkan `0`.
4. **`_eventType` selalu ditimpa** oleh nama event hasil parse. Baris JSON
   mentah yang sudah membawa `_eventType` karenanya menjadi `""` dan tidak
   dikenali — terukur dari JS, dan sempat saya tulis sebaliknya di unit test.
5. **`finishReason` disimpulkan** dari `hadToolUse` (Kiro tidak punya alasan
   eksplisit), dan `usage` ditempelkan ke chunk stop bila ada.
6. **`reasoningContentEvent`** menerima objek, string, dan fallback ke
   `data.content`.

**Bukti.** `tests/compat/translator-kiro-response-crosscheck.mjs` — empat aliran
(semua tipe event, enam bentuk string SSE, passthrough dengan dan tanpa peta
cloak, peta kosong) plus state akhir (`finishReason`, `usage`, `chunkIndex`,
`hadToolUse`) — **5/5 cocok**. Unit test crate: 11 baru.

**Blocker tersisa (konkret).** `kiro-to-claude.js` (response, 285 LOC) belum
diport. Ia **tidak** memakai `kiroConstants`/`kiroConversation` — dependensinya
hanya `buildChunk`-style helpers lokal — jadi ia siap berikutnya. Translator
**request** (`openai-to-kiro.js`, `claude-to-kiro.js`) kini prasyaratnya
tersedia, tetapi `applyKiroSessionReplay` + `resolveContinuationId` +
`resolveSessionIdentity` + `resolveKiroModelIntent` masih perlu disambungkan ke
store yang disuntik.

---

## ADR-083 — `kiro-to-claude.js` (response): state mesin blok + buffer argumen

**Konteks.** Target pertama sesi ini. Translator ini **tidak** memakai
`kiro_constants` maupun `kiro_conversation` — hanya helper lokal — jadi klaim
"tidak bergantung pada keduanya" benar.

**Keputusan.**

1. **`translator-openai-core::kiro_to_claude`** memuat
   `kiro_to_claude_response` dan `kiro_to_claude_non_streaming`.
2. **Blok thinking/teks dibuka-tutup berpasangan.** `stopTextBlock` punya guard
   `textBlockClosed` sehingga satu blok ditutup paling banyak sekali, sedangkan
   `stopThinkingBlock` idempoten lewat flag `started`.
3. **Argumen tool di-buffer, bukan dialirkan.** Fragmen digabung per `index` dan
   baru dipancarkan sekali sebagai `input_json_delta` saat `finish_reason`.
   Argumen tanpa `content_block_start` sebelumnya dibuang (sumber memeriksa
   `state.toolCalls.get(idx)` lebih dulu).
4. **`state.toolCalls` adalah `Map` berurutan sisip**, jadi block stop dipancarkan
   dalam urutan kemunculan, bukan urutan index numerik — diuji dengan index
   terbalik (1 lalu 0).
5. **`usage` disimpan dalam bentuk Claude** (`input_tokens`/`output_tokens`)
   meski dibaca dari bentuk OpenAI, karena nilai itu dipancarkan apa adanya di
   `message_delta.usage`.
6. **Nilai angka disalin apa adanya**, bukan lewat `as_f64`. Saya sempat mengubah
   `1` menjadi `1.0` — `serde_json` menyerialisasikannya sebagai `"1.0"`, yang
   bukan keluaran JS. Crosscheck per angka JSON tidak menangkapnya karena
   keduanya parse ke nilai yang sama; **unit test** yang menangkapnya.
7. **`id.replace("chatcmpl-", "")` hanya mengganti kemunculan pertama** dan hasil
   kosong jatuh ke `msg_${now}`.

**Bukti.** `tests/compat/translator-kiro-to-claude-crosscheck.mjs` — empat aliran
(thinking+teks+tool bertahap; dua tool dengan argumen berselang dan satu call
tanpa id; bentuk aneh termasuk string, `[DONE]`, `data:` prefix, id
`chatcmpl-`, dua ejaan cache; finish-only) plus non-streaming — **5/5 cocok**.
Unit test crate: 16 baru.

---

## ADR-084 — `openai-to-kiro.js` (request): empat store disuntik

**Konteks.** Translator request Kiro. Setelah ADR-080/081 prasyaratnya ada, tetapi
empat penyambungan tetap harus dikerjakan — modul konstanta/percakapan saja tidak
cukup.

**Keputusan.**

1. **`KiroRequestState`** menyuntikkan `replay_store` (`KiroSessionStore`),
   `sessions` (`SessionStore`), `connection_id`, `raw_headers`,
   `client_session_id`, `auth_method`, `profile_arn`, `now_ms`, dan `uuid`. Tidak
   ada pembacaan global.
2. **`resolveKiroModelIntent` → `applyKiroThinkingOverride`** memerlukan konversi
   JSON → `ThinkingOverride` bertipe; helper `thinking_override_from_json`.
3. **Urutan prompt sistem: prefix thinking DULU, lalu prompt agentic.** Saya
   sempat membalikkannya; sumber menaruh thinking lebih dulu.
4. **`profileArn` mengikuti aturan tiga cabang**, bukan sekadar "default atau
   tidak": auth `api_key`/`idc`/`external_idp` tidak pernah memakai ARN default
   (milik akun lain → 403 "bearer token invalid"), dan ARN kosong **menghilangkan
   kunci** karena `if (profileArn)` adalah truthiness.
5. **`_kiroUpstreamModel` non-enumerable** di JS, jadi tidak pernah terserialisasi
   — di sini dikembalikan terpisah sebagai `KiroRequestOutput::upstream_model`.
6. **`_toolNameMap` hanya berisi nama yang benar-benar berubah**, dengan arah
   sanitized → original.
7. **Timestamp dirender sendiri** (`civil_from_days`), tanpa crate tanggal, dan
   dibandingkan langsung terhadap `new Date().toISOString()` di JS.
8. **Kegagalan kanonikalisasi mengembalikan `body: None`**, seperti sumber
   mengembalikan `null`, supaya pemanggil menjawab 400 tanpa panggilan upstream.

**Bukti.** `tests/compat/translator-openai-to-kiro-crosscheck.mjs` — 8 body
(lengkap dengan tool pair dan nama tool yang perlu disanitasi; GPT dengan effort
native; ARN account-bound dengan dan tanpa resolusi; gambar dua ejaan + URL
remote; merge user berurutan; assistant-only; body kosong) — **8/8 cocok**,
termasuk `conversationId`, timestamp, dan urutan kunci. Unit test crate: 11 baru.

**Status jalur Kiro.** Response: `kiro_response` (ADR-082) dan `kiro_to_claude`
(ADR-083) selesai; `kiro-to-openai.js` dan `kiro-to-claude.js` kini terport penuh.
Request: `openai_to_kiro` selesai (ADR-084). Sisa satu: `claude-to-kiro.js`
(366 LOC), yang memakai set dependensi sama dan bisa melanjutkan pola ADR-084.

---

## ADR-085 — `claude-to-kiro.js` (request): konverter Claude + `body.system`

**Konteks.** Sisa terakhir jalur Kiro sisi request (ADR-084 §status). Set
dependency identik dengan `openaiToKiroRequest` — model intent, thinking
override, sanitasi nama tool, replay sesi, kanonikalisasi, `profileArn` — jadi
ADR-084 sudah memutuskan semua penyambungan store. Yang benar-benar berbeda
hanya konverter pesan dan penanganan `body.system`.

**Keputusan.**

1. **Helper bersama, bukan salinan.** Ekor pipeline kedua translator dipisah ke
   `openai_to_kiro::finalize_history` (pop `currentMessage`, buang konteks kosong,
   isi `modelId`, merge user berurutan) dan
   `openai_to_kiro::apply_kiro_thinking_override_wrapper`. `claude_to_kiro`
   memanggil keduanya; duplikasi 120 baris dihindari.
2. **Divergensi konverter dipertahankan persis**, semuanya disengaja sumber:
   - string user di-`push` mentah dan baru di-trim saat flush (OpenAI memangkas
     per bagian lalu menggabung);
   - blok teks assistant **disambung tanpa pemisah** (`"ab"+"cd"` → `"abcd"`);
   - `tool_result` tanpa teks jatuh ke `"(image attached)"` bila membawa gambar
     base64, selain itu `JSON.stringify(block.content)`;
   - `body.max_tokens || 32000` — nilai hadir-tapi-falsy (`0`) ikut fallback;
   - `modelId` ditulis langsung saat flush, bukan ditambal di akhir;
   - kunci `images` ditulis **setelah** `userInputMessageContext` di current turn.
3. **`body.system` masuk ke prefix sistem** lewat `extract_claude_system_text`
   (string, atau array string/`{text}` difilter truthy lalu digabung `"\n"`),
   dengan urutan: prefix thinking → prompt agentic → instruksi sistem.
4. **`continuationId` tetap dihitung lalu dibuang** (`let _ = …`), sama seperti
   ADR-084: sumber memang tidak memakainya di payload, hanya mengisi store.
5. **Test unit menguji konverter langsung**, bukan payload akhir. Lapisan replay
   + kanonikalisasi menulis ulang turn tool menjadi teks, sehingga asersi bentuk
   pesan di level payload hanya akan menguji ulang kanonikalisator (sudah
   dicakup ADR-080/081) dan menebak perilaku replay. Asersi end-to-end ada di
   crosscheck, di mana JS adalah oracle.
6. **Tanpa `reqwest`/`tokio`** — Fase 4 masih ditutup.

**Bukti.** `tests/compat/translator-claude-to-kiro-crosscheck.mjs` — 11 body
(`system` array & string; tool_use/tool_result; dua fallback `tool_result`;
blok teks ganda; user berurutan; model agentic+thinking; GPT effort native; ARN
account-bound dengan/tanpa resolusi; `max_tokens: 0`; body kosong) — **11/11
cocok**, termasuk urutan kunci `content, modelId, origin, userInputMessageContext,
images` dan posisi `_toolNameMap`. Unit test crate: 12 baru (157 total di crate,
clippy bersih, `cargo fmt --check` bersih). Crosscheck Kiro lain tetap hijau:
`openai-to-kiro` 8/8, `kiro-to-claude` 5/5, `kiro-session-replay` 16/16,
`session-manager` 55/55, `kiro-conversation` 22/22, `kiro-constants` 13/13,
`kiro-response` 5/5.

**Status jalur Kiro.** Sisi response selesai penuh (`kiro_response` ADR-082,
`kiro_to_claude` ADR-083, `kiro-to-openai` serializer). Sisi request selesai
penuh: `openai_to_kiro` (ADR-084) + `claude_to_kiro` (ADR-085). Tidak ada
translator Kiro yang tersisa untuk diport.

---

## ADR-086 — `executors/kiro.js`: transport jadi parameter, state machine jadi crate

**Konteks.** `KiroExecutor` (1332 LOC) adalah executor terakhir jalur Kiro. Ia
mengimpor `proxyAwareFetch`, `AbortController`, `setTimeout`, `ReadableStream`,
`Response`, `refreshKiroToken`, dan `process.env` — semuanya Fase 4/5. Aturan
kerja melarang `reqwest`/`tokio` sebelum Fase 4.

**Yang diport dan yang tidak.** Diport adalah seluruh bagian yang **memutuskan**
apa yang dikirim/diemitkan; tidak diport adalah transport:

| Bagian | Status |
|---|---|
| `transformEventStreamToSSE` (state machine, ~580 LOC) | **diport** → `transform` |
| `normalizeStopReason`/`stopDisposition`/`mergeStopReason`/`isEllipsisOnly` | **diport** → `stop` |
| `appendRepairInstruction` + konstanta instruksi | **diport** → `repair` |
| `buildHeaders` (termasuk `buildKiroIdentityHeaders`) | **diport** → `headers` |
| `getOrderedBaseUrls`/`buildUrl`/`shouldRetry` | **diport** → `headers` |
| `isShortFutureAction` (7 regex) | **belum** — lihat blocker §3 |
| `attachIntegrityGate`/`runIntegrityRecovery`/`readIntegrityAttempt` | **belum** — timer/controller |
| `execute`/`executeCreateResponse`/`refreshCredentials` | **belum** — fetch |

**Keputusan.**

1. **`reader.read()` diganti parameter.** `TransformState::push_bytes(&[u8])` per
   chunk upstream, `finish()` di EOF. Pemanggil memompa transport. Sama dengan
   pola ADR-055 (`ImageTransport`).
2. **Keluaran adalah string, bukan controller.** Setiap `controller.enqueue(x)`
   menjadi satu entri `TransformOutput::events`, byte-identik dengan
   `encoder.encode(x)`. `onTerminalState` menjadi
   `TransformOutput::terminal_state`.
3. **Komentar keep-alive dipisah sesuai pemiliknya.** `: kiro-validation`
   adalah milik `attachIntegrityGate` (timer 10 dtk) dan **tidak** dipancarkan
   di sini; `: kiro-upstream\n\n` dipancarkan lewat
   `TransformOutput::idle_comment`, satu per pembacaan yang memvalidasi frame
   tetapi tidak menghasilkan delta — persis kondisi JS
   `validatedFrames > framesBefore && chunkIndex === chunksBefore`.
4. **`eventCounts` memakai urutan sisip, bukan `BTreeMap`.** Ini bug nyata yang
   ditangkap crosscheck: `BTreeMap` mengurutkan kunci dan mengubah JSON
   `details.event_counts`. Diganti `EventCounts` (`Vec<(String, u32)>`).
5. **`encodeSSEError` memakai `SSE_DONE` bersama.** Versi pertama saya menulis
   `data: [DONE]\n\ndata: [DONE]\n\n`; crosscheck menangkapnya.
6. **Urutan kunci header dipertahankan** dalam `Vec<(&str, String)>`, bukan
   `HashMap`, karena `Authorization`/`TokenType` ditulis kondisional dan urutan
   itu bagian dari request yang diamati.
7. **`shouldRetry` tidak memasukkan 5xx.** Sumber hanya menambah
   `KIRO_ENDPOINT_FALLBACK_STATUSES` di atas aturan 429 milik `BaseExecutor`;
   5xx ditangani `BaseExecutor` di luar modul ini.

**Blocker konkret (tidak diport, dengan alasan).**

1. **`isShortFutureAction`** — 7 regex dengan lookahead/backreference, termasuk
   `OBSERVED_TRAILING_FUTURE_ACTION` yang bergantung pada teks observasi
   berbahasa Mandarin. Perlu crate `regex` yang sudah ada, tetapi menulis ulang
   pola `\b(?:status|checksum|response|deployment)\s+(?:is|are…)\b` dengan
   semantik Unicode `iu` JS tanpa oracle yang memadai berisiko parity. Tidak
   dipakai jalur `transform`; hanya `runIntegrityRecovery` memakainya.
2. **`attachIntegrityGate` + `runIntegrityRecovery` + `readIntegrityAttempt`** —
   butuh `AbortController`, `setInterval`, `setTimeout`, `Promise.race`, dan
   `BaseExecutor.prototype.execute` (panggilan jaringan ulang). Semua Fase 4/5.
   Logika **keputusan**-nya (`kind` → kode error, `integrityFailureSSE`) siap
   diport setelah transport ada; sekarang belum ada pemanggil yang aman.
3. **`execute`/`executeCreateResponse`** — `fetch` langsung. Fase 4.
4. **`refreshCredentials`** — `refreshKiroToken` (OAuth/SSO). Fase 4/5.

**Bukti.** `tests/compat/kiro-executor-transform-crosscheck.mjs` — 20 kasus,
frame dibangun dengan `encodeEventFrame` asli dari `open-sse/utils/awsEventStream.js`,
dijalankan lewat `KiroExecutor.transformEventStreamToSSE` yang asli: teks +
`end_turn`; reasoning; tag `<thinking>` inline; tool arg objek; tool arg string
bertahap; dua tool dalam satu event; wrapper `tool_call` tanpa nama (drop);
metrics + context + metering; metering tanpa metrics (usage diturunkan); 
`max_tokens` setelah output (length); `max_tokens` tanpa output
(terminal_incomplete); stream kosong; metadata tanpa output; event error
upstream; frame terpotong; prelude CRC rusak; `refusal`; fragment type switch;
frame terpecah lintas pembacaan; batas buffer tool. **60/60 cocok** (event
stream, jumlah frame, dan `terminal_state`).

Catatan metodologi yang mahal: harness pertama saya memanggil
`encodeEventFrame` dengan array pasangan padahal API-nya menerima **objek**,
sehingga setiap frame ber-header kosong dan 20 kasus itu sebenarnya menguji
jalur degenerat "unknown event". Crosscheck tetap melaporkan 60/60 PASS. Setelah
bentuk frame diperbaiki, dua cacat port nyata muncul (`event_counts` urutan,
`encodeSSEError` DONE ganda). **Oracle yang salah bentuk lebih berbahaya daripada
tidak punya oracle** — keduanya sekarang dijaga oleh kasus yang menyebut
`event_counts` dan frame error secara eksplisit.

**Verifikasi.** `cargo test --workspace`: hijau. `cargo clippy --workspace
--all-targets`: 0 warning. `cargo fmt --check`: bersih. Crosscheck Kiro lain
tidak berubah: `kiro-to-claude` 5/5, `openai-to-kiro` 8/8, `claude-to-kiro`
11/11, `kiro-conversation` 22/22, `kiro-constants` 13/13, `kiro-response` 5/5.

**Kandidat berikutnya.** Dengan transport masih terkunci, yang tersisa dan
benar-benar siap adalah unit murni lain di jalur Kiro: `open-sse/utils/proxyFetch.js`
tidak (fetch), `services/tokenRefresh.js` tidak (HTTP). Kandidat murni yang
belum diport dan bisa berdiri sendiri: `open-sse/config/providers.js`'s
`resolveOllamaLocalHost` (kecil), `open-sse/translator/concerns/modality.js`, atau
`open-sse/utils/paramSupport.js` — semuanya masih menunggu `capabilities` yang
sudah ada, jadi perlu diperiksa satu per satu sebelum diklaim siap.

---

## ADR-087 — Sisa `kiro.js` yang murni: heuristik short-final dan keputusan integrity gate

**Konteks.** ADR-086 memport `transformEventStreamToSSE`, stop reason, repair
instruction, dan header/endpoint, lalu mencatat empat blocker. Dua di antaranya
ternyata **tidak** terblokir saat diperiksa ulang: `isShortFutureAction` hanya
butuh crate `regex` yang sudah ada, dan seluruh logika keputusan
`runIntegrityRecovery`/`integrityFailureSSE` bersifat murni — yang butuh
transport hanya loop baca dan retry-nya.

**Keputusan.**

1. **Tujuh regex diport apa adanya**, bukan disederhanakan. Semuanya memakai
   flag `i` di JS; di Rust itu harus ditulis `(?i)` eksplisit — **ini bug nyata
   pertama**: tanpa `(?i)`, "I will verify" tidak cocok dan crosscheck menangkap
   45 kasus gagal.
2. **`\b` ditulis `(?-u:\b)`.** Di ECMAScript `\b` tetap batas kata **ASCII**
   meski flag `u` aktif (`\w` = `[A-Za-z0-9_]`), sedangkan `regex` Rust memakai
   batas kata Unicode. Tanpa penyesuaian ini, "I will verify5" atau teks
   beraksen akan berperilaku beda. Ada lima entri input khusus untuk itu.
3. **Panjang diukur dalam unit UTF-16**, bukan `chars()`: `text.length` di JS
   menghitung code unit, jadi emoji bernilai 2 dan batas 800 bisa tercapai lebih
   cepat daripada hitungan `chars()`.
4. **`’` → `'` dinormalisasi setelah trim**, sesuai urutan sumber.
5. **`integrity` memisahkan dua kelas verdict.** `readIntegrityAttempt`
   mengembalikan `terminal_stop` **sebelum** `safeDiagnostics` dibangun ketika
   batas byte terlampaui, sehingga klasifikasi tidak pernah berjalan. Karena itu
   ada dua pintu masuk: `read_attempt_verdict(.., ReadOutcome)` untuk pemanggil
   yang menegakkan batas byte, dan `classify_attempt` untuk sisanya. Memakai
   `classify_attempt` langsung untuk kasus overflow menghasilkan
   `kiro_unknown_stop_reason`, bukan `kiro_integrity_buffer_exceeded`.
6. **`attempts` pada frame retry tidak difilter `filter(Boolean)`.** Sumber
   menulis `[first.diagnostics, second.diagnostics].filter(Boolean)`; kedua
   diagnostics selalu ada di jalur ini, jadi keduanya selalu ikut. Perilaku
   itu dipertahankan tanpa menambah cabang yang tidak pernah tercapai.
7. **`has_tool_calls` bukan turunan rencana event.** Nilainya adalah apa yang
   **diemitkan** transformer; tool yang gugur validasi tidak menghasilkan call.
   Crosscheck menurunkannya dari `response_state === "valid_tool"`, bukan dari
   daftar `toolUseEvent`.

**Yang tetap terblokir (tidak berubah).** `attachIntegrityGate` (timer,
`AbortController`, ReadableStream), loop baca `readIntegrityAttempt`, retry
`BaseExecutor.prototype.execute`, `execute`/`executeCreateResponse`
(`proxyAwareFetch`), dan `refreshCredentials` (`refreshKiroToken`) — semuanya
butuh `reqwest`/`tokio` (Fase 4) atau API stream Node. Batas port berhenti tepat
di situ; modul `integrity` menyediakan keputusan yang nanti tinggal disambungkan
ke pembacaan nyata.

**Bukti.**

- `tests/compat/kiro-executor-short-final-crosscheck.mjs` — 45 input, oracle
  adalah `readIntegrityAttempt` asli pada stream satu-event (predikatnya privat,
  jadi verdict dipakai sebagai sinyal). Mencakup ketujuh regex sendirian, kedua
  escape klausa hasil, penanda `USER_WAIT`/`COMPLETED_FINAL`/`RESULT_EVIDENCE`,
  batas 800 unit UTF-16, tanda tangan `OBSERVED_TRAILING_FUTURE_ACTION`,
  normalisasi `’`, dan lima kasus batas kata ASCII. **45/45 cocok.**
- `tests/compat/kiro-executor-integrity-crosscheck.mjs` — 12 rencana stream,
  oracle `readIntegrityAttempt` + `integrityFailureSSE` asli. **43/43 cocok**
  (`kind`, `repairable`, `instruction`, dan kode error yang dibaca dari frame).
- Unit test crate: 39 (15 baru untuk `integrity`, sisanya `repair`/`stop`/
  `transform`/`headers`). `cargo test --workspace` hijau,
  `cargo clippy --workspace --all-targets` 0 warning, `cargo fmt --check` bersih.
- Crosscheck lama tidak berubah: `kiro-executor-transform` 60/60, dan seluruh
  crosscheck translator Kiro dari ADR-082–085 tetap hijau.

**Catatan metodologi.** Crosscheck integrity sempat melaporkan PASS pada kasus
overflow yang sebenarnya tidak sebanding: harness saya memakai `maxToolBytes: 16`
sementara `readIntegrityAttempt` selalu menurunkan `floor(maxBytes / 2)`; dua
jalur itu membaca stream dengan batas berbeda dan verdict-nya tidak bisa
dibandingkan. Setelah diturunkan dengan cara yang sama, ketidakcocokan
`terminal_stop` vs `complete` muncul dan mengungkap pemisahan Kelas verdict di
§5. Ketiga crosscheck sekarang memakai **satu** deskripsi input untuk kedua sisi.

**Kandidat berikutnya.** Jalur Kiro kini selesai sampai batas transport. Unit
murni berikutnya yang belum diperiksa dan tidak menyentuh transport:
`open-sse/utils/awsEventStream.js` versi **encode** untuk payload error
(sudah ada di `aws-core`), atau `open-sse/translator/concerns/modality.js` dan
`open-sse/utils/paramSupport.js` — keduanya masih perlu diperiksa kebergantungan
`capabilities`-nya sebelum diklaim siap.

---

## ADR-088 — `translator/concerns/modality.js`: mutasi in-place, `caps` sebagai parameter

**Konteks.** Kandidat unit murni setelah jalur Kiro selesai (ADR-087).
Pemanggil tunggalnya `open-sse/handlers/chatCore.js:187`, yang sudah memegang
`caps` hasil `getCapabilitiesForModel`. Artinya modul ini **tidak** membutuhkan
port `providers/capabilities.js` baru — objeknya cukup jadi parameter, persis
seperti yang sudah dilakukan sumber sendiri.

**Keputusan.**

1. **Mutasi dipertahankan.** Sumber mengubah `body` di tempat dan mengembalikan
   boolean; port menerima `&mut Value` dan mengembalikan boolean yang sama. Body
   tidak dikloning, jadi urutan kunci yang bertahan pada objek tidak berubah.
2. **`caps[cap] === false` ketat.** Kunci yang hilang (`undefined`) dan nilai
   non-`false` (termasuk string `"false"`) mempertahankan blok. Diuji eksplisit
   lewat satu kasus yang hanya menyebut `audioInput`.
3. **Placeholder ditambahkan di akhir**, satu per modalitas dalam urutan
   kemunculan pertama (`Set` di JS), bukan disisipkan di posisi blok yang
   dibuang. Urutan ini diuji dengan kasus `file` lalu `image_url`.
4. **`isLast` memakai indeks array asli.** Giliran yang seluruh isinya terbuang
   tetap dianggap giliran terakhir dan mendapat placeholder penjelas.
5. **Nilai balik berarti "ada yang bisa dibuang", bukan "ada yang berubah".**
   Jalur non-fast-exit selalu `true` walau tidak ada blok yang cocok; format yang
   tidak dikenal jatuh ke stripper OpenAI.
6. **Tiga perbedaan bentuk placeholder antar-format dipertahankan:**
   `{type:"text"}` (OpenAI/Claude), `{type:"input_text"}` (Responses),
   `{text}` **tanpa kunci `type`** (Gemini/Vertex).
7. **Antigravity hanya membaca `body.request.contents`.** `body.contents` di
   level atas diabaikan; kasus uji memuat keduanya untuk membuktikannya.

**Crate baru, bukan tambahan ke crate lama.** `modality-core` hanya bergantung
pada `serde_json` dan `formats-core`, jadi tidak ada risiko tarik-menarik
dependensi dengan translator.

**Bukti.** `tests/compat/modality-crosscheck.mjs` — 30 kasus, oracle modul JS
asli; dibandingkan **boolean dan body hasil mutasi** (bukan hanya boolean), jadi
urutan placeholder dan penghapusan kunci ikut terjaga. **60/60 cocok**
(2 asersi per kasus). Kasus mencakup ke-13 format, kunci caps yang hilang,
`attachments`/`experimental_attachments`/`images`, string content, body tanpa
`messages`, mime non-string, `parts` bukan array, dan `body`/`caps` null.
Unit test crate: 15. `cargo test --workspace` hijau,
`cargo clippy --workspace --all-targets` 0 warning, `cargo fmt --check` bersih.

**Dependency yang masih menghalangi.** Tidak ada untuk modul ini. Yang belum
bisa diport tetap sama seperti ADR-086/087: transport `kiro.js`
(`proxyAwareFetch`, `AbortController`, timer), dan `chatCore.js` yang menjadi
pemanggil `stripUnsupportedModalities` — itu Fase 5/6.

**Kandidat berikutnya.** `open-sse/utils/paramSupport.js` sudah selesai menurut
instruksi sesi; `modality` kini juga. Sisa kandidat murni yang belum diperiksa:
`open-sse/translator/concerns/image.js` (`parseDataUri` sudah ada, perlu dicek
apakah ada ekspor lain yang belum), dan `open-sse/config/runtimeConfig.js`
(sebagian sudah diport ke `config-core`; perlu diperiksa sisa ekspornya).
Keduanya harus diperiksa lebih dulu, bukan diasumsikan siap.

---

## ADR-089 — `image.js` sudah lengkap; sisa `runtimeConfig.js` dan satu divergensi `i64`

**Konteks.** Dua kandidat diperiksa dalam satu batch.

**1. `translator/concerns/image.js` — tidak ada yang perlu diport.**
Tiga ekspornya: `encodeDataUri`, `parseDataUri`, `fetchImageAsBase64`. Dua yang
pertama sudah ada di `schema-translator/src/concerns/image.rs`
(`encode_data_uri`, `parse_data_uri`) dan sudah di-crosscheck oleh
`image-pure-crosscheck.mjs`/`image-fetch-crosscheck.mjs` (ADR-054/055). Yang
ketiga sudah diport sebagai `fetch_image_as_base64` dengan transport sebagai
parameter dan memang terblokir pada transport (ADR-055). Tidak ada duplikasi
yang dibuat; tidak ada kode baru untuk modul ini.

**2. `config/runtimeConfig.js` — sisa di luar `config-core`.** Konstanta yang
sudah ada (`CACHE_TTL`, `MEMORY_CONFIG`, `SEARXNG_URL`, keempat timeout stream,
`STALE_SOCKET_*`, `SKIP_PATTERNS`, `DEFAULT_RETRY_CONFIG`, `RETRY_CONFIG`,
`isFreshSocketReplayEnabled`) tidak diubah. Yang ditambahkan:

| Ekspor | Status sebelum | Sekarang |
|---|---|---|
| `HTTP_STATUS` | belum ada | `HTTP_STATUS` (12 pasangan, urutan objek) + 12 konstanta |
| `resolveKeepAliveTimeouts` | belum ada | `resolve_keep_alive_timeouts` |
| `resolveRetryEntry` | hanya bentuk objek bertipe `u32`/`i64` | semua bentuk, kembalian `Value` |

**Keputusan.**

1. **`resolveRetryEntry` tidak melakukan coercion, jadi tipenya `Value`.**
   Oracle menunjukkan `{attempts: "3"}` **mempertahankan string** dan `-3` tetap
   `-3`; hanya bentuk objek yang tadinya diport, dengan `u32`, yang akan
   membulatkan keduanya secara diam-diam. Kembalian sekarang
   `serde_json::Value` dengan `attempts`/`delayMs` apa adanya, mengikuti `||`
   dan `!= null` milik JS — `0`, `""`, `false`, `null` semuanya falsy untuk
   `attempts`, sedangkan hanya `null`/absen yang jatuh ke default untuk
   `delayMs`.
2. **`env_ms` tidak boleh fallback saat angka melebihi `i64`.** `parseInt`
   menyimpan semua digit dan hanya `Number.isFinite` yang menyaring, jadi
   `999999999999999999999` adalah angka positif yang sah di JS. Implementasi
   lama menganggap overflow sebagai "tidak valid" dan diam-diam memakai default
   4000 ms; itu bug nyata yang ditangkap crosscheck.
3. **Divergensi yang dinyatakan, bukan disembunyikan: nilai > `i64::MAX`
   saturasi.** `i64` tidak bisa menyimpan `1e21`. Crosscheck **menguji kasus itu
   secara eksplisit** terhadap `9223372036854775807`, bukan membuangnya, supaya
   perbedaan ini terlihat dan tidak bisa jadi regresi diam-diam. Semua nilai yang
   mungkin dibawa env sungguhan jauh di dalam rentang dan cocok persis.
4. **`HTTP_STATUS` disimpan sebagai tabel berurutan**, bukan `match`, karena
   urutan kunci objek ikut diuji.

**Bukti.** `tests/compat/runtime-config-crosscheck.mjs` — 21 bentuk input
`resolveRetryEntry` (null, undefined, `0`, `5`, `-3`, `true`, `"3"`, `[]`, `{}`,
`attempts` string/null/array/objek, `delayMs` `0`/null/negatif) + 9 nilai env
keep-alive (absen, kosong, `0`, negatif, non-angka, valid, berspasi, overflow) +
`HTTP_STATUS` + `RETRY_CONFIG.delayMs` — **32/32 cocok**. Unit test
`config-core`: 75 total (7 baru). `cargo test --workspace` hijau,
`cargo clippy --workspace --all-targets` 0 warning, `cargo fmt --check` bersih.
`modality-core` (ADR-088) tidak berubah: crosscheck 60/60 tetap hijau.

**Catatan proses.** Saat menulis ulang `resolve_retry_entry` saya sempat
menghapus blok `HTTP_STATUS`/keep-alive yang baru ditambahkan, dan build
menangkapnya segera lewat contoh `emit_runtime_config`. Tidak ada yang bertahan
di keadaan rusak.

**Kandidat berikutnya (belum diperiksa).** `open-sse/config/mediaConfig.js`
(`MAX_IMAGE_BYTES`, `FETCH_TIMEOUT_MS`, `IMAGE_SIGNATURES`, `BLOCKED_HOSTS`) —
dipakai `fetchImageAsBase64` yang sudah diport sebagian, jadi perlu dicek apakah
tabelnya sudah ada di `config-core/src/media.rs`. Setelah itu
`open-sse/utils/sseConstants.js` (sebagian sudah ada di `utils-core/src/sse.rs`).

---

## ADR-090 — Dua kandidat batch ternyata sudah lengkap; `reasoningContentInjector.js` diport dengan aturan registry sebagai parameter

**Konteks.** Batch diminta memeriksa `config/mediaConfig.js` dan
`utils/sseConstants.js`.

**1. `mediaConfig.js` — tidak ada celah.** Keempat ekspornya sudah ada di
`config-core/src/media.rs` (`MAX_IMAGE_BYTES`, `FETCH_TIMEOUT_MS`,
`IMAGE_SIGNATURES` dengan `verify_webp`, `BLOCKED_HOSTS` + `is_blocked_host`),
dan `config-crosscheck.mjs` sudah membandingkan nilai, urutan tanda tangan, dan
keanggotaan host — PASS (diverifikasi ulang, bukan diasumsikan). Satu perbedaan
bentuk disengaja dan sudah tercatat di modulnya: `BLOCKED_HOSTS` adalah slice
terurut, bukan `Set`, karena satu-satunya konsumen adalah uji keanggotaan.

**2. `sseConstants.js` — tidak ada celah.** `SSE_DONE`, `SSE_HEADERS`,
`SSE_HEADERS_NO_BUFFER`, `SSE_HEADERS_CORS` semuanya ada di `utils-core/src/sse.rs`
dengan urutan penyisipan dipertahankan, dan `utils-crosscheck.mjs` sudah
membandingkannya — PASS.

Karena tidak ada pekerjaan tersisa di keduanya, batch dilanjutkan ke unit murni
berikutnya yang **belum** punya padanan Rust.

**3. `utils/reasoningContentInjector.js` (76 LOC) — diport.**

Dependency sesungguhnya adalah `PROVIDERS[provider].reasoningInject` dari
registry provider, yang **belum diport** (masuk w1 di `MIGRATION_PLAN.md`).
Registry punya 106 entri dan hanya 4 membawa field itu. Alih-alih memport
registry 106 entri demi satu field, aturan itu dijadikan **parameter** — pola
yang sama dengan `caps` di ADR-088.

**Keputusan.**

1. **`provider_rule` menerima objek `reasoningInject` yang sudah diekstrak.**
   Pemanggil Rust menyerahkan `PROVIDERS[p].reasoningInject` miliknya; modul ini
   tidak membaca tabel apa pun. Skema `scope` yang tidak dikenal berarti "tidak
   ada aturan", persis `providerRuleFor` yang mengembalikan `undefined`.
2. **`providerRule || modelRule`** — aturan registry menang walau model akan
   memilih `toolCalls`. Diuji dengan `minimax` + `kimi-k2`.
3. **`typeof rc === "string" && rc.length > 0` ketat.** `reasoning_content`
   bernilai angka **ditimpa** placeholder; hanya string tak-kosong yang
   dipertahankan. Diuji dengan `42`.
4. **Alias DeepSeek V4 Pro berjalan sebelum aturan**, dan hanya untuk
   `provider === "deepseek"`. `-max` menulis `reasoning_effort: "max"`, `-none`
   **menghapus** kunci itu (bukan menulis `null`), sementara kunci lain di
   `extra_body` dan `thinking` dipertahankan.
5. **`{ ...body, messages }` mempertahankan posisi kunci**; setiap pesan yang
   disuntik adalah objek baru, bukan mutasi di tempat.

**Bukti.** `tests/compat/reasoning-inject-crosscheck.mjs` — **253/253 cocok**.
11 bentuk body × (4 provider ber-`reasoningInject` + `openai`, `anthropic`, dan
provider rekaan) untuk jalur aturan provider, ditambah 10 model × 11 body untuk
jalur aturan model, ditambah jalur alias. Yang penting: tabel
`reasoningInject` **dienumerasi dari registry JS yang hidup**, bukan dari daftar
tulisan tangan — jadi registry yang menambah atau menghapus field itu akan
tertangkap sebagai mismatch, bukan drift diam-diam. Unit test crate: 13.
`cargo test --workspace` hijau, `cargo clippy --workspace --all-targets`
0 warning, `cargo fmt --check` bersih.

**Blocker konkret yang tersisa untuk modul ini.** Tidak ada — modulnya lengkap
dan independen. Yang masih terblokir adalah pencariannya nanti di jalur chat:
`executors/default.js` dan `executors/opencode.js` memanggilnya, dan keduanya
butuh transport (Fase 4/5). Itu di luar cakupan unit ini.

**Kandidat berikutnya (belum diperiksa).** Sisa `open-sse/utils/*.js` tanpa
padanan Rust: `bypassHandler.js` (313), `kiroCreateResponse.js` (381),
`streamHandler.js` (260), `writableDataDir.js` (30), lalu
`cursorProtobuf.js` (1123) dan `proxyFetch.js` (597) yang keduanya terblokir
transport/framing biner. `writableDataDir.js` (30 LOC) adalah kandidat terdekat,
tetapi menyentuh filesystem — perlu dicek dulu apakah masuk Fase 1–3.

---

## ADR-091 — `writableDataDir`, bagian murni `kiroCreateResponse`, dan `detectFormat`

**Konteks.** Batch tiga kandidat. Filesystem sudah dipakai pada fase ini
(`db-core/src/paths.rs`, `identity/jwt_secret.rs` menulis berkas di bawah
direktori data), jadi `writableDataDir.js` diizinkan.

**1. `utils/writableDataDir.js` — diport penuh.** → `utils-core/src/writable_data_dir.rs`

- `candidates()` memisahkan kandidat dari environment, sehingga urutannya bisa
  diuji tanpa menyentuh proses: `DATA_DIR` (kosong dibuang oleh `filter(Boolean)`),
  `~/.9router`, `<tmp>/9router`.
- `first_writable()` mencoba tiap kandidat dengan `create_dir_all` + probe tulis;
  yang pertama berhasil dipakai, dan `cwd` jadi fallback terakhir — bukan error.
- **Probe berkas, bukan `metadata().readonly()`.** `fs.accessSync(W_OK)`
  menghormati UID/GID nyata; mode bit akan menyebut direktori milik root
  "writable" dari proses non-root. Keputusan yang sama sudah diambil
  `identity/jwt_secret.rs`. Probe diberi nama unik dan dihapus setelah dicek.
- Hasil di-cache per proses lewat `OnceLock`, seperti variabel `cached`.

**2. `utils/kiroCreateResponse.js` — tiga fungsi murni diport, transformer tidak.**
→ `utils-core/src/kiro_create_response.rs`

`buildKiroCreateResponseUrl`, `buildKiroCreateResponseBody`, dan
`buildKiroCreateResponseHeaders` diport. `transformCreateResponseStreamToSSE`
**tidak**: ia menarik dari `ReadableStream`, dan itu pekerjaan transport Fase 5.
Tidak ada fungsi yang diport bergantung padanya.

Detail parity yang mahal kalau salah:
- Region disambung ke hostname yang membawa bearer token, jadi harus lolos
  `AWS_REGION_PATTERN` **dan** ada di `KIRO_RUNTIME_REGIONS`; selain itu
  `us-east-1`.
- Spread kondisional (`...(cond ? {k} : {})`) hanya menyisipkan kunci ketika
  kondisinya benar — kunci **absen**, bukan `null`.
- `JSON.stringify(c.input ?? {})`: string dilewatkan apa adanya, objek
  di-stringify, `undefined` menjadi `{}`.
- `body.profileArn` menang atas `credentials.providerSpecificData.profileArn`.

**3. `services/provider.js`'s `detectFormat` — diport.** → `formats-core`

Ini gap nyata yang memblokir `bypassHandler.js`: modul itu mengimpornya dan
tidak ada padanan Rust. Signature-nya `detect_format(&Value) -> &'static str`,
murni. Dua perilaku yang mudah "diperbaiki" secara keliru dan sengaja
dipertahankan: uji indikator OpenAI berjalan **sebelum** uji Claude, dan memakai
`!== undefined` untuk mayoritas field sehingga `{n: 0}` serta `{logprobs: null}`
memilih `openai`.

**Blocker yang tersisa (konkret).**

- `bypassHandler.js` **belum diport**. Bagian deteksinya kini murni dan siap,
  tetapi `handleBypassRequest` mengembalikan `{success, response: new Response(...)}`
  dan merangkai `translateResponse` + `formatSSE` di dalamnya. Memport hanya
  pendeteksinya berarti mengubah kontrak ekspor sumber (aturan kerja melarang
  itu), sedangkan memport bagian responsnya butuh `Response`/`ReadableStream`.
  Karena itu unit ini dibiarkan utuh sampai Fase 5.
- `transformCreateResponseStreamToSSE` — stream transform, Fase 5.

**Bukti.**

- `tests/compat/kiro-create-response-crosscheck.mjs` — 11 region (termasuk
  trim, huruf besar, panjang 31/32, underscore), 12 body (gambar tanpa
  `format`, `toolResult` tanpa `content`, `currentMessage: null`, reasoning
  kosong, `output_config.effort` mengalahkan `reasoning.effort`), dan 8 bentuk
  credentials × 2 body untuk header — **38/38 cocok**, termasuk urutan kunci
  header.
- `tests/compat/detect-format-crosscheck.mjs` — 40 body mencakup keempat
  cabang, `null` vs absen untuk setiap field indikator, isi blok pertama bukan
  teks, `model` berslash, dan `messages` bukan array — **40/40 cocok**.
- Unit test crate: `utils-core` 7 (writable) + 13 (kiro create) + `formats-core`
  yang sudah ada. `cargo test --workspace` hijau, `cargo clippy --workspace
  --all-targets` 0 warning, `cargo fmt --check` bersih.
- Crosscheck lama tidak berubah: `formats-crosscheck`, `reasoning-inject`,
  `modality`, `runtime-config` semuanya rc=0.

**Catatan proses.** Saya sempat melaporkan `formats-crosscheck` gagal; ternyata
skrip loop saya membentuk nama berkas `formats-crosscheck-crosscheck.mjs` karena
mengasumsikan semua berkas berakhiran `-crosscheck`. Crosscheck-nya sendiri
selalu rc=0. Kesalahan ada di harness, bukan di kode.

**Kandidat berikutnya.** `open-sse/utils/streamHandler.js` (260 LOC) dan
`bypassHandler.js` tersisa sampai transport ada. Yang masih belum diperiksa dan
mungkin murni: `open-sse/services/provider.js` sisanya
(`resolveOpenAICompatibleApiType`, `isOpenAICompatible`) — perlu dicek dulu
apakah `PROVIDERS`/`providers/shared.js` menghalangi.

---

## ADR-092 — `services/provider.js` helper murni, dan bug `messages` bentuk string

**Konteks.** Sisa ekspor `provider.js` setelah `detectFormat` (ADR-091).

**Yang diport** → `formats-core/src/provider_helpers.rs`:

| JS | Rust | Registry? |
|---|---|---|
| `resolveOpenAICompatibleApiType` | `resolve_openai_compatible_api_type` | tidak |
| `isOpenAICompatible` / `isAnthropicCompatible` (privat) | `is_openai_compatible` / `is_anthropic_compatible` | tidak |
| `isLastMessageFromUser` | `is_last_message_from_user` | tidak |
| `hasThinkingConfig` | `has_thinking_config` | tidak |
| `normalizeThinkingConfig` | `normalize_thinking_config` | tidak |

Tidak satu pun membaca `PROVIDERS`, jadi registry tidak perlu diport — sesuai
batasan "jangan memport seluruh registry demi dua fungsi".

**Yang sengaja tidak diport.** `getTargetFormat`, `resolveTransport`, dan
`getProviderConfig` membaca `PROVIDERS[provider]` (registry 106 entri). Ketiganya
tetap di JS sampai registry diport; tidak ada ekspor lain yang bergantung pada
mereka.

**Bug nyata yang ditangkap oracle.** `isLastMessageFromUser` memakai
`!messages?.length`, bukan "apakah ini array". Untuk `messages: "abc"` — string
non-kosong — JS melaporkan **`false`** karena `length` bernilai 3 dan
`lastMsg?.role` membaca properti sebuah karakter. Port pertama saya memperlakukan
semua non-array sebagai "tidak ada pesan" dan mengembalikan `true`, yang juga
membuat `normalizeThinkingConfig` salah menghapus `thinking`. Diukur langsung
terhadap sumber untuk lima bentuk (`"abc"`, `""`, `5`, `{a:1}`, `"not-an-array"`)
lalu diperbaiki, dengan test regresi.

**Perilaku lain yang dipertahankan:**
- `apiType` tersimpan hanya otoritatif untuk dua string persis `"chat"` /
  `"responses"`; `"Chat"`, `null`, angka, dan array jatuh ke aturan substring id.
- Substring `provider.includes("responses")` case-sensitive dan bebas posisi.
- `body.messages || body.contents`: array `[]` truthy di JS, jadi ia menang atas
  `contents` yang berisi.
- `normalizeThinkingConfig` membaca ulang pesan terakhir alih-alih memakai
  `isLastMessageFromUser`, sehingga peran `tool` (hasil tool OpenAI melanjutkan
  giliran user) mempertahankan `thinking`.

**Bukti.** `tests/compat/provider-helpers-crosscheck.mjs` — 10 provider ×
9 bentuk credentials untuk `apiType`, 15 body untuk `isLastMessageFromUser`,
9 untuk `hasThinkingConfig`, 10 untuk `normalizeThinkingConfig` (termasuk
`messages` berupa string) — **124/124 cocok**. Unit test crate: 12 di modul ini
(`formats-core` 16 total). `cargo test --workspace` hijau,
`cargo clippy --workspace --all-targets` 0 warning, `cargo fmt --check` bersih.

**Catatan metodologi.** Dua asersi unit test saya salah tebak (`contents`-saja
tetap menghapus `thinking`; `messages` string bukan `true`) dan keduanya
dikoreksi dari oracle, bukan dari penalaran. Satu-satunya cacat port yang nyata
adalah bentuk string di atas.

**Kandidat berikutnya.** `getTargetFormat`/`resolveTransport` menunggu registry
provider. `streamHandler.js` dan `bypassHandler.js` menunggu transport —
jangan dimulai.

---

## ADR-093 — `emptyFailover` dan `capacityAdapter`: dua unit murni, dua bug kontrak

**Konteks.** Inventaris ulang berdasarkan simbol ekspor (bukan nama berkas, yang
menghasilkan false negative seperti `accountFallback`). Dua kandidat terkuat yang
belum tertangani dan punya pemanggil nyata: `services/emptyFailover.js` dan
`services/capacityAdapter.js`.

**1. `emptyFailover.js` → `sse-framing-core/src/empty_failover.rs`**

Diport: `deltaHasClientContent`, `inspectSSELine` (tiga format klien), `scanSSEBuffer`,
`isNoRetryFinish`. Tidak diport: `peekStreamForContent`/`reconstructStream` (stream I/O).

Sinyalnya **struktural**, bukan enum: "stream berakhir tanpa frame konten". Karena
itu `delta.role` dan `reasoning_content` sengaja tidak dihitung konten — sebuah
think-then-abort hanya menghasilkan reasoning dan harus tetap jatuh ke kandidat
berikutnya.

**2. `capacityAdapter.js` → `config-core/src/capacity_adapter.rs`**

Diport: kelima fungsi pool + `stripHistoryForContext`. `modelSatisfies` memanggil
`getCapabilitiesForModel`, yang di sini adalah parameter (`Fn(&str,&str) -> Value`)
sehingga modul tidak membaca tabel apa pun. `withCapacityAdapterStripping` tidak
diport — ia mengembalikan closure yang memanggil callback dengan `...rest`, dan
memport-nya berarti mengubah kontrak ekspor.

**Bug kontrak yang ditangkap oracle:**

1. **`augmentModelsWithCapacityAdapter(null, …)` mengembalikan `null`, bukan
   `[]`.** Sumber mengembalikan **nilai pemanggil apa adanya** untuk input
   non-array. Signature Rust saya memakai `&[String]`, yang memaksa `[]` dan
   membuat hasilnya berbeda secara teramati. Diperbaiki menjadi
   `Option<&[String]> -> Option<Vec<String>>`; `None` masuk `None` keluar, dan
   `Some(vec![])` tetap berbeda dari `None`.
2. **`stripHistoryForContext` memakai `body.contents` ketika `messages` tidak ada**,
   dan `contents` boleh berbentuk `parts` bukan `content` — `contentOf` adalah
   `m.content ?? m.parts`. Keduanya diuji.

**Bukti.** `tests/compat/empty-failover-crosscheck.mjs` — 19 delta, 38 baris SSE
(OpenAI/Claude/Responses, termasuk `response.incomplete` dengan dan tanpa
`incomplete_details`), 7 sapuan buffer, 10 nilai no-retry — **72/72 cocok**.
`tests/compat/capacity-adapter-crosscheck.mjs` — 12 setelan × 5 kunci, 12
flatten, 24 strategi, 72 strategi aktif, 300 augment (5 tabel caps × 5 daftar
model × 12 setelan), 9 strip — **477/477 cocok**. Untuk `augment`, kedua sisi
memakai **stub `getCapabilitiesForModel` yang sama** dari tabel kasus, sehingga
perbandingannya mengisolasi logika adapter dari tabel kapabilitas asli.

Unit test crate: `sse-framing-core` 8 baru, `config-core` 13 baru (88 total).
`cargo test --workspace` hijau, `cargo clippy --workspace --all-targets`
0 warning, `cargo fmt --check` bersih.

**Catatan proses.** Dua asersi unit test saya salah tebak dan dikoreksi dari
oracle, bukan dari penalaran: closure `caps` di test menerima model **setelah**
split provider (`"vision-model"`, bukan `"oc/vision-model"`), dan saya sempat
menambahkan `let _ = required;` yang men-shadow pemakaian sebenarnya. Berkas stub
kapabilitas juga bocor sekali karena `unlink` asinkron kalah balapan dengan
`process.exit`; sekarang sinkron.

**Kandidat berikutnya (belum diperiksa).** `services/webLoginConfig.js` (86 LOC,
tabel konfigurasi) dan `services/browserProfileCache.js` (86 LOC, filesystem —
fase memungkinkan, tapi `rmSync` perlu kejelasan efek samping). `capacityAdapter`
masih menyisakan `withCapacityAdapterStripping` yang butuh kontrak closure.

---

## ADR-094 — `webLoginConfig` dan `browserProfileCache`: closure jadi parameter, satu divergensi dinyatakan

**Konteks.** Dua kandidat batch, keduanya belum punya padanan Rust (diperiksa
lewat simbol ekspor, bukan nama berkas).

**1. `services/webLoginConfig.js` → `config-core/src/web_login_config.rs`**

Tabel enam provider diport sebagai data statis (`WebLoginConfig` /
`TokenSource`), plus `getWebLoginConfig` dan `listWebLoginProviders`.

Dua entri membawa **closure JS**, yang tidak bisa menjadi data:
`deepseek-web.validateToken` dan `uc-web`'s per-source `validateCookie`. Keduanya
diparameterkan sebagai enum validator (`TokenValidator` / `CookieValidator`) dengan
implementasi Rust setara (`validate_token_deepseek`,
`validate_cookie_positive_number`), dan `is_source_ready` menjalankan kaskade
persis seperti `harvest`: `optional` menang lebih dulu, lalu nilai kosong gagal,
lalu validator sumber, lalu validator provider.

Satu perilaku `deepseek` yang mudah salah: **`JSON.parse` yang gagal bukan
penolakan** — ia jatuh ke uji panjang string mentah.

**Divergensi yang dinyatakan, bukan disembunyikan.** `getWebLoginConfig` adalah
`WEB_LOGIN_CONFIGS[id] || null` pada object literal, jadi `"constructor"`,
`"toString"` dan `"__proto__"` mengembalikan **anggota yang diwarisi** (fungsi
atau objek truthy), bukan `null`. Oracle membuktikannya: 3 dari 72 asersi gagal
ketika port saya mengembalikan `None`. Rust tidak punya tipe untuk sebuah fungsi
JS, jadi port ini menjawab `"absen"`. Crosscheck kini **menguji divergensi itu
dengan nama**, supaya perbedaannya terlihat dan tidak bisa berubah diam-diam.
Ini pengaruh yang hanya bisa muncul dari masukan non-provider; jalur nyata selalu
memakai id terdaftar.

**2. `services/browserProfileCache.js` → `utils-core/src/browser_profile_cache.rs`**

Diport penuh: `CACHE_DIRS`, `directorySize`, `pruneProfileCaches`, `formatBytes`.

`rmSync(target, {recursive, force})` dipetakan ke `remove_dir_all` (direktori)
atau `remove_file` (berkas di path itu, yang `force` juga cakup). Detail yang
dipertahankan:

- `freedBytes` adalah ukuran **sebelum** penghapusan, bukan selisih.
- Entri hanya masuk `removed` bila penghapusan **berhasil**; berkas terkunci
  dibiarkan untuk prune berikutnya.
- `directorySize` menelan semua galat sebagai `0`, termasuk berkas yang hilang
  di tengah penelusuran.
- `entry.isDirectory()` memakai tipe dirent itu sendiri, jadi symlink ke
  direktori diperlakukan sebagai berkas — sama seperti sumber.
- Hanya sepuluh direktori yang bisa dibangun ulang yang disentuh; `Cookies`,
  `Local Storage`, `IndexedDB`, `Login Data`, `Preferences` sengaja tidak ada di
  daftar. Ada test yang menegakkan itu.

**Bukti.**

- `tests/compat/web-login-config-crosscheck.mjs` — tabel (urutan provider,
  setiap `loginUrl`/`cookieDomain`/`credentialFrom`, nama dan `optional` tiap
  sumber, keberadaan validator), 17 nilai validator untuk kedua closure asli,
  dan 12 kasus kesiapan — **72/72 cocok** (72 termasuk 3 asersi divergensi).
- `tests/compat/browser-profile-cache-crosscheck.mjs` — 14 nilai `formatBytes`
  dan 6 pohon direktori. Setiap sisi memangkas **salinannya sendiri**, lalu isi
  pohon yang tersisa dibandingkan, sehingga "state sesi selamat" benar-benar
  diuji, bukan sekadar "panggilan mengembalikan nilai" — **21/21 cocok**.
  `CACHE_DIRS` dibandingkan dengan membaca berkas sumbernya, karena daftar itu
  privat di JS.

Unit test crate: `config-core` 6 baru, `utils-core` 6 baru. `cargo test
--workspace` hijau, `cargo clippy --workspace --all-targets` 0 warning,
`cargo fmt --check` bersih.

**Blocker yang tersisa.** `webLogin.js` (244 LOC) pemanggil kedua modul ini tetap
terblokir: ia memakai Playwright (`chromium.launchPersistentContext`) dan sesi
browser hidup. `startWebLogin`/`harvest` termasuk Fase 5.

**Kandidat berikutnya (belum diperiksa).** `services/lazyRuntime.js` (134 LOC,
`spawn` + dynamic require) — kemungkinan terblokir proses. `services/grokTlsClient.js`
(89) dan `services/webIdentity.js` (236) perlu dibaca dulu sebelum diklaim.

---

## ADR-095 — `webIdentity`/`grokTlsClient` bagian murni; `lazyRuntime` terblokir penuh

**Konteks.** Tiga kandidat diperiksa. Hasil audit berbeda tajam satu sama lain.

### Selesai — `utils-core/src/web_identity.rs`

| JS | Rust | Pemanggil nyata |
|---|---|---|
| `webIdentity.cookieJar` | `cookie_jar` | `PROBES["muse-web"]`, `PROBES["uc-web"]` |
| `webIdentity.decodeJwtPayload` (privat) | `decode_jwt_payload` | `PROBES["uc-web"]` |
| `webIdentity.hasWebIdentityProbe` | `has_web_identity_probe` | `src/app/api/providers/[id]/test/testUtils.js:587` |
| `grokTlsClient.isCloudflareChallenge` | `is_cloudflare_challenge` | `executors/grok-web.js` (4 tempat) |
| `grokTlsClient.GROK_TLS_USER_AGENT` | `GROK_TLS_USER_AGENT` | `executors/grok-web.js` (4 tempat) |

**Bug nyata yang ditangkap oracle.** `cookieJar` mengembalikan `Map`, yang
menjaga **urutan sisip**; port pertama saya memakai `BTreeMap` dan mengurutkan
kunci, sehingga `[["a","1"],["b","2"],["","orphan"],["c","3"]]` menjadi
`[["","orphan"],["a","1"],…]`. Diganti `Vec<(String,String)>` dengan update di
tempat, persis semantik `Map.set`.

Perilaku lain yang dipertahankan: `" =orphan"` menghasilkan nama **kosong**
(`indexOf("=")` = 1, guard `eq <= 0` hanya menolak indeks 0), nilai di-trim,
nama berulang memperbarui nilai tanpa berpindah posisi, dan hanya fragmen tanpa
`=` sama sekali yang dibuang.

`hasWebIdentityProbe` memakai `Object.hasOwn`, jadi `"constructor"`/`"toString"`/
`"__proto__"` bernilai **false** — berbeda dengan divergensi `getWebLoginConfig`
di ADR-094, yang memakai pembacaan properti biasa. Keduanya diuji.

### Terblokir — `services/lazyRuntime.js` (134 LOC, nol ekspor murni)

Satu-satunya ekspor, `loadRuntimeDep(pkg)`, adalah pemuat modul dinamis:
`import()` pada nama paket, `createRequire`, `spawn` npm, `fs.rmSync` pada
`node_modules/<pkg>`, dan cache `inflight` berisi promise. Tidak ada bagian yang
bisa diport tanpa keempatnya, dan memport sebagian berarti mengubah kontrak.
**Fase 5**, bersama `grokTlsFetch` yang memakainya.

### Terblokir — `webIdentity`'s seisinya

`fetchWebIdentity` dan keenam entri `PROBES` melakukan HTTP (`fetch`,
`geminiHttpsGet` lewat `node:https` dengan `maxHeaderSize` 2 MB, `grokTlsFetch`).
`PROBES` juga menyimpan **closure**, sehingga tabelnya sendiri tidak bisa menjadi
data — yang bisa diport hanyalah daftar id-nya, dan itu sudah ada sebagai
`PROBE_PROVIDERS`. Blocker: transport (Fase 4/5).

`grokTlsFetch` butuh `wreq-js` (TLS impersonation) — di luar cakupan seluruh fase
yang sedang berjalan.

### Bukti

`tests/compat/web-identity-crosscheck.mjs` — 12 masukan cookie jar (termasuk nilai
berisi `=`, nama berulang, fragmen kosong, hanya pemisah), 11 token JWT (prefix
`base64-`, segmen kosong, base64 rusak, JSON non-objek), 12 id provider
(termasuk tiga nama warisan), dan 8 teks Cloudflare — **44/44 cocok**.

`decodeJwtPayload` privat di sumber; crosscheck membuat **salinan** berkas dengan
satu `export` ditambahkan lalu memuatnya lewat loader hook, sehingga oracle-nya
tetap kode asli, bukan tafsiran ulang. Salinan dihapus setelah dijalankan
(diverifikasi tidak bocor).

Unit test crate: 8. `cargo test --workspace` hijau,
`cargo clippy --workspace --all-targets` 0 warning, `cargo fmt --check` bersih.

**Kandidat berikutnya.** `utils/webCookieAuth.js` sebagian besar sudah diport
(`normalize_cookie_header_input`, `extract_cookie_value`,
`normalize_session_cookie_header`); perlu dicek apakah ada ekspor yang tersisa.
`executors/grok-web.js` sendiri menunggu transport.

---

## ADR-096 — `webCookieAuth` sudah lengkap; `combo.js`'s dua helper murni diport

**Konteks.** Target utama adalah `utils/webCookieAuth.js`.

**1. `webCookieAuth.js` — tidak ada celah.** Kedelapan ekspornya sudah ada di
`utils-core/src/web_cookie_auth.rs` (`strip_cookie_input_prefix`,
`parse_json_cookies_to_header`, `normalize_cookie_header_input`,
`normalize_session_cookie_header`, `to_playwright_cookies`, `extract_cookie_value`,
`build_grok_cookie_header`, `normalize_session_cookie_headers`), dan
`utils-crosscheck.mjs` sudah membandingkannya (ADRs-nya mendahului sesi ini).
Tidak ada kode baru untuk modul ini.

**2. Kandidat berikutnya, ditemukan lewat scan ekspor.** Pemindaian berbasis nama
berkas memberi false negative; pemindaian berbasis **nama ekspor** menemukan
`combo.js`'s dua helper murni yang belum punya padanan:

| JS | Rust |
|---|---|
| `getComboModelsFromData` | `get_combo_models_from_data` |
| `isZeroContentResponse` | `is_zero_content_response` |

→ `utils-core/src/combo_helpers.rs`. `handleComboChat` dan ekspor `combo.js`
lainnya **tidak** diport: mereka menggerakkan respons, retry, dan smart router.

**Bug kontrak yang ditangkap oracle.** `getComboModelsFromData` mengembalikan
array `combo.models` **apa adanya, termasuk anggota non-string** — oracle
menunjukkan `["m", 5, "n"]` kembali utuh. Port pertama saya menyaring ke `String`
dan kehilangan `5`. Signature diganti `Option<Vec<Value>>` dan nilai dikloning
apa adanya.

Detail lain yang dipertahankan:

- `modelStr.includes("/")` adalah short-circuit pertama: `provider/model` tidak
  pernah jadi nama combo.
- `combosData` boleh array atau objek ber-`combos`; `null`/`undefined` menjadi
  daftar kosong.
- Combo dengan `models` kosong **bukan** combo; `models` absen juga bukan.
- `isZeroContentResponse` memeriksa `choices` **dan** `content` secara
  berurutan tanpa early return, jadi body yang punya keduanya menjalankan dua
  cabang. `finish_reason` yang "normal" (`stop`/`length`/`tool_calls`/
  `function_call`) menahan verdict nol-konten, dan `tool_calls` non-kosong,
  `function_call` truthy, atau `reasoning_content` tak-kosong semuanya dihitung
  sebagai isi.

**Catatan metodologi.** `combo.js` mengimpor banyak service; percobaan pertama
saya menyalin berkas dengan regex stub impor, dan regex itu memotong impor
multibaris sehingga berkas hasilnya tidak valid. Ternyata `combo.js` **bisa
diimpor langsung**, jadi salinan itu tidak diperlukan. `compact.js` memuat
`getComboModelsFromData` dengan body identik; crosscheck sekarang membandingkan
kedua body itu dan gagal bila keduanya menyimpang.

**Bukti.** `tests/compat/combo-helpers-crosscheck.mjs` — 14 kasus
`getComboModelsFromData` (bentuk array/objek, `models` kosong, `models` absen,
nama berbeda, model ber-slash, kasus peka huruf, anggota non-string) dan 32 kasus
`isZeroContentResponse` (kedua format, `finish_reason` normal vs tidak, blank vs
isi, tool call/function call/reasoning, body non-objek, body dengan kedua
bentuk) — **46/46 cocok**. Unit test crate: 12.
`cargo test --workspace` hijau, `cargo clippy --workspace --all-targets`
0 warning, `cargo fmt --check` bersih.

**Kandidat berikutnya.** `services/cursorModels.js` (264) dan
`services/kiroModels.js` (310) punya parser murni per provider, tetapi keduanya
juga memuat pemanggilan jaringan; perlu dibaca per ekspor sebelum diklaim siap.
`services/commandcodeModels.js` (54) kemungkinan seluruhnya parser + fetch.

---

## ADR-097 — `kiroModels.js` penuh diport; `cursorModels`/`commandcodeModels` tinggal dua helper murni

**Konteks.** Lanjutan ADR-096: audit berbasis **ekspor** untuk
`services/cursorModels.js` (264), `services/kiroModels.js` (310),
`services/commandcodeModels.js` (54), dicocokkan ke crate yang sudah ada
(`cursor-models-core`) sebelum menulis apa pun.

**1. Pemanggil nyata.**

| Ekspor | Pemanggil |
|---|---|
| `resolveCursorModels`, `resolveAutoModelSelection` | `open-sse/executors/cursor.js`, `src/app/api/combos/presets/route.js`, `src/app/api/providers/[id]/models/route.js`, `src/app/api/v1/models/route.js` |
| `resolveKiroModels` | `src/app/api/providers/[id]/models/route.js`, `src/app/api/v1/models/route.js`, `tests/unit/kiro-version-gate-5613.test.js` |
| `resolveCommandCodeModels` | dua route model yang sama |

Semua pemanggil memakai **wrapper transport/cache**; parser murni hanya
dipanggil dari dalam modul dan dari test. Jadi yang bisa diport adalah helper
murninya, dan itu yang dikerjakan.

**2. Coverage lama vs baru.**

- `cursor-models-core` (sudah ada) mencakup keempat parser Cursor dan
  `parseCommandCodeModels`. Celah: `getCursorModelsUrl`, `cacheKey` →
  ditambahkan sebagai `cursor_models_url`, `cache_key`.
- `kiro-models-core` **baru**: seluruh helper murni `kiroModels.js` —
  `stripSyntheticSuffixes`, `regionFromProfileArn`, `buildVariants`,
  `formatDisplayName`, `cacheKey`, `buildKiroFingerprintHeaders`, URL
  `ListAvailableModels`, dan loop ekspansi `resolveKiroModels`
  (`expand_catalog`). Tidak ada satu pun yang sudah ada sebelumnya.
- `js-number-core` mendapat `js_to_number` (salinan parser yang sudah ada di
  `pi-models-core`/`usage-core`; crate daun supaya bisa dipakai bersama) dan
  `js_to_fixed` (dibutuhkan `formatDisplayName`).

**Tidak diport** (transport/state, Fase 4): `resolveCursorModels`,
`resolveKiroModels`, `resolveCommandCodeModels`, `fetchKiroCatalogRaw`,
`invalidateKiroModelCache`, `clearKiroModelCache`, `http2PostProto`.

**3. Detail kontrak yang dipertahankan.**

- `regionFromProfileArn` butuh `parts.length >= 4` **dan** segmen ke-4 tidak
  kosong; ARN non-string (`5`, `{}`) jatuh ke `us-east-1`. `"::::"` pun
  `us-east-1`.
- `stripSyntheticSuffixes` melepas `-agentic` dulu, baru `-thinking`; jadi
  `x-agentic-thinking` → `x-agentic` (bukan `x`).
- `buildVariants("auto", …)` hanya dua varian; `auto` dicek **setelah** suffix
  dilepas.
- `formatDisplayName`: `Number(rate)`, buang bila non-finite, `|rate-1|<1e-9`,
  atau `<= 0`; `toFixed(1)` + ganti `,`→`.`. `(1.15).toFixed(1) === "1.1"`
  (f64 di bawah 1.15) — direproduksi lewat ekspansi desimal, bukan `round()`.
- `cacheKey` Kiro: seed = `profileArn || clientId || refreshToken ||
  accessToken || "anonymous"`, sha256 `kiro:<seed>`. Cursor: `machineId` +
  `accessToken` digabung `:`, `"cursor-anonymous"` bila kosong.
- `expand_catalog`: `tokenLimits.maxInputTokens` lewat `Number(x) || 200000`
  (0/NaN → 200000, string numerik diterima); `rateMultiplier` tetap `1.0` bila
  tak finite; `description` string atau `""`.
- URL `ListAvailableModels` memakai escaping `URLSearchParams`
  (`:`→`%3A`, `/`→`%2F`, spasi→`+`), bukan `encodeURIComponent`.
- Header fingerprint memakai identitas **runtime** (`m/N,E`) dan tidak pernah
  memuat credential mentah — dicek di unit test.

**Bug kontrak yang ditangkap oracle.** `parseCommandCodeModels` (sudah ada di
`cursor-models-core`) mengeluarkan `contextLength: null` saat
`context_length` absen. Sumber menulis `contextLength: undefined`, yang
`JSON.stringify` **buang**. Ironisnya komentar lama di crate menyebut
`maxOutputTokens` dengan benar tetapi menerapkan aturan sebaliknya ke
`contextLength`, dan crosscheck lama melewatkannya karena membandingkan lewat
`JSON.parse(JSON.stringify(...))` pada kedua sisi — Rust-nya sudah `null`.
Diperbaiki: key hanya ditulis bila ada.

**4. Bukti.**

- `tests/compat/kiro-models-crosscheck.mjs` — 85 kasus (suffix, region,
  varian, display name termasuk `NaN`/`Infinity`/`true`/array/`1e21`,
  `cacheKey`, header fingerprint, URL ber-spasi, dan loop ekspansi) —
  **85/85 cocok**. Oracle = salinan sumber dengan dua `export` tambahan,
  dihapus sebelum proses selesai (diverifikasi tidak bocor).
- `tests/compat/cursor-models-crosscheck.mjs` diperluas ke `cacheKey` + URL —
  **88/88 cocok**. Sekaligus memperbaiki bug test lama: `""` (hex payload
  kosong) dianggap falsy sehingga `null` dikirim ke decoder.
- Unit test crate: `cursor-models-core` 25, `kiro-models-core` 13,
  `js-number-core` 7.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` 70 binary hijau.

**Kandidat berikutnya.** `services/usage/kiro.js` dan `tokenRefresh/providers.js`
memakai `buildKiroIdentityHeaders` yang kini ada di Rust; yang tersisa di sana
transport. `utils/cursorProtobuf.js`'s `encode*` menunggu Cursor chat (Fase 5c).
`services/bulkAdd.js` sebagian sudah (`bulk-add-core`); perlu audit ekspor yang
sama.

---

## ADR-098 — `usage/shared.js`, `parseKiroQuotaData`, dan tiga helper `tokenRefresh` diport

**Konteks.** Lanjutan ADR-097. Kandidat: `services/usage/kiro.js` (193),
`services/tokenRefresh/providers.js` (854), `services/bulkAdd.js`. Audit berbasis
ekspor ke crate yang sudah ada sebelum menulis kode.

**1. Pemanggil nyata.**

| Ekspor | Pemanggil |
|---|---|
| `getKiroUsage` | `open-sse/services/usage.js:11` |
| `parseResetTime`, `toFiniteNumber`, `normalizeCloudCodeProjectId` | 17 modul `usage/*.js` (`cursor`, `codex`, `google`, `minimax`, `zed`, …) |
| `classifyOAuthRefreshError` | `refreshCodexToken` (dipakai `open-sse/services/tokenRefresh.js:23`) |
| `planBulkAdd` | `src/app/(dashboard)/dashboard/providers/[id]/AddApiKeyModal.js` |

**2. Coverage lama vs baru.**

- `planBulkAdd` **sudah** diport (`bulk-add-core::plan_bulk_add`) dan crosscheck-nya
  hijau (67/67). Tidak ada kode baru; diverifikasi ulang saja.
- `usage/shared.js`'s tiga helper murni: **belum ada**. `U` dan
  `fetchWithTimeout` tetap JS (registry + transport).
- `parseKiroQuotaData` (privat di `usage/kiro.js`): **belum ada**.
- `classifyOAuthRefreshError`, `buildRefreshBody`, `resolveRefreshUrl`
  (privat di `tokenRefresh/providers.js`): **belum ada**.

→ crate baru `usage-models-core`. Semua `refresh*Token` dan `getKiroUsage`
**tidak** diport: `fetch` + `AbortSignal.timeout` + `dedupRefresh`, Fase 4.

**3. Kontrak yang dipertahankan (dan bug yang ditangkap oracle).**

- `parseResetTime` diawali `if (!resetValue) return null`, jadi `0`, `""`,
  `false`, `[]`, `NaN` **tidak pernah** menyentuh konstruktor `Date`. Port
  pertama saya melewatkan guard ini dan mengembalikan epoch. Baris terakhir
  fungsi adalah `return null`, jadi boolean/objek/array juga `null` —
  `new Date(true)` tidak pernah terjadi.
- Angka string hanya lewat `/^\d+$/`; `" 1700000000 "` gagal regex lalu gagal
  parser tanggal → `null` (bukan timestamp).
- Peralihan detik/milidetik tepat di `1e12`; `999999999999` → tahun `+033658`.
- V8 **menolak** bulan di luar `1..=12` dan hari di luar `1..=31`, tetapi
  **menggulung** hari yang valid tapi tidak ada di bulan itu:
  `new Date("2026-02-29")` → `2026-03-01`. Port pertama saya menolaknya; oracle
  yang menemukan.
- `toFiniteNumber` memakai `Number`, bukan `parseFloat`: `"0x10"` → 16,
  `"1e3"` → 1000, `""`/`"  "` → fallback.
- `parseKiroQuotaData`: `data` nullish → `TypeError` (`None`); `usageBreakdownList`
  truthy non-array → `TypeError` (`forEach` tidak ada); elemen `null` di dalam
  array → `TypeError` (`breakdown.resourceType` tanpa `?.`), sedangkan elemen
  primitif lain dilewati. `resourceType` di-`toLowerCase()` **tanpa** trim.
  `used`/`total` menyimpan nilai asli (`"10"` tetap string) dan `remaining`
  dihitung lewat `ToNumber`.
- `freeTrialInfo` truthy non-objek tetap membuat entry `_freetrial` (semua
  sub-field `undefined`).
- `buildRefreshBody`: jalur form menulis `client_id=undefined` untuk nilai
  hilang (`URLSearchParams`), jalur json **membuang** key itu
  (`JSON.stringify`). `bodyFormat === "json"` peka huruf besar/kecil.
- `classifyOAuthRefreshError`: `code` lewat `error.code || error || error_code`;
  `description` lewat `error_description || message || errorText`. Marker
  permanen dicocokkan pada `` `${code} ${description}` `` yang di-lowercase —
  jadi `description` saja bisa memicu `permanent` bila mengandung marker.

**Batasan yang tercatat.** Tanggal tanpa offset adalah waktu **lokal** di JS;
port murni ini memperlakukannya sebagai UTC dan hanya menerima bentuk
`Z`/`±HH:MM`/tanpa-offset untuk format ISO yang dikenal. Input tanggal di luar
ISO 8601 (mis. `"Jan 15 2026"`) ditolak (`None`) meski V8 menerimanya.

**4. Bukti.** `tests/compat/usage-models-crosscheck.mjs` — 136 kasus
(39 `parseResetTime`, 29 `toFiniteNumber`, 14 `normalizeCloudCodeProjectId`,
22 `classifyOAuthRefreshError`, 12 `buildRefreshBody`, 20 `parseKiroQuotaData`)
— **136/136 cocok**. Oracle-nya salinan sumber dengan impor jaringan di-stub dan
helper privat di-`export`, ditulis di samping sumber aslinya lalu dihapus.
Crosscheck lama (`cursor-models` 88/88, `kiro-models` 85/85, `bulk-add` 67/67)
tetap hijau. Unit test crate: 19.
`cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
0 warning, `cargo test --workspace` 72 binary hijau.

**Kandidat berikutnya.** `usage/*.js` yang lain memakai `U`/`parseResetTime`
yang kini punya padanan; sisanya transport per provider. `dedupRefresh`
(`tokenRefresh/dedup.js`) adalah state + timer, bukan kandidat murni.
`buildExternalIdpRefreshParams` (`src/lib/oauth/kiroExternalIdp.js`) belum
diaudit dan terlihat murni.

---

## ADR-099 — `kiroExternalIdp`'s builder diport; `grokCliQuotaFrame` sepenuhnya diport

**Konteks.** Lanjutan ADR-098. Dua target: `src/lib/oauth/kiroExternalIdp.js`
(162) dan audit `open-sse/services/usage/*.js` (26 file) untuk helper murni yang
belum tercakup.

**1. `kiroExternalIdp.js` — pemanggil & coverage.**

| Ekspor | Pemanggil |
|---|---|
| `buildExternalIdpRefreshParams` | `tokenRefresh/providers.js` (jalur `external_idp`) |
| `normalizeKiroExternalIdpAuth` | `src/app/api/oauth/kiro/import-cli-proxy/route.js:13` |
| `validateMicrosoftTokenEndpoint`, `normalizeScope` | internal modul |

Sebelum ADR ini: **nol** coverage Rust. Bukti pencarian simbol
(`external_idp` hanya muncul di `kiro-executor-core`/`utils-core` sebagai
nilai `authMethod`, bukan port modul ini).

Diport ke `utils-core::kiro_external_idp` (bukan crate baru: `utils-core`
sudah punya `base64_node`, yang leniency-nya persis perilaku
`Buffer.from(s,"base64")`):

- `validate_microsoft_token_endpoint` — pesan error identik dengan sumber dan
  urutan ceknya sama (required → valid URL → https → host allow-list).
  Mengembalikan **hasil normalisasi** `new URL().toString()`, bukan string
  input yang di-trim.
- `normalize_scope`, `decode_external_idp_jwt_payload`,
  `build_external_idp_refresh_params`.
- **Tidak** diport: `normalizeKiroExternalIdpAuth` dan `resolveExpiresAt` —
  keduanya membaca `Date.now()`. Tanpa jam yang diinjeksi kontraknya tidak
  bisa dipatok, jadi mengikuti presedan `openai_to_kiro` (`now_ms`).

**Dependency baru.** `url = "2"` di `utils-core` untuk serialisasi WHATWG
(`#frag` dipertahankan, port `:443` dibuang, path di-resolve,
`/a b` → `/a%20b`). Crate ini sudah ada di registry lokal sehingga build
offline berhasil; bukan `reqwest`/`tokio`.

**Bug port yang ditangkap oracle.** Draf pertama saya salah di tiga titik,
semuanya karena `||` JavaScript memilih nilai **mentah truthy** lalu baru
menormalisasi:

- `clientId: 5` dengan `client_id: "good"` → `5` menang, normalisasi jadi
  `""`, dan gagal guard. Draf saya jatuh ke `client_id`.
- `scope: "  "` dengan `scopes: ["a"]` → `"  "` menang (truthy), normalisasi
  jadi `""`, gagal guard.
- `refreshToken` **tidak** di-`normalizeString`: guard-nya truthiness mentah
  dan nilainya ditulis apa adanya ke body. `"  "` → `refresh_token=++`, dan
  `5` → `refresh_token=5`.

**Divergensi yang sengaja dipertahankan.** Ada **tiga** `decodeJwtPayload`
berbeda di repo ini: `kiroExternalIdp` (wajib 3 segmen, tanpa prefix
`base64-`, alfabet URL-safe diterjemahkan), `web_identity` (terima 2 segmen,
strip `base64-`), dan `providerHelpers` (hampir sama dengan yang pertama).
Port memakai salinan milik `kiroExternalIdp`; menyatukannya akan mengubah
perilaku. `utils_core::decode_external_idp_jwt_payload` diberi nama berbeda
supaya tidak tertukar dengan `web_identity::decode_jwt_payload`.

**2. Audit `usage/*.js`.** 21 dari 26 modul mengandung `fetch`; helper murni
yang tersisa sudah tercakup (`parseResetTime`, `toFiniteNumber`,
`normalizeCloudCodeProjectId` dari ADR-098). Satu modul **seluruhnya** murni
dan belum tercakup:

- **`grokCliQuotaFrame.js` (191)** — dekoder frame gRPC-web untuk
  `GetGrokCreditsConfig`. Pemanggil: `usage/grok-cli.js:325`. Nol `fetch`,
  nol state, fail-open. → crate baru `grok-quota-frame-core` dengan
  `probe_frame_header` + `decode_grok_credits_frame`.

Detail kontrak yang dipertahankan:

- Varint diakumulasi sebagai BigInt lalu di-`Number()`, jadi nilai di atas
  2^53 kehilangan presisi persis seperti JS; shift melewati 70 bit membatalkan
  pembacaan.
- `decodeFields` memakai `Map`: field bernomor sama → **kemunculan terakhir**
  yang menang.
- `extractUsageRatio`: field hilang = `0` (proto3), `fixed32` dibaca f32 LE,
  `fixed64` f64 LE, wire type lain = `null`.
- `percentUsed = Math.min(100, ratio * 100)`; rasio negatif/NaN → `null`.
- Trailer (`flag & 0x80`) dilewati sampai frame data pertama; buffer yang
  bukan frame valid diperlakukan sebagai payload protobuf mentah.

Tidak diport: tidak ada bagian modul ini yang tersisa.

**3. Bukti.**

- `tests/compat/kiro-external-idp-crosscheck.mjs` — 159 kasus (19 endpoint,
  14 scope, 14 JWT, 112 kombinasi `refreshToken × providerSpecificData`) —
  **159/159 cocok**, lolos pada run pertama.
- `tests/compat/grok-quota-frame-crosscheck.mjs` — 24 kasus (19 buffer:
  berbingkai/mentah/trailer/ganda/korup/negatif/timestamp mustahil; 5 header
  frame) — **24/24 cocok**.
- Unit test crate: `kiro_external_idp` 6, `grok-quota-frame-core` 7.
- Crosscheck lama tetap hijau: usage-models 136/136, kiro-models 85/85,
  cursor-models 88/88, bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **74 binary hijau**.

Satu kesalahan ekspektasi test saya sendiri (bukan bug port) ditemukan:
timestamp `1784825940` di-hardcode sebagai `12:59:00Z` padahal oracle
mengatakan `16:59:00Z`; literal test diperbaiki, kode tidak berubah.

**Kandidat berikutnya.** `usage/misc.js`'s `addUtcMonths` /
`nextMonthlyResetFromSignup` (butuh jam → hanya bisa diport dengan `now`
diinjeksi, seperti `resolveExpiresAt`). `usage/google.js` (341) dan
`usage/opendesign.js` (323) perlu audit ekspor yang sama. `dedupRefresh` tetap
state + timer.

---

## ADR-100 — `opendesign`/`antigravity-weekly`/`google` quota shaping diport

**Konteks.** Lanjutan ADR-099. Audit `usage/google.js` (341) dan
`usage/opendesign.js` (323) berdasarkan ekspor dan pemanggil nyata, lalu
memeriksa modul yang dipanggil keduanya.

**1. Pemanggil nyata.**

| Ekspor | Pemanggil |
|---|---|
| `getGeminiUsage`, `getAntigravityUsage` | `open-sse/services/usage.js:46-47`, `src/sse/services/antigravityQuota.js:249`, `tests/unit/antigravity-quota-gemini-3.6.test.js` |
| `getOpenDesignUsage` | `open-sse/services/usage.js:79` |
| `parseWeeklyQuotaSummary` | `fetchAntigravityWeeklyQuota` (internal), dipanggil `getAntigravityUsage` |

**2. Coverage lama vs baru.**

Sebelum ADR ini: **nol** untuk ketiga modul. `opendesign.js` punya **sembilan**
helper privat murni; `antigravity-weekly.js` punya `parseWeeklyQuotaSummary`
yang dokumentasinya sendiri menyebut "Pure function — safe to unit-test without
network"; `google.js` punya dua transform kuota inline yang identik polanya.

→ crate baru `usage-report-core`:

- `parse_credits`, `remaining_percent_of`, `window_quota`, `plan_quotas`,
  `balance_quota`, `workspace_matches`, `auth_headers`, `describe_failure`
- `parse_weekly_quota_summary`
- `gemini_bucket_quota`, `antigravity_model_quota`

**Tidak** diport: `getGeminiUsage`, `getAntigravityUsage`, `getOpenDesignUsage`,
`fetchAntigravityWeeklyQuota`, `getJson`, `resolveWorkspaceId` (fetch +
`AbortSignal.timeout` + cache), dan overlay rekonsiliasi weekly di dalam
`getAntigravityUsage` yang membandingkan `new Date()` untuk memilih `resetAt`
terbesar — itu tetap di handler sampai fase transport, karena `now` tidak
dibutuhkan tetapi urutan efeknya ada di dalam alur fetch.

**Dependency baru.** `num-bigint = "0.5"` (ada di registry lokal; build offline
lolos). Dipakai karena `remainingPercentOf` sengaja berhitung BigInt: pool kredit
bisa melebihi `Number.MAX_SAFE_INTEGER` dan 1 kredit dari 2^53 pool berada di
bawah resolusi rasio f64. `parse_reset_time` **dipakai ulang** dari
`usage-models-core` (ADR-098), tidak diduplikasi.

**Bug port yang ditangkap oracle.** `antigravity_model_quota` memakai
`info.quotaInfo.remainingFraction || 0` **tanpa** `Number()` — beda dengan
`gemini_bucket_quota` yang menulis `Number(x) || 0`. Draf pertama saya
menyamakan keduanya; akibatnya `"abc"` menjadi `0` dan menghasilkan bar 0%,
padahal sumber membiarkannya truthy sehingga seluruh aritmetika jadi `NaN` dan
JSON-nya `null`. Oracle (`anti "abc"`) menangkapnya; port diperbaiki dan
perbedaan ini diberi komentar eksplisit.

Detail kontrak lain yang dipertahankan:

- `parseCredits` menolak `"12.5"`, `"1e3"`, `"0x10"`, `"-1"`, `""`, dan angka
  yang bukan safe integer; `"007"` diterima sebagai 7.
- `remainingPercentOf` membatasi `used` ke `limit` lebih dulu, membagi
  `remaining × 1e9 / limit` secara integer, lalu membagi 1e7 — hasilnya
  `99.9999999` untuk 1 dari 2^53.
- `windowQuota` menolak limit `0`; `planQuotas` hanya memetakan dua durasi
  (18000/604800) dan mengembalikan `{}` bila `eligible === false` atau tanpa
  window.
- `parseWeeklyQuotaSummary`: regex grup dievaluasi berurutan (`argon` sebelum
  `gemini`), bucket `disabled` weekly **dibuang** sedangkan session dipertahankan
  di `remainingFraction: 0`, dan bucket pertama per keluarga+tipe menang.
- `authHeaders` menambahkan `x-vela-workspace-id` hanya saat id truthy; urutan
  key dipertahankan.
- `workspaceMatches` adalah guard stale-workspace — non-string id atau body
  non-objek = `false`.

**3. Bukti.** `tests/compat/usage-report-crosscheck.mjs` — 134 kasus (22
`parseCredits`, 12 `remainingPercentOf`, 13 `windowQuota`, 7 `planQuotas`,
12 `balanceQuota`, 7 `workspaceMatches`, 5 `authHeaders`, 2 `describeFailure`,
25 `parseWeeklyQuotaSummary`, 18 transform Google) — **134/134 cocok**. Unit test
crate: 12. Crosscheck lama tetap hijau (usage-models 136/136, kiro-models 85/85,
cursor-models 88/88, kiro-external-idp 159/159, grok-quota-frame 24/24,
bulk-add 67/67). `cargo fmt --check` bersih,
`cargo clippy --workspace --all-targets` 0 warning,
`cargo test --workspace` **76 binary hijau**.

**Kandidat berikutnya.** `usage/misc.js` `addUtcMonths` /
`nextMonthlyResetFromSignup` dan `resolveExpiresAt` di
`kiroExternalIdp.js` — keduanya butuh `now` terinjeksi; pola `now_ms` dari
`openai_to_kiro` sudah ada, jadi siap bila ada pemanggil Rust. `usage/grok-cli.js`
(424) dan `usage/codex.js` (228) belum diaudit ekspornya.

---

## ADR-101 — `js-date-core` menyatukan kalender; helper bulan UTC dan `resolveExpiresAt` diport

**Konteks.** Lanjutan ADR-100. Target: `usage/misc.js`'s `addUtcMonths` dan
`nextMonthlyResetFromSignup`, plus `resolveExpiresAt` di `kiroExternalIdp.js`.

**1. Pemanggil nyata.**

| Ekspor | Pemanggil |
|---|---|
| `addUtcMonths` | `nextMonthlyResetFromSignup` (internal `misc.js:51`) |
| `nextMonthlyResetFromSignup` | `getOllamaUsage` (`misc.js:124`), hanya untuk plan `free` dengan `me.CreatedAt` |
| `resolveExpiresAt` | `normalizeKiroExternalIdpAuth` (`kiroExternalIdp.js:116`) |

Keduanya privat di sumbernya, jadi oracle memakai salinan yang mengekspor
helper tersebut (dihapus setelah dijalankan).

**2. Konsolidasi sebelum menambah kode.** Empat salinan privat algoritma
kalender sudah ada (`usage-models-core`, `grok-quota-frame-core`,
`translator-openai-core::format_ms_timestamp`, `error-core::days_from_civil`).
Menambah salinan kelima untuk pekerjaan ini jelas salah, jadi:

→ crate daun baru **`js-date-core`**: `civil_from_days`, `days_from_civil`,
`civil_to_millis`, `iso_from_millis`, `iso_from_days`, `format_iso`,
`is_invalid_time`. `usage-models-core` dan `grok-quota-frame-core` sekarang
memakainya (salinan privatnya dihapus, perilaku diverifikasi ulang lewat
crosscheck masing-masing). `translator-openai-core` dan `error-core` **belum**
dipindah — keduanya di luar cakupan batch ini dan pemindahannya menyentuh
berkas yang tidak diminta; dicatat sebagai kandidat.

**3. Port baru.**

- `usage-report-core::monthly_reset`: `UtcParts`, `add_utc_months`,
  `next_monthly_reset_from_signup`. `now` adalah parameter; helper tidak
  membaca jam.
- `utils-core::kiro_external_idp::resolve_expires_at(input, now_ms)`.
  `resolveExpiresAt` memakai `now_ms`, mengikuti pola `openai_to_kiro`.

**Kontrak yang dipertahankan (dan bug port yang ditangkap oracle).**

- `addUtcMonths` **meng-clamp** hari ke akhir bulan target:
  `2026-01-31 + 1` → `2026-02-28`; aturan kabisat memakai **tahun target**
  (`2024-01-31 + 1` → `2024-02-29`, `2100-01-31 + 1` → `2100-02-28`). Jam,
  menit, detik tidak berubah; semuanya UTC sehingga zona waktu host tidak masuk.
- `nextMonthlyResetFromSignup`: loop dari `max(0, elapsedMonths)` sampai
  `elapsedMonths + 1`, berhenti pada kandidat **strictly after** `now`.
  Dua kasus yang mudah salah dan dikunci oracle:
  - `now` **sebelum** `createdAt` → `elapsedMonths` negatif, batas atas
    `elapsedMonths + 1` bisa **lebih kecil** dari `start`, loop tidak berjalan →
    `null`. Draf pertama saya mengembalikan bulan anchor.
  - `new Date(null).getTime()` adalah **0**, bukan NaN, jadi `createdAt: null`
    menghasilkan anchor 1970 dan hanya `"bogus"` yang `null`.
- `resolveExpiresAt`: empat cabang berurutan — eksplisit
  (`expired || expires_at || expiresAt`, nilai truthy **mentah** pertama),
  lalu `expires_in || expiresIn || 0` bila finite dan `> 0`, lalu klaim `exp`
  JWT, lalu default 3600 detik. `expires_at: ""` dan `expires_at: 0` bersifat
  falsy sehingga jatuh ke `expires_in`; `"bogus"` truthy tetapi `Date`-nya
  invalid sehingga juga jatuh. `exp: 0` falsy → default.

**4. Bukti.**

- Oracle `tests/compat/usage-report-crosscheck.mjs` diperluas 30 kasus
  (18 `addUtcMonths`, 12 `nextMonthlyResetFromSignup`) → **164/164 cocok**.
- Oracle `tests/compat/kiro-external-idp-crosscheck.mjs` diperluas 20 kasus
  `resolveExpiresAt` dengan `Date.now` dipatok → **179/179 cocok**.
- Unit test: `js-date-core` 2, `usage-report-core` 15, `kiro_external_idp` 12.
- Crosscheck lama tetap hijau: grok-quota-frame 24/24, usage-models 136/136,
  kiro-models 85/85, cursor-models 88/88, bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Insiden yang diperbaiki.** Saat memindahkan salinan kalender keluar dari
`grok-quota-frame-core`, potongan `sed` saya ikut menghapus
`decode_grok_credits_frame` beserta helper-nya. Karena crate itu belum
di-track git, tidak ada salinan untuk dipulihkan; fungsi ditulis ulang dan
diverifikasi lewat test crate (7) dan crosscheck (24/24) yang memang sudah ada.

**Kandidat berikutnya.** Pindahkan `translator-openai-core::format_ms_timestamp`
dan `error-core::days_from_civil` ke `js-date-core` untuk menghapus dua salinan
terakhir. `usage/grok-cli.js` (424) dan `usage/codex.js` (228) belum diaudit
ekspornya. `normalizeKiroExternalIdpAuth` masih menunggu `now_ms` di pemanggil
Rust (route importer tetap JS).

---

## ADR-102 — Sisa salinan kalender disatukan; helper pembentuk `usage/codex.js` diport

**Konteks.** Lanjutan ADR-101. Target A: hapus dua salinan kalender terakhir ke
`js-date-core`. Target B: audit `usage/grok-cli.js` (424) dan `usage/codex.js`
(228).

### Target A — konsolidasi kalender

**Yang ditemukan.**

| Implementasi | Pemanggil | Bentuk |
|---|---|---|
| `translator-openai-core::format_ms_timestamp` (privat) | `openai_to_kiro.rs:625`, `claude_to_kiro.rs:390` | `civil_from_days` + `format!` sendiri |
| `error-core::days_from_civil` (privat) | `parse_iso8601_ms` (`error-core/src/lib.rs:99`) | floor-division manual |

**Kesetaraan yang diverifikasi.** `error-core` memakai `(y - 399) / 400` untuk
tahun negatif, bukan `div_euclid`. Keduanya identik untuk pembagi 400 (divisor
positif), dan test diferensial baru (`days_from_civil_agrees_with_the_former_manual_form`)
membandingkan implementasi lama vs baru pada 12 tahun × 12 bulan × 3 hari
(termasuk −1999, −401, −400, −399, 9999). → dipindah langsung ke
`js_date_core::days_from_civil`.

**Divergensi yang **tidak** dipaksakan.** `format_ms_timestamp` menulis tahun
dengan `{year:04}` tanpa batas, sedangkan `js_date_core::format_iso` mengikuti JS
dan beralih ke bentuk bertanda 6 digit di luar `0000..=9999`
(`+033658-…`). Nilainya berasal dari `Date.now()` (string konteks wall-clock),
jadi cabang luar rentang tidak dapat dijangkau — tetapi menyamakannya akan
mengubah teks translator untuk kasus yang tidak ada gunanya. Yang dipindah hanya
**aritmetika kalender** (`js_date_core::civil_from_days`); formatting tetap di
tempatnya, dengan komentar yang menjelaskan penyimpangan sengaja ini.

Sekarang **tidak ada** salinan privat `civil_from_days` / `days_from_civil` di
luar `js-date-core` (diperiksa dengan `grep -c`: 0 di kedua berkas).

### Target B — audit `grok-cli.js` dan `usage/codex.js`

- `grok-cli.js`: ekspornya `parseGrokCliBilling` (dipakai
  `tests/unit/grok-cli-usage.test.js`) dan `getGrokCliUsage`/
  `fetchGrokCliCreditsConfig` (transport). `parseGrokCliBilling` **murni** tetapi
  160 baris dan memangku `unwrapVal`, `makeQuota`, `subscriptionTier`,
  `resolvePlan` — batch yang jauh lebih besar, dan pasangan alaminya
  (`grokCliQuotaFrame` sudah diport) akan lebih koheren bila dikerjakan bersama.
  **Ditunda**, bukan blocker.
- `usage/codex.js`: pemanggil `getCodexUsage` (`src/shared/services/quotaAutoPing.js:6`,
  `usage.js:8`), `getCodexRateLimitResetCredits`, `consumeCodexRateLimitResetCredit`.
  Delapan helper privat **murni** dan nol coverage sebelumnya.

**Batch yang dipilih dan diport** → `usage-report-core::codex_usage`:
`to_iso_date`, `error_message`, `get_codex_account_id`,
`get_codex_rate_limit_body`, `format_codex_window`,
`append_codex_quota_windows`, `get_codex_review_rate_limit`,
`get_codex_spark_rate_limit`.

**Kontrak yang dipertahankan (dan tiga bug port yang ditangkap oracle).**

1. `formatCodexWindow` memakai `toFiniteNumber(x, 0)`, **bukan** `Number(x)`:
   `"abc"` menjadi `0`, bukan `NaN`. Draf pertama memakai `Number` dan
   menghasilkan `used: null`.
2. `toIsoDate(true)` adalah **1 ms** (`new Date(true)`), sedangkan `false`
   gugur lebih dulu karena falsy. Draf pertama mengembalikan `null`.
3. `getCodexReviewRateLimit(null)` / `getCodexSparkRateLimit(null)` melempar
   `TypeError` (`Cannot read properties of null (reading 'code_review_rate_limit')`),
   bukan `null`; `null` *snapshot* di `getCodexRateLimitBody` tetap `null` biasa.

Detail lain: `toIsoDate` menskalakan **angka** di bawah `1e12` dari detik tetapi
menyerahkan string apa adanya ke `new Date`; `errorMessage` memilih
`value.message` hanya bila string, lalu `JSON.stringify`; kedua pencari
rate-limit memakai `includes("review")` / `includes("spark")` setelah
`limit_name || metered_feature || id` di-lowercase.

### Verifikasi

- `tests/compat/usage-report-crosscheck.mjs` diperluas 84 kasus codex → **248/248
  cocok** (sebelumnya 164).
- Oracle baru memakai salinan `codex.js` dengan impor transport di-stub; probe
  dihapus setelah dimuat.
- Test crate: `js-date-core` 10 (termasuk diferensial kalender),
  `usage-report-core` 22, `error-core` 157, `translator-openai-core` 3.
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Insiden operasional.** Di tengah batch `/tmp` (tmpfs 7.7 G) penuh karena
`/tmp/rt-target` mencapai 5.9 G dan `cargo test` gagal dengan `Disk quota
exceeded`. `cargo clean` membebaskan 6.9 G; tidak ada perubahan pengguna yang
tersentuh. Verifikasi dijalankan ulang setelah pembersihan.

**Kandidat berikutnya.** `grok-cli.js::parseGrokCliBilling` beserta
`unwrapVal`/`makeQuota`/`subscriptionTier`/`resolvePlan` (batch 160 baris, murni,
sudah ada pasangan frame-parser-nya). `usage/grok-cli.js`'s `planFromAccessToken`
(JWT `tier` → label) juga murni. `getCodexUsage`'s envelope assembly bisa
diport setelah `codex_usage` ini dipakai pemanggil Rust.

---

## ADR-103 — `parseGrokCliBilling` beserta helper dan `planFromAccessToken` diport

**Konteks.** Lanjutan ADR-102. Target: `parseGrokCliBilling` di
`open-sse/services/usage/grok-cli.js` dan empat helper murni yang dipakainya,
plus `planFromAccessToken`.

**1. Pemanggil nyata.** `parseGrokCliBilling` dan `planFromAccessToken` dipakai
`getGrokCliUsage` (`grok-cli.js:363-364`); `parseGrokCliBilling` juga dipakai
`tests/unit/grok-cli-usage.test.js`. `getGrokCliUsage`,
`fetchGrokCliCreditsConfig`, `buildGrokCliHeaders`, `quotasFromGrpcCredits`
tetap JS (transport/header).

**2. Yang diport** → `usage-report-core::grok_cli_billing`: `unwrap_val`,
`make_quota`, `subscription_tier`, `resolve_plan`, `parse_grok_cli_billing`,
`plan_from_access_token`. `toFiniteNumber` dan `parseResetTime` dipakai ulang
dari `usage-models-core`; JWT memakai `utils_core::base64_node` (leniency Node,
alfabet URL-safe sudah identik).

**3. Perilaku yang dipertahankan (dan empat bug port yang ditangkap oracle).**

- **`makeQuota` menulis `resetAt` apa adanya.** Sumber tidak memanggil
  `parseResetTime` di sini: string tetap string (`"2026-01-15T00:00:00Z"`, bukan
  `"…000Z"`), angka tetap angka. Draf pertama mem-parse-nya.
- **`planFromAccessToken` memakai lookup objek ber-kunci string.** JS
  `{0:"Free",…}[payload.tier]` membuat `"tier":"1"` sama dengan `tier:1`
  (`"SuperGrok"`). Draf pertama menganggap semua non-angka gagal.
- **`billing` berupa array tetap objek** di JS: `rawConfig` mengembalikan `[]`,
  bukan `{}`. Draf pertama memaksa `{}`.
- **`unwrapVal(undefined)` = 0 (fallback)**, tetapi crosscheck awal
  menampilkannya `null` karena `JSON.stringify(undefined)` adalah `undefined`;
  harness diperbaiki agar `undefined`/`NaN` dikirim sebagai penanda eksplisit.
  `unwrapVal` sendiri sudah benar sejak awal.
- `tier` memakai `??` (bukan `||`), jadi `""` dipertahankan dan hanya `null`
  yang dilewati; `resolvePlan` baru jatuh ke default bila hasil trim kosong.
- Title-casing adalah `.replace(/[_-]+/g," ")` lalu `\b\w` → besar: `"a-b_c"` →
  `"A B C"`, tetapi `"supergrok"` → `"Supergrok"`.
- `makeQuota` dengan `total <= 0` menghasilkan bentuk `unlimited`; 100% hanya
  bila `unlimited` diminta, selain itu 0%.
- Cap `onDemandCap === 0` dengan `onDemandUsed` finite pada akun **non-subscriber**
  menghasilkan bar sintetis 1/1 0% (bukan unlimited), dan `exhausted` bernilai
  true hanya bila setiap bar non-unlimited ≤ 0%.
- Bag kredit dipindai berurutan (`root.credits`, `creditBalance`, `usage`,
  `config.credits`, `includedCredits`, `subscriptionCredits`) dan hanya bar
  `Credits` **pertama** yang diisi.

**4. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **293 kasus** baru
  (unwrap, makeQuota, tier, plan, 17 token JWT, 29 billing × 7 user) →
  **541/541 cocok** (dari 248).
- Unit test `usage-report-core`: **29**.
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Disk.** `/tmp` (tmpfs 7.7 G) dipakai 3.3 G di awal batch, aman sepanjang
proses; tidak ada pembersihan agresif yang diperlukan.

**Kandidat berikutnya.** `getGrokCliUsage`'s envelope assembly (plan override,
`quotasFromGrpcCredits`) bisa diport setelah `grok_quota_frame_core` dipanggil
dari Rust. `usage/misc.js`'s Ollama `ratioQuota` masih murni dan belum diport.

---

## ADR-104 — `ratioQuota` dan envelope gRPC Grok diport; sisa envelope ditunda

**Konteks.** Lanjutan ADR-103. Dua target: `ratioQuota` (murni, nol coverage) dan
evaluasi envelope `getGrokCliUsage`.

**1. Pemanggil.** `ratioQuota` privat, dipakai `getOllamaUsage`
(`misc.js:133`). `quotasFromGrpcCredits` privat, dipakai `getGrokCliUsage`
(`grok-cli.js:381`).

**2. Yang diport** → `usage-report-core::ollama_quota`:

- `ratio_quota` — `Number(x) || 0` lalu clamp `0..1`, `Math.round`, bar 0–100.
  `resetAt` ditulis **apa adanya** (tidak di-parse): `""` tetap `""`.
- `quotas_from_grpc_credits` — envelope `Weekly SuperGrok`. Berbeda dari
  `ratioQuota`, di sini `resetAt` lewat `|| null`, jadi nilai falsy menjadi
  `null`. `percentUsed` wajib **number** finite: string `"42"` ditolak.

`makeQuota` dipakai ulang dari `grok_cli_billing`, tidak diduplikasi.

**3. Yang ditunda.** Sisa envelope `getGrokCliUsage` (plan override
`planFromAccessToken(accessToken) || parsed.plan`, pemilihan cabang
"no quotas → gRPC → message", dan pemanggilan
`fetchGrokCliCreditsConfig`/`decodeGrokCreditsFrame`) **terikat transport**:
`Promise.all` atas dua `proxyAwareFetch`, pembacaan `response.text()`, dan
`AbortSignal`. Blocker konkretnya bukan dependency yang hilang — potongan
murninya (`parseGrokCliBilling`, `planFromAccessToken`, `quotasFromGrpcCredits`,
`decodeGrokCreditsFrame`) sudah punya padanan Rust — melainkan bahwa sisa
logika itu hanya bermakna **di dalam** alur fetch. Tidak diport sampai fase
transport.

**4. Mismatch perilaku yang ditemukan.**

- Draf pertama menulis angka lewat `json!(f64)` sehingga `used` menjadi
  `50.0`/`0.0`; sumber menghasilkan `50`/`0`. Memakai `number_value` (integral →
  integer) menyamakannya.
- `remainingPercentage` untuk `percentUsed: 42` adalah
  `57.99999999999999`, bukan `58` — `100 - 42` memang tidak eksak di f64, dan
  sumber juga menyerialisasi teks itu. Literal test disesuaikan; kode tidak
  berubah.
- `ratioQuota` menulis `resetAt` verbatim sedangkan `quotasFromGrpcCredits`
  menulis `|| null`; keduanya dikunci oracle (`resetAt: ""` → `""` vs `null`).

**5. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **41 kasus**
  (20 `ratioQuota`, 5 `resetAt`, 16 envelope) → **582/582 cocok** (dari 541).
  Oracle `ratioQuota` menyalin teks fungsi aslinya dari `misc.js` (fungsi itu
  bersarang di dalam `getOllamaUsage`), bukan mengetik ulang ekspresinya.
- Unit test `usage-report-core`: **34** (5 baru).
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Disk.** `/tmp` (tmpfs 7.7 G) dipakai 3.4 G di awal batch dan tetap di kisaran
itu; tidak ada kegagalan maupun pembersihan.

**Kandidat berikutnya.** `usage/misc.js`'s `getOllamaUsage` envelope
(`planRaw` title-casing + `ratioQuota` per window) murni kecuali fetch-nya, dan
kini seluruh dependency murninya sudah ada di Rust. `usage/cursor.js` (254) dan
`usage/minimax.js` (234) belum diaudit ekspornya.

---

## ADR-105 — Envelope `getOllamaUsage` diport; sisa transport ditunda; audit cursor/minimax

**Konteks.** Lanjutan ADR-104. Target: envelope `getOllamaUsage`
(`usage/misc.js`) sejauh dapat dipisahkan dari transport.

**1. Batas murni vs transport.** `getOllamaUsage` menyelang tiga
`proxyAwareFetch` (`/api/usage`, `/api/me`, `/api/balance`) dengan kode shaping.
Yang tersisa setelah fetch murni seluruhnya. Pemanggil: `open-sse/services/usage.js:54`.

**2. Yang diport** → `usage-report-core::ollama_envelope`:
`ollama_plan`, `ollama_window_quotas`, `ollama_balance_quotas`,
`ollama_usage_envelope`, `ollama_monthly_reset_at`, plus `NO_API_KEY_MESSAGE`.
`ratio_quota` dipakai ulang dari `ollama_quota`; `next_monthly_reset_from_signup`
dari `monthly_reset`; `ratioQuota` tidak diduplikasi.

**3. Yang ditunda.** Ketiga `fetch` dan guard `!apiKey` di `getOllamaUsage`
(route yang memeriksa argumen). Blocker konkret: `proxyAwareFetch` + `Number()`
atas body respons — fase transport, bukan dependency yang hilang.

**4. Perilaku yang dikunci oracle.**

- Plan label adalah `charAt(0).toUpperCase() + slice(1).toLowerCase()`, jadi
  `"pRo"` → `"Pro"` (bukan `"PRO"`); `Plan` non-string → `"Ollama Cloud"`.
- `monthlyResetAt` hanya dihitung untuk plan `free` **dan** `CreatedAt` truthy,
  lalu hanya dipakai baris `monthly`. Cabang `| null` menelan **dua** kasus:
  `CreatedAt` yang tidak bisa di-parse (`new Date("x")` → Invalid) dan yang
  membuat `nextMonthlyResetFromSignup` mengembalikan `null`. Buktinya: untuk
  anchor 2026-01-31 dengan tanggal sekarang 2026-11-26 hasilnya
  `2026-11-30T00:00:00.000Z`, sedangkan jam yang dipatok ke 2026-07-25
  menghasilkan `2026-07-31`. Port mengembalikan `Option<String>`, bukan
  `Value`, supaya `Some(...)|null` tidak bisa tertukar dengan string `"null"`.
- Baris `/api/balance` hanya dibangun bila loop ratio tidak menghasilkan baris
  **sama sekali**.
- `Purchased Credits` hanya untuk `balance_usd > 0` dan sengaja tidak membawa
  `resetAt`/`unlimited` (bentuk berbeda dari baris lain).
- `Allowance ($)`: `used = allowance - balance` di-clamp ≥ 0, `remPct` 0 saat
  allowance ≤ 0, `unit: "USD"`.
- Window `session`/`weekly`/`monthly` dilewati saat `usage` hilang, `null`, atau
  non-numerik; `0` dipertahankan.

**5. Mismatch yang ditemukan dan diselesaikan.**

- Draf pertama memakai jam yang dipatok di harness, sedangkan sumber memanggil
  `nextMonthlyResetFromSignup(me.CreatedAt)` dengan jam **proses**. Crosscheck
  menampilkan `2026-11-30` vs `2026-07-31`. Harness diperbaiki agar memakai jam
  nyata persis seperti sumber; kode Rust tidak berubah.
- Satu literal test saya sendiri salah (mengasumsikan reset Februari padahal
  `now` Juli); diperbaiki dari jawaban oracle, bukan ditebak.

**6. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **22 kasus** envelope →
  **604/604 cocok** (dari 582). Oracle menjalankan **`getOllamaUsage` asli**
  dengan tiga `proxyAwareFetch` di-stub, bukan menyalin logikanya.
- Unit test `usage-report-core`: **41** (7 baru).
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Disk.** `/tmp` (tmpfs 7.7 G) 3.4 G dipakai, 4.4 G tersisa; tidak ada
kegagalan maupun pembersihan.

**7. Audit read-only `usage/cursor.js` dan `usage/minimax.js`.**

- `cursor.js` (254): `getCursorUsage` adalah satu-satunya ekspor; helper murni
  `centsToUsd`, `remainingFromPercentUsed`, `addPlanSpendQuotas`,
  `addOnDemandQuota`, `addAuthUsageQuotas` semuanya **memutasi `quotas`** dan
  sebagian membaca `billingCycleEnd` via `parseResetTime`. Kandidat nyata untuk
  batch berikutnya (mutasi bisa dimodelkan sebagai `&mut Map`), ukuran sedang.
- `minimax.js` (234): `getMiniMaxUsage` satu-satunya ekspor, dengan tujuh helper
  murni (`getMiniMaxField`, `formatMiniMaxQuotaName`, `getMiniMaxProvidedPercent`,
  `buildMiniMaxQuota`, `providedPercentage`, `hasMiniMaxQuota`,
  `getMiniMaxResetAt`). `getMiniMaxResetAt` membaca `capturedAtMs` yang diinjeksi
  pemanggil — aman dan **tidak** membaca jam. Batch paling kecil dan paling
  mandiri di antara keduanya.
- Keduanya **tidak** diport di batch ini: masing-masing butuh oracle baru dan
  ~7–9 helper; memasukkannya akan melebihi cakupan "batch kecil terverifikasi".

---

## ADR-106 — Helper murni `usage/minimax.js` dan `usage/cursor.js` diport

**Konteks.** Lanjutan ADR-105. Satu batch berisi kedua modul (audit read-only
sudah dilakukan di ADR-105).

**1. Pemanggil.** `getMiniMaxUsage` (`usage.js:58-59`, dua provider),
`getCursorUsage` (`usage.js:80`). Kedua handler tetap JS.

**2. Yang diport.**

- `usage-report-core::minimax_quota` — `get_field`, `model_name`,
  `format_quota_name`, `provided_percent`, `session_total`, `weekly_total`,
  `has_quota`, `reset_at`, `provided_percentage`, `build_quota`, `add_quota`.
  `captured_at_ms` diinjeksi pemanggil, seperti sumber.
- `usage-report-core::cursor_quota` — `cents_to_usd`,
  `remaining_from_percent_used`, `add_plan_spend_quotas`,
  `add_on_demand_quota`, `add_auth_usage_quotas`.

`parseResetTime` dan `toFiniteNumber` dipakai ulang dari `usage-models-core`;
tidak ada duplikasi.

**3. Mutasi dipertahankan, bukan disimulasikan.** Ketiqa `add*` di Cursor
menulis ke objek `quotas` milik pemanggil dan hanya pernah **menyisipkan**
(tidak pernah mengosongkan), jadi port menerima `&mut Map` dan bukan
mengembalikan map baru. Crosscheck menyemai `{ Existing: { used: 1 } }` dan
memastikan baris itu selamat — perilaku yang tidak akan tertangkap oleh
"mengembalikan map baru" pada input kosong.

**4. Perilaku yang dikunci oracle.**

- `formatMiniMaxQuotaName`: `"minimax_tts-hd"` → `"Minimax TTS HD"`. Port
  pertama saya memakai `replace(" Hd ", …)` sehingga kata **terakhir** tidak
  pernah cocok (`"Minimax TTS Hd"`); diganti penggantian berbatas kata.
  `"MiniMax-M*"` dan `"general"` → `"M-series"`.
- `getMiniMaxModelName`: `String(x || "")` men-stringify non-string (`5` → `"5"`).
- `reset_at`: `remains_ms > 0` menang atas `ends_at`, dan nilainya
  `captured_at_ms + remains_ms` — jam tidak pernah dibaca.
- `build_quota`: `countMeansRemaining` menentukan apakah `count` adalah sisa
  atau terpakai; `used`/`total`/`remaining` tetap eksak.
- `add_quota` menormalkan bucket percent-only menjadi `total = 100` dengan
  `count` sintetis yang **harus** mengikuti semantik `countMeansRemaining`,
  kalau tidak bar UI terbalik. Bucket tanpa total dan tanpa percent tidak
  menulis apa pun.
- `centsToUsd` adalah `Number((x/100).toFixed(2))`, jadi `12.345` → `0.12`
  (bukan `0.1235`) dan `100` → `1`.
- `addPlanSpendQuotas` mengutamakan `totalPercentUsed`; `limit <= 0` beralih ke
  baris `"Included usage"`; `autoPercentUsed`/`apiPercentUsed` menghasilkan
  baris terpisah.
- `addOnDemandQuota`: limit individual menang atas pooled, dan yang kedua tidak
  pernah dievaluasi bila yang pertama positif (`return` awal).
- `addAuthUsageQuotas` memberi kunci `"<bucket> requests"` untuk setiap bucket
  objek dengan `maxRequestUsage > 0`.

**5. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **103 kasus**
  (54 minimax: 18 model × 3 helper, 8 `build`, 3 `add`; 49 cursor: 7 `cents`,
  7 `remain`, 12 `plan` termasuk satu bersemai, 6 `on-demand`, 5 `auth`) →
  **707/707 cocok** (dari 604), lolos pada run pertama setelah perbaikan
  `replace_word`.
- Unit test `usage-report-core`: **54** (6 minimax, 7 cursor baru).
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning, `cargo test --workspace` **78 binary hijau**.

**Disk.** `/tmp` (tmpfs 7.7 G) 3.4 G dipakai, 4.4 G tersisa; tidak ada
kegagalan maupun pembersihan.

**Kandidat berikutnya.** `usage/codebuddy-cn.js`, `usage/deepseek.js`, dan
`usage/zed.js` belum diaudit; `getCursorUsage`/`getMiniMaxUsage` envelope
assembly menunggu fase transport (fetch + `postConnectJson`).

---

## ADR-107 — `codebuddy-cn`/`deepseek`/`zed` diport; loop MiniMax

**Konteks.** Lanjutan ADR-106, batch throughput. Tiga modul usage yang belum
diaudit plus satu envelope yang ternyata dapat dipisah.

**1. Pemanggil.** `getCodeBuddyCnUsage`/`getCodeBuddyIntlUsage`,
`getDeepseekUsage`, `getZedUsage` semuanya lewat `open-sse/services/usage.js`;
`getMiniMaxUsage` sudah tercatat (ADR-106). Semua handler tetap JS.

**2. Yang diport.**

- `usage-report-core::codebuddy_quota` — `num`, `refill_cadence`
  (`codebuddy-cn.js`) dan `parse_balance_infos` (`deepseek.js`).
- `usage-report-core::zed_quota` — `format_plan_label`, `parse_usage_limit`,
  `is_token_billing_limit`, `make_quota_row`, `usage_bucket_limit`,
  `parse_authenticated_user_usage`.
- `usage-report-core::minimax_quota::model_quotas` — loop pembangun kuota dari
  `getMiniMaxUsage`. Fetch, klasifikasi auth, regex `authLike`, dan retry
  fallback tetap JS.

**3. Perilaku yang dikunci oracle.**

- `num(precise, plain)` memakai `??`: nilai non-null yang tak bisa di-coerce
  (`{}`, `"abc"`) menang atas `plain` dan menjadi `0`, sedangkan `null` jatuh ke
  `plain`.
- `refillCadence` butuh **kedua** batas cycle; `<= 1.5` hari → Daily, `<= 10` →
  Weekly, selain itu Monthly.
- `parseBalanceInfos` membuang `currency` non-string (angka tidak
  di-stringify) dan meng-upper-case yang string.
- `formatZedPlanLabel` men-stringify (`5` → `"5"`, objek → `"[object Object]"`),
  lima id tetap, sisanya title-case per kata.
- `parseZedUsageLimit` menerima `"unlimited"`/`{unlimited:true}`, angka atau
  string numerik (clamp ≥ 0), lalu `limited`/`Limited`.
- `makeZedQuotaRow` meng-clamp `used` ke `total` **hanya** saat ada cap nyata;
  baris unlimited/zero-cap menyimpan `used` mentah.
- `parseZedAuthenticatedUserUsage` hanya menulis `"Hosted Model Requests"` bila
  limit unlimited atau positif, dan catatan token-billing hanya bila baris itu
  dilewati; overdue mengalahkan catatan token.
- `model_quotas` menamai tiap model `"<label> (5h)"` dan `"(7d)"`, dan
  mengembalikan `None` bila tidak ada baris sama sekali.

**4. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **86 kasus**
  (9 `cbNum`, 6 `cbCadence`, 11 `dsBalance`, 11 `zdPlan`, 15 `zdLimit`,
  15 `zdToken`, 7 `zdRow`, 10 `zdParsed`, 5 `mmModelQuotas`) →
  **793/793 cocok** (dari 707), lolos pada run pertama.
- Unit test `usage-report-core`: **70** (8 codebuddy, 5 zed, 1 minimax baru).
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih, `cargo clippy --workspace --all-targets`
  0 warning (satu peringatan `items after a test module` ditemukan dan
  diperbaiki dengan memindahkan `model_quotas` ke atas `#[cfg(test)]`),
  `cargo test --workspace` **78 binary hijau**.

**5. Envelope Cursor — ditunda.** `getCursorUsage` menyelang **tiga** fetch
(`postConnectJson` HTTP/2, auth-usage GET, plan-info POST) dengan kode shaping,
dan urutan keputusannya bergantung pada `periodResponse.ok` serta hasil
`readJson`. Yang bisa dipisah (kelima `add*`) sudah diport di ADR-106; sisanya
bukan batas murni yang jelas tanpa memodelkan tiga respons sekaligus, jadi
dibiarkan sampai fase transport.

**Disk.** `/tmp` (tmpfs 7.7 G) 3.4 G dipakai, 4.4 G tersisa; tidak ada
kegagalan maupun pembersihan.

**Kandidat berikutnya.** Modul usage yang belum diaudit: `claude.js` (270),
`kimi.js` (211), `klinepass.js`, `glm.js`, `xiaomi-mimo.js`, `synthetic.js`.
`getMiniMaxUsage`'s sisa (branch/auth classification) tetap transport.

## ADR-108 — `claude`/`kimi`/`glm`/`clinepass`/`synthetic` diport; sisa tiga modul usage diaudit

**Konteks.** Lanjutan ADR-107, batch throughput. Enam modul usage yang belum
diaudit diselesaikan dalam satu rangkaian; `xiaomi-mimo.js` sesudah audit
ternyata diblokir transport.

**1. Pemanggil.** Semua lewat `open-sse/services/usage.js`; handler JS tetap
utuh dan tetap melakukan `proxyAwareFetch`/`fetchWithTimeout` serta cache.

**2. Yang diport.**

- `usage-report-core::claude_quota` (baru) — `parse_reset_grants`
  (`parseClaudeResetGrants`) dan `oauth_quotas` (loop `hasUtilization` +
  `createQuotaObject`, termasuk `seven_day_*` dan `limits[]` `weekly_scoped`).
- `usage-report-core::kimi_quota` — modul sudah ada di disk tapi **tanpa
  `pub mod`** sehingga tidak pernah dikompilasi; sekarang di-wire. Plus
  `usage_envelope` (`getKimiUsage` pasca-fetch).
- `usage-report-core::misc_usage` — juga sebelumnya orphan tanpa `pub mod`.
  Sekarang mencakup `glm.js` (`parse_glm_quota_response`), `clinepass.js`
  (`percent_quota`), `synthetic.js` (`pick`, `count_quota`, `weekly_quota`),
  lalu tiga envelope pasca-fetch (`glm_usage_envelope`,
  `clinepass_usage_envelope`, `synthetic_usage_envelope`).

**3. Perilaku yang dikunci oracle.**

- `parseClaudeResetGrants` menuntut `eligible` truthy **dan** `grants` array;
  `grants` non-array = `null`, bukan daftar kosong. `availableCount` menjumlah
  `Number(resets_left)` hanya untuk grant yang lolos `Number(...) > 0`, jadi
  `"abc"` hilang dari jumlah tapi tetap muncul di `grants` dengan `resetsLeft` 0.
  `label` memakai `x || ""` (falsy → string kosong), `startsAt`/`endsAt`
  memakai `|| null`, `useRequiresLimit` hanya `false` bila eksplisit `false`.
- `oauthQuotas` mengikuti urutan sisip `data` (`preserve_order`), menulis
  `session (5h)`/`weekly (7d)` lebih dulu, meng-clamp `percent` `limits[]` ke
  0..100, dan membuang `percent` non-numerik (bukan meng-clamp ke 0).
- `makeQuota` Kimi: `remaining != null` — JSON `null` eksplisit jatuh ke
  `total - used`, bukan dianggap hadir.
- `usageObj.limit ?? usageObj.Limit` memakai nullish-coalescing, bukan
  `Option::or_else`: `null` eksplisit harus jatuh ke kunci huruf besar.
- `pick(body, path)` pada synthetic membedakan `null` (kunci ada, nilainya
  null → reduce berhenti) dari `undefined` (kunci hilang) dan mengindeks array
  dengan segmen numerik (`"a.0"` → `1`).
- Envelope Kimi/GLM/Clinepass/Synthetic menerima `(ok, status, body)` sebagai
  parameter, jadi bagian pasca-fetch terport sementara transport tetap JS.

**4. Bukti.**

- `tests/compat/usage-report-crosscheck.mjs` diperluas **107 kasus**
  (10 `kmPlan`, 8 `kmQuota`, 8 `kmError`, 10 `kmEnvelope`, 5 `glmEnv`,
  6 `cpPct`, 8 `cpEnv`, 7 `syPick`, 8 `syCount`, 11 `syWeekly`, 9 `syEnv`,
  9 `clGrants`, 8 `clEnv`/`clBodyNull`) → **900/900 cocok** (dari 793).
  Handler asli dijalankan dengan fetch distub, bukan hasil salinan.
- Unit test `usage-report-core`: **76** hijau.
- Crosscheck lama tetap hijau: kiro-external-idp 179/179, grok-quota-frame
  24/24, usage-models 136/136, kiro-models 85/85, cursor-models 88/88,
  bulk-add 67/67.
- `cargo fmt --check` bersih; `cargo clippy --workspace --all-targets`
  0 warning (satu `items after a test module` di `kimi_quota` ditemukan dan
  diperbaiki dengan memindahkan `usage_envelope` ke atas `#[cfg(test)]`);
  `cargo test --workspace` **78 binary, 1180 test, 0 gagal**.

**5. Blocker — `xiaomi-mimo.js`.** Isinya hampir seluruhnya transport:
`getMimoAccountUsage` melakukan dua fetch, membaca `x-mimo-*` header, dan
menyusun waktu dari `new Date(...)`/`Date.now()`. Tidak ada batas murni yang
tersisa di luar itu, jadi dicatat sebagai diblokir transport — sama kelasnya
dengan `getCursorUsage` (ADR-107 §5).

**Disk.** `/tmp` (tmpfs 7.7 G) 3.4 G dipakai, 4.4 G tersisa; tidak ada
kegagalan build maupun pembersihan agresif.

**Kandidat berikutnya.** Modul usage lain di `open-sse/services/usage/` yang
belum diaudit (mis. `kiro`, `antigravity`, `gemini`, `iflow`, `qwen`, `glm-web`
bila ada) — perlu audit per modul dulu; yang berisi loop shaping murni bisa
diport dengan pola envelope yang sama, sisanya transport.

## ADR-109 — Batch `commandcode`/`deeprelay`/`github`/`groq`/`opencode-go`/`opencode-zen` diport

**Konteks.** Lanjutan ADR-108. Enam modul usage yang tersisa di batch ini
diselesaikan sekaligus (satu pass integrasi di akhir). Pola tetap: envelope
pasca-fetch sebagai parameter, transport tetap di JS (ADR-108), jam sebagai
nilai injeksi (ADR-060).

**1. Pemanggil.** Semua lewat `open-sse/services/usage.js`, yang tidak
disentuh. `proxyAwareFetch`/`fetchWithTimeout`, header builder, dan pembacaan
`response.json()` tetap di JS.

**2. Yang diport.**

- `usage-report-core::commandcode_quota` (baru) — `normalize_plan_id`,
  `qs`, `window_quota`, dan `commandcode_usage_envelope` (whoami → credits +
  subscriptions, plus dua window limit).
- `usage-report-core::deeprelay_quota` (baru) — `cents_to_usd`,
  `deeprelay_auth_headers`, `read_error_code`, `spend_quota`, dan
  `deeprelay_usage_envelope`. Baris `Spend (30d)` diterima sebagai nilai jadi,
  karena `fetchUsageSpend` memakai `AbortController` 5 detik.
- `usage-report-core::github_quota` (baru) — `format_github_quota_snapshot` dan
  `github_usage_envelope`, yang mengembalikan `Result` karena sumbernya
  `throw`, bukan mengembalikan `{ message }`.
- `usage-report-core::groq_quota` (baru) — `header_value`,
  `parse_groq_duration_ms`, `reset_at_from_duration`,
  `build_rate_limit_quota`, dan `groq_usage_envelope`. `now_ms` masuk sebagai
  parameter, menggantikan `Date.now()`.
- `usage-report-core::opencode_quota` (baru) — satu modul untuk dua berkas
  (`OpenCodeFlavor` `GO`/`ZEN`): `parse_percent`, `percent_quotas`, dan
  `opencode_usage_envelope`.

**3. Perilaku yang dikunci oracle.**

- `normalizePlanId` mengindeks objek literal, jadi plan id yang sama dengan
  kunci `Object.prototype` (`"constructor"`, `"__proto__"`) mengembalikan
  fungsi/objek prototipe dari sumber — bukan string. Rust mengembalikan string
  yang sama (`"constructor"`/`"__proto__"`); karena nilai JS-nya tidak bisa
  direpresentasikan di JSON, kesetaraan diuji lewat `plan` di envelope (yang
  tetap jatuh ke `rawPlanId`), bukan lewat helper mentah.
- `qs` hanya membuang `null`/`undefined` (bukan `0` atau `""`) dan memakai
  `application/x-www-form-urlencoded` (`+` untuk spasi, `*`/`-`/`.`/`_`
  literal).
- `windowQuota` memeriksa truthiness `win.resetAt` mentah untuk
  `emptyMessage`, sementara `resetAt` sendiri lewat `parseResetTime`.
- `centsToUsd` DeepRelay adalah `Math.round(cents)/100`, **bukan**
  `Number((cents/100).toFixed(2))` milik `cursor.js` — `100.49` cents berbeda
  hasilnya, jadi fungsi ini sengaja tidak memakai ulang `cursor_quota`.
- `readErrorCode` memakai `||`: `code` falsy (`""`, `0`) jatuh ke `type`, lalu
  ke `code` level atas, lalu `null`.
- `formatGitHubQuotaSnapshot` hanya menghitung `used`; `total`/`remaining`
  diteruskan mentah (string tetap string, kunci hilang bila `undefined`), dan
  `unlimited` mengembalikan nilai truthy apa adanya (`"yes"` tetap `"yes"`).
  `js_sub` memetakan `NaN` ke `null`.
- Semua kegagalan GitHub adalah `throw`, jadi port mengembalikan
  `Err(pesan_dalam)` dan pemanggil menambahkan prefiks
  `Failed to fetch GitHub usage: `.
- Pemindai durasi Groq meniru `/(\d+(?:\.\d+)?)(ms|s|m|h)/g` dengan urutan
  alternasi **ms sebelum m** (`"2ms"` = 2 ms) tanpa menambah dependensi
  `regex`; `matched` dilacak terpisah sehingga `"0s"` = `Some(0)` sedangkan
  `"12"` = `None`.
- `buildRateLimitQuota` memeriksa keberadaan header sebelum `Number()`, karena
  `Number(null) === 0`; pencarian header tidak peka huruf besar/kecil.
- `parsePercent` menerima angka finite apa adanya dan string **tidak kosong**
  lewat `Number()`; clamp `0..100` diterapkan sesudah pemeriksaan null, jadi
  `-5` menjadi `0`, bukan baris yang dibuang. Hanya 401 yang menjadi pesan
  autentikasi; 403 membaca `error?.error?.type === "EntitlementError"`.
- Tiga envelope (`commandcode`, `deeprelay`, `groq`) punya cabang "API key
  tidak tersedia" di awal yang sempat terlewat; sekarang ada dan diuji.

**4. Bukti.**

- `tests/compat/usage-batch-crosscheck.mjs` (baru) menjalankan sumber JS asli:
  probe menyalin berkas dengan baris `import` dibuang dan stub fetch
  ditempel, lalu `getCommandCodeUsage`/`getDeepRelayUsage`/`getGitHubUsage`/
  `getGroqUsage`/`getOpenCode{Go,Zen}Usage` dipanggil dengan respons kalengan.
  `Date.now` dibekukan ke `1700000000000` untuk kasus Groq.
  Sebaran: `ccPlan` 18, `ccQs` 9, `ccWindow` 14, `ccEnv` 13, `drCents` 11,
  `drHeaders` 3, `drCode` 8, `drSpend` 7, `drEnv` 10, `ghSnap` 9, `ghEnv` 12,
  `gqMs` 16, `gqQuota` 7, `gqEnv` 10, `ocPct` 12, `ocQuotas` 6, `ocEnv` 22 —
  **187/187 cocok**.
- Unit test `usage-report-core`: **99** hijau (`cargo test -p usage-report-core`).
- `cargo fmt --check` bersih; `cargo clippy --workspace --all-targets` tanpa
  warning (dan `-D warnings` bersih untuk crate ini).
- `cargo test --workspace`: **78 binary, 1203 test, 0 gagal**.

**5. Batasan yang dicatat.**

- Kasus `"constructor"`/`"__proto__"` hanya dibandingkan lewat hasil envelope;
  nilai mentah helper-nya (fungsi/objek prototipe) tidak punya bentuk JSON.
- Peringatan `Failed to parse reset time: b` di stderr crosscheck berasal dari
  `parseResetTime` sumber sendiri untuk fixture `bucket_start: "b"` — bukan
  kegagalan, dan kedua sisi mengabaikan nilai itu sama-sama.
- Transport yang tetap di JS: seluruh fetch, `buildCommandCodeHeaders`,
  `fetchUsageSpend` (timeout 5 s), `GITHUB_CONFIG` dari registry, dan
  `U("groq"|"opencode-*")`.

**Kandidat berikutnya.** Modul usage yang belum diaudit penuh (`kiro`,
`antigravity`, `gemini`, `iflow`, `qwen`) — audit per modul dulu seperti
ADR-108.

## ADR-110 — `tool-call-core`: dua ekspor mutasi diport setelah kontraknya ada

**Konteks.** ADR-043 menunda `ensureToolCallIds` dan `fixMissingToolResponses`
karena keduanya memutasi `body` lalu mengembalikannya; alasan yang sama membuat
ADR-012 menunda `createErrorResult`. Sejak itu kontraknya sudah dipakai berulang:
`rtk-system-inject-core::inject_system_prompt(&mut Value, …)` (ADR-049) dan
`rea_allow::strip_system_prompt_segments` (ADR-050) memutasi `&mut Value` dan
mengembalikan hasil skalar. Untuk fungsi yang hanya memutasi satu argumen dan
tidak mengembalikannya, pola itu terbukti cukup.

**Keputusan.** Keduanya diport dengan bentuk yang sama — `&mut Value` masuk,
`()` keluar. Pemanggil sudah memiliki `body`, jadi mengembalikannya hanya
menyalin kepemilikan tanpa menambah informasi.

| JS | Rust |
|---|---|
| `ensureToolCallIds(body)` | `ensure_tool_call_ids(&mut Value)` |
| `fixMissingToolResponses(body)` | `fix_missing_tool_responses(&mut Value)` |

`sanitizeToolId` dan `TOOL_ID_PATTERN` menjadi privat (`sanitize_tool_id`,
`is_valid_tool_id`): keduanya bukan ekspor JS.

**Perilaku yang dikunci oracle, bukan disimpulkan.**

1. **Sanitasi mendahului fallback.** `"a.b"` menjadi `"ab"`, bukan
   `call_msg0_tc0_f`. Hanya id yang tidak menyisakan satu karakter pun yang
   dijatuhkan ke `generateToolCallId`.
2. **`arguments` hanya di-serialize bila truthy dan bukan string.** `""` falsy →
   dibiarkan; objek → `JSON.stringify`.
3. **`type` default memakai truthiness, bukan keberadaan.** `type: 0` / `null` /
   `""` / `false` semuanya diganti `"function"`.
4. **`fixMissingToolResponses` tidak membalas pesan terakhir.** Syarat sumbernya
   `nextMsg && !hasToolResults(nextMsg, ids)`; pesan berikutnya yang **tidak ada**
   falsy, jadi cabangnya berhenti dan tidak ada `role: "tool"` yang disintesis.
   Ini satu-satunya bug yang ditemukan crosscheck: implementasi pertama memberi
   `is_some_and(...)` sehingga pesan asisten terakhir mendapat balasan palsu.
   Test Rust-nya sempat mengunci perilaku yang salah; keduanya dibalik setelah
   kasus `assistant-last-message` gagal terhadap oracle.
5. **Rekonstruksi, bukan splice.** `fixMissingToolResponses` membangun array baru
   ("push pesan, lalu balasan sintetis"), jadi urutan dan identitas objek sama
   dengan sumber.

**Bukti.** `tests/compat/tool-call-crosscheck.mjs` ditambah 16 kasus
(`ensureToolCallIds` 10, `fixMissingToolResponses` 6) yang membandingkan **body
hasil mutasi** terhadap `structuredClone` milik JS. Scope guard diperbarui:
`pub fn` di crate sekarang **8**, bukan 6, dan komentarnya tidak lagi menyatakan
kedua fungsi absen. Sebelumnya crosscheck ini 88 assertion; sekarang 104.

Gate aktual: `cargo test -p tool-call-core` 18→19 hijau;
`cargo test --workspace` **1.215 passed / 0 failed** (dari 1.203, +12);
`cargo fmt --check` bersih; `cargo clippy --workspace --all-targets -D warnings`
bersih; `tool-call-crosscheck.mjs` PASS 0 failing;
`rtk-system-inject-crosscheck.mjs` PASS (60 bodies + 30 REA + 5 wrapper).

**Batas parity.** `i64` untuk indeks (sama seperti ADR-043); reproduksi memakai
`i as i64` dari `enumerate`, jadi hanya indeks non-negatif yang terjangkau —
sama dengan call site produksi. `body.messages` yang bukan array adalah no-op di
kedua sisi.

**Modul yang diperiksa dan ternyata sudah selesai** (dikoreksi di MAP, bukan
diport ulang): `utils-core::tag_blocks` (ADR-010 D-1), `claude_cli_version`,
`request_logger` bagian murni (ADR-010 D-9), `key-access-core` keempat ekspor, dan
`schema-translator`/`rtk-system-inject-core::rea_allow` untuk `systemPrompt.js`
(ADR-050).

**Masih di luar batch ini, dengan alasan.** `config-core` `providerModels.js` /
`providers.js` / `selectableModels.js` — ADR-009 memindahkannya ke Fase 4 karena
mengimpor registry 152 berkas. `concerns/prefetch.js` — `fetchImageAsBase64`
adalah I/O, ADR-053 menaruhnya di Fase 5. Empat fungsi `error.js` yang tersisa —
ADR-012, butuh `Response`, stream writer, dan `response.text()`.

## ADR-111 — `pricing-core`: tabel harga digenerate, dua jalur resolusi (JSON vs angka)

**Konteks.** `open-sse/providers/pricing.js` (526 baris) adalah sumber angka biaya
untuk `usageRepo.calculateCost`. `src/lib/db/repos/pricingRepo.js` menumpuk
kebijakan pengguna (`kv` scope `pricing`) di atas konstanta modul. Tanpa port,
laporan pemakaian Rust akan menghitung biaya $0.

**Keputusan.**

1. **Tabel digenerate, bukan diketik tangan.** `tests/compat/gen-pricing.mjs`
   membaca modul JS hidup dan menulis `pricing-core/src/tables.rs` (114 model,
   ~110 baris override provider, 53 pola glob). Satu digit salah ketik di angka
   biaya tidak akan terlihat di review diff tetapi mengubah tagihan.
2. **Dua jalur, bukan satu.** `get_pricing_for_model` mengembalikan struct bertipe
   untuk aritmetika biaya; `get_pricing_json` mengembalikan objek JSON dengan
   **urutan kunci sumber** (baris membawa teks JSON persisnya). Struct tidak bisa
   mempertahankan urutan kunci, dan `JSON.stringify` di JS mempertahankannya;
   cabang API `/api/pricing` dan crosscheck membandingkan bentuk itu.
3. `matchPattern` → regex `regex` crate ber-anchor `^..$` dengan `(?i)`, escaping
   set karakter source dipertahankan. Tidak ada lookaround, jadi `regex` cukup (R6).
4. `calculateCostFromTokens` mempertahankan semantik `a || b || 0` (nilai `0` jatuh
   ke alias kedua) dan pengurangan subset cache dari `prompt_tokens`.

**Bukti.** `tests/compat/pricing-crosscheck.mjs`: `getDefaultPricing` penuh,
174 kombinasi provider×model, 11 kasus `matchPattern`, 35 kombinasi
`calculateCostFromTokens`, 8 `formatCost` — **semua cocok**. `cargo test -p
pricing-core` 12 hijau.

**Batas.** `MIGRATION_PLAN` tidak menyebut `pricing.js` sebagai unit; ini masuk
Fase 2 karena `usageRepo` (Fase 6) membutuhkannya dan ia murni.

## ADR-112 — `db-sqlite`: satu driver `rusqlite`, transaksi tidak bersarang

**Konteks.** `driver.js` memilih empat driver per runtime (bun → better-sqlite3 →
node:sqlite → sql.js). Semua repos (`repos/*`) ditulis terhadap satu permukaan
adapter: `run/get/all/exec/transaction/checkpoint/close`. Rust cukup satu jalur.

**Keputusan.**

1. **`rusqlite` fitur `bundled`.** SQLite dikompilasi masuk; binary tidak
   bergantung pada libsqlite3 sistem. Ini satu-satunya driver; `sqlx`/FFI ditolak
   sesuai keputusan prompt.
2. **Permukaan adapter identik.** `Database::{run,get,all,exec,transaction,checkpoint,close}`
   + `with_attached` untuk `backupDbLite`. `run` mengembalikan jumlah baris berubah
   (dipakai `deleteApiKey`/`deleteCombo` untuk `changes > 0`).
3. **`Row` = `Map<String, Value>` berurutan.** `better-sqlite3` mengembalikan objek
   berkunci nama kolom; urutan kolom datang dari SQLite dan `exportDb()`/`.dump`
   bergantung padanya. `serde_json` sudah `preserve_order`.
4. **PRAGMA identik** (`PRAGMA_SQL` dari `db-core::schema`, byte-per-byte).
   `journal_mode=WAL` membutuhkan berkas nyata — DB `:memory:` melaporkan `memory`,
   diuji dengan berkas sementara.
5. **Strip NUL di batas bind** (`sanitize_param`), satu aturan untuk semua kolom
   (R16), sama seperti `withNullByteSafeParams`.
6. **Transaksi tidak boleh bersarang**: `Mutex` dipegang selama closure; nesting
   akan deadlock, jadi ditolak dengan pesan jelas. Sumber tidak pernah bersarang.
7. **`timestamp_slug`** (waktu lokal `YYYYMMDD-HHMMSS`) ada di crate ini karena
   `db-core` murni tanpa jam; hanya backup/migrasi memakainya.

**Bukti.** `cargo test -p db-sqlite` 21 hijau (roundtrip, urutan kolom, NUL, null,
commit/rollback, pesan error SQLite, exec multi-statement, hitung perubahan, WAL,
timestamp, penolakan nested).

**Penyimpangan.** `_migratedAdapters` (WeakSet untuk hot-reload) tidak diport —
adapter dibuat sekali; `run_migration_once` idempoten. `DbError(String)` membawa
pesan SQLite mentah agar `Err` bisa dibandingkan dengan `err.message` JS (R9).

## ADR-113 — Database layer: migrasi, backup, impor legacy dengan guard jumlah baris

**Konteks.** `migrate.js` (297 baris) + `backup.js` (75) + `migrations/001-initial.js`.
Urutan boot dan guard data-loss adalah kontrak, bukan detail.

**Keputusan.**

1. **Urutan boot dipertahankan persis**: deteksi fresh **sebelum** `_meta` dicap →
   prune backup → bootstrap `_meta` → backup pra-skema bila perlu (gagal = warning,
   lanjut) → migrasi berversi (tiap migrasi satu transaksi, cap `schemaVersion`) →
   sinkronisasi aditif → cap `backupSchemaVersion` → impor legacy sekali.
2. **`importWithAssertion` literal.** Baris yang gagal dicatat dengan alasan, jumlah
   baris dibaca ulang, ketidakcocokan → `MigrationOutcome::Aborted` (bukan `Err`),
   transaksi rollback, `db.json` dipertahankan, marker `.migrated-from-json` **tidak**
   ditulis sehingga boot berikutnya mencoba lagi.
3. **`ALTER TABLE` aditif** membuang `PRIMARY KEY`/`UNIQUE` (aturan SQLite), gagal =
   warning + lanjut. Spasi interior yang ditinggalkan `replace` JS dipertahankan
   (`"TEXT  NOT NULL"`), karena itu teks `sqlite_master` yang akan muncul di dump.
4. **Backup lite**: `ATTACH ... AS bak`, `CREATE TABLE bak.<t>` + `INSERT ... SELECT *`,
   kecuali `requestDetails`; `KEEP_BACKUPS=3` prune-by-mtime.
5. `MigrationEnv` membawa semua jalur + `app_version` + jam, supaya migrasi murni
   deterministik dan test tidak menyentuh `~/.9router`.

**Bukti.** `db-sqlite` 21 test mencakup: fresh membuat semua tabel, kolom aditif
ditambahkan ke tabel lama, impor legacy menulis baris + marker, impor yang
melanggar batas UNIQUE **abort** dan rollback (combos=0, marker absen), marker
mencegah impor kedua, backup lite membuang `requestDetails`, prune menyisakan 3.

**Penyimpangan.** Tidak ada. Jalur impor memakai `INSERT OR REPLACE` seperti sumber,
jadi kegagalan yang tertangkap adalah assertion jumlah, bukan throw per baris —
diuji secara eksplisit.

## ADR-114 — `auth-core`: guard sebagai fungsi keputusan murni + JWT + lockout

**Konteks.** Keamanan transisi adalah prioritas tertinggi. `dashboardGuard.proxy`
adalah middleware Next yang membaca header, DB (`requireLogin`, API key) dan
mengembalikan next/401/403/redirect. Ia harus 1:1 atau lebih ketat.

**Keputusan.**

1. **`decide()` murni.** Seluruh logika guard menjadi satu fungsi yang menerima
   path, header (lowercase), IP peer dari socket, cookie, token peer, token CLI,
   settings, dan validator API key. Middleware axum hanya mengekstrak dan memanggil.
   Dengan begitu matriks keamanan diuji tanpa server berjalan.
2. **Tiga kunci anti-spoof dipertahankan**: peer dari TCP socket (bukan header);
   `x-9r-real-ip` dipercaya hanya bila `x-9r-peer-token` == token proses;
   `x-9r-via-proxy:1` memaksa `isLocalRequest=false`.
3. **Urutan guard sama**: LOCAL_ONLY → ALWAYS_PROTECTED → public LLM API →
   deny-by-default `/api/*` → dashboard → root redirect.
4. **JWT** `jsonwebtoken` HS256, `exp = iat + 24h`, `authenticated:true`, klaim lain
   round-trip. Cookie `auth_token` HttpOnly/SameSite=lax; `Secure` bila
   `AUTH_COOKIE_SECURE` atau `x-forwarded-proto: https`.
5. **Lockout** progresif 5→(30s,2m,10m,30m) dengan window 1 jam; IP diambil dari
   header peer-token / socket, **bukan** XFF yang bisa diputar klien.

**Bukti.** `cargo test -p auth-core` 27 hijau, termasuk **lima hasil terukur Node**
dari `MIGRATION_PLAN` §Fase 3 (A–E): spoof XFF, peer LAN, XFF loopback dari LAN,
loopback tanpa auth, dan kontrol positif CLI token → Next. Plus JWT roundtrip/kunci
salah/kedaluwarsa, header `alg:HS256`, dan lockout eskalasi.

**Penyimpangan (lebih aman, didokumentasikan).**
* Cabang `NODE_ENV==="development"` yang mempercayai header `Host` sebagai loopback
  **dihapus**: Rust tidak punya mode dev semacam itu; ini tidak pernah memperluas akses.
* `requireLogin===false` tetap dihormati persis seperti sumber (itu setelan pengguna).
* `getClientIp` mengembalikan `"unknown"` saat tak ada bukti peer — satu bucket,
  sama seperti sumber di luar custom-server.

## ADR-115 — Front door Rust: bind default loopback, guard sebelum route

**Konteks.** Prompt mengunci default bind `127.0.0.1` selama transisi. `cli/cli.js`
JS memakai `DEFAULT_HOST="0.0.0.0"`, dan diukur bahwa `next start` mengabaikan
`HOSTNAME=127.0.0.1` (mendengarkan `*:PORT`).

**Keputusan.**

1. **Default `127.0.0.1`.** `HOSTNAME` yang diset eksplisit dihormati (termasuk
   `0.0.0.0`/`::`, dengan peringatan "network-exposed" di stderr). `HOSTNAME` tak
   valid = error keras, bukan fallback diam (fallback diam adalah cara sebuah box
   terbuka tanpa disadari). ADR-001 diperbarui untuk menyelaraskan.
2. **Guard di seluruh app** (`from_fn_with_state` sebelum router). Route yang belum
   diport tidak ada di router → tidak bisa dijangkau; tidak ada proxy ke Next.
   `/api/*` tak dikenal → 401 (deny-by-default) sebelum 404.
3. **Peer dari `ConnectInfo<SocketAddr>`**, sumber `axum::serve`; header forwarding
   hanya jadi IP efektif bila socket peer loopback (sama seperti `custom-server.js`).
4. **Shutdown**: checkpoint WAL + tutup DB (`gracefulClose`), agar tidak ada
   `-wal`/`-shm` tertinggal.
5. Dependensi runtime ditambahkan bertahap: `tokio`/`axum`/`tower-http`/`reqwest`
   (rustls-native-roots) saat Fase 3 membutuhkannya, bukan di muka.

**Bukti.** `cargo test -p server` 27 hijau; smoke-run binary pada `PORT=20199`:
`GET /api/health` → 200, `GET /api/init` → `Initialized`, `POST
/api/auth/reset-password` dengan `X-Forwarded-For: 8.8.8.8` → **403**. Default bind
diuji: `HOSTNAME` unset/kosong → `127.0.0.1`, `0.0.0.0` → network-exposed.

## ADR-116 — Route Fase 3: health, init, locale, settings/require-login, auth

**Konteks.** Fase 3 meminta "route baca-saja" dan `/api/auth/*` beserta kontrak
status/body/header yang sama. Rewrite `next.config.mjs` (`/v1/*` dll.) menjadi route
di path root Rust — tidak ada hop kedua.

**Keputusan.**

1. `/api/health`: `{ok:true}` + CORS `*`; `OPTIONS` → 204 dengan CORS.
2. `/api/init`: teks `Initialized`, `content-type: text/plain;charset=UTF-8`.
3. `/api/locale`: `normalizeLocale` diturunkan dari daftar `LOCALES` (bukan rantai
   if); `zh` dilipat ke `zh-CN`, lokasi tak dikenal → `en`. `isSupportedLocale("zh")`
   tetap **false** seperti sumber.
4. `/api/settings/require-login`: default aman `{requireLogin:true}` saat DB gagal.
5. `/api/auth/login`: lockout, gerbang tunnel/tailscale, dan **guard password default
   remote** dipertahankan; login sukses menulis cookie `auth_token`.
   `/api/auth/logout` menghapus `auth_token` + 3 cookie OIDC.
   `/api/auth/status` membaca sesi JWT dan mode SSO.
6. Middleware guard yang sudah ada menangani otorisasi route — handler tidak
   mengulang cek yang sama.

**Bukti.** `cargo test -p server` 27 hijau; `cargo test -p db-repos` 91 hijau
(diakses handler settings/auth). Smoke-run binary di atas.

**Belum (fase berikut).** `POST /api/auth/reset-password`, OIDC/SAML start/callback,
dan route `/api/v1/*` (Fase 5/6/7).

## ADR-117 — `provider-registry`: tabel provider digenerate dari builder JS

**Konteks.** `open-sse/providers/index.js` membangun `PROVIDERS` (106 transport),
`PROVIDER_MODELS` (129 alias), `PROVIDER_OAUTH` (26), `PROVIDER_MEDIA` (96) dari
152 berkas registry. Executor membaca tabel ini; tanpa port, dispatch provider
tidak mungkin.

**Keputusan.**

1. **Tabel digenerate sebagai teks JSON persis**, satu entri per provider.
   Objeknya lebar dan longgar (headers, quirks, auth, regions, usage), jadi struct
   bertipe memberi sedikit manfaat tetapi membuat parity jadi per-field. JSON
   utuh: urutan kunci terjaga dan crosscheck membandingkan **seluruh entri**.
2. Generator `tests/compat/gen-providers.mjs` membaca build JS hidup dan menulis
   `tables.rs` (371 baris). Menambah provider = jalankan generator, bukan merge
   konflik di literal 8k baris.
3. Crate ini **data + lookup murni**; eksekusi HTTP ada di `executor-core`
   (ADR-119/120). Tidak ada dependensi selain `serde_json`.

**Bukti.** `tests/compat/providers-crosscheck.mjs`: 106+129+26+96 entri, urutan
kunci + isi, **semua cocok**. `cargo test -p provider-registry` 5 hijau.

**Temuan (pre-existing, bukan regresi migrasi).**
`tests/__baseline__/verify-providers.mjs` gagal 1 field (`qwencloud.transports`
— registry kini mengirim `auth.anthropicVersion: true` + `thinkingFormat:
"claude-adaptive"`, baseline JSON ter-commit belum). Terbukti **sudah ada di
HEAD** (`git show HEAD:tests/__baseline__/providers-baseline.json` tidak punya
field itu), jadi baseline-nya basi terhadap registry. Rust mengikuti registry
(live = oracle), bukan baseline. Baseline tidak diubah di sini.

## ADR-118 — `translator-dispatch`: `register()` menjadi tabel statis

**Konteks.** `open-sse/translator/index.js` mendaftarkan 13 translator request dan
10 response lewat efek samping import ke `Map`, dengan hack lazy-init untuk
siklus import. `translateRequest` menjalankan urutan mutasi yang load-bearing:
deteksi role → strip tipe konten → `normalizeThinkingConfig` → `ensureToolCallIds`
→ `fixMissingToolResponses` (kecuali target Kiro) → capture thinking/session →
rute langsung atau pivot OpenAI → `applyThinking` (kecuali Kiro) →
`filterToOpenAIFormat` untuk target OpenAI → `prepareClaudeRequest` +
`ensureTrailingUserTurn` untuk target Claude → cloaking tool Claude OAuth.

**Keputusan.**

1. **Registry = `match`**, bukan `Map` yang diisi runtime. Pasangan yang tidak ada
   di `match` tidak ada; tidak ada bahaya urutan init atau register ganda.
2. Rute langsung (`claude:kiro`) tetap kelas satu dan dilewati sebelum pivot,
   karena double-hop OpenAI kehilangan thinking block/tool id/`is_error`.
3. `translateResponse` mempertahankan aturan yang sama, termasuk jalur passthrough
   format-sama dengan `ensureStreamToolCallIds` (#4992) dan `_openaiIntermediate`.
4. `initState` dimodelkan sebagai [`StreamState`] bertipe; field khusus
   openai-responses disimpan di `extra` karena hanya dibaca translator itu.
5. Fungsi format (`filterToOpenAIFormat`, `prepareClaudeRequest`,
   `applyThinking`, `captureThinking`) dipindah/diperluas di `capabilities-core`
   (ADR-119), bukan diduplikasi.

**Bukti.** `cargo test -p translator-dispatch` hijau untuk helper murni
(`stripContentTypes`, `detectClientLastRole`, `needsTranslation`, `initState`).

**Status.** Kerangka dispatch + tabel pasangan selesai. Adaptor pemanggilan
translator yang bercontext (Kiro/Vertex/Gemini butuh `state`/`context` yang
mereka bangun) **ditunda ke Fase 5/6**, karena signature-nya butuh state streaming
yang belum ada dan bukan bagian Fase 4. Tidak diklaim selesai.

## ADR-119 — `executor-core` & `capabilities-core`: request builder + normaliser format

**Konteks.** `open-sse/executors/default.js` (build URL/header/transform) dan
helper format (`capabilities.js`, `thinkingLevels.js`, `thinkingUnified.js`,
`formats/openai.js`, `prepareClaudeRequest`) adalah lapisan yang menyiapkan
request sebelum dikirim. Semuanya murni kecuali `randomUUID`/jam.

**Keputusan.**
* `executor-core` memport `transformRequest`/`buildUrl`/`buildHeaders` sebagai
  fungsi murni; injeksi waktu/acak lewat parameter (`RequestIds`,
  `timezone_offset_seconds`, `session_id`) supaya deterministik dan bisa diuji.
  `Bearer undefined` untuk descriptor combined tanpa token **dipertahankan**
  (quirk sumber). URL di-parse dengan ekstraktor host/path/protocol kecil, bukan
  crate URL baru.
* `capabilities-core` memport tabel capability + `getThinkingLevels`,
  `applyThinking`, `filterToOpenAIFormat`, `prepareClaudeRequest`,
  `ensureTrailingUserTurn`, `normalizeThinkingConfig`; memakai/memperluas helper
  `schema-translator::thinking_unified` yang sudah ada alih-alih menduplikasi.
* Nama header mempertahankan casing sumber (`serde_json::Map`, bukan
  `HeaderMap` yang lowercase).

**Bukti.** Dijalankan oleh subagent pada crate masing-masing; status akhir ada di
laporan fase. Lihat ADR-117 untuk provider-registry.

## ADR-120 — Route batch: `/api/combos` + `/api/keys` CRUD, dengan bukti kontrak

**Konteks.** Gap-scan memilih batch ini: repo (`combos.rs`, `api_keys.rs`), `key-access-core`
dan `AppState` sudah ada; yang kurang hanya modul route + pendaftaran + test kontrak.

**Keputusan.**
1. Handler memakai repo yang sudah ada; nama combo divalidasi `/^[a-zA-Z0-9_.-]+$/`
   persis, pesan error byte-identik (`Name is required`, `Combo name already exists`,
   `Combo not found`, `Key not found`, `Key deleted successfully`).
2. `POST /api/keys` **hanya** mengembalikan `{key,name,id,machineId}` dan `machineId`
   selalu dari server (`AppState::machine_id`), tidak pernah dari body.
3. `PUT /api/keys/:id` hanya menerima `isActive`/`access`; `access` lewat
   `validate_key_access_input` yang gagal-tertutup.
4. `resetComboRotation` (state rotasi in-memory JS) **ditunda** sampai runtime routing
   diport; tidak ada perilaku antrian yang berubah.

**Bukti.** `server` 4 test kontrak (siklus penuh combos+keys, 404, penolakan tanpa auth)
dan `tests/compat/crud-crosscheck.mjs` yang membandingkan status/body/urutan kunci dengan
route JS (18 pemeriksaan) — semua cocok.

## ADR-121 — `exportDb`/`importDb`: barrel DB yang hilang

**Konteks.** Gap-scan menemukan `src/lib/db/index.js`'s `exportDb`/`importDb` belum punya
padanan Rust — satu-satunya lubang nyata di Fase 2. Dipakai `/api/settings/database`.

**Keputusan.**
1. `export_db` membangun objek dengan urutan kunci literal sumber
   (`settings, providerConnections, …, pricing`) dan mengelompokkan `kv` per `scope`.
2. `import_db` menghapus semua tabel dalam satu transaksi, lalu memulihkan. `access`
   API key divalidasi **sebelum** commit, jadi backup rusak ditolak dan tabel tetap utuh.
3. Bug pada port sendiri ditemukan lewat test: query hanya memilih `key, value` padahal
   pengelompokan memakai `scope`; proyeksi diperbaiki (`SELECT scope, key, value`).

**Bukti.** `db-repos` 97 test (17 baru untuk export/import): round-trip penuh, wipe,
payload non-objek ditolak, `access` rusak menggagalkan seluruh impor, key tanpa `access`
kembali unrestricted.

## ADR-122 — `ssrf-guard-core`: port kontrol keamanan SSRF (prioritas tertinggi)

**Konteks.** `src/shared/utils/ssrfGuard.js` adalah kontrol keamanan, bukan utilitas:
tiga lapis melindungi fetch server-side dari target internal/metadata.

**Keputusan.**
1. Port ketiga lapis logika validasi: literal host check, resolusi DNS (resolver
   diinjeksi agar deterministik), dan kerangka redirect manual.
2. IPv6 **di-parse menjadi 8 grup 16-bit** lalu diperiksa secara numerik — bukan dicocokkan
   sebagai teks — karena `"::ffff:127.0.0.1"` dan `"::ffff:7f00:1"` adalah alamat yang sama.
   Ini menutup kelas bypass yang pernah nyata di sumber.
3. Titik trailing (`"localhost."`) dinormalisasi sebelum semua perbandingan.
4. Rentang IPv4 yang dilarang dipertahankan persis: 0/8, 10/8, 100.64/10 (CGNAT), 127/8,
   169.254/16 (metadata cloud), 172.16/12, 192.168/16.

**Bukti.** `ssrf-guard-core` 5 test + `tests/compat/ssrf-guard-crosscheck.mjs`: 41 URL
dibandingkan dengan `assertPublicUrl` JS hidup — termasuk semua bentuk IPv6 (mapped, NAT64,
IPv4-compatible), trailing dot, `.internal`/`.local`, dan host publik yang harus lolos.
**Semua cocok.**

## ADR-123 — `provider-registry`/`executor-core`/`capabilities-core`/`usage-repo` diverifikasi

**Konteks.** Port Fase 4/5 ini ditulis sebagian oleh subagent yang sempat gagal di tengah;
"laporan selesai" bukan bukti. Semua diverifikasi terhadap oracle JS.

**Bukti & koreksi.**
- `executor-core` 47 test + `tests/compat/executor-crosscheck.mjs`: **832 kasus** (URL,
  header, transform) over 104 provider dibandingkan dengan `DefaultExecutor` JS — cocok.
  Ditemukan & diperbaiki tiga bug nyata dari laporan subagent: skema auth `bearer` menulis
  `"Bearer undefined"` (quirk sumber) sedangkan skema mentah **tidak** menulis header saat
  token kosong; `clineHeaders` ditimpa `applyAuth` (bukan `workos:` ganda); konteks uji
  `nous` harus lewat `credentials.providerSpecificData.baseUrl`.
- `capabilities-core` 11 test. Tiga ekspektasi uji awal **salah** dan dikoreksi setelah
  diukur pada JS: `stripAll` menyisakan `generationConfig:{}`/`params:{}`; pesan
  thinking-only dihapus seluruhnya; `dropOutputConfig` menghapus `output_config` penuh;
  `gpt-5.5` berformat `openai` sehingga target responses tidak menulis `reasoning`;
  `gemini-3-pro` berformat `gemini-level` sehingga keluar `thinkingLevel`, bukan budget.
- `provider-registry` 106+129+26+96 entri cocok penuh (`tests/compat/providers-crosscheck.mjs`).
- `usage-repo` 22 test (masking, agregasi harian, dedup, chart, log format).

**Catatan.** `bedrock`/`bedrock-xai` memakai `BedrockExecutor`, bukan `DefaultExecutor`, jadi
dikecualikan dari crosscheck executor (bukan kegagalan).

## ADR-124 — `openai-to-claude.js`: state machine streaming Claude diport

**Konteks.** `openaiToClaudeResponse` (267 baris) adalah translator jawaban yang
paling banyak dipakai: setiap klien Claude yang bicara ke provider OpenAI-shaped
lewat jalur ini. Ia bukan transformasi murni — ia memegang blok thinking/teks,
membuka/menutup `content_block_*`, menampung argumen tool, dan menutup dengan
`message_delta` + `message_stop`. Sebelum ADR ini belum ada padanannya.

**Keputusan.**
1. State dipisah ke [`ClaudeStreamState`] bertipe, bukan `Value` bebas. `toolCalls`
   dan `toolArgBuffers` adalah `Vec<(i64, _)>`, bukan `HashMap` — urutan sisip
   JS `Map` adalah bagian kontrak (blok ditutup pada urutan dibuka).
2. Jam diinjeksi (`now_ms`): sumber memanggil `Date.now()` untuk `msg_<ts>`.
3. Argumen tool **ditampung lalu dikirim sekali** sebagai `input_json_delta` saat
   finish. Ini meniru sumber karena `sanitizeToolArgs` menulis ulang `Read`
   (`limit`/`offset`/`pages`) dan potongan JSON setengah jadi tidak bisa di-parse.
4. `sanitizeReadArgs` memakai `[0-9]` bukan `\d` (`/^\d+$/` JS = ASCII), dan
   `offset:"-3"` yang jadi `0` (bukan `-3`) karena konversi string→angka terjadi
   lebih dulu lalu clamp dijalankan pada nilai yang sudah angka.
5. Angka ditulis dengan pembeda int/float dihapus (`7`, bukan `7.0`) supaya serde
   memancarkan teks yang sama dengan `JSON.stringify`.

**Bukti.** `translator-openai-core` 9 test baru (hijau) dan
`tests/compat/translator-openai-to-claude-crosscheck.mjs`: 5 skrip streaming
(teks+reasoning+usage, tool bertumpuk dengan id berulang dan index tak
berurutan, sanitasi `Read` termasuk JSON rusak, id pendek + `extend_fields`,
reasoning lintas vendor) dibandingkan penuh dengan translator JS hidup —
**5/5 cocok**. Workspace: `cargo test --workspace` 1.503 lulus, `fmt`/`clippy
-D warnings` bersih.

**Status.** Fungsi selesai. `register(FORMATS.OPENAI, FORMATS.CLAUDE, …)` masih
wiring Fase 5, tidak diklaim.

## ADR-125 — `translator-dispatch`: pipeline `translateRequest`/`translateResponse` hidup

**Konteks.** ADR-118 mengklaim crate `translator-dispatch` ada; di disk dan di
git history crate itu **tidak pernah ada**. Translator per-fungsi sudah diport,
tapi tidak ada kode yang menjalankan urutan pipeline (strip → normalize → tool
ids → thinking → pair → cleanup) atau memilih pasangan lewat tabel.

**Keputusan.**
1. Registry tetap `match` statis, tapi kini di satu tempat ([`apply_request_pair`]
   / [`to_openai`] / [`from_openai`]) — bukan `Map` yang diisi efek samping import.
2. Pivot OpenAI dipertahankan: pasangan langsung dicek lebih dulu (`claude:kiro`),
   sisanya lewat `openai` sebagai format antara.
3. Input yang di sumber dibaca dari global (`Date.now()`, `crypto.randomUUID()`,
   `process.cwd()`, signature store Gemini, session store) diinject lewat
   `DispatchEnv` supaya deterministik.
4. `_toolNameMap` dikembalikan **out-of-band** (`TranslatedRequest::tool_name_map`)
   alih-alih ditempel di body: di sumber nilainya `Map` JS yang `JSON.stringify`-nya
   `{}`, jadi tidak ada kontrak wire yang hilang.
5. Dua pasangan request (`openai-responses→openai`, `openai→openai-responses`)
   **belum punya port**; keduanya mengembalikan `None` (body lewat apa adanya)
   dan ditandai di kode, bukan disamarkan.

**Bukti.** `tests/compat/translator-dispatch-crosscheck.mjs`: 5 skenario
(claude→openai langsung, gemini→claude pivot, openai→claude dengan `strip[]` +
thinking, openai→openai, pasangan tak dikenal) dibandingkan penuh dengan
`translateRequest` JS hidup — **5/5 cocok**.

## ADR-126 — `provider-models-core`: lookup model + aturan provider

**Konteks.** `open-sse/config/providerModels.js` dan `open-sse/services/provider.js`
adalah dua berkas yang dibaca setiap jalur routing (target format, transport,
strip list, upstream id, alias→id). Tanpa keduanya `handleChatCore` tidak bisa
dimulai.

**Keputusan.**
1. Data tidak diduplikasi: `provider-registry` sudah memuat `PROVIDER_MODELS`,
   jadi crate ini hanya lapisan aturan di atasnya.
2. **Dua tabel alias, dan perbedaannya nyata.** `PROVIDER_ID_TO_ALIAS`
   (registry `alias || id`) adalah kunci `PROVIDER_MODELS`; `ALIAS_TO_PROVIDER_ID`
   juga menerima `aliases[]`. Karena itu `ocg` merutekan ke `opencode-go` tapi
   **tidak** menemukan model — persis seperti sumber. Sempat salah diterapkan
   sekaligus, tertangkap crosscheck (20 kasus gagal), lalu diperbaiki.
3. `getDefaultModel` sengaja **tidak** me-resolve alias ke id (sumber mengindeks
   tabel langsung), sehingga `kiro` → `null` sedangkan `kr` → model pertama.
4. Tabel alias digenerate (`tests/compat/gen-provider-aliases.mjs`), bukan diketik.

**Bukti.** `tests/compat/provider-models-crosscheck.mjs` — **138/138** cocok
(110 lookup model × 8 field, 7 upstream-id termasuk tier/suffix, 14 provider ×
6 field, 7 aturan body).

## ADR-127 — `executor-runtime`: satu round trip upstream + tangga retry

**Konteks.** `executor-core` memport `buildUrl`/`buildHeaders`/`transformRequest`
sebagai fungsi murni; yang tidak ada adalah kode yang benar-benar memanggil
upstream dan menerapkan `BaseExecutor.execute`'s retry/fallback.

**Keputusan.**
1. `reqwest` dengan `rustls-tls-native-roots`, satu `Client` di `AppState` —
   padanan satu dispatcher `undici` di sumber.
2. Tangga retry disalin apa adanya: `502/503/504` mengulang URL yang sama
   (default 3/3/2 percobaan, delay 3000/2000/3000 ms), `429` **tidak** mengulang
   melainkan pindah ke URL fallback berikutnya, connect timeout dipetakan ke
   tangga 502, dan pembatalan pemanggil diteruskan tanpa retry.
3. Override `retry` per-provider dari registry menang atas tabel default.
4. **Catatan keamanan:** URL upstream berasal dari registry atau `baseUrl` yang
   diisi pengguna. Sumber tidak menjalankan `assertPublicUrl` di jalur ini dan
   port juga tidak — tapi `ssrf-guard-core` tetap wajib di jalur yang mengambil
   URL dari data request (`/api/proxy-pools/*/test`, helper web-login).

**Bukti.** 4 unit test (normalisasi entri retry, tabel default, aturan 429,
override registry) + 6 test integrasi route `/v1/chat/completions` terhadap
upstream mock lokal `127.0.0.1` (round trip non-stream, stream SSE, error
upstream diteruskan, model hilang 400, provider tak dikenal 404, `requireApiKey`
menolak tanpa memanggil upstream).

## ADR-128 — Route `/v1/chat/completions`: spine end-to-end pertama

**Konteks.** Sebelum ADR ini tidak ada satu pun jalur yang menghubungkan body
request ke upstream dan kembali — registry, translator, executor, dan SSE writer
ada, tapi tidak ada yang menyusunnya.

**Keputusan.**
1. Urutan mengikuti `handleChat` → `handleChatCore`: `requireApiKey` → resolve
   model → target format & transport per-model → kredensial → `translateRequest`
   → `execute` → `translateResponse` → SSE/JSON.
2. `body.model` diganti `getModelUpstreamId` sebelum dikirim; alias layer tidak
   bocor ke upstream.
3. Streaming memakai satu `tokio::spawn` + channel: buffer SSE dipotong per
   `\n\n`, tiap frame ditranslate, frame hasil diformat `format_sse`, `[DONE]`
   diteruskan.
4. Error upstream dibatasi 300 karakter sebelum diteruskan ke klien (sebagian
   provider memantulkan isi request ke body error).
5. **Belum ada:** ekspansi combo dan loop multi-akun — keduanya butuh
   `combo.js`/`accountFallback.js`. Request untuk combo saat ini berakhir 404,
   bukan jawaban salah.

**Bukti.** 6 test integrasi (lihat ADR-127) + 4 unit test (ekstraksi API key,
pembatasan error, bentuk UUID v4, tanggal ISO).

## ADR-129 — `oauth-core`: PKCE, alur otorisasi, refresh

**Keputusan.**
1. Verifier/state dari CSPRNG (`/dev/urandom`), gagal-tertutup — tidak ada
   fallback ke PRNG lemah.
2. `state` single-use dan terikat redirect URI; percobaan yang gagal **ikut**
   menghabiskan flow, jadi callback dengan URI salah tidak bisa diulang.
3. Flow kedaluwarsa setelah 5 menit; kedaluwarsa dan "tidak dikenal" dibedakan
   hanya untuk log, keduanya ditolak.
4. Perbandingan `state` constant-time.
5. Body token menuruti `encoding` registry (`form` vs `json`) dan hanya memuat
   `client_secret` bila provider memang memilikinya.

**Bukti.** 10 unit test, termasuk vektor RFC 7636 Appendix B (`code_challenge`).

**Status.** Lapisan protokol selesai. Bagian interaktif CLI (bind port loopback,
buka browser, tunggu redirect) tetap di `cli/`; alur `[provider]/[action]` per
provider di `/api/oauth/*` belum diport dan tidak diklaim.

## ADR-130 — `/api/models*` diport dengan dua semantik alias yang berbeda

**Konteks.** `src/app/api/models/route.js` menulis `model → alias`, sedangkan
`src/app/api/models/alias/route.js` menulis `alias → model`. Itu tidak konsisten,
tapi ia kontrak: klien membaca satu dan menulis yang lain.

**Keputusan.** Keduanya direproduksi apa adanya dan perbedaannya didokumentasikan
di modul, bukan "diperbaiki" diam-diam. `AI_MODELS` tidak disalin: ia hanya
`PROVIDER_MODELS` yang di-flatten, jadi dibangun dari `provider-registry`.

**Bukti.** 1 unit test alias registry + cakupan route lewat test kontrak `server`.

## ADR-131 — `/api/settings`, `/api/pricing`, `/api/tags`, `/api/version`

**Keputusan (keamanan lebih dulu).**
1. `GET /api/settings` tidak pernah mengembalikan `password` atau
   `oidcClientSecret`; ia melaporkan `hasPassword`/`oidcConfigured`.
2. `PATCH /api/settings` membuang `password` dan `mitmSudoEncrypted` dari body
   **sebelum** apa pun membacanya (CWE-915). Password baru mewajibkan password
   lama bila sudah ada; bcrypt yang tidak terbaca gagal-tertutup.
3. `PATCH /api/pricing` memvalidasi setiap field (`input`, `output`, `cached`,
   `reasoning`, `cache_creation`) sebagai angka non-negatif sebelum menyimpan.
4. `/api/version` memanggil registry npm tanpa kredensial dan menurunkan
   kegagalan menjadi `latestVersion: null`, bukan error 500.

**Bukti.** 4 unit test (payload menyembunyikan dua secret, OIDC belum
terkonfigurasi, perbandingan versi numerik, daftar kunci terproteksi).

## ADR-137 — `/v1/models/{*path}`: catch-all kind dan lookup model

**Konteks.** `src/app/api/v1/models/[...model]/route.js` melayani dua hal dengan satu
URL: slug kapabilitas (`image`, `tts`, `stt`, `embedding`, `image-to-text`, `web`) dan
lookup satu model (`provider/model`). Parameter catch-all diperlukan karena id model
berisi `/`.

**Keputusan.**
1. `server/src/routes/v1.rs` memasang `/v1/models/{*path}` di samping `/v1/models` dan
   `/v1/models/info`. Path di-trim, lalu satu segmen yang cocok slug → daftar
   terfilter; selain itu → lookup dengan 404 berbadan
   `{error:{message,type:"invalid_request_error",code:"model_not_found"}}`.
2. **Deviasi sadar dari source:** `listable_models` sekarang menetapkan `kind`
   **per model**, bukan dari model pertama provider. Source JS memang per-model
   (`modelKind(model)`); versi Rust sebelumnya memberi satu kind untuk seluruh
   provider sehingga `/v1/models/image` bisa memuat model chat. Dicatat di sini
   karena ia memperbaiki perilaku, bukan mereproduksinya.

**Bukti.** `tests/v1_extra_routes.rs` (slug terfilter, id tak dikenal → 404, id dari
daftar → 200).

## ADR-138 — `/v1/systemone`

**Keputusan.** `server/src/routes/systemone.rs` memport `handleSystemone` +
`systemoneCore`:
1. Validasi payload di batas kepercayaan (`state` wajib; `questions` atau `fields`
   menurut `payloadShape` model; model tak terdaftar menerima keduanya).
2. URL dari `systemoneConfig` registry, `providerSpecificData.baseUrl` menimpanya
   lewat `buildSystemoneUrl` — tanpa menggandakan `/v1` atau `/v1/systemone`.
3. `{accountId}`/`{model}` di-expand, selector upstream diganti
   (`model_upstream_id`, atau `upstreamModelId` custom model).
4. Amplop Cloudflare `{result:{answers}}` dibuka sebelum dikirim ke klien.
5. Usage dicatat best-effort; kegagalan tulis tidak menggagalkan panggilan.

**Keamanan.** `requireApiKey` + kontrol akses per-key jalan sebelum lookup kredensial.
Token hanya ke header upstream, tidak pernah ke log atau body error.

**Bukti.** 5 unit test (`validate_payload`, `build_url`) + 2 test integrasi dengan
upstream mock lokal.

## ADR-139 — `/v1/videos/*`

**Keputusan.** `server/src/routes/videos.rs` memport `handleVideoCreate`/`handleVideoGet`
+ `handleVideoProxyCore` (bentuk xAI):
1. Body JSON diparse hanya untuk prefix model; **body multipart diteruskan byte-per-byte**
   (re-encode akan mengubah boundary).
2. Prefix provider dibuang dari `model` sebelum diteruskan.
3. Rotasi akun hanya untuk 401/403/429 — status yang upstream kembalikan **sebelum**
   job dibuat. 5xx/network error tidak pernah dikirim ulang.
4. `x-9router-connection-id` dikembalikan agar klien bisa mem-poll akun yang sama.

**Keamanan.**
- `sanitizeSecrets`: `Bearer <8+ char>` dan nilai `accessToken`/`refreshToken`/`apiKey`
  koneksi diganti `[redacted]` sebelum menyentuh klien.
- Body tanpa model yang terbaca (multipart) **ditolak** untuk key terbatas:
  target yang tak bisa diverifikasi bukan target yang diizinkan.
- Poll tanpa kredensial → 400, bukan kredensial akun lain.

**Batas.** Jalur `videoConfig.executorDriven` (browser executor, `generateMedia`)
menjawab **501** — port executor media belum ada. Adapter `openrouter`/`vertex` juga
belum diport (vertex butuh minting token SA RS256).

**Bukti.** 3 unit test sanitasi/encoding + 3 test integrasi (tanpa kredensial → 400,
combo → 400, poll tanpa kredensial → 400).

## ADR-140 — `/v1beta/models/{*path}`

**Keputusan.** `server/src/routes/gemini_v1beta.rs`:
1. `:streamGenerateContent` vs `:generateContent` ditentukan **sufiks URL**, bukan field
   body — konvensi Gemini API yang dipakai `@google/genai`.
2. Jalur TTS native (model `tts` Gemini, atau `responseModalities` memuat `AUDIO`)
   diteruskan langsung ke `generativelanguage.googleapis.com` dengan kredensial
   koneksi; jalur lain dikonversi ke bentuk internal, lewat `chat_completions`, lalu
   dikonversi balik (`GenerateContentResponse` atau Gemini SSE tanpa `[DONE]`).
3. `content-encoding`/`content-length` upstream **tidak** diteruskan: body sudah
   didekode, meneruskan header kompresi membuat klien mendekompres byte polos.

**Keamanan.** Id model menuju URL upstream, jadi divalidasi ke charset Gemini
(`[A-Za-z0-9_.:-]+`) — menutup `..` dan pergantian scheme. `requireApiKey` + kontrol
akses per-key sebelum lookup kredensial.

**Batas.** Konversi Gemini→internal di route ini tetap lossy seperti source (teks saja:
system instruction + satu pesan per `contents`), dan body asli tidak membawa
`tools`/`generationConfig` lain.

**Bukti.** 5 unit test (path, charset, modality, konversi body, peta finish_reason) +
1 test integrasi end-to-end non-streaming.

## ADR-141 — Kontrol akses per-API-key di Rust

**Konteks.** `src/sse/services/keyAccess.js` menegakkan allow list pada **semua** jalur
inferensi. Port Rust sebelumnya hanya punya helper murni (`key-access-core`) — tidak
ada enforcer, sehingga key terbatas bisa memanggil model apa pun lewat
`/v1/chat/completions`, `/v1/embeddings`, `/v1/search`, `/v1/models`, dst.

**Keputusan.** `server/src/key_access.rs` memport mesin DB-nya:
`extract_client_api_key` (Bearer → `x-api-key` → `x-goog-api-key` → `?key=`),
`context`, `enforce`, `enforce_resolved`, `enforce_provider`, `filter_models_list`.
Pencocokan exact + case-insensitive pada identitas **hasil resolve** (alias dan combo
resolve ke target yang sama). Dipakai di: chat/completions, embeddings, images, tts,
stt, search, web/fetch, models (+catch-all), systemone, videos, v1beta native TTS.

**Keamanan.**
- Urutan pembacaan key sama dengan guard; membaca lebih sedikit akan membuat key
  terbatas yang dikirim sebagai `x-goog-api-key` tampak "tanpa key" = tak terbatas.
- Pemeriksaan jalan **sebelum** lookup kredensial: permintaan yang ditolak tidak
  pernah menyentuh akun provider.
- Target yang tak bisa diverifikasi (model kosong, body multipart) ditolak untuk key
  terbatas.

**Bukti.** 2 unit test di `key_access.rs`, 3 test integrasi (allow list kosong
menyembunyikan semua model; model di luar daftar → 403 dengan pesan source), dan
`tests/unit/key-access.test.js` tetap 24/24.

## ADR-142 — Lima pemindai `auto-import` kredensial lokal

**Konteks.** `oauth/{commandcode,kiro,cursor,zed,xiaomi-mimo}/auto-import` membaca
penyimpanan kredensial aplikasi lain di mesin ini. Semuanya read-only dan tidak
pernah menyimpan apa pun — klien mem-POST hasilnya ke route import masing-masing.

**Keputusan.** `server/src/routes/oauth_auto_import.rs`, satu fungsi per sumber,
semua path dibangun dari `$HOME`/`$APPDATA`/`$XDG_*` + segmen **konstanta**.

1. **commandcode** — `~/.commandcode/auth.json`, `apiKey` wajib.
2. **kiro** — `~/.aws/sso/cache/*.json` (yang berawalan `aorAAAAAG`), lalu
   `clientIdHash` → file registrasi klien, lalu ARN profil dari
   `profile.json`. ARN dinormalkan ke `us-east-1` (`normalize_codewhisperer_arn`),
   seperti sumber — gateway menolak region lain.
3. **cursor** — `state.vscdb` dibaca lewat driver SQLite crate sendiri, jadi
   tidak butuh biner `sqlite3` maupun addon native. Cek "terpasang" di Linux
   (`cursor` di PATH atau `.desktop`) tetap dipertahankan.
4. **zed** — keyring OS: `secret-tool` (Linux), `security` (macOS), Credential
   Manager via PowerShell `CredRead` (Windows). Parser `parseSecretToolSearch`
   memindai stderr **dan** stdout karena versi secret-tool berbeda menaruh
   atribut di salah satunya. `systemId` dari `kv_store` Zed, UUID acak bila tak ada.
5. **xiaomi-mimo** — `auth.json` MiMo Desktop; `passToken` dari cookie store
   **tidak** dipindai (baca cookie DB yang terkunci saat Desktop berjalan);
   medan itu dikembalikan `null` secara eksplisit.

**Keamanan.** Scanner read-only, kredensial tidak pernah masuk log; pesan error
hanya menyebut file mana yang diperiksa dan mengapa gagal parse.

**Bukti.** 5 unit test (ARN, parser secret-tool, normalisasi JSON-string, bentuk
UUID, path di bawah `$HOME`).

## ADR-143 — Sisa endpoint `/api/oauth/*` per provider

**Keputusan.** `server/src/routes/oauth_extra.rs`:

1. `kiro/social-authorize` — PKCE S256 + URL `prod.us-east-1.auth.desktop.kiro.dev`,
   `redirect_uri=kiro://kiro.kiroAgent/authenticate-success` (satu-satunya yang
   di-whitelist Cognito).
2. `kiro/social-exchange` — POST ke layanan auth Kiro, lalu simpan koneksi;
   email diambil dari JWT (`email` → `preferred_username` → `sub`).
3. `kiro/import-cli-proxy` — `normalizeKiroExternalIdpAuth`. **Urutan validasi
   mengikuti sumber**: `access_token`, `refresh_token`, `client_id`,
   `token_endpoint`, `scopes`, `profile_arn` — tiap medan dilaporkan sendiri.
   `token_endpoint` divalidasi ke allow-list Microsoft di `utils-core`.
4. `xiaomi-mimo/api-key` — validasi `sk-` di depan (selalu), probe `/models`
   (soft-fail: jaringan terblokir tidak menggagalkan import), dedup berdasarkan
   uid / key / identitas sesi+region, lalu create atau update di tempat.
5. `xiaomi-mimo/login/{start,status}` — dua hop login Desktop (`me` → SSO →
   SPA). Sesi disimpan di `AppState::login_sessions` (map ber-key, TTL 15 menit,
   disapu tiap `start`) alih-alih cookie: satu proses Rust punya satu memori, jadi
   ini ekuivalen dan tidak mengekspos apa pun ke klien.

**Batas.** Proxy halaman `account.xiaomi.com` (`src/proxy.js` → `runTakeover`)
tidak diport: ia middleware penuh yang meneruskan lalu lintas browser, bukan
endpoint backend. `login/status` mengembalikan `pending` sampai identitas
tertangkap oleh jalur itu.

**Bukti.** 7 unit test (URL social, email JWT, validasi external_idp + urutannya,
peta region, parsing path URL).

## ADR-144 — Scheduler latar dan refresh token

**Konteks.** `initializeApp.js` + `backgroundTokenRefresh.js` menyalakan
scheduler sekali per proses. Port Rust sebelumnya **tidak punya scheduler sama
sekali**, dan `checkAndRefreshToken` tidak ada di jalur chat.

**Keputusan.**

1. Crate baru **`token-refresh-core`** — bagian murni (jam di-inject):
   `parse_time_ms`, `credential_expiry_ms`, `should_refresh_credentials`,
   `merge_refreshed_credentials`, `select_connections_needing_refresh`.
2. `server/src/services/token_refresh.rs` — bagian jaringan
   (`refresh_token_by_provider`) dari `oauth_config` registry. Provider yang
   butuh langkah non-OAuth (`vertex`, `github`, `kiro`) menjawab dengan error
   eksplisit, bukan setengah implementasi.
3. `server/src/services/scheduler.rs` — dua scheduler:
   - token refresh: tick awal 10 dtk, interval 5 mnt, **fail-open** per koneksi,
     jeda berjitter antar akun (12 dtk untuk `antigravity`/`gemini-cli`, 1,5 dtk
     lainnya) supaya tidak membanjiri Google. `DISABLE_BACKGROUND_TOKEN_REFRESH`
     mematikan seluruhnya.
   - watchdog tunnel 60 dtk: hanya memulihkan transport yang diaktifkan user,
     dan re-read settings tiap tick sehingga toggle berlaku tanpa restart.
4. Jalur chat memanggil refresh proaktif sebelum attempt (`attempt_with_credentials`),
   menulis balik hasilnya lewat `update_provider_connection` — sama seperti
   `checkAndRefreshToken`.
5. `main.rs` memulai keduanya dengan `Weak<AppState>`; shutdown membatalkan
   handle-nya, jadi tidak ada task yang menahan DB.

**Bukti.** 7 unit test di `token-refresh-core`, 2 di `scheduler`
(env truthiness, monitoring), plus 1825 test workspace.

## ADR-145 — `9router show` di binary Rust

**Keputusan.** `server/src/cli.rs` + dispatch di `main.rs`:

* `show [tool…] [--json]` membaca config lokal setiap tool lewat
  `routes::cli_tools::tool_status` (pembaca yang sama dengan route dashboard,
  jadi keduanya tak bisa berbeda), dan **selalu memasking** API key
  (`mask_key`: 4 karakter awal + `…` + 4 terakhir).
* `--version` / `--help` menjawab dari binary yang sama.

**Yang tidak diport, dan alasannya.** Launcher `cli/cli.js` (port scan, PID
record, supervisi proses, auto-update, buka browser, tray) men-spawn proses
**Node**. Di port ini server *adalah* binary Rust, jadi pekerjaan launcher
dikerjakan `main.rs` (bind, migrasi, scheduler, shutdown graceful); mereproduksi
logika spawn/update Node akan mensupervisi proses yang tidak ada lagi. Tray
adalah urusan GUI native, di luar backend. `connect` menulis config tool — itu
sudah tersedia sebagai `/api/cli-tools/<tool>-settings`, dan parser argumennya
ada di paket launcher.

**Bukti.** 5 unit test (masking, normalisasi URL, `v1` tunggal, cakupan tool,
id tak dikenal) + smoke `9router show --json` pada binary nyata.

## ADR-146 — Menutup gap audit penutupan

**Konteks.** Audit read-only menemukan enam gap perilaku di balik klaim
"176/176 route". Route terdaftar belum berarti handler berperilaku sama.

**Keputusan.**

1. **Refresh token jadi satu helper.** `services/token_refresh.rs::ensure_fresh_credentials(state, provider, creds, force)` — memutuskan, menyegarkan, dan
   **menulis balik** hasilnya; fail-open (kegagalan refresh mengembalikan kredensial
   apa adanya, seperti sumber). Dipakai oleh:
   - `chat.rs` (proaktif, sebelum attempt),
   - `media_v1.rs::select_credentials` → embeddings, images, tts, transcriptions, search,
   - `systemone.rs`, `videos.rs`, `gemini_v1beta.rs` (TTS native),
   - `providers.rs::probe_connection` (test koneksi OAuth),
   - `usage_connection.rs` (codex-reset-credits GET).
2. **Retry 401/403 sekali** di `run_single_model`: forced refresh → satu percobaan
   ulang. Tidak pernah loop; bila refresh gagal, jalur fallback akun/model yang ada
   tetap berjalan. Ini perilaku `chatCore.js:449-491`.
3. **Buffer log konsol** (`services/console_logs.rs`): cincin 200 baris, batch 50,
   flush 100 ms, ANSI dibuang, event `line`/`lines`/`clear`, subscriber putus
   dibersihkan. `GET`/`DELETE`/stream `/api/translator/console-logs` kini mengirim
   data nyata; `chat.rs` mencatat baris ROUTING dan error upstream (teks sudah
   dipotong 300 karakter, tanpa header/kredensial).
4. **Method yang hilang**: `GET`+`DELETE /api/providers/web-login`,
   `GET /api/oauth/cursor/import`, `GET /api/usage/{id}/codex-reset-credits`,
   `DELETE`+`PATCH /api/cli-tools/antigravity-mitm`, `OPTIONS /api/tags`.
   `POST web-login` dan `PATCH mitm` tetap 501/eksplisit karena butuh browser dan
   helper DNS/CA yang tidak ada di build ini.
5. **`POST /api/providers/{id}/test`** kembali ke kontrak sumber
   `{valid, error, refreshed}`. Provider tanpa `validateUrl` → `valid:false,
   error:"Provider test not supported"` — bukan `{ok:true, skipped:true}`.
6. **`mask_key`** disamakan persis: `<12` unit UTF-16 → `****`, selain itu
   `6 depan…4 belakang`.

**Deviasi yang tetap terbuka (bukan gap perilaku).** Body stream SSE tetap
`{"type":…}` seperti sumber, tetapi header SSE Rust ditambah `Cache-Control`/
`Connection` oleh `axum::Sse` — superset yang kompatibel. Token push tidak pernah
memuat kutipan request body.

**Bukti.** `tests/audit_gaps.rs` (13 kasus), `tests/token_refresh.rs` (5),
`tests/route_parity.rs` (3, termasuk uji mutasi), 7 unit test buffer, dan smoke
runtime nyata: `logs:["log ROUTING openai/gpt-4o"]` lalu stream
`init` → `line` → `lines`, DELETE mengosongkan.

**Koreksi (audit lanjutan, 2026-11-27).** Dua klaim di atas ternyata belum
benar-benar terpasang, dan satu bug laten ketemu saat menutupnya:

- `systemone.rs` mulanya **tidak** memanggil helper — kredensial hasil seleksi
  langsung dikirim ke upstream. Kini cabang `Selection::Credentials` me-refresh
  sebelum request, dan jalur API-key tetap tidak tersentuh (helper mengembalikan
  kredensial apa adanya bila tak ada refresh token).
- Scheduler (`services/scheduler.rs`) mulanya memanggil `refresh_token_by_provider`
  langsung, jadi refresh latar dan refresh request-path **tidak** berbagi lock.
  Kini `refresh_connection` memakai `ensure_fresh_credentials(..., force = true)`.
- Bug laten: `refresh_token_by_provider` mengembalikan body OAuth mentah
  (`access_token`, `expires_in`), sedangkan `merge_refreshed_credentials` membaca
  bentuk kredensial (`accessToken`, `expiresIn`). Akibatnya setiap refresh
  OpenAI/xAI/Codex dkk. dianggap "tidak menghasilkan kredensial" dan token baru
  tidak pernah tersimpan. Sekarang `token_response_to_credentials` memetakan
  snake_case → camelCase sebelum merge.

**Bukti tambahan.** `tests/token_refresh_lock.rs` (4), `tests/systemone_refresh.rs`
(3). Yang pertama menjalankan endpoint token mock yang **merotasi** token dan
menolak token yang sudah dipakai (`invalid_grant`) — satu koneksi, tiga pemanggil
bersamaan: token awal dipakai tepat sekali, kredensial akhir valid, hasil
dipersistensikan; dua koneksi berbeda tidak saling menunggu.

**Koreksi 2026-11-27 — dedupe per nilai token.** Lock per koneksi ternyata
**tidak** cukup: dua baris `providerConnections` boleh berbagi satu refresh token
(lihat `bulk-import`, dan aturan "access_token: never dedup" di
`db-repos/src/connections.rs`), sehingga id koneksi berbeda memberi lock berbeda
dan keduanya mem-POST token yang sama. `dedup_by_refresh_token` sekarang meniru
`dedupRefresh`: kunci `provider:refreshToken`, hasil `Ok` dipakai ulang selama
10 detik, `Err` tidak di-cache. `connections_sharing_a_refresh_token_rotate_it_once`
gagal bila dedupe dilewati (dibuktikan dengan mem-bypass-nya).

**Batasan yang tetap terbuka.** `if_rotated_by_peer` dan `refreshed_after`
bergantung pada `lastRefreshAt` yang ditulis kedua jalur; penanda di milidetik
yang sama dianggap "tidak lebih baru", jadi waiter memakai token yang sudah
dirotasi (bukan mengulang token lama) — aman, hanya melewatkan satu kesegaran.

## ADR-147 — Guard parity route otomatis

**Konteks.** Dua inventaris manual sama-sama melaporkan "176/176" sementara method
dan handler masih hilang. Hitungan path bukan parity.

**Keputusan.** `tests/route_parity.rs`:
- **Sisi sumber**: struktur direktori `src/app/api/**/route.js` *adalah* daftar
  route (tidak ada parsing JS rapuh); verb dibaca dari `export async function`,
  `export const`, dan re-export `export { GET } from`.
- **Sisi Rust**: router **dijalankan**, bukan di-grep. Setiap path keluarga
  dikirim `OPTIONS`/verb; `405 Method Not Allowed` berarti verb tidak terdaftar.
  Route yang dibangun `format!`, segmen dinamis, atau sub-router tergabung
  terhitung sama.
- Route 501 dihitung terdaftar, tetapi **daftar 501 harus persis** daftar yang
  didokumentasikan — stub baru yang diam-diam menggagalkan test.

**Bukti.** Uji mutasi: menyisipkan satu route fiktif ke sisi sumber membuat test
gagal (`FAILED ... "/api/__parity_canary__"`); tanpa mutasi 3/3 lulus pada 176
route sumber.

## ADR-148 — Seam test tidak memakai environment variable proses

**Konteks.** `tests/token_refresh_lock.rs` dan `tests/systemone_refresh.rs`
mengalihkan endpoint token dengan `std::env::set_var("NINE_ROUTER_TEST_TOKEN_URL")`.
Harness Rust menjalankan test satu binary secara paralel dalam thread: mutasi env
bersama adalah data race (`setenv`/`getenv` tidak thread-safe, dan `set_var`
sudah `unsafe` di edisi 2024), penjaga yang ada hanya mengurutkan test dalam
satu file, dan nilai env yang bocor (test panic sebelum `remove_var`) terbawa ke
test berikutnya.

**Keputusan.** `crates/server/src/test_hooks.rs` — sebuah `Mutex<Option<String>>`
proses dengan guard RAII yang mengosongkannya saat `Drop`. Modulnya
`#[cfg(any(test, feature = "test-hooks"))]`, dan `test-hooks` bukan fitur default,
jadi build produksi tidak punya modul, fungsi, maupun string itu (diverifikasi
dengan `nm`/`strings` pada `target/debug/server`). Endpoint tetap dari registry;
hanya URL-nya yang bisa dialihkan.

**Bukti.** `nm -C target/debug/server | grep -ci test_hooks` → 0;
`strings … | grep -c NINE_ROUTER_TEST_TOKEN_URL` → 0. Ketiga file test yang
terdampak lulus; `clippy --all-targets` bersih dengan dan tanpa fitur.

## ADR-149 — Penulisan usage & request-detail di jalur inferensi (Fase 8)

**Konteks.** `usage_repo::save_request_usage`, `track_pending_request` dan
`db_repos::request_details::flush_request_details_batch` sudah diport sejak
ADR-123, tapi hanya `/v1/systemone` yang memanggilnya. Jalur chat — tempat
hampir semua trafik lewat — menulis **nol** baris ke `usageHistory`, jadi
`/api/usage/stats`, `/api/usage/logs`, cost harian dan `/api/usage/request-details`
semuanya kosong pada binary Rust meski dashboard membaca endpoint yang sama.
Penyebabnya bukan fungsi yang hilang, melainkan wiring: `chatCore.js` memanggil
`trackPendingRequest`/`appendRequestLog`/`saveRequestDetail` di setiap cabang
(streaming, non-streaming, error), dan Rust tidak punya padanannya.

**Keputusan.**

1. `db_repos::request_details::RequestDetailsBuffer` — `writeBuffer`,
   `cachedConfig` dan `CONFIG_CACHE_TTL_MS` dari
   `requestDetailsRepo.js`, sebagai state murni. Timer dan hook shutdown tetap
   milik pemanggil (`server::services::scheduler`), sesuai batas yang sudah
   ditetapkan di modul itu. `isFlushing` tidak diport: drain-nya sinkron di
   bawah `Mutex`, jadi tidak ada `await` yang bisa menyisip.
2. `server::services::usage_log` — `record_usage` (`saveUsageStats`),
   `record_pending` (`trackPendingRequest`), `record_detail`/`flush_details`,
   `RequestTracker` (pasangan `started: true`/`false` per request),
   `usage_from_response` (`extractUsageFromResponse`) dan
   `build_request_detail` (`buildRequestDetail`).
3. `chat_with_endpoint` menggantikan `chat_completions` sebagai entry bersama;
   `/v1/messages`, `/v1/responses`, `/v1/responses/compact`,
   `/v1beta/models/{model}:{action}` dan `/v1/api/chat` meneruskan path
   masing-masing sebagai `clientRawRequest.endpoint`, persis seperti sumber
   membaca `url.pathname`. `/v1/chat/completions` tetap nama publiknya.
4. Streaming menulis usage setelah stream benar-benar habis: `mergeUsage`
   melintasi chunk di loop awal dan di task ekor, lalu `tracker.finish`
   dipanggil dari task itu sehingga baris usage tidak hilang saat klien
   memutus setelah frame pertama.
5. `exactEmbeddingUsage` diport harfiah (integer, prompt-only, total cocok,
   `estimated` ditolak) dan dipanggil pada respons 2xx `/v1/embeddings`.

**Yang sengaja tidak berubah.** Token tetap dikanonikalisasi lewat
`usage_core::tracking::canonicalize_usage` sebelum disimpan, jadi dedupe
`save_request_usage` melihat angka yang sama seperti sumber. Dependency baru
`server → usage-core` hanya untuk fungsi murni itu dan `merge_usage`.

**Bukti.** `cargo test -p db-repos --lib` 101 hijau (4 test buffer baru);
`cargo test -p server --lib` 194 hijau; `cargo test -p server --features
test-hooks --test chat_route` 10 hijau; `cargo clippy -p server -p db-repos
--all-targets` tanpa diagnostik; `cargo fmt --check` bersih.

**Belum.** `appendRequestLog` di sumber adalah no-op (`export async function
appendRequestLog() {}`), jadi tidak ada yang perlu diport. Baris log konsol
`saveUsageStats` (`📊 USAGE …`) tidak dicetak — sumber menandainya
`silent: true` di keempat pemanggil chat.

**Update (2026-11-27):** `providerRequest` dan `providerResponse` kini diisi.
`UpstreamResponse.transformed_body` (body yang benar-benar di-POST, =
`finalBody` sumber) disimpan di tracker lewat `set_provider_request` setelah
`execute()`/`execute_shaped` sukses — persis titik sumber membaca
`result.transformedBody`. `providerResponse`: jalur non-streaming menyimpan
body mentah upstream (`responseBody || null` → `truncateField(null)` = `{}` di
lapisan flush, identik dengan `requestDetailsRepo.js`); jalur streaming
menyimpan literal `"[Streaming - raw response not captured]"` saat stream
mulai, lalu detail akhir menulis `response` berbentuk
`{content, thinking, type: "streaming"}` dengan `providerResponse` = konten
terakumulasi (fallback `"[Empty streaming response]"`), meniru
`accumulatedContent`/`accumulatedThinking` di `stream.js`. Detail error
(`tracker.fail`) tetap menyimpan `providerRequest` bila executor sudah
mengembalikan body, seperti cabang `!providerResponse.ok` sumber.

**Masih belum:** `pxpipe`. Tahap pxpipe (dan seluruh token-saver pre-translate:
rtk/headroom/caveman/ponytail) belum ada di jalur chat Rust, jadi tidak ada
summary yang bisa ditulis — menulis `pxpipe: null` palsu bukan parity. Field
ini terisi otomatis begitu tahap compress diport (pemanggil cukup memasukkan
summary ke tracker); lapisan flush `db-repos` sudah menanganinya (js_truthy
gate) sejak ADR-123.

## ADR-150 — Tiga jalur refresh provider: github, kiro, vertex

**Konteks.** ADR-144 menjawab `Err` untuk `vertex`, `github` dan `kiro` karena
refresh mereka bukan OAuth POST biasa. Itu meninggalkan tiga provider tanpa
refresh nyata: scheduler dan jalur chat keduanya gagal fail-open pada mereka,
sehingga koneksi OAuth github/kiro mati saat token kadaluarsa dan vertex
service-account tidak pernah bisa minting token. Sumber
(`open-sse/services/tokenRefresh.js` + `providers.js`) punya handler khusus
untuk ketiganya; sekarang semuanya ada di Rust.

**Keputusan.**

1. `github` dihapus dari daftar tanpa handler: `refreshGitHubToken` di sumber
   hanya delegasi ke `refreshAccessToken("github", …)`, jalur generik. Profile
   `includeClientSecret: (cfg) => !!cfg?.clientSecret` sudah persis aturan
   `token_request` oauth-core (secret hanya bila endpoint punya satu), jadi
   github memakai `refresh_with_endpoint` apa adanya — URL registry
   `https://github.com/login/oauth/access_token`, form body tanpa secret.
2. `kiro` — `refreshKiroToken` dengan tiga cabang dari `providerSpecificData`:
   - `external_idp`: body form dibangun `utils_core::kiro_external_idp`
     (helper yang sama dengan importer), POST ke `tokenEndpoint` psd. Guard
     Microsoft-host https berlaku apa adanya.
   - `idc` (atau clientId+clientSecret ada, terlepas dari authMethod — sumber
     `if (clientId && clientSecret)`): JSON POST camelCase
     (`clientId/clientSecret/refreshToken/grantType`) ke
     `https://oidc.{region}.amazonaws.com/token`, default `us-east-1`.
   - social (builder-id): JSON POST `{"refreshToken": …}` ke
     `socialRefreshUrl` registry dengan header identitas Kiro
     (`buildKiroIdentityHeaders`, seed `clientId || refreshToken ||
     profileArn`, client **runtime** — default argumen sumber; executor
     `build_headers` memakai streaming, jadi pasangan ini diturunkan ulang
     dari `config_core::kiro_client` dengan api/metrics runtime).
   Ketiga cabang lalu menjalankan `resolveKiroProfileArnPatch`: arn tersimpan
   menang, arn dari respons menang berikutnya, else `fetchKiroProfileArn`
   (POST `ListAvailableProfiles` ke codewhisperer, header identitas, swallow
   semua error). Patch masuk sebagai `providerSpecificData: {profileArn}` yang
   `merge_refreshed_credentials` merge ke psd tersimpan.
3. `vertex`/`vertex-partner` — `refreshVertexToken`: `parseVertexSaJson`
   (type service_account + client_email + private_key + project_id, else
   null), mint JWT RS256 dari kunci PKCS#8 (`jsonwebtoken`, sudah dep server
   untuk OIDC) dengan claim set sumber (`scope` cloud-platform, iss
   client_email, aud Google token URL, iat/exp 1 jam), POST
   `grant_type=jwt-bearer` ke `https://oauth2.googleapis.com/token`, cache per
   client_email dengan gate `expiresAt - now > 5*60*1000` (sama dengan
   `vertexTokenCache`). Jawaban `{accessToken, expiresAt}` — `expiresAt`
   langsung, bukan `expiresIn`, seperti sumber.
4. POST + pemetaan respons diekstrak ke `post_token_request` yang dipakai
   semua jalur (error bounded 500 char, non-2xx → `{"error": …}` `Ok`, bukan
   `Err`). `build_refresh_extra` dan sentinel `__raw_form` dihapus — kode
   mati sejak kiro tidak pernah sampai `refresh_with_endpoint`.
5. Dedup per refresh-token tetap membungkus ketiga handler (sumber
   `dedupRefresh("kiro"/…)`; vertex di-sumber tidak dedup via dedupRefresh
   melainkan cache sendiri — cache vertex dipertahankan sebagai cache
   terpisah, dedup generik di atasnya tidak mengubah perilaku karena
   kuncinya token yang tidak berubah).

**Bukti.** Tes baru `crates/server/tests/refresh_handlers.rs` (9): wire github
(URL, content-type, form fields, tanpa secret), dispatch external_idp
(https-guard Microsoft), wire social via seam (`post_kiro_json` + identity
headers, runtime client `api/codewhispererruntime#`), seed-chain identitas,
endpoint-derivation idc, live AWS OIDC (invalid_grant → `Ok(error object)`
status 400), gate SA JSON, claim set JWT (RS256/scope/iss/aud/iat/exp),
cache vertex (hit > 5 mnt, miss < 5 mnt). `cargo test -p server --features
test-hooks` 288 hijau / 11 binary; `cargo clippy -p server --all-targets -D
warnings` bersih; `cargo fmt --check` bersih. Route parity tetap hijau
(176 route).

**Batas parity.** external_idp diverifikasi di level dispatch + validator
(mock http ditolak guard https; bentuk body dikunci tes utils-core) — wire
penuh butuh mock TLS yang client reqwest bersama tidak percaya offline. idc
dan social diuji terhadap host nyata/lokal seperti dijelaskan. Kunci tes
vertex (`fixtures/vertex_test_key.pkcs8`) throwaway 2048-bit, dibangkitkan
lokal, tidak ada nilai rahasia.

## ADR-151 — Envelope usage murni terhubung ke `/api/usage/{id}`

**Konteks.** `usage-report-core` memuat 17 modul envelope hasil port ADR-108/109
(shaping pasca-fetch, transport tetap di JS saat itu). Crate itu **tidak punya
konsumen produksi**: `server::routes::usage_connection` hanya menangani
`xiaomi-mimo`, sisanya jatuh ke fetch generik (`usage.url` registry, body mentah
diteruskan apa adanya). Akibatnya `/api/usage/{id}` untuk groq, opencode-go,
opencode-zen, github, kimi, deeprelay mengembalikan bentuk upstream mentah,
bukan `{plan, quotas}` yang dashboard harapkan — beda kontrak, bukan beda angka.

**Keputusan.**

1. `usage-report-core` menjadi dependensi `server`; `usage_connection` menambah
   `shaped_usage(state, connection)` yang dipanggil sebelum fetch generik.
   `None` = provider tanpa envelope murni → jalur generik lama tidak berubah.
2. Enam provider terhubung sekarang, masing-masing transport GET tunggal:
   - `groq` — `usage.url` registry, Bearer; kuota dibaca dari header
     `x-ratelimit-*` (`groq_usage_envelope`).
   - `opencode-go` / `opencode-zen` — `usage.url` registry, Bearer; satu
     `opencode_usage_envelope` dengan `OpenCodeFlavor` berbeda.
   - `github` — `token <oauth>` (bukan Bearer), header dari
     `providerRegistry::provider_oauth_json()` (`apiVersion`, `userAgent`) dan
     URL dari `usage.url`; `github_usage_envelope` mengembalikan `Result`
     sehingga `Err` dibungkus prefix sumber `Failed to fetch GitHub usage: `.
   - `kimi` — `x-api-key` untuk API key, `Authorization: Bearer` untuk OAuth;
     `usage_envelope` menerima `ok/status/body` sebagai teks (sumber mem-parse
     sendiri di envelope).
   - `deeprelay` — `usage.url` registry, Bearer; `deeprelay_usage_envelope`.
3. URL diambil dari registry (`/usage/url`) alih-alih hardcode, kecuali kimi
   yang URL-nya tidak ada di blok registry (tetap literal `usage/kimi.js`).
4. Transport diekstrak ke `fetch_usage` → `UsageFetch {ok,status,headers,body,text}`
   supaya tiap envelope menerima bentuk yang sama seperti `response` di sumber.
5. Seam test: `test_hooks::usage_url_override` (proses-static + guard `Drop`,
   pola yang sama dengan `token_url_override` ADR-148) mengganti URL upstream
   untuk test integrasi; tidak ada env var, tidak ada jalur produksi.

**Keamanan.** Envelope hanya memformat; tidak ada URL dari input request. Header
kredensial berasal dari koneksi tersimpan. Pesan error dibatasi di envelope
(groq: 120 char, github: `Err` string) sehingga token yang terpantul upstream
tidak bocor ke klien.

**Bukti.** `crates/server/tests/usage_shaped.rs` (9 test, mock loopback nyata):
per provider memeriksa header kredensial yang benar (Bearer vs `token` vs
`x-api-key`), body upstream yang dibentuk, dan bahwa provider tanpa envelope
(`openai`) tetap di jalur generik tanpa memanggil upstream.
`cargo test --workspace` 1866 hijau / 0 gagal; `cargo clippy --workspace
--all-targets` 0 warning; `cargo fmt --all --check` bersih. Crosscheck lama
tidak berubah: usage-report 900/900, usage 452/452, usage-batch 187/187.

**Batas.** Transport per provider yang punya cache/cooldown/dua-hop di sumber
(claude 5-menit cache + 429 cooldown, codex dua endpoint, cursor, minimax-code,
codebuddy, commandcode tiga hop, zed dua hop, deeprelay `Spend` call kedua,
antigravity/gemini project-id discovery) **belum** dihubungkan — envelope-nya
sudah ada dan teruji, yang belum adalah orkestrasi state/timing-nya. Claude dan
codex reset endpoints sudah ada (ADR-133 lama) dan tidak berubah.

## ADR-152 — Orkestrasi usage lengkap + executor `perplexity-web`

**Status:** diterima. Menutup pekerjaan yang ADR-151 tunda dan membuka jalur
executor web yang benar-benar tidak butuh browser.

### Envelope baru di `usage-report-core`

Enam envelope post-fetch yang sebelumnya hanya punya helper murni:

| Fungsi | Sumber |
|---|---|
| `codex_usage::codex_usage_envelope` | `getCodexUsage` setelah satu GET |
| `cursor_quota::cursor_usage_envelope` + `period_quotas` | `getCursorUsage` setelah 2–3 hop |
| `codebuddy_quota::codebuddy_usage_envelope` | `getCodeBuddyUsage` |
| `codebuddy_quota::deepseek_usage_envelope` | `getDeepseekUsage` |
| `misc_usage::vercel_ai_gateway_usage_envelope` | `getVercelAiGatewayUsage` |
| `misc_usage::qoder_usage_envelope` | `getQoderUsage` |

`crate::Fetched { ok, status, json }` kini satu tipe bersama; `commandcode_quota`
memakainya, bukan struct privatnya sendiri.

### Transport: `crates/server/src/usage/`

Satu modul per keluarga handler, semuanya lewat `fetch`/`fetch_resolved` yang
membaca override tes (`test_hooks::host_usage_url`, pencocokan **prefix** —
origin diganti, path/query asli dipertahankan supaya mock bisa membedakan hop).

- `claude` — cache 5 menit per token + in-flight dedup + cooldown 429 3 menit,
  fallback `/v1/settings` → `/v1/organizations/{id}/usage`; state di
  `AppState::claude_usage_cache`.
- `codex` — dua endpoint (`url` + `resetCredits*` sudah di route).
- `cursor` — `GetCurrentPeriodUsage` → (`/auth/usage` hanya bila kosong) →
  `GetPlanInfo`; header dari `cursor_checksum_core::build_cursor_headers`
  (kini diport dengan env/clock/uuid sebagai argumen, ADR-008 aturan 5).
- `minimax` + `minimax-code` — rantai dua URL; lane mcode menandatangani
  `yy`/`x-signature` (MD5 diimplementasikan lokal: `md-5`/`md5` tidak ada di
  registry offline dan crates.io tidak terjangkau; diuji terhadap vektor RFC 1321),
  lalu `coding_plan/remains`.
- `codebuddy`, `commandcode` (3 hop), `zed`, `deepseek`, `kimi`, `misc`
  (github/groq/opencode/deeprelay/glm/clinepass/synthetic/vercel/qoder),
  `ollama` (3 hop), `kiro` (3 endpoint + identitas Kiro), `antigravity`/`gemini-cli`
  (loadCodeAssist + project id + weekly overlay + cache 3 menit),
  `opendesign` (workspace resolution + preflight‖balance).

### Gating route

`usage_connection::connection_usage` kini mengikuti `route.js`: OAuth, atau
provider di `USAGE_APIKEY_PROVIDERS`, atau lease mcode; selain itu
`{"message":"Usage not available for this connection"}`. OAuth menyegarkan token
lebih dulu, dan sebuah `message` yang cocok `AUTH_EXPIRED_PATTERNS` memicu satu
forced refresh + satu retry.

### Executor `perplexity-web` — diport, bukan stub

`perplexity-web` adalah satu-satunya executor web yang **tidak** membutuhkan
browser atau TLS-impersonation: satu `POST text/event-stream` + cookie sesi.
Crate baru `perplexity-web-core` memport `parseOpenAIMessages`, `buildQuery`,
`buildPplxRequestBody`, `cleanResponse` (termasuk regex `<grok:…>` yang
nama tag penutupnya tidak harus sama), `sessionKey`/cache TTL+LRU, dan state
machine `extractContent`. `routes/chat/perplexity_web.rs` memegang socket, kedua
penulis respons (SSE dan non-stream), dan `sessionCache` di
`AppState::perplexity_sessions`.

### Blocker yang tersisa (spesifik, bukan asumsi)

| Executor | Blocker |
|---|---|
| `muse-web`, `chatgpt-web`, `gemini-web` | Playwright + Chromium sungguhan: skor anti-bot bergantung pada `offsetWidth`/`getBoundingClientRect`/`getComputedStyle` dan iframe `contentWindow`; tidak ada di runtime Rust ini |
| `grok-web` | `wreq-js` (profil TLS `chrome_146`) — Cloudflare Enterprise menolak handshake rustls; tidak ada crate impersonation di registry offline |
| `deepseek-web` | transport-nya murni `fetch` (bisa diport) tetapi butuh `DeepSeekHashV1` (Keccak SHA3-256 dengan round 0 dilewati) + tiga hop sesi; belum diport — pekerjaan berikutnya, bukan blocker arsitektur |

`web-login` (`/api/providers/web-login`) tetap 501 karena bergantung pada
lapisan browser yang sama.

### Verifikasi batch ini

- `cargo test -p server --lib usage::` — 19 lulus.
- `cargo test -p server --test usage_shaped --features test-hooks` — 22 lulus
  (mock loopback per-hop; claude legacy, cursor 2-hop, commandcode 3-hop, kiro
  identitas, codebuddy refill/bonus, minimax, codex review/spark, zed, deepseek,
  glm, synthetic, gate).
- `cargo test -p usage-report-core --lib` — 100 lulus.
- `cargo test -p perplexity-web-core` — 7 lulus.
- `crates/server/src/routes/chat/perplexity_web.rs` — 2 lulus.

### Verifikasi penuh (setelah izin menghapus `target/debug/incremental`)

- `cargo test --workspace --offline` — **1892 lulus / 0 gagal**.
- `cargo clippy --workspace --all-targets -- -D warnings` — **0 error, 0 warning**.
- `cargo fmt --all -- --check` — bersih.
- `cargo test -p server --test route_parity --features test-hooks` — 3 lulus.

Temuan clippy yang diperbaiki: `collapse_spaces` punya dua cabang identik
(seluruh run spasi memang menjadi satu), contoh `emit_usage_report` mengimpor
`Fetched` dari modul privat, `needless_borrow` di `kiro`, `redundant_closure` di
`misc_usage`/`kiro`, `collapsible_if` di `usage_connection`, `useless_conversion`
di `minimax`.

**Penghapusan artefak:** hanya `rust/target/debug/incremental` (9.1 GB), atas
izin eksplisit pengguna. Tidak ada `cargo clean`, tidak ada penghapusan lain.

---

## ADR-153 — `web-login` interaktif: CDP menggantikan Playwright, probe identitas diport

**Konteks.** `POST /api/providers/web-login` masih 501 sejak ADR-094/095, dengan
alasan resmi "memakai Playwright (`chromium.launchPersistentContext`) dan sesi
browser hidup". Alasan itu tidak lagi berlaku: `browser-cdp-core` sudah
menggerakkan Chromium sungguhan (ADR batch muse/chatgpt/gemini/grok), dan
`browser-cdp-core::Browser::launch` sudah menerima `LaunchOptions { headless }`.
Yang benar-benar belum ada hanyalah dua hal: profil persisten, dan kemampuan
membaca cookie.

**Keputusan.**

1. **`Browser::launch_with_profile(options, profile_dir)`** — varian baru yang
   memakai direktori profil tetap alih-alih temp per-PID. Itu satu-satunya beda
   `launchPersistentContext` yang dibutuhkan login: sesi harus selamat agar
   login kedua selesai dalam satu poll dan `cf_clearance` tetap hangat.
2. **`services/web_login.rs`** — port `webLogin.js` apa adanya:
   `POLL_INTERVAL_MS=1500`, `LOGIN_TIMEOUT_MS=300_000`, `sanitizeProfileName`,
   `profileDir`, `clearStaleSingletonLocks` (Singleton{Lock,Socket,Cookie}),
   `sessions`/`busyProfiles`, `startWebLogin`/`cancelWebLogin`,
   `credentialFrom === "localStorageValue"` (objek JSON `{value}` dibuka),
   dan `cookieHeader` tersortir nama. Kesiapannya memakai
   `config-core::web_login_config::is_source_ready`, jadi aturan "opsional tidak
   menggerbangi, kosong gagal, validator provider terakhir" tetap satu sumber.
3. **Cookie dibaca lewat `Network.getAllCookies`** pada socket tab, lalu
   `cookies_from_json`. Filter domain memakai aturan `matchesDomain` sumber
   (`host === want || host.endsWith("." + want)`), dan header hanya berisi cookie
   bernilai tidak kosong.
4. **`services/web_identity.rs`** — enam probe jaringan `webIdentity.js`
   diport penuh (`deepseek-web`, `chatgpt-web`, `grok-web`, `gemini-web`,
   `muse-web`, `uc-web`), tiga verdict (`valid`/`invalid`/`unknown`) dengan
   aturan sumber: transport gagal = `unknown`, hanya 401/403 = `invalid`.
   Dipakai juga oleh `probe_connection` (Test koneksi) untuk provider
   web-cookie, seperti `testUtils.js:587`.
5. **Route** — `POST` memvalidasi lewat tabel config sebelum menyentuh browser
   (400 bila tidak didukung), membalas 202, dan 500 dengan pesan sumber bila
   profil sedang dipakai provider lain. `GET ?provider=` melakukan penyimpanan
   sekali: probe → email → update baris yang cocok email (atau baris tunggal
   saat email kosong) → hapus duplikat email sama. `DELETE` meneruskan
   `{cancelled}`.

**Keamanan.**

- Kredensial hasil panen tidak pernah dikirim ke klien; hanya
  `credentialPreview` (10 karakter pertama + `…`) — persis `route.js`.
- `sanitizeProfileName` memotong ke `[a-zA-Z0-9_-]` (maks 40) **sebelum**
  digabung ke path, jadi `../../etc` tidak bisa keluar dari `browser-profiles/`;
  ada unit test untuk itu.
- Probe hanya menghubungi origin tetap per provider, tidak pernah URL dari
  pemanggil — sehingga tidak menambah permukaan SSRF.
- Override URL untuk tes berada di balik `test-hooks` (non-default), sama
  seperti seam refresh token.

**Verifikasi.**

- `cargo test -p server -p config-core -p browser-cdp-core --features
  server/test-hooks` — hijau (294 lib server + 13 wire baru di antaranya).
- `crates/server/tests/web_login_wire.rs` — 7 tes, upstream di
  `127.0.0.1:0`: penyimpanan deepseek (email sebagai nama, `tokenSource`
  localStorage, tidak ada baris kedua saat poll ulang), verdict `invalid`
  menjadi `status:"error"` tanpa baris, probe tak terjangkau tetap menyimpan
  (nama provider), login kedua email sama memperbarui baris di tempat,
  provider tak didukung 400 tanpa browser, GET tanpa sesi 404, DELETE tanpa
  provider 400.
- `cargo clippy -p server --all-targets --features test-hooks` — bersih (dua
  `type_complexity` lama di `usage_shaped.rs` ikut dibereskan).
- `cargo fmt --check` — bersih.

**Sisa yang disengaja.** `pruneProfileCaches` (pemangkas cache profil) tidak
diport pada batch ini; profil tumbuh sampai pemangkasnya ditulis. `GET` sesi
yang `unknown` menyimpan kredensial dengan nama provider — sesuai sumber, yang
memang tidak menggagalkan login karena probe jaringan gagal.

---

## ADR-154 — `veoaifree-web` dan jalur video `executorDriven` terakhir

**Konteks.** ADR-153 menutup `web-login`, tetapi `videoCore.js` masih punya satu
cabang yang di Rust menjawab 501: provider yang registry-nya bertanda
`videoConfig.executorDriven`. Empat provider bertanda itu — `grok-web`,
`muse-web`, `uc-web`, `veoaifree-web`. Tiga pertama sudah punya executor;
`veoaifree-web` belum diport sama sekali, dan jalur video-nya masih
diskualifikasi keras (`if provider != "uc-web" → 501`).

**Keputusan.**

1. **`web-executors-core/src/veoaifree.rs`** — bagian murni
   `executors/veoaifree-web.js`: `mapAspectRatio`, regex nonce, `mergeSetCookies`,
   badan form `URLSearchParams`, cek balasan `""/"0"/error`, pemecahan balasan
   gambar (`url` vs base64), pencarian URL pertama pada balasan poll, serta
   pemeriksaan artefak (`ftyp`, batas 100 MB, hanya `video/mp4`/octet-stream).
2. **`routes/chat/veoaifree_web.rs`** — transportnya: satu sesi cookie per run,
   `GET /` → nonce, lalu `POST admin-ajax.php` untuk submit/poll, lalu unduhan
   artefak. `generate_image_items` mengembalikan URL apa adanya (sesuai adapter
   `imageProviders/veoaifree-web.js`, yang meneruskan `{url}`), sedangkan jalur
   video selalu menginline base64.
3. **`routes/video_executor.rs`** — port `executeExecutorDrivenVideo`:
   penguraian body (`image`/`image_url`/`images`/`image_urls`, `seconds` menang
   atas `duration`), envelope `video.generation` dengan data URL, dan pembungkusan
   `[provider] …` yang menyaring rahasia lewat `sanitize_secrets`.
   `videos.rs` sekarang meneruskan **semua** provider `executorDriven` ke modul
   itu, bukan hanya `uc-web`; fungsi `uc_video` lokal dihapus.
4. **`media_v1.rs`** — `MediaItem { B64, Url }`, karena satu adapter
   (`veoaifree-web`) mengembalikan URL dan yang lain base64. URL tidak pernah
   diunduh server, jadi tidak ada permukaan SSRF baru.

**Keamanan.**

- Unduhan artefak memakai klien **tanpa follow-redirect** dan memeriksa setiap
  hop: wajib HTTPS + `ssrf_guard_core::assert_public_url`. Ini menutup celah
  yang akan muncul kalau redirect diikuti otomatis, karena tujuan redirect adalah
  masukan dari provider, bukan dari pemanggil.
- Content-Type, batas 100 MB dan kotak `ftyp` diperiksa sebelum byte diterima,
  sehingga halaman HTML error tidak bisa lolos sebagai "video".
- Pesan galat provider disaring `sanitize_secrets` sebelum dikirim ke klien.
- Seam tes (`chat_host_override`, kelonggaran loopback pada cek artefak, dan
  `pause` yang dipersingkat) semuanya di balik `test-hooks`, fitur non-default.

**Verifikasi.**

- `cargo test -p server --features test-hooks` — hijau; 9 tes wire baru di
  `crates/server/tests/veoaifree_web.rs` (nonce → AJAX → poll → artefak, balasan
  gambar base64, artefak bukan-MP4 ditolak, tipe salah ditolak, status 404
  diulang lalu gagal bersih, balasan ber-"error" gagal, nonce hilang berhenti
  sebelum AJAX, prompt kosong 400, dan seluruh rute `/v1/videos/generations`
  mengembalikan `video.generation` berisi data URL).
- `cargo test -p web-executors-core` — 140 lulus (10 baru).
- `cargo clippy -p server -p web-executors-core --all-targets --features
  test-hooks` — 0 warning. `cargo fmt --check` bersih.

**Temuan saat menulis tes.** Tes wire pertama sempat menembak internet
sungguhan: transport veoaifree belum membaca seam `chat_host_url`, sehingga
`https://veoaifree.com` asli dihubungi dan balasannya 404 Apache yang lalu
di-"base64"-kan. Seam ditambahkan dan tes kini hanya menghubungi loopback.

---

## ADR-155 — Batas RAM Chromium: group-kill, flag hemat, dan saklar mati

**Konteks.** Pengguna melaporkan RAM membengkak saat lane browser berjalan, lalu
menetapkan batasan: **jangan jalankan/meluncurkan/tes CDP atau Chromium sama
sekali**, kode CDP tetap disimpan dan tidak boleh dirusak, port mengikuti sumber
apa adanya, dan verifikasi hanya lewat pemeriksaan non-browser.

**Dua sebab pembengkakan, keduanya nyata di kode:**

1. **Teardown hanya membunuh anak langsung.** `Browser::shutdown`/`Drop` memanggil
   `Child::kill` pada proses `chrome` yang di-spawn. Chromium menaruh renderer,
   GPU, zygote, dan utility sebagai proses **terpisah**; mereka tidak ikut mati
   dan tetap memegang seluruh memori yang dipetakan.
2. **Tidak ada batas ukuran.** Satu browser headless stok memarkir 300–600 MB
   sebelum navigasi pertama, dan setiap sesi login membuka browser baru.

**Keputusan.**

1. **Group-kill.** Browser di-spawn dengan `process_group(0)` (unix), lalu
   `reap()` mengirim SIGTERM ke seluruh grup, `kill(child)` sebagai cadangan,
   `wait()` untuk reap, dan SIGKILL ke grup sebagai eskalasi terakhir. Ini
   menutup kebocoran proses, bukan sekadar memindahkannya.
2. **Flag hemat** (`LEAN_FLAGS`): `--disable-gpu`, `--in-process-gpu`,
   `--renderer-process-limit=1`, `--disable-back-forward-cache`,
   `--disable-accelerated-2d-canvas`, `--js-flags=--max-old-space-size=256`,
   `--disk-cache-size=32MiB`, `--disable-dev-shm-usage`,
   `--disable-background-networking`. `--single-process` **sengaja tidak**
   dipakai: satu renderer yang crash akan menjatuhkan seluruh browser.
3. **Saklar `FIVEROUTER_BROWSER=off` (atau `NINEROUTER_BROWSER=off` upstream)** — `browsers_enabled()` /
   `browser_unavailable()` menjadi satu pintu yang dibaca **semua** lane
   (`chatgpt`, `gemini`, `grok`, `muse`, `web-login`) sebelum menyentuh browser.
   Tidak ada satu pun lane yang bisa memulai Chromium tanpa melewatinya.
   Nilai mati: `off`/`0`/`false`/`no`/`disabled` (case-insensitive).
4. **`pruneProfileCaches` disambungkan.** Port-nya sudah ada dan lolos
   crosscheck 21/21 sejak ADR-094/095, tetapi tidak pernah dipanggil. Kini
   `run_login` memangkas cache profil setelah browser ditutup, seperti blok
   `finally` sumber, dan mencatat byte yang dibebaskan.
5. **Tes live CDP menghormati saklar yang sama.** `live_dom.rs` melewati tes
   ketika `FIVEROUTER_BROWSER=off` (atau `NINEROUTER_BROWSER=off` upstream), sehingga `cargo test` di laptop tidak
   meluncurkan browser kecuali diminta.

**Batas kejujuran verifikasi — baca ini sebelum mengklaim parity.**

- Yang **terverifikasi**: kompilasi (`cargo check`), `cargo fmt --check`,
  `cargo clippy --workspace --all-targets` (0 warning), seluruh tes non-browser
  (lihat ADR-156), dan pemetaan nilai saklar (unit test murni).
- Yang **belum terverifikasi runtime**: `process_group`/`kill_group` benar-benar
  mematikan renderer, flag `LEAN_FLAGS` benar-benar menurunkan RSS, dan siklus
  login→prune benar-benar mengecilkan direktori profil. Semua itu hanya bisa
  dibuktikan dengan menjalankan Chromium, yang **dilarang** pada pekerjaan ini.
  Perilakunya diport dari semantik `kill(2)` dan dokumentasi flag Chromium, bukan
  dari pengukuran.

---

## ADR-156 — Crosscheck `veoaifree` dan verifikasi akhir tanpa browser

**Crosscheck baru.** `tests/compat/veoaifree-crosscheck.mjs` +
`web-executors-core/examples/emit_veoaifree.rs` mengadu sepuluh helper murni
terhadap sumber: `mapAspectRatio`, regex nonce, `mergeSetCookies`, badan form
`URLSearchParams`, cek balasan, pemecahan gambar, URL pertama pada poll, kotak
`ftyp`, dan izin content-type. **45/45 cocok.** Harness menyalin berkas sumber
dengan blok `export { … }` yang menambahkan pembungkus tipis untuk helper privat;
transport tidak diuji di sini.

**Dua bug port yang ditemukan crosscheck ini** (bukan ditemukan oleh unit test
yang saya tulis sendiri):

1. `extract_nonce` menerima `"nonce":"abcdEF"` sebagai `"abcd"`. Regex sumber
   `"nonce":"([a-f0-9]+)"` mensyaratkan **tanda kutip penutup**, jadi kasus itu
   sebenarnya **tidak cocok** dan sumber mengembalikan `null`. Port sekarang
   memeriksa kutip penutup, dan juga memindai maju seperti `String.match` tanpa
   flag `/g` (kemunculan yang gagal tidak menghentikan pencarian).
2. Awalnya harness membandingkan nilai balik `mergeSetCookies`, padahal fungsi
   itu **memutasi** konteks dan mengembalikan `undefined`. Yang dibandingkan
   sekarang adalah `context.cookieHeader` setelah panggilan.

**Verifikasi yang dijalankan (semuanya non-browser, `FIVEROUTER_BROWSER=off` (atau `NINEROUTER_BROWSER=off` upstream)):**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **137 suite ok, 0 gagal**; 0 proses `chrom` |
| `cargo clippy --workspace --all-targets` | 0 warning |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/veoaifree-crosscheck.mjs` | 45/45 |
| `node tests/compat/browser-profile-cache-crosscheck.mjs` | 21/21 |
| `node tests/compat/web-tools-crosscheck.mjs` | 72/72 |
| `node tests/compat/grok-web-crosscheck.mjs` | 48/48 |
| `node tests/compat/uc-web-crosscheck.mjs` | 28/28 |

**Verifikasi yang sengaja TIDAK dijalankan**, sesuai batasan pengguna:

- Seluruh tes live CDP (`browser-cdp-core/tests/live_dom.rs`) — dilewati, bukan
  dijalankan. Tidak ada Chromium yang diluncurkan, dibuktikan dengan hitungan
  proses = 0 setelah suite.
- Bukti runtime bahwa group-kill mematikan renderer/GPU/zygote, bahwa
  `LEAN_FLAGS` menurunkan RSS, dan bahwa siklus login→prune mengecilkan direktori
  profil. Ketiganya **belum teruji**, hanya diport dari semantik `kill(2)`,
  dokumentasi flag Chromium, dan perilaku sumber. Jangan mengklaimnya terverifikasi.

**Blocker yang tersisa (bukan pekerjaan yang terlewat):**

- **SPA frontend (Track B)** — proyek terpisah; dashboard masih dari Next.js.
- **MITM proxy manager** — proses helper terpisah; dua route menjawab 501 dengan
  `code: "mitm_manager_unavailable"` yang eksplisit, bukan stub diam-diam.
- **Proxy login Xiaomi** — middleware lalu lintas browser, bukan endpoint backend.
- **Verifikasi tanda tangan SAML** — menolak (`saml_signature_verification_unavailable`)
  daripada memverifikasi palsu.
- **Launcher/tray Node** (`cli/cli.js`) — paket terpisah.

## ADR-157 — Front door menyajikan SPA `web/dist` + boot data (Track B, batch 1)

**Konteks.** Track B (`web/` di worktree `stoic-kare-976d43`) sudah punya build Vite
yang berjalan dengan dev server/preview, tapi kontrak "siapa yang menyajikan
`index.html` produksi" belum ditetapkan. `web/BOOT_DATA_DESIGN.md` §2 sudah
memutuskan bentuknya (build statis + server menyisipkan skrip boot), §5b menandai
kontrak HTTP 404/auth sebagai belum diputuskan. Batch ini mengimplementasikan
bagian yang **sudah** diputuskan, dan tidak memutuskan yang sengaja dibiarkan.

**Keputusan.**

1. `server::spa` dipasang sebagai **fallback router** (`app::router`), bukan route.
   Guard berjalan lebih dulu, jadi SPA hanya melihat request yang sudah diizinkan:
   `/` tetap 302 → `/dashboard`, `/dashboard` tanpa sesi tetap 302 → `/login`.
2. `index.html` **tidak** ditulis ulang. Skrip boot disisipkan tepat sebelum
   `</head>`, sesudah fallback build (`window.__9R_BOOT__||{}`), sehingga urutannya
   `fallback → nilai nyata → entry module` dan tidak ada kedip loading.
3. Nilai boot:
   - `machineId` = `AppState::machine_id()` = `sha256(raw + salt)[..16]`, algoritma
     yang sama dengan `src/shared/utils/machineId.js`. Diverifikasi byte-exact
     terhadap `python3 hashlib` untuk `DATA_DIR` sementara yang sama.
   - `cloudUrl` = `NEXT_PUBLIC_CLOUD_URL`, satu-satunya literal build-time yang
     masih dibaca graf klien; `vite.config.js` sudah mengarahkan
     `process.env.NEXT_PUBLIC_CLOUD_URL` ke `(globalThis.__9R_ENV__||{}).cloudUrl`.
   - Keduanya di-escape `serde_json`, jadi salt berisi `"` atau `</script>` tidak
     bisa keluar dari tag.
4. `SPA_DIR` (default `web/dist`) dibaca **sekali** di `main`, bukan di
   `AppState::new` — ADR-148 melarang konstruktor membaca environment. Tidak ada
   `web/dist` → `spa = None`, semua path halaman 404, API tidak berubah.
5. **Tanpa `tower-http::ServeDir`.** File set-nya kecil dan tetap, dan satu-satunya
   bagian dinamis adalah skrip boot; `ServeDir` akan menambah `mime_guess` (tidak
   ada di cache offline mesin ini) untuk hal yang tabel ekstensi lokal sudah
   tangani, dan tidak punya hook injeksi. `spa.rs` adalah hal yang lebih kecil yang
   melakukan tugasnya.
6. Keamanan: `resolve()` hanya mengikuti `Component::Normal` (menolak `..`, akar,
   dan NUL) dan menolak `%2e` alih-alih men-decode — semua nama di `web/dist` ASCII
   polos, jadi nama ber-encode tidak pernah aset nyata. Cache: `/assets/*`
   immutable (ber-hash konten), sisanya `no-cache`.

**Verifikasi.** `cargo test --workspace --offline` → **137 suite, 2134 lulus, 0
gagal**; `cargo clippy -p server --all-targets -D warnings` bersih; `cargo fmt`
bersih; `route_parity` (3 test) tetap hijau. End-to-end dengan binary nyata,
`SPA_DIR` menunjuk ke `web/dist` worktree, `DATA_DIR` sementara, `PORT` bebas:

| Permintaan | Hasil |
|---|---|
| `GET /` | `302 → /dashboard` (guard) |
| `GET /dashboard` tanpa sesi | `302 → /login` (guard) |
| `GET /landing` | `200`, skrip boot berisi `machineId` + `cloudUrl` |
| `GET /dashboard/usage`, `/dashboard/cli-tools/claude` | `200` shell + boot |
| `GET /assets/index-*.js` (2,0 MB) | `200`, `text/javascript`, `immutable` |
| `GET /_next/static/media/*.woff2` | `200`, `font/woff2` |
| `GET /manifest.webmanifest` | `200`, `application/json` |
| `GET /assets/nope.js` | `404` (tidak jatuh ke shell) |
| `GET /../Cargo.toml` (`--path-as-is`) | `404` |
| `GET /api/health` | `200 {"ok":true}` |

Tidak ada Chromium yang diluncurkan; `FIVEROUTER_BROWSER=off` (atau `NINEROUTER_BROWSER=off` upstream); proses `chrome`
yang ada di mesin ber-PPID `cinnamon` (desktop pengguna), bukan anak binary Rust.

**Belum — dan bukan keputusan batch ini.**

- Kontrak HTTP 404 untuk `toolId` tak dikenal dan redirect auth di level transport
  (`BOOT_DATA_DESIGN.md` §5a/§5b) — masih terbuka persis seperti dulu.
- Embed aset ke binary (`rust-embed`, Fase B4) — sekarang aset dibaca dari disk
  saat request; `SPA_DIR` sudah menjadi seam yang membuat embed tinggal mengganti
  `resolve`/`serve_index`.
- Capture visual terhadap binary Rust (`capture.mjs --compare`) — butuh browser,
  jadi **tidak** dijalankan dan bukan bukti parity UI.

## ADR-158 — Rewrite `next.config.mjs` diport; SPA shell hanya untuk route SPA

**Dua bug nyata yang ditemukan dengan menjalankan binary, bukan dengan membaca.**

### 1. `/codex`, `/responses`, `/systemone`, `/v1/v1/*`, `/api/v1/*`, `/api/v1beta/*`

`next.config.mjs` `rewrites()` menjalankan delapan aturan sebelum app router:
`/v1/v1/:path*` → `/api/v1/:path*`, `/codex/:path*` → `/api/v1/responses`,
`/responses` → `/api/v1/responses`, `/systemone` → `/api/v1/systemone`,
`/v1beta/*` → `/api/v1beta/*`, `/v1/*` → `/api/v1/*` (dan dua bentuk tanpa
path). Port sebelumnya hanya mendaftarkan `/v1/*` dan `/v1beta/*`; akibatnya:

- klien Codex CLI yang mem-POST `/codex/...` menerima **404**;
- `/responses` dan `/systemone` menerima **404**;
- `/api/v1/*` (prefix internal yang juga tampil di dokumentasi upstream)
  menerima **404**.

Semuanya terlihat seperti "route tidak ada", bukan seperti rewrite yang lupa
diport, karena router Rust memang tidak punya jalur kedua.

**Perbaikan.** Handler yang sama di-mount di setiap prefix yang diekspos oracle
(`v1::under`, `gemini_v1beta::under`, `media_v1` untuk `/v1beta/models`),
bukan menambahkan lapisan proxy. Endpoint tag pada usage mengikuti
**destination** rewrite, bukan path masuk — itu yang dilakukan rewrite di Next
(`/codex` tercatat sebagai `/v1/responses`).

`/v1/chat/completions` sengaja **tidak** masuk `v1::under`: `chat::router`
sudah mendaftarkannya, dan dua registrasi metode yang sama pada satu path
membuat axum panik saat build (ditemukan saat menjalankan binary yang baru
di-build, bukan saat kompilasi). Prefix lain mendapatkannya lewat
`chat_under`.

### 2. Fallback SPA menyajikan shell untuk jalur non-SPA

Fallback dulu memakai "tanpa ekstensi" sebagai tanda route klien. Itu salah dua
arah:

- **terlalu ketat**: `/dashboard/providers/proxy.local` dan
  `/dashboard/media-providers/image/gemini-2.5-flash` punya titik di segmen
  terakhir dan **404**, padahal Next menyajikan halaman itu. Ditemukan dengan
  meminta path ber-titik ke binary nyata.
- **terlalu longgar**: `/codex` (sebelum diperbaiki di atas) jatuh ke shell —
  sebuah **200 HTML untuk klien JSON**, lebih buruk daripada 404 karena klien
  menganggap berhasil.

**Perbaikan.** Daftar prefix eksplisit (`SHELL_PREFIXES = /dashboard, /login,
/login, /landing, /callback` plus `/`), bukan tebakan dari nama file. Di luar
daftar itu, path tanpa file adalah 404.

### Verifikasi

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **137 suite, 2136 lulus, 0 gagal** |
| `cargo test -p server --features test-hooks` | **428 lulus, 0 gagal** |
| `route_parity` | 3/3 hijau (termasuk scan 176 `route.js`) |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| 248 berkas `web/dist` lewat server | 200/200 |
| `vite build` | sukses, 953 ms |

Test regresi baru: `spa::tests::dotted_client_routes_get_the_shell`,
`spa::tests::unknown_non_shell_path_is_404`,
`v1_extra_routes::{rewrite_aliases_reach_the_chat_pipeline,
models_are_reachable_on_every_v1_prefix, systemone_is_served_on_both_prefixes}`.

**Masih terbuka, sengaja tidak diputuskan di sini:** kontrak HTTP 404 untuk
`toolId` tak dikenal dan redirect auth di level transport
(`web/BOOT_DATA_DESIGN.md` §5a/§5b) — butuh keputusan pemilik, bukan tebakan.

## ADR-159 — Kompresi gzip untuk aset SPA

`next start` mengompresi secara default (`config-shared.js: compress: true`), jadi
menyajikan `web/dist` apa adanya adalah regresi: bundle utama 2,0 MB dikirim
mentah untuk setiap muatan dashboard.

**Keputusan.** `spa::compress` memakai `flate2` (sudah di cache crate, tanpa
dependency baru di luar lockfile) dan hanya untuk tipe teks (`text/*`,
`application/json`, `application/javascript`, `application/wasm`,
`image/svg+xml`), hanya bila klien menyebut `gzip` di `Accept-Encoding`, hanya
bila body ≥ 1 KB, dan hanya bila hasil kompresi **lebih kecil** — kalau tidak,
byte asli yang dikirim tanpa header `Content-Encoding`. Body yang gagal
dikompresi juga jatuh ke identity, bukan body terpotong. `Vary: Accept-Encoding`
dikirim bersama `Content-Encoding`.

**Diukur pada binary nyata:** `assets/index-CJqLLjxU.js` 2.006.765 →
**477.411** byte (−76%); didekompresi kembali byte-identik ke 2.006.765. CSS
1.4 KB → 980 B gzip; `woff2` tidak disentuh (sudah terkompresi); manifest 550 B
tidak dikompresi (di bawah ambang).

Test: `spa::tests::text_assets_are_gzipped_and_round_trip` (dekompresi dan
bandingkan isi, bukan hanya header), `no_accept_encoding_means_identity`,
`binary_assets_are_not_gzipped`.

**Catatan lingkungan — sudah tuntas.** Percobaan pertama menjalankan suite
`--features test-hooks` gagal di tahap **link** dengan `No space left on device`
(partisi root 126 GB, 0 byte tersisa; `rust/target` 30 GB, `incremental` 5,8 GB).
Setelah `rust/target/debug/incremental` dihapus dengan izin eksplisit pemilik
(direktori lain, cache, dan `/tmp/9router-cdp-*` tidak disentuh; 5,6 GB bebas),
suite diulang: **431 lulus / 0 gagal**, `route_parity` 3/3 hijau, dan verifikasi
binary nyata (gzip round-trip 2.006.765 byte, alias `/codex`, `/responses`,
`/systemone`, `/api/v1/models`, `/v1/v1/models`, `/api/v1beta/models`,
`/v1beta/models`, route ber-titik, 404 non-SPA) semuanya sesuai.

## ADR-160 — Kontrak transport SPA: `toolId` tak dikenal → 404, auth redirect → 307

Dua gap yang ditinggalkan ADR-158 ("kontrak HTTP 404 `toolId`/redirect auth di
level transport masih terbuka", `web/BOOT_DATA_DESIGN.md` §5a/§5b) diputuskan
dari oracle, bukan ditebak. Tidak ada perubahan pada `src/` atau `web/`.

### 1. `toolId` tak dikenal → 404 **dengan shell yang sama**

**Bukti.** `src/app/(dashboard)/dashboard/cli-tools/[toolId]/page.js:8` —
`if (!CLI_TOOLS[toolId]) notFound()` — adalah server component, jadi guard
berjalan sebelum HTML dikirim dan Next menjawab `404`. Audit terukur
(`tests/ui-baseline/invalid-toolid-http-contract-audit.md`, sesi valid, sesi
kosong) menunjukkan `<aside>` tetap **ada** (2) di kedua sisi: route itu berada
di bawah `src/app/(dashboard)/layout.js`, jadi 404-nya adalah swap segmen **di
dalam** layout. Karena itu body respons harus tetap `index.html` — dokumen 404
polos akan menghilangkan sidebar yang dirender klien.

**Keputusan.** `spa::serve` menjawab `404` untuk
`/dashboard/cli-tools/<id>` yang tidak ada, **sambil** menyajikan shell yang sama
(`serve_index_with_status`). Aturan pencocokan mengikuti routing Next, bukan
tebakan string:

- hanya **satu** segmen sisa yang dianggap id: `/dashboard/cli-tools/claude/extra`
  bukan route `[toolId]`, jadi tetap jalur dashboard biasa (`200` + shell);
- segmen di-percent-decode seperti Next men-decode param (`%63laude` → `claude`,
  `claude%2Dcode` → id tak dikenal → `404`).

**Sumber daftar id.** `rust/crates/server/src/cli_tool_ids.rs` **di-generate**
dari `src/shared/constants/cliTools.js` oleh `tests/compat/gen-cli-tool-ids.mjs`
(26 id, urutan source). `--check` gagal bila daftar menyimpang, sehingga daftar
valid tidak pernah ditulis dua kali dengan tangan (keputusan §6.1 audit).

**Parity yang dipertahankan.** `Cache-Control: no-cache` tetap, boot script tetap
disuntik, guard auth tetap berjalan **sebelum** fallback SPA — urutan yang sama
dengan middleware Next. Tanpa sesi, `/dashboard/cli-tools/nope` menjawab `307`,
bukan `404` (`app::tests::auth_redirect_precedes_the_tool_id_404`).

**Batas yang sengaja tidak diperluas.** Path dashboard lain yang tidak cocok
route mana pun (`/dashboard/does-not-exist`) tetap `200` + shell; Next menjawab
`404` di sana. Itu bukan kasus `toolId` dan tidak diputuskan di sini.

### 2. Redirect auth → **307**, bukan 302

**Bukti.** `NextResponse.redirect()` default **307** (diverifikasi langsung:
`node -e "require('next/server').NextResponse.redirect(new URL('/login','http://x/')).status"`
→ `307`), dan audit mengukur `/dashboard` tanpa cookie → `307 → /login`,
`/` → `307 → /dashboard`.

**Keputusan.** `guard::redirect` memakai `StatusCode::TEMPORARY_REDIRECT`. 302
akan membiarkan browser mengubah metode request yang di-redirect menjadi GET;
307 mempertahankannya, sama seperti Next. Berlaku untuk kedua tujuan
(`/login`, `/dashboard`).

### 3. Gate `tunnelDashboardAccess` dipindahkan (gap yang ditemukan saat review)

`src/dashboardGuard.js:252-266` memblokir host tunnel/tailscale lebih dulu, dan
blok itu berjalan **sebelum** shortcut `!requireLogin`. Port Rust sebelumnya
tidak punya gate ini sama sekali — host tunnel lolos ke dashboard meski
`tunnelDashboardAccess: false`.

**Keputusan.** `auth_core::is_tunnel_host` mencocokkan host `Host` (bagian host,
lowercase) dengan `tunnelUrl`/`tailscaleUrl`, dipanggil di cabang `/dashboard`
**sebelum** `require_login`. Termasuk kasus `requireLogin: false`: host tunnel
tetap di-redirect (`auth_core::tests::tunnel_host_redirects_even_without_require_login`).

**Bug kedua, ditemukan saat memeriksa diff.** `guard::load_settings` membaca
baris settings mentah. `mergeWithDefaults` di source membuat
`tunnelDashboardAccess` default **true**, sedangkan `GuardSettings::from_json`
memperlakukan key hilang sebagai `false` — baris settings parsial akan mulai
me-redirect host tunnel yang diizinkan Next. Diperbaiki ke
`db_repos::settings::get_settings`, jalur yang sama dengan
`routes::auth`/`gemini_v1beta`.

### Verifikasi (dijalankan setelah ruang disk dipulihkan)

| Pemeriksaan | Hasil |
|---|---|
| `cargo test -p server --offline --lib` | **321 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks --offline` | **435 lulus / 0 gagal** |
| `cargo test --workspace --offline` | **2144 lulus / 0 gagal** |
| `cargo clippy --workspace --all-targets --offline -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/gen-cli-tool-ids.mjs --check` | `ok 26 cli tool ids match cliTools.js` |
| `cargo test -p auth-core --offline` | 28 lulus / 0 gagal |

Test regresi baru: `spa::tests::unknown_cli_tool_id_is_404_with_the_shell`,
`known_cli_tool_ids_are_200`, `cli_tool_id_matching_matches_next_routing`,
`app::tests::auth_redirect_precedes_the_tool_id_404` (status 307),
`app::tests::dashboard_redirects_to_login` (sekarang menegaskan 307),
`auth_core::tests::tunnel_host_redirects_even_without_require_login`.

**Belum:** verifikasi browser terhadap binary Rust. Sesi ini **tidak** menjalankan
CDP/Playwright/Chromium, jadi UI parity tetap **belum terbukti** — bukan gagal.
Aset juga masih dibaca dari disk (`SPA_DIR`), bukan `rust-embed`; embedding bukan
blocker.

**Catatan lingkungan.** Partisi root sempat menjadi 0 byte sehingga build gagal
(`ENOSPC`) dan dokumentasi tertunda. Dengan izin eksplisit pemilik, hanya
`rust/target/debug/build` (28 GB, terukur) dihapus; `rust/target/debug/incremental`,
cache, worktree, cache browser, dan file pengguna tidak disentuh. Ruang bebas
naik ke 26 GB dan verifikasi di atas dijalankan setelahnya.

## ADR-161 — Route dashboard tak dikenal → 404 (tabel rute di-generate)

ADR-160 mencatat satu sisa yang disengaja: `/dashboard/does-not-exist` di Rust
`200` + shell, sedangkan Next `404`. ADR ini menutupnya, dan sekaligus menutup
cabang 404 subresource yang ikut terbaca saat memeriksa `base-server.js`.

### Bukti

App Router tidak punya `not-found.js` **dan** tidak punya catch-all
(`find src/app -name "not-found.js"` → kosong; 28 `page.js`). Jadi path yang
tidak cocok route mana pun jatuh ke 404 bawaan. Diukur di audit
`tests/ui-baseline/invalid-toolid-http-contract-audit.md`:
`/dashboard/does-not-exist` → `404` di Next, `<aside>` **0** (di luar layout
dashboard, karena tidak ada segmen dashboard yang cocok), `<title>` tiga.

Himpunan rute yang benar diambil dari oracle, bukan dari satu contoh:
`src/app/**/page.js` (28 halaman), dan `.next/app-path-routes-manifest.json`
hasil build Next yang ada di repo mengonfirmasi daftar yang sama.

### Keputusan

1. **Tabel rute di-generate.** `rust/crates/server/src/spa_routes.rs` dihasilkan
   `tests/compat/gen-spa-routes.mjs` dari `src/app/**/page.js`: route group
   `(dashboard)` tidak menyumbang segmen, `[param]` menjadi `*`. `--check` gagal
   bila daftar menyimpang. Sama seperti `cli_tool_ids.rs` (ADR-160): tidak ada
   daftar yang ditulis dua kali.
2. **Pencocokan mengikuti Next.** `spa::matches_route` membandingkan segmen
   (jumlah segmen sama, `*` cocok dengan satu segmen) setelah percent-decode,
   dan menormalkan slash akhir serta segmen kosong — `/dashboard/` tetap 200.
3. **Status.** Cocok rute **dan** bukan `toolId` tak dikenal → `200`; selain itu
   `404`. Body selalu shell yang sama, karena 404 Next untuk path dashboard
   adalah swap segmen **di dalam** layout, jadi klien tetap merender markup 404
   — konsisten dengan kontrak `toolId` (ADR-160), yang tidak diubah.
4. **Cabang 404 subresource.** `base-server.js` menjawab 404 non-HTML
   (`sec-fetch-dest` `image`/`font`/`script`/`style`/…) dengan
   `text/plain "Not Found"` + `Cache-Control: private, no-cache, no-store,
   max-age=0, must-revalidate`, bukan halaman. `spa::is_non_html_subresource`
   memport daftar itu persis; tanpa header (curl, klien non-browser) tetap
   dokumen. Halaman **valid** dengan `sec-fetch-dest: image` tetap halaman.

Auth guard tetap berjalan sebelum fallback, jadi tanpa sesi semua path ini
menjawab `307`, bukan `404` (urutan `src/dashboardGuard.js`, ADR-160).

### Verifikasi

Test unit: `spa::tests::unknown_dashboard_path_is_404_with_the_shell`,
`every_generated_route_is_200` (memakai nilai dinamis yang valid untuk
`cli-tools/[toolId]`), `non_html_subresource_404_is_plain_text`; dua test lama
yang mengasumsikan `/dashboard/<apa pun>` selalu 200 diperbaiki —
`dotted_client_routes_get_the_shell` kini memakai route yang benar-benar ada,
dan `/dashboard/profiles/a.b.c` (tidak ada route `profiles`) ditegaskan 404.

| Pemeriksaan | Hasil |
|---|---|
| `cargo test -p server --offline --lib spa::` | **19 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks --offline` | **438 lulus / 0 gagal** |
| `cargo test --workspace --offline` | **2147 lulus / 0 gagal** |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/gen-spa-routes.mjs --check` | `ok 28 routes match src/app` |
| `node tests/compat/gen-cli-tool-ids.mjs --check` | `ok 26 cli tool ids match cliTools.js` |

**Verifikasi binary nyata** (`target/debug/server`, `SPA_DIR=web/dist`, DB
sementara di `/tmp`, sesi login nyata): 29 route halaman dari manifest Next →
semua `200`; `/dashboard/does-not-exist`, `/dashboard/settings`,
`/dashboard/media-providers`, `/dashboard/usage/x`,
`/dashboard/cli-tools/claude/x`, `/dashboard/profiles/a.b.c` → `404` dengan
shell + boot; `sec-fetch-dest: image|font|script` → `text/plain "Not Found"` +
cache header; `document` dan tanpa header → shell; aset ber-hash `200` + gzip
(`Content-Encoding: gzip`, `Vary: Accept-Encoding`); traversal `404`; aset hilang
`404`; `/api/health` dan `/api/version` tetap `200`; tanpa sesi `/` → `307
/dashboard`, `/dashboard*` → `307 /login`.

**Belum:** capture visual dengan browser. Sesi ini tidak menjalankan
CDP/Playwright/Chromium, jadi UI parity **belum terbukti** — bukan gagal.
Satu perilaku Next yang **tidak** diport: 405 `Allow: GET, HEAD` untuk non-GET
pada halaman statis. Diukur di binary, `POST /dashboard/usage` (dengan sesi)
menjawab `200`. Rute dashboard saat ini semuanya dinamis, jadi cabang 405 Next
tidak tercapai di sana; dicatat sebagai gap terpisah, bukan ditebak.
## ADR-162 — Verifikasi UI fungsional SPA: 28 route dirender, state berdata diuji

**Konteks.** ADR-157…161 menutup transport (penyajian `web/dist`, rewrite prefix,
gzip, `toolId`→404, auth→307, tabel rute →404), tetapi semuanya ditutup dengan
catatan yang sama: "UI parity belum terbukti — tidak ada verifikasi browser".
Sesi ini menjalankan verifikasi fungsional terhadap aset SPA yang ada, dengan
batas yang eksplisit di bawah.

### Apa yang benar-benar dijalankan

| Aspek | Metode | Hasil |
|---|---|---|
| 28 route halaman | dirender di browser bawaan Claude Desktop (Chromium), dev/preview SPA dengan `/api` diproksi | semua route merender; **0** halaman blank, **0** error render |
| State berdata | DB **sementara** (bukan `~/.9router`) + data sintetis | koneksi provider, status `active`/`error`, form edit, provider tak dikenal, combo sintetis, usage, console-log |
| Perubahan kode | — | **tidak ada** perubahan `rust/`, `src/`, atau `web/` |
| Git | — | **tidak ada** operasi Git |
| Next asli | port 20128 | tidak disentuh |

**Tidak** dilakukan: screenshot, diff pixel, capture DOM/API/style/title per
state. Jadi metrik 8.1-7 (`differing: 0` dari `capture.mjs --compare`) **tidak**
berubah dan **tidak** boleh dianggap terpenuhi oleh ADR ini.

### Status akibat ADR ini

- Klaim "SPA merender tanpa error di semua route" kini **terbukti** untuk
  dev/preview SPA — bukan untuk binary Rust, dan bukan pixel-parity.
- Klaim "state berdata tidak blank/error" **terbukti** untuk state sintetis yang
  diuji; bukan untuk data pengguna nyata.
- Sisa yang tetap **belum terbukti**: seluruh §10.5 (pixel diff, DOM ternormalisasi,
  daftar request API, title/favicon, computed style, font face), OAuth sungguhan,
  pemanggilan provider nyata, dan semua variasi state yang tidak termasuk daftar
  di atas.

### Batas kejujuran

Bukti sesi ini adalah "UI merender dan state berdata tidak pecah". Ia **bukan**
bukti parity visual dan **bukan** bukti kesetaraan perilaku. Menyebutnya parity
akan melebih-lebihkan; yang benar: verifikasi fungsional lolos, parity visual
masih terbuka.

## ADR-163 — Non-GET pada halaman prerender: `405 Allow: GET, HEAD`

**Konteks.** ADR-161 menutup 404 untuk path tak dikenal, lalu mencatat satu gap
terbuka: Next menjawab `405 Allow: GET, HEAD` untuk non-GET pada halaman statis,
Rust menjawab `200`. Ada di git status sebagai pekerjaan yang belum diport.

### Oracle diukur, bukan diasumsikan

`next start` (`npx next start`, `DATA_DIR` di `/tmp`, port 20991, build `.next`
yang ada di repo) diuji dengan sesi login nyata:

| Request | Hasil |
|---|---|
| `POST /login`, `/landing`, `/callback`, `/dashboard`, `/dashboard/usage`, `/dashboard/settings/pricing`, `/dashboard/media-providers/web` | `405`, **dua** header `Allow` (`GET`, `HEAD`), body `Method Not Allowed` (18 byte) |
| `POST /dashboard/providers/claude`, `/dashboard/cli-tools/claude`, `/dashboard/console-log`, `/dashboard/media-providers/combo/x` | `200` — rute dinamis dirender per request |
| `POST /dashboard/does-not-exist`, `/dashboard/cli-tools/nope` | `404` (bukan `405`) |
| `PUT`/`DELETE`/`PATCH`/`OPTIONS` pada halaman prerender | `405`, `Allow` sama |
| `HEAD /login` | `200` |
| Tanpa sesi: `POST /login` | `405` sebelum redirect auth |

Himpunan prerender cocok persis dengan `.next/prerender-manifest.json`
(21 route statis dari 27 halaman; 6 sisanya = 4 rute ber-param dinamis +
`console-log` (`force-dynamic`) + root `/` yang di-redirect layout).

### Keputusan

1. **Tabel kedua, bukan daftar tangan.** `spa_routes.rs` kini juga memuat
   `PRERENDERED_ROUTES`, dihasilkan `gen-spa-routes.mjs` dari `src/app` yang
   sama: semua route terkecuali segmen `*`, root `/`, dan halaman yang menulis
   `export const dynamic` / `export const revalidate`. Halaman yang memakai
   `useSearchParams` tetap statis (Next membungkusnya dengan `Suspense`), jadi
   ia tidak dikecualikan — diukur dari manifest, bukan dari tebakan.
2. **`spa::serve` menerima `Method`** dan menjawab `405` hanya bila: path cocok
   route, bukan 404, bukan `GET`/`HEAD`, dan route itu ada di
   `PRERENDERED_ROUTES`. Dua header `Allow` dikirim **terpisah** (`append`),
   meniru Next, bukan satu nilai gabungan.
3. **`Cache-Control` 404 disamakan** dengan Next (`private, no-cache, no-store,
   max-age=0, must-revalidate`) — terukur pada Next dan sebelumnya berbeda di
   Rust.
4. **Divergensi sengaja, bukan lupa:** Next mengirim `s-maxage=31536000` untuk
   halaman 200 statis karena body-nya artefak build. Body Rust membawa
   `machineId` proses yang sedang berjalan; cache bersama akan memberi id mesin
   satu host ke browser host lain. Rust tetap `no-cache`. Dicatat di kode.
5. **Tidak diport (gap terpisah):** trailing slash (`/dashboard/` → `308
   /dashboard`) terjadi di Next **sebelum** middleware auth — termasuk untuk
   request tanpa sesi. Menirunya berarti memindahkan redirect di depan guard;
   itu perubahan urutan yang menyentuh keamanan, jadi tidak dikerjakan diam-diam
   di ADR ini. Non-GET pada `/_next/static/*` di Next = `500` (bug Next), tidak
   ditiru.

### Verifikasi

| Pemeriksaan | Hasil |
|---|---|
| `cargo test -p server --offline --lib spa::` | **21 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks --offline` | **440 lulus / 0 gagal** |
| `cargo test --workspace --offline` | **2149 lulus / 0 gagal** |
| `cargo clippy -p server --all-targets --offline -- -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/gen-spa-routes.mjs --check` | `ok 28 routes match src/app` |

Test baru: `prerendered_page_rejects_non_get` (5 method × 4 route + GET/HEAD
positif), `dynamic_and_unknown_routes_are_not_405` (pasangan negatif), dan
`unknown_cli_tool_id_is_404_with_the_shell` diperluas untuk header cache 404.

**Verifikasi binary nyata** (`target/debug/server`, `SPA_DIR=web/dist` worktree,
`DATA_DIR=/tmp`, sesi login nyata, port 20993): `/login`, `/landing`,
`/callback`, `/dashboard`, `/dashboard/usage`, `/dashboard/settings/pricing`
→ `405` + dua `Allow` + body `Method Not Allowed`; `/dashboard/providers/claude`,
`/dashboard/cli-tools/claude`, `/dashboard/console-log` → `200`;
`/dashboard/cli-tools/nope`, `/dashboard/does-not-exist` → `404` tanpa `Allow`;
`GET /login` → `200`; `HEAD /login` → `200`; tanpa sesi `POST /login` → `405`;
`Cache-Control` 404 = `private, no-cache, no-store, max-age=0, must-revalidate`.

**Belum:** trailing-slash `308` (butuh reorder guard, lihat keputusan 5), dan
capture visual — UI parity tetap belum terbukti (ADR-162).
## ADR-164 — Tiga util dashboard pindah ke Rust: `selectableModels`, `providerIcon`, `providerModelsFetcher`

**Konteks.** MAP §3 mencatat tiga modul `src/shared/utils/*` sebagai *pending*
tanpa padanan Rust: `selectableModels.js` (411 LOC), `providerIcon.js` (51),
`providerModelsFetcher.js` (30). Ketiganya disebut satu baris bersama
`selectableModels`, jadi statusnya tidak pernah dipisah.

### Pemakaian yang benar-benar ditemukan

| Modul | Pemakai | Sifat |
|---|---|---|
| `selectableModels` | `ModelSelectModal.js` (`NO_AUTH_PROVIDER_IDS`, `LIVE_CATALOG_PROVIDERS`, `liveModelCaps`), `GenericCliToolCard.js` (`buildModelGroups`, `collectModelValues`, `LIVE_CATALOG_PROVIDERS`) | client-only |
| `providerIcon` | `Header.js`, `ProviderIcon.js`, `providers/page.js`, `providers/[id]/page.js`, `DefaultToolCard.js`, `ProviderTopology.js` | client-only |
| `providerModelsFetcher` | `providers/[id]/page.js` (`fetchSuggestedModels`) | client-only |

Tidak satu pun dipakai `src/app/api/**`, `src/sse/**`, `src/lib/**`, atau
`open-sse/**` — semuanya UI. Batch ini tetap dikerjakan karena presedennya sudah
ada (`pi-models-core`, `proxy-pool-selection-core`, `bulk-add-core` adalah util
client yang diport untuk kesetaraan perilaku), bukan karena server membutuhkannya.

### Aman dalam satu batch?

Ya: tiga modul tidak saling mengimpor, dan `selectableModels` hanya butuh
`providerIcon`/`providerModelsFetcher` bila ia memakainya — ia tidak. Yang
**tidak** bisa dipisah adalah `selectableModels` dari dependensinya yang sudah
ada: `utils-core::connection_status`, `provider-registry` (`ui`, `ui_tables`),
`provider-models-core`, `provider-custom-models-core` (`apply_qoder_model_names`).
Semuanya sudah diport sebelumnya, jadi tiga crate baru ditambah tanpa crate baru
selain dirinya.

### Keputusan per modul

1. **`selectable-models-core`** — `build_model_groups` (input `BuildInput`,
   output `serde_json::Map` agar urutan provider bertahan lewat JSON),
   `collect_model_values`, `live_model_caps`, plus tiga konstanta
   (`provider_order`, `no_auth_provider_ids`, `LIVE_CATALOG_PROVIDERS`).
2. **`provider-icon-core`** — `IconResolver` membawa set `failed_ids` yang di
   JS hidup di module scope. Satu resolver = satu sesi halaman; proses Rust jauh
   lebih panjang umurnya, jadi set global akan mengingat miss selamanya.
3. **`suggested-models-core`** — `SuggestedModelsCache::plan` / `accept` /
   `accept_failure` sebagai seam untuk `fetch` dan `Date.now()`, supaya kebijakan
   cache (TTL 10 menit, key = URL saja, kegagalan tidak di-cache) teruji tanpa
   jaringan atau jam nyata.

### Yang ditemukan crosscheck, bukan ditebak

Dua kesalahan nyata di draf pertama, keduanya diperbaiki **karena** crosscheck
JS, bukan karena unit test Rust:

1. **`"kind": null` hilang.** JS menulis `kind: getModelKind(m)` — key-nya ada
   dengan nilai `null` untuk model tanpa `kind`/`type` (`JSON.stringify` hanya
   membuang `undefined`). Draf menghilangkan key sepenuhnya → 14 dari 22 kasus
   gagal. Diperbaiki dengan `KindField::{Absent, Value}`, karena tiga bentuk row
   memang berbeda: `kind: getModelKind(m)` (null mungkin), dan `kind` tanpa
   field sama sekali pada row alias/custom.
2. **`{ url: 5, type: "openai" }` ditolak, JS mengirimnya.** `new
   URLSearchParams({url, type})` menjalankan `String()`, jadi `url=5` benar-benar
   diminta; `{ url: "" }` justru ditolak guard. Draf memperlakukan non-string
   sebagai absent. Diperbaiki: `Fetcher` menyimpan `Value` mentah, guard memakai
   truthiness JS, dan query memakai `String()`.

Unit test Rust saya sendiri **tidak** menangkap keduanya — itu sebabnya ketiga
crosscheck menulis ulang kasus yang sama terhadap JS asli.

### Verifikasi

| Pemeriksaan | Hasil |
|---|---|
| `node tests/compat/selectable-models-crosscheck.mjs` | **61/61** |
| `node tests/compat/provider-icon-crosscheck.mjs` | **61/61** |
| `node tests/compat/suggested-models-crosscheck.mjs` | **27/27** |
| `cargo test -p selectable-models-core -p suggested-models-core -p provider-icon-core` | **24 lulus / 0 gagal** |
| `cargo clippy` (3 crate, `--all-targets -D warnings`) | bersih |
| `cargo fmt --all -- --check` | bersih |
| `cargo test --workspace --offline` | **2173 lulus / 0 gagal** (sebelumnya 2149) |
| `npx vitest run` (3 unit yang menyentuh modul ini) | **33 lulus** — JS sumber tidak berubah |

Crosscheck `selectable-models` memutar 22 kasus `buildModelGroups` yang mencakup
seluruh unit vitest yang ada (no-auth, alias, custom, disabled, live catalog,
commandcode, zed, deaktivasi) ditambah cabang yang unit itu tidak sentuh
(compatible node placeholder, `enabledModels`, fallback `image`, kind tak dikenal,
provider di luar `PROVIDER_ORDER`, `kindFilter` null).

### Deviasi yang disengaja

* `disabledModels`/`modelAliases` dibaca sebagai array. JS akan menyebar string
  menjadi per-karakter; tak ada pemanggil yang mengirimnya, dan menerimanya akan
  menyembunyikan respons API yang rusak.
* Entry non-objek dilewati, bukan dibuat melempar. JS akan melempar pada `m.id`
  untuk `null`; semua pemanggil mengirim array berbentuk API.
* `provider-icon-core` tidak mengekspos alias sebagai konstanta yang dapat
  diubah; tabelnya tetap `&[(&str,&str)]` yang sama dengan sumber.

**Belum:** tiga crate ini belum dipakai oleh route Rust mana pun (tidak ada route
yang membutuhkannya — semuanya UI). Statusnya: padanan perilaku tersedia dan
terbukti setara JS, belum terhubung ke binary.
## ADR-166 — Trailing slash `308`: sebelum guard, tapi hanya aturan slash

**Konteks.** ADR-163 mencatat satu perilaku Next yang tidak diport: trailing
slash (`/dashboard/` → `308 /dashboard`). ADR-163 menundanya karena di Next
redirect itu terlihat berjalan **sebelum** middleware auth, dan menirunya tanpa
bukti bisa melemahkan proteksi. ADR ini mengukur oracle-nya dulu, lalu memilih
implementasi minimal yang mempertahankan kontrak **dan** tidak mengubah urutan
auth.

### Oracle, diukur bukan diasumsikan

`next start` (build `.next` di repo, `DATA_DIR` di `/tmp`, port 20991) dan binary
Rust (`SPA_DIR=web/dist`, `DATA_DIR` di `/tmp`, port 20993), matriks yang sama:

| Request | Next | Arti |
|---|---|---|
| `GET /dashboard` tanpa sesi | `307 /login` | guard menang |
| `GET /dashboard/` tanpa sesi | **`308 /dashboard`** | redirect **sebelum** middleware |
| `POST /dashboard/` tanpa sesi | `308` | bukan hanya GET |
| `POST /dashboard` tanpa sesi | `307 /login` | kontrol |
| `GET /dashboard/` dengan sesi | `308 /dashboard` | sesi tidak mengubah apa pun |
| `POST /dashboard/` (PUT/DELETE/PATCH/OPTIONS/HEAD) | `308` | setiap method |
| `GET /dashboard/does-not-exist/` | `308 /dashboard/does-not-exist` | path tak dikenal tetap di-redirect |
| `GET //dashboard`, `/dashboard///usage//` | `308 /dashboard`, `308 /dashboard/usage/` | slash berulang |
| `GET /` | `307 /dashboard` | guard, bukan 308 |

Bukti bahwa middleware **tidak** berjalan pada request 308: cookie `9r_mimo_login`
yang kedaluwarsa **dibersihkan** oleh middleware di `GET /login`
(`Set-Cookie: …Max-Age=0`) tetapi **tidak** di `GET /login/`; respons 308 juga
tidak membawa `Set-Cookie` maupun header `x-middleware-*`.

Sumber yang tepat (bukan tebakan dari perilaku):

* `lib/load-custom-routes.js`: `trailingSlash: false` menambahkan redirect
  internal `{ source: '/:path+/', destination: '/:path+', permanent: true,
  priority: true }`.
* `server/lib/router-utils/resolve-routes.js`: redirect fs/route dievaluasi
  **sebelum** entri `middleware` di urutan `calculateRoutes`; slash berulang
  ditangani lebih dulu lewat `normalizeRepeatedSlashes` (362 baris sebelum
  middleware).
* `server/lib/router-server.js`: `PermanentRedirect` menulis `Location`,
  `Refresh: 0;url=…`, dan body = destination.

### Analisis risiko

1. **Bocor informasi?** Tidak. Tujuan redirect adalah path request itu sendiri
   dikurangi satu `/`, jadi pemanggil hanya menerima kembali apa yang ia kirim.
   `/dashboard/` → `/dashboard` bukan jawaban "sesi valid".
2. **Bypass auth?** Tidak, selama hanya aturan slash yang dijalankan. Redirect
   mengarah ke path yang **lebih kecil**, tidak pernah ke prefix yang lebih
   longgar.
3. **Kredensial pindah tempat?** Tidak. Next menulis ulang query lewat
   `stringifyQuery`, yang hanya mengubah *spelling* encoding; nilai ter-decode
   sama. Implementasi Rust mempertahankan query byte-per-byte — parameter dan
   nilainya identik, hanya tanpa normalisasi encoding (deviasi, lihat bawah).

### Keputusan

1. **Layer terpisah, urutan eksplisit.** `server::url_shape::normalize` dipasang
   sebagai layer **terluar** (`app.rs`, `.layer()` terakhir = terluar), sehingga
   berjalan sebelum `guard_middleware` — urutan Next. Guard sendiri tidak
   dipindah, tidak diubah, dan tetap menjadi satu-satunya yang memutuskan auth.
2. **Hanya dua aturan slash.** (`a`) slash berulang / backslash →
   `normalizeRepeatedSlashes`, (`b`) satu trailing slash → buang satu. Keduanya
   ada di `url-shape-core` dan di-crosscheck terhadap helper Next yang sebenarnya.
3. **`.`/`..`/`%2e` sengaja TIDAK dinormalisasi.** Ini bukan kelalaian. Di Next,
   path dinormalisasi sebelum middleware, sehingga
   `/api/health/../auth/reset-password` mencapai route LOCAL_ONLY (403) dan
   `/api/auth/x/../../health` lolos sebagai publik (200) — diukur. Meniru itu
   berarti guard dan router melihat path yang berbeda, yaitu kelas auth bypass.
   Rust membiarkan path mentah: kedua contoh itu dijawab `404`/`401` (ditolak),
   bukan dialihkan diam-diam.
4. **Redirect 308 lengkap**: `Location`, `Refresh: 0;url=…`, body = destination,
   seperti `router-server.js`.
5. **Deviasi encoding query, disengaja.** Query diteruskan apa adanya. Next
   me-reencode-nya (`?q=a+b` → `?q=a%20b`), yang mengubah spelling tetapi bukan
   nilai. Port re-encoder sempat ditulis lalu **dibuang**: perilakunya hanya bisa
   ditiru dengan membaca `querystring.stringify` + `formatUrl` secara utuh, dan
   aturan "raw vs encoded" tidak dapat dipastikan dari probe (beberapa hasil
   bertentangan dengan pembacaan source). Mempertahankan byte asli selalu aman;
   re-encoder yang salah bisa mengubah nilai.

### Verifikasi

| Pemeriksaan | Hasil |
|---|---|
| `node tests/compat/next-trailing-slash-crosscheck.mjs` | **76/76** — membandingkan langsung dengan `parseRelativeUrl` dan `normalizeRepeatedSlashes` dari paket `next` |
| `cargo test -p url-shape-core` | 3 lulus / 0 gagal |
| `cargo test -p server --offline --lib url_shape::` | 6 lulus / 0 gagal |
| `cargo test -p server --features test-hooks --offline` | 449 lulus / 0 gagal |
| `cargo test --workspace --offline` | **2185 lulus / 0 gagal** (sebelumnya 2173) |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |

Regression test urutan (di `app.rs`, memakai router penuh):
`slash_redirect_precedes_the_auth_redirect` (308 tanpa sesi untuk GET **dan**
POST, lalu 307 pada path tanpa slash),
`slash_redirect_preserves_the_query` (API key di query tidak pindah tempat),
`dot_segments_cannot_retarget_a_local_only_route` (dot segment tidak membuka
LOCAL_ONLY).

**Verifikasi binary nyata** (Next 20991 vs Rust 20993, matriks yang sama):
seluruh baris tabel oracle cocok — `OK` untuk `/dashboard/`, `/login/`,
`/api/keys/`, `/dashboard/nope/`, `//dashboard`, `/dashboard///usage//`, dengan
dan tanpa sesi. Probe keamanan: `POST /api/auth/reset-password` → `403` di kedua
server; `/api/auth/reset-password/` dan `//api/auth/reset-password` → `308` lalu
final `403` setelah diikuti; `/api/auth/../auth/reset-password` → ditolak di
keduanya.

**Belum:** dot-segment normalization milik Next (keputusan 3 — sengaja tidak
diport demi keamanan), dan re-encoding query (keputusan 5).
## ADR-167 — Dua gap runtime: smart combo router dan reset kuota Antigravity

**Konteks.** MAP §3 menandai dua area sebagai *partial* tanpa menyebut apa yang
hilang. ADR ini mengisi keduanya dengan gap yang **benar-benar mengubah
perilaku**, bukan sekadar bentuk kode.

### Gap 1 — combo `strategy: "smart"` tidak pernah memanggil router

`open-sse/services/combo.js` menjalankan `resolveSmartChoice` pada strategi
`smart`: satu evaluasi System One, lalu `orderModelsByChoice`. Rust hanya
**menempel** model sticky di depan (`chat/combo.rs`), tanpa evaluasi apa pun —
jadi combo `smart` berperilaku seperti `sticky` dan tidak pernah memilih model
berdasarkan isi request. Bagi pengguna: pemilihan model per-permintaan hilang
sepenuhnya pada strategi yang justru menjanjikannya.

Seluruh bagian murni sudah ada di `combo-core::sticky`
(`extract_prompt_state`, `build_choice_criteria`, `parse_system_one_route_answer`,
`order_models_by_choice`) dan di-crosscheck sebelumnya. Yang hilang hanya
orkestrasi.

**Keputusan.**

1. `systemone::evaluate` diekstrak dari route `/systemone`: kredensial → refresh
   → POST → payload, tanpa envelope CORS/HTTP. Satu implementasi dipakai dua
   jalur.
2. `routes::chat::smart_order` memport cabang `combo.js` apa adanya: policy
   `strict` (tanpa evaluasi), `per-turn`/`sessionSticky=false` (tanpa simpan),
   `custom`/`smart-switch-70`/`smart-switch-90` (ambang masing-masing), dan
   `confidenceThreshold`. Setiap jalur gagal **fail-open** ke urutan semula:
   prompt kosong, model router tak dikenal, tanpa kredensial, timeout 8 detik,
   atau jawaban tak valid.
3. `comboCfg.routerModel` kini dihormati; default tetap
   `DEFAULT_SYSTEMONE_ROUTER_MODEL` (`oc/jev-1.13-free`). Sebelumnya konstanta
   itu di-hardcode dan setelan pengguna diabaikan.

### Gap 2 — 409/429 Antigravity tidak memakai reset kuota asli

`src/sse/handlers/chat.js` memanggil `handleAntigravityQuotaError` pada 409/429
untuk mengambil `resetAt` kuota model yang sebenarnya, lalu mengunci akun sampai
waktu itu. Rust selalu mengirim `resets_at_ms = None`, sehingga akun dikunci
dengan backoff generik: bisa terlalu cepat (retry-storm ke akun yang masih
habis) atau terlalu lama.

`getAntigravityModelQuota` dan `getAntigravityModelFamily` belum punya padanan
sama sekali. Keduanya **fungsi murni** (tanpa jam bersama, tanpa jaringan) dan
kontraknya terbaca lengkap, jadi diport di `usage-report-core` dan di-crosscheck
terhadap modul sumber asli.

**Keputusan.**

1. `get_antigravity_model_quota` + `antigravity_model_family` diport persis:
   awalan `provider/` dibuang, catatan `(…)` di ujung dibuang, alias tier
   (`-high`/`-medium`), bucket keluarga (`claude_gpt_*`, `gemini_argon_*`,
   `gemini_*` dengan fallback Argon→Gemini), **bucket mana pun yang 0 % menang**
   dan melaporkan reset **terakhir**, selain itu bucket paling ketat menang.
2. `routes::chat` memakai keduanya pada 409/429: refresh kuota, ambil `resetAt`
   model, kirim sebagai `resets_at_ms`. Hanya dua status itu yang memicu
   panggilan tambahan; kegagalan apa pun kembali ke backoff generik.

### Yang sengaja **tidak** dikerjakan

**Pre-filter kuota di `getProviderCredentials` dan strike breaker**
(`antigravityQuota.js`: cache in-memory per koneksi, TTL 30 detik, coalescing
in-flight, strike 3×/60 detik → blok 15 menit, plus pembersihan pada sukses).
Itu state machine dengan semantik waktu dan state global; menyalinnya setengah
jalan akan lebih berbahaya daripada tidak ada (blok palsu = akun sehat tidak
terpakai). Fungsi murninya sudah diport dan terbukti; penyambungan state-nya
dicatat sebagai gap terpisah yang butuh pass tersendiri.

### Verifikasi

| Pemeriksaan | Hasil |
|---|---|
| `node tests/compat/smart-router-crosscheck.mjs` | **10/10** — `handleComboChat` asli, `handleSingleModel` dan resolver di-stub |
| `node tests/compat/usage-report-crosscheck.mjs` | **928/928** (20 kasus `agQuota` + 12 `agFamily` baru, terhadap `antigravityQuota.js` asli) |
| `cargo test -p server --offline --lib` | 343 lulus / 0 gagal |
| `cargo test -p usage-report-core --offline --lib` | 104 lulus / 0 gagal |
| `cargo test --workspace --offline` | **2197 lulus / 0 gagal** (dari 2185) |
| `cargo clippy` (server, usage-report-core, combo-core, `-D warnings`) | bersih |
| `cargo fmt --all -- --check` | bersih |

Regression Rust: `smart_router_*` (7 test — turn-1 ordering, ambang, sticky
keep/switch, strict, choice tak dikenal, `smart-switch-70`, override
`routerModel`) dan 4 test kuota Antigravity (family, bucket habis + reset
terakhir, bucket paling ketat, "tanpa opini"). Crosscheck JS di atas menulis
skenario yang sama sekali lagi terhadap `combo.js` dan `antigravityQuota.js`,
sehingga penyimpangan implementasi mana pun muncul sebagai mismatch.

**Batas.** Crosscheck `smart-router` mengganti resolver dengan jawaban tetap;
urutan **pemanggilan** System One ke upstream tidak diuji di sini (butuh server
palsu). `antigravity_reset_at` sendiri tidak punya test unit — ia hanya
merangkai dua fungsi yang sudah di-crosscheck; kegagalannya fail-open ke
backoff generik.

---

## ADR-168 — Pre-filter kuota Antigravity + strike breaker: state machine penuh

**Konteks.** ADR-167 menutup bagian murni (`getAntigravityModelQuota`,
`getAntigravityModelFamily`) dan jalur `409/429` yang mengambil `resetAt`, tapi
secara eksplisit meninggalkan state machine-nya sebagai gap: cache in-memory per
koneksi, TTL 30 detik, coalescing in-flight, strike 3×/60 detik → blok 15 menit,
dan pembersihan saat sukses. Tanpa itu, `handleAntigravityQuotaError` versi Rust
lama memanggil endpoint kuota pada **setiap** 409/429 dan tidak punya memori
antar-request: satu akun yang kuotanya habis akan terus dicoba oleh request
berikutnya.

**Keputusan.** Modul baru `crates/server/src/chat/antigravity_quota.rs` memortret
`src/sse/services/antigravityQuota.js` sebagai satu `QuotaCache` yang hidup di
`AppState` (padanan module global JS):

1. **Gate 30 detik** (`MIN_REFRESH_INTERVAL_MS`) di-arm **sebelum** panggilan
   upstream, jadi kegagalan ikut ter-throttle — burst 429 tidak bisa berubah
   menjadi burst quota-API. `lastRefreshAt` disimpan di map per koneksi.
2. **Coalescing** lewat satu `tokio::sync::Mutex` per koneksi (`gates`), padanan
   `inflightRefresh` yang berbagi satu promise. Pemanggil kedua menunggu gate,
   lalu membaca cache yang ditulis pemanggil pertama: paling banyak satu
   panggilan upstream per koneksi per jendela.
3. **Strike breaker**: 409/429 dengan bacaan optimis (`> 0 %`) **atau** tak
   tersedia dihitung strike. Jendela tetap berjangkar di strike **pertama**
   (bukan geser), ambang `3` di dalam `60_000` ms → blok `15 * 60_000` ms. Blok
   ditulis sebagai entri `remainingPercentage: 0` sintetis ke cache bersama,
   persis kanal yang dibaca pre-filter, plus `strikeBlocks` agar bisa dicabut
   saat sukses.
4. **Re-assertion**: setiap refresh sukses menerapkan ulang semua blok aktif
   (`apply_active_strike_blocks`), jadi bacaan upstream yang optimis tidak bisa
   menghidupkan kembali pasangan yang sedang di-circuit-break.
5. **Pembersihan**: `clear_strikes` (dipanggil dari jalur sukses, padanan
   `onRequestSuccess`) hanya menghapus entri **sintetis** — `resetAt` harus sama
   dengan deadline blok. Bacaan 0 % asli dari upstream tetap.
6. **Fail-open**: balasan `{ message, quotas: {} }` (401/403 endpoint kuota)
   **tidak** menimpa cache yang sudah dikenal; transport gagal → `None`. Cache
   kosong = "tanpa opini" = akun tetap dipilih.
7. **Fail-closed hanya pada bukti**: pre-filter melewati akun hanya bila entri
   cache `remainingPercentage <= 0` **dan** `resetAt` ter-parse **dan** masih di
   masa depan. `resetAt` hilang, tidak valid, atau sudah lewat → akun tetap bisa
   dipilih, jadi akun sehat tidak bisa terblokir oleh cache stale.

**Integrasi.**
* `chat::accounts::get_provider_credentials` membaca `cached_quota` hanya saat
  provider `antigravity` **dan** ada model (sama dengan JS). Saat semua akun
  terblokir, `resetAt` cache ikut masuk kandidat `retryAfter`.
* `routes::chat` pada 409/429 memanggil `QuotaCache::handle_error`; bila
  mengembalikan deadline (blok strike **atau** `resetAt` upstream), akun
  dieksklusi dari loop request ini dan **tidak** ada `modelLock_*` yang
  dipersist. `antigravity_reset_at` lama dihapus (digantikan jalur state machine).
* Jalur sukses memanggil `clear_strikes` setelah `clear_account_error`.

**Koreksi semantik yang ditemukan crosscheck.** `quota.remainingPercentage <= 0`
di JS adalah perbandingan relasional: `"0" <= 0` bernilai true, `"abc" <= 0`
bernilai false (NaN). `Value::as_f64()` di Rust menolak keduanya, sehingga entri
numerik-string dianggap "tidak habis". Kedua predikat (`blocks_now` dan jalur
optimis di `record_error`) sekarang memakai `js_number_core::js_to_number`,
sehingga `"0"` memblokir dan `"abc"` tidak — persis seperti oracle.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2213 lulus / 0 gagal** (dari 2197; +16) |
| `cargo test -p server --offline --features test-hooks` | 359 lib + 9 `antigravity_quota_prefilter` + seluruh integrasi lain hijau |
| `cargo clippy --workspace --all-targets -- -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/antigravity-quota-crosscheck.mjs` | **20/20** terhadap `antigravityQuota.js` asli |
| `node tests/compat/usage-report-crosscheck.mjs` | **928/928** (tidak berubah) |
| `npx vitest run unit/antigravity-quota-routing.test.js` (oracle JS) | **18/18** |

Regression Rust baru: 15 unit test di `chat::antigravity_quota` (throttle,
coalescing, strike trip, jendela berjangkar, strike saat kuota tak tersedia,
re-assertion lewat refresh optimis, pembersihan sintetis vs bacaan asli,
`resetAt` tak valid, bucket keluarga, Argon vs Gemini biasa) dan 9 test integrasi
`antigravity_quota_prefilter` lewat DB sungguhan (akun sehat tidak terskip,
`resetAt` stale/tak valid, lookup gagal, semua terblokir → `AllRateLimited`).

**Batas.**
* Crosscheck membandingkan **predikat** pre-filter dan resolusi bucket, bukan
  penjadwalan waktu state machine: node tidak dapat menggerakkan cache async
  Rust. Sisi waktu dipin oleh unit test Rust + 18 test vitest oracle.
* `refresh_with` menerima future `fetch` dari pemanggil, jadi transport nyata
  (`get_antigravity_usage`) tidak diuji end-to-end di sini; ia sudah dipin
  `usage-report-crosscheck` untuk bentuknya.
* **Proxy per-koneksi masih gap lama, bukan dari perubahan ini**: lane
  `usage::*` di Rust memakai `state.http` bersama dan belum menerapkan
  `connectionProxyUrl`/pool, padahal JS memanggil `proxyAwareFetch(...,
  proxyOptions)` termasuk `strictProxy`. Itu berlaku bagi semua handler usage,
  bukan hanya Antigravity, dan tidak diubah di sini.

---

## ADR-169 — Proxy per-koneksi di lane `usage::*` (`proxyAwareFetch` parity)

**Konteks.** ADR-168 mencatat gap: setiap handler `open-sse/services/usage/*.js`
memanggil `proxyAwareFetch(url, init, proxyOptions)`, sementara semua handler
Rust memakai `state.http` bersama. Akibatnya koneksi yang terikat ke proxy pool
tetap keluar lewat alamat host — kebocoran IP yang justru ingin dicegah pool.
Route JS membangun objeknya sekali dan meneruskannya ke refresh + setiap hop:

```js
const proxyConfig = await resolveConnectionProxyConfig(connection.providerSpecificData);
const proxyOptions = { connectionProxyEnabled: …, connectionProxyUrl: …,
                       connectionNoProxy: …, vercelRelayUrl: …, strictProxy: false };
```

`strictProxy: false` di-hardcode di route ("so quota/refresh fall back to direct
on failure"), dan pool yang dipakai tetap membawa `strictProxy` miliknya untuk
lane eksekutor.

**Keputusan.** Modul baru `crates/server/src/usage/proxy.rs`:

1. `ProxyOptions` — bentuk `proxyOptions` sumber (`enabled`, `url`, `no_proxy`,
   `relay_url`, `strict`), dari `ProxyOptions::from_config(config, honour_strict)`
   di atas `resolve_connection_proxy_config` yang sudah diport (ADR-146).
   `ProxyOptions::for_usage_route` = jalur route: resolve dari `providerSpecificData`
   lalu **paksa `strict = false`**, persis baris sumber.
2. `resolve_for(url)` — `resolveConnectionProxyUrl`: `enabled` → URL ada → `noProxy`
   tidak cocok. `should_bypass_by_no_proxy` memortret matcher sumber (`*`, sufiks
   berawalan titik, host telanjang + subdomain), hanya membaca hostname.
3. `normalize_proxy_url` — memortret `normalizeProxyUrl`, **termasuk** aturan WHATWG
   yang longgar: `localhost:8080` dianggap skema oleh `new URL`, jadi tidak diberi
   prefiks dan `reqwest` menolaknya — sama seperti sumber, sengaja tidak "diperbaiki".
4. `relay_target(url)` — cabang `vercelRelayUrl`: kirim ke origin relay dengan
   `x-relay-target` + `x-relay-path`.
5. `client(url)` — tiga perilaku gagal sumber: `strictProxy` → gagal keras;
   non-strict → fallback direct dengan peringatan; strict tapi tidak ada proxy
   yang ter-resolve dan proxy *dimaksudkan* → tolak (tidak bocor lewat direct).
6. `ConnectionHttp::for_url` menggabungkan relay/client, dipakai
   `usage::fetch`/`fetch_at`/`fetch_resolved`. Semua 15 modul handler + helper
   bersarang (`account_call`, `membership`, `identity`, `plan_windows`, `get_json`,
   `resolve_workspace_id`, `fetch_raw`/`fetch_legacy` Claude, hop Antigravity)
   sekarang meneruskan `&ProxyOptions`; compiler memaksa kelengkapannya.
7. Route `GET /api/usage/{id}` membangun satu `ProxyOptions` sebelum refresh dan
   memakainya untuk kedua panggilan `dispatch`, plus kedua hop Xiaomi MiMo
   (klien cookie/usage) — sama seperti sumber yang berbagi satu objek.

**Bug nyata yang ditemukan implementasi ini.** `resolve_connection_proxy_config`
membaca field lewat `Value::to_string()`, yang untuk `Value::String` memakai tanda
kutip. Jadi `connectionProxyUrl` menjadi `"\"http://…\""` dan — lebih penting —
`connectionProxyPoolId` tak pernah sama dengan id pool, sehingga **setiap koneksi
yang diikat ke pool diam-diam keluar direct**. Diperbaiki menjadi
`normalizeString` yang benar (`String(v).trim()`, `None`/null → `""`). Ini juga
memengaruhi lane chat/eksekutor yang memakai fungsi yang sama.

**Yang sengaja tidak diport.** `proxyFetch.js` juga memakai `HTTPS_PROXY` /
`HTTP_PROXY` / `ALL_PROXY` / `NO_PROXY` dari environment saat tidak ada proxy
koneksi. Itu global-proses, bukan per-koneksi, dan klien `reqwest` default sudah
membacanya (`auto_sys_proxy`). Menyalinnya ulang hanya menambah risiko beda
perilaku dengan klien yang dipakai sisa server. TLS-fallback/`got-scraping`/
MITM-DNS-bypass juga tetap di luar lingkup karena itu transport khusus Node.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2226 lulus / 0 gagal** (+13) |
| `cargo test -p server --features test-hooks` | **501 lulus / 0 gagal** |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/usage-proxy-crosscheck.mjs` | **127/127** vs `proxyFetch.js` asli |
| `node tests/compat/antigravity-quota-crosscheck.mjs` | 20/20 (tidak berubah) |
| `node tests/compat/usage-report-crosscheck.mjs` | 928/928 (tidak berubah) |
| `vitest unit/antigravity-quota-routing` + `gemini-4-hydrogen` | 29/29 |

Regression Rust baru: 13 unit test `usage::proxy` (no_proxy tiga bentuk, hostname-only,
normalisasi proxY termasuk bentuk WHATWG, disabled/enabled, strict hard-fail vs
fallback, relay header) dan 6 test integrasi `tests/usage_proxy.rs` yang membuktikan
**wire**-nya: pool aktif membawa request (mock forward-proxy meneruskan GET yang
sama), pool non-aktif dan tanpa pool tetap direct, legacy `connectionProxyUrl`
berfungsi, dan penjaga regresi untuk bug quoting di atas.

**Batas.**
* Relay (`vercelRelayUrl`) sekarang **punya test wire** (ADR-169 lanjutan):
  `tests/usage_proxy.rs::a_relay_pool_rewrites_the_hop_and_carries_the_two_headers`
  dan `::the_relay_path_carries_the_query_and_no_origin_port_is_invented`. Keduanya
  memakai pool `type: "vercel"` sungguhan dan target `.invalid`, sehingga hanya
  relay yang bisa menjawab — bukti bahwa jalur direct tidak diambil. Header-nya
  dipin ke keluaran `new URL` (`relay_headers_for`, 88 kasus di
  `tests/compat/usage-proxy-crosscheck.mjs`), termasuk aturan WHATWG yang tadinya
  menyimpang: host di-lowercase, port default (`443`/`80`) dibuang, userinfo
  hilang, dan `pathname` kosong menjadi `/`.
* `HTTPS_PROXY` env dan TLS-fallback tidak diuji karena memang tidak diimplementasi.
* Test vitest yang merah di checkout ini (42) sudah merah tanpa perubahan `src/`
  (beberapa tercatat `known-fails.txt`, sisanya gagal juga pada baseline manapun);
  tidak ada file yang disentuh pekerjaan ini yang termasuk di dalamnya.

---

## ADR-170 — Proxy per-koneksi di lane chat/executor (`chatCore` `proxyOptions`)

**Konteks.** ADR-169 menyelesaikan lane `usage::*`; lane chat masih memakai
`state.http` bersama di `routes/chat.rs` untuk `executor_runtime::execute`.
Sumber membangun `proxyOptions` **sekali per koneksi** di
`chatCore.handleChatCore` dan meneruskannya ke setiap executor:

```js
const proxyOptions = {
  connectionProxyEnabled: psd.connectionProxyEnabled === true,
  connectionProxyUrl: psd.connectionProxyUrl || "",
  connectionNoProxy: psd.connectionNoProxy || "",
  vercelRelayUrl: psd.vercelRelayUrl || "",
  proxyPoolId: psd.connectionProxyPoolId || null,
  strictProxy: psd.strictProxy === true,     // pool's own value, NOT forced off
};
```

Dua perbedaan penting dari lane usage: `strictProxy` **dihormati** (pool ketat
tidak boleh fallback ke direct), dan `proxyPoolId` ikut (dipakai
`proxyIntended`). Lane usage memaksa `strictProxy:false`; chat tidak.

**Keputusan.**

1. `crates/executor-runtime` mendapat seam `Transport`:
   ```rust
   fn for_url(&self, url: &str) -> Result<AttemptTransport, String>
   // AttemptTransport { client, url, extra_headers }
   ```
   `execute_shaped` sekarang delegasi ke `execute_shaped_via(&DirectTransport(..))`,
   jadi pemanggil lama (media/video/deepseek) tidak berubah sama sekali, dan
   `execute_via`/`execute_shaped_via` menerima transport apa pun. `extra_headers`
   digabung **setelah** header executor: keduanya mendeskripsikan hop, bukan
   upstream.
2. `usage::proxy::ProxyOptions::for_executor` — bentuk `proxyOptions` chat
   (`honour_strict: true`, relay ikut).
3. `ConnectionHttp::for_executor(state, proxy)` — relay pool → klien bersama +
   `RelayTarget`; pool biasa → klien ber-proxy; `strictProxy` yang menolak →
   `refusal` yang di-`Err`-kan pada setiap attempt (`ExecuteError::Transport`),
   tidak pernah direct.
4. `impl executor_runtime::Transport for ConnectionHttp` menghitung
   `x-relay-target`/`x-relay-path` **per attempt** dari URL yang benar-benar
   dipakai (fallback URL mendapat pasangannya sendiri), memakai `url_parts`
   yang sudah WHATWG-normal (ADR-169 lanjutan).
5. `routes/chat.rs` membangun satu `proxy` + `transport` sebelum jalur eksekusi
   dan memakainya untuk jalur generik, `execute_shaped`, dan retry MiMo.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2227 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks` | **508 lulus / 0 gagal** (`chat_proxy` 4/4, `usage_proxy` 8/8) |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| crosschecks JS (`usage-proxy` 215, `antigravity-quota` 20, `usage-report` 928) | semua cocok |

`tests/chat_proxy.rs` membuktikan wire, bukan sekadar predicate: pool aktif
membawa POST chat (mock forward-proxy meneruskannya ke vendor sungguhan), relay
`type:"vercel"` dengan target `.invalid` (hanya relay bisa menjawab) mengirim
`x-relay-target: http://vendor.invalid` dan `x-relay-path: /chat/completions`,
pool non-aktif tetap direct, dan `strictProxy` dengan pool mati gagal tanpa
menyentuh vendor.

**Batas.**
* Eksekutor khusus (Kiro, Cursor, Codex, web-scraper) punya transport sendiri di
  crate masing-masing dan belum menerima seam ini; mereka tetap direct. Sumber
  juga menyerahkan `proxyOptions` ke sana, jadi ini gap nyata yang tersisa.
* Token refresh (`services::token_refresh`) masih memakai `state.http`; sumber
  meneruskan `proxyOptions` ke `refreshCredentials`. Belum disambungkan.
* `HTTPS_PROXY` env, `forceFreshSocket`, dan TLS-fallback tetap tidak diport
  (alasan sama dengan ADR-169).

---

## ADR-171 — Token refresh lewat proxy koneksi di route usage

**Konteks.** ADR-170 mencatat: `services::token_refresh` masih `state.http`.
Sumber membedakan dua jalur — dan hanya satu yang memakai proxy:

| jalur | panggilan sumber | proxy? |
|---|---|---|
| chat | `checkAndRefreshToken(provider, credentials)` (`tokenRefresh.js:229`) | **tidak** |
| usage route | `executor.refreshCredentials(credentials, console, proxyOptions)` (`usage/[connectionId]/route.js:55`) | **ya** |

Jadi lane chat yang tidak ber-proxy sudah parity; yang kurang adalah route usage.

**Keputusan.** Varian ber-proxy ditambahkan di samping yang lama, sehingga lane
chat tidak berubah sama sekali:

* `refresh_token_by_provider_via(state, provider, credentials, Option<&ProxyOptions>)`;
  `refresh_token_by_provider` delegasi dengan `None`.
* `refresh_with_endpoint(..., proxy)` → `post_token_request_via(...)`.
  `post_token_request` delegasi dengan `None`.
* `ensure_fresh_credentials_via(..., proxy)` → `run_locked` → `refresh_locked` →
  `refresh_token_by_provider_via`.
* `routes/usage_connection.rs` memakai varian `_via` dengan `proxy` yang sudah
  dibangun route (`for_usage_route`, `strictProxy` dipaksa false) untuk refresh
  proaktif **dan** retry sekali setelah pesan auth-expired.

**Fallback yang ditemukan test.** `proxyFetch.js` menangkap kegagalan proxy lalu
mengulang **direct** kecuali `strictProxy` — `resolve_connection_proxy_url`
mengembalikan URL yang *terlihat valid*, jadi janji `strictProxy` itu yang
menentukan, bukan apakah klien bisa dibangun. Implementasi Rust sebelumnya
hanya memutuskan sekali di `proxy.client()` (yang tidak pernah tahu proxy mati),
sehingga pool mati menggagalkan refresh. Sekarang `post_token_request_via`
mengulang direct ketika pengiriman lewat proxy gagal dan `strict` false; dengan
`strict` true kegagalan diteruskan sebagai `Err` (tidak bocor).

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2227 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks` | **511 lulus / 0 gagal** (`refresh_proxy` 3/3) |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |

`tests/refresh_proxy.rs` membuktikan wire: token POST langsung tanpa pool (proxy
tidak melihatnya meski ada URL legacy), token POST lewat pool aktif (mock
forward-proxy meneruskannya, endpoint tetap menjawab), dan pool mati tetap
me-refresh (fallback direct, karena route memaksa `strictProxy:false`).

Catatan uji: `REFRESH_DEDUP` bersifat proses-luas dengan TTL 10 detik, jadi
setiap test memakai refresh token unik — kalau tidak, dua test berbagi satu hasil
dan POST kedua hilang. Itu perilaku yang benar (sumber juga begitu), bukan bug.

**Batas.** `vercelRelayUrl` tidak diterapkan pada token POST: sumber menyalurkannya
lewat `proxyAwareFetch`, tetapi token endpoint adalah origin tetap dan relay yang
sama juga akan menerima `x-relay-target`; belum ada bukti perilaku yang perlu
ditiru, jadi tidak ditebak. Eksekutor khusus (Kiro/Cursor/Codex/web) tetap
tersisa dari ADR-170.

---

## ADR-172 — Eksekutor transport-sendiri: Kiro + MiMo lewat proxy; sisanya belum ada

**Konteks.** ADR-170 menyambungkan `executor-runtime` (jalur generik). Eksekutor
yang punya transport sendiri menerima `proxyOptions` dari sumber juga — dibuktikan
per executor:

| executor JS | `proxyAwareFetch(..., proxyOptions)` |
|---|---|
| `kiro.js`, `bedrock.js`, `vertex.js`, `mimo-free.js`, `xiaomi-mimo.js`, `zed.js` | ya |
| `cursor.js` (AgentService h2) | tidak di `proxyAwareFetch`; pool ketat hanya di path h2 |
| web-scraper (`chatgpt-web`, `perplexity-web`, …) | tidak — transport cookie-scrape sendiri |

**Keputusan (item ini).**

* `ProxyOptions` sekarang dibangun **sebelum** tangga eksekutor di
  `attempt_with_credentials`, sehingga jalur khusus dan generik menerima objek
  yang sama persis (dulu hanya jalur generik).
* `attempt_kiro` menerima `&ProxyOptions` dan meresolve **setiap** URL fallback
  lewat `ConnectionHttp::for_url` — jadi pool, `noProxy`, relay, dan penolakan
  `strictProxy` berlaku sama seperti jalur generik. Relay menulis ulang URL
  (`transport.relay.url`), sama seperti `fetch_resolved`.
* `attempt_cursor` menerima objek yang sama tetapi belum memakainya: di sumber
  pun `cursor.js` tidak memanggil `proxyAwareFetch` (AgentService h2 memakai
  aturan pool ketat sendiri), jadi meneruskannya tanpa bukti kontrak berarti
  menebak. Parameter diberi nama dan `let _ = proxy` menandai penundaan itu.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2227 lulus / 0 gagal** |
| `cargo test -p server --features test-hooks` | **511 lulus / 0 gagal** |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |

Tidak ada test wire khusus Kiro: transport Kiro adalah EventStream biner dengan
endpoint tetap registry (`runtime.us-east-1.kiro.dev`-style), dan seam yang
dipakainya (`ConnectionHttp::for_url`) sudah dipin oleh `usage_proxy.rs` +
`chat_proxy.rs`. Yang berubah di sini hanya *pemilihan klien*, bukan bentuk
request.

**Batas / item berikutnya (audit lanjutan).** Setelah diperiksa satu per satu,
sisa daftar ternyata **bukan gap proxy**:

* `bedrock`, `vertex`, `mimo-free`, `zed` — eksekutor chat-nya **belum ada sama
  sekali** di Rust (tidak ada entri di `routes/chat.rs`). Tidak ada klien yang
  bisa disambungkan tanpa memport eksekutornya lebih dulu; memproksikan sekarang
  berarti menebak.
* `cursor.js` sengaja dilewati sampai ada bukti kontrak h2-nya.

**Tambahan yang benar-benar ada dan kini disambungkan:** `xiaomi-mimo`'s
handshake cookie (`getMimoAccountCookie(psd, proxyOptions)`) di kedua tempat —
`xiaomi_mimo_specialized` dan retry 401. Handshake itu request nyata ke Xiaomi,
jadi ia memakai transport koneksi seperti hop lainnya.

---

## ADR-173 — Bedrock: bagian murni `awsCredentials.js` diport; profil SDK belum

**Konteks.** ADR-172 menemukan `bedrock` belum punya eksekutor chat di Rust. Sebelum
memport eksekutor penuh, diperiksa apa yang sudah ada: `aws-core` sudah memuat
`sigv4::sign_aws_request` dan `event_stream`, dan `config-core::aws` sudah memuat
konstanta (`BEDROCK_*`, pola region/profil, TTL). Yang belum: resolusi kredensial.

**Yang diport (ADR ini).** `crates/aws-core/src/credentials.rs`, bagian **murni**
dari `open-sse/shared/awsCredentials.js`:

* `detect_credential_mode` — profil menang atas kunci statis yang tersisa.
* `resolve_region(credentials, &AwsEnv)` — presedensi koneksi → `AWS_REGION` →
  `AWS_DEFAULT_REGION` → `us-east-1`, dengan trim dan validasi pola; nilai yang
  gagal ditolak karena ia masuk ke hostname (`evil.com/x` → host penyerang).
* `read_static_credentials` — `apiKey` = secret, `providerSpecificData.accessKeyId`,
  `sessionToken`; kunci `ASIA…` tanpa sesi ditolak.
* `compute_expires_at` — lantai 60 detik untuk kredensial tanpa expiry.
* `resolve_aws_credentials` — **static mode saja**.

Dua semantik yang crosscheck membuktikan dan implementasi awal salah:

1. Static mode mengembalikan `expiresAt: null` — sumber memanggil
   `present(..., null)`, tidak menghitung expiry. (Implementasi awal memberi
   `now + 60s`.)
2. `resolveAwsCredentials` memanggil `resolveRegion(credentials)` **tanpa** env,
   jadi ia membaca `process.env`, bukan objek env yang disuntikkan ke
   `resolveRegion`. Signature Rust memisahkan keduanya (`AwsEnv`).

**Yang sengaja tidak diport.** `readProfileCredentials` — SSO, rantai
`source_profile`, dan `credential_process` dijalankan oleh
`@aws-sdk/credential-providers`. Tidak ada padanannya di workspace ini, dan
menuliskannya ulang berarti menebak perilaku kredensial. `resolve_aws_credentials`
mengembalikan `CredentialError::ProfileUnsupported` dengan pesan yang menyuruh
pengguna memakai kunci statis. Eksekutor Bedrock juga belum ada, jadi tidak ada
jalur yang bisa memakai ini diam-diam.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2235 lulus / 0 gagal** (+8) |
| `cargo test -p aws-core --offline` | 23 / 0 gagal |
| `cargo test -p server --features test-hooks` | 511 / 0 gagal |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/aws-credentials-crosscheck.mjs` | **600/600** vs `awsCredentials.js` asli |

**Batas.** Eksekutor Bedrock (URL/`transformRequest`/EventStream→SSE/`redirect:
error` + proxy) belum ditulis; ADR ini hanya menyiapkan separuh kredensialnya.

---

## ADR-174 — `bedrock-executor-core`: URL, body, header, dan decoder EventStream

**Konteks.** ADR-173 menyiapkan kredensial; eksekutornya belum ada.

**Keputusan.** Crate baru `crates/bedrock-executor-core` memuat bagian **murni**
`open-sse/executors/bedrock.js`:

| JS | Rust |
|---|---|
| `buildUrl` | `build_url(region, model, stream, wire)` |
| `transformRequest` | `transform_request(body, wire)` |
| `buildHeaders` | `build_headers(stream)` |
| `eventStreamToSse` decode loop | `BedrockFrameDecoder::{push, finish}` |
| `redactSignedHeaders` | `redact_signed_headers` |

Semantik yang dijaga:

* **Family gate sebelum billing.** `/anthropic\./` atau `/xai\./` dengan batas
  `(^|[./])`; model dari famili lain ditolak di `build_url`, tidak gagal di
  tengah stream setelah panggilan dibayar.
* **Model di-escape sekali** di URL; SigV4 meng-escape sekali lagi untuk
  canonical request — itu yang diharapkan Bedrock untuk versi berakhiran `:0`.
* **Body**: `model`/`stream` dibuang; `anthropic_version` di-*pin* **setelah**
  spread sehingga versi milik klien tidak menang (itu `ValidationException`).
  Wire OpenAI tidak menambah apa pun dan tidak membuang versi klien.
* **Decoder**: byte ditampung, frame EventStream lengkap (prelude `total_len`) diurai
  lewat `aws_core::parse_event_frame` (CRC diperiksa di sana), hanya `:event-type`
  `chunk` yang dipakai, payload `bytes` di-base64 lalu di-JSON. Frame non-chunk
  diabaikan; chunk tanpa payload / JSON rusak / event tanpa `type` (Claude) /
  tanpa `choices` (OpenAI) menjadi frame `api_error`, **tidak** di-drop — drop
  berarti kehilangan konten. Stream yang berakhir di tengah frame atau tanpa
  `message_stop` / `finish_reason` dilaporkan tidak lengkap oleh `finish()`.
* **Redaksi**: `Authorization` → `Signature=<redacted>`, `x-amz-security-token` →
  `<redacted>`; key id dan daftar signed header tetap terlihat untuk debug.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2248 lulus / 0 gagal** (+13) |
| `cargo test -p bedrock-executor-core --offline` | 13 / 0 gagal |
| `cargo test -p server --features test-hooks` | 511 / 0 gagal |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/bedrock-crosscheck.mjs` | **66/66** vs `bedrock.js` asli |

Crosscheck memakai class `BedrockExecutor` yang **asli** (bukan salinan) untuk
`buildUrl`/`transformRequest`/`buildHeaders`; decoder dipin unit test yang
membangun byte `encode_event_frame` sungguhan (split frame, frame non-chunk,
stream terpotong, terminal hilang).

**Batas — yang masih belum disambungkan.**
1. `routes/chat` belum memakai crate ini: belum ada cabang `provider == "bedrock"`,
   belum ada pemanggilan `sign_aws_request`, `redirect: error`, maupun transport
   proxy (`proxyAwareFetch`) untuk hop ini. Crate ini sengaja bebas I/O supaya
   penyambungannya bisa diuji terpisah.
2. `probeBedrockCredentials` (ListFoundationModels untuk dashboard) belum diport.
3. Wire SSE-nya belum dirakit menjadi response: `BedrockFrameDecoder` menghasilkan
   frame; penggabungan dengan `format_sse`/translator dilakukan saat disambungkan.

---

## ADR-175 — Bedrock tersambung ke `routes/chat`

**Keputusan.** `attempt_with_credentials` punya cabang sendiri untuk
`provider == "bedrock" | "bedrock-xai"` yang memakai `bedrock-executor-core`:

1. Kredensial di-resolve **per request** (`aws_core::resolve_aws_credentials`,
   static mode); SigV4 tidak punya bearer, jadi jalur refresh-`chatCore` memang
   tidak berlaku — sumber mewarisi `refreshCredentials` base `null` dengan sengaja.
2. `build_url` + `transform_request` + `build_headers` dari crate.
3. `aws_core::sign_aws_request` dengan `amz_dates(now)`; hanya salinan
   **teredaksi** yang ditulis ke log.
4. Transport: `ProxyOptions::client_no_redirect` (pool/relay + `redirect: none`),
   fallback ke klien bersama tanpa-redirect. `redirect: none` wajib — mengikuti
   redirect berarti memutar ulang body bertanda tangan dan `x-amz-security-token`
   ke origin lain.
5. Stream: `BedrockFrameDecoder` → frame SSE; `frame_carries_content` memutuskan
   `Attempt::Empty`; wire OpenAI mendapat `[DONE]`. Non-stream: `translate_response`
   seperti jalur generik.

Hook `chat_host_url` dipakai di jalur ini supaya test dapat mem-pin runtime host
(yang tidak dilalui `resolve_host_override` milik lane usage).

**Verifikasi (selesai sebelum disk penuh).**

| Pemeriksaan | Hasil |
|---|---|
| `cargo build -p server --offline` | bersih |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `cargo test -p server --features test-hooks --test bedrock_route` | **4/4 lulus** |
| `node tests/compat/bedrock-crosscheck.mjs` | 66/66 (sebelum perubahan ini) |

`tests/bedrock_route.rs` membuktikan wire: SigV4 `Credential=AKIA-TEST/…/bedrock/aws4_request`,
`x-amz-date`, body tanpa `model`/`stream` dengan `anthropic_version`, path
`/model/…%3A0/invoke`; stream EventStream → SSE bernama; famili model salah ditolak
**tanpa** panggilan upstream; redirect tidak diikuti.

**Disk penuh (teratasi).** Verifikasi sempat berhenti karena filesystem 100%
penuh (`ENOSPC`), dengan `rustc-LLVM ERROR: IO failure on output stream` dan
`ld … Bus error`. Artefak yang **bisa diregenerasi** dihapus
(`target/debug/incremental`, lalu `target/debug/build`) sehingga 27G kembali;
tidak ada file proyek, kode, atau data pengguna yang dihapus.

Verifikasi penuh setelah ruang tersedia: `cargo test --workspace` **2248 / 0**,
`cargo test -p server --features test-hooks` **515 / 0** (bedrock_route 4/4),
clippy dan fmt bersih, dan kelima crosscheck JS cocok.

---

## ADR-176 — `probeBedrockCredentials`: Test/validate dashboard untuk Bedrock

**Konteks.** ADR-175 menyisakan `probeBedrockCredentials` sebagai gap: tanpa itu
setiap Test pada koneksi `bedrock`/`bedrock-xai` jatuh ke cabang default
("Provider test not supported") dan menandai akun yang sehat sebagai error;
`bedrock-xai` bahkan diarahkan ke host `{region}` literal oleh probe generik.

**Keputusan.**

1. `aws_core::bedrock_probe_request(credentials, env, now)` — separuh **murni**:
   resolve kredensial (static mode), susun URL kontrol `bedrock.<region>` (bukan
   `-runtime`), tanda tangani `GET /foundation-models` dengan payload kosong, dan
   kembalikan header bertanda tangan. Kegagalan resolusi keluar sebagai
   `ProbeOutcome::Invalid` — persis yang harus diperbaiki pengguna.
2. `aws_core::bedrock_probe_verdict(ok, status, error_type, message)` —
   `200` valid; `x-amzn-errortype` dipotong di `:` dan `AccessDeniedException`
   **tetap valid** (kunci yang tidak boleh mendaftar model tetap kunci yang
   bekerja); selain itu pesan `AWS rejected the credentials (<type>)<: message>`.
3. `routes::providers` menyambungkan keduanya di **dua** jalur sumber:
   * `probe_connection` (dipakai `POST /api/providers/{id}/test`) — sebelum
     lookup `validateUrl`, sehingga Bedrock tidak pernah menyentuh probe generik.
   * `validate` (`POST /api/providers/validate`) — memakai `provider` dari body
     saat `credentialForm == "aws"`.
   Transport: `ProxyOptions::for_usage_route` + `client_no_redirect` (pool ketat
   tidak bocor; redirect tidak diikuti), timeout `BEDROCK_PROBE_TIMEOUT_MS`;
   timeout transport dilaporkan sebagai "AWS credential probe timed out".

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2252 lulus / 0 gagal** (+4) |
| `cargo test -p server --features test-hooks` | **520 lulus / 0 gagal** (`bedrock_probe` 5/5) |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| crosscheck `aws-credentials` / `bedrock` | 600/600 · 66/66 |

`tests/bedrock_probe.rs` membuktikan wire pada kedua route: path
`/foundation-models`, `Credential=AKIA-TEST/…` + `x-amz-date`, `AccessDeniedException`
→ valid, `UnrecognizedClientException` → pesan bertipe, kredensial tidak lengkap
→ gagal **tanpa** panggilan.

**Batas.** Profil AWS tetap ditolak di lapisan resolusi (ADR-173), jadi probe
untuk koneksi ber-`profile` melaporkan pesan "gunakan kunci statis" — bukan hasil
Test yang sebenarnya, sampai resolver SDK ada.

---

## ADR-177 — `vertex-executor-core`: parser kredensial, URL, header

**Konteks.** ADR-172 mencatat `vertex` belum punya eksekutor chat di Rust.
`services::token_refresh` sudah punya `parse_vertex_sa_json` dan
`refresh_vertex_token`, tetapi aturan pemilihan URL (empat bentuk kredensial ×
tiga perilaku lokasi) belum ada di mana pun.

**Keputusan.** Crate baru `crates/vertex-executor-core`, bagian **murni**
`open-sse/executors/vertex.js`:

| JS | Rust |
|---|---|
| `parseVertexSaJson` | `parse_service_account` |
| `parseVertexAdcJson` | `parse_adc` |
| `buildUrl` | `build_url(VertexProvider, model, stream, &UrlInput)` |
| `buildHeaders` | `build_headers(stream, Option<&str>)` |
| `transformRequest` (identity) | `transform_request` |

Aturan yang dijaga:

* **Empat bentuk kredensial, empat aturan URL.** SA JSON, ADC
  (`authorized_user`), dan `accessToken` yang sudah ada semuanya memakai jalur
  ber-project dan gagal **sebelum** panggilan bila project tidak diketahui
  (Vertex menjawab `RESOURCE_PROJECT_INVALID`). Raw key memakai jalur projectless
  bila tidak ada project, dan `location` default `global` — bukan `us-central1`
  seperti jalur OAuth.
* **Lokasi OAuth**: `location` eksplisit → `getModelMeta(...).defaultLocation`
  → `us-central1`. Model global-only (mis. Argon) tidak boleh jatuh ke region.
* **`vertex-partner`** selalu butuh project di path dan memakai endpoint
  OpenAI-compatible global; raw key menjadi `?key=`.
* **Raw key tidak pernah bocor ke URL saat OAuth aktif** — `usesOAuth` menang.
* Header: `Bearer` hanya untuk alur OAuth; `Accept: text/event-stream` hanya saat
  streaming.

**Verifikasi.**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2263 lulus / 0 gagal** (+11) |
| `cargo test -p vertex-executor-core --offline` | 11 / 0 gagal |
| `cargo clippy --workspace --all-targets -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/vertex-crosscheck.mjs` | **100/100** |

Crosscheck memakai class `VertexExecutor` **asli** dan `getModelMeta` dari
registry asli, jadi cabang `defaultLocation` diuji terhadap tabel nyata — bukan
nilai yang saya hardcode. Dua koreksi datang dari situ: `build_headers` harus
membawa token (bukan placeholder), dan `modelDefaultLocation` harus diambil dari
registry saat membandingkan.

**Batas.** Saat ADR ini ditulis crate ini belum tersambung ke `routes/chat`.
Status itu kini **usang**: penyambungan chat, `resolveProjectId` (probe 404 untuk
`vertex-partner`), dan `refreshGoogleToken` untuk ADC semuanya sudah diport dan
wired — lihat ADR-178. Crate ini tetap sengaja bebas I/O; bagian I/O hidup di
`routes/chat::attempt_vertex` dan `services::token_refresh`.

## ADR-178 — Vertex tersambung ke `routes/chat` + forced-SSE-to-JSON

**Konteks.** ADR-177 memport bagian murni `vertex.js` (`vertex-executor-core`)
tetapi mencatat batas: belum ada cabang `provider == "vertex" | "vertex-partner"`
di `routes/chat`, belum ada `resolveProjectId`, dan `refreshGoogleToken` (alur
ADC) belum ada di Rust. Akibatnya eksekutor Vertex murni tapi mati — route chat
jatuh ke eksekutor generik dan gagal pada kontrak URL yang berbeda per kredensial.

**Keputusan.**

1. `routes/chat::attempt_vertex` menjadi jalur chat Vertex. Empat bentuk
   kredensial (SA JSON, ADC `authorized_user`, `accessToken` yang sudah ada, raw
   key) memilih URL lewat `vertex-executor-core::build_url`. Mint/exchange token
   dilakukan **sebelum** kirim: SA JSON lewat `refreshVertexToken`, ADC lewat
   `refreshGoogleToken` (`services::token_refresh::refresh_google_adc_token`),
   sehingga key buruk gagal lokal, bukan 401 upstream yang ditagih.
2. `resolveProjectId` diport sebagai `resolve_vertex_project_id`: untuk
   `vertex-partner` raw key tanpa `projectId` terkonfigurasi, probe
   `aiplatform.googleapis.com` dan baca project dari pesan 404 — persis probe
   sumber. SA/ADC membawa project sendiri; `vertex` raw-key tetap projectless.
3. **Forced-SSE-to-JSON** disambungkan (`forced_sse_applies` =
   `chatCore.js`'s gate): klien `stream:false` yang menabrak provider
   `forceStream` atau upstream format Responses mendapat JSON, bukan gagal
   "invalid JSON". `finish_forced_sse` membaca SSE, memanggil
   `sse_to_json_core::forced_sse_to_json`, dan `toolNameMap` ikut diteruskan
   dari request asli (`opencode_fingerprint_core::RenameMap`) supaya nama tool
   yang di-suffix di request dipulihkan di jawaban.

**Verifikasi (2026-11-28).**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test --workspace --offline` | **2.273 lulus / 0 gagal / 160 suite** |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `server/tests/vertex_route.rs` | 12 test (loopback mock `aiplatform`) |
| `server/tests/forced_sse_route.rs` | 7 test (mock SSE → JSON, chat & responses) |

Tes Vertex memakai kunci SA throwaway (`fixtures/vertex_test_key.pkcs8`,
2048-bit, dibangkitkan lokal, tidak di-commit) dan token di-seed ke cache, jadi
tidak ada panggilan ke Google dan tidak ada kredensial nyata. Mock hanya
memantulkan bentuk, tidak pernah mengembalikan kunci.

**Batas.** Ini **bukan** klaim parity penuh. Yang diuji: pemilihan URL per
bentuk kredensial, header/body yang dikirim, dua penolakan sebelum kirim, dan
konversi SSE→JSON dari stream Gemini/Responses sintetis terhadap mock loopback.
Yang **belum** diuji end-to-end: mint SA / exchange ADC terhadap host Google
sungguhan (mint di-assert lokal, rilis JWT diperiksa komponennya), probe 404
`resolveProjectId` terhadap `aiplatform` asli, dan `route_parity` (butuh
`--features test-hooks`) tidak dijalankan ulang pada putaran ini. Byte-protobuf
dan EventStream biner tetap di eksekutornya masing-masing, bukan lewat sini.

## ADR-179 — Override `stream` pasca-`chatCore`, route parity, dan batas verifikasi

**Konteks.** `chatCore.js` 148-168 punya tiga override `stream` setelah keputusan
dasar (image-gen, `deepseek-tui`, `Accept: application/json`). `routes/chat`
hanya punya keputusan dasar (`providerRequiresStreaming || body.stream !==
false`), jadi ketiganya hilang. `route_parity` juga belum pernah dijalankan pada
putaran final sebelumnya.

**Keputusan.**

1. **Override `stream`** diekstrak ke `routes::chat::apply_stream_overrides`
   (fungsi murni) agar urutan dan guard-nya bisa diuji tanpa registry/model row,
   lalu dipanggil dari `attempt_with_credentials` dengan `HeaderMap` yang sudah
   di-thread sejak awal (sebelumnya `_headers`, unused). Sumber oracle:
   `chatCore.js` 148-168. Semantik yang dijaga, persis sumber:
   - `getModelType(alias, model) === "imageGen"` **atau** id cocok
     `/image|imagen|image-generation/i`, dan provider `antigravity`|`gemini-cli`
     → `stream = false`.
   - `detectClientTool(headers, body) === "deepseek-tui"` dan `stream !== true`
     → `stream = false` (panel interaktif yang mengirim `stream:true` tetap SSE).
   - `Accept: application/json` tanpa `text/event-stream`, `stream !== true`, dan
     provider bukan `forceStream` → `stream = false`.
2. **Usage stats pada forced-SSE** ternyata **sudah** ditulis:
   `finish_forced_sse` memanggil `tracker.finish_non_streaming`, yang menulis
   `record_usage` (≈ `saveUsageStats`) + `record_detail` (≈ `saveRequestDetail`,
   ter-buffer, flush mengikuti `ObservabilityConfig`) + `record_pending`
   (≈ `trackDone`). Tidak ada perubahan kode; yang ditambahkan hanya **tes** yang
   membuktikan baris `usageHistory` benar-benar tertulis dari konversi SSE
   Responses (9 prompt / 3 completion).
3. **`toolNameMap`** tidak diubah. `sse_to_json_core` sudah memulihkan nama tool
   (cabang chat & responses, map kosong, nama tak-dipetakan) dan
   `claude-cloak-crosscheck.mjs` + `opencode-fingerprint-crosscheck.mjs` hijau
   (0 failing). Wire-level cloak test tetap **tidak** dibuat karena tak ada
   provider produksi/registry yang bisa dipakai tanpa mengarangnya — dicatat
   sebagai batas pengujian, bukan bug.

**Verifikasi (2026-11-28).**

| Pemeriksaan | Hasil |
|---|---|
| `cargo test -p server --features test-hooks --test route_parity` | **3 lulus / 0 gagal**; 176 route sumber ditemukan, 0 route hilang, 0 verb hilang, 4 pasangan 501 sengaja |
| `cargo test --workspace --offline` | **2.276 lulus / 0 gagal / 160 suite** |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | bersih |
| `cargo fmt --all -- --check` | bersih |
| `node tests/compat/claude-cloak-crosscheck.mjs` | PASS 0 failing |
| `node tests/compat/opencode-fingerprint-crosscheck.mjs` | PASS 0 failing |

Tes baru: 3 unit (`apply_stream_overrides`: image-gen, deepseek-tui, Accept) +
2 wire (`chat_route.rs`: deepseek-tui & Accept benar-benar mengarahkan upstream
non-streaming, dibuktikan lewat header `Accept` yang diterima mock).

**Batas (bukan parity penuh).**

* **Live Google verification tidak dijalankan.** Lingkungan hanya punya
  `CLAUDE_CODE_USE_VERTEX` / `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD` untuk
  Claude Code sendiri — bukan project/credential uji 9Router yang eksplisit dan
  aman. Tidak ada kredensial uji terotorisasi, jadi tidak ada request upstream.
  Lane SA JSON / ADC / `resolveProjectId` tetap hanya terbukti lewat mock
  loopback (`vertex_route.rs`, `refresh_handlers.rs`).
* **Route parity ≠ handler teruji.** 176 route terdaftar dengan verb yang benar
  (router benar-benar dijalankan) bukan bukti setiap handler berperilaku setara
  sumber; itu ranah wire test per-fitur.
* `route_parity` dan tes wire `test-hooks` hanya jalan dengan
  `--features test-hooks`; run `--workspace` biasa tidak memasukkannya.
