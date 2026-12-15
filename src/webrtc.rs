use crate::doh::{get_net_policy, resolve_ips_checked};
use crate::drivers::{capture_video_frame, CapturePromptKind, H264EncoderSession};
use crate::media::LiveVideoDecoder;
use crate::paint::RgbaSprite;
use crate::shield::is_private_or_loopback_host;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus_decoder::OpusDecoder;
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};
use rusty_opus::{Application, OpusEncoder};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::ChannelId;
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::Receive;
use str0m::{Candidate, Event, Input, Output, Rtc};
use url::Url;

pub const MAX_RTC_PEERS: usize = 4;
pub const MAX_DATA_CHANNELS: usize = 16;
pub const MAX_DC_MSG_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicPermissionState {
    Idle,
    PromptPending(String),
    Granted(String),
    Denied(String),
}

#[derive(Debug, Clone)]
pub enum RtcJsEvent {
    ChannelOpen {
        peer_id: i32,
        channel_id: i32,
        label: String,
    },
    ChannelMessage {
        peer_id: i32,
        channel_id: i32,
        data: String,
    },
    ConnectionState {
        peer_id: i32,
        state: &'static str,
    },
    IceCandidate {
        peer_id: i32,
        candidate: String,
    },
    VideoFrame {
        peer_id: i32,
        sprite: Arc<RgbaSprite>,
    },
}

/// Downmix interleaved `channels` PCM samples and linearly resample `src_rate -> 48_000 Hz` mono.
pub fn resample_to_48k_mono(input: &[f32], src_rate: u32, channels: u16) -> Vec<f32> {
    let ch = (channels as usize).max(1);
    let src_frames = input.len() / ch;
    if src_frames == 0 || src_rate == 0 {
        return Vec::new();
    }
    let mut mono = Vec::with_capacity(src_frames);
    for frame in input.chunks_exact(ch) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push((sum / ch as f32).clamp(-1.0, 1.0));
    }
    if src_rate == 48_000 {
        return mono;
    }
    let dst_frames = ((src_frames as u64).saturating_mul(48_000) / (src_rate as u64)).max(1) as usize;
    let mut out = Vec::with_capacity(dst_frames);
    for i in 0..dst_frames {
        let src_pos = (i as f64) * (src_rate as f64) / 48_000.0;
        let idx = (src_pos.floor() as usize).min(mono.len() - 1);
        let next = (idx + 1).min(mono.len() - 1);
        let frac = (src_pos - idx as f64) as f32;
        out.push(mono[idx] * (1.0 - frac) + mono[next] * frac);
    }
    out
}

pub struct MicCaptureHandle {
    _stream: Option<cpal::Stream>,
    encoded_queue: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl MicCaptureHandle {
    pub fn start_or_silent() -> Self {
        let encoded_queue: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let stream = Self::try_start_cpal(&encoded_queue);
        Self {
            _stream: stream,
            encoded_queue,
        }
    }

    fn try_start_cpal(queue: &Arc<Mutex<Vec<Vec<u8>>>>) -> Option<cpal::Stream> {
        let host = cpal::default_host();
        let device = host.default_input_device()?;
        let default_cfg = device.default_input_config().ok();
        let src_rate = default_cfg
            .as_ref()
            .map(|c| c.sample_rate().0)
            .unwrap_or(48_000)
            .clamp(8_000, 192_000);
        let src_channels = default_cfg
            .as_ref()
            .map(|c| c.channels())
            .unwrap_or(1)
            .clamp(1, 8);
        let config = cpal::StreamConfig {
            channels: src_channels,
            sample_rate: cpal::SampleRate(src_rate),
            buffer_size: cpal::BufferSize::Default,
        };
        let mut enc = OpusEncoder::new(48_000, 1, Application::Voip).ok()?;
        enc.bitrate_bps = 32_000;
        let enc_arc = Arc::new(Mutex::new(enc));
        let q = Arc::clone(queue);
        let mut pcm_acc: Vec<f32> = Vec::with_capacity(960);

        let stream = device
            .build_input_stream(
                &config,
                move |samples: &[f32], _| {
                    let mono_48k = resample_to_48k_mono(samples, src_rate, src_channels);
                    pcm_acc.extend_from_slice(&mono_48k);
                    while pcm_acc.len() >= 960 {
                        let frame: Vec<f32> = pcm_acc.drain(..960).collect();
                        let mut pkt = [0u8; 1500];
                        if let Ok(mut encoder) = enc_arc.lock() {
                            if let Ok(n) = encoder.encode(&frame, 960, &mut pkt) {
                                if let Ok(mut out_q) = q.lock() {
                                    if out_q.len() < 64 {
                                        out_q.push(pkt[..n].to_vec());
                                    }
                                }
                            }
                        }
                    }
                },
                |_err| {},
                None,
            )
            .ok()?;
        if stream.play().is_err() {
            return None;
        }
        Some(stream)
    }

    pub fn drain_encoded_frames(&self) -> Vec<Vec<u8>> {
        self.encoded_queue
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }
}

struct AudioPlayback {
    _stream: OutputStream,
    _handle: OutputStreamHandle,
    sink: Sink,
    decoder: OpusDecoder,
}

impl AudioPlayback {
    fn try_new() -> Option<Self> {
        let (stream, handle) = OutputStream::try_default().ok()?;
        let sink = Sink::try_new(&handle).ok()?;
        let decoder = OpusDecoder::new(48_000, 2).ok()?;
        Some(Self {
            _stream: stream,
            _handle: handle,
            sink,
            decoder,
        })
    }

    fn push_opus_packet(&mut self, pkt: &[u8]) {
        if self.sink.len() >= 64 {
            return;
        }
        let mut pcm = vec![0i16; 5760 * 2];
        if let Ok(samples_per_ch) = self.decoder.decode(pkt, &mut pcm, false) {
            let total = samples_per_ch.saturating_mul(2).min(pcm.len());
            if total > 0 {
                let floats: Vec<f32> = pcm[..total]
                    .iter()
                    .map(|&s| s as f32 / 32768.0)
                    .collect();
                self.sink
                    .append(SamplesBuffer::new(2, 48_000, floats));
            }
        }
    }
}

fn probe_local_interface_ip() -> Option<IpAddr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("198.51.100.1:443").ok()?;
    let addr = probe.local_addr().ok()?;
    (!addr.ip().is_unspecified()).then_some(addr.ip())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IceScheme {
    Stun,
    Stuns,
    Turn,
    Turns,
}

pub fn validate_ice_server_url(origin: &Url, raw: &str) -> Result<(IceScheme, String, u16), String> {
    let trimmed = raw.trim();
    let (scheme, default_port, rest) = if let Some(r) = trimmed.strip_prefix("stun:") {
        (IceScheme::Stun, 3478u16, r)
    } else if let Some(r) = trimmed.strip_prefix("stuns:") {
        (IceScheme::Stuns, 5349u16, r)
    } else if let Some(r) = trimmed.strip_prefix("turn:") {
        (IceScheme::Turn, 3478u16, r)
    } else if let Some(r) = trimmed.strip_prefix("turns:") {
        (IceScheme::Turns, 5349u16, r)
    } else {
        return Err(format!("Unsupported ICE server scheme: {trimmed}"));
    };
    let host_port = rest.split(['?', ';']).next().unwrap_or(rest).trim();
    let (host, port) = if host_port.starts_with('[') {
        let Some((h, suffix)) = host_port
            .strip_prefix('[')
            .and_then(|s| s.split_once(']'))
        else {
            return Err("Invalid IPv6 bracketed ICE server host".to_string());
        };
        let p = if suffix.is_empty() {
            default_port
        } else if let Some(p_str) = suffix.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| "Invalid IPv6 ICE server port".to_string())?
        } else {
            return Err("Invalid trailing suffix after IPv6 ICE host".to_string());
        };
        (h.to_string(), p)
    } else if let Some((h, p_str)) = host_port.rsplit_once(':') {
        let p = p_str.parse::<u16>().map_err(|_| "Invalid ICE server port".to_string())?;
        (h.to_string(), p)
    } else {
        (host_port.to_string(), default_port)
    };
    if host.is_empty() || host.len() > 253 {
        return Err("Empty or oversized ICE server hostname".to_string());
    }
    if port < 1024 {
        return Err("ICE server port must be >= 1024".to_string());
    }
    let origin_local = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
    if !origin_local && is_private_or_loopback_host(Some(&host)) {
        return Err("Blocked private/loopback ICE server for public origin".to_string());
    }
    Ok((scheme, host, port))
}

fn decode_stun_xor_addr(attr_val: &[u8], tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if attr_val.len() < 4 {
        return None;
    }
    let family = attr_val[1];
    let xport = u16::from_be_bytes([attr_val[2], attr_val[3]]) ^ 0x2112;
    if family == 0x01 && attr_val.len() >= 8 {
        let raw_ip = u32::from_be_bytes([attr_val[4], attr_val[5], attr_val[6], attr_val[7]]) ^ 0x2112_A442;
        return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(raw_ip)), xport));
    }
    if family == 0x02 && attr_val.len() >= 20 {
        let mut mask = [0u8; 16];
        mask[0..4].copy_from_slice(&0x2112_A442u32.to_be_bytes());
        mask[4..16].copy_from_slice(tx_id);
        let mut ip_bytes = [0u8; 16];
        for i in 0..16 {
            ip_bytes[i] = attr_val[4 + i] ^ mask[i];
        }
        return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
    }
    None
}

fn encode_stun_xor_addr(addr: SocketAddr, tx_id: &[u8; 12]) -> Vec<u8> {
    let mut val = Vec::new();
    val.push(0);
    let xport = addr.port() ^ 0x2112;
    match addr.ip() {
        IpAddr::V4(v4) => {
            val.push(0x01);
            val.extend_from_slice(&xport.to_be_bytes());
            let xip = u32::from_be_bytes(v4.octets()) ^ 0x2112_A442;
            val.extend_from_slice(&xip.to_be_bytes());
        }
        IpAddr::V6(v6) => {
            val.push(0x02);
            val.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[0..4].copy_from_slice(&0x2112_A442u32.to_be_bytes());
            mask[4..16].copy_from_slice(tx_id);
            let octets = v6.octets();
            for i in 0..16 {
                val.push(octets[i] ^ mask[i]);
            }
        }
    }
    val
}

pub fn build_turn_allocate_request(tx_id: &[u8; 12]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(28);
    pkt.extend_from_slice(&0x0003u16.to_be_bytes()); // Allocate Request
    pkt.extend_from_slice(&8u16.to_be_bytes()); // Attribute length (header 4 + value 4)
    pkt.extend_from_slice(&0x2112_A442u32.to_be_bytes());
    pkt.extend_from_slice(tx_id);
    pkt.extend_from_slice(&0x0019u16.to_be_bytes()); // REQUESTED-TRANSPORT
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&[17, 0, 0, 0]); // UDP (protocol 17)
    pkt
}

pub fn parse_turn_allocate_response(pkt: &[u8], expected_txid: &[u8; 12]) -> Option<SocketAddr> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let magic = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != 0x0103 || magic != 0x2112_A442 || &pkt[8..20] != expected_txid {
        return None;
    }
    let declared_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if (declared_len & 3) != 0 || 20 + declared_len > pkt.len() {
        return None;
    }
    let end = 20 + declared_len;
    let mut tx_arr = [0u8; 12];
    tx_arr.copy_from_slice(&pkt[8..20]);
    let mut off = 20usize;
    while off + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let attr_len = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]) as usize;
        off += 4;
        if off + attr_len > end {
            return None;
        }
        if attr_type == 0x0016 {
            if let Some(addr) = decode_stun_xor_addr(&pkt[off..off + attr_len], &tx_arr) {
                return Some(addr);
            }
        }
        off += (attr_len + 3) & !3;
    }
    None
}

pub fn build_turn_create_permission_request(tx_id: &[u8; 12], peer: SocketAddr) -> Vec<u8> {
    let xpeer = encode_stun_xor_addr(peer, tx_id);
    let attr_total = 4 + xpeer.len();
    let mut pkt = Vec::with_capacity(20 + attr_total);
    pkt.extend_from_slice(&0x0008u16.to_be_bytes()); // CreatePermission Request
    pkt.extend_from_slice(&(attr_total as u16).to_be_bytes());
    pkt.extend_from_slice(&0x2112_A442u32.to_be_bytes());
    pkt.extend_from_slice(tx_id);
    pkt.extend_from_slice(&0x0012u16.to_be_bytes()); // XOR-PEER-ADDRESS
    pkt.extend_from_slice(&(xpeer.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&xpeer);
    pkt
}

pub fn build_turn_send_indication(
    tx_id: &[u8; 12],
    peer: SocketAddr,
    payload: &[u8],
) -> Result<Vec<u8>, String> {
    let xpeer = encode_stun_xor_addr(peer, tx_id);
    let padded_data_len = payload
        .len()
        .checked_add(3)
        .map(|n| n & !3)
        .ok_or_else(|| "TURN payload length overflow".to_string())?;
    let attr_total = (4 + xpeer.len())
        .checked_add(4 + padded_data_len)
        .ok_or_else(|| "TURN packet length overflow".to_string())?;
    if payload.len() > u16::MAX as usize || attr_total > u16::MAX as usize {
        return Err("TURN Send Indication exceeds 64 KiB STUN limit".to_string());
    }
    let mut pkt = Vec::with_capacity(20 + attr_total);
    pkt.extend_from_slice(&0x0016u16.to_be_bytes()); // Send Indication
    pkt.extend_from_slice(&(attr_total as u16).to_be_bytes());
    pkt.extend_from_slice(&0x2112_A442u32.to_be_bytes());
    pkt.extend_from_slice(tx_id);
    pkt.extend_from_slice(&0x0012u16.to_be_bytes()); // XOR-PEER-ADDRESS
    pkt.extend_from_slice(&(xpeer.len() as u16).to_be_bytes());
    pkt.extend_from_slice(&xpeer);
    pkt.extend_from_slice(&0x0013u16.to_be_bytes()); // DATA
    pkt.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    pkt.extend_from_slice(payload);
    while pkt.len() < 20 + attr_total {
        pkt.push(0);
    }
    Ok(pkt)
}

pub fn parse_turn_data_indication(pkt: &[u8]) -> Option<(SocketAddr, &[u8])> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let magic = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != 0x0017 || magic != 0x2112_A442 {
        return None;
    }
    let declared_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if (declared_len & 3) != 0 || 20 + declared_len > pkt.len() {
        return None;
    }
    let end = 20 + declared_len;
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&pkt[8..20]);
    let mut off = 20usize;
    let mut peer_addr = None;
    let mut data_slice = None;
    while off + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let attr_len = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]) as usize;
        off += 4;
        if off + attr_len > end {
            return None;
        }
        let val = &pkt[off..off + attr_len];
        if attr_type == 0x0012 {
            peer_addr = decode_stun_xor_addr(val, &tx_id);
        } else if attr_type == 0x0013 {
            data_slice = Some(val);
        }
        off += (attr_len + 3) & !3;
    }
    Some((peer_addr?, data_slice?))
}

pub fn parse_stun_binding_response(pkt: &[u8], expected_txid: &[u8; 12]) -> Option<SocketAddr> {
    if pkt.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    let magic = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if msg_type != 0x0101 || magic != 0x2112_A442 || &pkt[8..20] != expected_txid {
        return None;
    }
    let declared_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if (declared_len & 3) != 0 || 20 + declared_len > pkt.len() {
        return None;
    }
    let end = 20 + declared_len;
    let mut off = 20usize;
    let mut mapped_fallback: Option<SocketAddr> = None;
    while off + 4 <= end {
        let attr_type = u16::from_be_bytes([pkt[off], pkt[off + 1]]);
        let attr_len = u16::from_be_bytes([pkt[off + 2], pkt[off + 3]]) as usize;
        off += 4;
        if off + attr_len > end {
            return None;
        }
        let val = &pkt[off..off + attr_len];
        if attr_type == 0x0020 && val.len() >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ 0x2112;
            if family == 0x01 {
                let raw_ip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ 0x2112_A442;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(raw_ip)), xport));
            } else if family == 0x02 && val.len() >= 20 {
                let mut xor_mask = [0u8; 16];
                xor_mask[0..4].copy_from_slice(&0x2112_A442u32.to_be_bytes());
                xor_mask[4..16].copy_from_slice(expected_txid);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ xor_mask[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == 0x0001 && val.len() >= 8 && val[1] == 0x01 {
            let port = u16::from_be_bytes([val[2], val[3]]);
            let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
            mapped_fallback = Some(SocketAddr::new(IpAddr::V4(ip), port));
        }
        let padded = (attr_len + 3) & !3;
        off = off.saturating_add(padded);
    }
    mapped_fallback
}

fn gather_stun_srflx(
    sock: &UdpSocket,
    host: &str,
    port: u16,
    allow_private: bool,
) -> Option<SocketAddr> {
    let provider = get_net_policy().doh;
    let ips = resolve_ips_checked(provider, host, port, allow_private).ok()?;
    let target_ip = ips.into_iter().find(|ip| {
        ip.is_ipv4() && (allow_private || !is_private_or_loopback_host(Some(&ip.to_string())))
    })?;
    let target = SocketAddr::new(target_ip, port);
    let mut tx_id = [0u8; 12];
    getrandom::fill(&mut tx_id).ok()?;
    let mut req = [0u8; 20];
    req[0..2].copy_from_slice(&0x0001u16.to_be_bytes());
    req[2..4].copy_from_slice(&0u16.to_be_bytes());
    req[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
    req[8..20].copy_from_slice(&tx_id);

    let _ = sock.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = sock.set_nonblocking(false);
    let send_res = sock.send_to(&req, target);
    let mut buf = [0u8; 512];
    let out = if send_res.is_ok() {
        sock.recv_from(&mut buf)
            .ok()
            .and_then(|(n, _)| parse_stun_binding_response(&buf[..n], &tx_id))
            .filter(|addr| {
                addr.port() >= 1024
                    && (allow_private || !is_private_or_loopback_host(Some(&addr.ip().to_string())))
            })
    } else {
        None
    };
    let _ = sock.set_nonblocking(true);
    out
}

fn gather_turn_relayed(
    sock: &UdpSocket,
    host: &str,
    port: u16,
    allow_private: bool,
) -> Option<(SocketAddr, SocketAddr)> {
    let provider = get_net_policy().doh;
    let ips = resolve_ips_checked(provider, host, port, allow_private).ok()?;
    let target_ip = ips.into_iter().find(|ip| {
        ip.is_ipv4() && (allow_private || !is_private_or_loopback_host(Some(&ip.to_string())))
    })?;
    let server = SocketAddr::new(target_ip, port);
    let mut tx_id = [0u8; 12];
    getrandom::fill(&mut tx_id).ok()?;
    let req = build_turn_allocate_request(&tx_id);

    let _ = sock.set_read_timeout(Some(Duration::from_millis(80)));
    let _ = sock.set_nonblocking(false);
    let send_res = sock.send_to(&req, server);
    let mut buf = [0u8; 512];
    let relayed = if send_res.is_ok() {
        sock.recv_from(&mut buf)
            .ok()
            .and_then(|(n, _)| parse_turn_allocate_response(&buf[..n], &tx_id))
            .filter(|addr| {
                addr.port() >= 1024
                    && (allow_private || !is_private_or_loopback_host(Some(&addr.ip().to_string())))
            })
    } else {
        None
    };
    let _ = sock.set_nonblocking(true);
    relayed.map(|r| (server, r))
}

pub struct RtcPeer {
    pub rtc: Rtc,
    pub socket: Option<UdpSocket>,
    pub local_addr: Option<SocketAddr>,
    pub turn_server: Option<SocketAddr>,
    pub turn_relayed: Option<SocketAddr>,
    pub turn_permitted_peers: HashSet<SocketAddr>,
    pub allow_private_ice: bool,
    pub pending_offer: Option<SdpPendingOffer>,
    pub queued_channels: Vec<(i32, String)>,
    pub queued_candidates: Vec<String>,
    pub wants_audio_tx: bool,
    pub wants_video_tx: bool,
    pub audio_mid: Option<Mid>,
    pub video_mid: Option<Mid>,
    pub media_tx_samples: u64,
    pub video_tx_ticks: u64,
    pub channels: HashMap<i32, ChannelId>,
    pub channel_ids_rev: HashMap<ChannelId, (i32, String)>,
    pub next_ch_id: i32,
    audio_out: Option<AudioPlayback>,
    video_decoder: LiveVideoDecoder,
}

impl RtcPeer {
    fn new(_now: Instant, origin: &Url, ice_targets: &[(IceScheme, String, u16)]) -> Self {
        let mut rtc = Rtc::new();
        let socket = UdpSocket::bind("0.0.0.0:0").ok();
        let is_local_origin = matches!(
            origin.host_str(),
            Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
        );
        let mut local_addr = None;
        let mut turn_server = None;
        let mut turn_relayed = None;
        let mut queued_candidates = Vec::new();
        if let Some(sock) = &socket {
            let _ = sock.set_nonblocking(true);
            if let Ok(mut addr) = sock.local_addr() {
                if addr.ip().is_unspecified() {
                    if is_local_origin {
                        addr.set_ip(IpAddr::from([127, 0, 0, 1]));
                    } else if let Some(iface_ip) = probe_local_interface_ip() {
                        addr.set_ip(iface_ip);
                    } else {
                        addr.set_ip(IpAddr::from([127, 0, 0, 1]));
                    }
                }
                local_addr = Some(addr);
                if is_local_origin {
                    if let Ok(cand) = Candidate::host(addr, "udp") {
                        rtc.add_local_candidate(cand.clone());
                        queued_candidates.push(cand.to_sdp_string());
                    }
                } else {
                    for (scheme, host, port) in ice_targets.iter().take(4) {
                        match scheme {
                            IceScheme::Stun | IceScheme::Stuns => {
                                if let Some(srflx) = gather_stun_srflx(sock, host, *port, false) {
                                    if let Ok(cand) = Candidate::server_reflexive(srflx, addr, "udp") {
                                        rtc.add_local_candidate(cand.clone());
                                        queued_candidates.push(cand.to_sdp_string());
                                        break;
                                    }
                                }
                            }
                            IceScheme::Turn | IceScheme::Turns => {
                                if let Some((srv, relayed)) = gather_turn_relayed(sock, host, *port, false) {
                                    if let Ok(cand) = Candidate::relayed(relayed, addr, "udp") {
                                        turn_server = Some(srv);
                                        turn_relayed = Some(relayed);
                                        rtc.add_local_candidate(cand.clone());
                                        queued_candidates.push(cand.to_sdp_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Self {
            rtc,
            socket,
            local_addr,
            turn_server,
            turn_relayed,
            turn_permitted_peers: HashSet::new(),
            allow_private_ice: is_local_origin,
            pending_offer: None,
            queued_channels: Vec::new(),
            queued_candidates,
            wants_audio_tx: false,
            wants_video_tx: false,
            audio_mid: None,
            video_mid: None,
            media_tx_samples: 0,
            video_tx_ticks: 0,
            channels: HashMap::new(),
            channel_ids_rev: HashMap::new(),
            next_ch_id: 1,
            audio_out: None,
            video_decoder: LiveVideoDecoder::new(),
        }
    }

    fn poll_once(
        &mut self,
        peer_id: i32,
        now: Instant,
        mic_frames: &[Vec<u8>],
        video_packet: Option<&[u8]>,
        events: &mut Vec<RtcJsEvent>,
    ) {
        for cand_sdp in self.queued_candidates.drain(..) {
            events.push(RtcJsEvent::IceCandidate {
                peer_id,
                candidate: cand_sdp,
            });
        }
        let mut rx_buf = [0u8; 2048];
        if let (Some(sock), Some(local)) = (&self.socket, self.local_addr) {
            for _ in 0..16 {
                match sock.recv_from(&mut rx_buf) {
                    Ok((len, src)) => {
                        let pkt = &rx_buf[..len];
                        let (eff_src, eff_dst, eff_bytes) = if self.turn_server == Some(src) {
                            let Some((peer, inner)) = parse_turn_data_indication(pkt) else {
                                continue;
                            };
                            let peer_allowed = self.allow_private_ice
                                || (!is_private_or_loopback_host(Some(&peer.ip().to_string()))
                                    && peer.port() >= 1024);
                            if !peer_allowed {
                                continue;
                            }
                            (peer, self.turn_relayed.unwrap_or(local), inner)
                        } else {
                            (src, local, pkt)
                        };
                        if let Ok(recv) = Receive::new(str0m::net::Protocol::Udp, eff_src, eff_dst, eff_bytes) {
                            let _ = self.rtc.handle_input(Input::Receive(now, recv));
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if let Some(mid) = self.audio_mid {
            if !mic_frames.is_empty() {
                let pt_opt = self.rtc.writer(mid).and_then(|w| {
                    w.payload_params()
                        .find(|p| p.spec().codec == Codec::Opus)
                        .map(|p| p.pt())
                });
                if let Some(pt) = pt_opt {
                    for pkt in mic_frames {
                        let mt = MediaTime::new(
                            self.media_tx_samples,
                            Frequency::FORTY_EIGHT_KHZ,
                        );
                        if self
                            .rtc
                            .writer(mid)
                            .and_then(|w| w.write(pt, now, mt, pkt.clone()).ok())
                            .is_none()
                        {
                            break;
                        }
                        self.media_tx_samples = self.media_tx_samples.saturating_add(960);
                    }
                }
            }
        }
        if let (Some(mid), Some(v_pkt)) = (self.video_mid, video_packet) {
            let pt_opt = self.rtc.writer(mid).and_then(|w| {
                w.payload_params()
                    .find(|p| p.spec().codec == Codec::H264)
                    .map(|p| p.pt())
            });
            if let Some(pt) = pt_opt {
                let mt = MediaTime::new(self.video_tx_ticks, Frequency::NINETY_KHZ);
                if self
                    .rtc
                    .writer(mid)
                    .and_then(|w| w.write(pt, now, mt, v_pkt.to_vec()).ok())
                    .is_some()
                {
                    self.video_tx_ticks = self.video_tx_ticks.saturating_add(9_000);
                }
            }
        }
        let _ = self.rtc.handle_input(Input::Timeout(now));
        for _ in 0..64 {
            let Ok(out) = self.rtc.poll_output() else {
                break;
            };
            match out {
                Output::Transmit(tx) => {
                    let allowed = self.allow_private_ice
                        || (!is_private_or_loopback_host(Some(&tx.destination.ip().to_string()))
                            && tx.destination.port() >= 1024);
                    if allowed {
                        if let Some(sock) = &self.socket {
                            if let (Some(turn_srv), Some(relayed)) = (self.turn_server, self.turn_relayed) {
                                if tx.source == relayed && tx.destination != turn_srv {
                                    let mut tx_id = [0u8; 12];
                                    if getrandom::fill(&mut tx_id).is_ok() {
                                        if self.turn_permitted_peers.insert(tx.destination) {
                                            let perm = build_turn_create_permission_request(&tx_id, tx.destination);
                                            let _ = sock.send_to(&perm, turn_srv);
                                        }
                                        if let Ok(ind) = build_turn_send_indication(&tx_id, tx.destination, &tx.contents) {
                                            let _ = sock.send_to(&ind, turn_srv);
                                        }
                                    }
                                    continue;
                                }
                            }
                            let _ = sock.send_to(&tx.contents, tx.destination);
                        }
                    }
                }
                Output::Event(ev) => match ev {
                    Event::ChannelOpen(cid, label) => {
                        let js_id = if let Some((id, _)) = self.channel_ids_rev.get(&cid) {
                            *id
                        } else {
                            let id = self.next_ch_id;
                            self.next_ch_id += 1;
                            self.channels.insert(id, cid);
                            self.channel_ids_rev.insert(cid, (id, label.clone()));
                            id
                        };
                        events.push(RtcJsEvent::ChannelOpen {
                            peer_id,
                            channel_id: js_id,
                            label,
                        });
                    }
                    Event::ChannelData(data) => {
                        if let Some((js_id, _)) = self.channel_ids_rev.get(&data.id) {
                            let text = String::from_utf8_lossy(&data.data).into_owned();
                            events.push(RtcJsEvent::ChannelMessage {
                                peer_id,
                                channel_id: *js_id,
                                data: text,
                            });
                        }
                    }
                    Event::IceConnectionStateChange(state) => {
                        let label = match state {
                            str0m::IceConnectionState::New => "new",
                            str0m::IceConnectionState::Checking => "connecting",
                            str0m::IceConnectionState::Connected
                            | str0m::IceConnectionState::Completed => "connected",
                            str0m::IceConnectionState::Disconnected => "disconnected",
                        };
                        events.push(RtcJsEvent::ConnectionState { peer_id, state: label });
                    }
                    Event::MediaAdded(added) => {
                        if added.kind == MediaKind::Audio && self.audio_mid.is_none() {
                            self.audio_mid = Some(added.mid);
                        } else if added.kind == MediaKind::Video && self.video_mid.is_none() {
                            self.video_mid = Some(added.mid);
                        }
                    }
                    Event::MediaData(md) if !md.data.is_empty() => match md.params.spec().codec {
                        Codec::Opus => {
                            if self.audio_out.is_none() {
                                self.audio_out = AudioPlayback::try_new();
                            }
                            if let Some(pb) = &mut self.audio_out {
                                pb.push_opus_packet(&md.data);
                            }
                        }
                        Codec::Vp9 => {
                            for sprite in self.video_decoder.decode_vp9(&md.data) {
                                events.push(RtcJsEvent::VideoFrame {
                                    peer_id,
                                    sprite: Arc::new(sprite),
                                });
                            }
                        }
                        Codec::Av1 => {
                            if let Some(sprite) = self.video_decoder.decode_av1(&md.data) {
                                events.push(RtcJsEvent::VideoFrame {
                                    peer_id,
                                    sprite: Arc::new(sprite),
                                });
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                },
                Output::Timeout(_) => break,
            }
        }
    }
}

pub struct RtcManager {
    pub peers: HashMap<i32, RtcPeer>,
    next_peer_id: i32,
    pub mic: Option<MicCaptureHandle>,
    pub video_source: Option<CapturePromptKind>,
    h264_encoder: H264EncoderSession,
    last_video_tx: Instant,
    video_tick: u32,
}

impl Default for RtcManager {
    fn default() -> Self {
        Self::new()
    }
}

impl RtcManager {
    pub fn new() -> Self {
        Self {
            peers: HashMap::new(),
            next_peer_id: 1,
            mic: None,
            video_source: None,
            h264_encoder: H264EncoderSession::new(),
            last_video_tx: Instant::now(),
            video_tick: 0,
        }
    }

    pub fn create_peer(
        &mut self,
        origin: &Url,
        allow_udp: bool,
        ice_servers: &[String],
    ) -> Result<i32, String> {
        if !allow_udp {
            return Err("WebRTC UDP blocked while Tor/SOCKS5 proxy mode is active".to_string());
        }
        if self.peers.len() >= MAX_RTC_PEERS {
            return Err("RTCPeerConnection limit exceeded (max 4)".to_string());
        }
        let mut ice_targets = Vec::new();
        for raw in ice_servers.iter().take(4) {
            if raw.trim().is_empty() {
                continue;
            }
            ice_targets.push(validate_ice_server_url(origin, raw)?);
        }
        let id = self.next_peer_id;
        self.next_peer_id += 1;
        self.peers
            .insert(id, RtcPeer::new(Instant::now(), origin, &ice_targets));
        Ok(id)
    }

    pub fn enable_audio_track(&mut self, peer_id: i32) -> Result<(), String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        peer.wants_audio_tx = true;
        Ok(())
    }

    pub fn enable_video_track(
        &mut self,
        peer_id: i32,
        source: CapturePromptKind,
    ) -> Result<(), String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        peer.wants_video_tx = true;
        self.video_source = Some(source);
        Ok(())
    }

    pub fn create_data_channel(&mut self, peer_id: i32, label: &str) -> Result<i32, String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        if peer.channels.len() + peer.queued_channels.len() >= MAX_DATA_CHANNELS {
            return Err("DataChannel limit exceeded".to_string());
        }
        let js_id = peer.next_ch_id;
        peer.next_ch_id += 1;
        peer.queued_channels.push((js_id, label.to_string()));
        Ok(js_id)
    }

    pub fn create_offer_sdp(&mut self, peer_id: i32) -> Result<String, String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        let mut change = peer.rtc.sdp_api();
        let mut drained = std::mem::take(&mut peer.queued_channels);
        if drained.is_empty() && peer.channels.is_empty() {
            let js_id = peer.next_ch_id;
            peer.next_ch_id += 1;
            drained.push((js_id, "nihility-default".to_string()));
        }
        for (js_id, label) in drained {
            let cid = change.add_channel(label.clone());
            peer.channels.insert(js_id, cid);
            peer.channel_ids_rev.insert(cid, (js_id, label));
        }
        if peer.wants_audio_tx && peer.audio_mid.is_none() {
            let mid = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
            peer.audio_mid = Some(mid);
        }
        if peer.wants_video_tx && peer.video_mid.is_none() {
            let mid = change.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
            peer.video_mid = Some(mid);
        }
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| "No local changes for offer".to_string())?;
        peer.pending_offer = Some(pending);
        Ok(offer.to_sdp_string())
    }

    pub fn accept_remote_offer_and_answer(
        &mut self,
        peer_id: i32,
        origin: &Url,
        sdp: &str,
    ) -> Result<String, String> {
        validate_sdp_addresses(origin, sdp)?;
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        let offer = SdpOffer::from_sdp_string(sdp)
            .map_err(|e| format!("Invalid SDP offer: {e}"))?;
        let answer = peer
            .rtc
            .sdp_api()
            .accept_offer(offer)
            .map_err(|e| format!("Failed accepting SDP offer: {e}"))?;
        Ok(answer.to_sdp_string())
    }

    pub fn accept_remote_answer(
        &mut self,
        peer_id: i32,
        origin: &Url,
        sdp: &str,
    ) -> Result<(), String> {
        validate_sdp_addresses(origin, sdp)?;
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        let pending = peer
            .pending_offer
            .take()
            .ok_or_else(|| "No pending local offer to pair answer".to_string())?;
        let answer = SdpAnswer::from_sdp_string(sdp)
            .map_err(|e| format!("Invalid SDP answer: {e}"))?;
        peer.rtc
            .sdp_api()
            .accept_answer(pending, answer)
            .map_err(|e| format!("Failed accepting SDP answer: {e}"))
    }

    pub fn add_remote_ice_candidate(
        &mut self,
        peer_id: i32,
        origin: &Url,
        candidate_line: &str,
    ) -> Result<(), String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        if !validate_ice_candidate_ip(origin, candidate_line) {
            return Err("Blocked private/loopback ICE candidate from public origin".to_string());
        }
        let cand = Candidate::from_sdp_string(candidate_line)
            .map_err(|e| format!("Invalid ICE candidate: {e}"))?;
        peer.rtc.add_remote_candidate(cand);
        Ok(())
    }

    pub fn send_channel_text(&mut self, peer_id: i32, channel_id: i32, text: &str) -> Result<(), String> {
        if text.len() > MAX_DC_MSG_BYTES {
            return Err("DataChannel message exceeds 64 KiB cap".to_string());
        }
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        let cid = *peer
            .channels
            .get(&channel_id)
            .ok_or_else(|| "Unknown DataChannel".to_string())?;
        let mut ch = peer
            .rtc
            .channel(cid)
            .ok_or_else(|| "DataChannel not open yet".to_string())?;
        ch.write(false, text.as_bytes())
            .map(|_| ())
            .map_err(|e| format!("DataChannel write failed: {e}"))
    }

    pub fn close_peer(&mut self, peer_id: i32) {
        self.peers.remove(&peer_id);
    }

    pub fn stop_capture_kind(&mut self, kind: CapturePromptKind) {
        match kind {
            CapturePromptKind::Microphone => {
                self.mic = None;
                for peer in self.peers.values_mut() {
                    peer.wants_audio_tx = false;
                }
            }
            CapturePromptKind::Camera | CapturePromptKind::Screen => {
                if self.video_source == Some(kind) {
                    self.video_source = None;
                }
                for peer in self.peers.values_mut() {
                    peer.wants_video_tx = false;
                }
            }
            CapturePromptKind::ClipboardRead => {}
        }
    }

    pub fn poll_all(&mut self, now: Instant) -> Vec<RtcJsEvent> {
        let mic_frames = self
            .mic
            .as_ref()
            .map(|mic| mic.drain_encoded_frames())
            .unwrap_or_default();
        let has_video_tx = self.peers.values().any(|p| p.video_mid.is_some());
        let video_pkt = if let (Some(src), true) = (self.video_source, has_video_tx) {
            if now.duration_since(self.last_video_tx) >= Duration::from_millis(100) {
                self.last_video_tx = now;
                self.video_tick = self.video_tick.wrapping_add(1);
                let frame = capture_video_frame(src, None, self.video_tick);
                Some(self.h264_encoder.encode(&frame))
            } else {
                None
            }
        } else {
            None
        };
        let mut events = Vec::new();
        for (&peer_id, peer) in &mut self.peers {
            peer.poll_once(peer_id, now, &mic_frames, video_pkt.as_deref(), &mut events);
        }
        events
    }
}

pub fn validate_ice_candidate_ip(origin: &Url, candidate_line: &str) -> bool {
    let origin_local = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
    if origin_local {
        return true;
    }
    let parts: Vec<&str> = candidate_line.split_whitespace().collect();
    let Some(ip_str) = parts.get(4) else {
        return false;
    };
    let clean_ip = ip_str.trim_matches(['[', ']']);
    if clean_ip.parse::<IpAddr>().is_err() {
        return false;
    }
    !is_private_or_loopback_host(Some(clean_ip))
}

pub fn validate_sdp_addresses(origin: &Url, sdp: &str) -> Result<(), String> {
    let origin_local = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
    if origin_local {
        return Ok(());
    }
    for line in sdp.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("a=candidate:") {
            let full = format!("candidate:{rest}");
            if !validate_ice_candidate_ip(origin, &full) {
                return Err("Blocked private/non-IP ICE candidate inside remote SDP".to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("c=IN ") {
            if let Some(ip_tok) = rest.split_whitespace().nth(1) {
                let ip_only = ip_tok.split('/').next().unwrap_or(ip_tok).trim_matches(['[', ']']);
                if ip_only == "0.0.0.0" || ip_only == "::" {
                    continue;
                }
                if ip_only.parse::<IpAddr>().is_err() || is_private_or_loopback_host(Some(ip_only)) {
                    return Err("Blocked private/non-IP c= connection address inside remote SDP".to_string());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_ice_candidate_from_public_origin() {
        let public = Url::parse("https://discord.com/channels/@me").unwrap();
        let loopback = "candidate:1 1 UDP 2122252543 127.0.0.1 50000 typ host";
        let metadata = "candidate:2 1 UDP 2122252543 169.254.169.254 50000 typ host";
        let mdns = "candidate:4 1 UDP 2122252543 myhost.local 50000 typ host";
        let wan = "candidate:3 1 UDP 2122252543 93.184.216.34 50000 typ srflx";
        assert!(!validate_ice_candidate_ip(&public, loopback));
        assert!(!validate_ice_candidate_ip(&public, metadata));
        assert!(!validate_ice_candidate_ip(&public, mdns));
        assert!(validate_ice_candidate_ip(&public, wan));
        let bad_sdp = "v=0\r\nc=IN IP4 127.0.0.1\r\na=candidate:1 1 UDP 1 10.0.0.2 9000 typ host\r\n";
        assert!(validate_sdp_addresses(&public, bad_sdp).is_err());
    }

    #[test]
    fn opus_encoder_and_decoder_roundtrip_48khz() {
        let mut enc = OpusEncoder::new(48_000, 1, Application::Voip).unwrap();
        let mut dec = OpusDecoder::new(48_000, 1).unwrap();
        let pcm_in: Vec<f32> = (0..960).map(|i| ((i as f32) * 0.05).sin() * 0.2).collect();
        let mut pkt = [0u8; 1500];
        let len = enc.encode(&pcm_in, 960, &mut pkt).unwrap();
        assert!(len > 2);
        let mut pcm_out = vec![0i16; 960];
        let samples = dec.decode(&pkt[..len], &mut pcm_out, false).unwrap();
        assert_eq!(samples, 960);
    }

    #[test]
    fn str0m_in_memory_offer_answer_negotiates_datachannel() {
        let mut pc1 = Rtc::new();
        let mut pc2 = Rtc::new();
        let addr1: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let addr2: SocketAddr = "127.0.0.1:41002".parse().unwrap();
        pc1.add_local_candidate(Candidate::host(addr1, "udp").unwrap());
        pc2.add_local_candidate(Candidate::host(addr2, "udp").unwrap());

        let mut ch = pc1.sdp_api();
        let _cid = ch.add_channel("chat".to_string());
        let (offer, pending) = ch.apply().unwrap();
        let sdp_offer = offer.to_sdp_string();
        assert!(sdp_offer.contains("m=application"));

        let parsed_offer = SdpOffer::from_sdp_string(&sdp_offer).unwrap();
        let answer = pc2.sdp_api().accept_offer(parsed_offer).unwrap();
        let parsed_answer = SdpAnswer::from_sdp_string(&answer.to_sdp_string()).unwrap();
        pc1.sdp_api().accept_answer(pending, parsed_answer).unwrap();
    }

    #[test]
    fn resamples_44100_stereo_to_48k_mono_and_parses_stun_xor_mapped() {
        let stereo_441: Vec<f32> = (0..4410 * 2).map(|i| ((i / 2) as f32 * 0.05).sin()).collect();
        let mono_48k = resample_to_48k_mono(&stereo_441, 44_100, 2);
        assert_eq!(mono_48k.len(), 4800);

        let public = Url::parse("https://discord.com").unwrap();
        assert!(validate_ice_server_url(&public, "stun:stun.l.google.com:19302").is_ok());
        assert!(validate_ice_server_url(&public, "turn:relay.metered.ca:3478").is_ok());
        assert!(validate_ice_server_url(&public, "turns:relay.metered.ca:5349").is_ok());
        assert!(validate_ice_server_url(&public, "stun:[2001:4860:4860::8888]:bad").is_err());
        assert!(validate_ice_server_url(&public, "stun:stun.l.google.com:80").is_err());
        assert!(validate_ice_server_url(&public, "stun:127.0.0.1:3478").is_err());
        assert!(validate_ice_server_url(&public, "turn:10.0.0.5:3478").is_err());

        // RFC 5766 TURN Allocate + XOR-RELAYED-ADDRESS + CreatePermission + Send/Data Indication roundtrip
        let txid = [7u8; 12];
        let alloc_req = build_turn_allocate_request(&txid);
        assert_eq!(&alloc_req[0..2], &0x0003u16.to_be_bytes());
        let mut alloc_resp = [0u8; 32];
        alloc_resp[0..2].copy_from_slice(&0x0103u16.to_be_bytes());
        alloc_resp[2..4].copy_from_slice(&12u16.to_be_bytes());
        alloc_resp[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
        alloc_resp[8..20].copy_from_slice(&txid);
        alloc_resp[20..22].copy_from_slice(&0x0016u16.to_be_bytes());
        alloc_resp[22..24].copy_from_slice(&8u16.to_be_bytes());
        alloc_resp[25] = 0x01;
        alloc_resp[26..28].copy_from_slice(&(60000u16 ^ 0x2112).to_be_bytes());
        let relay_xip = u32::from_be_bytes([198, 51, 100, 42]) ^ 0x2112_A442;
        alloc_resp[28..32].copy_from_slice(&relay_xip.to_be_bytes());
        let rel_addr = parse_turn_allocate_response(&alloc_resp, &txid).unwrap();
        assert_eq!(rel_addr, "198.51.100.42:60000".parse::<SocketAddr>().unwrap());
        assert!(parse_turn_allocate_response(&alloc_resp[..28], &txid).is_none());

        let peer_sock: SocketAddr = "203.0.113.9:40000".parse().unwrap();
        let perm = build_turn_create_permission_request(&txid, peer_sock);
        assert_eq!(&perm[0..2], &0x0008u16.to_be_bytes());
        assert!(build_turn_send_indication(&txid, peer_sock, &vec![0xAA; 65_530]).is_err());
        let mut send_ind = build_turn_send_indication(&txid, peer_sock, b"hello-turn").unwrap();
        assert_eq!(&send_ind[0..2], &0x0016u16.to_be_bytes());
        send_ind[0..2].copy_from_slice(&0x0017u16.to_be_bytes()); // convert to Data Indication
        let (parsed_peer, parsed_data) = parse_turn_data_indication(&send_ind).unwrap();
        assert_eq!(parsed_peer, peer_sock);
        assert_eq!(parsed_data, b"hello-turn");

        let txid = [7u8; 12];
        let mut pkt = [0u8; 32];
        pkt[0..2].copy_from_slice(&0x0101u16.to_be_bytes());
        pkt[2..4].copy_from_slice(&12u16.to_be_bytes());
        pkt[4..8].copy_from_slice(&0x2112_A442u32.to_be_bytes());
        pkt[8..20].copy_from_slice(&txid);
        pkt[20..22].copy_from_slice(&0x0020u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&8u16.to_be_bytes());
        pkt[25] = 0x01;
        pkt[26..28].copy_from_slice(&(51234u16 ^ 0x2112).to_be_bytes());
        let raw_ip = u32::from_be_bytes([93, 184, 216, 34]) ^ 0x2112_A442;
        pkt[28..32].copy_from_slice(&raw_ip.to_be_bytes());
        let addr = parse_stun_binding_response(&pkt, &txid).unwrap();
        assert_eq!(addr, "93.184.216.34:51234".parse::<SocketAddr>().unwrap());

        let mut mgr = RtcManager::new();
        assert!(mgr.create_peer(&public, false, &[]).is_err());
        let pid = mgr.create_peer(&public, true, &[]).unwrap();
        assert!(mgr.peers[&pid].local_addr.is_some());
        mgr.enable_audio_track(pid).unwrap();
        mgr.enable_video_track(pid, CapturePromptKind::Screen).unwrap();
        let audio_sdp = mgr.create_offer_sdp(pid).unwrap();
        assert!(audio_sdp.contains("m=audio"));
        assert!(audio_sdp.contains("m=video"));
    }
}
