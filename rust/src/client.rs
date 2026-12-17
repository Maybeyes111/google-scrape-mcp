//! HTTP client: wreq (BoringSSL via btls, emulasi TLS/HTTP2 Chrome149
//! dari wreq-util) + profil header Chrome 159 kita sendiri, cookies,
//! gzip/brotli/deflate/zstd, throttle global + jitter, cache TTL,
//! cooldown per-family dengan backoff eksponensial saat diblokir.
//! Tanpa bypass captcha.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex as StdMutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;

use crate::block::{classify, endpoint_family, BlockKind};

pub fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}
pub fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse::<f64>().ok()).map(|v| v as usize).unwrap_or(default)
}

#[derive(Debug, Clone)]
pub struct Config {
    pub min_interval: Duration,
    pub timeout: Duration,
    pub cache_ttl: Duration,
    pub cache_max: usize,
    pub retries: usize,          // total percobaan untuk 429/503
    pub block_cooldown: Duration, // cooldown dasar per-family saat blocked
    pub multi_concurrency: usize, // maks 4
    pub backoff_base: Duration,
    pub warmup: bool,             // homepage warm-up sebelum family search
    pub warm_ttl: Duration,
    pub proxy: Option<String>,    // GOOGLE_SCRAPE_PROXY / HTTPS_PROXY
    pub cookie_header: Option<String>, // bootstrap cookies impor (env/file)
    pub rotate_after: u32,        // blokir beruntun -> rotasi sesi (0=off)
}

impl Config {
    pub fn from_env() -> Self {
        Config {
            min_interval: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_MIN_INTERVAL", 1.0).max(0.0)),
            timeout: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_TIMEOUT", 25.0).max(1.0)),
            cache_ttl: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_CACHE_TTL", 600.0).max(0.0)),
            cache_max: env_usize("GOOGLE_SCRAPE_CACHE_MAX", 256).max(8),
            retries: env_usize("GOOGLE_SCRAPE_RETRIES", 2).clamp(1, 5),
            block_cooldown: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_BLOCK_COOLDOWN", 60.0).max(0.0)),
            multi_concurrency: env_usize("GOOGLE_SCRAPE_MULTI_CONCURRENCY", 4).clamp(1, 4),
            backoff_base: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_BACKOFF_BASE", 2.0).max(0.0)),
            warmup: std::env::var("GOOGLE_SCRAPE_WARMUP").map(|v| v != "0").unwrap_or(true),
            warm_ttl: Duration::from_secs_f64(env_f64("GOOGLE_SCRAPE_WARM_TTL", 600.0).max(0.0)),
            proxy: ["GOOGLE_SCRAPE_PROXY", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
                .iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty())),
            cookie_header: load_cookie_header(),
            rotate_after: env_usize("GOOGLE_SCRAPE_ROTATE_AFTER", 2) as u32,
        }
    }
}

/// Cookie bootstrap impor: GOOGLE_SCRAPE_COOKIES="NID=..; AEC=.." atau
/// GOOGLE_SCRAPE_COOKIE_FILE berisi JSON {"NID":".."} / teks mentah.
/// Ini jalur sah dari RESEARCH.md 3b: cookies dari sesi browser sendiri
/// yang sudah lolos, bukan solver/bypass. Nilai tidak pernah dilog.
pub fn parse_cookie_header(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() { return None; }
    if raw.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let obj = v.as_object()?;
        let parts: Vec<String> = obj.iter()
            .filter_map(|(k, val)| val.as_str().map(|x| format!("{k}={x}")))
            .collect();
        if parts.is_empty() { None } else { Some(parts.join("; ")) }
    } else if raw.contains('=') {
        Some(raw.trim_end_matches(';').trim().to_string())
    } else { None }
}
fn load_cookie_header() -> Option<String> {
    if let Ok(v) = std::env::var("GOOGLE_SCRAPE_COOKIES") {
        if let Some(c) = parse_cookie_header(&v) { return Some(c); }
    }
    let path = std::env::var("GOOGLE_SCRAPE_COOKIE_FILE").ok()?;
    parse_cookie_header(&std::fs::read_to_string(path).ok()?)
}
/// Redaksi proxy untuk diagnostics: skema+host saja, tanpa kredensial.
pub fn redact_proxy(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(u) => format!("{}://{}{}", u.scheme(), u.host_str().unwrap_or("?"),
            u.port().map(|p| format!(":{p}")).unwrap_or_default()),
        Err(_) => "invalid-proxy-url".to_string(),
    }
}
pub fn parse_retry_after(v: Option<&str>) -> Option<f64> {
    v.and_then(|x| x.trim().parse::<f64>().ok()).filter(|x| *x >= 0.0)
}

/// Profil header Chrome stabil terkini (Des 2026: Chrome 159, rilis
/// stable 8 Des 2026). Satu identitas stabil per sesi/proses: rotasi UA
/// acak antar-request adalah sinyal bot, apalagi bila sec-ch-ua/platform
/// tidak cocok dengan UA yang sedang dipakai (bug profil lama: UA
/// macOS/Linux/Edge dipasangi sec-ch-ua-platform "Windows" versi 131).
///
/// Nilai di-reverse dari capture publik Chrome 158/159:
/// - sec-ch-ua GREASE berubah tiap major; untuk 159 capture-nya
///   `"Google Chrome";v="159", "Not/A)Brand";v="8", "Chromium";v="159"`.
/// - Accept dokumen memuat image/jxl + signed-exchange sejak ~Chrome 15x.
/// - Urutan header navigasi Chrome: sec-ch-ua, sec-ch-ua-mobile,
///   sec-ch-ua-platform, upgrade-insecure-requests, user-agent, accept,
///   sec-fetch-site/mode/user/dest, accept-encoding, accept-language,
///   priority. Kita menyisipkan dalam urutan itu dan mendaftarkannya
///   sebagai orig_headers wreq supaya urutan dipertahankan di wire.
///   Sidik jari TLS/HTTP2 datang dari emulasi Chrome149 wreq-util
///   (konfigurasi TLS-nya sendiri beku sejak v132: GREASE, permute
///   extensions, ECH GREASE, MLKEM768, ALPS codepoint baru) — jadi
///   header mengaku 159 sedangkan TLS vintage 132-149; selisih itu
///   batas jujur spike ini, didokumentasikan di SPIKE.md.
#[allow(dead_code)] // major dipakai test konsistensi + dokumentasi profil
pub struct ChromeProfile {
    pub major: u32,
    pub user_agent: &'static str,
    pub sec_ch_ua: &'static str,
    pub sec_ch_ua_mobile: &'static str,
    pub sec_ch_ua_platform: &'static str,
    pub accept_language: &'static str,
}

pub const CHROME: ChromeProfile = ChromeProfile {
    major: 159,
    user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36",
    sec_ch_ua: "\"Google Chrome\";v=\"159\", \"Not/A)Brand\";v=\"8\", \"Chromium\";v=\"159\"",
    sec_ch_ua_mobile: "?0",
    sec_ch_ua_platform: "\"Windows\"",
    accept_language: "en-US,en;q=0.9,id;q=0.8",
};

pub const ACCEPT_DOCUMENT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,image/jxl,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7";
/// Accept XHR/fetch dari halaman Google (suggest dsb.): Chrome mengirim
/// */* untuk fetch() tanpa header Accept eksplisit dari halaman.
pub const ACCEPT_XHR: &str = "*/*";
/// Decoder wreq: gzip+deflate+brotli+zstd semua diaktifkan di
/// Cargo.toml, jadi klaim encoding ini jujur.
pub const ACCEPT_ENCODING: &str = "gzip, deflate, br, zstd";

/// Header terurut ala Chrome untuk satu request. `ajax=false` =
/// navigasi dokumen (sec-fetch-user ?1, priority u=0, i);
/// `ajax=true` = XHR/fetch same-origin (tanpa upgrade-insecure-requests
/// dan sec-fetch-user, priority u=1, i — Chrome tidak mengirim
/// X-Requested-With untuk fetch()).
pub fn chrome_headers(ajax: bool, referer: Option<&str>) -> Vec<(&'static str, String)> {
    let mut h: Vec<(&'static str, String)> = vec![
        ("sec-ch-ua", CHROME.sec_ch_ua.to_string()),
        ("sec-ch-ua-mobile", CHROME.sec_ch_ua_mobile.to_string()),
        ("sec-ch-ua-platform", CHROME.sec_ch_ua_platform.to_string()),
    ];
    if !ajax {
        h.push(("upgrade-insecure-requests", "1".to_string()));
    }
    h.push(("user-agent", CHROME.user_agent.to_string()));
    h.push(("accept", if ajax { ACCEPT_XHR } else { ACCEPT_DOCUMENT }.to_string()));
    if let Some(r) = referer {
        // Referer duduk setelah accept dalam urutan Chrome untuk
        // navigasi dari halaman lain; sec-fetch-site jadi same-origin
        // bila referer satu origin Google, selain itu cross-site.
        h.push(("referer", r.to_string()));
    }
    let site = if referer.is_some() { "same-origin" } else { "none" };
    h.push(("sec-fetch-site", site.to_string()));
    h.push(("sec-fetch-mode", if ajax { "cors" } else { "navigate" }.to_string()));
    if !ajax {
        h.push(("sec-fetch-user", "?1".to_string()));
    }
    h.push(("sec-fetch-dest", if ajax { "empty" } else { "document" }.to_string()));
    h.push(("accept-encoding", ACCEPT_ENCODING.to_string()));
    h.push(("accept-language", CHROME.accept_language.to_string()));
    h.push(("priority", if ajax { "u=1, i" } else { "u=0, i" }.to_string()));
    h
}

fn jitter(max: Duration, counter: u64) -> Duration {
    if max.is_zero() {
        return Duration::ZERO;
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let x = nanos ^ counter.wrapping_mul(0x9E3779B97F4A7C15);
    let frac = (x % 1000) as f64 / 1000.0;
    max.mul_f64(frac)
}

#[derive(Debug, Clone)]
pub struct Resp {
    pub status: u16,
    pub url: String,
    pub text: String,
    pub content_type: String,
    pub cached: bool,
    pub block: Option<BlockKind>,
    /// Diisi bila respons tidak benar-benar diambil dari jaringan karena
    /// cooldown blokir masih aktif (fail-fast, bukan hasil kosong).
    pub cooldown_left_secs: Option<f64>,
    pub retry_after_secs: Option<f64>,
}

#[derive(Clone)]
struct Cached {
    at: Instant,
    resp: Resp,
}

#[derive(Clone)]
struct BlockState {
    until: Instant,
    level: u32,
    reason: String,
}

pub struct Client {
    pub cfg: Config,
    // Pasangan client dalam Mutex agar sesi burned bisa dirotasi
    // (jar cookie segar) tanpa restart proses; clone wreq murah.
    http: StdMutex<(wreq::Client, wreq::Client)>,
    generation: AtomicU64,
    consecutive_blocks: AtomicU64,
    block_counts: StdMutex<HashMap<&'static str, u64>>,
    last_block: StdMutex<Option<String>>,
    warmed_at: StdMutex<Option<Instant>>,
    warmups: AtomicU64,
    gate: Mutex<Option<Instant>>, // waktu request terakhir dimulai
    cache: StdMutex<HashMap<String, Cached>>,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    requests: AtomicU64,
    blocked: StdMutex<HashMap<&'static str, BlockState>>,
}

#[derive(Debug, Clone, Default)]
pub struct FetchOpts {
    pub referer: Option<String>,
    pub ajax: bool,
    pub bypass_cache: bool,
    pub bypass_cooldown: bool,
}

impl Client {
    pub fn new(cfg: Config) -> Result<Self, String> {
        let force_http1 = std::env::var("GOOGLE_SCRAPE_HTTP1").map(|v| v == "1").unwrap_or(false);
        let http = Self::build_http(&cfg, force_http1)?;
        let http1 = Self::build_http(&cfg, true)?;
        Ok(Client {
            cfg,
            http: StdMutex::new((http, http1)),
            generation: AtomicU64::new(1),
            consecutive_blocks: AtomicU64::new(0),
            block_counts: StdMutex::new(HashMap::new()),
            last_block: StdMutex::new(None),
            warmed_at: StdMutex::new(None),
            warmups: AtomicU64::new(0),
            gate: Mutex::new(None),
            cache: StdMutex::new(HashMap::new()),
            cache_hits: AtomicU64::new(0),
            cache_misses: AtomicU64::new(0),
            requests: AtomicU64::new(0),
            blocked: StdMutex::new(HashMap::new()),
        })
    }

    fn build_http(cfg: &Config, http1_only: bool) -> Result<wreq::Client, String> {
        // Emulasi TLS/HTTP2 Chrome149 (terbaru di wreq-util 0.2.1) di
        // platform Windows, TAPI headers(false): header default emulasi
        // mengaku Chrome149, sedangkan profil kita Chrome159 — satu
        // identitas saja, jadi header tetap dari chrome_headers().
        // emulation() menimpa konfigurasi TLS/HTTP1/HTTP2/header, jadi
        // semua setting lain dipasang SESUDAHNYA.
        let emulation = wreq_util::Emulation::builder()
            .profile(wreq_util::Profile::Chrome149)
            .platform(wreq_util::Platform::Windows)
            .headers(false)
            .build();
        // Urutan header navigasi Chrome didaftarkan sebagai orig_headers
        // supaya wreq mengurutkan ulang HeaderMap sesuai urutan ini di
        // wire (termasuk header yang ditambah belakangan, mis. cookie).
        let mut orig = wreq::header::OrigHeaderMap::new();
        for name in [
            "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform",
            "upgrade-insecure-requests", "user-agent", "accept", "referer",
            "sec-fetch-site", "sec-fetch-mode", "sec-fetch-user",
            "sec-fetch-dest", "accept-encoding", "accept-language",
            "priority", "cookie",
        ] {
            orig.insert(name);
        }
        let mut builder = wreq::Client::builder()
            .emulation(emulation)
            .orig_headers(orig)
            .timeout(cfg.timeout)
            .cookie_store(true)
            .gzip(true)
            .brotli(true)
            .deflate(true)
            .zstd(true)
            .redirect(wreq::redirect::Policy::limited(10));
        // Trust store tambahan: jaringan dengan TLS-intercept sah (proxy
        // korporat/VM) menyajikan sertifikat dari CA lokalnya. Hormati
        // GOOGLE_SCRAPE_EXTRA_CA lalu SSL_CERT_FILE (konvensi OpenSSL/curl)
        // supaya CA itu dipercaya tanpa mematikan verifikasi.
        // Beda dari reqwest: tls_cert_store wreq MENGGANTI store default,
        // jadi store kustom harus memuat ulang root webpki + CA ekstra,
        // kalau tidak sertifikat publik ikut tidak dipercaya.
        for var in ["GOOGLE_SCRAPE_EXTRA_CA", "SSL_CERT_FILE"] {
            if let Ok(path) = std::env::var(var) {
                if let Ok(pem) = std::fs::read(&path) {
                    let store = wreq::tls::trust::CertStore::builder()
                        .add_der_certs(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().map(|c| c.as_ref()))
                        .add_pem_certs(split_pem_certs(&pem))
                        .build();
                    if let Ok(store) = store {
                        builder = builder.tls_cert_store(store);
                    }
                }
                break;
            }
        }
        // HTTP/1.1 hanya sebagai jalan keluar adaptif (env
        // GOOGLE_SCRAPE_HTTP1=1 atau fallback REFUSED_STREAM): sebagian
        // proxy MITM menggantung/menolak stream HTTP/2 untuk respons
        // besar (SERP) walau respons kecil (suggest) lewat.
        if http1_only {
            builder = builder.http1_only();
        }
        // Proxy milik pengguna sendiri (residential/korporat) via env.
        // Pool rotasi bawaan tidak ada: satu proxy eksplisit, jujur.
        if let Some(px) = &cfg.proxy {
            match wreq::Proxy::all(px.as_str()) {
                Ok(proxy) => builder = builder.proxy(proxy),
                Err(e) => return Err(format!("GOOGLE_SCRAPE_PROXY tidak valid: {e}")),
            }
        }
        builder
            .build()
            .map_err(|e| format!("gagal membangun HTTP client: {e}"))
    }

    fn cooldown_left(&self, family: &str) -> Option<(f64, String)> {
        if family.is_empty() {
            return None;
        }
        let map = self.blocked.lock().unwrap();
        let st = map.get(family)?;
        let left = st.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            None
        } else {
            Some((left.as_secs_f64(), st.reason.clone()))
        }
    }

    fn note_blocked(&self, family: &'static str, kind: BlockKind) {
        if family.is_empty() || self.cfg.block_cooldown.is_zero() {
            return;
        }
        let mut map = self.blocked.lock().unwrap();
        let level = map.get(family).map(|s| s.level + 1).unwrap_or(1);
        let cooldown = self
            .cfg
            .block_cooldown
            .mul_f64(2f64.powi((level - 1).min(6) as i32))
            .min(Duration::from_secs(3600));
        map.insert(
            family,
            BlockState {
                until: Instant::now() + cooldown,
                level,
                reason: format!("{} (level {})", kind.as_str(), level),
            },
        );
    }

    fn note_ok(&self, family: &str) {
        if !family.is_empty() {
            self.blocked.lock().unwrap().remove(family);
        }
    }

    pub fn blocked_families(&self) -> serde_json::Value {
        let map = self.blocked.lock().unwrap();
        let mut out = serde_json::Map::new();
        for (fam, st) in map.iter() {
            let left = st.until.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                out.insert(
                    fam.to_string(),
                    serde_json::json!({"reason": st.reason, "level": st.level, "left_secs": (left.as_secs_f64()*10.0).round()/10.0}),
                );
            }
        }
        serde_json::Value::Object(out)
    }

    pub fn cache_stats(&self) -> serde_json::Value {
        serde_json::json!({
            "entries": self.cache.lock().unwrap().len(),
            "ttl_secs": self.cfg.cache_ttl.as_secs_f64(),
            "max": self.cfg.cache_max,
            "hits": self.cache_hits.load(Ordering::Relaxed),
            "misses": self.cache_misses.load(Ordering::Relaxed),
            "requests_made": self.requests.load(Ordering::Relaxed),
        })
    }

    fn clients(&self) -> (wreq::Client, wreq::Client) {
        let g = self.http.lock().unwrap();
        (g.0.clone(), g.1.clone())
    }
    /// Rotasi sesi burned (RESEARCH.md 3c): jar cookie segar, generasi
    /// naik, warmup diulang. Cooldown family TIDAK dihapus — rotasi
    /// bukan cara mengakali rate-limit, hanya identitas bersih sesudahnya.
    fn rotate_session(&self) {
        let force_http1 = std::env::var("GOOGLE_SCRAPE_HTTP1").map(|v| v == "1").unwrap_or(false);
        if let (Ok(a), Ok(b)) = (Self::build_http(&self.cfg, force_http1), Self::build_http(&self.cfg, true)) {
            *self.http.lock().unwrap() = (a, b);
            self.generation.fetch_add(1, Ordering::Relaxed);
            self.consecutive_blocks.store(0, Ordering::Relaxed);
            *self.warmed_at.lock().unwrap() = None;
            eprintln!("[google-scrape] sesi dirotasi (generasi {}) setelah blokir beruntun", self.generation.load(Ordering::Relaxed));
        }
    }
    pub fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "session_generation": self.generation.load(Ordering::Relaxed),
            "consecutive_blocks": self.consecutive_blocks.load(Ordering::Relaxed),
            "block_counts": *self.block_counts.lock().unwrap(),
            "last_block": *self.last_block.lock().unwrap(),
            "warmup_enabled": self.cfg.warmup,
            "warmups_done": self.warmups.load(Ordering::Relaxed),
            "warmed_secs_ago": self.warmed_at.lock().unwrap().map(|t| (t.elapsed().as_secs_f64()*10.0).round()/10.0),
            "proxy": self.cfg.proxy.as_deref().map(redact_proxy),
            "bootstrap_cookies_imported": self.cfg.cookie_header.is_some(),
            "rotate_after": self.cfg.rotate_after,
        })
    }
    /// Homepage warm-up (RESEARCH.md 3b): satu GET google.com agar jar
    /// menerima cookie sesi asli (NID/AEC/...) sebelum SERP pertama,
    /// dengan Referer same-origin sesudahnya. Sekali per warm_ttl.
    async fn maybe_warmup(&self, family: &str) {
        if !self.cfg.warmup || !matches!(family, "search" | "scholar" | "finance") { return; }
        {
            let w = self.warmed_at.lock().unwrap();
            if let Some(t) = *w { if t.elapsed() < self.cfg.warm_ttl { return; } }
        }
        self.throttle().await;
        let (http, _) = self.clients();
        let opts = FetchOpts { bypass_cache: true, bypass_cooldown: true, ..Default::default() };
        if self.fetch_once(&http, "https://www.google.com/", &opts).await.is_ok() {
            *self.warmed_at.lock().unwrap() = Some(Instant::now());
            self.warmups.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Tunggu giliran throttle global: min interval + jitter s.d. 35%.
    async fn throttle(&self) {
        let mut gate = self.gate.lock().await;
        if let Some(last) = *gate {
            let n = self.requests.load(Ordering::Relaxed);
            let wait_until = last + self.cfg.min_interval + jitter(self.cfg.min_interval.mul_f64(0.35), n);
            let now = Instant::now();
            if wait_until > now {
                tokio::time::sleep(wait_until - now).await;
            }
        }
        *gate = Some(Instant::now());
    }

    pub async fn fetch(&self, url: &str, opts: &FetchOpts) -> Result<Resp, String> {
        let family = endpoint_family(url);

        if !opts.bypass_cache && !self.cfg.cache_ttl.is_zero() {
            let hit = {
                let mut cache = self.cache.lock().unwrap();
                match cache.get(url) {
                    Some(c) if c.at.elapsed() < self.cfg.cache_ttl => Some(c.resp.clone()),
                    Some(_) => {
                        cache.remove(url);
                        None
                    }
                    None => None,
                }
            };
            if let Some(mut resp) = hit {
                self.cache_hits.fetch_add(1, Ordering::Relaxed);
                resp.cached = true;
                return Ok(resp);
            }
            self.cache_misses.fetch_add(1, Ordering::Relaxed);
        }

        if !opts.bypass_cooldown {
            if let Some((left, reason)) = self.cooldown_left(family) {
                return Ok(Resp {
                    status: 429,
                    url: url.to_string(),
                    text: String::new(),
                    content_type: String::new(),
                    cached: false,
                    block: Some(BlockKind::Http429),
                    cooldown_left_secs: Some(left),
                    retry_after_secs: None,
                })
                .map(|mut r| {
                    r.text = format!("cooldown: {reason}");
                    r
                });
            }
        }

        self.maybe_warmup(family).await;
        // Navigasi SERP tanpa referer terlihat seperti ketik-URL dingin;
        // sesudah warmup, referer homepage adalah konteks browser nyata.
        let owned_opts;
        let opts = if opts.referer.is_none() && !opts.ajax && matches!(family, "search" | "scholar" | "finance") {
            owned_opts = FetchOpts { referer: Some("https://www.google.com/".into()), ..opts.clone() };
            &owned_opts
        } else { opts };
        let mut attempt = 0usize;
        loop {
            attempt += 1;
            self.throttle().await;
            let (http, http1) = self.clients();
            let resp = match self.fetch_once(&http, url, opts).await {
                Ok(r) => r,
                Err(e) if is_refused_stream(&e) => {
                    // REFUSED_STREAM: server/proxy menolak stream h2
                    // sebelum logika aplikasi jalan, jadi request belum
                    // diproses — aman diulang sekali lewat HTTP/1.1
                    // dengan identitas header/TLS yang sama. Bukan
                    // bypass captcha: respons captcha tetap dilaporkan.
                    eprintln!("[google-scrape] h2 REFUSED_STREAM untuk {url}, retry HTTP/1.1 sekali");
                    self.throttle().await;
                    self.fetch_once(&http1, url, opts).await?
                }
                Err(e) => return Err(e),
            };
            let kind = classify(&resp.text, Some(resp.status), &resp.url);
            let mut resp = resp;
            resp.block = kind;

            // Retry hanya untuk rate-limit/server sibuk, dengan backoff
            // eksponensial + hormati Retry-After (dibatasi). Captcha/consent/
            // sorry TIDAK pernah di-retry — itu bukan untuk dibypass.
            let retryable = matches!(resp.status, 429 | 503);
            if retryable && attempt < self.cfg.retries {
                let mut wait = self
                    .cfg
                    .backoff_base
                    .mul_f64(2f64.powi((attempt - 1) as i32))
                    .min(Duration::from_secs(30));
                if let Some(ra) = resp.retry_after_secs {
                    wait = wait.max(Duration::from_secs_f64(ra.min(120.0)));
                }
                tokio::time::sleep(wait + jitter(Duration::from_millis(500), attempt as u64)).await;
                continue;
            }

            if let Some(k) = kind {
                self.note_blocked(family, k);
                *self.block_counts.lock().unwrap().entry(k.as_str()).or_insert(0) += 1;
                *self.last_block.lock().unwrap() = Some(format!("{} family={family}", k.as_str()));
                let consec = self.consecutive_blocks.fetch_add(1, Ordering::Relaxed) + 1;
                if self.cfg.rotate_after > 0 && consec >= self.cfg.rotate_after as u64
                    && matches!(k, BlockKind::Captcha | BlockKind::Sorry | BlockKind::JsChallenge) {
                    self.rotate_session();
                }
            } else if resp.status == 200 {
                self.consecutive_blocks.store(0, Ordering::Relaxed);
                self.note_ok(family);
                if !self.cfg.cache_ttl.is_zero() {
                    let mut cache = self.cache.lock().unwrap();
                    if cache.len() >= self.cfg.cache_max {
                        if let Some(oldest) = cache.iter().min_by_key(|(_, c)| c.at).map(|(k, _)| k.clone()) {
                            cache.remove(&oldest);
                        }
                    }
                    cache.insert(url.to_string(), Cached { at: Instant::now(), resp: resp.clone() });
                }
            }
            return Ok(resp);
        }
    }

    async fn fetch_once(&self, http: &wreq::Client, url: &str, opts: &FetchOpts) -> Result<Resp, String> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut req = http.get(url);
        for (name, value) in chrome_headers(opts.ajax, opts.referer.as_deref()) {
            req = req.header(name, value);
        }
        if let Some(c) = &self.cfg.cookie_header {
            req = req.header("cookie", c.clone());
        }
        // Cookie consent TIDAK dipaksa: terbukti live 2026-12-16 nilai
        // CONSENT=YES+cb; SOCS=CAI membuat Google menggantung respons
        // SERP (timeout), sedangkan tanpa cookie respons datang (302
        // consent ditangani klasifikasi blocked/consent secara jujur,
        // cookie store menyimpan cookie asli dari respons).

        let resp = req.send().await.map_err(|e| {
            let mut detail = e.to_string();
            let mut source = std::error::Error::source(&e);
            while let Some(s) = source {
                detail.push_str(&format!(": {s}"));
                source = s.source();
            }
            if e.is_timeout() {
                format!("timeout setelah {:?} untuk {url} ({detail})", self.cfg.timeout)
            } else if e.is_connect() {
                format!("gagal koneksi ke {url}: {detail}")
            } else {
                format!("request gagal untuk {url}: {detail}")
            }
        })?;
        let status = resp.status().as_u16();
        let final_url = resp.uri().to_string();
        let content_type = resp
            .headers()
            .get(wreq::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let retry_after_secs = parse_retry_after(
            resp.headers().get(wreq::header::RETRY_AFTER).and_then(|v| v.to_str().ok()));
        let text = resp.text().await.map_err(|e| format!("gagal membaca body {url}: {e}"))?;
        Ok(Resp {
            status,
            url: final_url,
            text,
            content_type,
            cached: false,
            block: None,
            cooldown_left_secs: None,
            retry_after_secs,
        })
    }
}

/// Error transport h2 REFUSED_STREAM (stream ditolak sebelum
/// diproses), terdeteksi dari rantai pesan error wreq/hyper.
fn is_refused_stream(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("refused stream") || e.contains("refused_stream")
}

/// Pisahkan bundle PEM menjadi sertifikat individual untuk CertStore.
fn split_pem_certs(pem: &[u8]) -> Vec<&[u8]> {
    let text = String::from_utf8_lossy(pem);
    let mut out = Vec::new();
    let mut start = 0usize;
    while let Some(rel) = text[start..].find("-----BEGIN CERTIFICATE-----") {
        let begin = start + rel;
        if let Some(rel_end) = text[begin..].find("-----END CERTIFICATE-----") {
            let end = begin + rel_end + "-----END CERTIFICATE-----".len();
            // SAFETY of slicing: begin/end are ASCII marker boundaries.
            out.push(&pem[begin..end]);
            start = end;
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tls_tests {
    use super::{is_refused_stream, split_pem_certs};
    #[test]
    fn split_bundle() {
        let bundle = b"junk\n-----BEGIN CERTIFICATE-----\nAAA\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nBBB\n-----END CERTIFICATE-----\n";
        assert_eq!(split_pem_certs(bundle).len(), 2);
        assert_eq!(split_pem_certs(b"no certs").len(), 0);
    }
    #[test]
    fn cookie_and_proxy_helpers() {
        use super::{parse_cookie_header, parse_retry_after, redact_proxy};
        assert_eq!(parse_cookie_header("NID=abc; AEC=xyz").as_deref(), Some("NID=abc; AEC=xyz"));
        let j = parse_cookie_header(r#"{"NID":"abc","AEC":"xyz"}"#).unwrap();
        assert!(j.contains("NID=abc") && j.contains("AEC=xyz"));
        assert!(parse_cookie_header("").is_none());
        assert!(parse_cookie_header("tanpa-sama-dengan").is_none());
        assert_eq!(redact_proxy("http://user:secret@proxy.example:8080"), "http://proxy.example:8080");
        assert_eq!(parse_retry_after(Some("17")), Some(17.0));
        assert_eq!(parse_retry_after(Some("besok")), None);
    }
    #[test]
    fn refused_stream_detection() {
        assert!(is_refused_stream("request gagal: http2 error: stream error received: refused stream before processing any application logic"));
        assert!(is_refused_stream("REFUSED_STREAM"));
        assert!(!is_refused_stream("timeout setelah 30s"));
        assert!(!is_refused_stream("captcha sorry 429"));
    }
}

#[cfg(test)]
mod chrome_profile_tests {
    use super::*;

    fn get<'a>(h: &'a [(&'static str, String)], name: &str) -> Option<&'a str> {
        h.iter().find(|(n, _)| *n == name).map(|(_, v)| v.as_str())
    }

    #[test]
    fn ua_and_client_hints_consistent() {
        let major = CHROME.major.to_string();
        assert!(CHROME.user_agent.contains(&format!("Chrome/{major}.0.0.0")));
        assert!(CHROME.sec_ch_ua.contains(&format!("\"Google Chrome\";v=\"{major}\"")));
        assert!(CHROME.sec_ch_ua.contains(&format!("\"Chromium\";v=\"{major}\"")));
        // Platform hint cocok OS di UA; mobile cocok desktop.
        assert!(CHROME.user_agent.contains("Windows NT"));
        assert_eq!(CHROME.sec_ch_ua_platform, "\"Windows\"");
        assert_eq!(CHROME.sec_ch_ua_mobile, "?0");
        assert!(!CHROME.user_agent.contains("Mobile"));
    }

    #[test]
    fn navigation_headers_chrome_order_and_values() {
        let h = chrome_headers(false, None);
        let names: Vec<&str> = h.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            [
                "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform",
                "upgrade-insecure-requests", "user-agent", "accept",
                "sec-fetch-site", "sec-fetch-mode", "sec-fetch-user",
                "sec-fetch-dest", "accept-encoding", "accept-language",
                "priority",
            ]
        );
        assert_eq!(get(&h, "accept"), Some(ACCEPT_DOCUMENT));
        assert!(ACCEPT_DOCUMENT.contains("image/jxl"));
        assert!(ACCEPT_DOCUMENT.contains("application/signed-exchange;v=b3;q=0.7"));
        assert_eq!(get(&h, "accept-encoding"), Some("gzip, deflate, br, zstd"));
        assert_eq!(get(&h, "sec-fetch-site"), Some("none"));
        assert_eq!(get(&h, "sec-fetch-mode"), Some("navigate"));
        assert_eq!(get(&h, "sec-fetch-user"), Some("?1"));
        assert_eq!(get(&h, "sec-fetch-dest"), Some("document"));
        assert_eq!(get(&h, "priority"), Some("u=0, i"));
    }

    #[test]
    fn xhr_headers_no_navigation_markers() {
        let h = chrome_headers(true, Some("https://www.google.com/"));
        assert_eq!(get(&h, "accept"), Some("*/*"));
        assert_eq!(get(&h, "sec-fetch-mode"), Some("cors"));
        assert_eq!(get(&h, "sec-fetch-dest"), Some("empty"));
        assert_eq!(get(&h, "sec-fetch-site"), Some("same-origin"));
        assert_eq!(get(&h, "priority"), Some("u=1, i"));
        assert!(get(&h, "upgrade-insecure-requests").is_none());
        assert!(get(&h, "sec-fetch-user").is_none());
        assert!(get(&h, "x-requested-with").is_none());
        // Identitas sama persis dengan navigasi: satu sesi, satu Chrome.
        let nav = chrome_headers(false, None);
        for name in ["user-agent", "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform", "accept-language", "accept-encoding"] {
            assert_eq!(get(&h, name), get(&nav, name), "{name} mismatch antar konteks");
        }
    }
}
