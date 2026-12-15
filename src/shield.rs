use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    AdOrTracker(String),
    MalwareOrPhishing(String),
    InsecureHttp,
    UnsupportedScheme(String),
    UnsafeOriginTransition(String),
}

impl std::fmt::Display for BlockReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlockReason::AdOrTracker(host) => write!(f, "Blocked ad/tracker domain: {host}"),
            BlockReason::MalwareOrPhishing(host) => {
                write!(f, "Blocked malware/phishing domain: {host}")
            }
            BlockReason::InsecureHttp => {
                write!(f, "Blocked insecure HTTP connection (HTTPS-only shield active)")
            }
            BlockReason::UnsupportedScheme(scheme) => {
                write!(f, "Blocked unsupported URL scheme: {scheme}:")
            }
            BlockReason::UnsafeOriginTransition(msg) => {
                write!(f, "Blocked unsafe cross-origin navigation: {msg}")
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShieldPolicy {
    pub https_only: bool,
    pub block_ads_and_trackers: bool,
    pub block_malware: bool,
}

impl Default for ShieldPolicy {
    fn default() -> Self {
        Self {
            https_only: true,
            block_ads_and_trackers: true,
            block_malware: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ShieldState {
    pub policy: ShieldPolicy,
    pub blocked_ads: usize,
    pub blocked_malware: usize,
    pub blocked_http: usize,
    pub recent_blocked: Vec<(String, String)>,
}

impl Default for ShieldState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShieldState {
    pub fn new() -> Self {
        Self {
            policy: ShieldPolicy::default(),
            blocked_ads: 0,
            blocked_malware: 0,
            blocked_http: 0,
            recent_blocked: Vec::new(),
        }
    }

    pub fn total_blocked(&self) -> usize {
        self.blocked_ads + self.blocked_malware + self.blocked_http
    }

    pub fn check_url(&self, url: &Url) -> Result<(), BlockReason> {
        self.check_url_with_loopback(url, true)
    }

    pub fn check_url_with_loopback(
        &self,
        url: &Url,
        allow_loopback_http: bool,
    ) -> Result<(), BlockReason> {
        match url.scheme() {
            "about" | "file" => return Ok(()),
            "http" => {
                if self.policy.https_only
                    && !(allow_loopback_http && is_loopback_host(url.host_str()))
                {
                    return Err(BlockReason::InsecureHttp);
                }
            }
            "https" => {}
            other => return Err(BlockReason::UnsupportedScheme(other.to_string())),
        }

        if let Some(host) = url.host_str() {
            let lower = host.trim_end_matches('.').to_ascii_lowercase();
            if self.policy.block_malware && matches_domain_list(&lower, MALWARE_DOMAINS) {
                return Err(BlockReason::MalwareOrPhishing(lower));
            }
            if self.policy.block_ads_and_trackers && matches_domain_list(&lower, AD_TRACKER_DOMAINS)
            {
                return Err(BlockReason::AdOrTracker(lower));
            }
        }

        Ok(())
    }

    /// Enforce origin isolation for viewport link clicks (blocks remote pages from calling internal or local schemes).
    pub fn check_viewport_navigation(&self, origin: &Url, target: &Url) -> Result<(), BlockReason> {
        let origin_is_internal = origin.scheme() == "about";
        let origin_is_web = matches!(origin.scheme(), "http" | "https");

        match target.scheme() {
            "nihility" | "import-logins" | "import-bookmarks" | "about" => {
                if !origin_is_internal {
                    return Err(BlockReason::UnsafeOriginTransition(format!(
                        "{} cannot navigate to {}:",
                        origin.scheme(),
                        target.scheme()
                    )));
                }
                Ok(())
            }
            "file" => {
                if origin_is_web {
                    return Err(BlockReason::UnsafeOriginTransition(format!(
                        "{} cannot open local file:// URL",
                        origin.scheme()
                    )));
                }
                Ok(())
            }
            _ => self.check_url(target),
        }
    }

    pub fn record_block(&mut self, url: &Url, reason: &BlockReason) {
        match reason {
            BlockReason::AdOrTracker(_) => self.blocked_ads += 1,
            BlockReason::MalwareOrPhishing(_) => self.blocked_malware += 1,
            BlockReason::InsecureHttp
            | BlockReason::UnsupportedScheme(_)
            | BlockReason::UnsafeOriginTransition(_) => self.blocked_http += 1,
        }
        if self.recent_blocked.len() >= 32 {
            self.recent_blocked.remove(0);
        }
        self.recent_blocked
            .push((url.as_str().to_string(), reason.to_string()));
    }
}

pub fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(h) = host else {
        return false;
    };
    let clean = h.trim_end_matches('.').trim_matches(['[', ']']).to_ascii_lowercase();
    if matches!(clean.as_str(), "localhost" | "127.0.0.1" | "::1") || clean.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = clean.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Detect loopback, link-local (metadata), private RFC1918/ULA, or unspecified IP/host targets.
pub fn is_private_or_loopback_host(host: Option<&str>) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    let Some(h) = host else {
        return false;
    };
    let clean = h.trim_end_matches('.').trim_matches(['[', ']']).to_ascii_lowercase();
    if matches!(clean.as_str(), "local" | "internal" | "home.arpa")
        || clean.ends_with(".local")
        || clean.ends_with(".internal")
        || clean.ends_with(".home.arpa")
    {
        return true;
    }
    let Ok(ip) = clean.parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => is_private_v4(v4),
        std::net::IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_v4(mapped);
            }
            let segs = v6.segments();
            // Block NAT64 well-known prefix 64:ff9b::/96 (often embeds RFC1918 IPv4 in low 32 bits)
            if segs[0] == 0x0064 && segs[1] == 0xff9b {
                return true;
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
        }
    }
}

fn is_private_v4(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xC0) == 64)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 224
}

fn matches_domain_list(host: &str, list: &[&str]) -> bool {
    let clean = host.trim_end_matches('.');
    if clean.is_empty() {
        return false;
    }
    list.iter().any(|&domain| {
        clean == domain
            || (clean.len() > domain.len()
                && clean.ends_with(domain)
                && clean.as_bytes()[clean.len() - domain.len() - 1] == b'.')
    })
}

pub fn render_blocked_html(url: &Url, reason: &BlockReason) -> String {
    let escaped_url = escape_html(url.as_str());
    let escaped_reason = escape_html(&reason.to_string());
    let https_upgrade = if matches!(reason, BlockReason::InsecureHttp) && url.scheme() == "http" {
        let mut upgraded = url.clone();
        let _ = upgraded.set_scheme("https");
        format!(
            r#"<p><a href="{}">Try HTTPS version instead</a></p>"#,
            escape_html(upgraded.as_str())
        )
    } else {
        String::new()
    };

    format!(
        r#"<!doctype html><html><head><title>Blocked by Nihility Shield</title><style>
        body {{ background-color: #0e1017; color: #e4e7f0; padding: 48px 24px; }}
        .box {{ max-width: 680px; margin: 0 auto; background-color: #171b26; border: 1px solid #59337d; padding: 24px; }}
        .tag {{ color: #a78bfa; font-size: 13px; font-weight: bold; margin: 0 0 8px 0; }}
        h1 {{ color: #ffffff; font-size: 24px; margin: 0 0 12px 0; }}
        code {{ background-color: #202636; padding: 2px 6px; }}
        a {{ color: #8b7aff; }}
        </style></head><body><div class="box">
        <p class="tag">NIHILITY SHIELD • ZERO-LOG PROTECTION</p>
        <h1>Connection Blocked</h1>
        <p>{escaped_reason}</p>
        <p>Target: <code>{escaped_url}</code></p>
        {https_upgrade}
        <p><a href="about:nihility">Return to Nihility Home</a></p>
        </div></body></html>"#
    )
}

pub fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

const AD_TRACKER_DOMAINS: &[&str] = &[
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
    "adservice.google.com",
    "google-analytics.com",
    "googletagmanager.com",
    "googletagservices.com",
    "pagead2.googlesyndication.com",
    "connect.facebook.net",
    "pixel.facebook.com",
    "ads.twitter.com",
    "analytics.twitter.com",
    "analytics.tiktok.com",
    "bat.bing.com",
    "amazon-adsystem.com",
    "ads.yahoo.com",
    "adnxs.com",
    "taboola.com",
    "outbrain.com",
    "criteo.com",
    "pubmatic.com",
    "rubiconproject.com",
    "openx.net",
    "scorecardresearch.com",
    "quantserve.com",
    "hotjar.com",
    "mixpanel.com",
    "segment.io",
    "api.segment.io",
    "amplitude.com",
    "sentry.io",
    "newrelic.com",
    "nr-data.net",
    "omtrdc.net",
    "demdex.net",
    "moatads.com",
    "serving-sys.com",
    "zedo.com",
];

const MALWARE_DOMAINS: &[&str] = &[
    "malware.testing.google.test",
    "testsafebrowsing.appspot.com",
    "malware.wicar.org",
    "coinhive.com",
    "coin-hive.com",
    "authedmine.com",
    "jsecoin.com",
    "cryptoloot.pro",
    "minero.cc",
    "webminepool.com",
    "phishing.example",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_ads_malware_trailing_dots_and_plaintext_http() {
        let shield = ShieldState::new();

        assert!(matches!(
            shield.check_url(&Url::parse("https://ads.doubleclick.net/pixel").unwrap()),
            Err(BlockReason::AdOrTracker(_))
        ));
        assert!(matches!(
            shield.check_url(&Url::parse("https://doubleclick.net./pixel").unwrap()),
            Err(BlockReason::AdOrTracker(_))
        ));
        assert!(is_private_or_loopback_host(Some("printer.local")));
        assert!(is_private_or_loopback_host(Some("metadata.internal")));
        assert!(is_private_or_loopback_host(Some("router.home.arpa")));
        assert!(is_private_or_loopback_host(Some("64:ff9b::10.0.0.1")));
        assert!(is_private_or_loopback_host(Some("ff02::1")));
        assert!(matches!(
            shield.check_url(&Url::parse("https://coinhive.com./lib/coinhive.min.js").unwrap()),
            Err(BlockReason::MalwareOrPhishing(_))
        ));
        assert!(matches!(
            shield.check_url(&Url::parse("http://example.com").unwrap()),
            Err(BlockReason::InsecureHttp)
        ));
        assert!(matches!(
            shield.check_url(&Url::parse("javascript:alert(1)").unwrap()),
            Err(BlockReason::UnsupportedScheme(_))
        ));

        assert!(shield.check_url(&Url::parse("http://localhost:8080/").unwrap()).is_ok());
        assert!(shield.check_url(&Url::parse("https://example.com/").unwrap()).is_ok());
        assert!(shield.check_url(&Url::parse("about:nihility").unwrap()).is_ok());
    }

    #[test]
    fn blocks_cross_origin_escalation_from_web_pages() {
        let shield = ShieldState::new();
        let web_origin = Url::parse("https://untrusted.example/page").unwrap();
        let internal_origin = Url::parse("about:nihility").unwrap();

        assert!(matches!(
            shield.check_viewport_navigation(
                &web_origin,
                &Url::parse("nihility://toggle-https-only").unwrap()
            ),
            Err(BlockReason::UnsafeOriginTransition(_))
        ));
        assert!(matches!(
            shield.check_viewport_navigation(
                &web_origin,
                &Url::parse("import-logins:C:/Passwords.csv").unwrap()
            ),
            Err(BlockReason::UnsafeOriginTransition(_))
        ));
        assert!(matches!(
            shield.check_viewport_navigation(
                &web_origin,
                &Url::parse("file:///etc/passwd").unwrap()
            ),
            Err(BlockReason::UnsafeOriginTransition(_))
        ));
        assert!(shield
            .check_viewport_navigation(
                &internal_origin,
                &Url::parse("nihility://import-bookmarks").unwrap()
            )
            .is_ok());
        assert!(is_private_or_loopback_host(Some("::ffff:127.0.0.1")));
        assert!(is_private_or_loopback_host(Some("::ffff:169.254.169.254")));
        assert!(!is_private_or_loopback_host(Some("93.184.216.34")));
    }
}
