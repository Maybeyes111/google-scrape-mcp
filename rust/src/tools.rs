//! Implementasi 24 tool. Kontrak status jujur di semua tool:
//! ok | blocked | rate_limited | limited | empty | error — tidak pernah
//! mengarang hasil; halaman blokir bukan "hasil kosong".

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Semaphore;

use crate::block::BLOCKED_MSG;
use crate::client::{Client, FetchOpts, Resp};
use crate::dork::build_dork_query;
use crate::parsers;

pub struct State {
    pub client: Client,
}

const SEARCH_BASE: &str = "https://www.google.com/search";
const SCHOLAR_BASE: &str = "https://scholar.google.com/scholar";
const BI_KURS_URL: &str = "https://www.bi.go.id/id/statistik/informasi-kurs/transaksi-bi/default.aspx";

// ------------------------------------------------------------- arg utils --

fn arg_str(args: &Value, key: &str, default: &str) -> String {
    args.get(key).and_then(|v| v.as_str()).unwrap_or(default).to_string()
}
fn arg_i64(args: &Value, key: &str, default: i64) -> i64 {
    args.get(key)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
        .unwrap_or(default)
}
fn arg_f64(args: &Value, key: &str, default: f64) -> f64 {
    args.get(key).and_then(|v| v.as_f64()).unwrap_or(default)
}
fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn build_url(base: &str, params: &[(&str, String)]) -> String {
    let mut url = url::Url::parse(base).expect("base URL statis valid");
    {
        let mut qp = url.query_pairs_mut();
        for (k, v) in params {
            qp.append_pair(k, v);
        }
    }
    url.to_string()
}

fn err_value(msg: impl Into<String>) -> Value {
    json!({"status": "error", "error": msg.into(), "results": []})
}

/// engine browser/proxy tidak diport (gap Camoufox/proxy pool) -> limited jujur.
fn engine_gap(engine: &str) -> Option<Value> {
    match engine.to_lowercase().as_str() {
        "auto" | "http" | "" => None,
        "browser" => Some(json!({
            "status": "limited",
            "error": "engine=browser (Camoufox headless) tidak diport ke Rust; pakai engine=auto/http, atau versi Python untuk render JS.",
            "results": [],
        })),
        "proxy" => Some(json!({
            "status": "limited",
            "error": "engine=proxy (pool proxy rotasi) tidak diport ke Rust; pakai engine=auto/http.",
            "results": [],
        })),
        other => Some(err_value(format!("engine tidak dikenal: '{other}' (auto|http|browser|proxy)"))),
    }
}

fn blocked_value(resp: &Resp, query: &str) -> Value {
    let kind = resp.block.unwrap();
    let mut out = json!({
        "status": kind.status(),
        "query": query,
        "http_status": resp.status,
        "url": resp.url,
        "engine": if resp.cached { "cache" } else { "http" },
        "block_kind": kind.as_str(),
        "error": BLOCKED_MSG,
        "results": [],
    });
    if let Some(left) = resp.cooldown_left_secs {
        out["cooldown_left_secs"] = json!((left * 10.0).round() / 10.0);
        out["note"] = json!("Fail-fast: cooldown blokir family ini masih aktif, request tidak dikirim.");
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum SerpKind {
    Web,
    Images,
    Shopping,
    Scholar,
    Ai,
}

/// Alur SERP generik: fetch -> klasifikasi blokir -> parse adaptif -> status.
async fn serp_search(
    state: &State,
    base: &str,
    params: &[(&str, String)],
    query: &str,
    engine: &str,
    kind: SerpKind,
    limit: usize,
    empty_status: &str,
    bypass_cooldown: bool,
) -> Value {
    if let Some(gap) = engine_gap(engine) {
        let mut gap = gap;
        gap["query"] = json!(query);
        return gap;
    }
    let url = build_url(base, params);
    let opts = FetchOpts { bypass_cooldown, ..Default::default() };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => {
            let mut v = err_value(e);
            v["query"] = json!(query);
            return v;
        }
    };
    if resp.block.is_some() {
        return blocked_value(&resp, query);
    }
    if resp.status >= 400 {
        let mut v = err_value(format!("HTTP {} dari {}", resp.status, resp.url));
        v["query"] = json!(query);
        v["http_status"] = json!(resp.status);
        return v;
    }

    let mut out = json!({
        "status": "ok",
        "query": query,
        "http_status": resp.status,
        "url": resp.url,
        "engine": if resp.cached { "cache" } else { "http" },
    });
    if resp.cached {
        out["cached"] = json!(true);
    }

    match kind {
        SerpKind::Web => {
            let parsed = parsers::parse_web(&resp.text);
            merge(&mut out, parsed);
        }
        SerpKind::Images => out["results"] = json!(parsers::parse_images(&resp.text)),
        SerpKind::Shopping => out["results"] = json!(parsers::parse_shopping(&resp.text)),
        SerpKind::Scholar => out["results"] = json!(parsers::parse_scholar(&resp.text)),
        SerpKind::Ai => {
            let parsed = parsers::parse_ai_mode(&resp.text, query);
            merge(&mut out, parsed);
            if out["answer"].is_null() {
                out["status"] = json!("limited");
                out["error"] = json!(
                    "Mode AI (udm=50) tidak memuat jawaban di HTML HTTP — jawaban di-stream via JS. \
                     Fallback browser Camoufox tidak diport; coba google_web_search."
                );
                return out;
            }
            return out;
        }
    }

    if let Some(results) = out["results"].as_array_mut() {
        results.truncate(limit);
        if results.is_empty() {
            if resp.text.contains("did not match") || resp.text.contains("tidak cocok dengan dokumen") {
                out["status"] = json!("empty");
                out["error"] = json!("Google menyatakan tidak ada hasil untuk query ini.");
            } else {
                out["status"] = json!(empty_status);
                out["error"] = json!(if empty_status == "limited" {
                    "Halaman terambil tapi markup hasil tidak ada (kemungkinan butuh JS / challenge halus). \
                     Bukan hasil kosong yang pasti — fallback browser tidak diport."
                } else {
                    "Halaman terambil tapi parser tidak menemukan hasil (markup berubah / shell JS). \
                     Bukan bukti query tidak punya hasil."
                });
            }
        }
    }
    out
}

fn merge(out: &mut Value, parsed: Value) {
    if let (Some(o), Some(p)) = (out.as_object_mut(), parsed.as_object()) {
        for (k, v) in p {
            o.insert(k.clone(), v.clone());
        }
    }
}

fn clamp_num(v: i64, max: i64) -> usize {
    v.clamp(1, max) as usize
}

// ------------------------------------------------------------ SERP tools --

async fn web_like(state: &State, args: &Value, tbm: Option<&str>, kind: SerpKind, max_num: i64, bypass: bool) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 10), max_num);
    let start = arg_i64(args, "start", 0).max(0);
    let mut params: Vec<(&str, String)> = vec![
        ("q", query.clone()),
        ("num", num.to_string()),
        ("start", start.to_string()),
        ("hl", arg_str(args, "hl", "en")),
        ("gl", arg_str(args, "gl", "us")),
    ];
    if let Some(tbm) = tbm {
        params.push(("tbm", tbm.to_string()));
    }
    serp_search(state, SEARCH_BASE, &params, &query, &arg_str(args, "engine", "auto"), kind, num, "empty", bypass).await
}

async fn image_search(state: &State, args: &Value, bypass: bool) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 20), 100);
    let page = arg_i64(args, "page", 1).clamp(1, 10);
    let params: Vec<(&str, String)> = vec![
        ("q", query.clone()),
        ("tbm", "isch".into()),
        ("hl", arg_str(args, "hl", "en")),
        ("gl", arg_str(args, "gl", "us")),
        ("ijn", (page - 1).to_string()),
        ("start", ((page - 1) * num as i64).to_string()),
    ];
    serp_search(state, SEARCH_BASE, &params, &query, &arg_str(args, "engine", "auto"), SerpKind::Images, num, "empty", bypass).await
}

async fn scholar_search(state: &State, args: &Value, bypass: bool) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 10), 20);
    let mut params: Vec<(&str, String)> = vec![
        ("q", query.clone()),
        ("hl", arg_str(args, "hl", "en")),
        ("num", num.to_string()),
        ("start", arg_i64(args, "start", 0).max(0).to_string()),
    ];
    let (yl, yh) = (arg_i64(args, "year_low", 0), arg_i64(args, "year_high", 0));
    if yl > 0 {
        params.push(("as_ylo", yl.to_string()));
    }
    if yh > 0 {
        params.push(("as_yhi", yh.to_string()));
    }
    serp_search(state, SCHOLAR_BASE, &params, &query, &arg_str(args, "engine", "auto"), SerpKind::Scholar, num, "limited", bypass).await
}

async fn scholar_cited_by(state: &State, args: &Value) -> Value {
    let cluster = arg_str(args, "cluster_id", "");
    if cluster.trim().is_empty() {
        return err_value("cluster_id kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 10), 20);
    let params: Vec<(&str, String)> = vec![
        ("cites", cluster.clone()),
        ("hl", arg_str(args, "hl", "en")),
        ("as_sdt", "0,5".into()),
        ("sciodt", "0,5".into()),
        ("num", num.to_string()),
        ("start", arg_i64(args, "start", 0).max(0).to_string()),
    ];
    let mut out = serp_search(state, SCHOLAR_BASE, &params, &cluster, &arg_str(args, "engine", "auto"), SerpKind::Scholar, num, "limited", false).await;
    out["cluster_id"] = json!(cluster);
    out
}

async fn ai_mode(state: &State, args: &Value, bypass: bool) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let params: Vec<(&str, String)> = vec![
        ("q", query.clone()),
        ("udm", "50".into()),
        ("hl", arg_str(args, "hl", "en")),
        ("gl", arg_str(args, "gl", "us")),
    ];
    serp_search(state, SEARCH_BASE, &params, &query, &arg_str(args, "engine", "auto"), SerpKind::Ai, 10, "limited", bypass).await
}

// --------------------------------------------------------------- RSS/JSON --

async fn rss_tool(state: &State, url: String, query: Option<&str>, limit: usize, trends: bool) -> Value {
    let opts = FetchOpts {
        referer: Some(if trends { "https://trends.google.com/".into() } else { "https://news.google.com/".into() }),
        ..Default::default()
    };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    let mut out = json!({
        "status": "ok", "http_status": resp.status,
        "engine": if resp.cached { "cache" } else { "http" },
    });
    if resp.cached {
        out["cached"] = json!(true);
    }
    if let Some(q) = query {
        out["query"] = json!(q);
    }
    if resp.block.is_some() {
        return blocked_value(&resp, query.unwrap_or(""));
    }
    if resp.status >= 400 {
        out["status"] = json!("error");
        out["error"] = json!(format!("HTTP {} dari {}", resp.status, resp.url));
        out["results"] = json!([]);
        return out;
    }
    let parsed = if trends { parsers::parse_trends_rss(&resp.text) } else { parsers::parse_news_rss(&resp.text) };
    match parsed {
        Ok(mut items) => {
            items.truncate(limit);
            if items.is_empty() {
                out["status"] = json!("empty");
            }
            out["results"] = json!(items);
        }
        Err(e) => {
            out["status"] = json!("error");
            out["error"] = json!(format!("RSS parse failed: {e}"));
            out["results"] = json!([]);
        }
    }
    out
}

async fn news_search(state: &State, args: &Value) -> Value {
    if let Some(gap) = engine_gap(&arg_str(args, "engine", "auto")) {
        return gap;
    }
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 20), 100);
    let url = build_url(
        "https://news.google.com/rss/search",
        &[
            ("q", query.clone()),
            ("hl", arg_str(args, "hl", "en-US")),
            ("gl", arg_str(args, "gl", "US")),
            ("ceid", arg_str(args, "ceid", "US:en")),
        ],
    );
    rss_tool(state, url, Some(&query), num, false).await
}

async fn patents_search(state: &State, args: &Value) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let num = clamp_num(arg_i64(args, "num", 10), 100);
    let page = arg_i64(args, "page", 1).max(1) - 1; // API 0-based, di dalam url=
    let mut inner = format!("q={}&dups=language", urlencoding(&query));
    if page > 0 {
        inner += &format!("&page={page}");
    }
    let url = build_url("https://patents.google.com/xhr/query", &[("url", inner), ("exp", String::new())]);
    let opts = FetchOpts { referer: Some("https://patents.google.com/".into()), ajax: true, ..Default::default() };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    if resp.block.is_some() {
        return blocked_value(&resp, &query);
    }
    let mut out = json!({"status": "ok", "query": query, "http_status": resp.status, "engine": "http"});
    match serde_json::from_str::<Value>(&resp.text) {
        Ok(data) => {
            let mut parsed = parsers::parse_patents(&data);
            if let Some(r) = parsed["results"].as_array_mut() {
                r.truncate(num);
                if r.is_empty() {
                    out["status"] = json!("empty");
                }
            }
            merge(&mut out, parsed);
        }
        Err(e) => {
            out["status"] = json!("error");
            out["error"] = json!(format!("Patents parse failed: {e}"));
            out["results"] = json!([]);
        }
    }
    out
}

fn urlencoding(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// --------------------------------------------------------------- finance --

/// USDIDR / USD/IDR / usd-idr -> USD-IDR; BBCA + IDX -> BBCA:IDX.
pub fn normalize_finance_symbol(ticker: &str, exchange: &str) -> String {
    let t = ticker.trim().replace(' ', "").replace('/', "-");
    if !exchange.trim().is_empty() {
        return if t.contains(':') { t } else { format!("{}:{}", t, exchange.trim()) };
    }
    if t.contains(':') {
        return t;
    }
    let up = t.to_uppercase();
    if up.len() == 6 && up.chars().all(|c| c.is_ascii_alphabetic()) {
        return format!("{}-{}", &up[..3], &up[3..]);
    }
    up
}

fn finance_quote<'a>(state: &'a State, args: &'a Value, allow_fallback: bool) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
    Box::pin(async move {
        let ticker = arg_str(args, "ticker", "");
        if ticker.trim().is_empty() {
            return err_value("ticker kosong");
        }
        let hl = arg_str(args, "hl", "en");
        let symbol = normalize_finance_symbol(&ticker, &arg_str(args, "exchange", ""));
        let url = build_url(
            &format!("https://www.google.com/finance/quote/{}", urlencoding(&symbol).replace("%3A", ":")),
            &[("hl", hl.clone())],
        );
        let resp = match state.client.fetch(&url, &FetchOpts::default()).await {
            Ok(r) => r,
            Err(e) => return err_value(e),
        };
        if resp.block.is_some() {
            let mut v = blocked_value(&resp, &symbol);
            v["symbol"] = json!(symbol);
            return v;
        }
        let mut out = json!({
            "status": "ok", "symbol": symbol, "http_status": resp.status,
            "url": resp.url, "engine": if resp.cached { "cache" } else { "http" },
        });
        if let Some(quote) = parsers::parse_finance_quote(&resp.text) {
            out["quote"] = quote;
            return out;
        }
        if allow_fallback {
            // Pair forex: widget SERP. Selain itu: web search terlabel jelas.
            let parts: Vec<&str> = symbol.split('-').collect();
            if parts.len() == 2 && parts.iter().all(|p| p.len() == 3 && p.chars().all(|c| c.is_ascii_uppercase())) {
                let fb = fx_rate(state, &json!({"base": parts[0], "quote": parts[1], "hl": hl}), false).await;
                if fb["status"] == "ok" && !fb["fx_rate"].is_null() {
                    out["fallback"] = json!("serp_fx_widget");
                    out["note"] = json!("Halaman finance tidak bisa diparse; kurs dari widget konverter SERP.");
                    out["quote"] = json!({
                        "symbol": symbol, "pair": format!("{}/{}", parts[0], parts[1]),
                        "price": fb["fx_rate"]["rate"], "source": "serp_fx_widget",
                        "formatted": fb["fx_rate"]["formatted"],
                    });
                    return out;
                }
            }
            let fb = web_like(state, &json!({"query": format!("{symbol} price"), "num": 3}), None, SerpKind::Web, 10, false).await;
            if fb["status"] == "ok" && fb["results"].as_array().map(|r| !r.is_empty()).unwrap_or(false) {
                out["fallback"] = json!("web_search");
                out["note"] = json!("Finance page tidak bisa diparse; ini hasil pencarian web, bukan quote terstruktur.");
                out["results"] = fb["results"].clone();
                return out;
            }
        }
        out["status"] = json!("error");
        out["error"] = json!(format!(
            "Quote data block tidak ditemukan untuk '{symbol}' dan fallback kosong. \
             Pakai 'USD-IDR' (forex) atau 'BBCA:IDX' (saham), atau google_kurs_bi."
        ));
        out
    })
}

fn fx_rate<'a>(state: &'a State, args: &'a Value, allow_fallback: bool) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
    Box::pin(async move {
        if let Some(gap) = engine_gap(&arg_str(args, "engine", "auto")) {
            return gap;
        }
        let base = arg_str(args, "base", "USD").trim().to_uppercase();
        let quote = arg_str(args, "quote", "IDR").trim().to_uppercase();
        let amount = arg_f64(args, "amount", 1.0);
        let amount_txt = if amount.fract() == 0.0 { format!("{}", amount as i64) } else { format!("{amount}") };
        let query = format!("{amount_txt} {base} to {quote}");
        let params: Vec<(&str, String)> = vec![
            ("q", query.clone()),
            ("hl", arg_str(args, "hl", "en")),
            ("gl", arg_str(args, "gl", "us")),
        ];
        let mut out = serp_search(state, SEARCH_BASE, &params, &query, "auto", SerpKind::Web, 10, "empty", false).await;
        if out["status"] == "ok" {
            if let Some(fx) = out.get_mut("fx_rate") {
                if !fx.is_null() {
                    let rate = fx["rate"].as_f64().unwrap_or(0.0);
                    fx["amount"] = json!(amount);
                    fx["from_currency"] = json!(base);
                    fx["to_currency"] = json!(quote);
                    if amount != 0.0 {
                        fx["per_unit_rate"] = json!(rate / amount);
                    }
                    return out;
                }
            }
            // Widget kosong: fallback finance pair.
            if allow_fallback && base.len() == 3 && quote.len() == 3 {
                let fb = finance_quote(state, &json!({"ticker": format!("{base}-{quote}"), "hl": arg_str(args, "hl", "en")}), false).await;
                let price = fb["quote"]["price"].clone();
                if fb["status"] == "ok" && !price.is_null() {
                    out["fallback"] = json!("finance_quote");
                    out["note"] = json!("Widget SERP kosong; kurs dari halaman Google Finance.");
                    out["fx_rate"] = json!({"rate": price, "from": base, "to": quote, "amount": amount});
                    return out;
                }
            }
            out["status"] = json!("empty");
            out["error"] = json!("Widget konverter tidak muncul di SERP dan fallback finance kosong; coba google_kurs_bi.");
        }
        out
    })
}

async fn kurs_bi(state: &State, args: &Value) -> Value {
    if let Some(gap) = engine_gap(&arg_str(args, "engine", "auto")) {
        return gap;
    }
    let want = arg_str(args, "currency", "").trim().to_uppercase();
    let resp = match state.client.fetch(BI_KURS_URL, &FetchOpts::default()).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    let mut parsed = parsers::parse_kurs_bi(&resp.text);
    if !want.is_empty() {
        if let Some(rates) = parsed["rates"].as_array_mut() {
            rates.retain(|r| r["currency"].as_str() == Some(want.as_str()));
        }
    }
    let has = parsed["rates"].as_array().map(|r| !r.is_empty()).unwrap_or(false);
    let mut out = json!({
        "source": "Bank Indonesia (Kurs Transaksi)",
        "engine": "http", "http_status": resp.status, "url": resp.url,
    });
    merge(&mut out, parsed);
    if has {
        out["status"] = json!("ok");
    } else {
        out["status"] = json!("limited");
        out["error"] = json!(
            "Tabel kurs BI tidak ada di HTML HTTP (halaman JS-heavy; fallback browser tidak diport). \
             Alternatif kurs cepat: google_fx_rate."
        );
    }
    out
}

// ------------------------------------------------------- translate/suggest --

async fn translate(state: &State, args: &Value) -> Value {
    let text = arg_str(args, "text", "");
    if text.trim().is_empty() {
        return err_value("text kosong");
    }
    let (source, target) = (arg_str(args, "source", "auto"), arg_str(args, "target", "en"));
    let url = build_url(
        "https://translate.googleapis.com/translate_a/single",
        &[("client", "gtx".into()), ("sl", source.clone()), ("tl", target.clone()), ("dt", "t".into()), ("q", text)],
    );
    let opts = FetchOpts { referer: Some("https://translate.google.com/".into()), ajax: true, ..Default::default() };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    if resp.block.is_some() {
        return blocked_value(&resp, "");
    }
    let mut out = json!({"status": "ok", "source": source, "target": target, "http_status": resp.status});
    match serde_json::from_str::<Value>(&resp.text) {
        Ok(data) => {
            out["detected_source"] = data.get(2).cloned().unwrap_or(json!(source));
            let translation: String = data[0]
                .as_array()
                .map(|segs| segs.iter().filter_map(|s| s[0].as_str()).collect())
                .unwrap_or_default();
            if translation.is_empty() {
                out["status"] = json!("empty");
            }
            out["translation"] = json!(translation);
        }
        Err(e) => {
            out["status"] = json!("error");
            out["error"] = json!(format!("Translate parse failed: {e}"));
        }
    }
    out
}

async fn suggest(state: &State, args: &Value) -> Value {
    let query = arg_str(args, "query", "");
    if query.trim().is_empty() {
        return err_value("query kosong");
    }
    let url = build_url(
        "https://suggestqueries.google.com/complete/search",
        &[("client", "firefox".into()), ("q", query.clone()), ("hl", arg_str(args, "hl", "en"))],
    );
    let opts = FetchOpts { referer: Some("https://www.google.com/".into()), ajax: true, ..Default::default() };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    if resp.block.is_some() {
        return blocked_value(&resp, &query);
    }
    let mut out = json!({"status": "ok", "query": query, "http_status": resp.status});
    match serde_json::from_str::<Value>(&resp.text) {
        Ok(data) => {
            let suggestions = data.get(1).cloned().unwrap_or(json!([]));
            if suggestions.as_array().map(|a| a.is_empty()).unwrap_or(true) {
                out["status"] = json!("empty");
            }
            out["suggestions"] = suggestions;
        }
        Err(e) => {
            out["status"] = json!("error");
            out["error"] = json!(format!("Suggest parse failed: {e}"));
            out["suggestions"] = json!([]);
        }
    }
    out
}

// ---------------------------------------------------------------- trends --

async fn trends_interest(state: &State, args: &Value) -> Value {
    if let Some(gap) = engine_gap(&arg_str(args, "engine", "auto")) {
        return gap;
    }
    let keywords = arg_str(args, "keywords", "");
    let kws: Vec<String> = keywords.split(',').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).take(5).collect();
    if kws.is_empty() {
        return err_value("Provide at least one keyword.");
    }
    let geo = arg_str(args, "geo", "");
    let timeframe = arg_str(args, "timeframe", "today 12-m");
    let hl = arg_str(args, "hl", "en-US");
    let tz = arg_i64(args, "tz", 0);
    let limited = |msg: String| json!({"status": "limited", "error": msg, "results": [], "keywords": kws});
    let fallback_note = "Pakai google_trends_daily (RSS) sebagai fallback; fallback browser tidak diport.";

    let req = json!({
        "comparisonItem": kws.iter().map(|k| json!({"keyword": k, "geo": geo, "time": timeframe})).collect::<Vec<_>>(),
        "category": 0, "property": "",
    });
    let explore_url = build_url(
        "https://trends.google.com/trends/api/explore",
        &[("hl", hl.clone()), ("tz", tz.to_string()), ("req", req.to_string())],
    );
    let opts = FetchOpts { referer: Some("https://trends.google.com/".into()), ajax: true, ..Default::default() };
    let resp = match state.client.fetch(&explore_url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    if resp.status == 429 {
        return json!({"status": "rate_limited", "error": "Google Trends menolak request (HTTP 429). Tunggu 1-5 menit.", "results": []});
    }
    let strip_prefix = |t: &str| t.strip_prefix(")]}'").unwrap_or(t).trim().to_string();
    if resp.status != 200 {
        return limited(format!("Explore API HTTP {}. {fallback_note}", resp.status));
    }
    let payload: Value = match serde_json::from_str(&strip_prefix(&resp.text)) {
        Ok(v) => v,
        Err(_) => return limited(format!("Explore API mengembalikan non-JSON (proteksi bot). {fallback_note}")),
    };
    let ts = payload["widgets"].as_array().and_then(|ws| ws.iter().find(|w| w["id"] == "TIMESERIES").cloned());
    let Some(ts) = ts else {
        return err_value("No TIMESERIES widget returned.");
    };
    let rq = &ts["request"];
    let token = ts["token"].as_str().unwrap_or("").to_string();
    let widget_req = json!({
        "time": rq["time"],
        "resolution": if rq["resolution"].is_null() { json!("WEEK") } else { rq["resolution"].clone() },
        "locale": hl,
        "comparisonItem": rq["comparisonItem"],
        "requestOptions": {"property": "", "backend": "IZG", "category": 0},
    });
    let widget_url = build_url(
        "https://trends.google.com/trends/api/widgetdata/multiline",
        &[("hl", hl.clone()), ("tz", tz.to_string()), ("token", token), ("req", widget_req.to_string())],
    );
    let resp2 = match state.client.fetch(&widget_url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    if resp2.status == 429 {
        return json!({"status": "rate_limited", "error": "Google Trends widgetdata HTTP 429 (rate-limit).", "results": []});
    }
    if resp2.status != 200 {
        return limited(format!("Google Trends widgetdata menolak request non-browser (HTTP {}). {fallback_note}", resp2.status));
    }
    let data: Value = match serde_json::from_str(&strip_prefix(&resp2.text)) {
        Ok(v) => v,
        Err(_) => return limited(format!("Google Trends widgetdata mengembalikan non-JSON (proteksi bot). {fallback_note}")),
    };
    let mut series = Vec::new();
    if let Some(lines) = data["default"]["timelineData"].as_array() {
        for line in lines {
            let mut entry = json!({"time": line["formattedTime"]});
            if let Some(values) = line["value"].as_array() {
                for (i, v) in values.iter().enumerate() {
                    let key = kws.get(i).cloned().unwrap_or_else(|| format!("kw{i}"));
                    entry[key] = v.clone();
                }
            }
            series.push(entry);
        }
    }
    let averages: serde_json::Map<String, Value> = kws
        .iter()
        .cloned()
        .zip(data["default"]["averages"].as_array().cloned().unwrap_or_default())
        .collect();
    json!({"status": "ok", "keywords": kws, "averages": averages, "timeline": series})
}

// ----------------------------------------------------------------- crawl --

async fn crawl(state: &State, args: &Value) -> Value {
    let url = arg_str(args, "url", "");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return err_value("url harus http(s)://");
    }
    let max_chars = arg_i64(args, "max_chars", 8000).clamp(500, 200_000) as usize;
    let include_links = arg_bool(args, "include_links", true);
    let opts = FetchOpts { referer: Some("https://www.google.com/".into()), ..Default::default() };
    let resp = match state.client.fetch(&url, &opts).await {
        Ok(r) => r,
        Err(e) => return err_value(e),
    };
    let mut out = json!({
        "status": "ok", "url": resp.url, "http_status": resp.status,
        "content_type": resp.content_type,
    });
    if resp.status >= 400 {
        out["status"] = json!(if resp.status == 429 { "rate_limited" } else if resp.status == 403 { "blocked" } else { "error" });
        out["error"] = json!(format!("HTTP {} dari {}", resp.status, resp.url));
        return out;
    }
    if !resp.content_type.contains("html") && !resp.text[..resp.text.len().min(2000)].to_lowercase().contains("<html") {
        out["text"] = json!(resp.text.chars().take(max_chars).collect::<String>());
        out["note"] = json!("Non-HTML content.");
        return out;
    }
    merge(&mut out, parsers::parse_crawl(&resp.text, max_chars, include_links));
    out
}

// ------------------------------------------------------------- dispatcher --

const TABS: &[&str] = &["web", "images", "videos", "news", "books", "shopping", "scholar", "patents", "ai"];

async fn search_tab(state: &State, args: &Value, bypass: bool) -> Value {
    let tab = arg_str(args, "tab", "web").to_lowercase();
    if !TABS.contains(&tab.as_str()) {
        return err_value(format!("Unknown tab '{tab}'. Choose one of: {}.", TABS.join(", ")));
    }
    let page = arg_i64(args, "page", 1).clamp(1, 10);
    let num = clamp_num(arg_i64(args, "num", 10), 50);
    let start = (page - 1) * num as i64;
    let mut sub = args.clone();
    sub["num"] = json!(num);
    sub["start"] = json!(start);
    sub["page"] = json!(page);

    let mut out = match tab.as_str() {
        "web" => web_like(state, &sub, None, SerpKind::Web, 100, bypass).await,
        "images" => image_search(state, &sub, bypass).await,
        "videos" => web_like(state, &sub, Some("vid"), SerpKind::Web, 50, bypass).await,
        "books" => web_like(state, &sub, Some("bks"), SerpKind::Web, 50, bypass).await,
        "shopping" => web_like(state, &sub, Some("shop"), SerpKind::Shopping, 50, bypass).await,
        "scholar" => scholar_search(state, &sub, bypass).await,
        "patents" => patents_search(state, &sub).await,
        "ai" => ai_mode(state, &sub, bypass).await,
        "news" => {
            // RSS tanpa paging server: ambil page*num lalu iris.
            let mut news_args = json!({
                "query": arg_str(args, "query", ""),
                "num": page * num as i64,
                "hl": "en-US", "gl": "US", "ceid": "US:en",
                "engine": arg_str(args, "engine", "auto"),
            });
            if arg_str(args, "hl", "en") == "id" {
                news_args["hl"] = json!("id-ID");
                news_args["gl"] = json!("ID");
                news_args["ceid"] = json!("ID:id");
            }
            let mut out = news_search(state, &news_args).await;
            if out["status"] == "ok" {
                if let Some(results) = out["results"].as_array_mut() {
                    let sliced: Vec<Value> = results.iter().skip(start as usize).take(num).cloned().collect();
                    *results = sliced;
                }
            }
            out
        }
        _ => unreachable!(),
    };
    out["tab"] = json!(tab);
    out["page"] = json!(page);
    out["per_page"] = json!(num);
    out
}

// ------------------------------------------------------ dork + multi (baru) --

async fn dork(state: &State, args: &Value) -> Value {
    let query = match build_dork_query(args) {
        Ok(q) => q,
        Err(e) => return err_value(e),
    };
    let sub = json!({
        "query": query,
        "num": arg_i64(args, "num", 10),
        "start": arg_i64(args, "start", 0),
        "hl": arg_str(args, "hl", "en"),
        "gl": arg_str(args, "gl", "us"),
        "engine": arg_str(args, "engine", "auto"),
    });
    let mut out = web_like(state, &sub, None, SerpKind::Web, 100, false).await;
    out["dork_query"] = json!(query);
    out["operators"] = json!({
        "site": args.get("site").cloned().unwrap_or(Value::Null),
        "filetype": args.get("filetype").cloned().unwrap_or(Value::Null),
        "intitle": args.get("intitle").cloned().unwrap_or(Value::Null),
        "inurl": args.get("inurl").cloned().unwrap_or(Value::Null),
        "intext": args.get("intext").cloned().unwrap_or(Value::Null),
        "exact_phrase": args.get("exact_phrase").cloned().unwrap_or(Value::Null),
        "exclude": args.get("exclude").cloned().unwrap_or(json!([])),
        "date_after": args.get("date_after").cloned().unwrap_or(Value::Null),
        "date_before": args.get("date_before").cloned().unwrap_or(Value::Null),
    });
    out
}

async fn multi_search(state: Arc<State>, args: &Value) -> Value {
    let raw = match args.get("queries").and_then(|v| v.as_array()) {
        Some(a) if !a.is_empty() => a.clone(),
        _ => return err_value("queries harus array non-kosong (string atau {query, tab})"),
    };
    if raw.len() > 20 {
        return err_value(format!("maks 20 query per multi_search, dapat {}", raw.len()));
    }
    let default_tab = arg_str(args, "tab", "web");
    let num = arg_i64(args, "num", 10);
    let hl = arg_str(args, "hl", "en");
    let gl = arg_str(args, "gl", "us");
    let concurrency = (arg_i64(args, "concurrency", state.client.cfg.multi_concurrency as i64) as usize)
        .clamp(1, 4)
        .min(state.client.cfg.multi_concurrency.max(1));
    let max_retries = arg_i64(args, "max_retries", 1).clamp(0, 3) as usize;
    let backoff_base = state.client.cfg.backoff_base;

    let sem = Arc::new(Semaphore::new(concurrency));
    let mut handles = Vec::new();
    for (idx, item) in raw.iter().enumerate() {
        let (query, tab) = match item {
            Value::String(s) => (s.clone(), default_tab.clone()),
            Value::Object(_) => (
                item["query"].as_str().unwrap_or("").to_string(),
                item["tab"].as_str().unwrap_or(&default_tab).to_string(),
            ),
            _ => (String::new(), default_tab.clone()),
        };
        let state = state.clone();
        let sem = sem.clone();
        let (hl, gl) = (hl.clone(), gl.clone());
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.expect("semaphore terbuka");
            let sub = json!({"query": query, "tab": tab, "num": num, "hl": hl, "gl": gl, "page": 1});
            let mut attempt = 0usize;
            loop {
                // Retry khusus rate_limited: backoff eksponensial, lalu
                // bypass cooldown (captcha/consent tidak pernah di-retry).
                let out = search_tab(&state, &sub, attempt > 0).await;
                if out["status"] == "rate_limited" && attempt < max_retries {
                    attempt += 1;
                    let wait = backoff_base.mul_f64(2f64.powi((attempt - 1) as i32)).min(Duration::from_secs(30));
                    tokio::time::sleep(wait).await;
                    continue;
                }
                let mut out = out;
                out["index"] = json!(idx);
                out["attempts"] = json!(attempt + 1);
                return out;
            }
        }));
    }

    let mut per_query = Vec::new();
    for h in handles {
        match h.await {
            Ok(v) => per_query.push(v),
            Err(e) => per_query.push(err_value(format!("task gagal: {e}"))),
        }
    }
    per_query.sort_by_key(|v| v["index"].as_i64().unwrap_or(0));

    let mut summary = serde_json::Map::new();
    for v in &per_query {
        let s = v["status"].as_str().unwrap_or("error").to_string();
        let entry = summary.entry(s).or_insert(json!(0));
        *entry = json!(entry.as_i64().unwrap_or(0) + 1);
    }
    let any_ok = per_query.iter().any(|v| v["status"] == "ok");
    let overall = if any_ok {
        "ok"
    } else {
        per_query.first().and_then(|v| v["status"].as_str()).unwrap_or("error")
    };
    json!({
        "status": overall,
        "concurrency": concurrency,
        "summary": summary,
        "results": per_query,
        "note": "Throttle global (GOOGLE_SCRAPE_MIN_INTERVAL + jitter) tetap berlaku untuk semua query; konkurensi hanya membatasi task bersamaan.",
    })
}

// ------------------------------------------------------------ help/status --

const HELP: &str = r#"google-scrape (Rust port) — quick guide for AI agents

TOOL MAP (22 paritas Python v0.9.0 + 2 baru)
  google_search        unified 9 tabs: web/images/videos/news/books/shopping/
                       scholar/patents/ai + pagination
  google_web_search    organic results + related searches + featured snippet
  google_image_search  image_url, page_url, width/height
  google_video_search / google_books_search / google_shopping_search
  google_news_search, google_news_homepage   (RSS, most reliable)
  google_scholar_search (cluster_id, cited_by, pdf_url)
  google_scholar_cited_by (often blocked — report it, don't retry hard)
  google_patents_search (JSON)
  google_finance_quote  saham/forex/kripto: 'BBCA' + exchange IDX, 'USD-IDR'
  google_fx_rate         kurs cepat dari widget SERP: base, quote, amount
  google_kurs_bi         kurs resmi BI (Jual/Beli); HTTP-only, bisa limited
  google_translate, google_suggest, google_trends_daily, google_trends_interest
  google_ai_mode       AI Mode (udm=50); butuh JS -> sering limited di Rust
  google_crawl (read any URL)
  google_status        health + cache + cooldowns
  google_dork          BARU: dorking terstruktur site:/filetype:/intitle:/
                       inurl:/intext:/"exact"/-exclude/after:/before:
  google_multi_search  BARU: banyak query, konkurensi maks 4, backoff
                       eksponensial khusus rate_limited, status per query

ENGINES
  auto|http = HTTP langsung (wreq/BoringSSL, header Chrome 159)
  browser = TIDAK diport (Camoufox) -> limited; proxy = env GOOGLE_SCRAPE_PROXY
  Sesi: homepage warmup + rotasi jar setelah blokir beruntun + cookie impor
  (GOOGLE_SCRAPE_COOKIES/COOKIE_FILE). Detail: google_status diagnostics.

RESPONSE CONTRACT
  status: ok | blocked | rate_limited | limited | empty | error
  blocked/rate_limited = Google menolak sesi/IP ini -> jangan loop; pindah
  ke tool RSS (google_news_search) atau tunggu. Captcha tidak dibypass.
  limited = butuh JS/browser (scholar/ai/trends/kurs BI) -> fallback RSS.
  empty = Google/parser menyatakan tidak ada hasil. error = kegagalan nyata.

USAGE PATTERNS
  1. Cheap & stable first: suggest -> news RSS -> patents -> trends daily.
  2. Research: google_search(tab=web) -> google_crawl on relevant hits.
  3. Dorking: google_dork(site=..., filetype=pdf, exact_phrase=...).
  4. Banyak query: google_multi_search (throttle global tetap berlaku).
  5. Do not hammer; when blocked, stop and retry later.
"#;

async fn status(state: &State, args: &Value) -> Value {
    let mut out = json!({
        "status": "ok",
        "implementation": "rust",
        "version": env!("CARGO_PKG_VERSION"),
        "cache": state.client.cache_stats(),
        "http_blocked": {"families": state.client.blocked_families()},
        "config": {
            "min_interval_secs": state.client.cfg.min_interval.as_secs_f64(),
            "timeout_secs": state.client.cfg.timeout.as_secs_f64(),
            "cache_ttl_secs": state.client.cfg.cache_ttl.as_secs_f64(),
            "block_cooldown_secs": state.client.cfg.block_cooldown.as_secs_f64(),
            "multi_concurrency_max": state.client.cfg.multi_concurrency,
        },
        "diagnostics": state.client.diagnostics(),
        "gaps": ["browser Camoufox fallback (JS render)", "proxy pool rotasi bawaan"],
    });
    if !arg_bool(args, "probe", true) {
        return out;
    }
    let checks: &[(&str, &str)] = &[
        ("web_search_page", "https://www.google.com/search?q=test&hl=en"),
        ("suggest", "https://suggestqueries.google.com/complete/search?client=firefox&q=test"),
        ("news_rss", "https://news.google.com/rss?hl=en-US&gl=US&ceid=US:en"),
        ("scholar", "https://scholar.google.com/scholar?q=test&hl=en"),
        ("patents", "https://patents.google.com/xhr/query?url=q%3Dtest%26dups%3Dlanguage&exp="),
        ("trends_rss", "https://trends.google.com/trending/rss?geo=US"),
        ("translate", "https://translate.googleapis.com/translate_a/single?client=gtx&sl=en&tl=id&dt=t&q=test"),
        ("finance", "https://www.google.com/finance/quote/GOOGL:NASDAQ?hl=en"),
    ];
    let mut endpoints = serde_json::Map::new();
    for (name, url) in checks {
        let opts = FetchOpts { bypass_cache: true, bypass_cooldown: true, ..Default::default() };
        match state.client.fetch(url, &opts).await {
            Ok(resp) => {
                endpoints.insert(
                    name.to_string(),
                    json!({
                        "http": resp.status,
                        "bytes": resp.text.len(),
                        "blocked": resp.block.is_some(),
                        "block_kind": resp.block.map(|b| b.as_str()),
                    }),
                );
            }
            Err(e) => {
                endpoints.insert(name.to_string(), json!({"http": null, "error": e.chars().take(200).collect::<String>(), "blocked": null}));
            }
        }
    }
    out["endpoints"] = Value::Object(endpoints);
    out
}

// --------------------------------------------------------------- dispatch --

pub async fn call_tool(state: Arc<State>, name: &str, args: &Value) -> Value {
    let args = if args.is_object() { args.clone() } else { json!({}) };
    match name {
        "google_search" => search_tab(&state, &args, false).await,
        "google_web_search" => web_like(&state, &args, None, SerpKind::Web, 100, false).await,
        "google_image_search" => image_search(&state, &args, false).await,
        "google_video_search" => web_like(&state, &args, Some("vid"), SerpKind::Web, 50, false).await,
        "google_books_search" => web_like(&state, &args, Some("bks"), SerpKind::Web, 50, false).await,
        "google_shopping_search" => web_like(&state, &args, Some("shop"), SerpKind::Shopping, 50, false).await,
        "google_news_search" => news_search(&state, &args).await,
        "google_news_homepage" => {
            let url = build_url(
                "https://news.google.com/rss",
                &[
                    ("hl", arg_str(&args, "hl", "en-US")),
                    ("gl", arg_str(&args, "gl", "US")),
                    ("ceid", arg_str(&args, "ceid", "US:en")),
                ],
            );
            rss_tool(&state, url, None, 100, false).await
        }
        "google_scholar_search" => scholar_search(&state, &args, false).await,
        "google_scholar_cited_by" => scholar_cited_by(&state, &args).await,
        "google_patents_search" => patents_search(&state, &args).await,
        "google_finance_quote" => finance_quote(&state, &args, true).await,
        "google_fx_rate" => fx_rate(&state, &args, true).await,
        "google_kurs_bi" => kurs_bi(&state, &args).await,
        "google_translate" => translate(&state, &args).await,
        "google_suggest" => suggest(&state, &args).await,
        "google_trends_daily" => {
            let geo = arg_str(&args, "geo", "US");
            let url = build_url("https://trends.google.com/trending/rss", &[("geo", geo.clone())]);
            let mut out = rss_tool(&state, url, None, 100, true).await;
            out["geo"] = json!(geo);
            out
        }
        "google_trends_interest" => trends_interest(&state, &args).await,
        "google_ai_mode" => ai_mode(&state, &args, false).await,
        "google_crawl" => crawl(&state, &args).await,
        "google_help" => json!({"status": "ok", "guide": HELP}),
        "google_status" => status(&state, &args).await,
        "google_dork" => dork(&state, &args).await,
        "google_multi_search" => multi_search(state, &args).await,
        other => err_value(format!("tool tidak dikenal: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ticker_fx() {
        assert_eq!(normalize_finance_symbol("USDIDR", ""), "USD-IDR");
        assert_eq!(normalize_finance_symbol("USD/IDR", ""), "USD-IDR");
        assert_eq!(normalize_finance_symbol("usd-idr", ""), "USD-IDR");
        assert_eq!(normalize_finance_symbol("BBCA", "IDX"), "BBCA:IDX");
        assert_eq!(normalize_finance_symbol("BBCA:IDX", ""), "BBCA:IDX");
        assert_eq!(normalize_finance_symbol("AAPL", "NASDAQ"), "AAPL:NASDAQ");
        assert_eq!(normalize_finance_symbol("BTCUSD", ""), "BTC-USD");
        assert_eq!(normalize_finance_symbol("GOOGL", ""), "GOOGL");
    }

    #[test]
    fn engine_gap_honest() {
        assert!(engine_gap("auto").is_none());
        assert!(engine_gap("http").is_none());
        assert_eq!(engine_gap("browser").unwrap()["status"], "limited");
        assert_eq!(engine_gap("proxy").unwrap()["status"], "limited");
        assert_eq!(engine_gap("ngawur").unwrap()["status"], "error");
    }

    #[test]
    fn build_url_encodes() {
        let u = build_url(SEARCH_BASE, &[("q", "rust mcp & ai".into()), ("hl", "en".into())]);
        assert!(u.contains("q=rust+mcp+%26+ai"), "{u}");
    }
}
