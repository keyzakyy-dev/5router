# Audit READ-ONLY: kontrak HTTP untuk route `cli-tools/[toolId]` tidak valid

Audit ini **tidak mengubah apa pun**. Semua pengukuran memakai salinan fixture di `/tmp/b14`;
`tests/spike/data` dan semua baseline tidak disentuh (sha256 tiga salinan `db/data.sqlite`
identik sebelum dan sesudah).

## Verifikasi Git

| | Awal | Akhir |
|---|---|---|
| `HEAD` | `5ae63d22847e07042e235b40e1d926b65e509013` | idem |
| staged | kosong | kosong |
| modified (tracked) | kosong | kosong |
| untracked | `?? tests/ui-baseline/`, `?? web/` | idem |
| sha256 `git status --porcelain` | `20fe0e5c…50a25ac` | idem |
| stash | 0 | 0 |

308 file lama di `tests/ui-baseline/` (termasuk `compare-report.md`, `compare-server-routes.raw.md`,
`interaction-audit-report.md`, `golden/`, `golden-server-routes/`) di-hash gabungan, **tanpa**
laporan ini: `02efd5a96eed0063f180e83ac043f4c29d61dcc61db2981b7e4bb0277050d1b6` — identik dengan
nilai awal audit. Ketiga salinan `db/data.sqlite` (`tests/spike/data`, `/tmp/b14/fixture`,
`/tmp/b14/work`) juga `2d0baeb1…a90744`. Laporan ini satu-satunya file baru.

## 1. Bukti kode

**Next — route utama.** `src/app/(dashboard)/dashboard/cli-tools/[toolId]/page.js:6-11`

```js
export default async function ToolDetailPage({ params }) {
  const { toolId } = await params;
  if (!CLI_TOOLS[toolId]) notFound();      // :8  — guard SEBELUM fetch apa pun
  const machineId = await getMachineId();
  return <ToolDetailClient toolId={toolId} machineId={machineId} />;
}
```

- Guard memakai konstanta murni `CLI_TOOLS` (`src/shared/constants/cliTools.js`, 26 key).
  Tidak ada I/O, tidak ada jaringan. Sumber kebenaran validitas `toolId`.
- Guard berjalan **di server, sebelum HTML dikirim** → Next menjawab `404` + dokumen 404.
- Tidak ada `not-found.js` di mana pun (`find src/app -name 'not-found.js'` → kosong), jadi yang
  dipakai adalah 404 bawaan App Router.

**Auth lebih dulu.** `src/dashboardGuard.js:241-283` (`proxy()`), dipanggil dari
`src/proxy.js:1`. Untuk `pathname.startsWith("/dashboard")` tanpa cookie valid →
`NextResponse.redirect(new URL("/login", request.url))`. **Middleware berjalan sebelum render**,
jadi tanpa sesi jawabannya `307 → /login` (diukur, lihat §2), bukan `404`.

**SPA — route + boundary.** `web/src/main.jsx:66,71,94`

```jsx
<Route element={<DashboardLayout><NotFoundBoundary key={pathname}><Outlet /></NotFoundBoundary></DashboardLayout>}>
  <Route path="/dashboard/cli-tools/:toolId" element={<ToolDetailPage />} />   // :71
  <Route path="*" element={<NotFound />} />                                     // :94
```

`NotFoundBoundary` (`web/src/main.jsx:44-52`) menangkap sentinel `NEXT_NOT_FOUND`, dan
`web/src/shims/server-pages.jsx:31-33` melemparnya untuk `toolId` yang tidak ada. Jadi SPA
**merender** 404 di dalam `DashboardLayout`, tapi itu terjadi **di klien**. Server statis
(`vite preview`, dan server Rust mana pun yang menyajikan `index.html` tanpa route table)
membalas `200` untuk setiap path.

**Catatan status mentah.** Untuk `/dashboard/cli-tools/nope` dengan sesi valid, Next mengirim
`HTTP/1.1 404` tetapi `<body>` mentahnya hanya berisi flight payload; `<aside>` = 0 pada HTML
mentah, dan `next-error-h1` hanya muncul di dalam payload RSC. Jadi HTML server saja **tidak**
cukup untuk mereproduksi tampilan; dokumen SPA (cangkang + render klien) memang jalur yang
menghasilkan markup akhir. Yang hilang dari SPA murni hanyalah **kode status**.

**Dokumen rencana.** `web/BOOT_DATA_DESIGN.md:99-125` sudah memutuskan guard pindah ke komponen
rute (`throw new Error("NEXT_NOT_FOUND")`), dan tabelnya (:106-109) menyatakan
`/dashboard/cli-tools/nope` → 404, `<aside>` **tidak ada**. `web/UI_CHANGELOG.md:178-179`
menyatakan halaman server "belum dirutekan; implementasi menunggu server Rust".

## 2. Pengukuran (fixture sama, `TZ=UTC`, sesi valid kecuali disebut)

`curl` untuk status; Playwright untuk DOM akhir.

| URL | Next status | SPA status | `<aside>` | `<title>` | `.next-error-h1` | `robots` |
|---|---|---|---|---|---|---|
| `/dashboard/cli-tools/nope` | **404** | **200** | 2 / 2 | sama (404 dulu) | 1 / 1 | `noindex` / `noindex` |
| `/dashboard/cli-tools/claude` | 200 | 200 | 2 / 2 | sama | 0 / 0 | — |
| `/dashboard/media-providers/nonexistent-kind` | **404** | **200** | 2 / 2 | sama | 1 / 1 | `noindex` |
| `/dashboard/does-not-exist` | **404** | **200** | 0 / 0 | sama | 1 / 1 | `noindex` |

Tanpa cookie:

| URL | Next | SPA |
|---|---|---|
| `/` | `307 → /dashboard` | `200` |
| `/dashboard` | `307 → /login` | `200` |
| `/dashboard/cli-tools/nope` | `307 → /login` | `200` |

**Kesimpulan §2:** semua yang terlihat sudah setara. Yang berbeda ada dua, keduanya transport,
bukan UI: (a) **kode status HTTP** 404 vs 200; (b) **redirect auth** 307 yang SPA tidak punya.

## 3. Temuan yang membalik catatan sebelumnya

`web/BOOT_DATA_DESIGN.md:109` menyatakan `/dashboard/cli-tools/nope` → `<aside>` **tidak ada**.
Itu **salah** menurut pengukuran di atas: dengan sesi valid, `aside` = 2 (sama dengan SPA).
Yang tidak punya `<aside>` hanya path yang tidak cocok dengan route mana pun
(`/dashboard/does-not-exist`, `aside` = 0) — itu `*` di luar dashboard, bukan kasus `toolId`.

Untuk kasus `toolId` tidak valid, Next **tetap di dalam layout dashboard**; 404-nya adalah
swap segmen di dalam layout, seperti yang sudah dilakukan `NotFoundBoundary` SPA. Jadi:

- **Layout:** dipertahankan (sidebar hadir). Jangan ikuti tabel `BOOT_DATA_DESIGN.md:109`. Itu hanya berlaku untuk path di luar route (`*`).
- **Title:** dokumen punya dua `<title>`: `404: This page could not be found.` **lalu**
  `9Router - AI Infrastructure Management`. SPA sudah persis sama (`title="first"` di
  `NotFoundBoundary`), sedangkan `*` memakai `title="last"` (`web/src/main.jsx:66,94`).
- **Markup:** `.next-error-h1` + `<style>` exception + `robots=noindex` — sudah identik.

Satu-satunya beda markup yang tersisa adalah pada `/dashboard/does-not-exist`: Next menghasilkan
**tiga** `<title>` (satu di head dokumen + dua dari render), SPA dua. Bukan kasus `toolId`;
dicatat, tidak diperbaiki.

## 4. Apakah 404 kontrak yang perlu dipertahankan?

Ya, dan layak dipertahankan karena murah:

- `curl -f`, monitor uptime, crawler, dan `fetch()` yang memeriksa `res.ok` semuanya membedakan
  404 dari 200. Route `/dashboard/cli-tools/claude` (200) dan `/dashboard/cli-tools/nope` (404)
  harus bisa dibedakan tanpa menjalankan JS.
- Biayanya satu baris di route table: `toolId ∉ CLI_TOOLS` → 404. Tidak ada state, tidak ada I/O.
- Risiko jika dibiarkan: sedang. Bukan kebocoran, bukan bypass auth; hanya kontrak HTTP yang
  salah untuk klien non-browser.

Kontrak yang harus dipegang, untuk `toolId` tidak valid **dengan sesi valid**:

1. status `404`;
2. cangkang SPA tetap disajikan (bukan halaman 404 polos tanpa sidebar);
3. render klien menghasilkan markup 404 yang sudah ada;
4. `<title>` 404 lebih dulu, lalu judul aplikasi;
5. `robots=noindex` ditambahkan `not-found.jsx`.

Poin 2 penting: kalau server Rust menjawab `404` dengan **dokumen 404 Next mentah** (seperti
`nope2.html`, `<body>` flight-only tanpa `<aside>`), yang terlihat di browser akan berbeda dari
sekarang. Server harus menjawab `404` **sambil** menyajikan `index.html` yang sama.

## 5. Lapisan yang tepat

**Route table server** — satu-satunya tempat yang bisa menghasilkan status. Bukan komponen UI:
komponen hanya melihat URL setelah dokumen `200` dikirim, dan `history.replaceState` tidak
mengubah status respons.

Bentuk yang disarankan (dokumentasi saja, bukan implementasi):

```
GET /dashboard/cli-tools/:toolId
  auth?  tidak  -> 307 /login            (paritas dashboardGuard.js:273-279)
  toolId ∈ CLI_TOOLS?
    ya   -> 200 + index.html
    tidak-> 404 + index.html             (cangkang sama, biar klien yang render 404)
```

## 6. Blocker

**Tidak ada route table server Rust di repositori ini.** Bukti:

- `find . -name 'Cargo.toml' -o -name '*.rs' -not -path './node_modules/*'` → kosong.
- Kata "rust" hanya muncul di `web/BOOT_DATA_DESIGN.md` dan `web/UI_CHANGELOG.md` sebagai
  rencana ("menunggu server Rust", "di produksi … dilayani server Rust").
- Tidak ada manifest route (`*routes*.json`, `*route*manifest*`) di luar `tests/`.

Konsekuensinya: implementasi 404 tidak bisa ditulis sekarang tanpa mengarang. Yang bisa
ditetapkan sekarang adalah **kontraknya** (§4) + lokasinya (§5).

Keputusan yang diperlukan sebelum implementasi:

1. **Sumber daftar `toolId` valid di server.** `src/shared/constants/cliTools.js` adalah JS;
   server Rust tidak bisa membacanya. Pilih salah satu: (a) table di-generate saat build dari
   `cliTools.js`, (b) ditulis tangan di Rust dan dijaga test paritas, (c) endpoint/asset JSON
   yang dibaca saat start. Ini memblokir karena salah pilih berarti daftar valid ganda.
2. **Apakah 307 auth ikut dipindah.** Sekarang SPA melayani `/dashboard` tanpa sesi sebagai
   `200` + redirect klien. Kalau route table sudah ada, memindahkan guard auth ke sana sekaligus
   lebih murah daripada dua putaran. Di luar lingkup 404, tapi satu keputusan.
3. **Bentuk respons 404.** `404 + index.html` (rekomendasi, mempertahankan `<aside>` dan markup
   yang sudah lulus baseline) vs dokumen 404 Next mentah. Rekomendasi jelas yang pertama.

## 7. Bisakah tanpa menyentuh frontend atau Sesi A?

**Ya.** Semua yang diperlukan ada di server:

- `toolId` valid = 26 key `CLI_TOOLS`; daftarnya sudah lengkap dan stabil.
- Render 404 sudah ada di `web/src/shims/not-found.jsx` + `NotFoundBoundary`
  (`web/src/main.jsx:44-52`) dan sudah terbukti identik.
- Tidak ada breakpoint di komponen: `ToolDetailClient` hanya dipanggil setelah guard.

Satu-satunya hal frontend yang **tidak** boleh diubah adalah `web/src/shims/server-pages.jsx:31-33`
dan `main.jsx:66-71` — keduanya sudah benar. Perbaikan murni aditif di server.

## 8. Rekomendasi

1. Pertahankan 404 sebagai kontrak; implementasikan di route table server Rust.
2. Jawab `404` **sambil** menyajikan `index.html` yang sama; jangan pakai dokumen 404 Next mentah.
3. Perbaiki `web/BOOT_DATA_DESIGN.md:109` (catatan, bukan kode): untuk `cli-tools/<invalid>`,
   `<aside>` **ada**. Itu satu-satunya kesalahan dokumentasi yang ditemukan audit ini.
4. Selesaikan keputusan §6.1 sebelum implementasi; tanpa itu, daftar `toolId` valid akan
   terduplikasi dan bisa menyimpang.
5. Guard auth (`307 → /login`) adalah gap transport kedua yang lebih besar dampaknya daripada
   404. Catat sebagai item terpisah; jangan dicampur ke perubahan 404.

## Reproduksi

```bash
cp -a tests/spike/data/. /tmp/b14/work/
DATA_DIR=/tmp/b14/work PORT=20130 HOSTNAME=127.0.0.1 TZ=UTC \
INITIAL_PASSWORD=spike-test-pw JWT_SECRET=spike-jwt-secret-0123456789abcdef \
API_KEY_SECRET=spike-api-key-secret DISABLE_BACKGROUND_TOKEN_REFRESH=1 node custom-server.js
```

```bash
cd web && NEXT_ORIGIN=http://127.0.0.1:20141 npx vite preview --port 20131 --strictPort
```

```bash
ORIGIN=http://127.0.0.1:20130 node /tmp/b14/probe404.mjs /tmp/b14/next404.json
ORIGIN=http://127.0.0.1:20131 node /tmp/b14/probe404.mjs /tmp/b14/spa404.json
```

## Batasan

- Satu fixture, satu viewport (1440×900), satu sesi.
- Hanya empat URL diukur; `toolId` valid lain tidak diuji ulang.
- Status `307` diukur dengan `curl` tanpa cookie; perilaku dengan cookie kedaluwarsa tidak diuji.
- Route table server Rust belum ada, jadi rekomendasi §5 adalah kontrak, bukan verifikasi.
