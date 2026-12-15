use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, RwLock};
use url::Url;

pub const MAX_FILTER_RULES: usize = 250_000;
pub const MAX_COSMETIC_SELECTORS: usize = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Document,
    Script,
    Image,
    Stylesheet,
    Xhr,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkFilterRule {
    pub domain: String,
    pub path_prefix: Option<String>,
    pub is_exception: bool,
    pub third_party_only: bool,
    pub resource_mask: u8,
}

#[derive(Debug, Clone, Default)]
pub struct FilterEngine {
    by_domain: HashMap<String, Vec<NetworkFilterRule>>,
    global_cosmetic: Vec<String>,
    domain_cosmetic: HashMap<String, Vec<String>>,
    pub network_rule_count: usize,
    pub cosmetic_rule_count: usize,
}

const RES_MASK_ALL: u8 = 0x1F;
const RES_SCRIPT: u8 = 1 << 0;
const RES_IMAGE: u8 = 1 << 1;
const RES_STYLESHEET: u8 = 1 << 2;
const RES_XHR: u8 = 1 << 3;
const RES_DOCUMENT: u8 = 1 << 4;

fn resource_bit(kind: ResourceKind) -> u8 {
    match kind {
        ResourceKind::Script => RES_SCRIPT,
        ResourceKind::Image => RES_IMAGE,
        ResourceKind::Stylesheet => RES_STYLESHEET,
        ResourceKind::Xhr => RES_XHR,
        ResourceKind::Document | ResourceKind::Other => RES_DOCUMENT,
    }
}

pub fn registrable_suffix(host: &str) -> &str {
    let clean = host.trim_end_matches('.');
    let mut dots = clean.rmatch_indices('.');
    let _ = dots.next();
    if let Some((idx, _)) = dots.next() {
        &clean[idx + 1..]
    } else {
        clean
    }
}

impl FilterEngine {
    pub fn with_defaults() -> Self {
        let mut engine = Self::default();
        engine.ingest_list(DEFAULT_FILTERLIST_TEXT);
        engine
    }

    pub fn ingest_list(&mut self, text: &str) -> usize {
        let mut added = 0usize;
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty()
                || line.starts_with('!')
                || line.starts_with('[')
                || line.contains("#@#")
            {
                continue;
            }
            if let Some((domains_part, selector)) = line.split_once("##") {
                if self.cosmetic_rule_count >= MAX_COSMETIC_SELECTORS {
                    continue;
                }
                let sel = selector.trim();
                if sel.is_empty()
                    || sel.len() > 160
                    || sel.contains('{')
                    || sel.contains('}')
                    || sel.contains("/*")
                    || sel.contains("*/")
                    || sel.contains(';')
                    || sel.contains('@')
                    || sel.contains('<')
                    || sel.contains('>')
                    || sel.contains('\\')
                    || sel.contains('\r')
                    || sel.contains('\n')
                {
                    continue;
                }
                if domains_part.trim().is_empty() {
                    self.global_cosmetic.push(sel.to_string());
                    self.cosmetic_rule_count += 1;
                    added += 1;
                } else {
                    for d in domains_part.split(',').take(64) {
                        if self.cosmetic_rule_count >= MAX_COSMETIC_SELECTORS {
                            break;
                        }
                        let clean_d = d.trim().trim_start_matches('~').to_ascii_lowercase();
                        if !clean_d.is_empty() && !d.trim().starts_with('~') {
                            self.domain_cosmetic
                                .entry(clean_d)
                                .or_default()
                                .push(sel.to_string());
                            self.cosmetic_rule_count += 1;
                            added += 1;
                        }
                    }
                }
                continue;
            }
            if self.network_rule_count >= MAX_FILTER_RULES {
                continue;
            }
            if let Some(rule) = parse_network_filter_line(line) {
                self.by_domain
                    .entry(rule.domain.clone())
                    .or_default()
                    .push(rule);
                self.network_rule_count += 1;
                added += 1;
            }
        }
        added
    }

    pub fn should_block(
        &self,
        origin: Option<&Url>,
        target: &Url,
        kind: ResourceKind,
    ) -> Option<String> {
        let host = target
            .host_str()?
            .trim_end_matches('.')
            .trim_matches(['[', ']'])
            .to_ascii_lowercase();
        if host.is_empty() {
            return None;
        }
        let is_third_party = origin
            .and_then(|o| o.host_str())
            .map(|oh| {
                let o_clean = oh.trim_end_matches('.').to_ascii_lowercase();
                registrable_suffix(&o_clean) != registrable_suffix(&host)
            })
            .unwrap_or(false);
        let bit = resource_bit(kind);
        let url_path = match target.query() {
            Some(q) => format!("{}?{}", target.path(), q),
            None => target.path().to_string(),
        };
        let mut matched_block: Option<String> = None;
        let mut cur = host.as_str();
        loop {
            if let Some(rules) = self.by_domain.get(cur) {
                for r in rules {
                    if (r.resource_mask & bit) == 0 {
                        continue;
                    }
                    if r.third_party_only && !is_third_party {
                        continue;
                    }
                    if let Some(pfx) = &r.path_prefix {
                        if !url_path.starts_with(pfx.as_str()) {
                            continue;
                        }
                    }
                    if r.is_exception {
                        return None;
                    }
                    if matched_block.is_none() {
                        matched_block = Some(r.domain.clone());
                    }
                }
            }
            if let Some((_, rest)) = cur.split_once('.') {
                cur = rest;
            } else {
                break;
            }
        }
        matched_block
    }

    pub fn cosmetic_css_for_host(&self, host: Option<&str>) -> String {
        let mut selectors: Vec<&str> = Vec::new();
        for s in self.global_cosmetic.iter().take(128) {
            selectors.push(s.as_str());
        }
        if let Some(raw) = host {
            let lower = raw.trim_end_matches('.').to_ascii_lowercase();
            let mut cur = lower.as_str();
            while !cur.is_empty() {
                if let Some(list) = self.domain_cosmetic.get(cur) {
                    for s in list {
                        selectors.push(s.as_str());
                    }
                }
                if let Some((_, rest)) = cur.split_once('.') {
                    cur = rest;
                } else {
                    break;
                }
            }
        }
        if selectors.is_empty() {
            return String::new();
        }
        let mut unique = HashSet::new();
        let mut css = String::new();
        for sel in selectors.into_iter().take(512) {
            if unique.insert(sel) {
                css.push_str(sel);
                css.push_str(" { display: none !important; }\n");
            }
        }
        css
    }
}

fn parse_network_filter_line(line: &str) -> Option<NetworkFilterRule> {
    let (is_exception, body) = if let Some(rest) = line.strip_prefix("@@") {
        (true, rest)
    } else {
        (false, line)
    };
    let body = body.strip_prefix("||")?;
    let (pattern, opts_str) = match body.split_once('$') {
        Some((p, o)) => (p, Some(o)),
        None => (body, None),
    };
    let domain = pattern
        .split(['^', '/', '*', ':'])
        .next()?
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() || domain.len() > 253 || !domain.contains('.') {
        return None;
    }
    let path_prefix = pattern
        .find('/')
        .map(|idx| pattern[idx..].trim_end_matches(['^', '*']).to_string())
        .filter(|p| p.len() > 1);
    let mut third_party_only = false;
    let mut explicit_mask = 0u8;
    if let Some(opts) = opts_str {
        for opt in opts.split(',').map(|s| s.trim().to_ascii_lowercase()) {
            match opt.as_str() {
                "third-party" | "3p" => third_party_only = true,
                "script" => explicit_mask |= RES_SCRIPT,
                "image" => explicit_mask |= RES_IMAGE,
                "stylesheet" | "css" => explicit_mask |= RES_STYLESHEET,
                "xmlhttprequest" | "xhr" | "fetch" => explicit_mask |= RES_XHR,
                "document" | "doc" => explicit_mask |= RES_DOCUMENT,
                _ => {}
            }
        }
    }
    Some(NetworkFilterRule {
        domain,
        path_prefix,
        is_exception,
        third_party_only,
        resource_mask: if explicit_mask == 0 {
            RES_MASK_ALL
        } else {
            explicit_mask
        },
    })
}

static FILTER_ENGINE: OnceLock<RwLock<FilterEngine>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct ExtensionDnrScope {
    pub host_scoped_only: bool,
    pub host_patterns: Vec<String>,
    pub engine: FilterEngine,
}

static EXT_DNR_ENGINES: OnceLock<RwLock<Vec<ExtensionDnrScope>>> = OnceLock::new();

pub fn global_filter_engine() -> &'static RwLock<FilterEngine> {
    FILTER_ENGINE.get_or_init(|| RwLock::new(FilterEngine::with_defaults()))
}

pub fn set_extension_dnr_engines(list: Vec<ExtensionDnrScope>) {
    let lock = EXT_DNR_ENGINES.get_or_init(|| RwLock::new(Vec::new()));
    if let Ok(mut guard) = lock.write() {
        *guard = list;
    }
}

pub fn load_custom_filterlist_text(text: &str) -> usize {
    if let Ok(mut guard) = global_filter_engine().write() {
        guard.ingest_list(text)
    } else {
        0
    }
}

pub fn reset_filterlist_defaults() {
    if let Ok(mut guard) = global_filter_engine().write() {
        *guard = FilterEngine::with_defaults();
    }
}

pub fn filterlist_rule_counts() -> (usize, usize) {
    global_filter_engine()
        .read()
        .map(|g| (g.network_rule_count, g.cosmetic_rule_count))
        .unwrap_or((0, 0))
}

pub fn cosmetic_css_for_url(url: &Url) -> String {
    global_filter_engine()
        .read()
        .map(|g| g.cosmetic_css_for_host(url.host_str()))
        .unwrap_or_default()
}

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
        self.check_request_with_origin(None, url, ResourceKind::Document, allow_loopback_http)
    }

    pub fn check_request_with_origin(
        &self,
        origin: Option<&Url>,
        url: &Url,
        kind: ResourceKind,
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
            if self.policy.block_ads_and_trackers {
                if matches_domain_list(&lower, AD_TRACKER_DOMAINS) {
                    return Err(BlockReason::AdOrTracker(lower));
                }
                if let Ok(engine) = global_filter_engine().read() {
                    if let Some(rule_dom) = engine.should_block(origin, url, kind) {
                        return Err(BlockReason::AdOrTracker(rule_dom));
                    }
                }
                if let Some(ext_lock) = EXT_DNR_ENGINES.get() {
                    if let Ok(ext_list) = ext_lock.read() {
                        for scope in ext_list.iter() {
                            if scope.host_scoped_only {
                                let url_str = url.as_str();
                                let orig_ok = origin.is_some_and(|o| {
                                    let os = o.as_str();
                                    scope
                                        .host_patterns
                                        .iter()
                                        .any(|p| crate::userscripts::match_pattern(p, o, os))
                                });
                                let tgt_ok = scope
                                    .host_patterns
                                    .iter()
                                    .any(|p| crate::userscripts::match_pattern(p, url, url_str));
                                if !orig_ok && !tgt_ok {
                                    continue;
                                }
                            }
                            if let Some(rule_dom) = scope.engine.should_block(origin, url, kind) {
                                return Err(BlockReason::AdOrTracker(rule_dom));
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    /// Enforce origin isolation for viewport link clicks (blocks remote pages and extension popups from calling internal or local schemes).
    pub fn check_viewport_navigation(&self, origin: &Url, target: &Url) -> Result<(), BlockReason> {
        let is_ext_popup = origin.scheme() == "about" && origin.path() == "ext-popup";
        if is_ext_popup && target.as_str() == "about:extensions" {
            return Ok(());
        }
        let origin_is_internal =
            origin.scheme() == "about" && !matches!(origin.path(), "ext-popup" | "blank");
        let origin_is_web = matches!(origin.scheme(), "http" | "https") || is_ext_popup;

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

const DEFAULT_FILTERLIST_TEXT: &str = r#"! Nihility Built-In EasyList / EasyPrivacy / uBlock Starter List
||doubleclick.net^
||googlesyndication.com^
||google-analytics.com^$script,xhr
||googletagmanager.com^$script
||connect.facebook.net^$third-party,script
||pixel.facebook.com^$third-party,image
||ads.twitter.com^$third-party
||analytics.tiktok.com^$third-party
||amazon-adsystem.com^$third-party
||taboola.com^$third-party
||outbrain.com^$third-party
||criteo.com^$third-party
||hotjar.com^$third-party,script
||mixpanel.com^$third-party,xhr
||amplitude.com^$third-party,xhr
||clarity.ms^$third-party,script
||mc.yandex.ru^$third-party
||stats.wp.com^$third-party
||sb.scorecardresearch.com^$third-party
||adservice.google.com^
##.ad-banner
##.sponsored-post
##.adsbygoogle
"#;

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

    #[test]
    fn easylist_filter_engine_supports_third_party_exceptions_and_cosmetic_rules() {
        let mut eng = FilterEngine::with_defaults();
        eng.ingest_list(
            "||tracker.example^$script,third-party\n@@||safe.tracker.example^$script\nnews.example##.promo-box\n",
        );
        let origin = Url::parse("https://news.example/article").unwrap();
        assert!(eng
            .should_block(
                Some(&origin),
                &Url::parse("https://cdn.tracker.example/a.js").unwrap(),
                ResourceKind::Script
            )
            .is_some());
        assert!(eng
            .should_block(
                Some(&origin),
                &Url::parse("https://safe.tracker.example/a.js").unwrap(),
                ResourceKind::Script
            )
            .is_none());
        let first_party = Url::parse("https://tracker.example/app").unwrap();
        assert!(eng
            .should_block(
                Some(&first_party),
                &Url::parse("https://cdn.tracker.example/app.js").unwrap(),
                ResourceKind::Script
            )
            .is_none());
        let css = eng.cosmetic_css_for_host(Some("sub.news.example"));
        assert!(css.contains(".promo-box { display: none !important; }"));

        // Ensure path-scoped rules don't block the entire domain & bad comments are rejected.
        eng.ingest_list("||site.example/ads.js\nbad.example##/*broken*/\n");
        assert!(eng
            .should_block(
                None,
                &Url::parse("https://site.example/ads.js").unwrap(),
                ResourceKind::Script
            )
            .is_some());
        assert!(eng
            .should_block(
                None,
                &Url::parse("https://site.example/index.html").unwrap(),
                ResourceKind::Document
            )
            .is_none());
        assert!(!eng
            .cosmetic_css_for_host(Some("bad.example"))
            .contains("/*broken*/"));
    }
}
