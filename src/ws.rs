use crate::shield::{
    is_loopback_host, is_private_or_loopback_host, BlockReason, ShieldPolicy, ShieldState,
};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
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
    pub url: Url,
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

    let base_is_public_web = matches!(base_url.scheme(), "http" | "https")
        && !is_private_or_loopback_host(base_url.host_str());
    if base_is_public_web && is_private_or_loopback_host(target_url.host_str()) {
        return Err(BlockReason::UnsafeOriginTransition(
            "public origin cannot open private/loopback WebSocket".to_string(),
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
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?
        .collect();
    if !origin_is_private {
        for addr in &addrs {
            if is_private_or_loopback_host(Some(&addr.ip().to_string())) {
                return Err(format!(
                    "Blocked WebSocket connection to resolved private/loopback address {}",
                    addr.ip()
                ));
            }
        }
    }
    addrs
        .into_iter()
        .next()
        .ok_or_else(|| format!("No socket addresses resolved for {host}"))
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
    let origin_is_private = !matches!(base_url.scheme(), "http" | "https")
        || is_private_or_loopback_host(base_url.host_str());
    let origin_hdr = base_url.origin().ascii_serialization();
    let worker_url = target_url.clone();

    std::thread::spawn(move || {
        let addr = match resolve_checked_ws_addr(&worker_url, origin_is_private) {
            Ok(a) => a,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(e));
                let _ = event_tx.send(WsEvent::Close(1006, "DNS/SSRF check failed".to_string()));
                return;
            }
        };

        let stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(8)) {
            Ok(s) => s,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(format!("WebSocket TCP connect failed: {e}")));
                let _ = event_tx.send(WsEvent::Close(1006, "Connect failed".to_string()));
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
            .insert("user-agent", HeaderValue::from_static("Nihility/0.10 (Private; Rust)"));

        let mut cfg = WebSocketConfig::default();
        cfg.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
        cfg.max_frame_size = Some(MAX_WS_MESSAGE_BYTES);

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
                            && socket.send(Message::Text(txt.into())).is_err()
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
        url: target_url,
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
