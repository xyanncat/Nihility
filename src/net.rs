use crate::cookies::CookieJar;
use crate::doh::{get_net_policy, resolve_ips_checked, PinningDohResolver, ProxyMode};
use crate::downloads::{
    infer_download_filename, should_offer_download, PendingDownload, MAX_DOWNLOAD_BYTES,
};
use crate::shield::{
    is_loopback_host, is_private_or_loopback_host, BlockReason, ResourceKind, ShieldPolicy,
    ShieldState,
};
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use url::Url;

pub const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, Clone)]
pub struct ResourceResponse {
    pub final_url: Url,
    pub status: u16,
    pub body: String,
    pub headers: Vec<(String, String)>,
    pub set_cookies: Vec<(Url, String)>,
    pub download: Option<PendingDownload>,
    pub access_control_allow_origin: Option<String>,
    pub had_cross_origin_redirect: bool,
}

#[derive(Debug, Clone)]
pub struct BinaryResource {
    pub final_url: Url,
    pub status: u16,
    pub content_type: Option<String>,
    pub content_disposition: Option<String>,
    pub headers: Vec<(String, String)>,
    pub bytes: Vec<u8>,
    pub set_cookies: Vec<(Url, String)>,
    pub access_control_allow_origin: Option<String>,
    pub had_cross_origin_redirect: bool,
}

pub fn sanitize_fetch_method(raw: &str) -> Result<String, String> {
    let upper = raw.trim().to_ascii_uppercase();
    match upper.as_str() {
        "" => Ok("GET".to_string()),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" => Ok(upper),
        other => Err(format!("Unsupported HTTP method: {other}")),
    }
}

pub fn is_allowed_fetch_header(name: &str, value: &str) -> bool {
    let n = name.trim();
    let is_tchar = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_'
                    | b'`' | b'|' | b'~'
            )
    };
    if n.is_empty()
        || n.len() > 128
        || value.len() > 8192
        || !n.bytes().all(is_tchar)
        || value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return false;
    }
    let lower = n.to_ascii_lowercase();
    if lower.starts_with("sec-")
        || lower.starts_with("proxy-")
        || lower.starts_with("access-control-request-")
    {
        return false;
    }
    !matches!(
        lower.as_str(),
        "accept-charset"
            | "accept-encoding"
            | "host"
            | "content-length"
            | "cookie"
            | "cookie2"
            | "date"
            | "dnt"
            | "expect"
            | "keep-alive"
            | "origin"
            | "referer"
            | "set-cookie"
            | "set-cookie2"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "user-agent"
            | "via"
    )
}

fn is_cors_safelisted_header(name_lower: &str, val: &str) -> bool {
    match name_lower {
        "accept" | "accept-language" | "content-language" => true,
        "content-type" => {
            let mime = val.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            matches!(
                mime.as_str(),
                "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
            )
        }
        _ => false,
    }
}

fn needs_cors_preflight(method: &str, headers: &[(String, String)]) -> bool {
    if !matches!(method, "GET" | "HEAD" | "POST") {
        return true;
    }
    headers
        .iter()
        .any(|(k, v)| !is_cors_safelisted_header(&k.to_ascii_lowercase(), v))
}

fn sanitize_custom_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(k, v)| {
            let trimmed_k = k.trim();
            is_allowed_fetch_header(trimmed_k, v).then(|| (trimmed_k.to_string(), v.clone()))
        })
        .collect()
}

fn verify_http_dns_target(url: &Url, allow_private: bool) -> Result<(), BlockReason> {
    let Some(raw_host) = url.host_str() else {
        return Err(BlockReason::UnsafeOriginTransition(
            "URL missing host".to_string(),
        ));
    };
    let host = raw_host.trim_matches(['[', ']']);
    if !allow_private && is_private_or_loopback_host(Some(host)) {
        return Err(BlockReason::UnsafeOriginTransition(format!(
            "Blocked private/internal host target {host}"
        )));
    }
    let net_policy = get_net_policy();
    if net_policy.proxy != ProxyMode::Direct {
        // Under socks5h / Tor, never resolve DNS locally to avoid DNS leak.
        return Ok(());
    }
    if allow_private {
        return Ok(());
    }
    let port = url.port_or_known_default().unwrap_or(443);
    resolve_ips_checked(net_policy.doh, host, port, false).map(|_| ()).map_err(|e| {
        BlockReason::UnsafeOriginTransition(format!(
            "Fail-closed DNS check blocked {host}: {e}"
        ))
    })
}

fn header_list_contains(list_val: Option<&str>, target_lower: &str) -> bool {
    let Some(raw) = list_val else {
        return false;
    };
    raw.split(',')
        .map(|s| s.trim().to_ascii_lowercase())
        .any(|tok| tok == "*" || tok == target_lower)
}

/// Verify CORS policy for script-initiated fetches: strict same-origin tuple match or single exact ACAO header.
pub fn check_cors(page_origin: &url::Origin, target_url: &Url, acao: Option<&str>) -> bool {
    if !page_origin.is_tuple() || !target_url.origin().is_tuple() {
        return false;
    }
    if &target_url.origin() == page_origin {
        return true;
    }
    let Some(hdr) = acao else {
        return false;
    };
    let p = hdr.trim();
    p == "*" || p == page_origin.ascii_serialization()
}

/// Encode key/value pairs using `application/x-www-form-urlencoded`.
pub fn encode_form_urlencoded(fields: &[(String, String)]) -> String {
    fn encode_comp(s: &str, out: &mut String) {
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                    out.push(b as char);
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    let mut out = String::new();
    for (idx, (k, v)) in fields.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        encode_comp(k, &mut out);
        out.push('=');
        encode_comp(v, &mut out);
    }
    out
}

/// Normalize user address-bar input into a valid URL (case-insensitive scheme detection).
pub fn normalize_url(input: &str) -> Result<Url, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Url::parse("about:nihility").map_err(|e| e.to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("about:")
        || lower.starts_with("nihility:")
        || lower.starts_with("import-bookmarks:")
        || lower.starts_with("import-logins:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
    {
        return Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"));
    }
    if lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
    {
        return Url::parse(&format!("http://{trimmed}")).map_err(|e| format!("Invalid URL: {e}"));
    }
    Url::parse(&format!("https://{trimmed}")).map_err(|e| format!("Invalid URL: {e}"))
}

fn build_agent(allow_private: bool) -> Result<ureq::Agent, String> {
    build_agent_with_env_proxy(allow_private, true)
}

fn build_agent_with_env_proxy(
    allow_private: bool,
    use_env_proxy: bool,
) -> Result<ureq::Agent, String> {
    let net_policy = get_net_policy();
    let builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .http_status_as_error(false);
    #[cfg(target_os = "windows")]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    if let Some(socks_url) = net_policy.proxy.socks_uri() {
        let proxy = ureq::Proxy::new(&socks_url)
            .map_err(|e| format!("Invalid SOCKS5 proxy configuration ({socks_url}): {e}"))?;
        return Ok(builder.proxy(Some(proxy)).build().into());
    }
    let builder = if use_env_proxy {
        builder
    } else {
        builder.proxy(None)
    };
    let config = builder.build();
    Ok(ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        PinningDohResolver::new(net_policy.doh, allow_private),
    ))
}

pub fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Failed to stat {}: {e}", path.display()))?;
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "File {} exceeds {} byte safety limit",
            path.display(),
            max_bytes
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    let n = file
        .take((max_bytes as u64) + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if n > max_bytes {
        return Err(format!(
            "File {} exceeds {} byte safety limit",
            path.display(),
            max_bytes
        ));
    }
    Ok(buf)
}

/// Fetch a top-level document while enforcing `ShieldPolicy` on initial URL and every redirect hop.
#[cfg(test)]
pub fn fetch_document_checked(
    url: &Url,
    policy: &ShieldPolicy,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let empty_jar = CookieJar::new();
    fetch_document_with_options(url, policy, &empty_jar, true, None)
}

/// Fetch or POST a top-level document with RAM-only CookieJar and Shield enforcement.
pub fn fetch_document_with_options(
    url: &Url,
    policy: &ShieldPolicy,
    jar_snapshot: &CookieJar,
    is_same_site: bool,
    post_form_body: Option<&str>,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let checker = ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    if let Err(reason) = checker.check_url(url) {
        return Ok(Err((url.clone(), reason)));
    }

    match url.scheme() {
        "about" => Ok(Ok(fetch_about(url))),
        "file" => {
            let path = url
                .to_file_path()
                .map_err(|_| format!("Invalid file URL: {url}"))?;
            let bytes = read_file_bounded(&path, MAX_DOCUMENT_BYTES)?;
            let body = String::from_utf8_lossy(&bytes).into_owned();
            Ok(Ok(ResourceResponse {
                final_url: url.clone(),
                status: 200,
                body,
                headers: Vec::new(),
                set_cookies: Vec::new(),
                download: None,
                access_control_allow_origin: None,
                had_cross_origin_redirect: false,
            }))
        }
        "http" | "https" => {
            fetch_http_checked(url, &checker, jar_snapshot, is_same_site, post_form_body, true, true)
        }
        scheme => Ok(Err((
            url.clone(),
            BlockReason::UnsupportedScheme(scheme.to_string()),
        ))),
    }
}

/// Fetch a built-in `about:` document directly.
#[cfg(test)]
pub fn fetch_document(url: &Url) -> Result<ResourceResponse, String> {
    match fetch_document_checked(url, &ShieldPolicy::default())? {
        Ok(resp) => Ok(resp),
        Err((_, reason)) => Err(reason.to_string()),
    }
}

/// Fetch a single bounded text subresource (CSS, JS, or JS `fetch()`) enforcing Shield + origin rules.
pub fn fetch_text_subresource(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    jar_snapshot: &CookieJar,
    kind_label: &str,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    fetch_text_subresource_with_body(base_url, target_url, policy, jar_snapshot, kind_label, None)
}

/// Fetch or POST a bounded text subresource enforcing Shield + origin rules.
pub fn fetch_text_subresource_with_body(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    jar_snapshot: &CookieJar,
    kind_label: &str,
    post_body: Option<&str>,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let method = if post_body.is_some() { "POST" } else { "GET" };
    fetch_text_subresource_with_options(
        base_url,
        target_url,
        policy,
        jar_snapshot,
        kind_label,
        method,
        &[],
        post_body,
    )
}

/// Fetch a bounded text subresource with custom HTTP method and sanitized headers.
#[allow(clippy::too_many_arguments)]
pub fn fetch_text_subresource_with_options(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    jar_snapshot: &CookieJar,
    kind_label: &str,
    method: &str,
    custom_headers: &[(String, String)],
    body: Option<&str>,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let method = sanitize_fetch_method(method)?;
    if body.is_some_and(|b| b.len() > MAX_DOCUMENT_BYTES) {
        return Err("Request body exceeds 2 MiB safety limit".to_string());
    }
    let base_is_web = matches!(base_url.scheme(), "http" | "https");
    if base_is_web && target_url.scheme() == "file" {
        return Ok(Err((
            target_url.clone(),
            BlockReason::UnsafeOriginTransition(format!(
                "web page cannot load local file:// {kind_label}"
            )),
        )));
    }
    let base_is_public_web = matches!(base_url.scheme(), "http" | "https")
        && !is_private_or_loopback_host(base_url.host_str());
    if base_is_public_web && is_private_or_loopback_host(target_url.host_str()) {
        return Ok(Err((
            target_url.clone(),
            BlockReason::UnsafeOriginTransition(format!(
                "public origin cannot access private/loopback {kind_label}"
            )),
        )));
    }
    let checker = ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    let res_kind = match kind_label {
        "script" | "module" | "worker" => ResourceKind::Script,
        "stylesheet" | "css" => ResourceKind::Stylesheet,
        "fetch" | "xhr" => ResourceKind::Xhr,
        _ => ResourceKind::Other,
    };
    if let Err(reason) = checker.check_request_with_origin(Some(base_url), target_url, res_kind, true) {
        return Ok(Err((target_url.clone(), reason)));
    }
    match target_url.scheme() {
        "file" => {
            let path = target_url
                .to_file_path()
                .map_err(|_| format!("Invalid file {kind_label} URL: {target_url}"))?;
            let bytes = read_file_bounded(&path, MAX_DOCUMENT_BYTES)?;
            Ok(Ok(ResourceResponse {
                final_url: target_url.clone(),
                status: 200,
                body: String::from_utf8_lossy(&bytes).into_owned(),
                headers: Vec::new(),
                set_cookies: Vec::new(),
                download: None,
                access_control_allow_origin: None,
                had_cross_origin_redirect: false,
            }))
        }
        "http" | "https" => {
            let clean_headers = sanitize_custom_headers(custom_headers);
            let same_site = base_url.origin() == target_url.origin();
            if !same_site && needs_cors_preflight(&method, &clean_headers) {
                let mut preflight_hdrs = vec![
                    ("Origin".to_string(), base_url.origin().ascii_serialization()),
                    ("Access-Control-Request-Method".to_string(), method.clone()),
                ];
                let req_hdr_names: Vec<String> = clean_headers
                    .iter()
                    .filter(|(k, v)| !is_cors_safelisted_header(&k.to_ascii_lowercase(), v))
                    .map(|(k, _)| k.to_ascii_lowercase())
                    .collect();
                if !req_hdr_names.is_empty() {
                    preflight_hdrs.push((
                        "Access-Control-Request-Headers".to_string(),
                        req_hdr_names.join(", "),
                    ));
                }
                let empty_jar = CookieJar::new();
                match fetch_http_bytes_with_range(
                    target_url,
                    &checker,
                    "*/*",
                    64 * 1024,
                    &empty_jar,
                    false,
                    "OPTIONS",
                    &preflight_hdrs,
                    None,
                    false,
                    false,
                    None,
                )? {
                    Ok(pre) => {
                        let acam = pre
                            .resource
                            .headers
                            .iter()
                            .find(|(k, _)| k == "access-control-allow-methods")
                            .map(|(_, v)| v.as_str());
                        let acah = pre
                            .resource
                            .headers
                            .iter()
                            .find(|(k, _)| k == "access-control-allow-headers")
                            .map(|(_, v)| v.as_str());
                        let acao_ok = check_cors(
                            &base_url.origin(),
                            &pre.resource.final_url,
                            pre.resource.access_control_allow_origin.as_deref(),
                        );
                        let method_ok = matches!(method.as_str(), "GET" | "HEAD" | "POST")
                            || header_list_contains(acam, &method.to_ascii_lowercase());
                        let hdrs_ok = req_hdr_names
                            .iter()
                            .all(|h| header_list_contains(acah, h));
                        if !(200..=299).contains(&pre.resource.status)
                            || !acao_ok
                            || !method_ok
                            || !hdrs_ok
                        {
                            return Ok(Err((
                                target_url.clone(),
                                BlockReason::UnsafeOriginTransition(
                                    "CORS preflight rejected cross-origin request".to_string(),
                                ),
                            )));
                        }
                    }
                    Err(blocked) => return Ok(Err(blocked)),
                }
            }
            fetch_http_checked_with_options(
                target_url,
                &checker,
                jar_snapshot,
                same_site,
                &method,
                &clean_headers,
                body,
                false,
                false,
            )
        }
        other => Ok(Err((
            target_url.clone(),
            BlockReason::UnsupportedScheme(other.to_string()),
        ))),
    }
}

/// Fetch external `<link rel="stylesheet">` CSS documents, blocking ad/tracker/insecure/file URLs.
pub fn fetch_stylesheets_checked(
    base_url: &Url,
    urls: &[Url],
    policy: &ShieldPolicy,
) -> (Vec<String>, Vec<(Url, BlockReason)>) {
    if !matches!(base_url.scheme(), "http" | "https" | "file") {
        return (Vec::new(), Vec::new());
    }
    let empty_jar = CookieJar::new();
    let mut sheets = Vec::new();
    let mut blocked = Vec::new();

    for css_url in urls.iter().take(8) {
        if let Ok(outcome) = fetch_text_subresource(base_url, css_url, policy, &empty_jar, "stylesheet") {
            match outcome {
                Ok(resp) => sheets.push(resp.body),
                Err((blocked_url, reason)) => blocked.push((blocked_url, reason)),
            }
        }
    }
    (sheets, blocked)
}

const MEDIA_RANGE_CHUNK_BYTES: usize = 4 * 1024 * 1024;
const MAX_MEDIA_RANGE_CHUNKS: usize = 8;
const MAX_STREAM_RANGE_CHUNKS: usize = 256;
const MAX_DECLARED_MEDIA_TOTAL: usize = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MediaStreamChunk {
    pub final_url: Url,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
    pub is_last: bool,
}

struct HttpFetchedChunk {
    resource: BinaryResource,
    content_range: Option<String>,
    etag: Option<String>,
}

fn preflight_subresource(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    resource_kind: &str,
) -> Result<ShieldState, (Url, BlockReason)> {
    let base_is_web = matches!(base_url.scheme(), "http" | "https");
    let base_is_file = base_url.scheme() == "file";
    if (base_is_web || base_is_file) && target_url.scheme() == "file" && !base_is_file {
        return Err((
            target_url.clone(),
            BlockReason::UnsafeOriginTransition(format!(
                "web page cannot load local file:// {resource_kind}"
            )),
        ));
    }
    if (base_is_web || base_is_file)
        && !is_loopback_host(base_url.host_str())
        && is_private_or_loopback_host(target_url.host_str())
    {
        return Err((
            target_url.clone(),
            BlockReason::UnsafeOriginTransition(
                "public or local file origin cannot load private/loopback subresource".to_string(),
            ),
        ));
    }

    let checker = ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    if let Err(reason) =
        checker.check_request_with_origin(Some(base_url), target_url, ResourceKind::Image, true)
    {
        return Err((target_url.clone(), reason));
    }
    Ok(checker)
}

/// Strictly parse HTTP `Content-Range: bytes start-end/total|*` against expected chunk offset & limit.
fn parse_content_range_strict(
    header: &str,
    expected_start: usize,
    max_chunk: usize,
) -> Result<(usize, usize, Option<usize>), String> {
    let trimmed = header.trim();
    if !trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("bytes "))
    {
        return Err(format!("Unsupported Content-Range unit: {trimmed}"));
    }
    let rest = trimmed[6..].trim();
    let (span_part, total_part) = rest
        .split_once('/')
        .ok_or_else(|| format!("Invalid Content-Range syntax: {trimmed}"))?;
    if span_part.trim() == "*" {
        return Err("Unsatisfied wildcard Content-Range".to_string());
    }
    let (start_str, end_str) = span_part
        .trim()
        .split_once('-')
        .ok_or_else(|| format!("Invalid Content-Range byte span: {trimmed}"))?;
    let start: usize = start_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid Content-Range start: {trimmed}"))?;
    let end: usize = end_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid Content-Range end: {trimmed}"))?;
    if start != expected_start {
        return Err(format!(
            "Content-Range offset mismatch: expected {expected_start}, got {start}"
        ));
    }
    if end < start {
        return Err(format!("Invalid inverted Content-Range span {start}-{end}"));
    }
    let span_len = end
        .checked_sub(start)
        .and_then(|d| d.checked_add(1))
        .ok_or_else(|| "Content-Range span overflow".to_string())?;
    if span_len > max_chunk {
        return Err(format!(
            "Content-Range chunk exceeds cap ({span_len} > {max_chunk})"
        ));
    }

    let total = if total_part.trim() == "*" {
        None
    } else {
        let parsed: usize = total_part
            .trim()
            .parse()
            .map_err(|_| format!("Invalid Content-Range total: {trimmed}"))?;
        if parsed > MAX_DECLARED_MEDIA_TOTAL {
            return Err(format!(
                "Content-Range total exceeds safety limit ({parsed} bytes)"
            ));
        }
        if end >= parsed {
            return Err(format!(
                "Content-Range end ({end}) out of bounds for total ({parsed})"
            ));
        }
        Some(parsed)
    };

    Ok((start, end, total))
}

/// Fetch a media subresource progressively via bounded 4 MiB HTTP `Range` chunks, falling back cleanly on `200 OK`.
pub fn fetch_media_range_progressive(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    max_total_bytes: usize,
) -> Result<Result<BinaryResource, (Url, BlockReason)>, String> {
    if target_url.scheme() == "data" {
        let (bytes, content_type) = crate::image_cache::decode_data_url_with_prefixes(
            target_url.as_str(),
            &["audio/", "video/"],
            max_total_bytes,
        )?;
        return Ok(Ok(BinaryResource {
            final_url: target_url.clone(),
            status: 200,
            content_type,
            content_disposition: None,
            headers: Vec::new(),
            bytes,
            set_cookies: Vec::new(),
            access_control_allow_origin: None,
            had_cross_origin_redirect: false,
        }));
    }

    let checker = match preflight_subresource(base_url, target_url, policy, "media") {
        Ok(c) => c,
        Err(blocked) => return Ok(Err(blocked)),
    };

    match target_url.scheme() {
        "file" => {
            let path = target_url
                .to_file_path()
                .map_err(|_| format!("Invalid file media URL: {target_url}"))?;
            let bytes = read_file_bounded(&path, max_total_bytes)?;
            Ok(Ok(BinaryResource {
                final_url: target_url.clone(),
                status: 200,
                content_type: None,
                content_disposition: None,
                headers: Vec::new(),
                bytes,
                set_cookies: Vec::new(),
                access_control_allow_origin: None,
                had_cross_origin_redirect: false,
            }))
        }
        "http" | "https" => {
            let empty_jar = CookieJar::new();
            let mut active_url = target_url.clone();
            let mut offset = 0usize;
            let mut assembled = Vec::new();
            let mut template_meta: Option<BinaryResource> = None;
            let mut expected_etag: Option<String> = None;

            for chunk_idx in 0..MAX_MEDIA_RANGE_CHUNKS {
                if offset >= max_total_bytes {
                    break;
                }
                let req_end = offset
                    .saturating_add(MEDIA_RANGE_CHUNK_BYTES)
                    .saturating_sub(1)
                    .min(max_total_bytes.saturating_sub(1));
                let range_hdr = format!("bytes={offset}-{req_end}");
                let read_cap = if chunk_idx == 0 {
                    max_total_bytes
                } else {
                    MEDIA_RANGE_CHUNK_BYTES
                };

                let chunk = match fetch_http_bytes_with_range(
                    &active_url,
                    &checker,
                    "video/webm,video/mp4,audio/ogg,audio/webm,*/*;q=0.5",
                    read_cap,
                    &empty_jar,
                    true,
                    "GET",
                    &[],
                    None,
                    false,
                    false,
                    Some(&range_hdr),
                )? {
                    Ok(c) => c,
                    Err(blocked) => return Ok(Err(blocked)),
                };

                let status = chunk.resource.status;
                if status == 200 {
                    if chunk_idx == 0 {
                        return Ok(Ok(chunk.resource));
                    }
                    return Err("Media server stopped honoring HTTP Range requests".to_string());
                }
                if status == 416 && !assembled.is_empty() {
                    break;
                }
                if status != 206 {
                    if assembled.is_empty() {
                        return Ok(Ok(chunk.resource));
                    }
                    return Err(format!("Unexpected HTTP status {status} during media Range stream"));
                }

                let cr_header = chunk
                    .content_range
                    .as_deref()
                    .ok_or_else(|| "HTTP 206 response missing Content-Range header".to_string())?;
                let (start, end, total) =
                    parse_content_range_strict(cr_header, offset, MEDIA_RANGE_CHUNK_BYTES)?;
                let expected_len = end - start + 1;
                if chunk.resource.bytes.len() != expected_len {
                    return Err(format!(
                        "HTTP 206 body length mismatch: expected {expected_len}, got {}",
                        chunk.resource.bytes.len()
                    ));
                }
                if assembled.len().saturating_add(expected_len) > max_total_bytes {
                    return Err("Progressive media stream exceeded safety buffer cap".to_string());
                }

                if template_meta.is_none() {
                    active_url = chunk.resource.final_url.clone();
                    expected_etag = chunk.etag.clone();
                    template_meta = Some(BinaryResource {
                        final_url: chunk.resource.final_url.clone(),
                        status: 206,
                        content_type: chunk.resource.content_type.clone(),
                        content_disposition: chunk.resource.content_disposition.clone(),
                        headers: chunk.resource.headers.clone(),
                        bytes: Vec::new(),
                        set_cookies: chunk.resource.set_cookies.clone(),
                        access_control_allow_origin: chunk
                            .resource
                            .access_control_allow_origin
                            .clone(),
                        had_cross_origin_redirect: chunk.resource.had_cross_origin_redirect,
                    });
                } else {
                    if let (Some(exp), Some(got)) = (&expected_etag, &chunk.etag) {
                        if exp != got {
                            return Err("Media ETag changed mid-Range transfer".to_string());
                        }
                    }
                    if let Some(meta) = template_meta.as_mut() {
                        meta.had_cross_origin_redirect |= chunk.resource.had_cross_origin_redirect;
                    }
                }
                assembled.extend_from_slice(&chunk.resource.bytes);
                offset = end.saturating_add(1);

                let at_eof = match total {
                    Some(t) => offset >= t,
                    None => expected_len < MEDIA_RANGE_CHUNK_BYTES,
                };
                if at_eof || assembled.len() >= max_total_bytes {
                    break;
                }
            }

            let mut out = template_meta.unwrap_or_else(|| BinaryResource {
                final_url: target_url.clone(),
                status: 206,
                content_type: None,
                content_disposition: None,
                headers: Vec::new(),
                bytes: Vec::new(),
                set_cookies: Vec::new(),
                access_control_allow_origin: None,
                had_cross_origin_redirect: false,
            });
            out.bytes = assembled;
            Ok(Ok(out))
        }
        scheme => Ok(Err((
            target_url.clone(),
            BlockReason::UnsupportedScheme(scheme.to_string()),
        ))),
    }
}

/// Stream media via bounded 4 MiB HTTP `Range` chunks up to 1 GiB without buffering > 24 MiB at once.
pub fn stream_media_range_chunks<F>(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    max_chunk_window_bytes: usize,
    mut on_chunk: F,
) -> Result<Result<(), (Url, BlockReason)>, String>
where
    F: FnMut(MediaStreamChunk) -> Result<bool, String>,
{
    if target_url.scheme() == "data" || target_url.scheme() == "file" {
        let single = fetch_media_range_progressive(base_url, target_url, policy, max_chunk_window_bytes)?;
        return match single {
            Ok(bin) => {
                let _ = on_chunk(MediaStreamChunk {
                    final_url: bin.final_url,
                    content_type: bin.content_type,
                    bytes: bin.bytes,
                    is_last: true,
                })?;
                Ok(Ok(()))
            }
            Err(b) => Ok(Err(b)),
        };
    }

    let checker = match preflight_subresource(base_url, target_url, policy, "media") {
        Ok(c) => c,
        Err(blocked) => return Ok(Err(blocked)),
    };
    if !matches!(target_url.scheme(), "http" | "https") {
        return Ok(Err((
            target_url.clone(),
            BlockReason::UnsupportedScheme(target_url.scheme().to_string()),
        )));
    }

    let empty_jar = CookieJar::new();
    let mut active_url = target_url.clone();
    let mut expected_etag: Option<String> = None;
    let mut initial_origin: Option<url::Origin> = None;
    let mut offset = 0usize;

    for chunk_idx in 0..MAX_STREAM_RANGE_CHUNKS {
        let chunk_cap = MEDIA_RANGE_CHUNK_BYTES.min(max_chunk_window_bytes.max(1024));
        let req_end = offset.saturating_add(chunk_cap).saturating_sub(1);
        let range_hdr = format!("bytes={offset}-{req_end}");
        let chunk = match fetch_http_bytes_with_range(
            &active_url,
            &checker,
            "video/webm,video/mp4,audio/ogg,audio/webm,*/*;q=0.5",
            max_chunk_window_bytes.max(chunk_cap),
            &empty_jar,
            true,
            "GET",
            &[],
            None,
            false,
            false,
            Some(&range_hdr),
        )? {
            Ok(c) => c,
            Err(blocked) => return Ok(Err(blocked)),
        };

        let status = chunk.resource.status;
        if status == 200 {
            if chunk_idx == 0 {
                let _ = on_chunk(MediaStreamChunk {
                    final_url: chunk.resource.final_url,
                    content_type: chunk.resource.content_type,
                    bytes: chunk.resource.bytes,
                    is_last: true,
                })?;
                return Ok(Ok(()));
            }
            return Err("Media server stopped honoring HTTP Range requests".to_string());
        }
        if status == 416 && chunk_idx > 0 {
            break;
        }
        if status != 206 {
            return Err(format!("Unexpected HTTP status {status} during streaming media Range"));
        }

        let cr_header = chunk
            .content_range
            .as_deref()
            .ok_or_else(|| "HTTP 206 response missing Content-Range header".to_string())?;
        let (start, end, total) = parse_content_range_strict(cr_header, offset, chunk_cap)?;
        let expected_len = end - start + 1;
        if chunk.resource.bytes.len() != expected_len {
            return Err("HTTP 206 streamed chunk length mismatch".to_string());
        }

        if let Some(ref orig) = initial_origin {
            if &chunk.resource.final_url.origin() != orig {
                return Err("Media Range redirect crossed origin mid-stream".to_string());
            }
        } else {
            initial_origin = Some(chunk.resource.final_url.origin());
            active_url = chunk.resource.final_url.clone();
            expected_etag = chunk.etag.clone();
        }
        if let (Some(exp), Some(got)) = (&expected_etag, &chunk.etag) {
            if exp != got {
                return Err("Media ETag changed mid-stream".to_string());
            }
        }

        offset = end.saturating_add(1);
        let at_eof = match total {
            Some(t) => offset >= t,
            None => expected_len < chunk_cap,
        };
        let keep_going = on_chunk(MediaStreamChunk {
            final_url: chunk.resource.final_url,
            content_type: chunk.resource.content_type,
            bytes: chunk.resource.bytes,
            is_last: at_eof,
        })?;
        if at_eof || !keep_going {
            break;
        }
    }
    Ok(Ok(()))
}

/// Fetch an image/binary subresource with Shield policy, origin isolation, and bounded payload size.
pub fn fetch_binary_subresource(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    max_bytes: usize,
) -> Result<Result<BinaryResource, (Url, BlockReason)>, String> {
    if target_url.scheme() == "data" {
        let (bytes, content_type) = crate::image_cache::decode_data_image_url(target_url.as_str())?;
        return Ok(Ok(BinaryResource {
            final_url: target_url.clone(),
            status: 200,
            content_type,
            content_disposition: None,
            headers: Vec::new(),
            bytes,
            set_cookies: Vec::new(),
            access_control_allow_origin: None,
            had_cross_origin_redirect: false,
        }));
    }

    let checker = match preflight_subresource(base_url, target_url, policy, "image") {
        Ok(c) => c,
        Err(blocked) => return Ok(Err(blocked)),
    };

    match target_url.scheme() {
        "file" => {
            let path = target_url
                .to_file_path()
                .map_err(|_| format!("Invalid file image URL: {target_url}"))?;
            let bytes = read_file_bounded(&path, max_bytes)?;
            Ok(Ok(BinaryResource {
                final_url: target_url.clone(),
                status: 200,
                content_type: None,
                content_disposition: None,
                headers: Vec::new(),
                bytes,
                set_cookies: Vec::new(),
                access_control_allow_origin: None,
                had_cross_origin_redirect: false,
            }))
        }
        "http" | "https" => {
            let empty_jar = CookieJar::new();
            fetch_http_bytes_checked(
                target_url,
                &checker,
                "image/avif,image/webp,image/png,image/jpeg,image/gif,image/svg+xml,*/*;q=0.5",
                max_bytes,
                &empty_jar,
                true,
                None,
                false,
                false,
            )
        }
        scheme => Ok(Err((
            target_url.clone(),
            BlockReason::UnsupportedScheme(scheme.to_string()),
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_http_checked(
    initial_url: &Url,
    checker: &ShieldState,
    jar_snapshot: &CookieJar,
    is_same_site: bool,
    post_form_body: Option<&str>,
    allow_download: bool,
    is_top_level: bool,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    let method = if post_form_body.is_some() { "POST" } else { "GET" };
    fetch_http_checked_with_options(
        initial_url,
        checker,
        jar_snapshot,
        is_same_site,
        method,
        &[],
        post_form_body,
        allow_download,
        is_top_level,
    )
}

#[allow(clippy::too_many_arguments)]
fn fetch_http_checked_with_options(
    initial_url: &Url,
    checker: &ShieldState,
    jar_snapshot: &CookieJar,
    is_same_site: bool,
    method: &str,
    custom_headers: &[(String, String)],
    post_body: Option<&str>,
    allow_download: bool,
    is_top_level: bool,
) -> Result<Result<ResourceResponse, (Url, BlockReason)>, String> {
    match fetch_http_bytes_with_options(
        initial_url,
        checker,
        "text/html,text/css,application/json,application/xhtml+xml,*/*;q=0.8",
        MAX_DOCUMENT_BYTES,
        jar_snapshot,
        is_same_site,
        method,
        custom_headers,
        post_body,
        allow_download,
        is_top_level,
        None,
    )? {
        Ok(chunk) => {
            let bin = chunk.resource;
            if allow_download
                && should_offer_download(
                    bin.content_type.as_deref(),
                    bin.content_disposition.as_deref(),
                )
            {
                let filename =
                    infer_download_filename(&bin.final_url, bin.content_disposition.as_deref());
                let mime = bin
                    .content_type
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                return Ok(Ok(ResourceResponse {
                    final_url: bin.final_url.clone(),
                    status: bin.status,
                    body: String::new(),
                    headers: bin.headers,
                    set_cookies: bin.set_cookies,
                    download: Some(PendingDownload {
                        filename,
                        mime,
                        bytes: bin.bytes,
                    }),
                    access_control_allow_origin: bin.access_control_allow_origin,
                    had_cross_origin_redirect: bin.had_cross_origin_redirect,
                }));
            }
            Ok(Ok(ResourceResponse {
                final_url: bin.final_url,
                status: bin.status,
                body: String::from_utf8_lossy(&bin.bytes).into_owned(),
                headers: bin.headers,
                set_cookies: bin.set_cookies,
                download: None,
                access_control_allow_origin: bin.access_control_allow_origin,
                had_cross_origin_redirect: bin.had_cross_origin_redirect,
            }))
        }
        Err(blocked) => Ok(Err(blocked)),
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_http_bytes_checked(
    initial_url: &Url,
    checker: &ShieldState,
    accept_header: &str,
    max_bytes: usize,
    jar_snapshot: &CookieJar,
    initial_same_site: bool,
    initial_post_body: Option<&str>,
    allow_download: bool,
    is_top_level: bool,
) -> Result<Result<BinaryResource, (Url, BlockReason)>, String> {
    let method = if initial_post_body.is_some() { "POST" } else { "GET" };
    match fetch_http_bytes_with_range(
        initial_url,
        checker,
        accept_header,
        max_bytes,
        jar_snapshot,
        initial_same_site,
        method,
        &[],
        initial_post_body,
        allow_download,
        is_top_level,
        None,
    )? {
        Ok(chunk) => Ok(Ok(chunk.resource)),
        Err(blocked) => Ok(Err(blocked)),
    }
}

#[allow(clippy::too_many_arguments)]
fn fetch_http_bytes_with_options(
    initial_url: &Url,
    checker: &ShieldState,
    accept_header: &str,
    max_bytes: usize,
    jar_snapshot: &CookieJar,
    initial_same_site: bool,
    method: &str,
    custom_headers: &[(String, String)],
    initial_post_body: Option<&str>,
    allow_download: bool,
    is_top_level: bool,
    range_header: Option<&str>,
) -> Result<Result<HttpFetchedChunk, (Url, BlockReason)>, String> {
    fetch_http_bytes_with_range(
        initial_url,
        checker,
        accept_header,
        max_bytes,
        jar_snapshot,
        initial_same_site,
        method,
        custom_headers,
        initial_post_body,
        allow_download,
        is_top_level,
        range_header,
    )
}

#[allow(clippy::too_many_arguments)]
fn fetch_http_bytes_with_range(
    initial_url: &Url,
    checker: &ShieldState,
    accept_header: &str,
    max_bytes: usize,
    jar_snapshot: &CookieJar,
    initial_same_site: bool,
    initial_method: &str,
    custom_headers: &[(String, String)],
    initial_post_body: Option<&str>,
    allow_download: bool,
    is_top_level: bool,
    range_header: Option<&str>,
) -> Result<Result<HttpFetchedChunk, (Url, BlockReason)>, String> {
    let origin_is_private = matches!(initial_url.scheme(), "http" | "https")
        && is_private_or_loopback_host(initial_url.host_str());
    let agent = build_agent(origin_is_private)?;
    let mut current_url = initial_url.clone();
    let mut local_jar = jar_snapshot.clone();
    let mut collected_cookies = Vec::new();
    let mut method = sanitize_fetch_method(initial_method)?;
    let mut post_body = initial_post_body.map(str::to_string);
    let allow_loopback = is_loopback_host(initial_url.host_str());
    let mut had_cross_origin_redirect = false;
    let is_cors_preflight = method == "OPTIONS"
        && custom_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("access-control-request-method"));
    let mut active_headers: Vec<(String, String)> = if is_cors_preflight {
        custom_headers.to_vec()
    } else {
        sanitize_custom_headers(custom_headers)
    };

    for hop in 0..=MAX_REDIRECTS {
        if let Err(reason) = verify_http_dns_target(&current_url, origin_is_private) {
            return Ok(Err((current_url, reason)));
        }
        let has_custom_ct = active_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        let same_site = initial_same_site && current_url.origin() == initial_url.origin();
        let is_top_level_get = is_top_level && method == "GET";
        let cookie_hdr = local_jar.cookie_header_for(&current_url, same_site, is_top_level_get);

        // Attempt direct multiplexed HTTP/3 (QUIC) or HTTP/2 using pinned DoH IP when eligible.
        let mut h23_response = None;
        let net_pol = get_net_policy();
        if net_pol.proxy == ProxyMode::Direct
            && current_url.scheme() == "https"
            && range_header.is_none()
            && !allow_download
        {
            if let Some(host) = current_url.host_str() {
                let port = current_url.port_or_known_default().unwrap_or(443);
                if let Ok(ips) = resolve_ips_checked(net_pol.doh, host, port, origin_is_private) {
                    if let Some(&pinned_ip) = ips.first() {
                        let mut req_hdrs = vec![("accept".to_string(), accept_header.to_string())];
                        if matches!(method.as_str(), "POST" | "PUT" | "PATCH")
                            && !has_custom_ct
                            && !had_cross_origin_redirect
                        {
                            req_hdrs.push((
                                "content-type".to_string(),
                                "application/x-www-form-urlencoded".to_string(),
                            ));
                        }
                        req_hdrs.extend(active_headers.clone());
                        if let Some(c) = &cookie_hdr {
                            req_hdrs.push(("cookie".to_string(), c.clone()));
                        }
                        let body_bytes = if method == "HEAD" {
                            None
                        } else {
                            post_body.as_deref().map(str::as_bytes)
                        };
                        if let Some(res) = crate::transport::fetch_direct_h3_or_h2(
                            pinned_ip,
                            &current_url,
                            &method,
                            &req_hdrs,
                            body_bytes,
                            max_bytes,
                            Duration::from_secs(12),
                        ) {
                            h23_response = Some(res?);
                        }
                    }
                }
            }
        }

        let (status, raw_headers, pre_read_body) = if let Some(tr) = h23_response {
            (tr.status, tr.headers, Some(tr.body))
        } else {
            let mut resp = match method.as_str() {
                "POST" | "PUT" | "PATCH" => {
                    let mut req = match method.as_str() {
                        "PUT" => agent.put(current_url.as_str()),
                        "PATCH" => agent.patch(current_url.as_str()),
                        _ => agent.post(current_url.as_str()),
                    }
                    .header("User-Agent", "Nihility/3.0 (Private; Rust)")
                    .header("Accept", accept_header);
                    if !has_custom_ct && !had_cross_origin_redirect {
                        req = req.header("Content-Type", "application/x-www-form-urlencoded");
                    }
                    for (k, v) in &active_headers {
                        req = req.header(k.as_str(), v.as_str());
                    }
                    if let Some(c) = &cookie_hdr {
                        req = req.header("Cookie", c);
                    }
                    req.send(post_body.as_deref().unwrap_or(""))
                        .map_err(|e| format!("Network error sending {method} to {current_url}: {e}"))?
                }
                _ => {
                    let mut req = match method.as_str() {
                        "HEAD" => agent.head(current_url.as_str()),
                        "DELETE" => agent.delete(current_url.as_str()),
                        "OPTIONS" => agent.options(current_url.as_str()),
                        _ => agent.get(current_url.as_str()),
                    }
                    .header("User-Agent", "Nihility/3.0 (Private; Rust)")
                    .header("Accept", accept_header);
                    for (k, v) in &active_headers {
                        req = req.header(k.as_str(), v.as_str());
                    }
                    if let Some(range) = range_header {
                        req = req.header("Range", range);
                    }
                    if let Some(c) = &cookie_hdr {
                        req = req.header("Cookie", c);
                    }
                    req.call()
                        .map_err(|e| format!("Network error fetching {current_url}: {e}"))?
                }
            };
            let st = resp.status().as_u16();
            let mut hdrs = Vec::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    let kl = k.as_str().to_ascii_lowercase();
                    if kl == "alt-svc"
                        && current_url.scheme() == "https"
                        && net_pol.proxy == ProxyMode::Direct
                    {
                        if let Some(h) = current_url.host_str() {
                            crate::transport::record_alt_svc_h3(
                                h,
                                current_url.port_or_known_default().unwrap_or(443),
                                vs,
                            );
                        }
                    }
                    hdrs.push((kl, vs.to_string()));
                }
            }
            let effective_limit = if allow_download
                && should_offer_download(
                    hdrs.iter().find(|(k, _)| k == "content-type").map(|(_, v)| v.as_str()),
                    hdrs.iter()
                        .find(|(k, _)| k == "content-disposition")
                        .map(|(_, v)| v.as_str()),
                ) {
                MAX_DOWNLOAD_BYTES
            } else {
                max_bytes
            };
            let body_opt = if matches!(st, 301 | 302 | 303 | 307 | 308) || method == "HEAD" {
                Some(Vec::new())
            } else {
                Some(
                    resp.body_mut()
                        .with_config()
                        .limit(effective_limit as u64)
                        .read_to_vec()
                        .map_err(|e| {
                            format!("Failed to read response body (max {effective_limit} bytes): {e}")
                        })?,
                )
            };
            (st, hdrs, body_opt)
        };

        for (k, val_str) in &raw_headers {
            if k == "set-cookie" {
                local_jar.store_set_cookie(&current_url, val_str);
                collected_cookies.push((current_url.clone(), val_str.clone()));
            }
        }

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if is_cors_preflight {
                return Ok(Err((
                    current_url,
                    BlockReason::UnsafeOriginTransition(
                        "CORS preflight response cannot follow redirects".to_string(),
                    ),
                )));
            }
            if hop == MAX_REDIRECTS {
                return Err(format!("Too many redirects fetching {initial_url}"));
            }
            let mut locs = raw_headers
                .iter()
                .filter(|(k, _)| k == "location")
                .map(|(_, v)| v.as_str());
            let (Some(location), None) = (locs.next(), locs.next()) else {
                return Err(format!("Redirect response ({status}) missing or duplicate Location header"));
            };
            let next_url = current_url
                .join(location.trim())
                .map_err(|e| format!("Invalid redirect URL: {e}"))?;
            if next_url.origin() != current_url.origin() || next_url.origin() != initial_url.origin() {
                if matches!(status, 307 | 308) && needs_cors_preflight(&method, &active_headers) {
                    return Ok(Err((
                        next_url,
                        BlockReason::UnsafeOriginTransition(
                            "Cross-origin redirect blocked for preflighted method/headers".to_string(),
                        ),
                    )));
                }
                had_cross_origin_redirect = true;
                active_headers.retain(|(k, v)| {
                    !k.eq_ignore_ascii_case("authorization")
                        && is_cors_safelisted_header(&k.to_ascii_lowercase(), v)
                });
            }
            if let Err(reason) = checker.check_url_with_loopback(&next_url, allow_loopback) {
                return Ok(Err((next_url, reason)));
            }
            let allowed_dest = is_loopback_host(next_url.host_str()) && allow_loopback;
            if !allowed_dest && is_private_or_loopback_host(next_url.host_str()) {
                return Ok(Err((
                    next_url,
                    BlockReason::UnsafeOriginTransition(
                        "redirect to private/link-local host blocked".to_string(),
                    ),
                )));
            }
            if !matches!(next_url.scheme(), "http" | "https") {
                return Ok(Err((
                    next_url.clone(),
                    BlockReason::UnsafeOriginTransition(format!(
                        "redirect to {}:",
                        next_url.scheme()
                    )),
                )));
            }
            if matches!(status, 301..=303) {
                method = "GET".to_string();
                post_body = None;
            }
            current_url = next_url;
            continue;
        }

        let content_type = raw_headers
            .iter()
            .find(|(k, _)| k == "content-type")
            .map(|(_, v)| v.clone());
        let content_disposition = raw_headers
            .iter()
            .find(|(k, _)| k == "content-disposition")
            .map(|(_, v)| v.clone());
        let access_control_allow_origin = {
            let mut acao_iter = raw_headers
                .iter()
                .filter(|(k, _)| k == "access-control-allow-origin")
                .map(|(_, v)| v.trim().to_string());
            match (acao_iter.next(), acao_iter.next()) {
                (Some(first), None) => Some(first),
                (Some(_), Some(_)) => Some("\x00INVALID_MULTI_ACAO".to_string()),
                (None, _) => None,
            }
        };

        let content_range = raw_headers
            .iter()
            .find(|(k, _)| k == "content-range")
            .map(|(_, v)| v.clone());
        let etag = raw_headers
            .iter()
            .find(|(k, _)| k == "etag")
            .map(|(_, v)| v.clone());
        let mut safe_headers = Vec::new();
        for (lower_k, val_str) in raw_headers {
            if safe_headers.len() >= 128 {
                break;
            }
            if matches!(lower_k.as_str(), "set-cookie" | "set-cookie2") {
                continue;
            }
            safe_headers.push((lower_k, val_str));
        }
        let bytes = pre_read_body.unwrap_or_default();

        return Ok(Ok(HttpFetchedChunk {
            resource: BinaryResource {
                final_url: current_url,
                status,
                content_type,
                content_disposition,
                headers: safe_headers,
                bytes,
                set_cookies: collected_cookies,
                access_control_allow_origin,
                had_cross_origin_redirect,
            },
            content_range,
            etag,
        }));
    }

    Err(format!("Too many redirects fetching {initial_url}"))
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
        headers: Vec::new(),
        set_cookies: Vec::new(),
        download: None,
        access_control_allow_origin: None,
        had_cross_origin_redirect: false,
    }
}

const NIHILITY_HOME_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta name="description" content="Nihility: lightweight pure-Rust zero-log private web browser with AV1 and VP9 media, sandboxed JavaScript and WebAssembly, CSS Grid and Flexbox, and DevTools.">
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
  <main class="shell">
    <svg width="44" height="44" viewBox="0 0 64 64" xmlns="http://www.w3.org/2000/svg">
      <circle cx="32" cy="32" r="28" fill="#171b26" stroke="#8b5cf6" stroke-width="3"/>
      <polygon points="32,12 46,32 32,52 18,32" fill="#7c5cff"/>
      <circle cx="32" cy="32" r="6" fill="#0e1017"/>
    </svg>
    <p class="badge">NIHILITY ENGINE v3.0 • COMPLETE RUST REPLACEMENT • ZERO LOGS • ZERO ADS</p>
    <h1>Welcome to Nihility</h1>
    <p class="lead">Lightweight pure-Rust replacement browser with HTTP/3 &amp; HTTP/2 transport, encrypted DoH &amp; Tor SOCKS5h routing, WebGPU + WebGL shaders, live WebRTC + TURN relays, streaming media, sandboxed WebExtensions, zero-account E2EE Sync, DevTools, Print-to-PDF, and Chrome/Brave/Edge import.</p>

    <div class="card">
      <h2>Privacy &amp; Import Controls</h2>
      <ul>
        <li><a href="about:shield">about:shield</a> — View blocked ads, trackers, malware, and HTTPS-only status</li>
        <li><a href="about:extensions">about:extensions</a> — Load sandboxed MV2/MV3 WebExtensions (.zip / .xpi / .crx / folder)</li>
        <li><a href="about:bookmarks">about:bookmarks</a> — Browse &amp; import Google Chrome / Brave bookmarks</li>
        <li><a href="about:vault">about:vault</a> — In-memory login vault (import Chrome / Brave Passwords CSV)</li>
        <li><a href="nihility://clear-session">Clear All Session Data</a> — Wipe RAM history, bookmarks, and logins</li>
      </ul>
    </div>

    <div class="card">
      <h2>Verified HTTPS Destinations</h2>
      <ul>
        <li><a href="https://example.com">https://example.com</a> — Baseline HTTPS page test</li>
        <li><a href="https://www.rust-lang.org">https://www.rust-lang.org</a> — Rust programming language</li>
        <li><a href="https://docs.rs">https://docs.rs</a> — Rust crate documentation</li>
      </ul>
    </div>

    <div class="card">
      <h2>Shortcuts</h2>
      <ul>
        <li><code>Ctrl + T</code> / <code>Ctrl + W</code> / <code>Ctrl + Tab</code> — Open, close, and switch tabs</li>
        <li><code>F12</code> / <code>Ctrl + Shift + I</code> — Toggle Developer Tools (Elements, Network, Console)</li>
        <li><code>Ctrl + L</code> — Focus address bar (supports <code>import-logins:PATH</code>)</li>
        <li><code>Ctrl + F</code> / <code>F3</code> — Find on page</li>
        <li><code>Ctrl + C</code> / <code>Ctrl + V</code> — Clipboard copy and paste</li>
        <li><code>Tab</code> / <code>Shift + Tab</code> — Focus forms and links</li>
        <li><code>Alt + Left</code> / <code>Alt + Right</code> — Back and forward</li>
        <li><code>F5</code> / <code>Ctrl + R</code> — Reload</li>
      </ul>
    </div>
  </main>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_schemes_case_insensitively() {
        assert_eq!(
            normalize_url("example.com").unwrap().as_str(),
            "https://example.com/"
        );
        assert_eq!(
            normalize_url("HTTPS://Example.COM/Path").unwrap().as_str(),
            "https://example.com/Path"
        );
        assert_eq!(
            normalize_url("ABOUT:nihility").unwrap().as_str(),
            "about:nihility"
        );
        assert_eq!(
            normalize_url("localhost:8080/test").unwrap().as_str(),
            "http://localhost:8080/test"
        );
        assert_eq!(normalize_url("  ").unwrap().as_str(), "about:nihility");

        let form_body = encode_form_urlencoded(&[
            ("q".to_string(), "rust browser".to_string()),
            ("token".to_string(), "a&b=c".to_string()),
        ]);
        assert_eq!(form_body, "q=rust+browser&token=a%26b%3Dc");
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
    fn shield_blocks_ad_host_and_file_stylesheets_from_web() {
        let policy = ShieldPolicy::default();
        let res = fetch_document_checked(
            &Url::parse("https://doubleclick.net/ad.html").unwrap(),
            &policy,
        )
        .unwrap();
        assert!(matches!(res, Err((_, BlockReason::AdOrTracker(_)))));

        let base = Url::parse("https://example.com/").unwrap();
        let css = vec![
            Url::parse("file:///etc/passwd").unwrap(),
            Url::parse("https://169.254.169.254/latest/meta-data").unwrap(),
            Url::parse("https://127.0.0.1:8080/internal.css").unwrap(),
        ];
        let (sheets, blocked) = fetch_stylesheets_checked(&base, &css, &policy);
        assert!(sheets.is_empty());
        assert_eq!(blocked.len(), 3);
        assert!(blocked
            .iter()
            .all(|b| matches!(b.1, BlockReason::UnsafeOriginTransition(_))));
    }

    #[test]
    fn enforces_cors_policy_for_cross_origin_requests() {
        let origin = Url::parse("https://app.example/page").unwrap().origin();
        let same = Url::parse("https://app.example/api").unwrap();
        let other = Url::parse("https://api.other.test/data").unwrap();
        assert!(check_cors(&origin, &same, None));
        assert!(!check_cors(&origin, &other, None));
        assert!(!check_cors(&origin, &other, Some("https://wrong.origin")));
        assert!(!check_cors(&origin, &other, Some("https://app.example, https://other.test")));
        assert!(!check_cors(
            &Url::parse("file:///a.html").unwrap().origin(),
            &Url::parse("file:///b.html").unwrap(),
            None
        ));
        assert!(check_cors(&origin, &other, Some("https://app.example")));
        assert!(check_cors(&origin, &other, Some("*")));
    }

    #[test]
    fn content_range_parser_rejects_mismatch_and_oversized_spans() {
        assert_eq!(
            parse_content_range_strict("bytes 0-1023/4096", 0, MEDIA_RANGE_CHUNK_BYTES).unwrap(),
            (0, 1023, Some(4096))
        );
        assert_eq!(
            parse_content_range_strict("Bytes 4194304-8388607/*", 4_194_304, MEDIA_RANGE_CHUNK_BYTES)
                .unwrap(),
            (4_194_304, 8_388_607, None)
        );
        assert!(parse_content_range_strict("bytes */4096", 0, 4096).is_err());
        assert!(parse_content_range_strict("bytes 10-20/100", 0, 4096).is_err());
        assert!(parse_content_range_strict("bytes 20-10/100", 20, 4096).is_err());
        assert!(parse_content_range_strict("bytes 0-5000/10000", 0, 4096).is_err());
        assert!(parse_content_range_strict("bytes 0-99/50", 0, 4096).is_err());
        assert!(parse_content_range_strict("bytes 0-99/999999999999", 0, 4096).is_err());
    }

    #[test]
    fn fetch_header_and_method_sanitizer_blocks_smuggling() {
        assert_eq!(sanitize_fetch_method(" patch ").unwrap(), "PATCH");
        assert!(sanitize_fetch_method("TRACE").is_err());
        assert!(is_allowed_fetch_header("Content-Type", "application/json"));
        assert!(is_allowed_fetch_header("Authorization", "Bearer abc"));
        assert!(!is_allowed_fetch_header("Cookie", "sid=1"));
        assert!(!is_allowed_fetch_header("Sec-Fetch-Site", "same-origin"));
        assert!(!is_allowed_fetch_header("X-Test", "ok\r\nEvil: 1"));
    }

    #[test]
    fn net_https_agent_does_not_panic_on_missing_tls_provider() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_bg = Arc::clone(&accepted);
        let server = std::thread::spawn(move || {
            if let Ok((_s, _)) = listener.accept() {
                accepted_bg.store(true, Ordering::SeqCst);
            }
        });

        let agent = build_agent_with_env_proxy(true, false).unwrap();
        let url = format!("https://127.0.0.1:{port}/");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| agent.get(&url).call()));
        let connected_by_client = accepted.load(Ordering::SeqCst);
        if !connected_by_client {
            let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        }
        let _ = server.join();
        assert!(outcome.is_ok(), "ureq agent panicked on HTTPS call");
        assert!(
            connected_by_client,
            "ureq client never connected to local test listener"
        );
        assert!(outcome.unwrap().is_err());
    }
}
