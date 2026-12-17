use crate::shield::{is_loopback_host, is_private_or_loopback_host};
use std::collections::HashMap;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use ureq::http::Uri;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use ureq::config::Config;
use ureq::Agent;

const MAX_DNS_CACHE_ENTRIES: usize = 256;
const MIN_DNS_TTL_SECS: u64 = 15;
const MAX_DNS_TTL_SECS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DohProvider {
    Quad9,
    Cloudflare,
    Mullvad,
    System,
}

impl DohProvider {
    pub fn label(self) -> &'static str {
        match self {
            DohProvider::Quad9 => "Quad9 DoH (9.9.9.9)",
            DohProvider::Cloudflare => "Cloudflare DoH (1.1.1.1)",
            DohProvider::Mullvad => "Mullvad DoH (194.242.2.2)",
            DohProvider::System => "System OS DNS",
        }
    }

    pub fn endpoint(self) -> Option<(&'static str, IpAddr)> {
        match self {
            DohProvider::Quad9 => Some((
                "https://dns.quad9.net/dns-query",
                IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9)),
            )),
            DohProvider::Cloudflare => Some((
                "https://cloudflare-dns.com/dns-query",
                IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            )),
            DohProvider::Mullvad => Some((
                "https://dns.mullvad.net/dns-query",
                IpAddr::V4(Ipv4Addr::new(194, 242, 2, 2)),
            )),
            DohProvider::System => None,
        }
    }

    pub fn cycle_next(self) -> Self {
        match self {
            DohProvider::Quad9 => DohProvider::Cloudflare,
            DohProvider::Cloudflare => DohProvider::Mullvad,
            DohProvider::Mullvad => DohProvider::System,
            DohProvider::System => DohProvider::Quad9,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyMode {
    Direct,
    Tor,
    #[allow(dead_code)]
    Socks5h(String),
}

impl ProxyMode {
    pub fn label(&self) -> String {
        match self {
            ProxyMode::Direct => "Direct (DoH Encrypted)".to_string(),
            ProxyMode::Tor => "Tor Daemon SOCKS5h (127.0.0.1:9050)".to_string(),
            ProxyMode::Socks5h(s) => format!("SOCKS5h Proxy ({s})"),
        }
    }

    pub fn socks_uri(&self) -> Option<String> {
        match self {
            ProxyMode::Direct => None,
            ProxyMode::Tor => Some("socks5h://127.0.0.1:9050".to_string()),
            ProxyMode::Socks5h(addr) => {
                let clean = addr.trim().trim_start_matches("socks5h://");
                Some(format!("socks5h://{clean}"))
            }
        }
    }

    pub fn host_port(&self) -> Option<(String, u16)> {
        match self {
            ProxyMode::Direct => None,
            ProxyMode::Tor => Some(("127.0.0.1".to_string(), 9050)),
            ProxyMode::Socks5h(addr) => {
                let clean = addr.trim().trim_start_matches("socks5h://");
                let (h, p_str) = clean.rsplit_once(':').unwrap_or((clean, "1080"));
                let p = p_str.parse::<u16>().unwrap_or(1080);
                Some((h.trim_matches(['[', ']']).to_string(), p))
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct NetPolicy {
    pub doh: DohProvider,
    pub proxy: ProxyMode,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self {
            doh: DohProvider::Cloudflare,
            proxy: ProxyMode::Direct,
        }
    }
}

#[derive(Clone)]
struct CachedDnsEntry {
    ips: Vec<IpAddr>,
    expires_at: Instant,
}

fn dns_cache() -> &'static Mutex<HashMap<(DohProvider, String), CachedDnsEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<(DohProvider, String), CachedDnsEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn active_net_policy_lock() -> &'static Mutex<NetPolicy> {
    static POLICY: OnceLock<Mutex<NetPolicy>> = OnceLock::new();
    POLICY.get_or_init(|| Mutex::new(NetPolicy::default()))
}

pub fn get_net_policy() -> NetPolicy {
    active_net_policy_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn set_net_policy(next: NetPolicy) {
    if let Ok(mut g) = active_net_policy_lock().lock() {
        *g = next;
    }
}

pub fn clear_doh_cache() {
    if let Ok(mut guard) = dns_cache().lock() {
        guard.clear();
    }
}

/// Encode an RFC 1035 / RFC 8484 DNS query packet for `host` and `qtype` (1=A, 28=AAAA).
pub fn encode_dns_query(host: &str, qtype: u16) -> Result<Vec<u8>, String> {
    let clean = host.trim_end_matches('.');
    if clean.is_empty() || clean.len() > 253 {
        return Err("Invalid DNS hostname length".to_string());
    }
    let mut pkt = Vec::with_capacity(32 + clean.len());
    pkt.extend_from_slice(&[0x13, 0x37]); // ID
    pkt.extend_from_slice(&[0x01, 0x00]); // RD=1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    for label in clean.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err("Invalid DNS label length".to_string());
        }
        pkt.push(bytes.len() as u8);
        pkt.extend_from_slice(bytes);
    }
    pkt.push(0); // Root label
    pkt.extend_from_slice(&qtype.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS IN
    Ok(pkt)
}

fn skip_dns_name(pkt: &[u8], mut off: usize) -> Option<usize> {
    let mut steps = 0usize;
    while off < pkt.len() && steps < 64 {
        steps += 1;
        let len = pkt[off];
        if (len & 0xC0) == 0xC0 {
            return (off + 2 <= pkt.len()).then_some(off + 2);
        }
        if len == 0 {
            return Some(off + 1);
        }
        off = off.checked_add(1 + (len as usize))?;
    }
    None
}

/// Parse A and AAAA answer records and minimum TTL from an RFC 1035 DNS wire response.
pub fn parse_dns_response(pkt: &[u8]) -> Result<(Vec<IpAddr>, u64), String> {
    if pkt.len() < 12 {
        return Err("Truncated DNS response header".to_string());
    }
    let rcode = pkt[3] & 0x0F;
    if rcode != 0 {
        return Err(format!("DNS response error code RCODE={rcode}"));
    }
    let qd_count = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let an_count = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    let mut off = 12usize;
    for _ in 0..qd_count.min(8) {
        off = skip_dns_name(pkt, off).ok_or_else(|| "Malformed DNS question".to_string())?;
        if off + 4 > pkt.len() {
            return Err("Truncated DNS question section".to_string());
        }
        off += 4;
    }
    let mut ips = Vec::new();
    let mut min_ttl = MAX_DNS_TTL_SECS;
    for _ in 0..an_count.min(32) {
        off = skip_dns_name(pkt, off).ok_or_else(|| "Malformed DNS answer name".to_string())?;
        if off + 10 > pkt.len() {
            break;
        }
        let rtype = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let rclass = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]);
        let ttl = u32::from_be_bytes([pkt[off + 4], pkt[off + 5], pkt[off + 6], pkt[off + 7]]) as u64;
        let rdlen = u16::from_be_bytes([pkt[off + 8], pkt[off + 9]]) as usize;
        off += 10;
        if off + rdlen > pkt.len() {
            break;
        }
        let rdata = &pkt[off..off + rdlen];
        off += rdlen;
        if rclass != 1 {
            continue;
        }
        if rtype == 1 && rdata.len() == 4 {
            min_ttl = min_ttl.min(ttl.clamp(MIN_DNS_TTL_SECS, MAX_DNS_TTL_SECS));
            ips.push(IpAddr::V4(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3])));
        } else if rtype == 28 && rdata.len() == 16 {
            min_ttl = min_ttl.min(ttl.clamp(MIN_DNS_TTL_SECS, MAX_DNS_TTL_SECS));
            let mut b = [0u8; 16];
            b.copy_from_slice(rdata);
            ips.push(IpAddr::V6(Ipv6Addr::from(b)));
        }
    }
    if ips.is_empty() {
        return Err("No A/AAAA records in DNS response".to_string());
    }
    Ok((ips, min_ttl))
}

#[derive(Debug)]
struct BootstrapIpResolver(IpAddr);

impl Resolver for BootstrapIpResolver {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let port = uri.port_u16().unwrap_or(443);
        let mut addrs = DefaultResolver::default().empty();
        addrs.push(SocketAddr::new(self.0, port));
        Ok(addrs)
    }
}

fn build_doh_agent(bootstrap_ip: IpAddr) -> Agent {
    build_doh_agent_with_env_proxy(bootstrap_ip, true)
}

fn build_doh_agent_with_env_proxy(bootstrap_ip: IpAddr, use_env_proxy: bool) -> Agent {
    let builder = Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        .http_status_as_error(false);
    let builder = if use_env_proxy {
        builder
    } else {
        builder.proxy(None)
    };
    #[cfg(target_os = "windows")]
    let builder = builder.tls_config(
        ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build(),
    );
    let cfg = builder.build();
    Agent::with_parts(cfg, DefaultConnector::default(), BootstrapIpResolver(bootstrap_ip))
}

fn query_doh_wire(provider: DohProvider, host: &str, qtype: u16) -> Result<(Vec<IpAddr>, u64), String> {
    let Some((endpoint_url, bootstrap_ip)) = provider.endpoint() else {
        return Err("System DNS active".to_string());
    };
    let wire_req = encode_dns_query(host, qtype)?;
    // Prefer multiplexed HTTP/2 (RFC 8484 Section 5.2, required by Quad9) before HTTP/1.1 fallback.
    if let Ok((status, h2_body)) = crate::transport::fetch_doh_h2(bootstrap_ip, endpoint_url, &wire_req) {
        if status == 200 {
            return parse_dns_response(&h2_body);
        }
    }
    let agent = build_doh_agent(bootstrap_ip);
    let resp = agent
        .post(endpoint_url)
        .header("Accept", "application/dns-message")
        .header("Content-Type", "application/dns-message")
        .send(&wire_req[..])
        .map_err(|e| format!("DoH HTTP error: {e}"))?;
    if resp.status().as_u16() != 200 {
        return Err(format!("DoH HTTP status {}", resp.status().as_u16()));
    }
    let mut wire_resp = Vec::new();
    resp.into_body()
        .into_reader()
        .take(16 * 1024)
        .read_to_end(&mut wire_resp)
        .map_err(|e| format!("DoH body read error: {e}"))?;
    parse_dns_response(&wire_resp)
}

/// Resolve `host` using the configured DoH provider (with bootstrap pinning & RAM TTL cache),
/// falling back to OS DNS only if DoH endpoint is unreachable, and rejecting private IPs unless `allow_private`.
pub fn resolve_ips_checked(
    provider: DohProvider,
    host: &str,
    port: u16,
    allow_private: bool,
) -> Result<Vec<IpAddr>, String> {
    let clean = host.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = clean.parse::<IpAddr>() {
        if !allow_private && is_private_or_loopback_host(Some(clean)) {
            return Err(format!("Blocked literal private/loopback IP {ip}"));
        }
        return Ok(vec![ip]);
    }
    if is_loopback_host(Some(clean)) {
        if !allow_private {
            return Err("Blocked loopback hostname on public origin".to_string());
        }
        return Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    }
    if !allow_private && is_private_or_loopback_host(Some(clean)) {
        return Err(format!("Blocked restricted internal/mDNS domain {clean}"));
    }

    let cache_key = (provider, clean.to_ascii_lowercase());
    if let Ok(guard) = dns_cache().lock() {
        if let Some(entry) = guard.get(&cache_key) {
            if Instant::now() < entry.expires_at {
                let valid: Vec<IpAddr> = entry
                    .ips
                    .iter()
                    .copied()
                    .filter(|ip| allow_private || !is_private_or_loopback_host(Some(&ip.to_string())))
                    .collect();
                if !valid.is_empty() {
                    return Ok(valid);
                }
            }
        }
    }

    let (raw_ips, ttl) = if provider != DohProvider::System {
        // Fail closed when encrypted DoH is active: never leak DNS queries over plaintext OS DNS.
        if let Ok((ips, ttl)) = query_doh_wire(provider, clean, 1) {
            (ips, ttl)
        } else {
            query_doh_wire(provider, clean, 28)?
        }
    } else {
        let os_addrs: Vec<SocketAddr> = (clean, port)
            .to_socket_addrs()
            .map_err(|e| format!("DNS resolution failed for {clean}: {e}"))?
            .collect();
        let ips: Vec<IpAddr> = os_addrs.into_iter().map(|sa| sa.ip()).collect();
        (ips, MIN_DNS_TTL_SECS)
    };

    let filtered: Vec<IpAddr> = raw_ips
        .iter()
        .copied()
        .filter(|ip| allow_private || !is_private_or_loopback_host(Some(&ip.to_string())))
        .collect();
    if filtered.is_empty() {
        return Err(format!(
            "DNS resolved {clean} exclusively to blocked/private addresses"
        ));
    }
    if let Ok(mut guard) = dns_cache().lock() {
        if guard.len() >= MAX_DNS_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(
            cache_key,
            CachedDnsEntry {
                ips: raw_ips,
                expires_at: Instant::now() + Duration::from_secs(ttl),
            },
        );
    }
    Ok(filtered)
}

#[derive(Debug)]
pub struct PinningDohResolver {
    pub provider: DohProvider,
    pub allow_private: bool,
}

impl PinningDohResolver {
    pub fn new(provider: DohProvider, allow_private: bool) -> Self {
        Self {
            provider,
            allow_private,
        }
    }
}

impl Resolver for PinningDohResolver {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let Some(host) = uri.host() else {
            return Err(ureq::Error::HostNotFound);
        };
        let port = uri.port_u16().unwrap_or_else(|| {
            if uri.scheme_str() == Some("http") {
                80
            } else {
                443
            }
        });
        let ips = resolve_ips_checked(self.provider, host, port, self.allow_private)
            .map_err(|_| ureq::Error::HostNotFound)?;
        let mut addrs = DefaultResolver::default().empty();
        for ip in ips {
            if addrs.len() < 16 {
                addrs.push(SocketAddr::new(ip, port));
            }
        }
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addrs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_parses_rfc8484_dns_a_and_aaaa_answers() {
        let q = encode_dns_query("example.com", 1).unwrap();
        assert_eq!(&q[2..6], &[0x01, 0x00, 0x00, 0x01]);
        assert!(q.ends_with(&[0, 0, 1, 0, 1]));

        // Construct valid DNS response matching `q` with A (93.184.216.34) answer.
        let mut resp = q.clone();
        resp[2] = 0x81;
        resp[3] = 0x80;
        resp[6] = 0x00;
        resp[7] = 0x01; // ANCOUNT=1
        resp.extend_from_slice(&[0xC0, 0x0C]); // Name pointer
        resp.extend_from_slice(&1u16.to_be_bytes()); // A
        resp.extend_from_slice(&1u16.to_be_bytes()); // IN
        resp.extend_from_slice(&120u32.to_be_bytes()); // TTL
        resp.extend_from_slice(&4u16.to_be_bytes()); // RDLEN
        resp.extend_from_slice(&[93, 184, 216, 34]);
        let (ips, ttl) = parse_dns_response(&resp).unwrap();
        assert_eq!(ttl, 120);
        assert_eq!(ips, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);
    }

    #[test]
    fn blocks_local_internal_and_private_ips_on_public_origin() {
        assert!(resolve_ips_checked(DohProvider::Quad9, "nas.local", 443, false).is_err());
        assert!(resolve_ips_checked(DohProvider::Quad9, "metadata.internal", 443, false).is_err());
        assert!(resolve_ips_checked(DohProvider::Quad9, "127.0.0.1", 443, false).is_err());
        assert!(resolve_ips_checked(DohProvider::Quad9, "127.0.0.1", 443, true).is_ok());

        let socks = ProxyMode::Socks5h("127.0.0.1:1080".to_string());
        assert_eq!(socks.socks_uri().as_deref(), Some("socks5h://127.0.0.1:1080"));
        assert_eq!(socks.host_port(), Some(("127.0.0.1".to_string(), 1080)));
    }

    #[test]
    fn doh_https_agent_does_not_panic_on_missing_tls_provider() {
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

        let agent = build_doh_agent_with_env_proxy(IpAddr::V4(Ipv4Addr::LOCALHOST), false);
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
