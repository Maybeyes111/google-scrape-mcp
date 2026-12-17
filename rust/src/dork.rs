//! Penyusun query dorking terstruktur -> string operator Google.
//!
//! Agresif di *fitur* (operator lengkap), bukan di flood: query hasil
//! susunan tetap melewati throttle global + deteksi blokir yang sama.

use serde_json::Value;

fn s(args: &Value, key: &str) -> String {
    args.get(key).and_then(|v| v.as_str()).unwrap_or("").trim().to_string()
}

/// Kutip frasa bila mengandung spasi (atau selalu, untuk exact_phrase).
fn quote(v: &str) -> String {
    let v = v.trim().trim_matches('"');
    format!("\"{}\"", v.replace('"', ""))
}

fn op_value(v: &str) -> String {
    let v = v.trim();
    if v.contains(char::is_whitespace) {
        quote(v)
    } else {
        v.to_string()
    }
}

/// Normalisasi site: buang skema, path, wildcard di depan.
pub fn normalize_site(raw: &str) -> String {
    let mut v = raw.trim().to_lowercase();
    for p in ["https://", "http://"] {
        if let Some(rest) = v.strip_prefix(p) {
            v = rest.to_string();
        }
    }
    v = v.trim_start_matches("*.").to_string();
    v.split('/').next().unwrap_or("").trim_end_matches('.').to_string()
}

fn valid_date(v: &str) -> bool {
    let p: Vec<&str> = v.split('-').collect();
    p.len() == 3
        && p[0].len() == 4
        && p[0].chars().all(|c| c.is_ascii_digit())
        && p[1].len() == 2
        && p[1].parse::<u32>().map(|m| (1..=12).contains(&m)).unwrap_or(false)
        && p[2].len() == 2
        && p[2].parse::<u32>().map(|d| (1..=31).contains(&d)).unwrap_or(false)
}

/// Susun query dari parameter terstruktur. Error bila kosong / tanggal invalid.
pub fn build_dork_query(args: &Value) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();

    let query = s(args, "query");
    if !query.is_empty() {
        parts.push(query);
    }
    let exact = s(args, "exact_phrase");
    if !exact.is_empty() {
        parts.push(quote(&exact));
    }
    let site = s(args, "site");
    if !site.is_empty() {
        let site = normalize_site(&site);
        if site.is_empty() || !site.contains('.') {
            return Err(format!("site tidak valid: '{}'", s(args, "site")));
        }
        parts.push(format!("site:{}", site));
    }
    let filetype = s(args, "filetype");
    if !filetype.is_empty() {
        let ft = filetype.trim_start_matches('.').to_lowercase();
        if !ft.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(format!("filetype tidak valid: '{}'", filetype));
        }
        parts.push(format!("filetype:{}", ft));
    }
    for (key, op) in [("intitle", "intitle"), ("inurl", "inurl"), ("intext", "intext"), ("inanchor", "inanchor")] {
        let v = s(args, key);
        if !v.is_empty() {
            parts.push(format!("{}:{}", op, op_value(&v)));
        }
    }
    // exclude: array string (atau string tunggal) -> -term / -"frasa"
    match args.get("exclude") {
        Some(Value::Array(items)) => {
            for it in items {
                if let Some(t) = it.as_str() {
                    let t = t.trim().trim_start_matches('-');
                    if !t.is_empty() {
                        parts.push(format!("-{}", op_value(t)));
                    }
                }
            }
        }
        Some(Value::String(t)) if !t.trim().is_empty() => {
            parts.push(format!("-{}", op_value(t.trim().trim_start_matches('-'))));
        }
        _ => {}
    }
    for (key, op) in [("date_after", "after"), ("date_before", "before")] {
        let v = s(args, key);
        if !v.is_empty() {
            if !valid_date(&v) {
                return Err(format!("{} harus format YYYY-MM-DD, dapat '{}'", key, v));
            }
            parts.push(format!("{}:{}", op, v));
        }
    }
    // Operator mentah tambahan, mis. "cache:" tidak didukung Google lagi —
    // tetap diteruskan apa adanya bila pengguna memintanya eksplisit.
    let extra = s(args, "extra_operators");
    if !extra.is_empty() {
        parts.push(extra);
    }

    if parts.is_empty() {
        return Err("google_dork butuh minimal satu dari: query, exact_phrase, site, filetype, intitle, inurl, intext".into());
    }
    Ok(parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn full_dork() {
        let q = build_dork_query(&json!({
            "query": "laporan tahunan",
            "site": "https://www.bi.go.id/id/statistik",
            "filetype": ".PDF",
            "intitle": "kurs transaksi",
            "inurl": "transaksi-bi",
            "intext": "USD",
            "exact_phrase": "kurs jual",
            "exclude": ["iklan", "situs judi online"],
            "date_after": "2026-01-01",
            "date_before": "2026-12-31"
        })).unwrap();
        assert_eq!(
            q,
            "laporan tahunan \"kurs jual\" site:www.bi.go.id filetype:pdf \
             intitle:\"kurs transaksi\" inurl:transaksi-bi intext:USD \
             -iklan -\"situs judi online\" after:2026-01-01 before:2026-12-31"
        );
    }

    #[test]
    fn site_only_and_normalize() {
        assert_eq!(build_dork_query(&json!({"site": "*.example.co.id/path"})).unwrap(), "site:example.co.id");
        assert_eq!(normalize_site("http://Example.COM/a/b"), "example.com");
    }

    #[test]
    fn empty_is_error() {
        assert!(build_dork_query(&json!({})).is_err());
        assert!(build_dork_query(&json!({"exclude": ["x"]})).is_ok()); // exclude saja sah
    }

    #[test]
    fn invalid_date_and_filetype() {
        assert!(build_dork_query(&json!({"query":"x","date_after":"01-01-2026"})).is_err());
        assert!(build_dork_query(&json!({"query":"x","date_after":"2026-13-01"})).is_err());
        assert!(build_dork_query(&json!({"query":"x","filetype":"p df"})).is_err());
        assert!(build_dork_query(&json!({"site":"localhost"})).is_err());
    }

    #[test]
    fn exclude_string_form() {
        assert_eq!(build_dork_query(&json!({"query":"rust","exclude":"-spam"})).unwrap(), "rust -spam");
    }
}
