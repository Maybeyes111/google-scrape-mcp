# google-scrape-mcp — Rust edition

An MCP (Model Context Protocol) server that gives AI agents real Google
results **without an API key**. This is the Rust port of
[google-scrape-mcp](../README.md) by **Faras Malik Hamdani Suarta
([@Maybeyes111](https://github.com/Maybeyes111))**: a single static-ish
binary, stdio JSON-RPC, no Python runtime, no browser download.

- HTTP via [`wreq`](https://crates.io/crates/wreq) (BoringSSL) with
  Chrome TLS/HTTP2 emulation and a consistent Chrome 159 header profile
- HTML parsing with `scraper`, RSS with `quick-xml`
- 24 tools: 22 at parity with the Python edition + `google_dork` and
  `google_multi_search`

**Honest status, always.** Every tool returns
`status: ok | blocked | rate_limited | limited | empty | error`. When
Google serves a captcha / sorry / consent page, you get `blocked` —
never fabricated or silently-empty results. Captchas are **never**
bypassed or solved.

## Quick start

Prerequisites: Rust stable, plus `cmake`, `clang` and `perl` (BoringSSL
is compiled from vendored source).

```bash
cd rust
cargo build --release
./target/release/google-scrape-mcp   # speaks MCP JSON-RPC over stdio
cargo test                           # unit tests (parsers/dork/block/session)
```

Point any MCP harness at the binary. Generic stdio config:

```json
{
  "mcpServers": {
    "google-scrape": {
      "command": "/absolute/path/to/rust/target/release/google-scrape-mcp",
      "env": { "GOOGLE_SCRAPE_MIN_INTERVAL": "1.0" }
    }
  }
}
```

Claude Code, OpenCode, Cursor and other harnesses: see
[`docs/INTEGRATION.md`](../docs/INTEGRATION.md).

## Tools (24)

| Tool | Path | Notes |
|---|---|---|
| `google_search` | dispatcher, 9 tabs | web/images/videos/news/books/shopping/scholar/patents/ai + pagination |
| `google_web_search` | SERP HTTP | adaptive multi-strategy parser |
| `google_image_search` | `tbm=isch` | direct image + page URLs, sizes |
| `google_video_search` / `google_books_search` / `google_shopping_search` | `tbm=vid/bks/shop` | shopping product URLs are JS-rendered, best-effort |
| `google_news_search` / `google_news_homepage` | News RSS | most reliable, rarely blocked |
| `google_scholar_search` / `google_scholar_cited_by` | HTTP | often 429 → honest `blocked` |
| `google_patents_search` | XHR JSON | stable |
| `google_finance_quote` / `google_fx_rate` / `google_kurs_bi` | Finance / SERP widget / Bank Indonesia | ticker normalization (`USDIDR` → `USD-IDR`) |
| `google_translate` / `google_suggest` | gtx JSON / autocomplete | stable |
| `google_trends_daily` / `google_trends_interest` | RSS / explore API | interest often `limited` |
| `google_ai_mode` | `udm=50` | answer is JS-streamed → often `limited` |
| `google_crawl` | any URL | title, meta, text, outbound links |
| `google_help` / `google_status` | local / probe | status includes session diagnostics |
| `google_dork` | structured operators | `site: filetype: intitle: inurl: intext: inanchor: "exact" -exclude after: before:` |
| `google_multi_search` | up to 20 queries | concurrency ≤ 4, per-query status, retry only on `rate_limited` |

## How it deals with Google's WAF (research-backed)

The policies come from measured behaviour documented in
[`RESEARCH.md`](../RESEARCH.md). In short: RSS/JSON surfaces are almost
never blocked; raw HTTP `/search` from a flagged IP gets a JS
challenge; fresh session cookies + coherent navigation metadata help;
blocks decay when traffic stops; a burned session identity stays
rejected until rotated.

Implemented in the Rust edition:

1. **Structural block detection** (`src/block.rs`): captcha form id,
   `action="/sorry…"`, "unusual traffic", consent redirects, JS shell
   with a size guard, HTTP 429/403. Raw substrings like `/sorry/index`
   inside a healthy SERP's JS bundle are *not* treated as blocks.
2. **One consistent Chrome identity**: UA, `sec-ch-ua` client hints,
   platform, Accept, `sec-fetch-*` per context (navigation vs XHR),
   `priority`, and Chrome header order. No random UA rotation — a
   mismatched profile is a bot signal.
3. **Session warm-up**: before the first search-family request (and
   once per `GOOGLE_SCRAPE_WARM_TTL`, default 600s) the client loads
   the Google homepage once so the cookie jar holds real session
   cookies, then sends SERP requests with a same-origin `Referer`.
4. **Cookie bootstrap import**: bring cookies from your own browser
   session that already passes — `GOOGLE_SCRAPE_COOKIES="NID=…; AEC=…"`
   or `GOOGLE_SCRAPE_COOKIE_FILE=cookies.json` (`{"NID":"…",…}`).
   Values are never logged; `google_status` only reports that import
   is active.
5. **Burned-session rotation**: after `GOOGLE_SCRAPE_ROTATE_AFTER`
   (default 2) consecutive captcha/sorry/JS-challenge blocks, the
   cookie jar is replaced with a fresh session and warm-up repeats.
   Cooldowns are *not* cleared — rotation is a clean identity after
   the cooldown, not a rate-limit dodge.
6. **Adaptive cooldown + backoff**: blocks are recorded per endpoint
   family (search/scholar/finance) with exponential cooldown
   (default 60s base, capped 1h); later calls fail fast with
   `rate_limited` + `cooldown_left_secs` instead of hammering Google.
   429/503 retries honour `Retry-After`. Captcha/consent is never
   retried.
7. **Your own proxy**: `GOOGLE_SCRAPE_PROXY` (or `HTTPS_PROXY` /
   `ALL_PROXY`) routes everything through one explicit proxy
   (`http://`, `https://`, `socks5://`, optional `user:pass@`).
   There is no built-in rotating pool — free/datacenter pools measured
   mostly dead or rejected; a residential proxy you control works best.
   Diagnostics show only scheme + host, never credentials.
8. **Throttle + cache**: global minimum interval (default 1s) plus up
   to 35% jitter, also inside `google_multi_search`; TTL cache
   (default 600s) so repeated queries are not repeated requests.
9. **Diagnostics**: `google_status` reports session generation,
   consecutive/total block counts by kind, last block, warm-up state,
   proxy (redacted), cookie-import state, cache and cooldowns.
   `probe=false` = local status only, zero requests.
10. **Multi-strategy parsers**: several independent SERP extraction
    strategies with dedupe, so a markup change degrades gracefully
    instead of returning empty.

### Known gaps (honest)

- **No browser fallback.** The Python edition renders JS with
  Camoufox; Rust is HTTP-only. Scholar, AI Mode, trends interest and
  challenged SERPs can return `limited`/`blocked` where Python would
  succeed after a 5–15s render.
- TLS emulation profile is Chrome 149 (wreq-util) while headers claim
  Chrome 159; that version skew is a possible signal.
- From a datacenter IP, Google may still answer `/sorry` captcha.
  That is reported, not bypassed. A home/residential IP or your own
  residential proxy is the practical fix.

## Configuration

| Env | Default | Meaning |
|---|---|---|
| `GOOGLE_SCRAPE_MIN_INTERVAL` | `1.0` | min seconds between requests (+ ≤35% jitter) |
| `GOOGLE_SCRAPE_TIMEOUT` | `25` | request timeout (s) |
| `GOOGLE_SCRAPE_CACHE_TTL` / `GOOGLE_SCRAPE_CACHE_MAX` | `600` / `256` | response cache |
| `GOOGLE_SCRAPE_RETRIES` | `2` | total attempts for 429/503 (1–5) |
| `GOOGLE_SCRAPE_BLOCK_COOLDOWN` | `60` | per-family block cooldown base (s, exponential, ≤3600) |
| `GOOGLE_SCRAPE_BACKOFF_BASE` | `2.0` | exponential backoff base (s) |
| `GOOGLE_SCRAPE_MULTI_CONCURRENCY` | `4` | multi-search concurrency cap (≤4) |
| `GOOGLE_SCRAPE_WARMUP` | `1` | homepage warm-up before search family (`0` disables) |
| `GOOGLE_SCRAPE_WARM_TTL` | `600` | warm-up freshness window (s) |
| `GOOGLE_SCRAPE_ROTATE_AFTER` | `2` | consecutive hard blocks before session rotation (`0` disables) |
| `GOOGLE_SCRAPE_COOKIES` / `GOOGLE_SCRAPE_COOKIE_FILE` | — | bootstrap cookie import |
| `GOOGLE_SCRAPE_PROXY` | — | single proxy URL (falls back to `HTTPS_PROXY`/`ALL_PROXY`) |
| `GOOGLE_SCRAPE_HTTP1` | — | `1` forces HTTP/1.1 (proxies that hang h2) |
| `GOOGLE_SCRAPE_EXTRA_CA` / `SSL_CERT_FILE` | — | extra CA bundle for TLS-intercepting networks |

## Troubleshooting

- **`blocked` / captcha on web search, but suggest/news work** —
  normal on flagged/datacenter IPs. Wait out the cooldown
  (`google_status` shows it), lower the rate, import bootstrap
  cookies from your own browser, or set `GOOGLE_SCRAPE_PROXY` to a
  residential proxy you control. RSS tools keep working meanwhile.
- **`rate_limited` with `cooldown_left_secs`** — the client is
  protecting the session on purpose. Wait; do not loop.
- **`limited` on scholar / AI Mode / trends interest** — those need
  JS rendering; use the Python edition for those, or the RSS
  alternatives.
- **Build fails in `btls-sys`** — install `cmake`, `clang`, `perl`
  and a C/C++ compiler. Windows/macOS builds are untested.
- **`UnknownIssuer` behind a corporate proxy** — set
  `GOOGLE_SCRAPE_EXTRA_CA` to your network's CA bundle; verification
  stays on.

## Layout

```
rust/
├── Cargo.toml
├── README.md
├── src/
│   ├── main.rs     # MCP stdio JSON-RPC (initialize/ping/tools/*)
│   ├── schema.rs   # 24 tool definitions
│   ├── tools.rs    # tool implementations + dispatcher
│   ├── client.rs   # session: warm-up, rotation, proxy, throttle, cache, cooldown
│   ├── parsers.rs  # adaptive SERP/RSS/JSON/finance parsers
│   ├── block.rs    # structural captcha/sorry/consent/JS-shell detection
│   └── dork.rs     # structured dork query builder
└── tests/fixtures/ # SERP HTML + RSS fixtures
```

Binary size ≈ 9.9 MiB (BoringSSL included), dynamically links
`libstdc++.so.6` on Linux. `wreq`/`wreq-util` versions are pinned.

## Author & license

By **Faras Malik Hamdani Suarta** ([@Maybeyes111](https://github.com/Maybeyes111)).
MIT, see [LICENSE](../LICENSE). Scraping Google Search violates
Google's Terms of Service; you run this at your own risk.
