# Laporan Pengujian E2E 5Router (vs 9Router Upstream)

**Tanggal:** 2026-11-29
**Penguji:** Claude Code (agent)
**Tujuan:** Verifikasi perilaku end-to-end 5Router terhadap upstream 9Router, bukan sekadar route/unit test.

---

## 1. Sumber data & salinan uji

| Item | Lokasi | Catatan |
|---|---|---|
| Data produksi 9Router (sumber, read-only) | `~/.9router/db/data.sqlite` | 42MB, aktif ditulis oleh proses produksi 9Router (PID 1683). Belum pernah ditulis oleh proses uji. |
| File pendamping sumber | `~/.9router/model-catalog.json` | Disalin ke dir uji. |
| **Salinan uji (fixture)** | `$HOME/5router-e2e-test/db/data.sqlite` | Snapshot konsisten dibuat via `sqlite3 .backup` (bukan `cp`, karena sumber sedang ditulis). |
| Konfigurasi uji | `$HOME/5router-e2e-test/` | Termasuk `model-catalog.json`, `auth/`, `run/`. |

**Isi fixture:** `providerConnections=3161`, `apiKeys=2`, `combos=2`, `providerNodes=11`, `usageHistory=29575`, `requestDetails=0` (awal), `kv=1089`.

**Sanitasi:** Password dashboard di fixture diganti hash bcrypt dari `E2ETest!2026` (nilai uji). Kredensial provider/API key TIDAK dicetak di laporan ini (hanya `sk-1e90...` / `sk-1f95...` terredaksi). Skrip uji memakai API key fixture secara redaksi.

## 2. Cara memastikan produksi tidak disentuh

- Instance 5Router uji dijalankan dengan `DATA_DIR=$HOME/5router-e2e-test` dan `PORT=60607` (beda dari produksi 60606).
- Verifikasi via `md5sum` `~/.9router/db/data.sqlite` sebelum/sesudah pengujian.
- Sebutkan `lsof` / `ps` menunjukkan hanya proses produksi 9Router (`next-server`, PID 1683) yang membuka DB produksi; proses uji tidak.
- Banyak instance (executor, scheduler) dimatikan setelah pengujian; port 60607 dilepas.
- Tidak ada `git reset/rebase/staging/commit/push/publish`. Status git tetap 167 file termodifikasi (kondisi awal yang sama).

## 3. Inventaris fungsi & status

| Fungsi | Status | Bukti |
|---|---|---|
| Login sukses (password) | ✅ Lulus | `POST /api/auth/login` → 200 + cookie `auth_token`, `mustChangePassword:false` |
| Login password salah | ✅ Lulus | 401 |
| Login body kosong | ✅ Lulus | 401 |
| Proteksi halaman/API unauth | ✅ Lulus | `/api/providers`, `/api/keys`, `/api/settings`, `/api/combos` → 401 tanpa session |
| Logout, cookie bersih | ✅ Lulus | `POST /api/auth/logout` → cookie `Max-Age=0` |
| Status auth | ✅ Lulus | `/api/auth/status` → `authenticated:true` |
| Health | ✅ Lulus | `/api/health` → `{"ok":true}` (identik 9R) |
| Version | ✅ Lulus (parity beda nilai) | 5R `0.1.2`, 9R `0.5.123` — versi produk, bukan perbedaan perilaku |
| Settings baca/patch | ✅ Lulus | GET berisi `quotaVisibility`; PATCH → 200 |
| Halaman `/dashboard/endpoint` API Keys CRUD & Controls | ✅ Lulus | Full flow diverifikasi: create key (`201` + machineId), list keys (`row_to_key` shape identik), toggle `isActive` (pause/resume), update `access` restricted + allow list, validasi error `access` salah (400), delete key (`200`). |
| Halaman `/dashboard/endpoint` Tunnel & Tailscale | ✅ Lulus (setelah perbaikan) | `/api/tunnel/status` shape identik; `/api/tunnel/tailscale-check` diperbaiki untuk menghitung `customDaemonRunning` via probe socket/pgrep nyata. |
| API Key akses | ✅ Lulus | `v1/models` memakai key fixture tetap jalan |
| Combos CRUD & Presets (`/dashboard/combos`) | ✅ Lulus | Full flow terverifikasi: list (`{combos}`), create validasi regex nama `[a-zA-Z0-9_.\-]+` & duplicate (400), PUT rename valid/invalid/duplicate, DELETE (`{success:true}`), `GET /api/combos/presets` preview (`toCreate:12, toSkip:2`), `POST /api/combos/presets` create all, `PATCH /api/settings` comboStrategy. |
| Providers list/detail/overrides | ✅ Lulus | `GET /api/providers` (3171 connection, sanitasi `toProviderConnectionResponse`), `GET /api/providers/[id]`, overrides GET/PUT → 200 |
| Provider node CRUD | ✅ Lulus | `POST /api/provider-nodes` → 201; `PUT /api/provider-nodes/[id]` → 200; validasi prefix/type bekerja |
| Provider connection CRUD | ✅ Lulus | `POST /api/providers` → 201; `PUT` → 200; conflict name → 409; validasi proxy/pool bekerja |
| Test connection (single) | ✅ Lulus (setelah perbaikan) | `POST /api/providers/[id]/test` — untuk node compatible kini live-probe `{baseUrl}/models`; mock (`e2emock`) dan FreePi lokal (`fpko`) keduanya `valid:true`. |
| Test-batch (compatible) | ✅ Lulus (setelah perbaikan) | `POST /api/providers/test-batch?mode=compatible` → 121/121 valid (sebelumnya semua compatible gagal "Provider test not supported"). |
| Models per provider | ✅ Lulus (setelah perbaikan) | `GET /api/providers/[id]/models` — `fpko` kini mengembalikan 28 model live (identik 9Router); sebelumnya selalu `[]` untuk node compatible. |
| Test model (`AddCustomModelModal`) | ✅ Lulus (setelah perbaikan) | `POST /api/models/test` — kini melakukan ping nyata via loopback `/v1/chat/completions`, mengukur latency dan status (sebelumnya selalu gagal "Unknown model" untuk custom model). |
| Bulk Import Codex (`BulkImportCodexModal`) | ✅ Lulus (setelah perbaikan) | `POST /api/oauth/codex/bulk-import` — kini menerima JSON array of objects, backfill JWT email/accountId, simpan `authType: "oauth"`, dan return `{success, failed, results: [{index, ok, id}]}` yang sesuai UI modal. |
| Bulk Import Grok CLI (`BulkImportGrokCliModal`) | ✅ Lulus (setelah perbaikan) | `POST /api/oauth/grok-cli/bulk-import` — kini menerima `{accounts: [...]}` dengan camelCase/snake_case, decode email dari JWT, return `{total, success, failed, results}` yang sesuai UI modal. |
| Model catalog `/api/models` | ✅ Lulus | 1571 model |
| `v1/models` | ✅ Lulus (setelah perbaikan) | 5R=219 vs 9R=220. Semua prefix node kini identik: ag=44, mmmm=29, fpko=28, memew=28, arsi=23, cleve=17, rv=9, radium=5, incep=4, zaro=4, dahl=3, vella=3, 100=2, agnes=2, mmf=1. Sisa beda 1 model pada `oc` (5R=15 vs 9R=16). |
| Chat completion non-streaming | ✅ Lulus | Mock node lokal → response JSON benar |
| Chat completion streaming (SSE) | ✅ Lulus | Mock node lokal → SSE chunk benar + `[DONE]` |
| Chat model tak dikenal | ✅ Lulus | 404 |
| Chat API key invalid | ✅ Lulus | 401 |
| Halaman `/dashboard/usage` (Stats, Chart, History, Details, ProviderLimits) | ✅ Lulus | Full flow terverifikasi: `GET /api/usage/stats`, `GET /api/usage/chart?period=7d` (7 bucket, validasi period 400), `GET /api/usage/providers` (distinct + node names), `GET /api/usage/request-details` (pagination + redaksi payload percakapan `{redacted:true}`), `GET /api/providers/client` (totals, pagination, providerOptions), `GET /api/usage/:id` (gate OAuth/API-key/lease). |
| Usage track (usageHistory) | ✅ Lulus | TotalRequests 29577→29578; baris baru dengan provider/model mock |
| Request details (observability) | ✅ Lulus | Ter-record setelah `ENABLE_REQUEST_LOGS=true` (delay flush 5s) |
| TTS voices | ✅ Lulus (setelah perbaikan) | `/api/media-providers/tts/voices` → 200 (`{voices,languages,byLang}`, `?lang=` → `{voices}` saja); `?provider=gemini` ditambahkan (ada di `VOICE_FETCHERS` oracle); per-provider tanpa koneksi → 400 `{error}` wajar. |
| `/v1/audio/voices` | ✅ Lulus (setelah perbaikan) | `{object:"list",data:[{id,name,lang,gender,model:"<alias>/<id>"}]}`; elevenlabs/deepgram/inworld meneruskan status + `{error:{message,type:"server_error"}}`; provider salah/kosong → 400 pesan daftar persis oracle; OPTIONS `GET, OPTIONS` tanpa Allow-Headers. |
| `/v1/audio/speech` + halaman TTS | ✅ Lulus (setelah perbaikan) | Semua adapter oracle di-port; lihat §4. Terverifikasi di fixture: edge-tts & google-tts biner MP3 + JSON base64, pesan 400 persis oracle (`Missing model`, `Missing required field: input`, `Invalid model format` tidak tercapai karena `getModelInfo` selalu menurunkan provider, `No credentials for provider: X`, `Provider 'X' does not support TTS via this route.`), opt-out ollama-local dengan pesan connect persis. |
| Halaman `/dashboard/token-saver` (Headroom & Pxpipe) | ✅ Lulus | `page.js` identik; `TokenSaverClient.js` identik logika. Endpoint `GET/PATCH /api/settings` (rtkEnabled/headroomEnabled/pxpipeEnabled), `GET /api/headroom/status` (`{...status, url, managedPid}`), `GET /api/headroom/extras?log=1`, `POST /api/headroom/{start,stop,restart}` (guard `EXTERNAL_PROXY` utk URL non-loopback), `GET /api/pxpipe/status`, `POST /api/pxpipe/health`, `POST /api/pxpipe/:endpoint`, `/api/headroom/proxy/dashboard` — semuanya identik oracle. |
| Headroom status/extras | ✅ Lulus | 200 |
| Halaman `/dashboard/cli-tools` (settings per tool) | ✅ Lulus | 31 file frontend identik oracle (hanya migrasi Icon/router + port fallback 60606). Route per tool (20 tool: claude, cline, codex, copilot, crush, deepseek-tui, devin, droid, forge, grok-build, jcode, kilo, omp, openclaw, opencode, pi, smelt, codewhale, hermes, cowork), `all-statuses`, `codex-profiles`, `hermes-profiles`, `antigravity-mitm` (+`/alias`), `cowork-mcp-registry`, `cowork-mcp-tools`. GET/POST/DELETE 20 tool diuji live pada instance terisolasi (port 60607): kondisi belum-terpasang, pesan sukses/gagal per tool, dan envelope error (`{error:{message}}` vs `{error:"..."}` vs `{error:string}` jcode) identik oracle. Hermes: `model`/`delegation`/`auxiliary.<role>`/`stt` upsert+remove, `audio.model` 400, profil non-default, `removed{}`+`kept[]`. Opencode: hapus satu model via `?model=`, repointing model aktif. Codex-profiles: validasi nama/model, `config` ditolak, 404/500 sesuai oracle. `claude_get/post/delete` round-trip `~/.claude/settings.json` + `~/.claude.json` MCP exa, env `/v1` suffix, reset keys — identik oracle. |
| Halaman `/dashboard/media-providers/embedding` (UI) | ✅ Lulus | 9 file frontend identik oracle modulo migrasi Icon/router. `AddCustomEmbeddingModal.js`, `embeddingParams.js`, `ModelsCard.js` identik byte-per-byte. Bedanya hanya jalur import registry (`@/shared/constants/providers`). |
| Embeddings — registry semua provider | ✅ Lulus | `PROVIDER_MEDIA` 96/96 identik oracle, `PROVIDER_MODELS` identik, `ui_tables.rs` identik byte-per-byte. Set 15 provider embedding + `google_ai_studio` sebagai alias gemini + `openai-compatible-*` / `custom-embedding-*` → `CompatNode`, sisanya 400 — sama dengan `ADAPTERS` di `embeddingProviders/index.js`. |
| Embeddings — adapter per keluarga | ✅ Lulus | URL/header/body/normalisasi per keluarga (`OpenAi` 10 provider + jina-ai fallback, `Gemini` `batchEmbedContents` + `embedContent`, `CompatNode`, `SelfHosted` refuse, `OllamaLocal`, `Github`) dicocokkan baris-per-baris dengan `embeddingProviders/*.js` dan `embeddingsCore.js`. |
| Embeddings — token Copilot (GitHub) | ✅ Lulus (setelah perbaikan) | Chain `copilotToken → psd.copilotToken → accessToken` pada header adapter, dan §2 `checkAndRefreshToken` (mint + persist, buffer 5 menit, header identitas) diuji wire-level terhadap mock: 15/15 lulus di `tests/refresh_handlers.rs`. |
| Embeddings happy path | ✅ Lulus | `POST /v1/embeddings` string & array input → 200 shape OpenAI (`object:list`, `data[]`, `usage`). `encoding_format:"base64"` diteruskan apa adanya; `dimensions` diteruskan hanya bila `> 0` dan finite. |
| Embeddings validasi input | ✅ Lulus | `Missing model` / `Missing required field: input` / `Invalid model format` / `Provider 'x' does not support embeddings.` — semuanya 400 dengan teks identik oracle. |
| Embeddings alias rute | ✅ Lulus | `/v1/embeddings`, `/api/v1/embeddings` (endpoint kartu contoh), `/v1/v1/embeddings` — ketiganya menjawab sama. |
| Embeddings auth | ✅ Lulus | API key salah → 401 identik oracle. |
| Embeddings error upstream | ✅ Lulus | Mock 429 → `[429]: mock upstream says no` (format `[provider/model] msg` oracle). |
| Embeddings kunci akun terkunci | ✅ Lulus (setelah perbaikan) | Setelah 429, baris `providerConnections` menyimpan `testStatus:"unavailable"`, `modelLock_any-embed-model`, `lastError`, `errorCode:429`, `backoffLevel`. Permintaan berikutnya short-circuit 429 + `retry-after` tanpa memukul upstream. |
| Halaman `/dashboard/media-providers/image` & `[id]` (UI browser) | ✅ Lulus | Diverifikasi via browser terisolasi (`127.0.0.1:60607`, `preview_snapshot`/`preview_click`/`preview_console_logs`/`preview_network`): list `/dashboard/media-providers/image` menampilkan 26 provider termasuk `Antigravity` (3 Connected, 1 Error) dan `OpenAI Codex` (2 Connected) + `Venice AI` (sesuai `PROVIDER_MEDIA` oracle). Sub-halaman `codex` & `antigravity` menampilkan koneksi, daftar model `cx/*`/`ag/*`, notice kind-specific, dan `GenericExampleCard`. Nihil error konsol / network lokal (hanya `google-analytics.com` abort di headless). |
| Image generation — adapter `codex` | ✅ Lulus (setelah perbaikan) | `codex_image.rs`: entitlement check `canUseCredentials` (skip akun `free` tanpa mengunci DB → 403), native Images API vs hosted `/responses` `image_generation` tool + `gpt-6-sol`→`gpt-5.6-terra` fallback, SSE client (`progress`/`partial_image`/`done`/`error`), usage tracking (`normalize_responses_usage`), rotated token write-back. Diverifikasi unit test + router test (`codex_free_plan_skips_without_locking_db`) + mock TCP SSE stream tests (12/12 lulus). |
| Image generation — adapter `antigravity` | ✅ Lulus (setelah perbaikan) | `antigravity_image.rs`: `v1internal:generateContent` non-stream, `projectId` lookup+persist via `ProjectIdCache`, `aspect_ratio`/`size` model suffix (`-16x9` + `imageConfig`), `negative_prompt` folding, ≤10 `inlineData` refs, `quotaResetTimeStamp`/`retryDelay` + `antigravity_quota.handle_error` RAM cache fallback, normalisasi `candidates \|\| response.candidates`. Diverifikasi unit test (5/5 lulus). |
| Image generation — lifecycle, SSRF & `/api/models/test` | ✅ Lulus (setelah perbaikan) | Fix early return `executor_image_generation` (`clear_breaker` + `mark_account_unavailable`), forward `images[]`/`resolution` ke `muse-web`/`uc-web`, wrapper `build_error_body` di `image_attempt`, guard SSRF `ssrf_safe_url` pada polling URL `fal-ai`/`black-forest-labs`, fallback `msg` di `admin::extract_model_test_error`, serta perbaikan `/v1/models/image` di `v1.rs` yang sebelumnya mengosongkan semua model non-LLM. Diverifikasi route `/v1/images/generations`, `/api/v1/images/generations`, `/v1/v1/images/generations`, `/api/models/test`, dan `v1_extra_routes` (`image_slug_lists_connected_image_models_only`). |
| CLI tools statuses | ✅ Lulus | 19 tools |
| Pxpipe status | ✅ Lulus | 200 |
| Tunnel status | ✅ Lulus | 200 |
| SAML metadata | ✅ Lulus | XML EntityDescriptor |
| OIDC metadata (after login) | ✅ Lulus | JSON |

**Tidak terverifikasi (terhalang):**
- **UI driver (browser)**: Claude Desktop in-app browser tidak tersedia (classifier timeout; URL-attach tidak di-enable). Tidak ter uji alur klik/visual.
- **Adapter embedding built-in secara live**: fixture terisolasi tidak punya satu pun koneksi untuk provider embedding built-in, jadi URL/header/body adapter hanya dibuktikan lewat perbandingan baris sumber + unit test, bukan panggilan upstream nyata. Untuk membuktikannya live dibutuhkan baris koneksi khusus-uji (tidak dibuat, agar fixture tetap cerminan data produksi).
- Perbandingan langsung 9Router UI: 9Router produksi tidak boleh dimutasi dengan node mock untuk uji SSE komparatif.
- Perbandingan SSE `data: null` sebelum `[DONE]`: butuh provider upstream yang sama di kedua sisi; tidak dapat diujikan tanpa mengubah 9Router produksi.
- 9Router `v1/models` detail per-node tidak bisa di-parse dua sisi karena auth key berbeda.

## 4. Bug yang ditemukan & diperbaiki

| Prioritas | Deskripsi | Akar masalah | Perbaikan |
|---|---|---|---|
| Tinggi | `/v1/models` hanya mengembalikan 39 model (vs 220 di 9Router). Model berbasis compatible provider node (`rv`, `incep`, `fpko`, `arsi`, `mmmm`, `memew`, `cleve`, dll) serta `antigravity` (`ag`) tidak muncul. | 1) `listable_models` memakai `config.alias` (kosong untuk `antigravity`) sehingga `ag` tidak terpetakan.<br>2) Custom models membaca `providerId` (seharusnya `providerAlias`), dan ID node tidak dipetakan ke prefix.<br>3) Node compatible tidak di-live-fetch dari `baseUrl/models`. | Port penuh alur `buildModelsList` 9Router ke `v1.rs`: pemetaan `provider_id_to_alias`, pemetaan prefix provider node, dan live fetch async ke `{baseUrl}/models` dengan client HTTP independen. Hasil: **219 model** (dari 39). |
| Rendah | `/api/tunnel/tailscale-check` hardcode `customDaemonRunning: false`. Di 9Router JS, ini memanggil probe nyata (`ts status --json` pada custom socket + fallback `pgrep -x tailscaled`). | Handler Rust sebelumnya tidak mengimplementasikan fungsi probe custom daemon. | Implementasikan `tailscale::is_custom_daemon_running` dengan probe socket kustom dan fallback `pgrep -x tailscaled` (Unix), lalu update handler `tailscale_check`. |
| Tinggi | `/dashboard/providers` — `POST /api/providers/[id]/test` dan `POST /api/providers/test-batch` selalu melaporkan "Provider test not supported" untuk semua node OpenAI/Anthropic-compatible (rv, incep, fpko, arsi, mmmm, memew, cleve, dll), sehingga tombol "Test" dan fitur "Test All compatible" tidak pernah memvalidasi node node. | `probe_connection` hanya mencari `validateUrl` di registry; node compatible tidak punya `validateUrl`, lalu gagal tanpa menguji `baseUrl` secara langsung. | Port `testApiKeyConnection` (9Router) ke `probe_connection`: untuk `is_openai_compatible` GET `{baseUrl}/models` dengan Bearer; untuk `is_anthropic_compatible` POST `{baseUrl}/v1/messages` (401/403 = bad key, papá= valid). Hasil: `test-batch mode=compatible` kini **121/121 valid**. |
| Tinggi | `/dashboard/providers/[id]` — `GET /api/providers/[id]/models` selalu kosong untuk node compatible (`CompatibleModelsSection` tak menampilkan model). | `detail_models` hanya memakai `provider_models_core::provider_models(provider)` (katalog statis), kosong untuk node compatible. | Port live fetch `[id]/models/route.js`: untuk compatible providers GET `{baseUrl}/models` (OpenAI) / `{baseUrl}/models` + header Anthropic, kembalikan `{provider, connectionId, models}`. Hasil: `fpko` kini mengembalikan 28 model live (identik 9Router). |
| Tinggi | `/dashboard/providers/[id]` — `POST /api/models/test` (`AddCustomModelModal`) selalu menolak model custom baru dengan error `"Unknown model"`, tidak pernah melakukan ping upstream. | Handler `model_test` hanya mengecek keberadaan model di katalog statis lokal alih-alih melakukan ping aktif. | Port `pingModelByKind`: eksekusi request internal ke endpoint `/v1/chat/completions` (atau embeddings/images) via HTTP loopback memakai API key aktif pertama; ukur latensi riil dan kembalikan `{ok, latencyMs, error, status}`. Hasil: model custom `e2emock` berhasil di-ping (`ok: true, latencyMs: 60, status: 200`). |
| Kritis | `/dashboard/providers/codex` — `POST /api/oauth/codex/bulk-import` (`BulkImportCodexModal`) gagal total (400 "No tokens provided") saat pengguna mem-paste array objek akun JSON, dan shape responsnya tidak cocok dengan UI. | Handler Rust hanya menerima string token pada `{tokens: [...]}` atau `{text: ...}`, mengembalikan `success` boolean (bukan number), tidak menyertakan `failed` dan `results: [{index, ok, id}]`, serta menyimpan `authType: "access_token"` alih-alih `"oauth"`. | Tulis ulang `codex_bulk_import` sesuai oracle: terima Array / Single / `{accounts: [...]}`; backfill email & accountId dari JWT; simpan `authType: "oauth"`; kembalikan `{success, failed, results: [{index, ok, id}]}`. |
| Kritis | `/dashboard/providers/grok-cli` — `POST /api/oauth/grok-cli/bulk-import` (`BulkImportGrokCliModal`) gagal total (400) saat menerima objek akun, tidak mendukung camelCase/snake_case, dan responsnya salah. | Handler Rust hanya menerima string token sederhana dan mengabaikan format objek akun yang dikirim modal. | Tulis ulang `grok_bulk_import` sesuai oracle: dukung `accessToken`/`access_token`, `refreshToken`/`refresh_token`, `idToken`/`id_token`, auto-decode email dari JWT, hitung `expiresAt`, kembalikan `{total, success, failed, results}`. |
| Sedang | `/dashboard/cli-tools` — `DELETE /api/cli-tools/{forge,codewhale}-settings` menjawab `"5Router removed from ForgeCode"` … tetapi pesan lama masih memakai `9Router` pada beberapa tool; envelope & pesan 500 membocorkan detail error. | Pesan/handler per-tool di `cli_tools.rs` ditulis tangan, tidak diselaraskan dengan oracle. | Selaraskan seluruh pesan sukses/gagal + envelope per tool dengan oracle (claude/cline/codex/copilot/crush/forge/codewhale/droid/kilo/openclaw/opencode/pi/omp/smelt/deepseek-tui/grok-build/hermes/cowork); hapus detail `e.to_string()` dari 500. |
| Tinggi | `/dashboard/cli-tools` (hermes) — kartu Hermes mengirim `selections[]` + `audio{enabled,model}`, tetapi handler Rust hanya menulis satu blok `model:`; tidak ada `delegation:`, `auxiliary:`, `stt:`, atau pesan per-profil. Hapus juga tidak membersihkan `stt:` sepenuhnya. | Port awal hermes hanya menangani blok model tunggal. | Port penuh `hermesYaml.js`: upsert/remove blok `model`/`delegation`/`auxiliary.<role>`/`stt` (dengan sibling user tetap utuh), validasi `audio.model`, `profile` non-default (pesan `Hermes settings applied to profile "x"!`), `removed{model,delegation,auxiliary[],stt}` + `kept[]`, dan `has5Router` GET memakai deteksi URL lokal seperti oracle. |
| Sedang | `/dashboard/cli-tools` (opencode) — `DELETE ?model=` (hapus satu model dari `OpenCodeToolCard`) diabaikan: seluruh provider terhapus. Pesan sukses juga `"OpenCode settings reset"` ≠ oracle. | Handler Rust tidak membaca query `model`, dan pesan sukses tidak diselaraskan. | Terapkan semantik oracle: hapus satu model, pindahkan model aktif ke sisa pertama atau buang provider bila kosong; pesan `Model "x" removed` / `5Router settings removed from OpenCode`. |
| Rendah | `/dashboard/cli-tools` (codex) — pesan sukses DELETE `"Codex settings reset"` ≠ oracle `"Codex settings removed successfully"`. | String tidak diselaraskan. | Ganti string. |
| Kritis | **Semua lane media** (`embeddings`, `videos`, `systemone`) — kesehatan akun tidak pernah tersimpan setelah kegagalan upstream: tidak ada `testStatus`/`lastError`/`errorCode`/`backoffLevel`/`modelLock_*` pada `providerConnections`, sehingga akun yang gagal terus dipakai (tidak ada lock/backoff). | `token_refresh::reload_connection` mengembalikan baris DB yang berkunci `id`, sedangkan seluruh pemanggil hilir menandai error lewat `connectionId` — nilainya kosong sehingga update tidak match baris mana pun. Oracle `checkAndRefreshToken` mengembalikan objek kredensial yang dipegang, berkunci `connectionId`. | Perbaiki di akar: setelah baca baris di `reload_connection`, suntikkan `connectionId = id`. Satu perbaikan mencakup embeddings, videos, systemone. |
| Sedang | Permintaan baru saat **semua akun terkunci** menjawab 503 di semua lane media; oracle menjawab status upstream tersimpan (`lastStatus \|\| Number(lastErrorCode) \|\| 503`). | `AllRateLimited` tidak membawa `errorCode` akun terkunci. | Tambah `AllRateLimited.last_error_code` dari `errorCode` akun, lalu pakai di `media_v1::select_credentials`, loop `embeddings`, `videos::unavailable`, `systemone`. `chat.rs` sengaja dibiarkan 503 sesuai `chat.js:285`. |
| Rendah | `/dashboard/media-providers/embedding` — badge cooldown koneksi (`⏱ sisa`) berwarna biru, oracle oranye. | `ConnectionsCard.js` memakai `text-blue-500`. | Ganti ke `text-orange-500`. |
| Kritis | `/dashboard/media-providers/embedding` — koneksi **GitHub Copilot** selalu ditolak 401/403 oleh `api.githubcopilot.com`; tidak ada jalur kode yang pernah membuat token Copilot berumur pendek. | Dua divergensi terhadap oracle: (1) `media_v1::embedding_headers` mengirim `apiKey \|\| accessToken` sebagai `Bearer`, sedangkan oracle mengirim `copilotToken \|\| providerSpecificData.copilotToken \|\| accessToken`; (2) exchange `GET api.github.com/copilot_internal/v2/token` (`refreshCopilotToken`, §2 `checkAndRefreshToken`) tidak pernah diport — dan `refresh_locked` lebih dulu early-return saat `refreshToken` kosong, padahal koneksi Copilot memang tidak punya `refreshToken`. | (1) Tambah `copilot_secret()` dan pakai di arm `EmbedKind::Github`. (2) Bagi `refresh_locked` menjadi §1 (`refresh_locked_oauth`, body lama verbatim) + §2 (`refresh_copilot_token_locked`) yang berjalan untuk **setiap** refresh github setelah §1; mint hanya saat token hilang atau < 5 menit tersisa, header identitas dari `PROVIDERS.github.copilot` (tabel yang sama dengan adapter embedding), write-back psd gabungan penuh (karena `update_provider_connection` = `js_spread` dangkal), kegagalan mint = no-op (oracle `null`). Tambah seam `test_hooks::copilot_url_override`. |
| Kritis | `/dashboard/media-providers/image` — provider `codex` dan `antigravity` ditolak 400 (`Provider does not support image generation`). | `ImageKind` dan `image_adapter` di `media_v1.rs` tidak memiliki adapter `codex` maupun `antigravity`. | Implementasikan `codex_image.rs` (`can_use_credentials` skip akun free tanpa lock, native `/images/generations` & `/edits` vs `/responses` hosted tool + fallback `gpt-6-sol`→`gpt-5.6-terra`, SSE streaming, usage) dan `antigravity_image.rs` (`v1internal:generateContent`, `projectId`, `aspect_ratio` suffix, ≤10 ref images, `quotaResetTimeStamp`/`retryDelay`). |
| Tinggi | `GET /v1/models/image` (serta `/tts`, `/stt`, `/embedding`, `/web`) selalu mengembalikan `data: []` saat ada koneksi aktif. | `listable_models` di `v1.rs` melakukan `if kind != "llm" { continue; }`, membuang seluruh model non-LLM sebelum `model_by_path` memfilter berdasarkan slug, serta `infer_kind_from_unknown_model_id` mengandung literal `"dall-?e"`. | Hapus pembuangan non-LLM di `listable_models`, terapkan `entry_matches_kinds(e, &["llm"])` di `GET /v1/models`, hormati `custom_models.kind` dan `combos.kind`, batasi metadata LLM ke `llm`/`imageToText`, serta perbaiki literal `dall-e`. Tambah test `image_slug_lists_connected_image_models_only`. |
| Tinggi | Lane image: SSRF pada polling URL `fal-ai` & `black-forest-labs`, body error non-JSON mentah, early-return executor melewati error breaker & tidak meneruskan `images[]`/`resolution`, serta `/api/models/test` kehilangan field `msg`. | `FalAi`/`BlackForestLabs` mengambil `status_url`/`response_url`/`polling_url` dari respons upstream dengan header auth tanpa `ssrf_guard_core`; `image_attempt` mengirim raw upstream text; `executor_image_generation` early-return di `single_model_image`; `admin::model_test` tidak mengecek `msg`. | Tambah `ssrf_safe_url` di polling `FalAi`/`BlackForestLabs`; bungkus error `image_attempt` via `error_core::build_error_body`; teruskan `images[]`/`resolution` dan satukan lifecycle success/fallback; ekstrak `admin::extract_model_test_error` dengan urutan oracle (`error.message` → `msg` → `message` → `error`). |

### 4a. Halaman `/dashboard/media-providers/tts` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>` (upstream `decolua/9router`, tag v0.5.123). Setiap baris menyebut file:line oracle yang jadi dasar perbaikan.

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | `POST /v1/audio/speech` untuk semua provider TTS non-kredensial: 5Router hanya meneruskan ke upstream `openai`-shape, adapter khusus (google/edge/elevenlabs/gemini/…) tidak ada. | `media_v1.rs` punya satu jalur generik; `open-sse/handlers/ttsProviders/*` (14 adapter + `genericFormats.js`) tidak pernah di-port. | Port penuh ke `routes/tts_adapters.rs` + `tts_adapters/generic.rs`: `SPECIAL_ADAPTERS` (`ttsProviders/index.js:36-49`) — google-tts (`googleTts.js:26-56`), edge-tts (`edgeTts.js`), local-device (`localDevice.js:61-79`), elevenlabs (`elevenlabs.js`), openai (`openai.js`), openrouter (`openrouter.js`), gemini (`gemini.js`), xiaomi-mimo, selfhosted-tts, ollama-local; lalu `synthesizeViaConfig` (`index.js:34-60`) dengan 12 `FORMAT_HANDLERS` (`genericFormats.js`). |
| Kritis | Urutan gate & pesan error route TTS tidak sama dengan oracle. | Handler lama tidak punya urutan `requireApiKey → Missing model → Missing required field: input → key access → combo → single`. | `routes/tts.rs` mengikuti `tts.js:30-70` persis; `handleSingleModelTts` (`tts.js:73-140`) untuk credential loop, `AllRateLimited` → `unavailable_response` dengan `[{provider}/{model}]` (`tts.js:104-110`), ollama-local tanpa koneksi tetap satu percobaan (`tts.js:100`), `No credentials for provider: X` (`tts.js:96`). |
| Kritis | Bentuk respons TTS: tidak ada `?response_format=json` → `{audio, format}`, dan biner tidak memakai `Content-Length`/ACAO `*`. | `createTtsResponse` (`ttsCore.js:16-40`) belum di-port. | `synthesize()` di `routes/tts.rs`: `json` → `{audio,format}` + `Access-Control-Allow-Origin: *`; selain itu biner `audio/<format>` + `Content-Length` + ACAO (`ttsCore.js:16-40`). `!input.trim()` → 400 di dalam core (`ttsCore.js:52`), bukan di gate awal. |
| Tinggi | **Bug nyata ditemukan saat pengujian:** `google-tts` selalu 502 `"Google TTS returned empty audio"`. | Query batchexecute di-encode dengan `NON_ALPHANUMERIC` untuk seluruh string, sehingga `&`/`=` ikut ter-escape dan Google menerima satu kunci rusak. Oracle memakai `URLSearchParams` yang membiarkan pemisah literal. | Hapus encode lapis-luar; escape hanya nilai (`googleTts.js:33-42`). Sesudahnya `google-tts/en` mengembalikan MP3 24.832-byte base64 (HTTP 200). |
| Tinggi | `/v1/audio/voices` mengirim `code` tambahan dan meratakan error per-provider, tidak meneruskan status. | Port awal tidak menirukan self-fetch internal oracle. | `plain_error()` + `voices()` di `media_v1.rs`: `{error:{message,type}}` tanpa `code`; edge-tts/local-device via `list_voices` langsung, lainnya via `voices_api` yang meneruskan status + string `{error}` (`v1/audio/voices/route.js:29-50`); pesan 400 daftar persis (`route.js:24-29`); keluaran `{object:"list",data:[{id,name,lang,gender,model:"<alias>/<id>"}]}` (`route.js:55-66`); OPTIONS hanya `GET, OPTIONS` (`route.js:15-19`). |
| Sedang | `/api/media-providers/tts/voices` tidak melayani `?provider=gemini`, padahal `VOICE_FETCHERS` oracle memuatnya. | Arm `gemini` tidak ada di handler Rust. | Tambah arm `gemini` → `group_by_lang(gemini_voices(), …)` (`ttsProviders/index.js:50-55`, bentuk ElevenLabs di `ttsVoices.js:36-49`). |
| Rendah | `nosuch` mengembalikan `No credentials for provider: openai` dan bukan `Invalid model format` — awalnya dicurigai beda. | **Bukan divergensi.** `getModelInfo` → `getModelInfoCore` selalu menurunkan provider (`inferProviderFromModelName` fallback `"openai"`), jadi `Invalid model format` (`tts.js:75`) hanya tercapai untuk `model` kosong, yang sudah ditangkap `Missing model` lebih dulu. | Tidak ada perubahan; perilaku fixture (`nosuch` → openai, `nosuch/foo` → `Provider 'nosuch' does not support…`) sesuai oracle (`open-sse/services/model.js:110-123`, `155-159`). |
| Rendah | UI halaman TTS (`TtsExampleCard.js`, `[kind]/page.js`, `[id]/page.js`, `exampleShared.js`, `ttsProviders.js`, `spa-data/config/ttsModels.js`, `googleTtsLanguages.js`) | — | Identik oracle modulo migrasi `Icon`/router/import (`diff` bersih selain itu). `Icon` memetakan semua nama yang dipakai (`play_arrow`→`Play`, `wifi_tethering`→`Waypoints`, dst). |

### 4b. Audit mendalam seluruh provider TTS (voice layer)

Lingkup: 23 entri registry TTS, 10 `SPECIAL_ADAPTERS`, 12 `FORMAT_HANDLERS`, dan semua route voice (`tts/voices`, `tts/{elevenlabs,deepgram,inworld,minimax}/voices`, `tts/elevenlabs/models`, `v1/audio/voices`).

| Lapisan | Hasil |
|---|---|
| Registry (`ui_tables.rs` vs `open-sse` registry, 23 entri) | ✅ Semua 23 cocok field-per-field. `web/src/lib/spa-data/providers/registry/*.js` dan `ttsProviders.js` byte-identik oracle. |
| Adapter sintesis (10 special + 12 generic) | ✅ Cocok, termasuk MiniMax hex/`base_resp`, Deepgram `Token`, PlayHT `userId:key`, HuggingFace `..` guard, Ollama-local retry, Google TTS query string. |
| Route **gemini** di `tts/voices` | ❌→✅ **Bug nyata.** Oracle memakai cabang `useElevenShape` untuk gemini (`ttsVoices.js:32-45`), jadi hasilnya `{languages:[{code:"en",name:"English",voices:[30]}]}`. Rust mengelompokkan bentuk mentah fetcher (`{voice_id,labels}`), sehingga `languages:[]`, `byLang:{}`, dan setiap voice tanpa `id/lang/langName`. Kini `normalize_gemini()` di kedua handler (`list_voices` dan `voices`). |
| `lang_name` / `country_name` | ❌→✅ `Intl.DisplayNames` oracle me-resolve 6 kode alias bahasa (`in,iw,ji,jw,mo,sh`) dan 31 kode region lama/private (`SU,UK,XK,ZZ,QO,AC,…`) yang tabel Rust belum punya → Rust memantulkan kode mentah ke UI. Ditambahkan; sekarang **0 selisih** dari 190 kode bahasa dan 280 kode region yang dicek terhadap ICU. |
| Urutan daftar bahasa/voice | ❌→✅ Oracle `a.name.localeCompare(b.name)` (ICU: tidak peka huruf besar & diakritik, tanda baca di bawah huruf). Rust memakai urutan byte, mis. `Māori` setelah `Marathi`. Ditambah `locale_compare()` dan dipakai di 4 titik (grouping edge/local/gemini, grouping elevenlabs, MiniMax languages+voices, dengan aturan `Custom` terakhir tetap). |

Batas yang diketahui: `Intl.DisplayNames` juga menamai 879 kode bahasa 3-huruf yang tidak ada di tabel Rust — di luar lingkup karena tidak ada jalur voice yang menghasilkan kode 3-huruf.

Verifikasi live (fixture `PORT=60607`): `gemini` → 1 bahasa/30 voice bentuk lengkap; `edge-tts` → 75 bahasa/318 voice, urutan identik `localeCompare`; `v1/audio/voices?provider=edge-tts` → 318 entri `model:"edge-tts/<id>"`; OPTIONS 204 + ACAO `*`.

### 4c. Halaman `/dashboard/media-providers/video` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>` (upstream `decolua/9router`, tag v0.5.123).

Stack oracle: `src/app/api/v1/videos/{generations,edits,extensions}/route.js`, `src/app/api/v1/videos/[id]/route.js` → `src/sse/handlers/videoGeneration.js` → `open-sse/handlers/videoCore.js` → `open-sse/handlers/videoProviders/{index,openrouter,vertex}.js`.

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | Provider adapter `openrouter` dan `vertex` tidak pernah dipakai: `openrouter` POST ke `.../videos/generations` (harusnya collection root `POST {baseUrl}`), `vertex` POST ke `https://aiplatform.googleapis.com/generations` — URL yang tidak ada upstream. | `routes/videos.rs` hanya punya satu bentuk fetch (xAI), tidak ada jalur adapter. | Modul baru `routes/video_adapters.rs` mem-port `videoProviders/index.js`: `isAdapter` = `openrouter`\|`vertex`; `openrouter` = POST root, hanya `generations`, header registry + `Authorization: Bearer`, wajib `application/json`; `vertex` = `POST {model}:predictLongRunning` / `{modelPath}:fetchPredictOperation`, job id = base64url nama operation, `transformResponse` memetakan operation → bentuk async-job. `proxy_video` memanggil `video_adapters::build` lalu `transform_response` pada sukses (`videoCore.js:120-160`). |
| Kritis | `unavailableResponse` tidak sesuai: pesan tanpa suffix durasi, tidak ada header `retry-after`. | Handler lama membangun error sendiri. | `unavailable()` di `videos.rs:522` memakai `error_core::unavailable_response` (pola sama dengan `stt.rs:221`, `tts.rs:267,345`): pesan `"[{provider}/{model}] {msg} (${retryAfterHuman})"`, header **lowercase** `retry-after` = `max(ceil((retry_after-now)/1000), 1)`, body hanya `{error:{message}}` (`open-sse/utils/error.js:117-132`). |
| Kritis | Retry setelah token di-refresh tidak ada: 401/403 dari upstream dikembalikan mentah walau koneksi punya `refreshToken`. | `proxy_video` tidak memanggil refresh. | `do_fetch(ctx, creds, retry)` dipanggil dua kali; pada 401/403 + `refreshToken` → `refresh_token_by_provider`, merge, `db_repos::connections::update_provider_connection`, retry sekali; gagal → 502 `"[{p}] video retry after refresh failed: {msg}"` (`videoCore.js:236-264`). |
| Tinggi | Pesan transport salah: timeout/abort dijawab 502 bahasa generik, dan teks error upstream tidak disensor. | Satu jalur error untuk semua kegagalan jaringan. | Split sesuai oracle (`videoCore.js:228-234`): Abort/Timeout → 408 `"[{p}] video {METHOD} aborted: {msg}"`; jaringan lain → 502 `sanitizeSecrets("[{p}] video upstream fetch failed: {msg}")`. Non-ok → `[{p}] ` + 2000 char pertama, lewat `sanitize_secrets` (`videoCore.js:96-106`: redaksi `Bearer <8+>` dan nilai `accessToken`/`refreshToken`/`apiKey` ≥8 char). |
| Tinggi | Envelope `video.generation` dari executor (`muse-web`, `grok-web`, `uc-web`, `veoaifree-web`) tidak membawa `model` dan `width`/`height`. | `generation_response` hanya `url`+`status`. | `video_executor.rs:122` sekarang `model: parsed.model || provider` dan `video.width/height` hanya bila dilaporkan (`videoCore.js:74-81`); `muse-web` meneruskan ukuran render, tiga lane lain `None`. |
| Sedang | Pin koneksi `x-connection-id` pada create tidak dibaca. | `preferred` tidak diteruskan ke pemilihan akun. | `get_provider_credentials_pinned(..., preferred)` dengan `preferred` dari header `x-connection-id` (`videoGeneration.js:137,161`). Header balasan `x-9router-connection-id` dipertahankan (`withConnectionHeader`, `videoGeneration.js:100-107`). |

Verifikasi (fixture `DATA_DIR=~/5router-e2e-test PORT=60607`, bukan produksi):

| Permintaan | Hasil |
|---|---|
| `POST /v1/videos/generations` tanpa API key | 401 `{error:{message:"Missing API key",…}}` + `Access-Control-Allow-Origin: *` |
| body bukan JSON | 400 |
| `model: "nope-combo"` | `No credentials for provider: xai` (fallback provider default untuk model tanpa `/`, `videoGeneration.js:89-96`) |
| `model: "openai/gpt-4o"` | `Provider 'openai' does not support video generation` |
| `model: "xai/grok-imagine-video"` | `No credentials for provider: xai` |
| `GET /v1/videos/abc` | 400 |

**Tidak terverifikasi:** proxy nyata ke upstream (happy path create/poll, `openrouter`/`vertex`/`transformResponse`). Fixture tidak punya satu pun koneksi ber-provider video (`xai`, `openrouter`, `vertex`, `grok-web`, `muse-web`, `uc-web`, `veoaifree-web`), dan aturan sesi melarang menambah/menulis data fixture. Adapter `openrouter`/`vertex` diverifikasi lewat unit test di `video_adapters.rs` (round-trip job id, penolakan job id buatan, `pending`/`completed` operation, pemetaan body Veo) — bukan round-trip jaringan.

### 4d. `/dashboard/media-providers/video/(semua provider)` — audit detail 7 provider video

Oracle = `git show d05966e8^:<path>`. Himpunan provider video: `xai`, `openrouter`, `vertex` (adapter/registry) + `grok-web`, `muse-web`, `uc-web`, `veoaifree-web` (`videoConfig.executorDriven: true`).

**Parity yang sudah terbukti identik (tanpa perubahan):** ke-7 file registry `web/src/lib/spa-data/...` dan `exampleShared.js` byte-identik dengan oracle; halaman `[kind]/page.js`, `[kind]/[id]/page.js`, `ConnectionsCard`/`ModelsCard`/`WebLoginButton` hanya berbeda pada migrasi `next/navigation`→`@/router` dan `<span class="material-symbols-outlined">`→`<Icon>`; `video_adapters.rs` (openrouter = POST collection root, hanya `generations`; vertex = `:predictLongRunning`/`:fetchPredictOperation`) sesuai `videoProviders/{openrouter,vertex}.js`; `uc_web.rs:349` sudah memanggil `persist_rotated_client` untuk semua kind, dan grep membuktikan hanya `uc-web` yang memutasi `credentials.apiKey` di oracle — jadi rotasi cookie tidak butuh kode baru.

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | Gate executor terlalu lebar: `extensions` POST dan **polling** `GET /v1/videos/{id}` untuk `grok-web`/`muse-web`/`uc-web`/`veoaifree-web` masuk ke executor, padahal oracle tidak pernah mengizinkannya. | `proxy_video` memanggil `is_executor_driven(provider)` saja. | `videos.rs` sekarang mensyaratkan `request_id.is_none() && matches!(action, Some("generations") \| Some("edits"))`, persis `videoCore.js:169-175`. Konsekuensi terverifikasi: `poll` mengirim `action: None, request_id: Some(..)` sehingga keempat provider jatuh ke `default_plan` seperti oracle (registry-nya memang tanpa `baseUrl`). |
| Tinggi | Parsing body executor tidak mengikuti semantik JS: prompt spasi dianggap kosong (JS: truthy), `image`/`image_url` dua-duanya dipakai (JS: `??` hanya yang pertama non-nullish), `images`/`image_urls` berupa string ikut masuk (JS: `Array.isArray`), `seconds: null` menang atas `duration` (JS: nullish), body kosong dilaporkan "invalid body" (JS: `rawBody \|\| "{}"` → gagal karena prompt). | `parse_request` memakai logika Rust biasa. | `video_executor.rs::parse_request` memakai `videoCore.js:27-45` apa adanya (`request_id/parse/prompt/is_empty`, lead `image ?? image_url` non-nullish, `Array.isArray` guard, `seconds ?? duration`, default `{}`). |
| Sedang | `width`/`height` = 0 tetap dikirim pada envelope; oracle membuangnya (`media.width ? {width} : {}`). | Cek `Some(..)` saja. | Filter `!= 0` di `generation_response` (`videoCore.js:74-81`). |
| Sedang | `data:;base64,…` bisa muncul bila lane mengembalikan mime kosong; oracle menulis `media.mime \|\| "video/mp4"`. | Default mime dipakai untuk field lalu hilang saat bangun URL. | Default `video/mp4` dipakai langsung pada URL data (`videoCore.js:46`). |
| Sedang | `duration` pada `buildMediaPrompt` muse: oracle memakai nilai mentah (`if (duration)` — `"0"` truthy, `0` falsy); Rust mengubah `duration_hint` dari hasil parse. | Satu nilai dipakai untuk dua semantik. | `VideoRequest.duration_hint` menyimpan bentuk string JS (`Number → String`, string apa adanya, 0 → `None`); lane muse memakainya, lane `grok-web`/`uc-web` tetap memakai angka (`grok.js:53`, `uc-web.js:391`). |
| Tinggi | `GET /v1/videos/{id}` tidak mencatat keberhasilan/kegagalan akun; oracle memanggil `clearAccountError`/`markAccountUnavailable`. | `poll` hanya meneruskan respons. | `poll` sekarang `clear_account_error(..)` pada sukses dan `mark_account_unavailable(..)` pada gagal dengan teks yang sudah di-`sanitize_secrets` (`videoGeneration.js:247-264`). |

**Tidak terverifikasi:** round-trip jaringan nyata ke 7 upstream (fixture tidak punya koneksi video). Verifikasi terbatas pada pembacaan oracle baris-per-baris + `cargo check` file video (bersih). `cargo test -p server` **tidak bisa dijalankan** saat ini: `server` gagal di-compile karena pekerjaan sesi lain yang sedang berjalan di `routes/stt/*` dan `routes/media_v1.rs` (5 error E0277/E0515); file video sesi ini tidak termasuk yang gagal.

### 4e. `/dashboard/media-providers/systemone` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`. 9Router **tidak punya halaman khusus systemone**: ia dirender oleh halaman generik `[kind]/page.js` dan `[kind]/[id]/page.js`, dengan contoh body dari `KIND_EXAMPLE_CONFIG.systemone` (`components/exampleShared.js:83-97`). `KIND_NEEDS_MODEL`, `TYPED_KINDS`, `VISIBLE_MEDIA_KINDS` semuanya memuat `"systemone"` di kedua sisi.

**Parity yang sudah terbukti identik (tanpa perubahan):** `exampleShared.js` byte-identik dengan oracle (`bodyKey: "state"`, `extraBody.questions.is_urgent` tipe `noul`, contoh respons `jev-1.13`); halaman `[kind]/page.js` + `[kind]/[id]/page.js` + kartu-kartu hanya berbeda pada migrasi `next/navigation`→`@/router` dan `<span class="material-symbols-outlined">`→`<Icon>`; `chat.rs:3611-3632` smart-combo sudah memakai `systemoneRouter.js:7-8` (timeout 8000 ms, model default `oc/jev-1.13-free`); `error_core::unavailable_response` (`lib.rs:103`) dan `format_provider_error` (`lib.rs:161`) sudah port persis.

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | Tidak ada fallback antar-akun: akun pertama gagal → seluruh request gagal, padahal oracle menandai akun dan mencoba akun berikutnya sampai habis. | Handler memanggil kredensial sekali. | `systemone.rs:221-290` sekarang loop `systemone.js:108-174`: `mark_account_unavailable` → `excluded.push` → lanjut; akun terakhir yang gagal menentukan status/teks jawaban; sukses memanggil `clear_account_error`. |
| Tinggi | `AllRateLimited` dijawab `error_response` polos — tanpa `retry-after`, tanpa sufiks `(<retryAfterHuman>)` pada pesan. Oracle memakai `unavailableResponse`. | Memakai helper generik. | `unavailable()` (`systemone.rs:458`) memanggil `error_core::unavailable_response(status, "[provider/model] msg", retryAfter, retryAfterHuman, [], now)` persis `systemone.js:121`, lalu menyalin header (huruf kecil `retry-after` bertahan) + CORS. |
| Tinggi | Teks error upstream = body mentah. Oracle mem-parsing JSON upstream lalu membungkusnya `[{code}]: {message}`. | `summarize_upstream_error` lokal. | `attempt()` (`systemone.rs:349`) memakai `media_v1::upstream_error_message` (port `parseUpstreamError`) lalu `format_provider_error(JsError, Some(status))`, persis `systemoneCore.js:138-142`; error transport → `502` + `formatProviderError`. |
| Tinggi | `validate_payload` dijalankan **setelah** cek key access; oracle meletakkannya lebih dulu. | Urutan pemanggilan tertukar. | Blok `key_access::context`/`enforce_resolved` dipindah ke `systemone.rs:206` (setelah `validate_payload`, sebelum kredensial), persis `systemone.js:92-99`. |
| Sedang | Path endpoint usage selalu `/v1/systemone`, padahal request bisa datang lewat alias lain. | Hard-coded. | `record_usage(.., endpoint)` menerima `uri.path()` dari `OriginalUri`, persis `systemone.js:152`; `v1.rs:systemone_alias` meneruskan `OriginalUri`. |
| Sedang | `OPTIONS /v1/systemone` menjawab 204 + `GET, POST, OPTIONS` (helper v1 bersama). Oracle: 200, `POST, OPTIONS`, `Allow-Headers: *`, `Allow-Origin: *`. | Rute sistem memakai `v1_options` generik. | `systemone.rs:40` `options()` direplikasi dari `route.js:6-14`. |

**Sisa perbedaan itu sudah ditutup** di sesi audit per-provider berikutnya — lihat §4g.

**Tidak terverifikasi:** round-trip jaringan nyata ke upstream systemone (fixture tidak punya kredensial/endpoint systemone). Verifikasi: `cargo check -p server` bersih, 5 unit test `routes::systemone::tests::*` lulus, `rustfmt --check` bersih.

### 4f. `/dashboard/media-providers/stt` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>` (memakai commit oracle yang sama dengan bagian lain; isi `sttCore.js`/`codexStt.js`/`geminiLiveStt.js`/`sse/handlers/stt.js` identik pada rentang itu).

**Frontend sudah identik** (diff bersih selain migrasi `Icon`/router): `[kind]/page.js`, `[kind]/[id]/page.js`, `SttExampleCard.js`, `exampleShared.js`, `spa-data/providers/registry/*` (deepgram, elevenlabs, nvidia, assemblyai, gemini, codex, groq, huggingface, openai, selfhosted-stt, xiaomi-tokenplan semuanya byte-identik), `STT_TRANSPORT_META` di `shared/constants/models.js`.

**Backend lama hanya proxy lolos**: `transcriptions` di `media_v1.rs` meneruskan body multipart mentah ke `sttConfig.baseUrl` dengan satu header auth — tidak ada adapter per format, tidak ada Codex OAuth, tidak ada Gemini Live, tidak ada loop fallback akun, tidak ada `providerSpecificData.baseUrl`, tidak ada penerusan `response_format` elevenlabs. Port penuh ditulis sebagai modul baru `routes/stt.rs` + `routes/stt/{multipart,adapters,codex,gemini_live}.rs`.

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | Semua transport STT selain `openai` salah: Deepgram (raw binary + query), AssemblyAI (upload→submit→poll 120 s), NVIDIA NIM, HuggingFace ASR, Gemini `generateContent`, ElevenLabs Scribe (parameter + `response_format`→`additional_formats`/`srt`/`vtt`/`verbose_json`) semuanya dikirim sebagai multipart OpenAI. | Satu jalur generik; `sttCore.js` punya 7 adapter + dispatch per `sttConfig.format`. | `stt/adapters.rs` mem-port tiap fungsi `transcribe*` (`sttCore.js:39-260`): `buildAuthHeaders` (bearer/token/x-api-key/xi-api-key/key), `resolveAudioContentType`, `transcribeOpenAICompatible`/`Deepgram`/`AssemblyAI`/`Nvidia`/`HuggingFace`/`Gemini`/`ElevenLabs` + `extractAdditionalFormat`, `upstreamError`. |
| Kritis | Adapter Codex OAuth tidak ada: model `cx/transcribe` hanya diteruskan, padahal oracle punya endpoint tetap, konversi audio ffmpeg, batas 25 MiB/120 s, concurrency 2, format `json`/`text`, penolakan field. | `codexStt.js` + `codexSttAudio.js` (167 baris) tidak pernah di-port. | `stt/codex.rs`: validasi OAuth + akun printable, whitelist field + tolak duplikat, `convert_audio` (ffmpeg `-protocol_whitelist`/`-format_whitelist`, PCM16 mono 24 kHz, batas byte), header `ChatGPT-Account-Id`/UA registry, `Slot` concurrency 2, `readBounded` 1 MiB (`codexStt.js:32-97`). |
| Tinggi | Transport Gemini Live (WebSocket `:bidiGenerateContent`) tidak ada; model `gemini-2.5-flash-native-audio-preview-09-17` jatuh ke REST. | `geminiLiveStt.js` (266 baris) tidak di-port; tidak ada dispatch marker. | `stt/gemini_live.rs`: `toLiveWsUrl`, setup frame + `inputAudioTranscription`, streaming `realtimeInput.mediaChunks` 16 KiB, akumulasi `inputTranscription` (delta non-blank), `setup_timeout_ms`/`turn_timeout_ms` clamp 300 s, satu rotasi `goAway` dengan resume byte-offset, `verbose_json` → `segments:[{id,text}]` tanpa timestamp (`geminiStt` shaping di `sttCore.js:344-352`). |
| Tinggi | Per-connection `providerSpecificData.baseUrl` diabaikan — self-hosted STT selalu menembak `http://localhost:8080`. | Port awal tidak membaca `credentials.providerSpecificData.baseUrl`. **Ditemukan lewat uji live** (mock upstream). | `adapters.rs:118-132` memakai override lebih dulu (`sttCore.js:96`), baru `sttConfig.baseUrl`. |
| Tinggi | Route `transcriptions` tanpa dispatch marker, tanpa custom-model transport, tanpa gate codex `model !== "transcribe"`, tanpa loop fallback akun dan tanpa pemetaan Codex 400/413/504 sebagai client error. | Handler lama memanggil kredensial sekali. | `stt.rs` mengikuti `stt.js:47-137`: `resolveCustomModelTransport` (`stt.js:28-40`) + `registry_model_transport`, gate `Use model cx/transcribe for Codex STT`, loop `get_provider_credentials` → `ensure_fresh_credentials` → `adapters::run` → `clear_account_error`/`mark_account_unavailable` → exclude; `AllRateLimited` → `error_core::unavailable_response` (`[{provider}/{model}] msg (human)` + `retry-after`). |
| Tinggi | `/api/models/test` kind=`stt` tidak ada (selalu jalur chat). | `model_test` hanya `embedding`/`image`/default. | Cabang `stt` mengirim multipart silent WAV 250 ms 16 kHz (`ping.js::createSilentWavFile`) ke `/v1/audio/transcriptions`, `ok` = `text` non-kosong, error detail `error.message → msg → message → error → raw` (`ping.js`). |
| Tinggi | `STT_TRANSPORTS` di `admin.rs` = `["openai","deepgram","elevenlabs","assemblyai","whisper"]` — bukan whitelist oracle, sehingga `transport:"gemini-live"` dari dashboard ditolak saat simpan custom model. | Nilai dikarang, tidak dari `STT_TRANSPORT_META`. | Menjadi `["gemini-live"]`, persis `shared/constants/models.js:55-66` + `models/custom/route.js::sanitizeTransport`. |
| Sedang | `/v1/audio/transcriptions` CORS `OPTIONS` menjawab 204 `GET, POST, OPTIONS`. | Memakai helper `cors()` bersama media. | Tidak dipisah (dipakai bersama seluruh lane media); kontrak POST tetap identik. Dicatat sebagai sisa. |

**Bukti live** (fixture terisolasi `DATA_DIR=/tmp/stt-e2e`, port 60608, mock upstream 60999):
`POST /v1/audio/transcriptions` selfhosted-stt → `200 {"text":"mocked transcript"}`, multipart + auth sampai mock; alias `/api/v1/...` dan `/v1/v1/...` → 200; opsi `language`/`temperature`/`response_format` diteruskan; field kosong tidak dikirim; `OPTIONS` → 204 + CORS; `GET /v1/models/stt` → 2 model (`selfhosted-stt/whisper-1`, `cx/transcribe`); `POST /api/models/test {kind:"stt"}` → `{"ok":true,"latencyMs":17,"status":200}`. Kontrak error: `Missing model`, `Missing required field: file`, `Invalid model format` (model tanpa provider), `Provider 'cartesia' does not support STT`, `Use model cx/transcribe for Codex STT`, `Missing API key`, Codex `401 [codex/transcribe] A valid Codex OAuth account is required`.

**Tidak terverifikasi:** panggilan upstream nyata ke Deepgram/AssemblyAI/ElevenLabs/HuggingFace/NVIDIA/Gemini (fixture tidak punya kredensial provider tersebut — hanya codex), dan Codex/Gemini-Live end-to-end karena fixture codex tidak membawa token OAuth valid. Adapter-adapter itu dibuktikan lewat port baris-per-baris + unit test (17 test `routes::stt::*`), bukan panggilan jaringan.

### 4f-2. `/dashboard/media-providers/stt/(semua provider)` — audit detail 11 provider

Oracle = `git show d05966e8^:<path>`. Sebelas provider dengan model `kind:"stt"` di registry: `assemblyai`, `codex`, `deepgram`, `elevenlabs`, `gemini`, `groq`, `huggingface`, `nvidia`, `openai`, `selfhosted-stt`, `xiaomi-tokenplan`.

| Permukaan | Hasil |
|---|---|
| `PROVIDER_MODELS` per alias — daftar model STT, `params`, `responseFormats`, `transport` | 0 diff (semua 11 alias; termasuk `gemini-2.5-flash-native-audio-preview-09-17` ber-`transport:"gemini-live"` + `params` lifecycle; transisi `el`/`cx`/alias lain) |
| `PROVIDER_MEDIA[*].sttConfig` (baseUrl, authType, authHeader, format, `responseFormats`) | 0 diff (9 provider ber-`sttConfig`; `nvidia`/`xiaomi-tokenplan` sengaja tanpa `sttConfig`, sama oracle) |
| `serviceKinds` (apakah `"stt"` termasuk) | 0 diff — `nvidia`/`xiaomi-tokenplan` tidak mencantumkan `"stt"`, jadi tidak tampil di halaman `/media-providers/stt`; sama oracle |
| Model registry `spa-data` frontend | byte-identik (diff bersih selain `@/router`/`Icon`) |
| Halaman detail `[kind]/[id]/page.js` + `ModelsCard`/`ProviderInfoCard`/`ConnectionsCard`/`SttExampleCard` | hanya migrasi `@/router` + `<Icon>`; `ModelsCard` baca dari registry frontend, bukan `/api/providers/[id]/models` |

**Perbaikan (satu-satunya divergensi nyata): test connection.** `POST /api/providers/[id]/test` untuk 4 provider STT menjawab `"Provider test not supported"` karena tak punya `validateUrl` di registry, padahal oracle `testApiKeyConnection` punya probe eksplisit.

| Perbaikan | Berkas | Sitasi |
|---|---|---|
| Tambah `explicit_stt_probe` + blok probe di `probe_connection` sebelum fallback `validateUrl` | `rust/crates/server/src/routes/providers.rs` | `src/app/api/providers/[id]/test/testUtils.js:645` (openai, Bearer `/v1/models`), `:662` (gemini, `?key=` `/v1/models`), `:822` (deepgram, `Token` `/v1/projects`), `:891` (xiaomi-tokenplan, Bearer `/models`) |
| Unit test `explicit_stt_probe_matches_the_source_cases` (4 provider + negatif) | `providers.rs` mod tests | idem |

**Bukti live** (fixture terisolasi `DATA_DIR=/tmp/stt-be2e`, port 60610, koneksi dummy): `POST /api/providers/{id}/test` untuk `deepgram`/`openai`/`gemini`/`xiaomi-tokenplan` → `{"valid":false,"error":"Invalid API key"}` (sebelumnya `"Provider test not supported"`); `elevenlabs` tetap `"Provider test not supported"` (oracle juga tidak punya case → benar, tidak over-broad).

**Tidak terverifikasi:** koneksi valid (key asli) — fixture hanya memakai key dummy, jadi hanya keadaan `401/Invalid API key` yang dibuktikan, bukan `valid:true`. Probe memanggil host nyata; tanpa kredensial nyata tidak bisa memverifikasi sukses.

### 4g. `/dashboard/media-providers/systemone/(semua provider)` — audit detail 8 provider

Oracle = `git show d05966e8^:<path>`. Delapan provider ber-`systemoneConfig` di oracle: `cloudflare-ai` (alias `cf`), `nace` (`nace`), `ollama-local`, `ollama`, `opencode-zen` (`ocz`), `opencode` (`oc`), `openrouter`, `v1m`. Total 17 model `type:"systemone"`.

**Hasil: 0 divergensi data.** Dibandingkan lewat dump runtime Rust vs ekstraksi oracle (skrip di `/tmp/so`, tidak masuk repo) untuk setiap provider × model:

| Permukaan | Hasil |
|---|---|
| `AI_PROVIDERS` (id, alias, uiAlias, aliases, category, authType, authModes, noAuth, passthroughModels, hasFree, hasProviderSpecificData, priority, display, serviceKinds) | 0 diff (semua 8 entry) |
| `PROVIDER_MEDIA[*].systemoneConfig` (baseUrl, path, authType, authHeader, headers ekstra) | 0 diff |
| `PROVIDER_MODELS` per alias — daftar model, `upstreamModelId`, `payloadShape` | 0 diff (17 model, termasuk `@cf/cloudflare/clef-omni`, `clef:cloud`, `jev-1.13-free`, `typesafe/jev-1.13`, `v1m-decision-engine`) |
| Keanggotaan kategori (`freeTier`/`apikey`/`free`) | 0 diff |
| Resolusi alias (`cf`,`nace`,`ocz`,`oc`,`systemone`,`jev`,`drex`,…) via `parse_model` | 0 diff |
| Halaman detail SPA `[kind]/[id]/page.js` + kartu | hanya migrasi `@/router` + `<Icon>` |

**Koreksi catatan lama:** `payloadShape:"fields"` hanya dimiliki `@cf/cloudflare/clairic` (`open-sse/providers/registry/cloudflare-ai.js:30-33`). Klaim sebelumnya bahwa keempat model Cloudflare ber-`payloadShape` salah; port Rust sudah benar (`systemone.rs::validate_payload`, tanpa perubahan).

**Perbaikan (satu-satunya divergensi nyata):** `OPTIONS /v1/systemone` dkk menjawab lewat `v1_options` bersama — `204` + `GET, POST, OPTIONS`. Oracle: `next.config.mjs` me-rewrite `/v1/*` ke `/api/v1/*`, jadi `/v1/systemone` mendarat di `src/app/api/v1/systemone/route.js` yang preflight-nya `200` + `POST, OPTIONS` + `Access-Control-Allow-Headers: *` + `Allow-Origin: *` (`route.js:6-14`), bukan preflight `/v1` bersama.

| Perbaikan | Berkas | Sitasi |
|---|---|---|
| `options()` dijadikan `pub(crate)` dan dipakai ulang oleh alias `/v1/systemone` | `rust/crates/server/src/routes/systemone.rs:40` | `src/app/api/v1/systemone/route.js:6-14` |
| Mount `/systemone` ganti `v1_options` → `systemone::options` (dengan komentar rewrite) | `rust/crates/server/src/routes/v1.rs:64` | `next.config.mjs` |
| Test regresi preflight pada ketiga prefix | `rust/crates/server/tests/v1_extra_routes.rs` (`systemone_preflight_matches_its_own_route`) | idem |

**Bukti live** (fixture `DATA_DIR=$HOME/5router-e2e-test`, `PORT=60607`): `OPTIONS /v1/systemone`, `/api/v1/systemone`, `/v1/v1/systemone` → `200` + `access-control-allow-methods: POST, OPTIONS` + `access-control-allow-headers: *`; `/v1/chat/completions` tetap `204` (tanpa regresi).

**Tidak terverifikasi:** jalur sukses `POST /v1/systemone` end-to-end (fixture tidak punya kredensial/endpoint systemone; login fixture beda sandi, reset butuh CLI token). Unit test `routes::systemone::tests::*` 5/5 + `v1_extra_routes` 16/16 lulus, clippy bersih pada file yang diubah.

**Catatan kode (belum diubah):** `custom_upstream_model_id` (`systemone.rs:557`) membaca `id`/`alias`/`uiAlias`/`aliases` dari config transport, yang tidak membawa field itu (dan `v1m`/`nace` tanpa transport sama sekali). Oracle membacanya dari entry registry (`systemone.js:42-58`). **Himpunan alias yang diterima tetap identik** karena `aliases.rs` memetakan id→alias; yang berbeda hanya jalur kodenya. Pola sama ada di `stt.rs`. Tidak diperbaiki karena hasil perilakunya sama.

### 4h. `/dashboard/proxy-pools` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`. Halaman: `src/app/(dashboard)/dashboard/proxy-pools/page.js`; backend: `src/app/api/proxy-pools/*` (+ `[id]/test`, deploy routes) + `src/lib/db/repos/proxyPoolsRepo.js` + `src/shared/utils/proxyPoolSelection.js`.

**CRUD & test sudah identik** (diff bersih / perilaku cocok): `GET /api/proxy-pools` (filter `isActive`, `includeUsage` → `boundConnectionCount`), `POST` (`normalizeProxyPoolInput`: name/proxyUrl wajib, type whitelist `http/vercel/cloudflare/deno/netlify`, default `isActive:true`), `GET/PUT /[id]` (404, partial update, `Name is required`/`Proxy URL is required`), `DELETE /[id]` (409 `"Proxy pool is currently in use"` + `boundConnectionCount`), `POST /[id]/test` (relay vs proxy, update `testStatus`/`lastTestedAt`/`lastError`/`isActive`, response `{ok,status,statusText,error,elapsedMs,testedAt}`). `proxyPoolSelection.js` byte-identik.

**Divergensi nyata:**

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | **Semua 4 deploy relay selalu 400.** Frontend mengirim `vercelToken`/`denoToken`/`netlifyToken`/`apiToken` (page.js:46-49), Rust membaca `token` → selalu kosong → `"<vendor> API token is required"`. | Nama field body tidak cocok. | `deploy_*` kini membaca `vercelToken`/`denoToken`/`netlifyToken`/`apiToken` (`vercel-deploy/route.js:63`, `deno-deploy/route.js:50`, `netlify-deploy/route.js:30`, `cloudflare-deploy/route.js`). Guard test `deploy_forms_use_the_dashboard_field_names`. |
| Kritis | Vercel deploy memakai 1 file (`index.js`) + tak mem-poll; oracle deploy 3 file (`api/relay.js`, `package.json`, `vercel.json`), PATCH `ssoProtection:null`, poll `readyState==READY`. | Port awal disederhanakan. | `deploy_vercel` ditulis ulang persis `vercel-deploy/route.js:60-130` + `pollDeployment`. |
| Kritis | Deno deploy memakai endpoint lama `dash.deno.com/api/projects/{p}/deployments`; oracle memakai Deno Deploy v2 (`/apps` → `/apps/{id}/deploy` → poll `/revisions/{id}`), cleanup app saat gagal, 409 nama duplikat. | Endpoint usang. | `deploy_deno` ditulis ulang persis `deno-deploy/route.js:57-165`. |
| Kritis | Netlify deploy hanya buat site + URL polos; oracle melakukan **digest deploy** (create deploy dgn SHA1/SHA256, upload `index.html` + zip function via `required`/`required_functions`, poll `state=="ready"`, 422→409). | Port hanya site creation. | `deploy_netlify` ditulis ulang memakai `relay.rs` helper (`relay_function_zip`, `index_file`, `sanitize_site_name`) persis `netlify-deploy/route.js:32-140`. |
| Kritis | Cloudflare deploy membaca `token`/`workerName`, upload `application/javascript` mentah, URL subdomain dikarang; oracle upload multipart metadata (`cloudflare_worker_upload`), enable subdomain, fetch `workers/subdomain`, error `err.errors[0].message`. | Field & alur salah. | `deploy_cloudflare` ditulis ulang persis `cloudflare-deploy/route.js:78-140`. |
| Sedang | Panel Vercel/Cloudflare di halaman memakai `bg-blue` untuk **keduanya**; oracle: Vercel=biru, Cloudflare=oranye. | Warna salah migrasi. | `page.js`: Cloudflare → `bg-orange-500/5 border-orange-500/10` + ikon `cloud` oranye; Vercel tetap biru (oracle page.js:909 vs 957). |

**Bukti live** (fixture terisolasi `DATA_DIR=/tmp/pp-e2e`, port 60611):

| Uji | Hasil |
|---|---|
| Deploy tanpa token (4 vendor) | `400` + pesan persis oracle (`Vercel API token is required`, `Cloudflare Account ID and API Token are required`, `Organization domain is required`, `Netlify API token is required`) |
| Deploy **dengan field dashboard** + token dummy | Semua 4 lolos guard dan sampai ke vendor: vercel `403 Not authorized`, cloudflare `404` (account id dummy), deno `401 INVALID_TOKEN` (dari API v2 `/apps`), netlify `401 Access Denied`. Sebelum fix semuanya berhenti di `400 "token required"` |
| CRUD | create `201` (shape lengkap), `Name is required`/`Proxy URL is required` `400`, list `includeUsage` → `boundConnectionCount`, get `200`, put `200`, put kosong `400`, get hilang `404`, delete `200 {"success":true}` |
| Delete pool terikat | `409 {"error":"Proxy pool is currently in use","boundConnectionCount":1}` |
| `POST /[id]/test` (proxy mati) | `200 {"ok":false,...}` + state tersimpan |

Gate akhir: `cargo check -p server` 0 error, `cargo fmt --all --check` bersih, clippy lib 0 error, `cargo test --workspace --lib` 481 lulus (termasuk 4 `routes::proxy_pools::tests`).

**Tidak terverifikasi:** deploy sukses end-to-end (butuh token vendor asli); yang dibuktikan adalah guard, field body, dan tercapainya vendor — bukan deploy yang berhasil.

### 4i. `/dashboard/media-providers/web` — parity terhadap 9Router (Web Search + Web Fetch)

Oracle = `git show d05966e8^:<path>`. Halaman: `src/app/(dashboard)/dashboard/media-providers/web/{page.js,WebSearchPageContent.js,WebFetchPageContent.js}`; route: `src/app/api/search/route.js` + `src/app/api/web/fetch/route.js` → `src/sse/handlers/{search,fetch}.js` → `open-sse/handlers/search/{index,callers,normalizers,chatSearch}.js` + `open-sse/handlers/fetch/index.js`.

**SPA: 0 divergensi** selain migrasi `@/router` + `<Icon>` (bukan perilaku). Kedua lane membaca himpunan provider yang sama dengan oracle: 22 `webSearch` (13 dedicated + 9 `searchViaChat`) dan 6 `webFetch` (`ollama`, `exa`, `firecrawl`, `jina-reader`, `tavily`, `tinyfish`).

**Divergensi backend yang diperbaiki:**

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | `/v1/search` hanya **proxy mentah** ke satu endpoint: tanpa combo, tanpa fallback akun, tanpa `searchViaChat`, tanpa normalisasi hasil. | Route belum di-port. | `routes/search.rs` + `search/{callers,normalizers,chat_search}.rs` menulis ulang persis `search.js:handleSearch` + `open-sse/handlers/search/*`. |
| Kritis | Combo di `/v1/search` dan `/v1/web/fetch` tidak jalan. | Tidak ada driver. | `routes/combo_run.rs` = `handleComboChat` (`combo.js`): urutan `order_members`, gate `isZeroContentResponse` pada seat JSON 2xx non-final, `checkFallbackError` → `shouldFallback`/`requestScoped`/`cooldownMs`, tidur ≤5000 ms hanya 502–504, `allDisabled`→503, `earliestRetryAfter`→`unavailableResponse`, fallback `{error:{message}}`. |
| Kritis | `searchConfig`/`searchViaChat`/`fetchConfig` dibaca dari tabel transport (`PROVIDERS`), sehingga `noAuth` searxng hilang. | Tabel salah. | Kedua route kini memakai `provider_registry::ui::ai_provider` (= `AI_PROVIDERS`, `fetch.js:124`, `search.js`); no-auth juga menerima `searchConfig.authType == "none"` (`searxng`). |
| Kritis | `/v1/web/fetch` tanpa fallback akun, tanpa lock capability, pesan SSRF generik `"URL not allowed"`. | Port awal disederhanakan. | `fetch_route.rs` ditulis ulang persis `fetch.js:119-238`: lock `webfetch:{id}` (`fetch.js:171`), `credentialFallback`, `markAccountUnavailable`/`clearAccountError` ber-lock, akhir `lastStatus||502`, dan pesan guard sendiri (`ssrfGuard.js:165,175,192`). |
| Kritis | Search: `credentialFallback` (ollama-search→ollama) tidak ada; lock tidak di-scope `websearch:{id}`. | Port awal disederhanakan. | `search.rs`: `credentialFallback` (`search.js:161`), lock `websearch:{id}` (`search.js:167`), `markAccountUnavailable` memakai provider kredensial, `clearAccountError` tanpa lock seperti oracle. |
| Sedang | Chat-search: body `minimax` memakai bentuk `/v1/responses`; `perplexity-agent` tidak membaca `item.results[]`; `toResult` mengisi empat field `metadata` null. | Salah port. | `minimax` → `{model,messages,tools:[{type:"web_search"}]}` (`chatSearch.js:291`); `perplexity_agent_answer` menambah `results[]` (`chatSearch.js:396`); `metadata: {}` (`chatSearch.js:34`). Antigravity token dibaca dari objek terbungkus `{response:{…}}` (`chatSearch.js:164`). |
| Kecil | `sanitize_query` memakai `trim()` sebelum `split_whitespace()`; `BuiltRequest` tak `Debug` (test `unwrap_err` gagal). | — | Dua perbaikan clippy/test. `ponytail:` NFKC tetap dilewati (tak ada crate normalisasi Unicode); catatan upgrade ada di kode. |

**Bukti live** (`DATA_DIR=~/5router-e2e-test`, `PORT=60609`, binary `rust/target/debug/server`, db salinan fixture):

| Kasus | Hasil |
|---|---|
| `/v1/web/fetch` bad JSON / missing url / missing provider | 400 `Invalid JSON body` / `Missing required field: url` / `… provider (or model)` |
| URL `nope` | 400 `Invalid URL format` |
| `http://localhost/x` | 400 `Blocked URL: internal host` |
| `http://localtest.me/x` (DNS→127.0.0.1) | 400 `Blocked URL: hostname resolves to an internal host` |
| provider tak dikenal / tanpa `fetchConfig` | 400 `Unknown provider: nope` / `Provider serper does not support web fetch` |
| `jina-reader` tanpa akun, lewat `model` maupun `provider` | 400 `No credentials for provider: jina-reader` |
| `OPTIONS /v1/web/fetch` | 200 (CORS) |
| `/v1/search` query kosong / spasi | 400 `Missing required field: query` |
| `/v1/search` provider tak dikenal / tanpa lane | 400 `Unknown provider: nope` / `Provider deepseek does not support web search` |
| `/v1/search` `searxng` (no-auth sungguhan) | 502 `searxng error: … http://localhost:8888/search` — upstream dicoba, bukan ditolak kredensial |

Unit test: `routes::search::*` 29/29 (termasuk `every_web_search_provider_dispatches` — 22 provider, `every_search_via_chat_provider_has_a_config` — 8, `sanitize_query_rejects_control_chars`, `core_body_drops_unknown_keys`), `routes::fetch_route::tests::every_web_fetch_provider_has_a_fetch_config` (6 provider + serper ditolak), `routes::combo_run::tests::empty_choices_are_zero_content`.

### 4i-2. `/dashboard/media-providers/webSearch/(semua provider)` — audit detail 22 provider

Oracle = `git show d05966e8^:<path>`. Halaman detail: `web/src/app/(dashboard)/dashboard/media-providers/[kind]/[id]/page.js` (bersama `components/{exampleShared,GenericExampleCard}.js` + `shared/components/ProviderInfoCard.js`); runtime = `src/sse/handlers/search.js` → `open-sse/handlers/search/{index,callers,normalizers,chatSearch}.js` + `src/shared/utils/ssrfGuard.js:fetchPublic`.

**SPA: 0 divergensi perilaku.** Ke-22 file registry (`web/src/lib/spa-data/providers/registry/<id>.js` vs `open-sse/providers/registry/<id>.js`) **byte-identik** (diff 0 baris untuk searxng, glm, brave-search, exa, google-pse, linkup, ollama-search, searchapi, serper, tavily, youcom, xquik, tinyfish, gemini, antigravity, kimi, xai, minimax, openai, perplexity, perplexity-agent, vercel-ai-gateway). `page.js`, `exampleShared.js`, `GenericExampleCard.js`, `ProviderInfoCard.js` hanya berbeda pada migrasi `next/*` → `@/router/*` dan `<span class="material-symbols-outlined">` → `<Icon name=…>` (bukan perilaku). Detail page menyembunyikan `ModelsCard` untuk `kind === "webSearch"` dan meneruskan `searchConfig || {mode:"chat-completions",…searchViaChat}` ke `ProviderInfoCard` — sama dengan oracle.

**Divergensi backend yang diperbaiki** (semua di `rust/crates/server/src/routes/`):

| Sebelum | Oracle | Sesudah |
|---|---|---|
| Normalizer memakai `.get("a").or_else(|| .get("b"))` — kebenaran **ada/tidaknya** field, bukan truthiness; `""` menang atas fallback. | `a \|\| b` (`normalizers.js`) — string kosong **kalah**. | Helper `first_truthy` / `or_empty` / `or_str` (`search/normalizers.rs`) memakai `db_repos::js_truthy`, diterapkan di linkup (`name\|\|title`, `content\|\|snippet`, `type\|\|"web"`, `image_url\|\|imageUrl`), searxng (`content\|\|snippet`, `publishedDate\|\|published_date`, `engines.join(", ")\|\|engine\|\|category`, `thumbnail\|\|img_src`), serper (`snippet\|\|description`), brave (`page_age\|\|age`, `meta_url.favicon\|\|favicon`), searchapi (`snippet\|\|description`, `date\|\|published_at`), ollama-search (`content\|\|snippet`), glm (`link\|\|url`, `publish_date\|\|published_at`), exa (highlight kosong → `text.slice(0,300)`), google-pse (gambar bersarang). |
| `container?.totalCount \|\| null` dipetakan sebagai `Option::or` — `0` hilang. | `??` — nullish, `0` bertahan. | brave: `container.get("totalCount").cloned().unwrap_or(Value::Null)`. |
| `total_results` string diparse `trim().parse::<f64>()` — `""` → `None`. | `Number(x)` — `""` → `0`, `" 7 "` → `7`. | `db_repos::js_number`. |
| `expandSegment` menghitung `startIndex/endIndex` dalam `char`/byte; `4.5` diterima. | `slice`/`length` = **UTF-16 unit**; `Number.isInteger(x)` menolak `4.5`. | `search/chat_search.rs` memakai `utils_core::utf16::{len,unit_to_byte}` + `f.fract() == 0.0`; konstanta `AG_CONTEXT_BEFORE=150`, `AG_CONTEXT_AFTER=250`. |
| Nilai header upstream dikirim apa adanya; response error dipotong `chars().take(200)`. | `sanitizeHeaders` buang byte >0xFF lalu `trim()` (`search/index.js:29`); `errText.slice(0, 200)` = UTF-16. | `search.rs:send_request` menyaring `c as u32 <= 0xFF` + `trim`; `truncate` kini UTF-16 (`search/index.js:108-109`) + test `truncate_counts_utf16_units`. |
| Redirect upstream diikuti reqwest otomatis **tanpa** cek SSRF per-hop; URL awal tidak divalidasi. | `fetchPublic` (`ssrfGuard.js:202`) memvalidasi URL awal **dan tiap hop**, maksimum 5 redirect. | `search.rs:send_request` — pre-flight `assert_resolved`, loop manual, `assert_resolved` per hop, `"Blocked URL: too many redirects"` di hop ke-5, deadline global `GLOBAL_TIMEOUT_MS=15000`. |
| `api.Key || accessToken` diperiksa lewat `.or_else` (string kosong menang). | `credentials?.apiKey \|\| credentials?.accessToken \|\| undefined` (`search/index.js:69`). | `["apiKey","accessToken"].into_iter().find_map(|k| c.get(k).filter(\|v\| js_truthy(v)))` di dua tempat. |
| Token chain `fetch_route`/`fetch.rs` sama masalahnya. | `fetch/index.js:113` `apiKey \|\| key \|\| token`. | `["apiKey","key","token"].find_map(...)`; header fetch juga lewat `sanitizeHeaders` (`fetch/index.js:27`). |
| `content.length` dan `max_characters` dihitung `char`/byte. | `fetch/index.js:60` — `text.length` = UTF-16; `truncate` memotong per unit. | `fetch.rs`: `"length": utils_core::utf16::len(text)`, `truncate` per unit UTF-16. |

**Verifikasi sudah benar (tanpa perubahan):** envelope `{provider,query,results,answer,usage{queries_used,search_cost_usd[,provider_credits_used]},[pagination],metrics{response_time_ms,upstream_latency_ms,total_results_available},errors:[]}`; `maxResults = Math.min(body.max_results || default \|\| 5, maxMaxResults \|\| 100)`; `searchType = body.search_type \|\| searchTypes[0] \|\| "web"`; `NON_RETRIABLE={400,401,403,404}`; `GLOBAL_TIMEOUT_MS=15000`/`REQUEST_TIMEOUT_MS=15000`; tinyfish `pageOffset = offset % 10`; `CONTROL_CHAR_RE=/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]/`; `sanitizeQuery` NFKC + `replace(/\s+/g," ")` (NFKC sengaja dilewati Rust, dicatat `ponytail:`, karena `unicode-normalization` belum dipakai crate ini); lock `websearch:{id}`; `credentialFallback`; 9 chat adapter (`minimax` body `/v1/responses`, `perplexity-agent` `results[]`, antigravity `{response:{…}}`, `metadata: {}`); 13 builder dedicated (`callers.rs`).

**Tidak terverifikasi:** panggilan upstream nyata ke 13 search API + 9 chat-search (butuh kredensial asli per provider). Yang dibuktikan: target URL, header, body, dan bentuk respons lewat oracle-cited unit test + `every_web_search_provider_dispatches` (22 provider).

### 4i-3. `/dashboard/media-providers/webFetch/(semua provider)` — audit detail 6 provider

Oracle = `git show d05966e8^:<path>`. Halaman: `web/src/app/(dashboard)/dashboard/media-providers/web/page.js` (kartu lane) + `.../[kind]/[id]/page.js` (detail); runtime = `src/sse/handlers/fetch.js` → `open-sse/handlers/fetch/index.js` + `open-sse/utils/error.js` (`buildErrorBody`) ← `open-sse/config/errorConfig.js`; guard = `src/shared/utils/ssrfGuard.js`.

**SPA: 0 divergensi perilaku.** Keenam file registry (`web/src/lib/spa-data/providers/registry/{ollama,exa,firecrawl,jina-reader,tavily,tinyfish}.js` vs `open-sse/providers/registry/<id>.js`) **byte-identik** (diff 0), termasuk `fetchConfig`:

| id | baseUrl | format | maxChars | timeoutMs | costPerQuery |
|---|---|---|---|---|---|
| `ollama` | `https://ollama.com/api/web_fetch` | markdown | 200000 | 30000 | — |
| `exa` | `https://api.exa.ai/contents` | text, markdown | 100000 | 15000 | 0.001 |
| `firecrawl` | `https://api.firecrawl.dev/v1/scrape` | markdown, html, text | 200000 | — (15000 default) | 0.002 |
| `jina-reader` | `https://r.jina.ai` | markdown, text, html | 200000 | — (15000 default) | 0 |
| `tavily` | `https://api.tavily.com/extract` | markdown, text | 100000 | 15000 | 0.008 |
| `tinyfish` | `https://api.fetch.tinyfish.ai` | markdown, html | 100000 | 150000 | 0 |

`page.js`, `[kind]/[id]/page.js`, `components/{exampleShared,GenericExampleCard}.js`, `shared/components/ProviderInfoCard.js`, `shared/constants/providers.js` hanya berbeda pada migrasi `next/*` → `@/router/*` dan `<span class="material-symbols-outlined">` → `<Icon name=…>` (bukan perilaku). Detail page menyembunyikan `ModelsCard` untuk `kind === "webFetch"` dan meneruskan `fetchConfig` ke `ProviderInfoCard`, sama dengan oracle.

**Divergensi backend yang diperbaiki** (semua di `rust/crates/server/src/routes/{fetch,fetch_route,search}.rs`):

| # | Sebelum | Oracle | Sesudah |
|---|---|---|---|
| 1 | `fetch::error_response` mengunci `type:"invalid_request_error"` dan tidak punya `code` untuk semua status → error 502 keluar sebagai `invalid_request_error`. | `buildErrorBody` memetakan per status (`open-sse/utils/error.js:11-29`, tabel `ERROR_TYPES` di `errorConfig.js`), fallback `>=500 → server_error/internal_server_error`. | `error_response` memakai `error_core::build_error_body` (sudah memetakan `config_core::error_type` + `default_error_message`). Berlaku untuk seluruh pemanggil di `fetch_route.rs`. |
| 2 | `run_firecrawl`/`run_tavily`/`run_exa`: `.and_then(Value::as_str).unwrap_or("<X> error")` — string kosong menang dan sufiks status hilang. | `json?.error \|\| \`<X> error: ${status}\`` (`fetch/index.js:196,257,287`) — empty string falsy, non-string dikoersi seperti template literal. | Helper `js_coerce` + `error_or_status`; hasil `"Firecrawl error: 502 Bad Gateway"`. |
| 3 | `run_jina` memotong `body.chars().take(500)` — per `char`, bukan UTF-16. | `body?.slice(0, 500)` (`fetch/index.js:228`) — UTF-16 unit. | `error_or_truncated` pakai `utils_core::utf16::{len,unit_to_byte}`. |
| 4 | `run_ollama`: rantai `error`/`message` lewat `and_then(as_str)` (string kosong menang) dan potongan `chars().take(500)`. | `json?.error \|\| json?.message \|\| responseText?.slice(0, 500) \|\| \`Ollama error: ${status}\`` (`fetch/index.js:325-330`). | Rantai `["error","message"]` dengan `js_coerce` + filter non-empty, lalu `error_or_truncated`. |
| 5 | `run_tinyfish` melompat langsung ke `errors[0]`; respons HTTP error tanpa `errors[]` menghasilkan `"TinyFish returned no extractable content"`. | `if (!r.res.ok) return {status: r.res.status, error: json?.error?.message \|\| \`TinyFish error: ${status}\`}` **sebelum** `errors[0]` (`fetch/index.js:163`). | Cabang `!status.is_success()` ditambahkan di depan, `error.message` dikoersi + filter non-empty; `failure.error \|\| "unknown error"` juga pakai truthiness. |
| 6 | `read_json_or_text` punya fallback ekstra: 2xx dengan `content-type` non-JSON tetap dicoba `serde_json::from_str`, dan param `status` tak dipakai untuk CT. | `readJsonOrText` (`fetch/index.js:74`) hanya JSON bila `content-type` memuat `application/json`; selain itu selalu teks. `try_fetch` juga membuang header, jadi CT tak pernah dibaca. | Signature jadi `read_json_or_text(headers, body)`; `try_fetch` menamai header yang dikembalikan dan kelima runner meneruskannya. Tanpa fallback ekstra. |
| 7 | `parse_jina_title`: `strip_prefix("Title:")` menerima `""` (baris `Title:` kosong) dan berhenti di situ. | `/^\s*Title:\s*(.+)$/mi` (`fetch/index.js:54`) butuh ≥1 karakter, jadi jatuh ke cabang `# heading`. | `.filter(\|v\| !v.is_empty())` pada cabang `Title:` + unit test. |
| 8 | `max_characters` dibaca `Value::as_u64` — angka pecahan/string diabaikan, sedangkan JS `slice(0, 4.5)` memotong ke 4 dan `"10"` tetap dipakai. | `truncate(text, maxCharacters)` (`fetch/index.js:46-50`): `!max \|\| max <= 0` → tanpa potong. | `fetch::js_max_chars` (`as_f64` atau parse string, buang `<= 0`, `trunc`). |
| 9 | `provider_input = body.provider \|\| body.model` diperiksa lewat `.or_else` (keberadaan field, bukan truthiness) → `{"provider":""}` menahan `model`. `format` hanya `Value::as_str`, jadi `format:5` dianggap tak ada. | `body.provider \|\| body.model` (`fetch.js:36`); `format \|\| DEFAULT_FORMAT` (`fetch/index.js:102`) lalu dibandingkan `formats.includes(fmt)`. | `provider`/`model` lewat `db_repos::js_truthy`; `format` dikoersi `js_coerce` setelah truthiness. |
| 10 | `/v1/search` membungkus SSRF/kegagalan jaringan menjadi 502 dengan pesan polos `"Blocked URL: internal host"` — berbeda dari oracle yang melemparnya dari dalam `try`, sehingga catch menambahkan `<provider> error: `. | `search/index.js:140-143` → `\`${provider.id} error: ${err.message}\`` / `\`${provider.id} timeout: ${err.message}\``. | `search.rs::send_request` mem-format ketiga jalur (pre-flight, per-hop, timeout) dengan prefix provider; `too many redirects` juga. |

**Verifikasi sudah benar (tanpa perubahan):** envelope `buildData` (`provider,url,title,content{format,text,length=UTF-16},metadata,usage{fetch_cost_usd ?? null},metrics` + `links` hanya bila array) — `fetch/index.js:60-72`; `title \|\| null`; `truncate` UTF-16; `sanitizeHeaders` (>0xFF dibuang + `trim`) — `fetch/index.js:27`; `DEFAULT_TIMEOUT_MS=15000`, `DEFAULT_FORMAT="markdown"`; `apiKey \|\| key \|\| token` dengan truthiness — `fetch/index.js:113`; `costPerQuery ?? null`; validasi `formats` + pesan `Unsupported format for <p>. Supported: …`; dispatch 6 provider + `Unsupported provider:` ; lock `webfetch:{id}` (`fetch.js:171`); `clearAccountError` saat sukses; `markAccountUnavailable`/`shouldFallback`/`lastStatus||502` di akhir; `unavailableResponse` untuk `allRateLimited`; combo via `run_combo`; pre-flight SSRF async sebelum request (`assertPublicUrlResolved`).

**Bukti live** (`DATA_DIR=~/5router-e2e-test`, `PORT=60607`, binary debug baru, key `E2E Test Key`):

| Kasus | Hasil |
|---|---|
| bad JSON | 400 `Invalid JSON body` / `invalid_request_error` / `bad_request` |
| missing provider | 400 `Missing required field: provider (or model)` |
| missing url / url `""` / url `5` | 400 `Missing required field: url` |
| `url:"nope"` | 400 `Invalid URL format` |
| `http://localhost/x` | 400 `Blocked URL: internal host` |
| `http://localtest.me/x` | 400 `Blocked URL: hostname resolves to an internal host` |
| provider tak dikenal / tanpa `fetchConfig` | 400 `Unknown provider: nope` / `Provider serper does not support web fetch` |
| `jina-reader` tanpa akun (via `provider` dan via `model`) | 400 `No credentials for provider: jina-reader` |
| `OPTIONS` | 200 (CORS) |
| `/v1/search` searxng (SSRF pre-flight) | 502 `searxng error: Blocked URL: internal host` — sebelum fix `Blocked URL: internal host` tanpa prefix, dengan `type` salah |

Semua body error kini `{"error":{"message","type","code"}}`, mis. 502 → `server_error`/`bad_gateway`, 401 → `authentication_error`/`invalid_api_key`.

Unit test: `routes::fetch::tests::{error_envelope_maps_type_and_code_per_status,error_text_follows_js_truthiness_and_utf16_slice,parse_jina_title_extracts_from_header_and_first_heading,build_data_has_all_contract_fields,build_data_nulls_an_absent_title_and_counts_utf16,truncate_respects_max_characters}`, `routes::fetch_route::tests::every_web_fetch_provider_has_a_fetch_config` (6 provider + serper ditolak).

**Tidak terverifikasi:** panggilan upstream nyata ke keenam layanan fetch (butuh kredensial asli); yang dibuktikan adalah target URL, header, body, envelope, dan klasifikasi error lewat unit test + live pre-flight.

### 4i. `/dashboard/skills` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`. Halaman bersifat statis frontend-only (tanpa API route khusus).

**Hasil: 0 divergensi.** Dibandingkan baris per baris terhadap oracle:

| Permukaan | Hasil |
|---|---|
| `web/src/app/(dashboard)/dashboard/skills/page.js` | Identik oracle selain migrasi `<Icon>` dan contoh prompt `getSkillRawUrl("5router")` |
| `web/src/shared/constants/skills.js` | Identik oracle selain rebrand `decolua/9router` → `keyzakyy-dev/5router` (cocok `git remote`) dan `9router*` → `5router*` (8 entri: entry + chat/image/tts/stt/embeddings/web-search/web-fetch) |
| `skills/*.md` (`5router*` + `README.md`, 10 file) | 0 diff terhadap oracle |
| `Icon.js` pemetaan ikon (`extension`, `hub`, `chat`, `image`, `record_voice_over`, `mic`, `scatter_plot`, `search`, `language`, `content_copy`, `check`, `open_in_new`) | Seluruh 12 ikon terpetakan (tidak ada yang jatuh ke `null`) |
| `Sidebar.js`, `Header.js`, `main.jsx`, `spa_routes.rs` | Link `/dashboard/skills`, judul `"Agent Skills"`, route React + SPA allowlist terdaftar lengkap |

**Bukti live** (fixture terisolasi + `FIVEROUTER_WEB_DIST=web/dist`, port 60612): `npm --prefix web run build` sukses (2.06 s); unauth `GET /dashboard/skills` → `307 /login`; auth → `200` HTML SPA; bundle `/assets/index-*.js` (2.03 MB) terlayani `200` dan memuat string skills (`Agent Skills`, `5router-web-search`). Tidak ada perubahan kode.

### 4j. `/dashboard/console-log` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`: `src/lib/consoleLogBuffer.js`, `src/app/api/translator/console-logs/{route,stream/route}.js`, halaman + `ConsoleLogClient.js`.

**Frontend identik** (diff kosong): `console-log/page.js`, `ConsoleLogClient.js`, `CONSOLE_LOG_CONFIG` (`maxLines:200`), `Header.js` title `"Console Log"`, `Sidebar.js`, `main.jsx`, `spa_routes.rs`. `web/src/router/consoleLogBuffer.js` sengaja shim inaktif (capture ada di server).

**Tiga bug backend diperbaiki:**

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | **Setiap baris log tampil dua kali di panel.** | `ConsoleLogBuffer::flush` meng-emit `Line` **dan** `Lines` untuk batch 1 baris; `ConsoleLogClient.js:45-54` meng-append kedua tipe → duplikat. | `flush()` kini hanya `ConsoleEvent::Lines`; varian `Line` dihapus dari enum (`consoleLogBuffer.js:33` hanya `emit("lines", lines)`). Test `a_single_line_flushes_as_one_batch_event_only` memastikan tepat satu event per flush. |
| Tinggi | Escape ANSI multi-atribut bocor ke panel (`\x1b[1;32m`, `\x1b[38;5;196m`). | `strip_ansi` hanya melajukan `is_ascii_digit()`, sedangkan oracle `/\x1b\[[0-9;]*m/g` juga menerima `;`. | `strip_ansi` menerima digit **dan** `;` (`consoleLogBuffer.js:52`). Test ditambah untuk kedua bentuk. |
| Sedang | Header stream kurang: tidak ada `no-transform`/`keep-alive`/`X-Accel-Buffering: no`, sehingga proxy bisa menahan SSE. | `axum::response::Sse` hanya menyetel `content-type` + `cache-control: no-cache`. | `CONSOLE_LOG_SSE_HEADERS` di `translator.rs` menyetel persis header oracle (`stream/route.js:84-89`), dengan test regresi. |

**Bukti live** (fixture terisolasi, port 60613):
`GET /api/translator/console-logs` → `{"success":true,"logs":[…]}`; stream mengirim `cache-control: no-cache, no-transform`, `connection: keep-alive`, `x-accel-buffering: no`; dua request chat menghasilkan 4 baris unik (bukan 8 — duplikasi hilang); 0 byte `\x1b` lolos; `DELETE` memancarkan event `clear` dan mengosongkan buffer.

Gate akhir: clippy lib 0 error, `cargo fmt --all --check` bersih, `cargo test -p server --lib` 482 lulus (termasuk 7 `services::console_logs::*` + test header baru).

### 4k. `/dashboard/profile` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`: `src/app/(dashboard)/dashboard/profile/page.js` + `/api/settings`, `/api/settings/{database,proxy-test}`, `/api/auth/{oidc,saml}/test`, `/api/version/shutdown`, `src/dashboardGuard.js`.

**Frontend identik** selain rebrand (`urn:9router:sp`→`urn:5router:sp`, `9router-backup-*`→`5router-backup-*`, `~/.9router`→`~/.5router`) dan migrasi `<Icon>`. Endpoint yang dipanggil frontend sama persis (7 route). OIDC/SAML test, `/api/settings/proxy-test`, `/api/version/shutdown` sudah cocok oracle (verified live).

**Empat bug diperbaiki:**

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Kritis | **Export/Import Database dari dashboard selalu 401** — tombol Export/Import di halaman profile tidak pernah berhasil. | `admin.rs` membaca header `x-5r-password`, sedangkan frontend mengirim `x-9r-password` (`profile/page.js:670`) — nama header ikut ter-rebrand di server, tidak di klien. | `password_header()` membaca `x-5r-password` **atau** `x-9r-password` (yang baru menang bila keduanya ada); test `password_header_reads_both_spellings`. |
| Kritis | **Autentikasi CLI launcher selalu gagal** — `x-9r-cli-token` yang dikirim `cli/src/cli/api/client.js:16` tidak dikenali guard, jadi seluruh permintaan CLI (termasuk `settings database`, `models/test`) ditolak. | `auth-core::CLI_TOKEN_HEADER` = `x-5r-cli-token`; oracle `dashboardGuard.js:7` memakai `x-9r-cli-token`. | `LEGACY_CLI_TOKEN_HEADER` ditambah; `decide()` menerima kedua ejaan (`auth-core/src/lib.rs:317`), dengan test `cli_token_header_accepts_both_spellings`. |
| Kritis | **`is_cli_request` membandingkan header dengan `state.peer_token`**, bukan token CLI — bahkan dengan header yang benar, permintaan CLI tetap ditolak (peer_token acak per proses). | Alih-alih `getCliToken()` (`dashboardGuard.js:17`), port awal memakai token loopback. | `is_cli_request` memakai `state.cli_token()` (machine id bersalt `9r-cli-auth`), persis oracle. |
| Sedang | `PATCH /api/settings` mengembalikan `enableRequestLogs`/`enableTranslator`/`hasPassword`; oracle hanya mengembalikan `safeSettings` + `oidcConfigured`. | Satu `settings_payload` dipakai untuk kedua verb. | Respons PATCH kini menyusun `safeSettings` sendiri (`settings/route.js:108` vs GET `:19-28`). |
| Rendah | Card **Observability** berwarna biru; oracle oranye. | Salah warna saat migrasi. | `profile/page.js:1597` → `bg-orange-500/10 text-orange-500` (oracle `:1604`). Vercel/blue cards lain tetap. |

**Bukti live** (fixture terisolasi, port 60614):
`GET /api/settings/database` dengan `x-9r-password` → **200, 2.8 MB** (sebelumnya 401); `x-5r-password` tetap 200; password salah & tanpa header → 401 `Invalid password`. `PATCH /api/settings` → `oidcConfigured: False`, **tanpa** `enableRequestLogs`/`enableTranslator`/`hasPassword`; `GET` tetap punya ketiganya. `proxy-test {}` → 400 `proxyUrl is required`; `not a url` → 400 `Invalid proxy URL: not a url`; `oidc/test {}` → 400 `Issuer URL is required`; `saml/test {}` → 400 `Single Sign-On Service URL (samlEntryPoint) is required` — semuanya sama dengan oracle.

Gate akhir: `cargo test -p auth-core -p server --lib` 29 + 484 lulus, clippy lib 0 error, `cargo fmt --all --check` bersih.

**Sisa parity (dicatat, belum dikerjakan):** oracle `PATCH /api/settings` juga memanggil `resetComboRotation()` saat setting combo berubah, `applyOutboundProxyEnv()` saat outbound proxy berubah, dan `configureQuotaAutoPing()` saat `claude*AutoPing`/`codexAutoPing` berubah (`settings/route.js:60-105`). Di Rust, `ComboState` bahkan dibuat **per-request** (`chat.rs:313`, `tts.rs:161`) sehingga rotasi/sticky combo tidak bertahan antar request; memperbaikinya menyentuh `chat.rs`/`tts.rs`/`combo_run.rs` (sedang dipegang sesi lain), jadi ditunda.

### 4l. `/dashboard/mitm` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`: `mitm/{page,MitmPageClient}.js`, `cli-tools/components/Mitm{ServerCard,ToolCard,LinkCard}.js`, `mitmToolHosts.js`, `api/cli-tools/antigravity-mitm/{route,alias/route}.js`, `src/mitm/{manager,dns/dnsConfig}.js`. (Catatan `CLAUDE.md`: MITM proxy manager/CA/DNS-writer sengaja tidak disertakan di biner Rust → start/toggle menjawab `501 mitm_manager_unavailable`.)

**Frontend sudah identik** selain migrasi `<Icon>`, port default (`20128`→`60606`), dan rebrand (`9Router`→`5Router`, `sk_9router`→`sk_5router`).

**Tiga perbaikan backend di `mitm.rs`:**

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Sedang | `dnsStatus` di `GET /api/cli-tools/antigravity-mitm` selalu `{}` — padahal `MitmPageClient.js:104` membaca `dnsStatus[tool]` per tool, dan user bisa punya entri `/etc/hosts` dari helper/manual. | Port awal hardcode `{}`. | `check_all_dns_status()` kini membaca hosts file (`/etc/hosts` atau `%SystemRoot%\System32\drivers\etc\hosts`) dan mengisi bool per tool untuk 4 tool `TOOL_HOSTS` (`antigravity`, `copilot`, `kiro`, `cursor`), persis `dnsConfig.js:130-141`. Test `dns_status_reports_every_tool_from_the_hosts_text` (parsing multi-host kiro/partial). |
| Sedang | `PUT /api/cli-tools/antigravity-mitm/alias` selalu 403 bahkan bila hosts tool terpasang. | Handler hanya stub 403 tanpa mengecek hosts file atau menulis `mitm_alias`. | Membaca `check_all_dns_status()[tool]`; bila `true`, mem-filter nilai non-kosong & menyimpan via `db_repos::alias::set_mitm_alias_all` (`alias/route.js:33-50`). |
| Rendah | `is_sudo_password_required()` salah di environment tanpa `sudo` (mis. kontainer minimal). | Hanya mengecek `!is_win() && !is_admin()`, tanpa mengecek `command -v sudo` / `sudo -n true`. | Tambah `is_sudo_available()` & `can_run_sudo_without_password()` (`dnsConfig.js:40-64`). |

**Bukti live** (fixture terisolasi, port 60615):
`GET /api/cli-tools/antigravity-mitm` → `dnsStatus: {"antigravity":false,"copilot":false,"kiro":false,"cursor":false}` dari `/etc/hosts` nyata; `POST` missing apiKey/sudo/bad URL → `400`, valid → `501 mitm_manager_unavailable`; `PATCH` missing/bad action → `400`, valid → `501`; `DELETE` no sudo → `400`, with sudo → `200 {success:true,running:false}`; `GET /alias` → `200 {aliases:{}}`; `PUT /alias` missing mappings → `400`, DNS disabled → `403`.

Gate akhir: `cargo test -p server --lib` 489 lulus (3 `routes::mitm::tests`), clippy lib 0 error, `cargo fmt --all --check` bersih.

**Tidak terverifikasi live:** `PUT /alias` sukses 200 saat DNS aktif (tidak mengubah `/etc/hosts` sistem); jalur tersebut diverifikasi via unit test `alias_write_is_gated_on_the_tools_dns_state` + `db_repos::alias::tests`. Start/stop/DNS-write tetap `501 mitm_manager_unavailable` sesuai `CLAUDE.md`.

### 4m. `/dashboard/providers/new` — parity terhadap 9Router

Oracle = `git show d05966e8^:<path>`: `src/app/(dashboard)/dashboard/providers/new/page.js` + `POST /api/providers` (`src/app/api/providers/route.js:83-210`).

**Halaman identik** (diff kosong selain migrasi `<Icon>`/router): form (`provider`, `authMethod`, `apiKey`, `displayName`, `isActive`), validasi klien (`Please select a provider`, `API Key is required`), `providerOptions` dari `AI_PROVIDERS`, `authMethodOptions` dari `AUTH_METHODS`, redirect ke `/dashboard/providers` saat `response.ok`, pesan error `data.error || "Failed to create provider"`. Seluruh 56 ikon provider terpetakan di `Icon.js`; `AUTH_METHODS`/`AI_PROVIDERS` byte-identik oracle (hanya `config.js` yang berbeda pada rebrand + `appPort` 60606).

**Satu perbaikan backend** di `providers.rs::create`:

| Prioritas | Deskripsi | Akar masalah | Perbaikan (sitasi oracle) |
|---|---|---|---|
| Sedang | Provider dengan `apiKeyOptionalWith` (bedrock/bedrock-xai → `profile`) menerima nilai **falsy** (`0`, `false`, `""`) sebagai pengganti API key, sehingga request tanpa kredensial berakhir `201`. | Port awal memakai `!is_null && != ""` alih-alih truthiness JS. | `has_substitute` memakai `db_repos::js_truthy`, persis `!!(apiKeySubstitute && body.providerSpecificData?.[apiKeySubstitute])` (`route.js:120-123`). Test `api_key_substitute_follows_js_truthiness`. |

**Bukti live** (fixture terisolasi, port 60616), payload persis halaman:
`POST /api/providers {provider:"openai",authMethod:"api_key",apiKey:"sk-dummy",displayName:"New Page Test",isActive:true}` → **201** `{connection:{…,testStatus:"unknown"}}`; duplikat → **409** `{error:"A connection named … already exists…",code:"PROVIDER_NAME_CONFLICT",existingId,existingName}`; provider tak dikenal → 400 `Invalid provider`; tanpa API key → 400 `API Key is required`; `ollama-local` tanpa key → 201.

Gate akhir: `cargo test -p server --lib` 490 lulus, clippy lib 0 error, `cargo fmt --all --check` bersih.

## 5. Hasil test/build/lint/format

| Perintah | Hasil |
|---|---|
| `cargo check -p server --offline` (akhir sesi systemone) | ✅ Pass, exit 0 |
| `cargo test -p server --offline --lib systemone` | ✅ 5/5 lulus |
| `rustfmt --edition 2021 --check` (`systemone.rs`, `v1.rs`) | ✅ Pass |
| `cargo clippy -p server --all-targets --offline -- -D warnings` | ❌ Gagal hanya di `routes/stt/{adapters,multipart}.rs` (pekerjaan sesi lain; 17 temuan), file systemone bersih |
| `cargo check -p server` | ⚠️ Sebagian: 5 error di `routes/stt/*` + `routes/media_v1.rs` (pekerjaan sesi lain yang masih berjalan), **bukan** file video. `cargo check` disaring untuk `videos.rs`/`video_executor.rs`/`video_adapters.rs` → 0 error. |
| `rustfmt --edition 2021 --check` (`videos.rs`, `video_executor.rs`) | ✅ Pass |
| `cargo test -p server --offline --lib video` | ⏭️ Tidak dapat dijalankan: crate `server` gagal di-compile karena error sesi lain di atas (bukan kegagalan test video) |
| `rustfmt --edition 2021 --check` (semua file sesi image) | ✅ Pass (format bersih; `cargo fmt --all -- --check` menampilkan diff pada perubahan luar sesi di `media.rs`) |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` | ✅ Pass sebelum perubahan luar sesi di `media.rs`; setelahnya gagal hanya pada `media.rs:812` (`tabs_in_doc_comments` di kode luar sesi) |
| `cargo test --offline -p server --features test-hooks --test route_parity` | ✅ Pass 3/3 |
| `cargo test --offline -p server --features test-hooks --test v1_extra_routes` | ✅ Pass 15/15 (termasuk `image_slug_lists_connected_image_models_only`) |
| `cargo fmt --all -- --check` (akhir sesi web) | ✅ Pass |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` (akhir sesi web) | ✅ Pass, 0 warning |
| `cargo test --workspace --offline` (akhir sesi web) | ✅ Pass, 0 failed (termasuk `routes::search` 29/29, `routes::fetch_route` 1/1, `routes::combo_run` 1/1) |
| `cargo test --workspace --offline` | ✅ Pass (semua test workspace lulus, 0 failed; termasuk 12 test `codex_image`, 5 test `antigravity_image`, 8 test `media_v1`, 5 test `admin`) |
| `cargo fmt --all -- --check` (akhir sesi webSearch provider) | ✅ Pass |
| `cargo clippy -p server --all-targets --offline -- -D warnings` (akhir sesi webSearch provider) | ✅ Pass, 0 warning |
| `cargo test -p server --offline` (akhir sesi webSearch provider) | ✅ Pass, **487** lulus, 0 failed |
| `npm --prefix web run build` | ⏭️ Tidak perlu dijalankan ulang (0 file di `web/` diubah; SPA sudah parity) |
| `cargo fmt --all -- --check` (akhir sesi webFetch provider) | ✅ Pass |
| `cargo clippy --workspace --all-targets --offline -- -D warnings` (akhir sesi webFetch provider) | ✅ Pass, 0 warning |
| `cargo test -p server --offline` (akhir sesi webFetch provider) | ✅ Pass, **492** lulus, 0 failed |

## 6. Sisa perbedaan parity

_File `media.rs` termodifikasi oleh pengguna secara bersamaan (dari awal sesi, `git status` 169 file `M`); semua hasil di bawah hanya berlaku untuk file yang disentuh sesi image._

1. **Model `oc` (OpenCode)**: 5Router=15 vs 9Router=16 (selisih 1 model karena perbedaan snapshot/live catalog OpenCode Zen). 15 prefix lainnya (ag, mmmm, fpko, memew, arsi, cleve, rv, radium, incep, zaro, dahl, vella, 100, agnes, mmf) identik.
2. **Versi produk**: 5Router `0.1.2` vs 9Router `0.5.123` (versi produk berbeda).
3. **embedding, provider registry**: oracle punya 3 file registry non-embedding tambahan (`devin-cli`, `trae`, `windsurf`); himpunan provider `embedding` sendiri identik (15 file).
4. **cli-tools, `opencode` DELETE**: oracle membedakan provider legacy `9router` dan provider aktif; 5Router menghapus kunci aktif (`5router`) lalu fallback ke `9router`. Untuk data yang hanya berisi kunci aktif hasilnya identik. `model` aktif selalu di-repoint ke `5router/<sisa pertama>` (oracle menulis prefix legacy) — ini sengaja, sesuai kontrak rebrand.
5. **Media — lane chat juga tidak membaca `copilotToken`**: `executor-core::apply_auth` / `build_headers` masih memakai `accessToken` saja untuk provider `github`, dan tidak ada shim `GithubExecutor`. Ini di luar lingkup halaman embedding (ADR-150 mencatat pemilihan lane generik itu sengaja); konsekuensinya chat ke `api.githubcopilot.com` untuk koneksi Copilot belum diperbaiki di sesi ini.

## 7. Langkah tidak dapat dilakukan & penyebab

- **Pengujian UI/visual** — pada sesi image, browser headless tersedia dan dipakai (`preview_snapshot` dll); uji klik penuh (menjalankan generate ke upstream) tidak dilakukan karena tidak ada kredensial `codex`/`antigravity` berhak (free-plan sengaja ditolak) di fixture, dan tidak boleh menyentuh data produksi.
- **Perbandingan SSE streaming dengan provider upstream yang sama** — tidak dapat diinjek ke 9Router produksi tanpa risiko; SSE `codex` diverifikasi dengan mock TCP stream (unit test), bukan upstream nyata.
- **STT provider ber-kredensial nyata** — fixture hanya punya koneksi `codex` (token OAuth-nya sudah tidak valid), tidak ada Deepgram/AssemblyAI/ElevenLabs/HuggingFace/NVIDIA/Gemini. Jalur happy-path dibuktikan dengan mock upstream lokal untuk `selfhosted-stt`; adapter lain hanya lewat port baris-per-baris + unit test. Gemini Live butuh server WebSocket nyata, tidak diuji jaringan.

## 8. Konfirmasi lingkungan

- Database produksi 9Router: tidak berubah oleh pengujian (list `lsof` hanya next-server).
- Proses produksi: 9Router (1683) dan 5Router produksi (285654) tetap berjalan.
- Git: tidak ada staging/commit/push (termasuk seluruh sesi image ini).
- Upstream/oracle: tidak diubah.
- Proses uji: dimatikan setelah verifikasi; port 60607 dilepas (prefix preview `5router-e2e` dihentikan).
- Kredensial provider / API key tidak pernah dicetak (mask `sk-1e90…`); hanya `name`/`access.restricted` dari `/api/keys` ditampilkan.
