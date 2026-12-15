use crate::doh::{get_net_policy, resolve_ips_checked};
use crate::shield::{
    is_loopback_host, is_private_or_loopback_host, BlockReason, ShieldPolicy, ShieldState,
};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{client_tls_with_config, Message};
use url::Url;

pub const MAX_WEBSOCKETS_PER_TAB: usize = 4;
pub const MAX_WS_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_WS_QUEUED_EVENTS: usize = 256;

#[derive(Debug, Clone)]
pub enum WsCommand {
    SendText(String),
    Close(u16, String),
}

#[derive(Debug, Clone)]
pub enum WsEvent {
    Open,
    Message(String),
    Error(String),
    Close(u16, String),
}

pub struct WsHandle {
    pub id: i32,
    pub cmd_tx: mpsc::Sender<WsCommand>,
    pub event_rx: mpsc::Receiver<WsEvent>,
}

/// Validate WebSocket URL against Shield policy, TLS requirement, and public->private SSRF rules.
pub fn validate_ws_url(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
) -> Result<(), BlockReason> {
    if !target_url.username().is_empty() || target_url.password().is_some() {
        return Err(BlockReason::UnsafeOriginTransition(
            "WebSocket URL with userinfo rejected".to_string(),
        ));
    }
    let allow_loopback = is_loopback_host(target_url.host_str());
    let equiv_scheme = match target_url.scheme() {
        "wss" => "https",
        "ws" if allow_loopback => "http",
        "ws" => {
            return Err(BlockReason::InsecureHttp);
        }
        other => return Err(BlockReason::UnsupportedScheme(other.to_string())),
    };

    let base_allows_private = matches!(base_url.scheme(), "http" | "https")
        && is_loopback_host(base_url.host_str());
    if !base_allows_private && is_private_or_loopback_host(target_url.host_str()) {
        return Err(BlockReason::UnsafeOriginTransition(
            "public or file origin cannot open private/loopback WebSocket".to_string(),
        ));
    }

    let mut check_url = target_url.clone();
    if check_url.set_scheme(equiv_scheme).is_err() {
        return Err(BlockReason::UnsafeOriginTransition(
            "Invalid WebSocket URL scheme".to_string(),
        ));
    }
    let checker = ShieldState {
        policy: policy.clone(),
        ..Default::default()
    };
    checker.check_url_with_loopback(&check_url, allow_loopback)
}

fn resolve_checked_ws_addr(target_url: &Url, origin_is_private: bool) -> Result<SocketAddr, String> {
    let raw_host = target_url
        .host_str()
        .ok_or_else(|| "WebSocket URL missing host".to_string())?;
    let host = raw_host.trim_matches(['[', ']']);
    let port = target_url
        .port_or_known_default()
        .ok_or_else(|| "WebSocket URL missing port".to_string())?;
    if !origin_is_private && is_private_or_loopback_host(Some(host)) {
        return Err(format!("Blocked WebSocket connection to internal/private host {host}"));
    }
    let policy = get_net_policy();
    let ips = resolve_ips_checked(policy.doh, host, port, origin_is_private)?;
    ips.into_iter()
        .next()
        .map(|ip| SocketAddr::new(ip, port))
        .ok_or_else(|| format!("No socket addresses resolved for {host}"))
}

fn dial_socks5h_ws_tunnel(
    proxy_host: &str,
    proxy_port: u16,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    let proxy_addrs: Vec<SocketAddr> = (proxy_host, proxy_port)
        .to_socket_addrs()
        .map_err(|e| format!("SOCKS5 proxy lookup failed: {e}"))?
        .collect();
    let proxy_sa = proxy_addrs
        .into_iter()
        .next()
        .ok_or_else(|| "SOCKS5 proxy resolved to zero addresses".to_string())?;
    let mut stream = TcpStream::connect_timeout(&proxy_sa, Duration::from_secs(8))
        .map_err(|e| format!("SOCKS5 proxy connect failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(8)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    stream
        .write_all(&[0x05, 0x01, 0x00])
        .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
    let mut greet_resp = [0u8; 2];
    stream
        .read_exact(&mut greet_resp)
        .map_err(|e| format!("SOCKS5 greeting read failed: {e}"))?;
    if greet_resp != [0x05, 0x00] {
        return Err("SOCKS5 proxy rejected no-auth method".to_string());
    }

    let host_bytes = target_host.as_bytes();
    if host_bytes.is_empty() || host_bytes.len() > 255 {
        return Err("SOCKS5 target host invalid length".to_string());
    }
    let mut req = Vec::with_capacity(7 + host_bytes.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    req.extend_from_slice(host_bytes);
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .map_err(|e| format!("SOCKS5 connect write failed: {e}"))?;

    let mut hdr = [0u8; 4];
    stream
        .read_exact(&mut hdr)
        .map_err(|e| format!("SOCKS5 connect reply failed: {e}"))?;
    if hdr[0] != 0x05 || hdr[1] != 0x00 {
        return Err(format!("SOCKS5 connect rejected with status {}", hdr[1]));
    }
    match hdr[3] {
        0x01 => {
            let mut rest = [0u8; 6];
            stream.read_exact(&mut rest).map_err(|e| format!("SOCKS5 v4 drain: {e}"))?;
        }
        0x04 => {
            let mut rest = [0u8; 18];
            stream.read_exact(&mut rest).map_err(|e| format!("SOCKS5 v6 drain: {e}"))?;
        }
        0x03 => {
            let mut len_b = [0u8; 1];
            stream.read_exact(&mut len_b).map_err(|e| format!("SOCKS5 dom len: {e}"))?;
            let mut rest = vec![0u8; len_b[0] as usize + 2];
            stream.read_exact(&mut rest).map_err(|e| format!("SOCKS5 dom drain: {e}"))?;
        }
        other => return Err(format!("Unknown SOCKS5 atyp {other}")),
    }
    Ok(stream)
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// Spawn a bounded background WebSocket client worker for an already-validated URL.
pub fn spawn_ws_worker(id: i32, base_url: Url, target_url: Url) -> WsHandle {
    let (cmd_tx, cmd_rx) = mpsc::channel::<WsCommand>();
    let (event_tx, event_rx) = mpsc::sync_channel::<WsEvent>(MAX_WS_QUEUED_EVENTS);
    let origin_is_private = matches!(base_url.scheme(), "http" | "https")
        && is_loopback_host(base_url.host_str());
    let origin_hdr = base_url.origin().ascii_serialization();
    let worker_url = target_url.clone();

    std::thread::spawn(move || {
        let net_policy = get_net_policy();
        let stream_res = if let Some((proxy_host, proxy_port)) = net_policy.proxy.host_port() {
            let raw_host = worker_url.host_str().unwrap_or("").trim_matches(['[', ']']);
            let port = worker_url.port_or_known_default().unwrap_or(443);
            if !origin_is_private && (is_private_or_loopback_host(Some(raw_host)) || raw_host.parse::<IpAddr>().is_ok_and(|ip| is_private_or_loopback_host(Some(&ip.to_string())))) {
                Err(format!(
                    "Blocked SOCKS5h WebSocket to internal/private target {raw_host}"
                ))
            } else {
                dial_socks5h_ws_tunnel(&proxy_host, proxy_port, raw_host, port)
            }
        } else {
            resolve_checked_ws_addr(&worker_url, origin_is_private).and_then(|addr| {
                TcpStream::connect_timeout(&addr, Duration::from_secs(8))
                    .map_err(|e| format!("WebSocket TCP connect failed: {e}"))
            })
        };

        let stream = match stream_res {
            Ok(s) => s,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(e));
                let _ = event_tx.send(WsEvent::Close(1006, "Connect/DNS check failed".to_string()));
                return;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(25)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

        let mut req = match worker_url.as_str().into_client_request() {
            Ok(r) => r,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(format!("Invalid WS handshake: {e}")));
                let _ = event_tx.send(WsEvent::Close(1006, "Bad request".to_string()));
                return;
            }
        };
        if let Ok(val) = HeaderValue::from_str(&origin_hdr) {
            req.headers_mut().insert("origin", val);
        }
        req.headers_mut()
            .insert("user-agent", HeaderValue::from_static("Nihility/3.0 (Private; Rust)"));

        let cfg = WebSocketConfig {
            max_message_size: Some(MAX_WS_MESSAGE_BYTES),
            max_frame_size: Some(MAX_WS_MESSAGE_BYTES),
            ..Default::default()
        };

        let (mut socket, _) = match client_tls_with_config(req, stream, Some(cfg), None) {
            Ok(pair) => pair,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(format!("WebSocket TLS/handshake failed: {e}")));
                let _ = event_tx.send(WsEvent::Close(1006, "Handshake failed".to_string()));
                return;
            }
        };

        if event_tx.send(WsEvent::Open).is_err() {
            return;
        }

        loop {
            loop {
                match cmd_rx.try_recv() {
                    Ok(WsCommand::SendText(txt)) => {
                        if txt.len() <= MAX_WS_MESSAGE_BYTES
                            && socket.send(Message::Text(txt)).is_err()
                        {
                            let _ = event_tx.send(WsEvent::Error("WebSocket send failed".to_string()));
                            let _ = event_tx.send(WsEvent::Close(1006, "Send error".to_string()));
                            return;
                        }
                    }
                    Ok(WsCommand::Close(code, reason)) => {
                        let safe_reason = truncate_utf8_bytes(&reason, 123);
                        let _ = socket.close(Some(tungstenite::protocol::CloseFrame {
                            code: tungstenite::protocol::frame::coding::CloseCode::from(code),
                            reason: safe_reason.clone().into(),
                        }));
                        let _ = event_tx.send(WsEvent::Close(code, safe_reason));
                        return;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let _ = socket.close(None);
                        return;
                    }
                }
            }

            match socket.read() {
                Ok(Message::Text(txt)) => {
                    if txt.len() <= MAX_WS_MESSAGE_BYTES
                        && event_tx.send(WsEvent::Message(txt.to_string())).is_err()
                    {
                        return;
                    }
                }
                Ok(Message::Binary(bin)) => {
                    if bin.len() <= MAX_WS_MESSAGE_BYTES
                        && event_tx
                            .send(WsEvent::Message(String::from_utf8_lossy(&bin).into_owned()))
                            .is_err()
                    {
                        return;
                    }
                }
                Ok(Message::Close(frame)) => {
                    let (code, reason) = frame
                        .map(|f| (u16::from(f.code), f.reason.to_string()))
                        .unwrap_or((1000, String::new()));
                    let _ = event_tx.send(WsEvent::Close(code, reason));
                    return;
                }
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref err))
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => {
                    let _ = event_tx.send(WsEvent::Error(format!("WebSocket closed: {e}")));
                    let _ = event_tx.send(WsEvent::Close(1006, "Connection lost".to_string()));
                    return;
                }
            }
        }
    });

    WsHandle {
        id,
        cmd_tx,
        event_rx,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_gate_blocks_insecure_trackers_and_ssrf() {
        let policy = ShieldPolicy::default();
        let page = Url::parse("https://discord.com/app").unwrap();

        assert!(matches!(
            validate_ws_url(&page, &Url::parse("ws://gateway.discord.gg/").unwrap(), &policy),
            Err(BlockReason::InsecureHttp)
        ));
        assert!(matches!(
            validate_ws_url(&page, &Url::parse("wss://doubleclick.net/ws").unwrap(), &policy),
            Err(BlockReason::AdOrTracker(_))
        ));
        assert!(matches!(
            validate_ws_url(&page, &Url::parse("wss://127.0.0.1:9000/ws").unwrap(), &policy),
            Err(BlockReason::UnsafeOriginTransition(_))
        ));
        assert!(validate_ws_url(
            &page,
            &Url::parse("wss://gateway.discord.gg/?v=10&encoding=json").unwrap(),
            &policy
        )
        .is_ok());
        assert!(validate_ws_url(
            &Url::parse("http://localhost:3000/").unwrap(),
            &Url::parse("ws://127.0.0.1:3000/hmr").unwrap(),
            &policy
        )
        .is_ok());
    }

    #[test]
    fn dns_ip_check_rejects_private_resolved_targets_from_public_origins() {
        let local = Url::parse("wss://127.0.0.1:443/").unwrap();
        assert!(resolve_checked_ws_addr(&local, false).is_err());
        assert!(resolve_checked_ws_addr(&local, true).is_ok());
    }
}
