use bytes::{Buf, Bytes};
use http::{HeaderName, HeaderValue, Method, Request};
use rustls::pki_types::ServerName;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Runtime};
use tokio_rustls::TlsConnector;
use url::Url;

const MAX_ALT_SVC_HOSTS: usize = 256;

#[derive(Debug, Clone)]
pub struct TransportResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

fn transport_rt() -> Option<&'static Runtime> {
    static RT: OnceLock<Option<Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nihility-net-io")
            .enable_all()
            .build()
            .ok()
    })
    .as_ref()
}

fn alt_svc_cache() -> &'static Mutex<HashMap<(String, u16), Instant>> {
    static CACHE: OnceLock<Mutex<HashMap<(String, u16), Instant>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn record_alt_svc_h3(host: &str, default_port: u16, header_val: &str) {
    let lower = header_val.to_ascii_lowercase();
    let key = (host.to_ascii_lowercase(), default_port);
    if lower.trim() == "clear" || lower.contains("ma=0") {
        if let Ok(mut guard) = alt_svc_cache().lock() {
            guard.remove(&key);
        }
        return;
    }
    let Some(port) = parse_h3_alt_svc_port(&lower) else {
        return;
    };
    if port == 0 || port != default_port {
        return;
    }
    if let Ok(mut guard) = alt_svc_cache().lock() {
        if guard.len() >= MAX_ALT_SVC_HOSTS {
            guard.clear();
        }
        guard.insert(key, Instant::now() + Duration::from_secs(600));
    }
}

fn parse_h3_alt_svc_port(lower: &str) -> Option<u16> {
    let idx = lower.find("h3=")?;
    let rest = &lower[idx + 3..];
    let quoted = rest.trim_start().strip_prefix('"')?;
    let end = quoted.find('"')?;
    let authority = &quoted[..end];
    let port_str = authority.strip_prefix(':')?.trim();
    port_str.parse::<u16>().ok()
}

fn has_cached_h3(host: &str, port: u16) -> bool {
    alt_svc_cache()
        .lock()
        .ok()
        .and_then(|g| g.get(&(host.to_ascii_lowercase(), port)).copied())
        .is_some_and(|exp| Instant::now() < exp)
}

pub fn clear_alt_svc_cache() {
    if let Ok(mut guard) = alt_svc_cache().lock() {
        guard.clear();
    }
}

pub fn build_rustls_client_config(alpn: &[&[u8]]) -> Result<rustls::ClientConfig, String> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config error: {e}"))?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    cfg.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    cfg.enable_early_data = false; // Disable 0-RTT to prevent replay attacks
    Ok(cfg)
}

fn build_http_request(
    url: &Url,
    method: &str,
    extra_headers: &[(String, String)],
    body: Option<&[u8]>,
) -> Result<Request<()>, String> {
    let parsed_method = Method::from_bytes(method.as_bytes())
        .map_err(|e| format!("Invalid HTTP method: {e}"))?;
    let mut builder = Request::builder()
        .method(parsed_method)
        .uri(url.as_str())
        .header("user-agent", "Nihility/2.3 (Private; Rust)");
    for (k, v) in extra_headers {
        let lower_k = k.to_ascii_lowercase();
        if matches!(lower_k.as_str(), "host" | "user-agent" | "content-length") {
            continue;
        }
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(lower_k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(hn, hv);
        }
    }
    if let Some(b) = body {
        builder = builder.header("content-length", b.len().to_string());
    }
    builder
        .body(())
        .map_err(|e| format!("Failed constructing HTTP request: {e}"))
}

struct PinnedRequest<'a> {
    pinned_ip: IpAddr,
    port: u16,
    sni_host: &'a str,
    url: &'a Url,
    method: &'a str,
    extra_headers: &'a [(String, String)],
    body: Option<&'a [u8]>,
    max_bytes: usize,
}

async fn send_h2_pinned_async(req_cfg: &PinnedRequest<'_>) -> Result<TransportResponse, String> {
    let tcp = TcpStream::connect(SocketAddr::new(req_cfg.pinned_ip, req_cfg.port))
        .await
        .map_err(|e| format!("TCP connect failed: {e}"))?;
    let tls_cfg = Arc::new(build_rustls_client_config(&[b"h2"])?);
    let connector = TlsConnector::from(tls_cfg);
    let sni = ServerName::try_from(req_cfg.sni_host.to_string())
        .map_err(|e| format!("Invalid SNI host {}: {e}", req_cfg.sni_host))?;
    let tls = connector
        .connect(sni, tcp)
        .await
        .map_err(|e| format!("TLS handshake failed: {e}"))?;
    if tls.get_ref().1.alpn_protocol() != Some(b"h2".as_slice()) {
        return Err("NO_H2_ALPN".to_string());
    }
    let (mut client, h2_conn) = h2::client::handshake(tls)
        .await
        .map_err(|e| format!("H2 handshake failed: {e}"))?;
    tokio::spawn(async move {
        let _ = h2_conn.await;
    });

    let req = build_http_request(
        req_cfg.url,
        req_cfg.method,
        req_cfg.extra_headers,
        req_cfg.body,
    )?;
    let has_body = req_cfg.body.is_some_and(|b| !b.is_empty());
    let (resp_fut, mut send_stream) = client
        .send_request(req, !has_body)
        .map_err(|e| format!("H2 send_request failed: {e}"))?;
    if let Some(payload) = req_cfg.body.filter(|b| !b.is_empty()) {
        send_stream
            .send_data(Bytes::copy_from_slice(payload), true)
            .map_err(|e| format!("H2 send_data failed: {e}"))?;
    }
    let resp = resp_fut
        .await
        .map_err(|e| format!("H2 response header error: {e}"))?;
    let status = resp.status().as_u16();
    let mut hdrs = Vec::new();
    for (k, v) in resp.headers() {
        if let Ok(val_str) = v.to_str() {
            let k_lower = k.as_str().to_ascii_lowercase();
            if k_lower == "alt-svc" {
                record_alt_svc_h3(req_cfg.sni_host, req_cfg.port, val_str);
            }
            hdrs.push((k_lower, val_str.to_string()));
        }
    }
    let mut out = Vec::new();
    if req_cfg.method != "HEAD" && !matches!(status, 301 | 302 | 303 | 307 | 308) {
        let mut recv_body = resp.into_body();
        while let Some(chunk_res) = recv_body.data().await {
            let chunk = chunk_res.map_err(|e| format!("H2 stream read error: {e}"))?;
            let chunk_len = chunk.len();
            if out.len().saturating_add(chunk_len) > req_cfg.max_bytes {
                return Err("Response exceeded maximum allowed byte limit".to_string());
            }
            out.extend_from_slice(&chunk);
            let _ = recv_body.flow_control().release_capacity(chunk_len);
        }
    }
    Ok(TransportResponse {
        status,
        headers: hdrs,
        body: out,
    })
}

async fn send_h3_pinned_async(req_cfg: &PinnedRequest<'_>) -> Result<TransportResponse, String> {
    let bind_addr = if req_cfg.pinned_ip.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    let mut endpoint = quinn::Endpoint::client(bind_addr)
        .map_err(|e| format!("QUIC UDP bind failed: {e}"))?;
    let tls_cfg = build_rustls_client_config(&[b"h3"])?;
    let quic_crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls_cfg)
        .map_err(|e| format!("QUIC rustls config failed: {e}"))?;
    let client_cfg = quinn::ClientConfig::new(Arc::new(quic_crypto));
    endpoint.set_default_client_config(client_cfg);

    let conn = endpoint
        .connect(SocketAddr::new(req_cfg.pinned_ip, req_cfg.port), req_cfg.sni_host)
        .map_err(|e| format!("QUIC connect setup failed: {e}"))?
        .await
        .map_err(|e| format!("QUIC handshake failed: {e}"))?;

    let (mut driver, mut send_req) = h3::client::new(h3_quinn::Connection::new(conn))
        .await
        .map_err(|e| format!("H3 client init failed: {e}"))?;
    tokio::spawn(async move {
        let _ = std::future::poll_fn(|cx| driver.poll_close(cx)).await;
    });

    let req = build_http_request(
        req_cfg.url,
        req_cfg.method,
        req_cfg.extra_headers,
        req_cfg.body,
    )?;
    let mut stream = send_req
        .send_request(req)
        .await
        .map_err(|e| format!("H3 send_request failed: {e}"))?;
    if let Some(payload) = req_cfg.body.filter(|b| !b.is_empty()) {
        stream
            .send_data(Bytes::copy_from_slice(payload))
            .await
            .map_err(|e| format!("H3 send_data failed: {e}"))?;
    }
    stream
        .finish()
        .await
        .map_err(|e| format!("H3 finish failed: {e}"))?;

    let resp = stream
        .recv_response()
        .await
        .map_err(|e| format!("H3 response error: {e}"))?;
    let status = resp.status().as_u16();
    let mut hdrs = Vec::new();
    for (k, v) in resp.headers() {
        if let Ok(val_str) = v.to_str() {
            let k_lower = k.as_str().to_ascii_lowercase();
            if k_lower == "alt-svc" {
                record_alt_svc_h3(req_cfg.sni_host, req_cfg.port, val_str);
            }
            hdrs.push((k_lower, val_str.to_string()));
        }
    }
    let mut out = Vec::new();
    if req_cfg.method != "HEAD" && !matches!(status, 301 | 302 | 303 | 307 | 308) {
        while let Some(mut chunk) = stream
            .recv_data()
            .await
            .map_err(|e| format!("H3 body read error: {e}"))?
        {
            let remaining = chunk.remaining();
            if out.len().saturating_add(remaining) > req_cfg.max_bytes {
                return Err("Response exceeded maximum allowed byte limit".to_string());
            }
            out.extend_from_slice(chunk.chunk());
            chunk.advance(remaining);
        }
    }
    Ok(TransportResponse {
        status,
        headers: hdrs,
        body: out,
    })
}

/// Attempt direct HTTPS request over HTTP/3 (`QUIC`) when cached `Alt-Svc` exists or HTTP/2 (`h2`) using a pre-pinned IP.
pub fn fetch_direct_h3_or_h2(
    pinned_ip: IpAddr,
    url: &Url,
    method: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    max_bytes: usize,
    timeout: Duration,
) -> Option<Result<TransportResponse, String>> {
    if url.scheme() != "https" {
        return None;
    }
    let host = url.host_str()?.to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let rt = transport_rt()?;
    let method_s = method.to_string();
    let headers_v = headers.to_vec();
    let body_v = body.map(|b| b.to_vec());
    let try_h3 = has_cached_h3(&host, port);

    let res = rt.block_on(async move {
        let req_cfg = PinnedRequest {
            pinned_ip,
            port,
            sni_host: &host,
            url,
            method: &method_s,
            extra_headers: &headers_v,
            body: body_v.as_deref(),
            max_bytes,
        };
        if try_h3 {
            if let Ok(Ok(r)) = tokio::time::timeout(
                timeout.min(Duration::from_secs(3)),
                send_h3_pinned_async(&req_cfg),
            )
            .await
            {
                return Ok(r);
            }
        }
        tokio::time::timeout(timeout, send_h2_pinned_async(&req_cfg))
            .await
            .map_err(|_| "H2 request timed out".to_string())?
    });

    let idempotent = matches!(method, "GET" | "HEAD" | "OPTIONS");
    match res {
        Ok(ok_resp) => Some(Ok(ok_resp)),
        Err(ref msg) if msg == "NO_H2_ALPN" => None,
        Err(err) if err.contains("Response exceeded") => Some(Err(err)),
        Err(err) if !idempotent && !err.contains("handshake failed") && !err.contains("connect") => {
            Some(Err(err))
        }
        Err(_) => None,
    }
}

/// Execute an RFC 8484 DNS-over-HTTPS query over HTTP/2 (`h2`) — unlocks Quad9 (`9.9.9.9`)!
pub fn fetch_doh_h2(
    bootstrap_ip: IpAddr,
    endpoint_url: &str,
    wire_req: &[u8],
) -> Result<(u16, Vec<u8>), String> {
    let url = Url::parse(endpoint_url).map_err(|e| format!("Invalid DoH URL: {e}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| "Missing DoH host".to_string())?
        .to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let rt = transport_rt().ok_or_else(|| "Transport runtime unavailable".to_string())?;
    let hdrs = vec![
        ("accept".to_string(), "application/dns-message".to_string()),
        (
            "content-type".to_string(),
            "application/dns-message".to_string(),
        ),
    ];
    let payload = wire_req.to_vec();
    let resp = rt.block_on(async move {
        let req_cfg = PinnedRequest {
            pinned_ip: bootstrap_ip,
            port,
            sni_host: &host,
            url: &url,
            method: "POST",
            extra_headers: &hdrs,
            body: Some(&payload),
            max_bytes: 16 * 1024,
        };
        tokio::time::timeout(Duration::from_secs(4), send_h2_pinned_async(&req_cfg))
            .await
            .map_err(|_| "DoH H2 request timed out".to_string())?
    })?;
    Ok((resp.status, resp.body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_rustls_config_without_0rtt_and_caches_alt_svc_h3() {
        let cfg = build_rustls_client_config(&[b"h3", b"h2"]).unwrap();
        assert!(!cfg.enable_early_data);
        assert_eq!(cfg.alpn_protocols.len(), 2);

        clear_alt_svc_cache();
        record_alt_svc_h3("cloudflare.com", 443, r#"h3=":443"; ma=86400"#);
        assert!(has_cached_h3("cloudflare.com", 443));
        assert!(!has_cached_h3("other.example", 443));
    }
}
