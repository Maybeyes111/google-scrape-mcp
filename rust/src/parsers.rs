//! Parser adaptif multi-strategi untuk HTML SERP, RSS, dan JSON Google.
//!
//! Strategi web (berurutan, dedupe): h3 di dalam anchor (klasik + modern
//! LC20lb), div.g, a[href] yang memuat h3, lalu rekonstruksi URL dari teks
//! <cite> untuk link /goto opaque. Bila satu strategi kosong, strategi
//! berikutnya tetap dicoba — markup Google berubah tanpa pemberitahuan.

use std::collections::HashSet;

use regex::Regex;
use scraper::{ElementRef, Html, Selector};
use serde_json::{json, Value};

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("selector statis valid")
}

pub fn text_of(el: ElementRef) -> String {
    let raw: Vec<&str> = el.text().collect();
    raw.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// /url?q=<target> -> target; http(s) diteruskan; selain itu None.
pub fn clean_google_url(href: Option<&str>) -> Option<String> {
    let href = href?;
    if let Some(rest) = href.strip_prefix("/url?") {
        for pair in rest.split('&') {
            if let Some(v) = pair.strip_prefix("q=") {
                return Some(percent_decode(v));
            }
        }
        return None;
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    None
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Rekonstruksi URL dari teks cite ('host › path › page'). None bila host
/// bukan domain valid (teks semu / terpotong '...').
pub fn reconstruct_url(cite: Option<&str>) -> Option<String> {
    let cite = cite?;
    let parts: Vec<&str> = cite.split('›').map(|p| p.trim()).collect();
    if parts.iter().any(|p| p.contains("...")) {
        return None;
    }
    let host = parts.first()?.trim_end_matches('/');
    if host.contains(char::is_whitespace) || !host.contains('.') {
        return None;
    }
    let host_re = Regex::new(r"^[A-Za-z0-9]([A-Za-z0-9.\-]*[A-Za-z0-9])?\.[A-Za-z]{2,}$").unwrap();
    if !host_re.is_match(host) {
        return None;
    }
    let base = if host.starts_with("http") { host.to_string() } else { format!("https://{host}") };
    let path: Vec<String> = parts[1..].iter().filter(|p| !p.is_empty()).map(|p| p.replace(' ', "_")).collect();
    if path.is_empty() {
        Some(base)
    } else {
        Some(format!("{}/{}", base, path.join("/")))
    }
}

fn ancestor_snippet(h3: ElementRef, title: &str) -> String {
    let snip_sel = sel("div.VwiC3b, div.IsZvec, span.aCOpRe, div.yXK7lf");
    let mut node = h3.parent();
    for _ in 0..4 {
        let Some(n) = node else { break };
        if let Some(el) = ElementRef::wrap(n) {
            if let Some(s) = el.select(&snip_sel).next() {
                let t = text_of(s);
                if !t.is_empty() {
                    return t.chars().take(800).collect();
                }
            }
            let txt = text_of(el);
            if txt.len() > title.len() + 40 && txt.len() < 2000 {
                let stripped = txt.strip_prefix(title).unwrap_or(&txt).trim_matches(|c| " -–—|·".contains(c));
                return stripped.chars().take(800).collect();
            }
        }
        node = n.parent();
    }
    String::new()
}

fn extract_from_h3(h3: ElementRef, base: &str) -> Option<Value> {
    let title = text_of(h3);
    if title.is_empty() || title == "Mode AI membalas:" {
        return None;
    }
    // Anchor: h3 di dalam <a>, atau <a> di dalam h3.
    let mut href: Option<String> = None;
    let mut node = h3.parent();
    for _ in 0..3 {
        let Some(n) = node else { break };
        if let Some(el) = ElementRef::wrap(n) {
            if el.value().name() == "a" {
                href = el.value().attr("href").map(|s| s.to_string());
                break;
            }
        }
        node = n.parent();
    }
    if href.is_none() {
        href = h3.select(&sel("a[href]")).next().and_then(|a| a.value().attr("href").map(|s| s.to_string()));
    }
    let href = href.unwrap_or_default();
    let goto = if href.starts_with("/goto") { Some(format!("{base}{href}")) } else { None };
    let url = if goto.is_none() { clean_google_url(Some(&href)) } else { None };

    // cite terdekat: cari di leluhur bersama.
    let mut cite_txt: Option<String> = None;
    let mut node = h3.parent();
    for _ in 0..4 {
        let Some(n) = node else { break };
        if let Some(el) = ElementRef::wrap(n) {
            if let Some(c) = el.select(&sel("cite")).next() {
                cite_txt = Some(text_of(c));
                break;
            }
        }
        node = n.parent();
    }

    let final_url = url.or_else(|| reconstruct_url(cite_txt.as_deref())).or(goto)?;
    if let Some(c) = &cite_txt {
        if c.contains('·') && !c.contains("http") && final_url.contains("/goto") {
            return None; // pseudo-cite (views/time) tanpa anchor nyata
        }
    }
    let host = url::Url::parse(&final_url).map(|u| u.host_str().unwrap_or("").to_lowercase()).unwrap_or_default();
    if host == "support.google.com" || host.ends_with(".support.google.com") {
        return None;
    }
    let snippet = ancestor_snippet(h3, &title);
    Some(json!({
        "title": title,
        "url": final_url,
        "cite": cite_txt,
        "site": host,
        "snippet": snippet,
    }))
}

/// Parser SERP web/video/books: multi-strategi + related + total + featured + fx.
pub fn parse_web(html: &str) -> Value {
    let doc = Html::parse_document(html);
    let mut results: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let push = |item: Value, results: &mut Vec<Value>, seen: &mut HashSet<String>| {
        let url = item["url"].as_str().unwrap_or("").split('?').next().unwrap_or("").trim_end_matches('/').to_lowercase();
        let title = item["title"].as_str().unwrap_or("").to_lowercase();
        if seen.insert(format!("{url}|{title}")) {
            results.push(item);
        }
    };

    // Strategi 1-3 sekaligus: semua h3 (klasik, LC20lb, di dalam a/div.g).
    for h3 in doc.select(&sel("h3")) {
        if let Some(item) = extract_from_h3(h3, "https://www.google.com") {
            push(item, &mut results, &mut seen);
        }
    }
    // Strategi 4: div.g > a[href] tanpa h3 (judul = teks anchor).
    if results.is_empty() {
        for a in doc.select(&sel("div.g a[href], div.tF2Cxc a[href]")) {
            let title = text_of(a);
            if title.len() < 3 {
                continue;
            }
            if let Some(url) = clean_google_url(a.value().attr("href")) {
                push(json!({"title": title, "url": url, "cite": null, "site": "", "snippet": ""}), &mut results, &mut seen);
            }
        }
    }

    let mut related: Vec<String> = Vec::new();
    for a in doc.select(&sel("a[href]")) {
        let href = a.value().attr("href").unwrap_or("");
        if href.contains("/search?") && href.contains("q=") {
            let txt = text_of(a);
            if !txt.is_empty() && txt.len() < 120 && !related.contains(&txt)
                && !results.iter().any(|r| r["title"].as_str() == Some(txt.as_str()))
            {
                related.push(txt);
            }
        }
        if related.len() >= 10 {
            break;
        }
    }

    let body_text = doc.root_element().text().collect::<Vec<_>>().join(" ");
    let total = Regex::new(r"About ([\d,\.]+) results").unwrap()
        .captures(&body_text)
        .map(|c| c[1].to_string());
    let mut featured: Option<String> = None;
    for s in ["div.xpdopen", "div.hgKElc", "span.hgKElc", "div.IZ6rdc"] {
        if let Some(el) = doc.select(&sel(s)).next() {
            let t = text_of(el);
            if t.len() > 30 {
                featured = Some(t.chars().take(2000).collect());
                break;
            }
        }
    }

    let mut out = json!({
        "results": results,
        "related_searches": related,
        "total_results": total,
        "featured_snippet": featured,
    });
    if let Some(fx) = parse_fx_widget(html) {
        out["fx_rate"] = fx;
    }
    out
}

pub fn parse_fx_widget(html: &str) -> Option<Value> {
    let doc = Html::parse_document(html);
    for span in doc.select(&sel("span.DFlfde[data-value]")) {
        let value: f64 = span.value().attr("data-value")?.parse().ok()?;
        let mut to_name: Option<String> = None;
        let mut node = span.parent();
        for _ in 0..3 {
            let Some(n) = node else { break };
            if let Some(el) = ElementRef::wrap(n) {
                if let Some(t) = el.select(&sel("span.MWvIVe[data-name]")).next() {
                    to_name = t.value().attr("data-name").map(|s| s.to_string());
                    break;
                }
            }
            node = n.parent();
        }
        // Nama mata uang asal: span[data-name] terakhir sebelum widget.
        let mut from_name: Option<String> = None;
        for s in doc.select(&sel("span[data-name]")) {
            let name = s.value().attr("data-name").unwrap_or("");
            if Some(name) != to_name.as_deref() && !name.is_empty() {
                from_name = Some(name.to_string());
                break;
            }
        }
        return Some(json!({
            "rate": value,
            "from": from_name,
            "to": to_name,
            "formatted": text_of(span),
        }));
    }
    None
}

pub fn parse_images(html: &str) -> Vec<Value> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    // Strategi 1: rg_meta klasik (JSON di dalam div).
    let rg = Regex::new(r#"class="rg_meta[^>]*>([^<]+)<"#).unwrap();
    for cap in rg.captures_iter(html) {
        let raw = cap[1].replace("&quot;", "\"").replace("&amp;", "&");
        if let Ok(d) = serde_json::from_str::<Value>(&raw) {
            if let Some(ou) = d["ou"].as_str() {
                if seen.insert(ou.to_string()) {
                    results.push(json!({
                        "image_url": ou, "page_url": d["ru"], "title": d["pt"],
                        "thumbnail": d["tu"], "width": d["ow"], "height": d["oh"],
                    }));
                }
            }
        }
    }
    // Strategi 2: AF_initData ["https://...jpg",w,h].
    if results.is_empty() {
        let af = Regex::new(r#"\["(https://[^"]+\.(?:jpg|jpeg|png|webp|gif)[^"]*)",(\d+),(\d+)\]"#).unwrap();
        for cap in af.captures_iter(html) {
            let ou = cap[1].to_string();
            if seen.insert(ou.clone()) {
                results.push(json!({
                    "image_url": ou, "page_url": null, "title": null, "thumbnail": null,
                    "width": cap[2].parse::<i64>().ok(), "height": cap[3].parse::<i64>().ok(),
                }));
            }
        }
    }
    // Strategi 3: thumbnail encrypted-tbn di <img>.
    if results.is_empty() {
        let doc = Html::parse_document(html);
        for img in doc.select(&sel("img[src]")) {
            let src = img.value().attr("src").unwrap_or("");
            if src.contains("encrypted-tbn") && seen.insert(src.to_string()) {
                results.push(json!({
                    "image_url": src, "page_url": null,
                    "title": img.value().attr("alt"), "thumbnail": src,
                    "width": null, "height": null, "note": "thumbnail saja (markup penuh butuh JS)",
                }));
            }
        }
    }
    results
}

pub fn parse_shopping(html: &str) -> Vec<Value> {
    let doc = Html::parse_document(html);
    let price_re = Regex::new(r"(?:US\$|U\$|\$|Rp)\s?[\d.,]+").unwrap();
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for card in doc.select(&sel("div.gkQHve")) {
        let title = text_of(card);
        if title.is_empty() || !seen.insert(title.to_lowercase()) {
            continue;
        }
        // Kontainer kartu: leluhur div.MUWJ8c atau parent.
        let mut info = title.clone();
        let mut node = card.parent();
        for _ in 0..3 {
            let Some(n) = node else { break };
            if let Some(el) = ElementRef::wrap(n) {
                let t = text_of(el);
                if t.len() > title.len() {
                    info = t;
                    break;
                }
            }
            node = n.parent();
        }
        let rest = info.strip_prefix(&title).unwrap_or(&info).trim().to_string();
        let prices: Vec<String> = price_re.find_iter(&rest).map(|m| m.as_str().to_string()).collect();
        let rating = Regex::new(r"(\d[.,]\d)\s*\((\d[\d.,]*)\)").unwrap().captures(&rest);
        results.push(json!({
            "title": title,
            "url": null,
            "price": prices.first(),
            "was_price": prices.get(1),
            "merchant": null,
            "rating": rating.as_ref().map(|c| c[1].to_string()),
            "reviews": rating.as_ref().map(|c| c[2].to_string()),
            "info": rest.chars().take(300).collect::<String>(),
        }));
    }
    if results.is_empty() {
        // Fallback: hasil web biasa diperkaya harga dari snippet.
        if let Some(arr) = parse_web(html)["results"].as_array() {
            for r in arr {
                let snippet = r["snippet"].as_str().unwrap_or("");
                let price = price_re.find(snippet).map(|m| m.as_str().to_string());
                results.push(json!({
                    "title": r["title"], "url": r["url"], "price": price,
                    "was_price": null, "merchant": null, "rating": null,
                    "reviews": null, "info": snippet,
                }));
            }
        }
    }
    results
}

pub fn parse_scholar(html: &str) -> Vec<Value> {
    let doc = Html::parse_document(html);
    let base = "https://scholar.google.com";
    let mut results = Vec::new();
    for div in doc.select(&sel("div.gs_ri")) {
        let Some(h3) = div.select(&sel("h3.gs_rt")).next() else { continue };
        let title = text_of(h3);
        let link = h3.select(&sel("a[href]")).next().map(|a| {
            let h = a.value().attr("href").unwrap_or("");
            if h.starts_with("http") { h.to_string() } else { format!("{base}{h}") }
        });
        let meta = div.select(&sel("div.gs_a")).next().map(text_of).unwrap_or_default();
        let snippet = div.select(&sel("div.gs_rs")).next().map(text_of).unwrap_or_default();
        let (mut cited_by, mut cited_url, mut pdf_url) = (None::<i64>, None::<String>, None::<String>);
        for a in div.select(&sel("div.gs_fl a[href]")) {
            let t = text_of(a);
            let h = a.value().attr("href").unwrap_or("");
            let abs = if h.starts_with("http") { h.to_string() } else { format!("{base}{h}") };
            if t.starts_with("Cited by") {
                cited_by = Regex::new(r"\d+").unwrap().find(&t).and_then(|m| m.as_str().parse().ok());
                cited_url = Some(abs.clone());
            }
            if t == "[PDF]" || h.to_lowercase().ends_with(".pdf") {
                pdf_url = Some(abs);
            }
        }
        let cluster = cited_url.as_deref().and_then(|u| {
            Regex::new(r"cites=(\d+)").unwrap().captures(u).map(|c| c[1].to_string())
        });
        results.push(json!({
            "title": title, "url": link, "authors_venue": meta, "snippet": snippet,
            "cited_by": cited_by, "cited_by_url": cited_url,
            "cluster_id": cluster, "pdf_url": pdf_url,
        }));
    }
    results
}

pub fn parse_ai_mode(html: &str, query: &str) -> Value {
    let doc = Html::parse_document(html);
    let container = doc
        .select(&sel("div.Rty6Hf"))
        .next()
        .or_else(|| doc.select(&sel("div.tonYlb.Uphzyf")).next());
    let Some(container) = container else {
        return json!({"answer": null, "sources": [], "results": []});
    };
    let mut text = text_of(container);
    for prefix in ["Disalin Salin Edit ", &format!("{query} Balasan Mode AI untuk {query} ")] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.to_string();
        }
    }
    for stop in ["Salin link", "AI dapat membuat kesalahan", "Respons baik", "Tentang respons ini"] {
        if let Some(idx) = text.find(stop) {
            text.truncate(idx);
        }
    }
    let text = text.trim().to_string();
    let answer = if text.len() < 10 { None } else { Some(text) };

    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    for a in doc.select(&sel("a[href]")) {
        let href = a.value().attr("href").unwrap_or("");
        if !href.starts_with("http") {
            continue;
        }
        let host = url::Url::parse(href).map(|u| u.host_str().unwrap_or("").to_string()).unwrap_or_default();
        if host.contains("google.") || !seen.insert(href.to_string()) {
            continue;
        }
        sources.push(json!({"title": text_of(a).chars().take(120).collect::<String>(), "url": href}));
        if sources.len() >= 10 {
            break;
        }
    }
    json!({"answer": answer, "sources": sources.clone(), "results": sources})
}

// ------------------------------------------------------------------ RSS --

/// Parser RSS generik (quick-xml): item -> map field teks.
pub fn parse_rss_items(xml: &str) -> Result<Vec<std::collections::HashMap<String, String>>, String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut items = Vec::new();
    let mut current: Option<std::collections::HashMap<String, String>> = None;
    let mut field: Option<String> = None;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "item" {
                    current = Some(Default::default());
                } else if current.is_some() {
                    field = Some(name);
                }
            }
            Ok(Event::Text(e)) => {
                if let (Some(item), Some(f)) = (&mut current, &field) {
                    let txt = e.unescape().map(|c| c.into_owned()).unwrap_or_default();
                    item.entry(f.clone()).or_default().push_str(&txt);
                }
            }
            Ok(Event::CData(e)) => {
                if let (Some(item), Some(f)) = (&mut current, &field) {
                    let txt = String::from_utf8_lossy(e.as_ref()).to_string();
                    item.entry(f.clone()).or_default().push_str(&txt);
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "item" {
                    if let Some(item) = current.take() {
                        items.push(item);
                    }
                } else if field.as_deref() == Some(name.as_str()) {
                    field = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("RSS XML error di posisi {}: {e}", reader.buffer_position())),
            _ => {}
        }
        buf.clear();
    }
    if items.is_empty() && !xml.contains("<item") {
        return Err("tidak ada <item> di RSS (mungkin bukan RSS)".into());
    }
    Ok(items)
}

fn strip_tags(s: &str) -> String {
    let re = Regex::new(r"<[^>]+>").unwrap();
    re.replace_all(s, " ").split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_news_rss(xml: &str) -> Result<Vec<Value>, String> {
    Ok(parse_rss_items(xml)?
        .iter()
        .map(|it| {
            json!({
                "title": it.get("title").map(|s| s.trim()).unwrap_or(""),
                "url": it.get("link").map(|s| s.trim()).unwrap_or(""),
                "published": it.get("pubDate").map(|s| s.trim()).unwrap_or(""),
                "source": it.get("source").map(|s| s.trim()).unwrap_or(""),
                "snippet": strip_tags(it.get("description").map(|s| s.as_str()).unwrap_or("")).chars().take(500).collect::<String>(),
            })
        })
        .collect())
}

pub fn parse_trends_rss(xml: &str) -> Result<Vec<Value>, String> {
    Ok(parse_rss_items(xml)?
        .iter()
        .map(|it| {
            json!({
                "title": it.get("title").map(|s| s.trim()).unwrap_or(""),
                "traffic": it.get("ht:approx_traffic").map(|s| s.trim()).unwrap_or(""),
                "published": it.get("pubDate").map(|s| s.trim()).unwrap_or(""),
                "url": it.get("link").map(|s| s.trim()).unwrap_or(""),
                "description": strip_tags(it.get("description").map(|s| s.as_str()).unwrap_or("")).chars().take(400).collect::<String>(),
                "picture": it.get("ht:picture").map(|s| s.trim()).unwrap_or(""),
            })
        })
        .collect())
}

// ----------------------------------------------------------------- JSON --

fn strip_html(s: &str) -> String {
    strip_tags(&s.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'"))
}

pub fn parse_patents(data: &Value) -> Value {
    let mut out = Vec::new();
    let res = &data["results"];
    if let Some(clusters) = res["cluster"].as_array() {
        for cl in clusters {
            if let Some(items) = cl["result"].as_array() {
                for r in items {
                    let p = &r["patent"];
                    let num = p["publication_number"].as_str().unwrap_or("");
                    out.push(json!({
                        "title": strip_html(p["title"].as_str().unwrap_or("")),
                        "publication_number": num,
                        "url": if num.is_empty() { Value::Null } else { json!(format!("https://patents.google.com/patent/{num}/en")) },
                        "snippet": strip_html(p["snippet"].as_str().unwrap_or("")).chars().take(500).collect::<String>(),
                        "inventors": p["inventor"], "assignee": p["assignee"],
                        "priority_date": p["priority_date"], "filing_date": p["filing_date"],
                        "grant_date": p["grant_date"], "pdf_url": p["pdf"],
                    }));
                }
            }
        }
    }
    json!({"total": res["total_num_results"], "results": out})
}

fn find_quote_entry(obj: &Value) -> Option<Value> {
    if let Some(arr) = obj.as_array() {
        if arr.len() > 7 {
            if let Some(q) = arr[5].as_array() {
                if !q.is_empty() && q[0].is_number() && arr[2].as_str().map(|s| s.len() > 2).unwrap_or(false) {
                    let equity = arr[1].as_array().map(|a| a.len() == 2).unwrap_or(false);
                    if equity || arr[1].is_null() {
                        return Some(obj.clone());
                    }
                }
            }
        }
        for item in arr {
            if let Some(found) = find_quote_entry(item) {
                return Some(found);
            }
        }
    }
    None
}

fn scan_pair_info(entry: &Value) -> (Option<String>, Option<Vec<String>>) {
    fn walk(o: &Value, symbol: &mut Option<String>, pair: &mut Option<Vec<String>>) {
        match o {
            Value::String(s) => {
                if symbol.is_none()
                    && Regex::new(r"^[A-Z]{2,6}-[A-Z]{2,6}$").unwrap().is_match(s)
                {
                    *symbol = Some(s.clone());
                }
            }
            Value::Array(arr) => {
                if pair.is_none() && arr.len() >= 4 {
                    let strs: Vec<Option<&str>> = arr[..4].iter().map(|v| v.as_str()).collect();
                    if strs.iter().all(|s| s.is_some()) {
                        let code = Regex::new(r"^[A-Z]{3}$").unwrap();
                        if code.is_match(strs[0].unwrap()) && code.is_match(strs[1].unwrap()) {
                            *pair = Some(strs.iter().map(|s| s.unwrap().to_string()).collect());
                        }
                    }
                }
                for x in arr {
                    walk(x, symbol, pair);
                }
            }
            _ => {}
        }
    }
    let (mut symbol, mut pair) = (None, None);
    walk(entry, &mut symbol, &mut pair);
    (symbol, pair)
}

pub fn parse_finance_quote(html: &str) -> Option<Value> {
    for key in ["ds:14", "ds:8", "ds:15"] {
        let marker = format!("key: '{key}'");
        let Some(pos) = html.find(&marker) else { continue };
        let Some(data_pos) = html[pos..].find("data:") else { continue };
        let rest = html[pos + data_pos + 5..].trim_start();
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let Some(Ok(data)) = stream.next() else { continue };
        let Some(entry) = find_quote_entry(&data) else { continue };
        let arr = entry.as_array().unwrap();
        let q = arr[5].as_array().unwrap();
        let get = |i: usize| arr.get(i).cloned().unwrap_or(Value::Null);
        let qget = |i: usize| q.get(i).cloned().unwrap_or(Value::Null);
        if let Some(pair) = arr[1].as_array() {
            let after = arr.get(16).and_then(|v| v.as_array()).cloned();
            return Some(json!({
                "ticker": pair[0], "exchange": pair[1], "name": arr[2],
                "currency": get(4), "price": qget(0), "change": qget(1),
                "change_pct": qget(2), "previous_close": get(7),
                "after_hours_price": after.as_ref().and_then(|a| a.first().cloned()),
                "after_hours_change": after.as_ref().and_then(|a| a.get(1).cloned()),
                "after_hours_change_pct": after.as_ref().and_then(|a| a.get(2).cloned()),
            }));
        }
        let (symbol, pair) = scan_pair_info(&entry);
        let (base, quote_ccy, base_name, quote_name) = match &pair {
            Some(p) => (Some(p[0].clone()), Some(p[1].clone()), Some(p[2].clone()), Some(p[3].clone())),
            None => (None, None, None, None),
        };
        return Some(json!({
            "symbol": symbol,
            "pair": match (&base, &quote_ccy) { (Some(b), Some(q)) => json!(format!("{b}/{q}")), _ => arr[2].clone() },
            "base": base, "quote_currency": quote_ccy,
            "base_name": base_name, "quote_name": quote_name,
            "name": arr[2], "price": qget(0), "change": qget(1),
            "change_pct": qget(2), "previous_close": get(7),
        }));
    }
    None
}

// -------------------------------------------------------------- kurs BI --

fn id_number(text: &str) -> Option<f64> {
    let t = text.trim();
    if !t.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    t.replace('.', "").replace(',', ".").parse().ok()
}

pub fn parse_kurs_bi(html: &str) -> Value {
    let doc = Html::parse_document(html);
    let mut names: std::collections::HashMap<String, String> = Default::default();
    let mut rates: Vec<Value> = Vec::new();
    let code_re = Regex::new(r"^[A-Z]{3}$").unwrap();
    for table in doc.select(&sel("table")) {
        let rows: Vec<ElementRef> = table.select(&sel("tr")).collect();
        if rows.is_empty() {
            continue;
        }
        let header = text_of(rows[0]).to_lowercase();
        let cells_of = |row: ElementRef| -> Vec<String> {
            row.select(&sel("td")).map(text_of).collect()
        };
        if header.contains("kurs jual") {
            for row in &rows[1..] {
                let cells = cells_of(*row);
                if cells.len() >= 4 && code_re.is_match(&cells[0]) {
                    rates.push(json!({
                        "currency": cells[0],
                        "unit": id_number(&cells[1]).unwrap_or(1.0),
                        "sell": id_number(&cells[2]),
                        "buy": id_number(&cells[3]),
                    }));
                }
            }
        } else if header.contains("nama mata uang") {
            for row in &rows[1..] {
                let cells = cells_of(*row);
                if cells.len() >= 2 && code_re.is_match(&cells[0]) {
                    names.insert(cells[0].clone(), cells[1].clone());
                }
            }
        }
    }
    for r in &mut rates {
        let cur = r["currency"].as_str().unwrap_or("").to_string();
        r["name"] = json!(names.get(&cur).cloned().unwrap_or_default());
    }
    json!({"rates": rates})
}

// ---------------------------------------------------------------- crawl --

pub fn parse_crawl(html: &str, max_chars: usize, include_links: bool) -> Value {
    // Buang script/style sebelum parse agar teksnya tidak ikut.
    let mut cleaned = html.to_string();
    for tag in ["script", "style", "noscript"] {
        let re = Regex::new(&format!(r"(?is)<{tag}[^>]*>.*?</{tag}>")).unwrap();
        cleaned = re.replace_all(&cleaned, " ").into_owned();
    }
    let doc = Html::parse_document(&cleaned);
    let title = doc.select(&sel("title")).next().map(text_of).unwrap_or_default();
    let mut description = String::new();
    for m in doc.select(&sel("meta")) {
        let name = m.value().attr("name").unwrap_or("");
        let prop = m.value().attr("property").unwrap_or("");
        if name == "description" || prop == "og:description" {
            description = m.value().attr("content").unwrap_or("").trim().to_string();
            if !description.is_empty() {
                break;
            }
        }
    }
    // Teks utama: paragraf/heading/list di main/article/body.
    let scope = doc.select(&sel("main")).next().or_else(|| doc.select(&sel("article")).next()).or_else(|| doc.select(&sel("body")).next());
    let mut chunks: Vec<String> = Vec::new();
    if let Some(scope) = scope {
        for el in scope.select(&sel("h1, h2, h3, h4, p, li, td, blockquote, pre")) {
            let t = text_of(el);
            if t.len() >= 2 && chunks.last() != Some(&t) {
                chunks.push(t);
            }
        }
        if chunks.is_empty() {
            chunks.push(text_of(scope));
        }
    }
    let text: String = chunks.join("\n").chars().take(max_chars.max(500)).collect();

    let mut out = json!({"title": title, "description": description, "text": text});
    if include_links {
        let mut links = Vec::new();
        let mut seen = HashSet::new();
        for a in doc.select(&sel("a[href]")) {
            let href = a.value().attr("href").unwrap_or("");
            if href.starts_with("http") && seen.insert(href.to_string()) {
                links.push(json!({"text": text_of(a).chars().take(120).collect::<String>(), "url": href}));
                if links.len() >= 50 {
                    break;
                }
            }
        }
        out["links"] = json!(links);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERP: &str = include_str!("../tests/fixtures/serp.html");
    const NEWS: &str = include_str!("../tests/fixtures/news_rss.xml");
    const TRENDS: &str = include_str!("../tests/fixtures/trends_rss.xml");

    #[test]
    fn serp_multi_strategy_and_dedupe() {
        let out = parse_web(SERP);
        let results = out["results"].as_array().unwrap();
        assert_eq!(results.len(), 3, "duplikat harus dibuang: {results:?}");
        assert_eq!(results[0]["title"], "Rust MCP Guide");
        assert_eq!(results[0]["url"], "https://example.com/rust-mcp"); // /url?q= dibersihkan
        assert!(results[0]["snippet"].as_str().unwrap().contains("serde_json"));
        assert_eq!(results[1]["url"], "https://docs.rs/serde_json");
        // /goto opaque -> rekonstruksi dari cite
        assert_eq!(results[2]["url"], "https://modern.example.org/page");
        assert_eq!(out["total_results"], "1,230,000");
        let related = out["related_searches"].as_array().unwrap();
        assert!(related.iter().any(|r| r == "rust mcp server"));
    }

    #[test]
    fn fx_widget_from_serp() {
        let fx = parse_fx_widget(SERP).unwrap();
        assert_eq!(fx["rate"], 18035.5);
        assert_eq!(fx["from"], "United States Dollar");
        assert_eq!(fx["to"], "Indonesian Rupiah");
        assert_eq!(fx["formatted"], "18,035.50");
    }

    #[test]
    fn clean_and_reconstruct_url() {
        assert_eq!(clean_google_url(Some("/url?q=https%3A%2F%2Fexample.com%2Fa&sa=U")).unwrap(), "https://example.com/a");
        assert_eq!(clean_google_url(Some("/search?q=x")), None);
        assert_eq!(reconstruct_url(Some("example.com › docs › intro")).unwrap(), "https://example.com/docs/intro");
        assert_eq!(reconstruct_url(Some("1,5 rb+ suka · kemarin")), None);
        assert_eq!(reconstruct_url(Some("example.com › ...")), None);
    }

    #[test]
    fn news_rss_fixture() {
        let items = parse_news_rss(NEWS).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["source"], "Contoh News");
        assert_eq!(items[0]["published"], "Wed, 16 Dec 2026 10:00:00 GMT");
        assert!(items[0]["snippet"].as_str().unwrap().contains("Ringkasan berita satu"));
    }

    #[test]
    fn trends_rss_fixture() {
        let items = parse_trends_rss(TRENDS).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["traffic"], "200K+");
        assert_eq!(items[0]["picture"], "https://example.com/pic.jpg");
    }

    #[test]
    fn rss_garbage_is_error_not_empty() {
        assert!(parse_news_rss("<html>bukan rss</html>").is_err());
    }

    #[test]
    fn scholar_parse() {
        let html = r#"<div class="gs_ri"><h3 class="gs_rt"><a href="https://arxiv.org/abs/1234">Paper Hebat</a></h3>
        <div class="gs_a">A Penulis - Nature, 2026</div><div class="gs_rs">Abstrak singkat.</div>
        <div class="gs_fl"><a href="/scholar?cites=987654&hl=en">Cited by 42</a>
        <a href="https://example.com/paper.pdf">[PDF]</a></div></div>"#;
        let r = parse_scholar(html);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["cited_by"], 42);
        assert_eq!(r[0]["cluster_id"], "987654");
        assert_eq!(r[0]["pdf_url"], "https://example.com/paper.pdf");
    }

    #[test]
    fn patents_parse() {
        let data = json!({"results": {"total_num_results": 1, "cluster": [{"result": [
            {"patent": {"title": "Widget &amp; <b>Gadget</b>", "publication_number": "US1234567B2",
             "snippet": "A <i>widget</i>", "inventor": "X", "assignee": "Y",
             "priority_date": "2020-01-01", "filing_date": "2021-01-01",
             "grant_date": "2023-01-01", "pdf": "https://example.com/p.pdf"}}
        ]}]}});
        let out = parse_patents(&data);
        assert_eq!(out["total"], 1);
        assert_eq!(out["results"][0]["url"], "https://patents.google.com/patent/US1234567B2/en");
        assert_eq!(out["results"][0]["title"], "Widget & Gadget");
    }

    #[test]
    fn finance_equity_and_forex() {
        let equity = r#"<script>AF_initDataCallback({key: 'ds:14', data: [[["m1",["BBCA","IDX"],"Bank Central Asia",0,"IDR",[9500.0,50.0,0.53],null,9450.0]]]});</script>"#;
        let q = parse_finance_quote(equity).unwrap();
        assert_eq!(q["ticker"], "BBCA");
        assert_eq!(q["price"], 9500.0);
        assert_eq!(q["previous_close"], 9450.0);

        let forex = r#"<script>AF_initDataCallback({key: 'ds:14', data: [[["m2",null,"USD / IDR",3,null,[18035.0,10.0,0.05],null,18025.0,["USD-IDR",["USD","IDR","United States Dollar","Indonesian Rupiah"]]]]]});</script>"#;
        let q = parse_finance_quote(forex).unwrap();
        assert_eq!(q["pair"], "USD/IDR");
        assert_eq!(q["price"], 18035.0);
        assert_eq!(parse_finance_quote("<html>kosong</html>"), None);
    }

    #[test]
    fn kurs_bi_parse_id_numbers() {
        let html = r#"<table><tr><td>Mata Uang</td><td>Nama Mata Uang</td></tr>
        <tr><td>USD</td><td>Dolar Amerika Serikat</td></tr></table>
        <table><tr><th>Mata Uang</th><th>Nilai</th><th>Kurs Jual</th><th>Kurs Beli</th></tr>
        <tr><td>USD</td><td>1</td><td>18.100,00</td><td>17.900,00</td></tr></table>"#;
        let out = parse_kurs_bi(html);
        assert_eq!(out["rates"][0]["currency"], "USD");
        assert_eq!(out["rates"][0]["sell"], 18100.0);
        assert_eq!(out["rates"][0]["name"], "Dolar Amerika Serikat");
    }

    #[test]
    fn images_and_shopping_parse() {
        let img_html = r#"<div class="rg_meta">{"ou":"https://example.com/a.jpg","ru":"https://example.com/p","pt":"Foto","tu":"https://t.example.com/a.jpg","ow":800,"oh":600}</div>"#;
        let imgs = parse_images(img_html);
        assert_eq!(imgs[0]["image_url"], "https://example.com/a.jpg");
        assert_eq!(imgs[0]["width"], 800);

        let shop_html = r#"<div class="MUWJ8c"><div class="gkQHve">Sepatu Lari</div><div>Rp 499.000 Rp 799.000 4.8 (1.234)</div></div>"#;
        let items = parse_shopping(shop_html);
        assert_eq!(items[0]["title"], "Sepatu Lari");
        assert!(items[0]["price"].as_str().unwrap().contains("499"));
        assert_eq!(items[0]["rating"], "4.8");
    }

    #[test]
    fn crawl_parse_strips_scripts() {
        let html = r#"<html><head><title>Judul</title><meta name="description" content="Deskripsi"></head>
        <body><script>var rahasia=1;</script><main><h1>Halo</h1><p>Isi paragraf.</p>
        <a href="https://example.com/x">Tautan</a></main></body></html>"#;
        let out = parse_crawl(html, 8000, true);
        assert_eq!(out["title"], "Judul");
        assert_eq!(out["description"], "Deskripsi");
        assert!(out["text"].as_str().unwrap().contains("Isi paragraf"));
        assert!(!out["text"].as_str().unwrap().contains("rahasia"));
        assert_eq!(out["links"][0]["url"], "https://example.com/x");
    }

    #[test]
    fn ai_mode_empty_is_null_answer() {
        let out = parse_ai_mode("<html><body>shell</body></html>", "q");
        assert!(out["answer"].is_null());
    }
}
