use crate::shield::is_private_or_loopback_host;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use opus_decoder::OpusDecoder;
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};
use rusty_opus::{Application, OpusEncoder};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::net::Receive;
use str0m::{Candidate, ChannelId, Event, Input, Output, Rtc};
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
        let config = cpal::StreamConfig {
            channels: 1,
            sample_rate: cpal::SampleRate(48_000),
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
                    pcm_acc.extend_from_slice(samples);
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

pub struct RtcPeer {
    pub rtc: Rtc,
    pub socket: Option<UdpSocket>,
    pub local_addr: Option<SocketAddr>,
    pub pending_offer: Option<SdpPendingOffer>,
    pub channels: HashMap<i32, ChannelId>,
    pub channel_ids_rev: HashMap<ChannelId, (i32, String)>,
    pub next_ch_id: i32,
    audio_out: Option<AudioPlayback>,
}

impl RtcPeer {
    fn new(now: Instant, origin: &Url) -> Self {
        let mut rtc = Rtc::new(now);
        let socket = UdpSocket::bind("0.0.0.0:0").ok();
        let mut local_addr = None;
        if let Some(sock) = &socket {
            let _ = sock.set_nonblocking(true);
            if let Ok(mut addr) = sock.local_addr() {
                if addr.ip().is_unspecified() {
                    let is_local_origin = matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "::1" | "[::1]"));
                    if is_local_origin {
                        addr.set_ip(IpAddr::from([127, 0, 0, 1]));
                    }
                }
                if !addr.ip().is_unspecified() {
                    if let Ok(cand) = Candidate::host(addr, "udp") {
                        rtc.add_local_candidate(cand);
                        local_addr = Some(addr);
                    }
                }
            }
        }
        Self {
            rtc,
            socket,
            local_addr,
            pending_offer: None,
            channels: HashMap::new(),
            channel_ids_rev: HashMap::new(),
            next_ch_id: 1,
            audio_out: None,
        }
    }

    fn poll_once(&mut self, peer_id: i32, now: Instant, events: &mut Vec<RtcJsEvent>) {
        let mut rx_buf = [0u8; 2048];
        if let (Some(sock), Some(local)) = (&self.socket, self.local_addr) {
            for _ in 0..16 {
                match sock.recv_from(&mut rx_buf) {
                    Ok((len, src)) => {
                        if let Ok(recv) = Receive::new(str0m::net::Protocol::Udp, src, local, &rx_buf[..len]) {
                            let _ = self.rtc.handle_input(Input::Receive(now, recv));
                        }
                    }
                    Err(_) => break,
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
                    if let Some(sock) = &self.socket {
                        let _ = sock.send_to(&tx.contents, tx.destination);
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
                    Event::MediaData(md) => {
                        if md.params.pt() == 111.into() || !md.data.is_empty() {
                            if self.audio_out.is_none() {
                                self.audio_out = AudioPlayback::try_new();
                            }
                            if let Some(pb) = &mut self.audio_out {
                                pb.push_opus_packet(&md.data);
                            }
                        }
                    }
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
        }
    }

    pub fn create_peer(&mut self, origin: &Url) -> Result<i32, String> {
        if self.peers.len() >= MAX_RTC_PEERS {
            return Err("RTCPeerConnection limit exceeded (max 4)".to_string());
        }
        let id = self.next_peer_id;
        self.next_peer_id += 1;
        self.peers.insert(id, RtcPeer::new(Instant::now(), origin));
        Ok(id)
    }

    pub fn create_data_channel(&mut self, peer_id: i32, label: &str) -> Result<i32, String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        if peer.channels.len() >= MAX_DATA_CHANNELS {
            return Err("DataChannel limit exceeded".to_string());
        }
        let mut change = peer.rtc.sdp_api();
        let cid = change.add_channel(label.to_string());
        let (offer, pending) = change
            .apply()
            .ok_or_else(|| "Unable to allocate DataChannel offer".to_string())?;
        let _ = offer;
        peer.pending_offer = Some(pending);
        let js_id = peer.next_ch_id;
        peer.next_ch_id += 1;
        peer.channels.insert(js_id, cid);
        peer.channel_ids_rev.insert(cid, (js_id, label.to_string()));
        Ok(js_id)
    }

    pub fn create_offer_sdp(&mut self, peer_id: i32) -> Result<String, String> {
        let peer = self
            .peers
            .get_mut(&peer_id)
            .ok_or_else(|| "Unknown peer connection".to_string())?;
        let mut change = peer.rtc.sdp_api();
        if peer.channels.is_empty() {
            let cid = change.add_channel("nihility-default".to_string());
            let js_id = peer.next_ch_id;
            peer.next_ch_id += 1;
            peer.channels.insert(js_id, cid);
            peer.channel_ids_rev
                .insert(cid, (js_id, "nihility-default".to_string()));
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

    pub fn poll_all(&mut self, now: Instant) -> Vec<RtcJsEvent> {
        if let Some(mic) = &self.mic {
            let _frames = mic.drain_encoded_frames();
        }
        let mut events = Vec::new();
        for (&peer_id, peer) in &mut self.peers {
            peer.poll_once(peer_id, now, &mut events);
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
        let now = Instant::now();
        let mut pc1 = Rtc::new(now);
        let mut pc2 = Rtc::new(now);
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
}
