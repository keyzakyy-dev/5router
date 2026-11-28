# UI_CHANGELOG — Track B (Vite + React SPA)

Setiap perubahan yang terpaksa dilakukan agar `src/` bisa jalan tanpa Next dicatat di sini
(file, alasan, before/after). Aturan yang mengikat: markup, `className`, CSS, teks, ikon,
gambar, font, urutan elemen, jarak, warna, animasi, `<title>`, favicon tidak berubah.

## Ringkasan: komponen asli 0 diubah

```
$ diff -rq /home/keyzakyy/Documents/Rustrouter/src src   # src = web/src, tanpa api/ dan shims
Only in src/app: api      # route handler — bukan bagian UI, tidak disalin
Only in src: dashboardGuard.js  instrumentation.js  lib/  mitm/  models/  proxy.js  sse/   # server-only
Only in web/src: main.jsx  shims/
```

Semua `src/app/**/page.js`, `src/shared/**`, `src/i18n/**`, `src/store/**` yang disalin ke
`web/src/` **byte-identik** dengan aslinya. Tidak ada satu pun komponen, class, atau teks
yang diedit. Seluruh adaptasi framework hidup di `web/src/shims/` (20 file) + `web/vite.config.js`
+ `web/index.html` + `web/src/main.jsx`.

## 1. Build: JSX di dalam `.js`

| | |
|---|---|
| File | `web/vite.config.js` — plugin `styledJsxSwc()` |
| Alasan | Repo pakai konvensi App Router: komponen berekstensi `.js` tapi berisi JSX. Vite/rolldown hanya menganggap `.jsx` punya JSX. Kompilasi lewat SWC milik Next (`node_modules/next/dist/build/swc`) sekaligus memberi hash styled-jsx yang **sama** dengan build Next. |
| Before | Tidak ada build Vite |
| After | Plugin `enforce: "pre"` mentransform semua `/src/**/*.{js,jsx,mjs}` |

`build.rolldownOptions.moduleTypes = { ".js": "jsx" }` (dan sama untuk `optimizeDeps`)
sebagai lapis kedua untuk sisa file `.js` yang tak lewat SWC.

Catatan: tidak ada opsi JSX-untuk-`.js` di `builtin:vite-transform`; sudah dicoba, buntu.

## 2. CSS: stylesheet hasil build Next dipakai apa adanya

| | |
|---|---|
| File | `web/public/_next/static/chunks/{2mmub69w816c3,03811-4qc71-g,1ix59xuhq-q14}.css` |
| Alasan | `src/app/globals.css` + `material-symbols/outlined.css` dikompilasi Tailwind 4. Menjalankan ulang Tailwind di Vite berisiko menghasilkan urutan/hash kelas berbeda. Stylesheet yang sudah dikompilasi Next diserve verbatim dan dirujuk dari `index.html` dengan `data-precedence="next"` yang sama. |
| Before | `<link rel="stylesheet" href="/_next/static/chunks/...">` |
| After | idem — tidak berubah |

`web/dist/assets/*.css` tidak dipakai halaman mana pun; `data-precedence` dan urutan dua
stylesheet pertama tetap seperti dokumen Next.

## 3. `web/index.html` — head disalin dari output Next

Satu baris, tanpa spasi antar-tag (dokumen Next juga tidak punya). Isinya: preload woff2,
dua stylesheet, preload chunk, skrip theme pre-paint, preload gtag, `<title>`,
`<meta name=description>`, `manifest`, dua `<link rel=icon>`, `next-size-adjust`, skrip
`fonts-loaded`. `<body class="_09p2wq_variable font-sans antialiased">`.

Dua skrip inline disalin **byte-identik** dari `src/app/layout.js`
(`dangerouslySetInnerHTML`) — theme pre-paint dan `fonts-loaded`. Yang kedua menggerakkan
opacity ikon Material Symbols; tanpanya ikon tak terlihat.

`<script type="module">` entry tidak boleh muncul di `<head>` (dokumen Next tidak punya) →
plugin `entryScriptToBody()` memindahkannya ke akhir `<body>`.

**Satu aset Next ikut disalin.** Head golden memuat
`<link rel="preload" as="script" href="/_next/static/chunks/0uogv6y8c0nwk.js">` — preload
chunk error-boundary milik Next, ditulis server, bukan bagian markup yang bisa dihilangkan
tanpa mengubah head. Salinannya di `web/public/_next/static/chunks/` (terbawa ke `dist/`
saat build). Sebelum disalin, setiap rute menyumbang satu `404 script` di network. Chunk itu
modul error-boundary Next (`WarningIcon`, `errorStyles`, `errorThemeCss`) dan di dokumen ini
hanya muncul sebagai `rel="preload"` — tidak ada `<script src>` yang menunjuk ke sana, jadi
isinya tidak pernah dieksekusi; menyalinnya hanya menghapus 404-nya. SPA tetap memakai
`NotFoundBoundary`/`ErrorBoundary` sendiri. Kalau `.next` dibangun ulang, hash chunk berubah
dan `web/index.html` (salinan tangan dari head golden) harus ikut disesuaikan.

## 4. Shim `next/*` (6 file)

Komponen diimpor apa adanya; alias Vite yang mengarahkan `next/*` ke shim.

| Modul | File shim | Padanan |
|---|---|---|
| `next/link` | `next-link.jsx` | `<a>` dengan `href` sama; modifier-key/bukan-tombol-kiri dipercayakan ke browser seperti Next |
| `next/navigation` | `navigation.js` | `usePathname`→`useLocation`, `useRouter`→`useNavigate`, `useParams`/`useSearchParams`→react-router, `redirect`→`location.replace`, `notFound`→throw sentinel |
| `next/image` | `next-image.jsx` | Tiruan persis `ImageElement` Next saat `images.unoptimized: true` (lihat §4b) |
| `next/dynamic` | `next-dynamic.js` | `React.lazy` + `Suspense`; `loading` jadi fallback |
| `next/font/google` | `next-font-google.js` | `Inter()` mengembalikan `{ className: "_09p2wq_className", variable: "_09p2wq_variable" }`. Kelas variabel itu sudah ada di stylesheet Next yang diserve verbatim → tidak ada pipeline font kedua |
| `@next/third-parties/google` | `third-parties-google.js` | `GoogleAnalytics` menyisipkan kedua `<script>` Next (`#_next-ga-init` inline, `#_next-ga` loader) sekali saat mount, **sebelum** `<next-route-announcer>` seperti Next. Teks inline, `data-nscript="afterInteractive"`, dan `nonce` identik; `window.dataLayer`/`window.gtag` jadi ada. Sebelumnya shim ini `null` — preload gtag di `<head>` tidak pernah dikonsumsi |

`useRouter().push/replace` menambahkan `#` di ekor URL: itu idiom Next untuk memicu
re-render rute yang sama, dan beberapa komponen mengandalkannya.

## 4b. `next-image.jsx`: atribut persis seperti Next `unoptimized`

Versi pertama shim hanya merender `<img>` polos dan membocorkan tiga hal. Atribut yang
dipakai Next dibaca dari `node_modules/next/dist/shared/lib/get-img-props.js` +
`dist/client/image-component.js`:

| Next | Shim |
|---|---|
| `get-img-props.js:94-121` — `unoptimized` membuang `srcSet` **dan** `sizes` | `sizes` ditelan sebagai prop bernama, tidak pernah sampai ke `<img>` |
| `image-component.js:191` — `data-nimg="1"` (atau `"fill"`) | `data-nimg="1"` literal |
| `get-img-props.js:409-411` — `{ color: 'transparent' }` **di bawah** `style` pemanggil | `style={{ color: "transparent", ...style }}` |
| `loading`: `priority` membuangnya, selain itu `"lazy"` | idem |
| `image-component.js:138-175` — bila ada `onError`, layout effect menjalankan `img.src = img.src` | `useLayoutEffect` yang sama |

Baris terakhir itu yang membuat atribut `src` relatif berubah jadi absolut di DOM. Bukan
perilaku baru — Next memang begitu; harness menormalkan origin-nya (§10).

Hasil: `data-nimg`, `style="color:transparent"`, dan src absolut di DOM kandidat sama
dengan golden. Sebelum §4b, `media-nebius`/`media-embedding` beda atribut `img`.

## 5. Shim modul server-only yang tersentuh graf klien (13 file)

`@/lib/consoleLogBuffer`, `@/lib/network/{initOutboundProxy,connectionProxy}`,
`@/lib/localDb`, `@/lib/tunnel`, `@/lib/mitmAliasCache`, `@/lib/mcp/stdioSseBridge`,
`@/shared/services/initializeApp`, `@/shared/utils/machineId`, `node:os`, dan
`src/mitm/antigravityIdeVersion.js`.

Semuanya **no-op / nilai placeholder** — tidak satu pun memengaruhi markup. Dua yang perlu
disebut:

- `machineId.js` → `isBrowser()` true; `getMachineIdSync()`/`getConsistentMachineId()`
  mengembalikan `window.__9R_BOOT__.machineId`, `""` bila boot tidak disuntik (dev/preview).
  `getRawMachineId()` tetap `""` — hanya hash 16 karakter yang pernah dikirim ke klien.
  Lihat §9.
- `antigravityIdeVersion.js` → salinan ESM dari modul CJS. Vite tidak bisa membaca named
  export dari CJS proyek, dan `open-sse/providers/shared.js` mengimpornya dari graf klien.
  Nilainya identik (`2.33.0`, UA `antigravity/hub/2.33.0 darwin/arm64`).

`os.js` → `platform()` `"linux"`, `arch()` `"x64"`. Nilai host dipakai `open-sse` untuk
membangun header spoof CLI; klien tidak pernah mengirim header itu.

## 6. `web/src/main.jsx` — rute

Pengganti `src/app/layout.js` + App Router. Provider (`ThemeProvider` →
`RuntimeI18nProvider`) urutan sama; tiga anak `<body>` sama (div hidden kosong, halaman,
`<next-route-announcer>`). Render langsung ke `document.body` supaya tidak ada elemen
pembungkus tambahan yang mengubah DOM snapshot.

Dua penyesuaian yang harus ada:

1. `<script />` eksplisit di antara pohon dan announcer — dokumen Next menaruh satu script
   di posisi itu, dan harness menormalkan `<script>` jadi `<script/>` tanpa menghapusnya.
2. Baris pra-render yang menghapus `<script src="/assets/…">` milik Vite, supaya
   `createRoot(document.body)` tidak menghapusnya sendiri di tengah render.

`<next-route-announcer>` bukan placeholder lagi: `shims/route-announcer.jsx` meniru
`next/dist/client/components/app-router-announcer.js` — container kosong di DOM, live region
(`role="alert"`, `aria-live="assertive"`, `id="__next-route-announcer__"`) di dalam shadow
root, teks diisi `document.title` (fallback `h1`) saat rute berganti, dan **load pertama
tidak diumumkan** seperti Next. Isi shadow root tidak pernah masuk `page.content()`, jadi
DOM snapshot tetap sama. Satu detail penting: style container diset lewat
`container.style.cssText = "position:absolute"` (CSSOM), bukan prop `style` React — CSSOM
menyerialkan jadi `style="position: absolute;"`, bentuk yang persis dikirim Next.

`NotFoundBoundary` menangkap sentinel `NEXT_NOT_FOUND` dari `notFound()` dan merender 404
di dalam layout dashboard — sama seperti Next menukar segmen di dalam layout.

`/dashboard/settings/pricing` **di luar** grup rute `(dashboard)` — filenya di
`src/app/dashboard/settings/pricing/`, dan satu-satunya `layout.js` ada di
`src/app/(dashboard)/`. Jadi Next merendernya tanpa sidebar, tanpa `DashboardLayout`.
Rute SPA dipindah keluar dari pembungkus itu; sebelum perbaikan diff-nya 36% piksel +
3 request API berlebih (`/api/auth/status`, `/api/settings`).

Versi aplikasi: `src/shared/constants/config.js` membaca `../../../package.json`. Disalin
ke `web/src`, path relatif itu jatuh ke `web/package.json` (`0.0.0`) — sidebar jadi
`v0.0.0` sementara golden `v0.5.123`. Diperbaiki lewat alias Vite, bukan dengan mengedit
komponen:

```js
{ find: /^\.\.\/\.\.\/\.\.\/package\.json$/, replacement: r("../package.json") },
```

### 6b. Scroll restoration

`next/dist/client/components/layout-router.js` `InnerScrollHandler` punya efek tata letak
yang, pada perubahan segmen, menggulung `#hash` ke tampilan atau mengembalikan
`documentElement.scrollTop` ke 0. App Router me-remount segmen yang berubah, jadi semua
wadah `overflow-y:auto` di bawahnya juga mulai dari 0. react-router **tidak** me-remount
`DashboardLayout`; wadah gulir dasbor adalah `<div className="flex-1 overflow-y-auto …">`
milik layout itu, jadi offset-nya bertahan. `Root` sekarang meniru semantik itu:

| Kasus | Next | Tanpa efek ini (SPA) | Efek |
|---|---|---|---|
| navigasi pathname dari halaman tinggi | 0 | **600** (kadang) | 0 |
| klik header sortir (`{scroll:false}`) | 500 → 795 | 500 → 795 | 500 → 795 |
| `#hash` saat load (`/dashboard/pxpipe#logs`) | inner 292 | **0** (elemen belum ada saat browser menggulung) | 292 |

Perubahan query saja sengaja **tidak** ikut digulung ulang, supaya `{scroll:false}` tetap
seperti Next. `#hash` diperiksa **sebelum** penjaga perubahan pathname, karena halaman
dirender di klien: gulungan fragmen bawaan browser berjalan sebelum targetnya ada.

## 7. `web/src/shims/not-found.jsx` — 404 bawaan Next

Markup + CSS exception disalin dari output Next (`100vh` flex column, `.next-error-h1`).
`useEffect` menambahkan `<meta name="robots" content="noindex">` dan
`<title>404: This page could not be found.</title>`, serta melepas preload font — persis
perbedaan head yang dimiliki dokumen 404 Next.

Prop `title` menentukan **posisi** judul 404. Posisi itu **teramati per rute**, bukan aturan
umum — Next bisa menaruh 404 sebelum atau sesudah judul aplikasi tergantung rutenya. Tabel
pengukuran ada di `BOOT_DATA_DESIGN.md` §5.

| `title` | Pemakai | Urutan `<head>` |
|---|---|---|
| `"first"` | `NotFoundBoundary` (`web/src/main.jsx:50`); terukur sama dengan 404 dari server untuk `/dashboard/cli-tools/<id-tidak-valid>` | judul 404 **sebelum** judul aplikasi |
| `"last"` (default) | `*` (`web/src/main.jsx:94`, `<NotFound />` tanpa prop) | judul aplikasi, lalu judul 404 |
| `false` | tidak dipakai lagi | tidak ada judul 404 |

`document.title` mengikuti judul pertama, jadi pilihan ini juga yang membuat `<title>`
tab sama dengan golden.

## 8. Proxy dev

`vite.config.js` `server.proxy` dan `preview.proxy`: `/api`, `/v1`, `/i18n` →
`NEXT_ORIGIN` (default `http://127.0.0.1:20141`, server Next asli). **Hanya untuk
pengembangan**; di produksi permintaan itu dilayani server Rust.

Perbandingan baseline memakai `vite preview` (bundle produksi): dev server menyuntik dua
script module ke `<head>` yang tidak dimiliki dokumen Next.

## 9. Halaman server (sisi klien selesai, injeksi menunggu server Rust)

`dashboard`, `endpoint`, `cli-tools`, `cli-tools/[toolId]` memanggil `getMachineId()` di
server. Keempatnya **sudah dirutekan** dan sekarang membaca nilai boot:

- `web/index.html` menulis penanda `window.__9R_BOOT__=window.__9R_BOOT__||{}` dan
  `window.__9R_ENV__=window.__9R_ENV__||{cloudUrl:""}` paling akhir `<head>`, sebelum entry.
- `web/src/shims/machineId.js` mengekspor **`getMachineIdSync()`** (API baru) yang membaca
  `window.__9R_BOOT__.machineId`; `getConsistentMachineId()` async tetap ada dan memakai nilai
  yang sama.
- `web/src/shims/server-pages.jsx` memanggil `getMachineIdSync()` saat render — nilai sudah ada
  di render pertama, tidak ada skeleton/efek. Ketiga komponen klien **tidak diedit**.
- `vite.config.js`: `define` `process.env.NEXT_PUBLIC_CLOUD_URL` → `(globalThis.__9R_ENV__||{}).cloudUrl`.
  Tanpa boot, nilainya `undefined` — sama dengan build Next tanpa env; ketiga pemakaian
  (`ToolDetailClient.js:15`, `ClaudeToolCard.js:12`, `DroidToolCard.js:11`) sudah menjaga nilai
  kosong. Pemakaian keempat, `settingsRepo.js:140`, server-side, tidak ikut.

Yang masih menunggu server Rust: penyuntingan `index.html` saat disajikan dan perhitungan
`machineId` saat proses start (`BOOT_DATA_DESIGN.md` langkah 1). Tanpa itu semuanya jatuh ke
`""`, perilaku yang sama dengan shim sebelumnya.

**Jangan samakan dua set ini.** Set golden server berisi **6 rute** (`dashboard`, `endpoint`,
`cli-tools`, `cli-tools-claude`, `quota`, `console-log`); halaman server yang `async`/memakai
`getMachineId()` hanya **4** dari rute itu — `quota` sinkron (`<Suspense>`) dan `console-log`
sinkron dengan `dynamic = "force-dynamic"`, keduanya tanpa `getMachineId()`. Angka "6" di §12
merujuk set golden; angka "4" di atas merujuk halaman server.

## 10. Perubahan pada harness baseline (`tests/ui-baseline/capture.mjs`)

Bukan perubahan UI, tapi mengubah cara golden dibandingkan — dicatat karena memengaruhi
angka diff:

| Perubahan | Alasan |
|---|---|
| `ORIGIN` mengikuti `--base-url` | Sebelumnya harness selalu `goto` port 20130, sehingga "golden dari server Next" sebenarnya juga menangkap SPA. Tanpa perbaikan ini perbandingan SPA-vs-SPA selalu 0 dan tidak bermakna |
| Normalisasi **urutan atribut** | React menaruh `style` sebelum `class` saat SSR; render klien mengikuti urutan JSX. Urutan atribut bukan bagian dari markup |
| Normalisasi letak **font preload** | Next mengangkatnya ke depan `<head>` di 96 tangkapan, ke belakang dua stylesheet di 3 (`media-embedding`, `media-nebius`, `provider-detail`). Tag sama, posisi berbeda — resource hint, bukan markup. Dibuang dari perbandingan |
| NORMALIZE dijalankan ulang saat compare | Golden lama tersimpan sudah ternormalisasi oleh versi harness saat itu; aturan baru tidak akan berlaku tanpa ini |
| State `login-fail` diberi berkas golden `login-error` | Nama state ≠ nama tangkapan |
| `--states` subset + cek jumlah PNG ikut subset | Golden penuh selalu dihitung |
| Cek jumlah PNG sebelum lapor "flaky: 0" | Run yang terpotong tidak boleh terbaca stabil |
| Normalisasi **origin loopback** → `ORIGIN` | Golden (20141) dan kandidat (20130) jalan di port berbeda, dan langkah compare tidak menerima `--base-url`. `window.location.origin` yang dirender sebagai teks (`localEndpoint` di `EmbeddingExampleCard`/`GenericExampleCard`/`SttExampleCard`/`TtsExampleCard`) jadi bagian DOM. Port dibuang, path tetap |
| `<option selected="">` dibuang | `selected` adalah properti DOM, bukan atribut; server menuliskannya, render klien menyetelnya lewat elemen. Opsi mana yang terpilih tetap terlihat di piksel |
| Placeholder `<script/>` di `<head>` dibuang | Streaming menulis satu placeholder per chunk yang di-flush; jumlahnya berbeda per rute dan per apa yang suspend. Isinya sudah dibuang oleh aturan `<script>` di atas, jadi tidak ada yang hilang. Placeholder di `<body>` tetap dibandingkan karena itu struktur |
| `href` stylesheet dibuang, tag dipertahankan | Nama chunk CSS dipilih bundler. Jumlah dan posisi tag tetap dibandingkan, dan stylesheet yang hilang tetap muncul sebagai diff piksel/computed-style |
| Warna inline dikanonikalisasi (`#RRGGBBAA`→`rgba()`, `rgba(…, 1)`→`rgb()`) | Render klien lewat CSSOM, yang menulis ulang hex-8 jadi `rgba()` dan membuang alpha 1. Deklarasi sama persis, bentuk string berbeda |
| `--compare` memakai NORMALIZE versi sekarang | Golden tersimpan dinormalisasi oleh harness saat itu; tanpa ini aturan baru tidak berlaku untuknya |
| Warna di dalam gradien juga dikanonikalisasi, plus `to bottom`/`circle at center` (default yang dibuang CSSOM) | Aturan warna lama hanya jalan bila hex adalah seluruh nilai, jadi `linear-gradient(to right, #f97815 1px, …)` lolos sebagai hex |
| Spasi setelah koma dan satuan pada nol dibuang (`a, b`→`a,b`, `0px`→`0`) | CSSOM menulis ulang `margin:0 20px 0 0` jadi `margin:0px 20px 0px 0px` dan `system-ui,"Segoe UI"` jadi `system-ui, "Segoe UI"`. Deklarasi sama |
| Entity `&quot;` dilindungi saat deklarasi inline dipisah per `;` | `&quot;` mengandung `;` sendiri, jadi font-family ber-kutip terpecah jadi deklarasi palsu dan aturan di atas tidak pernah jalan untuknya |
| Teks `host:port` tanpa skema → `ORIGIN` | Halaman callback mencetak `window.location.href` sebagai teks; aturan origin lama hanya menangkap bentuk ber-`http://` |
| `<title>` di `<head>` dan `<meta name="robots">` dibuang, lalu dikembalikan pada posisi tetap bila ada | Posisi judul 404 **teramati per rute**, bukan aturan umum: untuk `/dashboard/cli-tools/<id-tidak-valid>` Next dari server menaruh 404 **sebelum** judul aplikasi (sama dengan `title="first"`), sedangkan `*` menaruh sesudah. Tabel ukur ada di `BOOT_DATA_DESIGN.md` §5. Teks judul tetap dibandingkan lewat `page.title()` |
| Aturan 404 juga cocok pada `<title>404</title>` hasil re-emit | Tanpa itu NORMALIZE tidak idempoten: compare menjalankannya di atas kandidat yang sudah dinormalisasi saat capture, dan pass kedua membuang judul yang baru saja ditulis pass pertama |

## 11. Yang **tidak** berubah

- `src/**` di repo utama: nol perubahan.
- Versi library: React 19.2.4, react-dom 19.2.4, Tailwind 4.3.5, zustand 5.1.0,
  recharts 3.11.1, monaco 0.57.0, @xyflow/react 12.12.1, @dnd-kit 6.3.1/9.0.0/10.0.0/3.2.2,
  styled-jsx 5.1.6, marked 18.3.0, uuid 13.0.0, material-symbols 0.44.12.
- Font: 8 woff2 identik, `@font-face Inter Fallback` (`ascent-override: 90.44%`,
  `size-adjust: 107.12%`) dari stylesheet Next.
- `RuntimeI18nProvider` (double-RAF pada perubahan rute) disalin apa adanya.

## 12. Hasil compare

Aturan tetap: golden dari server Next asli, kandidat `vite preview`, **port sama** di setiap
run. `window.location.origin` dirender sebagai teks di kartu contoh (`localEndpoint`) dan di
halaman callback (`window.location.href`), jadi beda port = beda piksel tanpa beda UI.

> **Nomor port berbeda antar-run, bukan konfigurasi tetap.** Angka di paragraf berikutnya tidak
> konsisten dengan run lain di dokumen ini maupun di `tests/ui-baseline/`: 20141 di sini, 20131
> + proxy `/api` 20132 untuk set 32-state, dan 20130 di `compare-report.md` /
> `interaction-audit-report.md`. Tiap run memakai pasangan sendiri; yang mengikat hanya aturan
> "golden dan kandidat di port yang sama", dan **tabel hasil di bawah** (`Set | Cakupan | Hasil`)
> adalah catatan pengikat run, bukan nomor port. Jangan menyimpulkan satu konfigurasi port global
> dari angka mana pun.

| Set | Cakupan | Hasil |
|---|---|---|
| **Semua 32 state** | **192 tangkapan** | **156 identik**, 36 sisa = **6 rute golden server** × 6 kombinasi. Enam rute itu adalah isi set golden, bukan enam halaman server: hanya **4** halaman server yang `async`/memakai `getMachineId()` (§9) |
| 19 state halaman klien | 114 tangkapan | **108 identik**, 6 sisa = `dashboard` (halaman server, §9) |
| 8 state yang belum pernah 0 | 48 tangkapan | **48 identik** setelah perbaikan §10 |

Set penuh diambil dengan golden dari server Next **asli** (`node custom-server.js`, `DATA_DIR`
nyata) di port 20131; kandidat `vite preview` juga di 20131 dengan proxy `/api` ke instance
Next kedua di 20132 yang memakai `DATA_DIR` sama. Alasannya: `/api/cli-tools/antigravity-mitm`
hanya didaftarkan `custom-server.js` (`src/dashboardGuard.js:77`), bukan oleh `next start`.
Golden yang dicapture lewat `next start` membuat tombol "Start Server" di `/dashboard/cli-tools/mitm`
ter-render `disabled` — artefak server yang salah, bukan beda UI. Setelah dicapture dari
custom-server, `mitm` **identik di keenam kombinasi**.

36 sisa itu semuanya rute yang belum ada di SPA: kandidat jatuh ke `*` dan merender 404 shell
(`next-error-h1`, tanpa `<aside>`, nol request API), golden merender halaman penuh dengan
sidebar. `<title>` tab tetap sama, jadi `titleDiff` = 0 di seluruh 36.

Set kedua: `login`, `login-fail`, `landing`, `callback`, `not-found`, `not-found-root`,
`media-combo-tts`, `media-combo-image`. Sebelum perbaikan terakhir semua 48 berbeda
(DOM `<head>`, style inline, atau 50 px teks port).

Dua bug harness yang ditemukan saat mengukur set kedua:

1. **NORMALIZE tidak idempoten.** Aturan 404 hanya cocok pada `<title>404:</title>`, padahal
   ia sendiri menulis ulang tag itu jadi `<title>404</title>`. Golden tersimpan dinormalisasi
   sekali saat capture lalu sekali lagi saat compare, jadi bentuk yang sudah dikanonikalkan
   kehilangan judulnya di pass kedua. Regex sekarang menerima kedua bentuk.
2. **Golden lama dinormalisasi oleh versi aturan yang lossy.** Aturan entity `&quot;` belum
   ada saat golden itu dibuat, jadi tanda `;` setelah `&quot;` sudah dimakan di berkas
   tersimpan. Golden set kedua karena itu **dicapture ulang** dengan harness sekarang, bukan
   dinormalisasi ulang.

Sisa yang diketahui dan **bukan** beda UI: tidak ada pada set kedua. Pada set penuh, satu-satunya
sisa adalah 6 rute server yang memang belum diport (§9).

### `mitm` — artefak server, sudah dibuktikan

`/dashboard/cli-tools/mitm` (`MitmServerCard.js:236`): `disabled={loading || !status || …}`,
dan `status` hanya terisi bila `GET /api/cli-tools/antigravity-mitm` berhasil
(`dashboardGuard.js:77` — rute itu milik custom-server). Golden versi `next start` memberi
`disabled=""`; golden dari custom-server memberi tombol aktif dan hasilnya identik di semua
kombinasi. Jadi jangan pernah menilai state ini dari `next start`.

