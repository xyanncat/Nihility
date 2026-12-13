use crate::shield::{BlockReason, ShieldPolicy};
use std::time::Duration;
use ureq::ResponseExt;
use url::Url;

#[derive(Debug, Clone)]
pub struct ResourceResponse {
    pub final_url: Url,
    pub status: u16,
    pub body: String,
}

/// Normalize user address-bar input into a valid URL.
pub fn normalize_url(input: &str) -> Result<Url, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Url::parse("about:nihility").map_err(|e| e.to_string());
    }
    if trimmed.starts_with("about:")
        || trimmed.starts_with("nihility:")
        || trimmed.starts_with("import-bookmarks:")
        || trimmed.starts_with("import-logins:")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://")
    {
        return Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"));
    }
    if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.0.0.1")
        || trimmed.starts_with("[::1]")
    {
        return Url::parse(&format!("http://{trimmed}")).map_err(|e| format!("Invalid URL: {e}"));
    }
    Url::parse(&format!("https://{trimmed}")).map_err(|e| format!("Invalid URL: {e}"))
}

fn build_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .build();
    config.into()
}

/// Fetch a top-level document while enforcing `ShieldPolicy` pre-dial and post-redirect.
pub fn fetch_document_checked(
    url: &Url,
    policy: &ShieldPolicy,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let checker = crate::shield::ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    if let Err(reason) = checker.check_url(url) {
        return Ok(Err((url.clone(), reason)));
    }

    let resp = fetch_document(url)?;
    if let Err(reason) = checker.check_url(&resp.final_url) {
        return Ok(Err((resp.final_url, reason)));
    }
    Ok(Ok(resp))
}

/// Fetch a top-level document for `about:`, `file://`, `http://`, or `https://`.
pub fn fetch_document(url: &Url) -> Result<ResourceResponse, String> {
    match url.scheme() {
        "about" => Ok(fetch_about(url)),
        "file" => {
            let path = url
                .to_file_path()
                .map_err(|_| format!("Invalid file URL: {url}"))?;
            let body = std::fs::read_to_string(&path)
                .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
            Ok(ResourceResponse {
                final_url: url.clone(),
                status: 200,
                body,
            })
        }
        "http" | "https" => fetch_http(url),
        scheme => Err(format!("Unsupported URL scheme: {scheme}")),
    }
}

/// Fetch external `<link rel="stylesheet">` CSS documents, blocking ad/tracker/insecure URLs.
pub fn fetch_stylesheets_checked(
    base_url: &Url,
    urls: &[Url],
    policy: &ShieldPolicy,
) -> (Vec<String>, Vec<(Url, BlockReason)>) {
    if !matches!(base_url.scheme(), "http" | "https" | "file") {
        return (Vec::new(), Vec::new());
    }
    let checker = crate::shield::ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    let agent = build_agent();
    let mut sheets = Vec::new();
    let mut blocked = Vec::new();

    for css_url in urls.iter().take(8) {
        if let Err(reason) = checker.check_url(css_url) {
            blocked.push((css_url.clone(), reason));
            continue;
        }
        match css_url.scheme() {
            "file" => {
                if let Ok(path) = css_url.to_file_path() {
                    if let Ok(text) = std::fs::read_to_string(path) {
                        sheets.push(text);
                    }
                }
            }
            "http" | "https" => {
                // Privacy: never send Referer or cookies.
                if let Ok(mut resp) = agent
                    .get(css_url.as_str())
                    .header("User-Agent", "Nihility/0.1 (Private; Rust)")
                    .call()
                {
                    let final_css_url =
                        Url::parse(&resp.get_uri().to_string()).unwrap_or_else(|_| css_url.clone());
                    if let Err(reason) = checker.check_url(&final_css_url) {
                        blocked.push((final_css_url, reason));
                        continue;
                    }
                    if let Ok(text) = resp.body_mut().read_to_string() {
                        sheets.push(text);
                    }
                }
            }
            _ => {}
        }
    }
    (sheets, blocked)
}

fn fetch_http(url: &Url) -> Result<ResourceResponse, String> {
    let agent = build_agent();
    let mut resp = agent
        .get(url.as_str())
        .header("User-Agent", "Nihility/0.1 (Private; Rust)")
        .header("Accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .call()
        .map_err(|e| format!("Network error fetching {url}: {e}"))?;

    let status = resp.status().as_u16();
    let final_url = Url::parse(&resp.get_uri().to_string()).unwrap_or_else(|_| url.clone());
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("Failed to decode response body: {e}"))?;

    Ok(ResourceResponse {
        final_url,
        status,
        body,
    })
}

fn fetch_about(url: &Url) -> ResourceResponse {
    let body = match url.path() {
        "blank" => "<!doctype html><html><head><title>about:blank</title></head><body></body></html>"
            .to_string(),
        _ => NIHILITY_HOME_HTML.to_string(),
    };
    ResourceResponse {
        final_url: url.clone(),
        status: 200,
        body,
    }
}

const NIHILITY_HOME_HTML: &str = r#"<!doctype html>
<html>
<head>
  <title>Nihility — Private Browser</title>
  <style>
    body {
      background-color: #0e1017;
      color: #e4e7f0;
      margin: 0;
      padding: 40px 24px;
      font-size: 16px;
      line-height: 1.6;
    }
    .shell {
      max-width: 780px;
      margin: 0 auto;
    }
    .badge {
      display: inline;
      color: #b77cff;
      font-size: 13px;
      font-weight: bold;
    }
    h1 {
      color: #ffffff;
      font-size: 36px;
      margin: 8px 0 12px 0;
    }
    .lead {
      color: #a6aec4;
      font-size: 18px;
      margin: 0 0 28px 0;
    }
    .card {
      background-color: #171b26;
      border-width: 1px;
      border-color: #282f42;
      padding: 20px 24px;
      margin: 0 0 20px 0;
    }
    h2 {
      color: #d6dcf0;
      font-size: 18px;
      margin: 0 0 10px 0;
    }
    a {
      color: #9f8cff;
      text-decoration: underline;
    }
    ul {
      margin: 8px 0 0 0;
      padding: 0 0 0 20px;
    }
    li {
      margin: 6px 0;
    }
    code {
      background-color: #202636;
      color: #c5ceeb;
      padding: 2px 6px;
    }
  </style>
</head>
<body>
  <div class="shell">
    <p class="badge">NIHILITY PRIVATE ENGINE v0.1 • ZERO LOGS • ZERO ADS</p>
    <h1>Welcome to Nihility</h1>
    <p class="lead">Lightweight pure-Rust browser with zero disk logs, no telemetry, no JavaScript attack surface, built-in ad/malware shield, and Chrome/Brave import.</p>

    <div class="card">
      <h2>Privacy &amp; Import Controls</h2>
      <ul>
        <li><a href="about:shield">about:shield</a> — View blocked ads, trackers, malware, and HTTPS-only status</li>
        <li><a href="about:bookmarks">about:bookmarks</a> — Browse &amp; import Google Chrome / Brave bookmarks</li>
        <li><a href="about:vault">about:vault</a> — In-memory login vault (import Chrome / Brave Passwords CSV)</li>
        <li><a href="nihility://clear-session">Clear All Session Data</a> — Wipe RAM history, bookmarks, and logins</li>
      </ul>
    </div>

    <div class="card">
      <h2>Verified HTTPS Destinations</h2>
      <ul>
        <li><a href="https://example.com">https://example.com</a> — Baseline HTTPS page test</li>
        <li><a href="https://servo.org">https://servo.org</a> — Servo parallel browser engine project</li>
        <li><a href="https://www.rust-lang.org">https://www.rust-lang.org</a> — Rust programming language</li>
      </ul>
    </div>

    <div class="card">
      <h2>Shortcuts</h2>
      <ul>
        <li><code>Ctrl + L</code> — Focus address bar (supports <code>import-logins:PATH</code>)</li>
        <li><code>Alt + Left</code> / <code>Alt + Right</code> — Back and forward</li>
        <li><code>F5</code> / <code>Ctrl + R</code> — Reload</li>
      </ul>
    </div>
  </div>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_bare_domain_and_localhost() {
        assert_eq!(
            normalize_url("example.com").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_url("localhost:8080/test").unwrap().as_str(),
            "http://localhost:8080/test"
        );
        assert_eq!(
            normalize_url("about:nihility").unwrap().as_str(),
            "about:nihility"
        );
        assert_eq!(normalize_url("  ").unwrap().as_str(), "about:nihility");
    }

    #[test]
    fn fetches_builtin_about_pages() {
        let home = fetch_document(&Url::parse("about:nihility").unwrap()).unwrap();
        assert_eq!(home.status, 200);
        assert!(home.body.contains("Welcome to Nihility"));

        let blank = fetch_document(&Url::parse("about:blank").unwrap()).unwrap();
        assert_eq!(blank.status, 200);
        assert!(blank.body.contains("<title>about:blank</title>"));
    }

    #[test]
    fn shield_blocks_ad_host_before_network_dial() {
        let policy = ShieldPolicy::default();
        let res = fetch_document_checked(
            &Url::parse("https://doubleclick.net/ad.html").unwrap(),
            &policy,
        )
        .unwrap();
        assert!(matches!(res, Err((_, BlockReason::AdOrTracker(_)))));
    }
}
