# Desain: injeksi data boot (Fase B1, langkah 6)

Status: **kedua sisi diimplementasikan** (2026-11-27). Langkah 1 — server Rust
menghitung `machineId` dan menyisipkan skrip boot saat menyajikan `index.html` —
selesai di `rust/crates/server/src/spa.rs` (ADR-157), diverifikasi dengan binary
nyata lewat `curl`, tanpa browser. §5a/§5b **ditutup ADR-160/ADR-161**: kontrak
`toolId`→404 (body shell yang sama), auth redirect→307, dan path dashboard tak
dikenal→404 (tabel rute di-generate dari `src/app`) sudah diimplementasikan di
server Rust, diuji lewat test kontrak, dan diperiksa terhadap binary nyata dengan
`curl`. Verifikasi browser terhadap binary Rust **belum** dilakukan (sesi ini
tidak menjalankan browser), jadi UI parity belum terbukti.

## Masalah

Empat halaman saat ini server component yang membaca data di server sebelum HTML dikirim:

| Halaman | File | Data yang dibaca |
|---|---|---|
| `/dashboard` | `src/app/(dashboard)/dashboard/page.js` | `getMachineId()` → `<EndpointPageClient machineId>` |
| `/dashboard/endpoint` | `.../endpoint/page.js` | idem |
| `/dashboard/cli-tools` | `.../cli-tools/page.js` | `getMachineId()` → `<CLIToolsPageClient machineId>` |
| `/dashboard/cli-tools/[toolId]` | `.../cli-tools/[toolId]/page.js` | `CLI_TOOLS[toolId]` (guard `notFound()`) + `getMachineId()` |

`getMachineId()` = `sha256(rawMachineId + MACHINE_ID_SALT)[0..16]`
(`src/shared/utils/machineId.js`). Nilainya **stabil per mesin**, tidak berubah antar request.

Plus dua env build-time yang dipakai komponen klien:

| Env | Pemakai | Default kalau kosong |
|---|---|---|
| `NEXT_PUBLIC_CLOUD_URL` | `ToolDetailClient.js:15`, `ClaudeToolCard.js:12`, `DroidToolCard.js:11` | `https://9router.com` (kode yang ada) |
| `NEXT_PUBLIC_BASE_URL` | `src/lib/auth/{oidc,saml}.js` — server-only, tidak masuk graf klien | — |

## Syarat yang mengikat

1. Render pertama harus **sama persis** dengan HTML Next: `machineId` sudah terisi di byte
   pertama. Tidak boleh ada kedip "loading", skeleton, atau fetch-then-render.
2. Tidak boleh ada komponen yang diedit — `EndpointPageClient`/`CLIToolsPageClient`/
   `ToolDetailClient` menerima `machineId` sebagai prop, jadi SPA hanya perlu memberi prop
   yang sama.
3. Aplikasi harus tetap jalan saat dibuka langsung tanpa server (dev Vite) — nilai kosong
   tidak boleh crash.

## Rancangan

### 1. Server menyuntik satu `<script>` ke `index.html`

Sebelum menyajikan `index.html`, server Rust mengganti penanda di dokumen dengan skrip:

```html
<script>window.__9R_BOOT__={"machineId":"a1b2c3d4e5f60718","env":{"cloudUrl":"https://9router.com"}}</script>
```

- Ditempatkan **sebelum** `<script type="module">` entry (paling akhir `<head>` atau di
  awal `<body>` — sebelum bundle jalan). Posisi tidak memengaruhi DOM snapshot karena
  harness menormalisasi `<script>` jadi `<script/>`, tapi tetap harus konsisten agar
  urutan relatifnya sama.
- Nilai dihitung sekali saat proses start (sama seperti `cachedRawId` sekarang), bukan per
  request.
- `MACHINE_ID_SALT` dari env proses; tidak pernah dikirim ke klien selain hash 16 karakternya
  (sudah itu yang dikirim Next sekarang).

### 2. Build Vite meninggalkan penanda

`web/index.html` memuat baris

```html
<script>window.__9R_BOOT__=window.__9R_BOOT__||{}</script>
```

sebagai fallback (dev/preview tanpa server Rust). Server Rust boleh menggantinya, atau
menyisipkan skrip bernilai penuh sesudahnya — yang terakhir lebih sederhana karena file
build tidak perlu diubah sama sekali. **Dipilih: sisipkan sesudahnya.** Build artifact tetap
statis; hanya server yang tahu nilai boot.

### 3. Shim membaca nilai saat modul dievaluasi

`web/src/shims/machineId.js` (sudah ada) berubah dari `""` menjadi:

```js
export async function getConsistentMachineId() {
  return window.__9R_BOOT__?.machineId ?? "";
}
```

Ekspor lain tidak berubah. Karena `getConsistentMachineId` tetap async, empat halaman bisa
memanggilnya tanpa mengubah bentuk kode.

### 4. Halaman server menjadi rute dengan loader

Tiap halaman server butuh dua hal: prop `machineId` (sinkron, dari boot) dan — untuk
`cli-tools/[toolId]` — guard `notFound()` yang **harus jalan sebelum render pertama** supaya
tidak ada kilasan halaman salah. Kode halaman sekarang hanya memakai `notFound()`; tidak ada
`redirect()` di sana.

Karena `machineId` tersedia sinkron, `notFound()` cukup dievaluasi di dalam komponen rute
seperti sekarang (sentinel ditangkap `NotFoundBoundary`), tanpa loader async:

```jsx
function DashboardPage() {
  // getMachineIdSync() = API BARU, ditambahkan di langkah 2 (belum ada di shim)
  return <EndpointPageClient machineId={getMachineIdSync()} />;
}
```

`getMachineIdSync()` **belum ada** — ini API baru yang harus ditambahkan pada langkah 2 di bawah
(varian sinkron dari `getConsistentMachineId` di shim). Shim sekarang hanya mengekspor
`isBrowser`, `getConsistentMachineId`, `getRawMachineId`. Tidak perlu `useEffect`, tidak perlu
state, tidak ada render kedua.

### 5. `notFound()` di `cli-tools/[toolId]`

Guard-nya murni konstanta (`CLI_TOOLS[toolId]`), tidak butuh server. Pindah ke dalam
komponen rute: `if (!CLI_TOOLS[toolId]) throw new Error("NEXT_NOT_FOUND")`.

**Diukur ulang** (Next 20130 vs SPA `vite preview` 20131, fixture salinan, sesi valid).
Sumber lengkap: `tests/ui-baseline/invalid-toolid-http-contract-audit.md`.

| URL | Next status | SPA status | `<aside>` |
|---|---|---|---|
| `/dashboard/cli-tools/nope` | **404** | **200** | **ada** (2), dua sisi |
| `/dashboard/cli-tools/claude` | 200 | 200 | ada (2) |
| `/dashboard/media-providers/nonexistent-kind` | **404** | **200** | ada (2) |
| `/dashboard/does-not-exist` | **404** | **200** | tidak ada (0) |

> **Koreksi.** Versi sebelumnya tabel ini menyatakan `/dashboard/cli-tools/nope` dan
> `/dashboard/media-providers/nonexistent-kind` → `<aside>` **tidak ada**, dan bahwa
> `cli-tools/[toolId]` berada **di luar** `DashboardLayout`. Itu salah. Kedua rute itu
> berada di bawah `src/app/(dashboard)/layout.js`, jadi 404-nya adalah swap segmen **di dalam**
> layout dashboard dan sidebar tetap ada. Yang tanpa sidebar hanya path yang tidak cocok dengan
> route dashboard mana pun (`/dashboard/does-not-exist`), itu pun karena `*` di akar, bukan
> karena `notFound()` di server.

Baris combo (`/dashboard/media-providers/combo/<id-tak-dikenal>`) tidak diukur ulang dalam
audit ini; klaim lamanya tidak diverifikasi, jangan dipakai sebagai acuan.

`<title>`: pada kasus `cli-tools/nope` urutannya **404 dulu, lalu judul aplikasi** — sama dengan
SPA (`title="first"`). Aturan umum "404 server selalu sesudah judul aplikasi" tidak terbukti;
jangan dijadikan aturan. Satu-satunya beda `<title>` yang tersisa ada di `/dashboard/does-not-exist`
(Next tiga, SPA dua), di luar kasus `toolId`.

### 5a. Perbedaan transport (dua item terpisah) — **ditutup ADR-160**

Keduanya **tidak** terlihat di UI setelah hidrasi — DOM, `<title>`, `.next-error-h1`,
`robots=noindex`, dan sidebar sudah setara. Yang berbeda hanya lapisan HTTP. Keduanya
dikerjakan sebagai perubahan terpisah. Status terkini ada di §5b.

**(A) Route tool tidak valid.**

- Next: `404` — guard `if (!CLI_TOOLS[toolId]) notFound()` di server component, sebelum HTML.
- SPA: `200` + markup 404 yang sama, karena `NotFoundBoundary` hanya berjalan di klien dan
  server statis menyajikan `index.html` untuk semua path.

**(B) Auth gate / redirect.**

- Next: tanpa sesi, `src/dashboardGuard.js` (`proxy()`, dipasang lewat `src/proxy.js`) berjalan
  **sebelum render** dan menjawab `307`: `/dashboard` → `/login`, `/` → `/dashboard`.
- SPA: `200` untuk **semua** path yang diuji, dan **tidak punya auth gate maupun redirect**
  sama sekali. `DashboardLayout` (`web/src/shared/components/layouts/DashboardLayout.js`) tidak
  memuat guard; `web/src/main.jsx` tidak punya `<Navigate to="/login">`; satu-satunya
  `window.location.assign("/login")` ada di `Header.js:222` dan `profile/page.js:759` — keduanya
  handler tombol logout, bukan gate. Jadi tanpa sesi, `/dashboard` dirender penuh di SPA.

Item (B) **bukan sekadar beda kode status**: SPA tidak memiliki lapisan autentikasi HTTP sama
sekali, jadi ini gap auth/transport yang dampaknya jauh lebih luas daripada (A), dan bukan
bagian dari guard `toolId`. Jangan menggabungkannya ke dalam satu perubahan.

### 5b. Kontrak server Rust — **diputuskan & diimplementasikan (ADR-160)**

Tiga pertanyaan terbuka di versi sebelumnya, beserta jawabannya:

1. **Sumber daftar `toolId`.** Di-**generate** dari `src/shared/constants/cliTools.js`
   menjadi `rust/crates/server/src/cli_tool_ids.rs` oleh
   `tests/compat/gen-cli-tool-ids.mjs`; mode `--check` gagal bila daftar menyimpang. Tidak
   ada daftar valid yang ditulis tangan dua kali.
2. **Bentuk respons 404.** `404` **sambil** menyajikan `index.html` yang sama (sidebar tetap),
   bukan dokumen 404 terpisah — sesuai temuan §3 dan rekomendasi §8.4. Hanya satu segmen ID
   yang dianggap id (`/dashboard/cli-tools/claude/extra` bukan route itu), dan segmen
   di-percent-decode seperti Next (`%63laude` → `claude`).
3. **Redirect auth di level transport.** Ya, di server Rust: `307` (default
   `NextResponse.redirect()`), untuk `/dashboard` → `/login` dan `/` → `/dashboard`, dan
   guard berjalan **sebelum** fallback SPA, jadi tanpa sesi `toolId` tak dikenal menjawab
   `307`, bukan `404`. Gate `tunnelDashboardAccess` juga dipindah, dan berjalan **sebelum**
   shortcut `requireLogin` seperti source (termasuk saat login global dinonaktifkan).

4. **Path dashboard tak dikenal (ADR-161).** Ditutup: himpunan rute di-generate dari
   `src/app/**/page.js` menjadi `rust/crates/server/src/spa_routes.rs`
   (`tests/compat/gen-spa-routes.mjs`, `--check` menjaga paritas), dan path yang tidak cocok
   → `404` dengan shell yang sama. Cabang 404 Next untuk subresource non-HTML
   (`sec-fetch-dest: image|font|script|…`) juga diport: `text/plain "Not Found"` +
   `Cache-Control: private, no-cache, no-store, max-age=0, must-revalidate`.

**Belum:** capture visual terhadap binary Rust. UI parity **belum terbukti** — bukan gagal.

**Gap terpisah, sengaja tidak ditebak:** Next menjawab `405` + `Allow: GET, HEAD` untuk
non-GET pada halaman **statis**; Rust melayani `200`. Rute dashboard sekarang semuanya
dinamis, jadi cabang Next itu tidak tercapai di sana. Dicatat, tidak diimplementasikan.

### 6. Env runtime

`window.__9R_BOOT__.env` menggantikan **tiga pemakaian `process.env.NEXT_PUBLIC_CLOUD_URL` di
graf klien** — `ToolDetailClient.js:15`, `ClaudeToolCard.js:12`, `DroidToolCard.js:11`.
Komponen yang memakainya **tidak diedit**. Pemakaian keempat di `src/lib/db/repos/settingsRepo.js:140`
adalah **server-side** dan tetap membaca environment proses; itu bukan bagian dari injeksi boot
dan tidak boleh ditambahkan ke `__9R_BOOT__`. `define` tidak bisa langsung menunjuk
`window.__9R_BOOT__` — ia melakukan substitusi literal saat build, dan rantai opsional
dengan `?.` di dalam ekspresi yang disubstitusi terlalu rapuh antar-bundler.

Jalan keluarnya: `define: { "process.env.NEXT_PUBLIC_CLOUD_URL": "__9R_ENV__.cloudUrl" }`
dengan `__9R_ENV__` global yang disuntik server. Build menghasilkan
`const CLOUD_URL = __9R_ENV__.cloudUrl;` — dibaca saat modul dievaluasi, jadi urutan skrip
(sebelum bundle) wajib. Untuk dev, fallback di `index.html`:
`<script>window.__9R_ENV__=window.__9R_ENV__||{cloudUrl:""}</script>`.

Nilai kosong harus berperilaku sama dengan build Next sekarang tanpa env — itu sudah
ditangani kode komponen sendiri (`CLOUD_URL` diperiksa sebelum dipakai).

### 7. Locale

Tidak perlu injeksi. `RuntimeI18nProvider` membaca cookie `locale` di klien dan menulis
DOM setelah double RAF — sama seperti sekarang. Kalau nanti terbukti ada kedip teks pada
load pertama di SPA (Next tidak punya kedip karena cookie dibaca server), opsi cadangannya:
server Rust menyuntik `"locale":"xx"` ke `__9R_BOOT__` dan `initRuntimeI18n` memakainya
sebelum fetch. Belum dibutuhkan sekarang.

## Urutan implementasi (setelah server Rust ada)

> **Status 2026-11-28.** Langkah 1 selesai (`rust/crates/server/src/spa.rs`, ADR-157);
> langkah 2–4 sudah ada sebelumnya. Langkah 5 **tidak** dijalankan — butuh browser,
> dan aturan sesi ini melarangnya. UI parity terhadap binary Rust karena itu **belum
> terbukti**, bukan gagal. Kontrak transport §5a/§5b ditutup ADR-160 (2026-11-28):
> `toolId` tak dikenal → `404` + shell, auth redirect → `307`.

1. ~~Server Rust: hitung `machineId` saat start, sisipkan `__9R_BOOT__` + `__9R_ENV__` ke
   `index.html` yang disajikan.~~
2. `web/src/shims/machineId.js`: baca `window.__9R_BOOT__`; tambahkan `getMachineIdSync()`.
3. `web/src/main.jsx`: **ganti implementasi shim** yang dipakai empat rute — keempat rutenya
   sudah terpasang (`web/src/main.jsx:67,68,70,71`), jadi yang berubah adalah isi
   `web/src/shims/server-pages.jsx`, bukan daftar rute.
4. `vite.config.js`: `define` untuk `NEXT_PUBLIC_CLOUD_URL`.
5. Capture ulang state `dashboard`, `endpoint`, `cli-tools`, `cli-tools-claude` dan bandingkan
   dengan golden. Keempat state **sudah ada** di `golden-server-routes/run1` (36 tangkapan,
   6 state × 3 viewport × 2 tema); yang belum memuatnya adalah set lama `golden/run1`
   19-state halaman klien. Jadi ini menambah cakupan set lama, bukan membuat baseline baru.

## Risiko

- **Kebocoran `machineId`**: nilainya adalah hash dengan salt, bukan rahasia, dan sudah
  dikirim ke browser di HTML Next sekarang. Jangan pernah menyuntik `rawMachineId` atau
  `cli-secret` — hanya hash 16 karakter.
- **CSP**: skrip inline butuh `script-src 'unsafe-inline'` atau nonce. Server Rust harus
  memberi nonce yang sama ke skrip boot dan ke bundle. Server Next sekarang juga inline, jadi
  ini bukan regresi. **Belum dikerjakan** — `spa.rs` saat ini tidak mengirim header CSP
  sama sekali.
- **Build artifact di-cache CDN**: `__9R_BOOT__` disuntik per penyajian, jadi `index.html`
  tidak boleh di-cache sebagai aset statis immutable (Next juga tidak).
