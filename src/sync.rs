use crate::doh::{get_net_policy, resolve_ips_checked, PinningDohResolver, ProxyMode};
use crate::importer::{Bookmark, VaultEntry};
use crate::shield::is_private_or_loopback_host;
use crate::vault_crypto::{decrypt_vault_payload, encrypt_vault_payload};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

pub const MAX_SYNC_BYTES: usize = 16 * 1024 * 1024;
const MAX_LAN_REQ_BYTES: usize = 8 * 1024;
const MAX_LAN_WORKERS: usize = 4;
const VAULT_MAGIC: &[u8; 8] = b"NIHVLT01";

#[derive(Debug)]
pub struct LanSyncHandle {
    pub bind_ip: IpAddr,
    pub port: u16,
    pub pair_token: String,
    stop: Arc<AtomicBool>,
}

impl LanSyncHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for LanSyncHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn is_forbidden_sync_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_unspecified()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xC0) == 64)
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let nat64 = segs[0] == 0x0064 && segs[1] == 0xff9b;
            v6.is_unspecified()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
                || nat64
                || v6.to_ipv4_mapped().is_some_and(|v4| is_forbidden_sync_ip(IpAddr::V4(v4)))
        }
    }
}

fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_private();
            }
            (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

fn probe_lan_bind_ip() -> IpAddr {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("198.51.100.1:443").is_ok() {
            if let Ok(local) = sock.local_addr() {
                let ip = local.ip();
                if !is_forbidden_sync_ip(ip) && is_private_lan_ip(ip) {
                    return ip;
                }
            }
        }
    }
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

pub fn validate_sync_url(raw: &str, allow_lan_http: bool) -> Result<Url, String> {
    let url = Url::parse(raw.trim()).map_err(|e| format!("Invalid sync URL: {e}"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Sync URL must not embed credentials in URL".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "Sync URL missing host".to_string())?;
    let clean_host = host.trim_matches(['[', ']']);
    let parsed_ip = clean_host.parse::<IpAddr>().ok();
    let is_loopback = matches!(clean_host, "localhost" | "127.0.0.1" | "::1")
        || parsed_ip.is_some_and(|ip| ip.is_loopback());

    if let Some(ip) = parsed_ip {
        if is_forbidden_sync_ip(ip) {
            return Err("Sync URL targets forbidden link-local, NAT64, or unspecified IP".to_string());
        }
    }

    match url.scheme() {
        "https" => {}
        "http" if is_loopback => {}
        "http" if allow_lan_http => {
            let Some(ip) = parsed_ip else {
                return Err("Plain HTTP LAN sync requires an explicit LAN IPv4/IPv6 literal".to_string());
            };
            if !is_private_lan_ip(ip) {
                return Err("Plain HTTP LAN sync requires a private LAN IPv4/IPv6 literal".to_string());
            }
        }
        "http" => {
            return Err(
                "Remote WebDAV sync requires https:// (plain http only allowed on localhost)"
                    .to_string(),
            )
        }
        other => return Err(format!("Unsupported sync URL scheme: {other}")),
    }

    if !is_loopback && !allow_lan_http && is_private_or_loopback_host(Some(clean_host)) {
        return Err("Blocked private/loopback WebDAV endpoint".to_string());
    }

    if parsed_ip.is_none() && !is_loopback {
        if !allow_lan_http && is_private_or_loopback_host(Some(clean_host)) {
            return Err("Blocked private/loopback WebDAV hostname".to_string());
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let policy = get_net_policy();
        if policy.proxy == ProxyMode::Direct {
            let ips = resolve_ips_checked(policy.doh, clean_host, port, allow_lan_http)?;
            if ips.is_empty()
                || ips.iter().any(|&ip| {
                    is_forbidden_sync_ip(ip) || (!allow_lan_http && is_private_lan_ip(ip))
                })
            {
                return Err("DNS returned forbidden or private IPs for sync host".to_string());
            }
        }
    }
    Ok(url)
}

fn build_sync_agent(allow_private: bool, is_lan_peer: bool) -> Result<ureq::Agent, String> {
    build_sync_agent_with_env_proxy(allow_private, is_lan_peer, true)
}

fn build_sync_agent_with_env_proxy(
    allow_private: bool,
    is_lan_peer: bool,
    use_env_proxy: bool,
) -> Result<ureq::Agent, String> {
    let policy = get_net_policy();
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .max_redirects(0)
        .http_status_as_error(false);
    #[cfg(target_os = "windows")]
    let cfg = cfg.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    if let Some(proxy_uri) = policy.proxy.socks_uri() {
        if is_lan_peer {
            return Err("LAN peer sync disabled while Tor/SOCKS5h proxy mode is active".to_string());
        }
        let proxy = ureq::Proxy::new(&proxy_uri)
            .map_err(|e| format!("Invalid sync proxy URI: {e}"))?;
        return Ok(cfg.proxy(Some(proxy)).build().into());
    }
    let cfg = if use_env_proxy { cfg } else { cfg.proxy(None) };
    Ok(ureq::Agent::with_parts(
        cfg.build(),
        ureq::unversioned::transport::DefaultConnector::default(),
        PinningDohResolver::new(policy.doh, allow_private),
    ))
}

fn build_basic_auth(user: &str, pass: &Zeroizing<String>) -> Option<Zeroizing<String>> {
    if user.is_empty() && pass.is_empty() {
        return None;
    }
    let creds = Zeroizing::new(format!("{user}:{}", pass.as_str()));
    let encoded = Zeroizing::new(base64_encode(creds.as_bytes()));
    Some(Zeroizing::new(format!("Basic {}", encoded.as_str())))
}

/// Push E2EE `NIHVLT01` ciphertext blob to a user-owned BYO WebDAV endpoint.
pub fn sync_webdav_push(
    endpoint: &str,
    user: &str,
    webdav_pass: Zeroizing<String>,
    vault_passphrase: &str,
    bookmarks: &[Bookmark],
    logins: &[VaultEntry],
) -> Result<usize, String> {
    let url = validate_sync_url(endpoint, false)?;
    let blob = encrypt_vault_payload(vault_passphrase, bookmarks, logins)?;
    if blob.len() > MAX_SYNC_BYTES {
        return Err("Encrypted sync payload exceeds 16 MiB cap".to_string());
    }
    let agent = build_sync_agent(false, false)?;
    let mut req = agent
        .put(url.as_str())
        .header("Content-Type", "application/octet-stream")
        .header("User-Agent", "Nihility/3.0 (Private; Rust)");
    let auth_hdr = build_basic_auth(user, &webdav_pass);
    if let Some(ref auth) = auth_hdr {
        req = req.header("Authorization", auth.as_str());
    }
    let resp = req
        .send(&blob[..])
        .map_err(|e| format!("WebDAV PUT failed: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("WebDAV server returned HTTP {status}"));
    }
    Ok(blob.len())
}

/// Pull and decrypt E2EE `NIHVLT01` ciphertext blob from a user-owned BYO WebDAV endpoint.
pub fn sync_webdav_pull(
    endpoint: &str,
    user: &str,
    webdav_pass: Zeroizing<String>,
    vault_passphrase: &str,
) -> Result<(Vec<Bookmark>, Vec<VaultEntry>), String> {
    let url = validate_sync_url(endpoint, false)?;
    let agent = build_sync_agent(false, false)?;
    let mut req = agent
        .get(url.as_str())
        .header("Accept", "application/octet-stream")
        .header("User-Agent", "Nihility/3.0 (Private; Rust)");
    let auth_hdr = build_basic_auth(user, &webdav_pass);
    if let Some(ref auth) = auth_hdr {
        req = req.header("Authorization", auth.as_str());
    }
    let resp = req
        .call()
        .map_err(|e| format!("WebDAV GET failed: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("WebDAV server returned HTTP {status}"));
    }
    let mut reader = resp.into_body().into_reader().take((MAX_SYNC_BYTES + 1) as u64);
    let mut blob = Vec::new();
    reader
        .read_to_end(&mut blob)
        .map_err(|e| format!("WebDAV body read failed: {e}"))?;
    if blob.len() > MAX_SYNC_BYTES {
        return Err("WebDAV payload exceeds 16 MiB cap".to_string());
    }
    decrypt_vault_payload(vault_passphrase, &blob)
}

/// Start an ephemeral, token-gated LAN peer HTTP listener serving ONLY ciphertext `NIHVLT01` blobs.
pub fn start_lan_sync_host(
    bind_loopback_only: bool,
    vault_passphrase: &str,
    bookmarks: &[Bookmark],
    logins: &[VaultEntry],
) -> Result<LanSyncHandle, String> {
    let blob = Arc::new(encrypt_vault_payload(vault_passphrase, bookmarks, logins)?);
    if !blob.starts_with(VAULT_MAGIC) {
        return Err("Encrypted sync payload missing NIHVLT01 header".to_string());
    }
    let mut tok_bytes = [0u8; 16];
    getrandom::fill(&mut tok_bytes).map_err(|e| format!("CSPRNG failed: {e}"))?;
    let pair_token: String = tok_bytes.iter().map(|b| format!("{b:02x}")).collect();

    let bind_ip = if bind_loopback_only {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        probe_lan_bind_ip()
    };
    let listener = TcpListener::bind((bind_ip, 0))
        .map_err(|e| format!("Failed binding LAN sync listener: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed reading listener port: {e}"))?
        .port();
    let _ = listener.set_nonblocking(true);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let tok_bg = Arc::new(pair_token.clone());

    std::thread::Builder::new()
        .name("nihility-lan-sync".to_string())
        .spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(600);
            let served = Arc::new(AtomicUsize::new(0));
            let failures = Arc::new(AtomicUsize::new(0));
            let active_workers = Arc::new(AtomicUsize::new(0));
            while !stop_bg.load(Ordering::Relaxed)
                && Instant::now() < deadline
                && served.load(Ordering::Relaxed) < 16
                && failures.load(Ordering::Relaxed) < 128
            {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        if active_workers.load(Ordering::Relaxed) >= MAX_LAN_WORKERS {
                            let _ = stream.write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                            continue;
                        }
                        active_workers.fetch_add(1, Ordering::Relaxed);
                        let w_ctr = Arc::clone(&active_workers);
                        let s_ctr = Arc::clone(&served);
                        let f_ctr = Arc::clone(&failures);
                        let tok = Arc::clone(&tok_bg);
                        let payload = Arc::clone(&blob);
                        let _ = std::thread::Builder::new()
                            .name("nihility-lan-conn".to_string())
                            .spawn(move || {
                                if handle_lan_sync_conn(&mut stream, &tok, &payload) {
                                    s_ctr.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    f_ctr.fetch_add(1, Ordering::Relaxed);
                                }
                                w_ctr.fetch_sub(1, Ordering::Relaxed);
                            });
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| format!("Failed spawning LAN sync thread: {e}"))?;

    Ok(LanSyncHandle {
        bind_ip,
        port,
        pair_token,
        stop,
    })
}

fn handle_lan_sync_conn(stream: &mut TcpStream, expected_token: &str, blob: &[u8]) -> bool {
    let conn_deadline = Instant::now() + Duration::from_secs(5);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        if Instant::now() >= conn_deadline || raw.len() >= MAX_LAN_REQ_BYTES {
            return false;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let take = n.min(MAX_LAN_REQ_BYTES - raw.len());
                raw.extend_from_slice(&chunk[..take]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(ref e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => return false,
        }
    }
    if raw.is_empty() {
        return false;
    }
    let req_txt = String::from_utf8_lossy(&raw);
    let mut lines = req_txt.lines();
    let first = lines.next().unwrap_or("");
    let is_get = first.starts_with("GET /nihility-sync/vault.nih ");
    let mut got_token = None;
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("X-Nihility-Pair") {
                got_token = Some(v.trim());
            }
        }
    }
    let authed = got_token.is_some_and(|t| ct_eq(t.as_bytes(), expected_token.as_bytes()));
    if !is_get || !authed {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return false;
    }
    let hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        blob.len()
    );
    stream.write_all(hdr.as_bytes()).is_ok() && stream.write_all(blob).is_ok()
}

/// Pull encrypted ciphertext directly from a paired LAN/loopback Nihility peer and decrypt with Argon2id + AES-256-GCM.
pub fn sync_lan_peer_pull(
    peer_url: &str,
    pair_token: &str,
    vault_passphrase: &str,
) -> Result<(Vec<Bookmark>, Vec<VaultEntry>), String> {
    let mut url = validate_sync_url(peer_url, true)?;
    if url.path().is_empty() || url.path() == "/" {
        url.set_path("/nihility-sync/vault.nih");
    }
    let agent = build_sync_agent(true, true)?;
    let resp = agent
        .get(url.as_str())
        .header("X-Nihility-Pair", pair_token.trim())
        .call()
        .map_err(|e| format!("LAN sync pull failed: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("LAN peer rejected sync (HTTP {status})"));
    }
    let mut reader = resp.into_body().into_reader().take((MAX_SYNC_BYTES + 1) as u64);
    let mut blob = Vec::new();
    reader
        .read_to_end(&mut blob)
        .map_err(|e| format!("LAN sync read failed: {e}"))?;
    if blob.len() > MAX_SYNC_BYTES {
        return Err("LAN sync payload exceeds 16 MiB cap".to_string());
    }
    decrypt_vault_payload(vault_passphrase, &blob)
}

pub fn merge_synced_items(
    bookmarks: &mut Vec<Bookmark>,
    vault: &mut Vec<VaultEntry>,
    new_bms: Vec<Bookmark>,
    mut new_logins: Vec<VaultEntry>,
) -> (usize, usize) {
    let mut added_bm = 0usize;
    for bm in new_bms {
        if !bookmarks
            .iter()
            .any(|existing| existing.url == bm.url && existing.title == bm.title)
        {
            bookmarks.push(bm);
            added_bm += 1;
        }
    }
    let mut added_logins = 0usize;
    for mut entry in new_logins.drain(..) {
        if let Some(pos) = vault
            .iter()
            .position(|e| e.url == entry.url && e.username == entry.username)
        {
            if !entry.password.is_empty() && vault[pos].password != entry.password {
                vault[pos].wipe_secret();
                vault[pos] = entry;
                added_logins += 1;
            } else {
                entry.wipe_secret();
            }
        } else {
            vault.push(entry);
            added_logins += 1;
        }
    }
    (added_bm, added_logins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::importer::BrowserSource;

    #[test]
    fn lan_e2ee_sync_roundtrips_ciphertext_rejects_bad_token_and_blocks_ssrf() {
        assert!(validate_sync_url("http://169.254.169.254/latest", true).is_err());
        assert!(validate_sync_url("https://169.254.169.254/latest", true).is_err());
        assert!(validate_sync_url("https://[::ffff:169.254.169.254]/latest", true).is_err());
        assert!(validate_sync_url("http://8.8.8.8:8080/dav", true).is_err());
        assert!(validate_sync_url("http://192.168.1.20:8080/", true).is_ok());
        assert!(validate_sync_url("http://192.168.1.20/dav", false).is_err());
        assert!(validate_sync_url("http://example.com/dav", false).is_err());
        assert!(validate_sync_url("http://127.0.0.1:8080/dav", false).is_ok());

        let bms = vec![Bookmark {
            title: "Rust".to_string(),
            url: "https://www.rust-lang.org/".to_string(),
            folder: "Sync".to_string(),
            source: BrowserSource::Chrome,
        }];
        let logins = vec![VaultEntry {
            name: "GitHub".to_string(),
            url: "https://github.com/login".to_string(),
            username: "dev@example.com".to_string(),
            password: "correct-horse-battery-staple".to_string(),
            note: "sync-note".to_string(),
            source: BrowserSource::Bitwarden,
        }];

        let handle = start_lan_sync_host(true, "sync-pass-123!", &bms, &logins).unwrap();
        assert_eq!(handle.pair_token.len(), 32);
        let peer_url = format!("http://{}:{}", handle.bind_ip, handle.port);

        // Wrong pairing token fails with HTTP 403
        assert!(sync_lan_peer_pull(&peer_url, "wrongtoken", "sync-pass-123!").is_err());

        // Valid pairing token pulls and decrypts E2EE payload
        let (pulled_bm, mut pulled_logins) =
            sync_lan_peer_pull(&peer_url, &handle.pair_token, "sync-pass-123!").unwrap();
        assert_eq!(pulled_bm.len(), 1);
        assert_eq!(pulled_logins.len(), 1);
        assert_eq!(pulled_logins[0].password, "correct-horse-battery-staple");

        // Merge deduplicates
        let mut target_bm = Vec::new();
        let mut target_vault = Vec::new();
        let (ab, al) = merge_synced_items(&mut target_bm, &mut target_vault, pulled_bm, std::mem::take(&mut pulled_logins));
        assert_eq!((ab, al), (1, 1));
        for e in &mut target_vault {
            e.wipe_secret();
        }
        handle.stop();
    }

    #[test]
    fn sync_https_agent_does_not_panic_on_missing_tls_provider() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicBool::new(false));
        let accepted_bg = Arc::clone(&accepted);
        let server = std::thread::spawn(move || {
            if let Ok((_s, _)) = listener.accept() {
                accepted_bg.store(true, Ordering::SeqCst);
            }
        });

        let agent = build_sync_agent_with_env_proxy(true, false, false).unwrap();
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
