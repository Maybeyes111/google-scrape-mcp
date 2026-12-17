# Integrating google-scrape-mcp into your agent harness

google-scrape-mcp is a standard **stdio MCP server**: your harness
spawns the process, speaks JSON-RPC over stdin/stdout, and gets 24
Google tools (search, news, scholar, patents, finance, trends,
dorking, multi-search…) with honest `ok | blocked | rate_limited |
limited | empty | error` statuses. No API key, no account.

Two editions, same tool names:

| Edition | Run command | Best for |
|---|---|---|
| Rust (`rust/`) | `./rust/target/release/google-scrape-mcp` | single binary, tinkerers, low footprint |
| Python (repo root) | `google-scrape-mcp` (pip) | JS-heavy surfaces (scholar, AI Mode) via Camoufox browser fallback |

Author: **Faras Malik Hamdani Suarta** ([@Maybeyes111](https://github.com/Maybeyes111)).

## 1. Build / install

Rust edition (needs Rust stable + `cmake` + `clang` + `perl`):

```bash
git clone https://github.com/Maybeyes111/google-scrape-mcp
cd google-scrape-mcp/rust
cargo build --release
# binary: target/release/google-scrape-mcp
```

Python edition:

```bash
pip install -e ".[browser]"   # or plain -e . for HTTP only
camoufox fetch                # one-time browser download
```

Smoke-test the binary by hand before wiring a harness:

```bash
printf '%s\n%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"manual","version":"0"}}}' \
  '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
  | ./target/release/google-scrape-mcp
```

You should see a `serverInfo` reply and a list of 24 tools.

## 2. Harness configs

Replace `/absolute/path/to/google-scrape-mcp` with your binary path
(Rust) or use `google-scrape-mcp` as the command (Python, if on PATH).

### Claude Code

```bash
claude mcp add google-scrape -- /absolute/path/to/google-scrape-mcp
```

or in `.mcp.json` at your project root:

```json
{
  "mcpServers": {
    "google-scrape": {
      "command": "/absolute/path/to/google-scrape-mcp",
      "env": { "GOOGLE_SCRAPE_MIN_INTERVAL": "1.0" }
    }
  }
}
```

### OpenCode

In `opencode.json`:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "google-scrape": {
      "type": "local",
      "command": ["/absolute/path/to/google-scrape-mcp"],
      "environment": { "GOOGLE_SCRAPE_MIN_INTERVAL": "1.0" },
      "enabled": true
    }
  }
}
```

### Cursor

In `.cursor/mcp.json` (project) or `~/.cursor/mcp.json` (global):

```json
{
  "mcpServers": {
    "google-scrape": {
      "command": "/absolute/path/to/google-scrape-mcp",
      "env": { "GOOGLE_SCRAPE_MIN_INTERVAL": "1.0" }
    }
  }
}
```

### Any other stdio MCP client

The contract is plain MCP over stdio: spawn the command, send
`initialize`, then `tools/list` / `tools/call`. If your harness takes
a command + args + env map, that is all you need. There is no HTTP
port, no daemon, and no state outside the process (plus an in-memory
cache), so multiple harnesses can each spawn their own copy — just
remember each copy throttles independently, so don't point five
agents at Google from one IP and expect mercy.

## 3. Teach your agent to use it well

Call `google_help` once; it returns the tool map and usage patterns.
The short version worth putting in a system prompt:

- Cheap and stable first: `google_suggest`, `google_news_search`
  (RSS), `google_patents_search`, `google_trends_daily` are almost
  never blocked.
- Research flow: `google_web_search` → `google_crawl` on the hits.
- Targeted files/sites: `google_dork` with `site`, `filetype`,
  `exact_phrase`, `exclude`, `date_after`…
- Many queries: `google_multi_search` (≤20, concurrency ≤4, status
  per query). The global throttle still applies.
- Respect the status contract: `blocked`/`rate_limited` means stop
  and wait or fall back to RSS — never retry in a loop. `limited`
  means the surface needs JS; switch tools instead of hammering.

## 4. Tuning for your network

All tuning is environment variables; set them in the harness `env`
block. The ones that matter most:

| Env | When |
|---|---|
| `GOOGLE_SCRAPE_MIN_INTERVAL=2.0` | shared/flagged IP: slower is safer |
| `GOOGLE_SCRAPE_PROXY=socks5://user:pass@host:port` | route via your own residential proxy |
| `GOOGLE_SCRAPE_COOKIES="NID=…; AEC=…"` | bootstrap cookies from your own browser session |
| `GOOGLE_SCRAPE_COOKIE_FILE=/path/cookies.json` | same, from a JSON file `{"NID":"…"}` |
| `GOOGLE_SCRAPE_WARMUP=0` | disable homepage warm-up (faster first call, colder session) |
| `GOOGLE_SCRAPE_ROTATE_AFTER=3` | rotate the session jar after N consecutive hard blocks |
| `GOOGLE_SCRAPE_HTTP1=1` | proxy/middlebox hangs HTTP/2 |
| `GOOGLE_SCRAPE_EXTRA_CA=/path/ca.pem` | TLS-intercepting corporate network |

Full table: [`rust/README.md`](../rust/README.md#configuration).

Check what the server sees with `google_status` (`probe=false` for
local-only): session generation, block counts by kind, warm-up state,
proxy (redacted), cache, and per-family cooldowns.

## 5. Troubleshooting

- **Tools don't appear** — wrong binary path, or the binary isn't
  executable. Run the smoke test above; the server logs to stderr,
  stdout is reserved for JSON-RPC.
- **`blocked` on web search only** — your IP is flagged for
  `/search`; RSS tools still work. Wait out the cooldown, import
  bootstrap cookies, or use your own residential proxy. Captchas are
  reported, never solved.
- **`limited` on scholar/AI Mode** — JS-streamed surfaces; use the
  Python edition's browser engine for those.
- **Everything slow** — that's the throttle doing its job
  (`GOOGLE_SCRAPE_MIN_INTERVAL` + jitter). Lower it only on an IP
  with good reputation.

## 6. Hacking on it

The Rust edition is deliberately small and readable:
`client.rs` (session/WAF policy), `block.rs` (structural block
detection), `parsers.rs` (adaptive SERP parsing), `dork.rs`,
`tools.rs`, `schema.rs`, `main.rs` (stdio JSON-RPC). The research
behind the anti-block policies is in [`RESEARCH.md`](../RESEARCH.md);
agent-facing guidance in [`AGENT_GUIDE.md`](../AGENT_GUIDE.md).
`cargo test` runs the unit suite against saved fixtures — add a
fixture when Google changes markup, and a parser strategy to match.

Scraping Google Search violates Google's Terms of Service; you run
this at your own risk. MIT licensed.
