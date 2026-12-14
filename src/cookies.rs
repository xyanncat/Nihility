use crate::shield::is_loopback_host;
use url::Url;

pub const MAX_COOKIE_BYTES: usize = 4096;
pub const MAX_COOKIES_PER_HOST: usize = 50;
pub const MAX_TOTAL_COOKIES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

#[derive(Debug, Clone)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub host_only: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
}

/// Strict RAM-only origin-scoped CookieJar (wiped on session clear or exit).
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.cookies.clear();
    }

    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    /// Parse and store a `Set-Cookie` header scoped to `request_url`.
    pub fn store_set_cookie(&mut self, request_url: &Url, header_val: &str) {
        self.store_cookie_inner(request_url, header_val, true);
    }

    /// Store a cookie from JS `document.cookie` (ignoring `HttpOnly` attribute for security).
    pub fn set_document_cookie(&mut self, page_url: &Url, header_val: &str) {
        self.store_cookie_inner(page_url, header_val, false);
    }

    fn store_cookie_inner(&mut self, request_url: &Url, header_val: &str, allow_http_only: bool) {
        let is_https = request_url.scheme() == "https";
        let is_loopback = is_loopback_host(request_url.host_str());
        if !is_https && !is_loopback {
            return;
        }
        let Some(req_host) = request_url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase()) else {
            return;
        };

        let mut parts = header_val.split(';');
        let Some(nv_pair) = parts.next() else {
            return;
        };
        let Some((raw_name, raw_value)) = nv_pair.split_once('=') else {
            return;
        };
        let name = raw_name.trim();
        let value = raw_value.trim();
        if name.is_empty()
            || has_control_chars(name)
            || has_control_chars(value)
            || (name.len() + value.len()) > MAX_COOKIE_BYTES
        {
            return;
        }

        let mut domain = req_host.clone();
        let mut host_only = true;
        let mut path = default_cookie_path(request_url.path());
        let mut secure = is_https;
        let mut http_only = false;
        let mut same_site = SameSite::Lax;
        let mut expired = false;

        for attr in parts {
            let trimmed = attr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim();
                match key.as_str() {
                    "domain" => {
                        let d = val.trim_start_matches('.').trim_end_matches('.').to_ascii_lowercase();
                        if d.is_empty() || !d.contains('.') || !domain_matches(&req_host, &d) {
                            return;
                        }
                        domain = d;
                        host_only = false;
                    }
                    "path" => {
                        if val.starts_with('/') && !has_control_chars(val) {
                            path = val.to_string();
                        }
                    }
                    "samesite" => match val.to_ascii_lowercase().as_str() {
                        "strict" => same_site = SameSite::Strict,
                        "lax" => same_site = SameSite::Lax,
                        "none" => same_site = SameSite::None,
                        _ => {}
                    },
                    "max-age" => {
                        if let Ok(secs) = val.parse::<i64>() {
                            if secs <= 0 {
                                expired = true;
                            }
                        }
                    }
                    _ => {}
                }
            } else {
                match trimmed.to_ascii_lowercase().as_str() {
                    "secure" => secure = true,
                    "httponly" if allow_http_only => http_only = true,
                    _ => {}
                }
            }
        }

        // SameSite=None requires Secure unless localhost testing
        if same_site == SameSite::None && !secure && !is_loopback {
            return;
        }

        if !allow_http_only
            && self
                .cookies
                .iter()
                .any(|c| c.http_only && c.name == name && c.domain == domain && c.path == path)
        {
            return;
        }

        self.cookies
            .retain(|c| !(c.name == name && c.domain == domain && c.path == path));

        if expired {
            return;
        }

        // Bound per-host and total cookie count cleanly
        let host_count = self.cookies.iter().filter(|c| c.domain == domain).count();
        if host_count >= MAX_COOKIES_PER_HOST {
            if let Some(pos) = self.cookies.iter().position(|c| c.domain == domain) {
                self.cookies.remove(pos);
            }
        }
        while self.cookies.len() >= MAX_TOTAL_COOKIES {
            self.cookies.remove(0);
        }

        self.cookies.push(Cookie {
            name: name.to_string(),
            value: value.to_string(),
            domain,
            path,
            host_only,
            secure,
            http_only,
            same_site,
        });
    }

    /// Parse and store a batch of `(url, Set-Cookie)` headers.
    pub fn apply_set_cookies(&mut self, items: &[(Url, String)]) {
        for (u, h) in items {
            self.store_set_cookie(u, h);
        }
    }

    /// Build the `Cookie` header string for `request_url`, enforcing `Secure` and `SameSite`.
    pub fn cookie_header_for(
        &self,
        request_url: &Url,
        is_same_site: bool,
        is_top_level_get: bool,
    ) -> Option<String> {
        let is_https = request_url.scheme() == "https";
        let is_loopback = is_loopback_host(request_url.host_str());
        if !is_https && !is_loopback {
            return None;
        }
        let host = request_url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
        let req_path = if request_url.path().is_empty() {
            "/"
        } else {
            request_url.path()
        };

        let mut pairs = Vec::new();
        for c in &self.cookies {
            if c.secure && !is_https && !is_loopback {
                continue;
            }
            let host_ok = if c.host_only {
                host == c.domain
            } else {
                domain_matches(&host, &c.domain)
            };
            if !host_ok || !path_matches(req_path, &c.path) {
                continue;
            }
            let samesite_ok = match c.same_site {
                SameSite::Strict => is_same_site,
                SameSite::Lax => is_same_site || is_top_level_get,
                SameSite::None => c.secure || is_loopback,
            };
            if samesite_ok {
                pairs.push(format!("{}={}", c.name, c.value));
            }
        }

        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    /// Build `document.cookie` string for scripts on `page_url` (excludes `HttpOnly` cookies).
    pub fn document_cookie_string(&self, page_url: &Url) -> String {
        let is_https = page_url.scheme() == "https";
        let is_loopback = is_loopback_host(page_url.host_str());
        if !is_https && !is_loopback {
            return String::new();
        }
        let Some(host) = page_url
            .host_str()
            .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        else {
            return String::new();
        };
        let req_path = if page_url.path().is_empty() {
            "/"
        } else {
            page_url.path()
        };

        self.cookies
            .iter()
            .filter(|c| {
                !c.http_only
                    && (!c.secure || is_https || is_loopback)
                    && (if c.host_only {
                        host == c.domain
                    } else {
                        domain_matches(&host, &c.domain)
                    })
                    && path_matches(req_path, &c.path)
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn has_control_chars(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        if cookie_path.ends_with('/') {
            return true;
        }
        return req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

fn default_cookie_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return "/".to_string();
    }
    match req_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => req_path[..idx].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_scoped_session_cookies_rejects_oversized_and_wipes() {
        let mut jar = CookieJar::new();
        let url = Url::parse("https://app.example.com/account/home").unwrap();

        jar.store_set_cookie(&url, "sid=abc123; Path=/account; Secure; HttpOnly");
        assert_eq!(jar.len(), 1);
        assert_eq!(
            jar.cookie_header_for(&url, true, true).as_deref(),
            Some("sid=abc123")
        );

        // Path mismatch does not send cookie
        let other_path = Url::parse("https://app.example.com/public").unwrap();
        assert_eq!(jar.cookie_header_for(&other_path, true, true), None);

        // Cross-origin host does not receive host-only cookie
        let evil = Url::parse("https://evil.example.com/account").unwrap();
        assert_eq!(jar.cookie_header_for(&evil, true, true), None);

        // Domain suffix spoof (`badexample.com` vs `example.com`) rejected
        jar.store_set_cookie(&url, "x=1; Domain=badapp.example.com");
        assert_eq!(jar.len(), 1);

        // Oversized > 4096 byte cookie rejected
        let huge = format!("big={}", "a".repeat(MAX_COOKIE_BYTES + 10));
        jar.store_set_cookie(&url, &huge);
        assert_eq!(jar.len(), 1);

        // Cross-site POST (not top-level GET) blocked under Lax/Strict
        assert_eq!(jar.cookie_header_for(&url, false, false), None);
        // Top-level GET allowed for Lax default
        assert_eq!(
            jar.cookie_header_for(&url, false, true).as_deref(),
            Some("sid=abc123")
        );

        // Session wipe clears all cookies
        jar.clear();
        assert_eq!(jar.len(), 0);
    }

    #[test]
    fn document_cookie_hides_http_only_and_prevents_http_only_minting() {
        let mut jar = CookieJar::new();
        let url = Url::parse("https://github.com/login").unwrap();
        jar.store_set_cookie(&url, "secret=1; HttpOnly; Secure");
        jar.set_document_cookie(&url, "secret=hijacked; Path=/account");
        jar.set_document_cookie(&url, "secret=deleted; Path=/account; Max-Age=0");
        jar.set_document_cookie(&url, "theme=dark; Path=/; HttpOnly");
        assert_eq!(jar.document_cookie_string(&url), "theme=dark");
        let hdr = jar.cookie_header_for(&url, true, true).unwrap();
        assert!(hdr.contains("secret=1"));
        assert!(!hdr.contains("hijacked"));
        assert!(hdr.contains("theme=dark"));
    }
}
