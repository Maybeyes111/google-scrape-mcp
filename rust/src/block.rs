//! Deteksi halaman blokir Google (sorry/captcha/consent/JS shell/WAF).
//!
//! Prinsip (warisan versi Python): pakai marker *struktural*, bukan substring
//! mentah. String seperti "/sorry/index" atau "captcha" muncul juga di bundle
//! JS SERP normal, jadi mencocokkannya mentah-mentah akan salah klasifikasi
//! halaman hasil yang sehat sebagai blokir.

/// Jenis blokir yang terdeteksi. `None` = bukan halaman blokir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Captcha,
    Sorry,
    Consent,
    JsChallenge,
    Http429,
    Http403,
}

impl BlockKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            BlockKind::Captcha => "captcha",
            BlockKind::Sorry => "sorry",
            BlockKind::Consent => "consent",
            BlockKind::JsChallenge => "js_challenge",
            BlockKind::Http429 => "http_429",
            BlockKind::Http403 => "http_403",
        }
    }
    /// Status tool yang jujur untuk blokir ini.
    pub fn status(&self) -> &'static str {
        match self {
            BlockKind::Http429 => "rate_limited",
            _ => "blocked",
        }
    }
}

pub const BLOCKED_MSG: &str = "Google menampilkan halaman sorry/captcha/consent atau shell JS kosong \
(bot-check / rate-limit dari IP ini, bukan error kode). Port Rust ini TIDAK membypass captcha. \
Opsi: tunggu beberapa saat (backoff/cooldown aktif), kurangi laju request \
(GOOGLE_SCRAPE_MIN_INTERVAL), atau pakai tool RSS/JSON yang jarang diblokir: \
google_news_search, google_patents_search, google_suggest, google_trends_daily. \
Fallback browser Camoufox dari versi Python tidak diport.";

/// Shell "enable JavaScript" / "not a robot". Guard ukuran penting: shell JS
/// hanya ~90-250 KB dan tanpa <h3>; halaman hasil besar (images/shopping/AI)
/// memang tanpa <h3> dan sering memuat string enablejs di bundle-nya.
pub fn is_js_challenge(html: &str) -> bool {
    if html.contains("enablejs") && html.len() < 250_000 && !html.contains("<h3") && !html.contains("gs_rt") {
        return true;
    }
    let low = html.to_lowercase();
    if !html.contains("gs_rt") {
        if low.contains("not a robot") && low.contains("javascript") {
            return true;
        }
        if low.contains("can't perform the operation now") || low.contains("can’t perform the operation now") {
            return true;
        }
    }
    false
}

/// Klasifikasi respons: isi HTML + HTTP status + URL final (setelah redirect).
pub fn classify(html: &str, status: Option<u16>, final_url: &str) -> Option<BlockKind> {
    let url_low = final_url.to_lowercase();
    if url_low.contains("consent.google.") || url_low.contains("consent.youtube.") {
        return Some(BlockKind::Consent);
    }
    if url_low.contains("/sorry/") || url_low.contains("/sorry?") {
        return Some(BlockKind::Sorry);
    }
    if status == Some(429) {
        return Some(BlockKind::Http429);
    }
    if !html.is_empty() {
        if is_js_challenge(html) {
            return Some(BlockKind::JsChallenge);
        }
        let low = html.to_lowercase();
        if html.contains("id=\"captcha-form\"")
            || html.contains("id='captcha-form'")
            || html.contains("action=\"/sorry")
            || html.contains("action='/sorry")
            || low.contains("our systems have detected unusual traffic")
            || low.contains("detected unusual traffic from your computer network")
        {
            return Some(BlockKind::Captcha);
        }
        if (low.contains("consent.google.com") || low.contains("before you continue to google"))
            && !html.contains("<h3")
        {
            return Some(BlockKind::Consent);
        }
        // WAF generik: halaman pendek berisi penanda blokir eksplisit.
        if html.len() < 20_000
            && (low.contains("access denied") && low.contains("captcha")
                || low.contains("please verify you are a human")
                || low.contains("verify you are human"))
        {
            return Some(BlockKind::Captcha);
        }
    }
    if status == Some(403) {
        return Some(BlockKind::Http403);
    }
    None
}

#[allow(dead_code)] // API paritas Python; dipakai unit test
pub fn is_blocked_page(html: &str) -> bool {
    classify(html, None, "").is_some()
}

/// Keluarga endpoint untuk bucket cooldown: search | scholar | finance | "".
pub fn endpoint_family(url: &str) -> &'static str {
    let low = url.to_lowercase();
    if low.contains("scholar.google") || low.contains("/scholar") {
        "scholar"
    } else if low.contains("/finance/quote") {
        "finance"
    } else if low.contains("google.") && low.contains("/search") {
        "search"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captcha_form_detected() {
        let html = r#"<html><form id="captcha-form" action="/sorry/index">x</form></html>"#;
        assert_eq!(classify(html, Some(200), "https://www.google.com/search"), Some(BlockKind::Captcha));
    }

    #[test]
    fn unusual_traffic_detected() {
        let html = "<html>Our systems have detected unusual traffic from your computer network.</html>";
        assert_eq!(classify(html, Some(200), ""), Some(BlockKind::Captcha));
    }

    #[test]
    fn sorry_redirect_detected_by_url() {
        assert_eq!(
            classify("<html>ok</html>", Some(200), "https://www.google.com/sorry/index?continue=x"),
            Some(BlockKind::Sorry)
        );
    }

    #[test]
    fn consent_detected() {
        assert_eq!(classify("", Some(200), "https://consent.google.com/m?continue=x"), Some(BlockKind::Consent));
        let html = "<html>Before you continue to Google we use cookies</html>";
        assert_eq!(classify(html, Some(200), ""), Some(BlockKind::Consent));
    }

    #[test]
    fn js_challenge_shell_detected() {
        let html = "<html><script src='/enablejs'></script>Please enable JavaScript</html>";
        assert_eq!(classify(html, Some(200), ""), Some(BlockKind::JsChallenge));
    }

    #[test]
    fn http_429_and_403() {
        assert_eq!(classify("", Some(429), ""), Some(BlockKind::Http429));
        assert_eq!(classify("", Some(429), "").unwrap().status(), "rate_limited");
        assert_eq!(classify("<html>no</html>", Some(403), ""), Some(BlockKind::Http403));
        assert_eq!(classify("", Some(403), "").unwrap().status(), "blocked");
    }

    #[test]
    fn normal_serp_not_blocked_despite_js_bundle_strings() {
        // Bundle JS SERP normal memuat "/sorry/index" dan "captcha" sebagai string.
        let html = r#"<html><script>var x="/sorry/index";var c="captcha";</script>
        <div class="g"><a href="https://example.com"><h3>Example</h3></a></div></html>"#;
        assert_eq!(classify(html, Some(200), "https://www.google.com/search?q=x"), None);
        assert!(!is_blocked_page(html));
    }

    #[test]
    fn large_page_with_enablejs_not_challenge() {
        let mut html = String::from("<html>enablejs");
        html.push_str(&"x".repeat(300_000));
        html.push_str("</html>");
        assert_eq!(classify(&html, Some(200), ""), None);
    }

    #[test]
    fn families() {
        assert_eq!(endpoint_family("https://scholar.google.com/scholar?q=x"), "scholar");
        assert_eq!(endpoint_family("https://www.google.com/finance/quote/BBCA:IDX"), "finance");
        assert_eq!(endpoint_family("https://www.google.com/search?q=x"), "search");
        assert_eq!(endpoint_family("https://news.google.com/rss"), "");
    }
}
