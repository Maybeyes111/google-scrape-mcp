//! Definisi tool MCP (tools/list): 22 tool paritas Python v0.9.0 +
//! google_dork + google_multi_search (baru di port Rust).

use serde_json::{json, Value};

fn prop(ty: &str, desc: &str) -> Value {
    json!({"type": ty, "description": desc})
}
fn prop_default(ty: &str, desc: &str, default: Value) -> Value {
    json!({"type": ty, "description": desc, "default": default})
}

fn tool(name: &str, desc: &str, props: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": format!("{desc}\n\nRate-limited by Google: avoid rapid repeats; when the result is blocked, wait or switch to an RSS-based tool."),
        "inputSchema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": true,
        },
    })
}

const ENGINE: &str = "engine: auto|http (HTTP langsung; port Rust tanpa browser/proxy pool) | browser|proxy (limited: tidak diport)";

fn search_props(extra: Value) -> Value {
    let mut base = json!({
        "query": prop("string", "Query pencarian"),
        "num": prop_default("integer", "Jumlah hasil", json!(10)),
        "hl": prop_default("string", "Bahasa antarmuka", json!("en")),
        "gl": prop_default("string", "Negara (kode 2 huruf)", json!("us")),
        "engine": prop_default("string", ENGINE, json!("auto")),
    });
    if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
        for (k, v) in e {
            b.insert(k.clone(), v.clone());
        }
    }
    base
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        tool("google_search",
            "One search tool for all Google tabs + pagination (pages 1-10). tab: web|images|videos|news|books|shopping|scholar|patents|ai.",
            json!({
                "query": prop("string", "Query pencarian"),
                "tab": {"type": "string", "enum": ["web","images","videos","news","books","shopping","scholar","patents","ai"], "default": "web"},
                "page": prop_default("integer", "Halaman 1-10", json!(1)),
                "num": prop_default("integer", "Hasil per halaman", json!(10)),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "gl": prop_default("string", "Negara", json!("us")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &["query"]),
        tool("google_web_search", "Scrape Google Web Search: organic results, featured snippet, related searches.",
            search_props(json!({"start": prop_default("integer", "Offset hasil (0-based)", json!(0))})), &["query"]),
        tool("google_image_search", "Scrape Google Images (tbm=isch): direct image URLs, page URLs, sizes.",
            search_props(json!({
                "num": prop_default("integer", "Jumlah hasil", json!(20)),
                "page": prop_default("integer", "Halaman 1-10", json!(1)),
            })), &["query"]),
        tool("google_video_search", "Scrape Google Video Search (tbm=vid): title, URL, snippet.",
            search_props(json!({"start": prop_default("integer", "Offset hasil", json!(0))})), &["query"]),
        tool("google_books_search", "Scrape Google Books Search (tbm=bks): title, URL, snippet.",
            search_props(json!({"start": prop_default("integer", "Offset hasil", json!(0))})), &["query"]),
        tool("google_shopping_search", "Scrape Google Shopping (tbm=shop): product title, price, merchant, rating (best-effort; URL produk dirender JS).",
            search_props(json!({"start": prop_default("integer", "Offset hasil", json!(0))})), &["query"]),
        tool("google_news_search", "Scrape Google News via RSS (paling stabil, jarang diblokir).",
            json!({
                "query": prop("string", "Query berita"),
                "num": prop_default("integer", "Jumlah hasil", json!(20)),
                "hl": prop_default("string", "Bahasa", json!("en-US")),
                "gl": prop_default("string", "Negara", json!("US")),
                "ceid": prop_default("string", "Edition id, mis. US:en / ID:id", json!("US:en")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &["query"]),
        tool("google_news_homepage", "Scrape Google News homepage RSS: top headlines right now.",
            json!({
                "hl": prop_default("string", "Bahasa", json!("en-US")),
                "gl": prop_default("string", "Negara", json!("US")),
                "ceid": prop_default("string", "Edition id", json!("US:en")),
            }), &[]),
        tool("google_scholar_search", "Scrape Google Scholar: papers, authors/venue, citations, PDF links. Sering 429 via HTTP murni -> status jujur.",
            search_props(json!({
                "start": prop_default("integer", "Offset hasil (0-based)", json!(0)),
                "year_low": prop_default("integer", "Tahun terbit minimum (0 = tanpa filter)", json!(0)),
                "year_high": prop_default("integer", "Tahun terbit maksimum (0 = tanpa filter)", json!(0)),
            })), &["query"]),
        tool("google_scholar_cited_by", "Scrape papers citing a Scholar cluster (cluster_id dari hasil scholar). Sering blocked — laporkan, jangan retry keras.",
            json!({
                "cluster_id": prop("string", "Cluster id dari google_scholar_search"),
                "num": prop_default("integer", "Jumlah hasil", json!(10)),
                "start": prop_default("integer", "Offset hasil", json!(0)),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &["cluster_id"]),
        tool("google_patents_search", "Scrape Google Patents XHR JSON: title, number, inventors, dates, PDF.",
            json!({
                "query": prop("string", "Query paten"),
                "num": prop_default("integer", "Jumlah hasil", json!(10)),
                "page": prop_default("integer", "Halaman (1-based)", json!(1)),
            }), &["query"]),
        tool("google_finance_quote", "Scrape Google Finance quote: saham/forex/kripto. 'BBCA'+exchange 'IDX', 'AAPL'+'NASDAQ', pair 'USD-IDR' (USDIDR/USD/IDR dinormalisasi).",
            json!({
                "ticker": prop("string", "Ticker atau pair forex"),
                "exchange": prop_default("string", "Bursa, mis. IDX/NASDAQ", json!("")),
                "hl": prop_default("string", "Bahasa", json!("en")),
            }), &["ticker"]),
        tool("google_fx_rate", "Kurs cepat dari widget konverter SERP (mis. '1 USD to IDR') + fallback finance. Kurs resmi BI: google_kurs_bi.",
            json!({
                "base": prop_default("string", "Mata uang asal", json!("USD")),
                "quote": prop_default("string", "Mata uang tujuan", json!("IDR")),
                "amount": prop_default("number", "Jumlah yang dikonversi", json!(1.0)),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "gl": prop_default("string", "Negara", json!("us")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &[]),
        tool("google_kurs_bi", "Kurs Transaksi Bank Indonesia (Jual/Beli) dari tabel resmi BI. Halaman JS-heavy: HTTP dicoba, bila kosong status limited jujur.",
            json!({
                "currency": prop_default("string", "Kode mata uang, kosong = semua", json!("")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &[]),
        tool("google_translate", "Translate text via Google's unofficial gtx endpoint (no key).",
            json!({
                "text": prop("string", "Teks yang diterjemahkan"),
                "target": prop_default("string", "Bahasa tujuan", json!("en")),
                "source": prop_default("string", "Bahasa asal ('auto' = deteksi)", json!("auto")),
            }), &["text"]),
        tool("google_suggest", "Google autocomplete suggestions (no block).",
            json!({
                "query": prop("string", "Awalan query"),
                "hl": prop_default("string", "Bahasa", json!("en")),
            }), &["query"]),
        tool("google_trends_daily", "Google daily trending searches RSS (no block): topic, traffic, links.",
            json!({
                "geo": prop_default("string", "Kode negara, mis. US/ID", json!("US")),
                "hl": prop_default("string", "Bahasa", json!("en-US")),
            }), &[]),
        tool("google_trends_interest", "Google Trends interest-over-time via internal explore API (no key). Sering menolak non-browser -> status limited; fallback google_trends_daily.",
            json!({
                "keywords": prop("string", "Kata kunci dipisah koma, maks 5"),
                "geo": prop_default("string", "Kode negara, kosong = global", json!("")),
                "timeframe": prop_default("string", "Mis. 'now 7-d', 'today 12-m', 'today 5-y', 'all'", json!("today 12-m")),
                "hl": prop_default("string", "Bahasa", json!("en-US")),
                "tz": prop_default("integer", "Offset timezone menit", json!(0)),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &["keywords"]),
        tool("google_ai_mode", "Google Mode AI (udm=50): jawaban sintesis + sumber. Hampir selalu butuh JS; HTTP dicoba, bila kosong status limited jujur.",
            json!({
                "query": prop("string", "Pertanyaan"),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "gl": prop_default("string", "Negara", json!("us")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &["query"]),
        tool("google_crawl", "Crawl any URL (e.g. a search result): title, meta, text, outbound links.",
            json!({
                "url": prop("string", "URL http(s) yang dibaca"),
                "max_chars": prop_default("integer", "Maks karakter teks", json!(8000)),
                "include_links": prop_default("boolean", "Sertakan outbound links", json!(true)),
            }), &["url"]),
        tool("google_help", "Agent-facing usage guide: tool map, status contract, dorking/multi-search, safe usage patterns.",
            json!({}), &[]),
        tool("google_status", "Health check: endpoint Google yang terjangkau dari IP ini + cache + cooldown blokir. probe=false untuk status lokal saja (tanpa request).",
            json!({
                "probe": prop_default("boolean", "Probe endpoint live (8 request ter-throttle)", json!(true)),
            }), &[]),
        // ---------------------------------------------------- baru di Rust --
        tool("google_dork",
            "Dorking terstruktur: susun query operator Google (site:/filetype:/intitle:/inurl:/intext:/exact phrase/-exclude/after:/before:) lalu jalankan sebagai web search. Mengembalikan dork_query yang disusun + hasil.",
            json!({
                "query": prop_default("string", "Kata kunci bebas", json!("")),
                "site": prop_default("string", "Domain, mis. example.co.id (skema/path dibuang)", json!("")),
                "filetype": prop_default("string", "Ekstensi, mis. pdf/xlsx (titik opsional)", json!("")),
                "intitle": prop_default("string", "Kata/frasa di judul", json!("")),
                "inurl": prop_default("string", "Kata/frasa di URL", json!("")),
                "intext": prop_default("string", "Kata/frasa di isi halaman", json!("")),
                "inanchor": prop_default("string", "Kata/frasa di anchor text", json!("")),
                "exact_phrase": prop_default("string", "Frasa persis (dikutip otomatis)", json!("")),
                "exclude": {"type": "array", "items": {"type": "string"}, "description": "Term/frasa yang dikecualikan (-term)", "default": []},
                "date_after": prop_default("string", "Tanggal minimum YYYY-MM-DD (after:)", json!("")),
                "date_before": prop_default("string", "Tanggal maksimum YYYY-MM-DD (before:)", json!("")),
                "extra_operators": prop_default("string", "Operator mentah tambahan, diteruskan apa adanya", json!("")),
                "num": prop_default("integer", "Jumlah hasil", json!(10)),
                "start": prop_default("integer", "Offset hasil", json!(0)),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "gl": prop_default("string", "Negara", json!("us")),
                "engine": prop_default("string", ENGINE, json!("auto")),
            }), &[]),
        tool("google_multi_search",
            "Banyak query sekaligus (maks 20) dengan konkurensi terbatas (semaphore maks 4), throttle global tetap berlaku, backoff eksponensial khusus rate_limited, hasil + status per query. queries: array string atau objek {query, tab}.",
            json!({
                "queries": {"type": "array", "description": "Array string query, atau objek {query, tab}", "items": {}},
                "tab": prop_default("string", "Tab default: web|images|videos|news|books|shopping|scholar|patents|ai", json!("web")),
                "num": prop_default("integer", "Hasil per query", json!(10)),
                "hl": prop_default("string", "Bahasa", json!("en")),
                "gl": prop_default("string", "Negara", json!("us")),
                "concurrency": prop_default("integer", "Konkurensi maks (dibatasi 4)", json!(4)),
                "max_retries": prop_default("integer", "Retry ekstra khusus rate_limited (backoff eksponensial)", json!(1)),
            }), &["queries"]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twenty_four_tools_unique() {
        let tools = tool_definitions();
        assert_eq!(tools.len(), 24);
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 24);
        for expected in ["google_search", "google_dork", "google_multi_search", "google_status", "google_kurs_bi"] {
            assert!(names.contains(&expected), "hilang: {expected}");
        }
        for t in &tools {
            assert_eq!(t["inputSchema"]["type"], "object");
            assert_eq!(t["annotations"]["readOnlyHint"], true);
        }
    }
}
