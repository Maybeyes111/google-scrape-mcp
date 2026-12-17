# google-scrape-mcp — Port Rust

MCP server stdio untuk scraping Google **tanpa API key**: port Rust dari
google-scrape-mcp Python v0.9.0. JSON-RPC manual di atas `serde_json`,
HTTP `wreq` (BoringSSL, emulasi TLS/HTTP2 Chrome, cookies,
gzip/brotli/deflate/zstd), parsing HTML `scraper`,
RSS `quick-xml`.

Prinsip yang dipertahankan dari versi Python: **status jujur, tidak
mengarang hasil**. Setiap tool mengembalikan
`status: ok | blocked | rate_limited | limited | empty | error`.
Halaman sorry/captcha/consent dilaporkan sebagai `blocked`/`rate_limited`
— bukan hasil kosong — dan captcha **tidak pernah dibypass**.

## Tool (24)

22 tool paritas Python:

| Tool | Jalur | Catatan |
|---|---|---|
| `google_search` | dispatcher 9 tab | web/images/videos/news/books/shopping/scholar/patents/ai + pagination |
| `google_web_search` | SERP HTTP | parser adaptif multi-strategi |
| `google_image_search` | SERP `tbm=isch` | rg_meta → AF_initData → thumbnail |
| `google_video_search` | SERP `tbm=vid` | |
| `google_books_search` | SERP `tbm=bks` | |
| `google_shopping_search` | SERP `tbm=shop` | kartu produk best-effort; URL produk dirender JS |
| `google_news_search` | RSS | paling stabil |
| `google_news_homepage` | RSS | headline teratas |
| `google_scholar_search` | HTTP | sering 429 → status jujur |
| `google_scholar_cited_by` | HTTP | sering blocked |
| `google_patents_search` | XHR JSON | stabil |
| `google_finance_quote` | HTTP + AF_initData | fallback widget FX / web search terlabel |
| `google_fx_rate` | widget SERP | fallback finance quote |
| `google_kurs_bi` | HTTP tabel BI | JS-heavy → bisa `limited` |
| `google_translate` | gtx JSON | stabil |
| `google_suggest` | JSON | stabil |
| `google_trends_daily` | RSS | stabil |
| `google_trends_interest` | explore API | sering menolak non-browser → `limited` |
| `google_ai_mode` | HTTP `udm=50` | jawaban di-stream JS → sering `limited` |
| `google_crawl` | HTTP | title/meta/teks/links URL apa pun |
| `google_help` | lokal | panduan agent |
| `google_status` | probe + lokal | `probe=false` = tanpa request |

2 tool baru khas port Rust (agresif di fitur, bukan flood):

### `google_dork` — dorking terstruktur

Parameter terstruktur disusun jadi query operator, lalu dijalankan sebagai
web search biasa (throttle + deteksi blokir yang sama). Respons menyertakan
`dork_query` hasil susunan dan `operators` yang dipakai.

```jsonc
{
  "query": "laporan tahunan",
  "site": "bi.go.id",            // skema/path/wildcard dibuang otomatis
  "filetype": "pdf",             // titik opsional
  "intitle": "kurs transaksi",   // frasa ber-spasi dikutip otomatis
  "inurl": "transaksi-bi",
  "intext": "USD",
  "inanchor": "unduh",
  "exact_phrase": "kurs jual",   // -> "kurs jual"
  "exclude": ["iklan", "situs judi online"],  // -> -iklan -"situs judi online"
  "date_after": "2026-01-01",    // -> after:2026-01-01 (validasi YYYY-MM-DD)
  "date_before": "2026-12-31",   // -> before:2026-12-31
  "extra_operators": "",         // operator mentah, diteruskan apa adanya
  "num": 10, "start": 0, "hl": "en", "gl": "us"
}
```

### `google_multi_search` — banyak query, konkurensi terbatas

```jsonc
{
  "queries": ["rust mcp", {"query": "berita ai", "tab": "news"}], // maks 20
  "tab": "web", "num": 10, "hl": "en", "gl": "us",
  "concurrency": 4,     // semaphore, dibatasi maks 4 (env bisa menurunkan)
  "max_retries": 1      // retry ekstra KHUSUS rate_limited
}
```

Hasil per query membawa statusnya masing-masing + `summary` hitungan status.
Retry hanya untuk `rate_limited` dengan backoff eksponensial
(`GOOGLE_SCRAPE_BACKOFF_BASE` × 2^n, maks 30 dtk); captcha/consent tidak
pernah di-retry. Throttle global tetap berlaku untuk semua query —
konkurensi membatasi task bersamaan, bukan menaikkan laju request.

## Paritas vs gap

Sama dengan Python: daftar tool, parameter, bentuk hasil, kontrak status,
endpoint RSS/JSON (news, patents, trends RSS, suggest, translate gtx),
normalisasi ticker FX (`USDIDR`/`USD/IDR` → `USD-IDR`, `BBCA`+`IDX`),
fallback finance↔FX, deteksi blokir struktural, cache TTL, throttle.

**Gap (sengaja, dilaporkan jujur sebagai `limited`):**

- **Fallback browser Camoufox tidak diport.** Tool yang di Python diselamatkan
  render JS (scholar, AI mode, trends interest, kurs BI, SERP yang kena
  challenge) di Rust hanya mencoba HTTP; bila markup hasil tidak ada,
  statusnya `limited`/`blocked`, bukan hasil karangan.
- **Pool proxy rotasi tidak diport** (`engine=proxy` → `limited`).
- **Cookie bootstrap dari browser tidak diport** — hanya cookie consent
  standar. Konsekuensinya SERP web lebih sering kena challenge dari IP yang
  sudah ditandai, dibanding jalur fast-path Python.
- Impersonasi TLS sekarang via wreq/BoringSSL (pengganti curl_cffi):
  ClientHello kelas Chrome (GREASE, permute extensions, X25519MLKEM768,
  ALPS, ECH-GREASE), JA4 `t13d1516h2_8daaf6152771_...`. Profil TLS
  wreq-util mentok Chrome149 (config beku sejak v132) sedangkan header
  mengaku Chrome159 — selisih versi itu sinyal yang mungkin dibaca
  Google; efek JA3 ke captcha belum terbukti dari jaringan datacenter.

`engine=browser|proxy` diterima demi kompatibilitas parameter, tapi
mengembalikan `limited` dengan penjelasan, bukan diam-diam jadi HTTP.

## Strategi adaptif anti-WAF (deteksi & hormat, bukan bypass)

1. **Deteksi struktural** (`src/block.rs`): form `id="captcha-form"`,
   `action="/sorry…"`, kalimat "unusual traffic", redirect ke
   `/sorry/`/`consent.google.*`, shell JS "enablejs" (dengan guard ukuran
   agar halaman hasil besar tidak salah klasifikasi), HTTP 429/403.
   Substring mentah seperti `/sorry/index` di bundle JS SERP normal
   **tidak** dianggap blokir.
2. **Profil header Chrome 159 konsisten** (stable Des 2026, satu identitas
   per sesi, tanpa rotasi UA): UA Windows cocok `sec-ch-ua`
   (`"Google Chrome";v="159", "Not/A)Brand";v="8", "Chromium";v="159"`),
   `sec-ch-ua-mobile: ?0`, `sec-ch-ua-platform: "Windows"`, Accept dokumen
   Chrome terkini (image/jxl/avif/webp/apng + signed-exchange),
   `accept-encoding: gzip, deflate, br, zstd` (decoder semua aktif),
   `upgrade-insecure-requests`, `sec-fetch-*` per konteks (navigasi vs
   XHR), `priority`, urutan header ala Chrome. Cookie jar persisten,
   cookie consent tidak dipaksa.
3. **Throttle global**: jeda minimum antar-request
   (`GOOGLE_SCRAPE_MIN_INTERVAL`, default 1 dtk) + jitter acak s.d. 35%.
   Berlaku juga di dalam `google_multi_search`.
4. **Backoff & cooldown**: 429/503 di-retry terbatas dengan backoff
   eksponensial; blokir dicatat per-family endpoint (search/scholar/finance)
   dengan cooldown eksponensial (`GOOGLE_SCRAPE_BLOCK_COOLDOWN`, default
   60 dtk, maks 1 jam) — request berikutnya fail-fast `rate_limited`
   dengan `cooldown_left_secs`, tanpa memukul Google lagi.
5. **Cache TTL** (default 600 dtk, maks 256 entri) agar query berulang
   tidak jadi request berulang. Hanya respons 200 non-blokir yang di-cache.
6. **Parser multi-strategi** (`src/parsers.rs`): h3-di-anchor (klasik +
   modern `LC20lb`), `div.g`, anchor ber-h3, rekonstruksi URL dari `<cite>`
   untuk link `/goto` opaque, dedupe; images/shopping/finance punya rantai
   fallback masing-masing. Markup berubah → strategi lain yang bekerja,
   bukan langsung kosong.
7. **Tidak ada bypass captcha**, tidak ada solver, tidak ada flood.
   Agresifnya di fitur (dorking, multi-search), lajunya tetap sopan.

## Build & run

```bash
# prasyarat: Rust stable + cmake + clang + perl (build BoringSSL)
cargo build --release
./target/release/google-scrape-mcp   # MCP stdio; bicara JSON-RPC per baris
cargo test                            # unit test parser/dork/block/finance
```

Contoh konfigurasi MCP client:

```json
{
  "mcpServers": {
    "google-scrape": {
      "command": "/path/ke/rust/target/release/google-scrape-mcp",
      "env": { "GOOGLE_SCRAPE_MIN_INTERVAL": "1.0" }
    }
  }
}
```

Uji manual:

```bash
printf '%s\n%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"manual","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  | ./target/release/google-scrape-mcp
```

## Env vars

| Env | Default | Arti |
|---|---|---|
| `GOOGLE_SCRAPE_MIN_INTERVAL` | `1.0` | Jeda minimum antar-request (detik) + jitter s.d. 35% |
| `GOOGLE_SCRAPE_TIMEOUT` | `25` | Timeout request (detik) |
| `GOOGLE_SCRAPE_CACHE_TTL` | `600` | TTL cache (detik), `0` = mati |
| `GOOGLE_SCRAPE_CACHE_MAX` | `256` | Maks entri cache |
| `GOOGLE_SCRAPE_RETRIES` | `2` | Total percobaan untuk 429/503 (1–5) |
| `GOOGLE_SCRAPE_BLOCK_COOLDOWN` | `60` | Cooldown dasar per-family saat blocked (detik, eksponensial, maks 3600) |
| `GOOGLE_SCRAPE_MULTI_CONCURRENCY` | `4` | Konkurensi maks multi_search (dibatasi 4) |
| `GOOGLE_SCRAPE_BACKOFF_BASE` | `2.0` | Basis backoff eksponensial (detik) |

## Struktur

```
rust/
├── Cargo.toml
├── README.md
├── src/
│   ├── main.rs     # MCP stdio JSON-RPC manual (initialize/ping/tools/*)
│   ├── schema.rs   # definisi 24 tool (tools/list)
│   ├── tools.rs    # implementasi tool + dispatcher + dork/multi
│   ├── client.rs   # wreq/BoringSSL: throttle+jitter, cache, cooldown, header
│   ├── parsers.rs  # parser adaptif SERP/RSS/JSON/finance/kurs/crawl
│   ├── block.rs    # deteksi captcha/sorry/consent/JS-shell/429/403
│   └── dork.rs     # penyusun query operator dorking
└── tests/fixtures/ # fixture SERP HTML + RSS news/trends untuk unit test
```

## TLS / jaringan intercept (terbukti live 2026-12-16)

- Client menghormati `GOOGLE_SCRAPE_EXTRA_CA` lalu `SSL_CERT_FILE`: CA lokal
  jaringan TLS-intercept sah (proxy korporat/VM) dimasukkan ke trust store
  (root webpki + CA ekstra) tanpa mematikan verifikasi. Tanpa ini:
  `UnknownIssuer`.
- `GOOGLE_SCRAPE_HTTP1=1` memaksa HTTP/1.1 bila proxy menggantung h2.
  Error transport h2 `REFUSED_STREAM` (stream ditolak sebelum diproses)
  otomatis di-retry sekali lewat HTTP/1.1 dengan identitas yang sama;
  respons captcha tetap dilaporkan, tidak dibypass.
- Cookie consent tidak dipaksa (nilai lama membuat SERP menggantung).
- Impersonasi: header/UA/client-hints Chrome 159 penuh + urutan header
  navigasi Chrome (orig_headers wreq), TLS/HTTP2 emulasi Chrome149
  wreq-util di atas BoringSSL. Dari IP datacenter, Google tetap bisa
  menjawab `/sorry` captcha 429 — dilaporkan `blocked`, tidak dibypass.

## Biaya build wreq/BoringSSL

- Build butuh **cmake + clang + perl** (+ compiler C/C++): BoringSSL
  di-compile dari source vendored (~30 MB) via btls-sys/bindgen.
  Windows/macOS belum diuji — ini risiko portabilitas terbesar.
- Binary release ~9,9 MiB (vs ~7,6 MiB stack rustls, +29,5%) dan di
  Linux menaut dinamis `libstdc++.so.6`.
- Versi dipin persis: `wreq =0.16.5`, `wreq-util =0.2.1`.
