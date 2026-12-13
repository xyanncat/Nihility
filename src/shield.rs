use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockReason {
    AdOrTracker(String),
    MalwareOrPhishing(String),
    InsecureHttp,
}

impl std::fmt::Display for BlockReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BlockReason::AdOrTracker(host) => write!(f, "Blocked ad/tracker domain: {host}"),
            BlockReason::MalwareOrPhishing(host) => write!(f, "Blocked malware/phishing domain: {host}"),
            BlockReason::InsecureHttp => {
                write!(f, "Blocked insecure HTTP connection (HTTPS-only shield active)")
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
        match url.scheme() {
            "about" | "file" => return Ok(()),
            "http" => {
                if self.policy.https_only && !is_loopback_host(url.host_str()) {
                    return Err(BlockReason::InsecureHttp);
                }
            }
            "https" => {}
            _ => return Err(BlockReason::InsecureHttp),
        }

        if let Some(host) = url.host_str() {
            let lower = host.to_ascii_lowercase();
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

    pub fn record_block(&mut self, url: &Url, reason: &BlockReason) {
        match reason {
            BlockReason::AdOrTracker(_) => self.blocked_ads += 1,
            BlockReason::MalwareOrPhishing(_) => self.blocked_malware += 1,
            BlockReason::InsecureHttp => self.blocked_http += 1,
        }
        if self.recent_blocked.len() >= 32 {
            self.recent_blocked.remove(0);
        }
        self.recent_blocked
            .push((url.as_str().to_string(), reason.to_string()));
    }
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "::1" | "[::1]"))
}

fn matches_domain_list(host: &str, list: &[&str]) -> bool {
    list.iter().any(|&domain| {
        host == domain
            || (host.len() > domain.len()
                && host.ends_with(domain)
                && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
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
    fn blocks_ads_malware_and_plaintext_http_but_allows_https_and_localhost() {
        let shield = ShieldState::new();

        assert!(matches!(
            shield.check_url(&Url::parse("https://ads.doubleclick.net/pixel").unwrap()),
            Err(BlockReason::AdOrTracker(_))
        ));
        assert!(matches!(
            shield.check_url(&Url::parse("https://coinhive.com/lib/coinhive.min.js").unwrap()),
            Err(BlockReason::MalwareOrPhishing(_))
        ));
        assert!(matches!(
            shield.check_url(&Url::parse("http://example.com").unwrap()),
            Err(BlockReason::InsecureHttp)
        ));

        assert!(shield.check_url(&Url::parse("http://localhost:8080/").unwrap()).is_ok());
        assert!(shield.check_url(&Url::parse("https://example.com/").unwrap()).is_ok());
        assert!(shield.check_url(&Url::parse("about:nihility").unwrap()).is_ok());
    }
}
