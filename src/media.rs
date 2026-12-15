use crate::dom::{Document, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::paint::RgbaSprite;
use matroska_demuxer::{Frame as MkvFrame, MatroskaFile, TrackType};
#[cfg(feature = "h264")]
use openh264::decoder::{DecodedYUV, Decoder as H264Decoder};
#[cfg(feature = "h264")]
use openh264::formats::YUVSource;
use opus_decoder::OpusDecoder;
use rav1d_safe::{ColorRange, Decoder as Av1Decoder, Frame as Av1Frame, PixelLayout, Planes};
use rodio::buffer::SamplesBuffer;
use rodio::{OutputStream, OutputStreamHandle, Sink};
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use url::Url;
use vp9dec::{Decoder as Vp9Decoder, Frame as Vp9Frame, PlaneData as Vp9PlaneData};

pub const MAX_MEDIA_BYTES: usize = 32 * 1024 * 1024;
pub const MEDIA_STREAM_WINDOW_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_MEDIA_WIDTH: u32 = 1920;
pub const MAX_MEDIA_HEIGHT: u32 = 1080;
pub const MAX_VIDEO_FRAMES: usize = 600;
pub const MAX_STREAM_DECODED_FRAMES: usize = 24;
pub const MAX_VIDEO_RGBA_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_AUDIO_SAMPLES: usize = 48_000 * 2 * 120;

/// Stateful live frame decoder for VP9 and AV1 RTP payloads (used by WebRTC & progressive streams).
pub struct LiveVideoDecoder {
    vp9: Vp9Decoder,
    av1: Option<Av1Decoder>,
}

impl Default for LiveVideoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveVideoDecoder {
    pub fn new() -> Self {
        Self {
            vp9: Vp9Decoder::new(),
            av1: Av1Decoder::new().ok(),
        }
    }

    pub fn decode_vp9(&mut self, pkt: &[u8]) -> Vec<RgbaSprite> {
        let mut out = Vec::new();
        if let Ok(decoded_list) = self.vp9.decode_frame(pkt) {
            for d in decoded_list {
                if let Some(frame) = d.frame {
                    if let Ok(sprite) = vp9_frame_to_sprite(&frame) {
                        out.push(sprite);
                    }
                }
            }
        }
        out
    }

    pub fn decode_av1(&mut self, pkt: &[u8]) -> Option<RgbaSprite> {
        let dec = self.av1.as_mut()?;
        let frame = dec.decode(pkt).ok().flatten()?;
        av1_frame_to_sprite(&frame).ok()
    }
}

#[derive(Debug, Clone)]
pub struct MediaStreamUpdate {
    pub video_frames: Vec<DecodedVideoFrame>,
    pub audio: Option<DecodedAudioTrack>,
    pub total_duration_secs: f32,
    pub label: String,
    pub eof: bool,
}

fn push_video_frame_bounded(
    frames: &mut Vec<DecodedVideoFrame>,
    total_rgba_bytes: &mut usize,
    pts_secs: f32,
    sprite: RgbaSprite,
) -> bool {
    if frames.len() >= MAX_VIDEO_FRAMES {
        return false;
    }
    let Some(next_total) = total_rgba_bytes.checked_add(sprite.rgba.len()) else {
        return false;
    };
    if next_total > MAX_VIDEO_RGBA_BYTES {
        return false;
    }
    *total_rgba_bytes = next_total;
    frames.push(DecodedVideoFrame {
        pts_secs,
        sprite: Arc::new(sprite),
    });
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Audio,
}

#[derive(Debug, Clone)]
pub struct DecodedVideoFrame {
    pub pts_secs: f32,
    pub sprite: Arc<RgbaSprite>,
}

#[derive(Debug, Clone)]
pub struct DecodedAudioTrack {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
    pub duration_secs: f32,
}

#[derive(Debug, Clone)]
pub struct DecodedMedia {
    pub duration_secs: f32,
    pub video_frames: Vec<DecodedVideoFrame>,
    pub audio: Option<DecodedAudioTrack>,
    pub label: String,
}

#[derive(Debug, Clone)]
pub struct MediaRequestSpec {
    pub url: Url,
    pub kind: MediaKind,
}

/// Discover `<video>` and `<audio>` media URLs in document order (reusing `<source>` children).
pub fn discover_media_sources(doc: &Document, base_url: &Url) -> Vec<MediaRequestSpec> {
    let mut out = Vec::new();
    walk_media_nodes(doc, doc.root(), base_url, 0, &mut out);
    out
}

fn walk_media_nodes(
    doc: &Document,
    node_id: NodeId,
    base_url: &Url,
    depth: usize,
    out: &mut Vec<MediaRequestSpec>,
) {
    if depth > MAX_DOM_DEPTH || out.len() >= 16 {
        return;
    }
    let Some(node) = doc.nodes.get(node_id) else {
        return;
    };
    if let NodeData::Element(el) = &node.data {
        if el.tag == "template" {
            return;
        }
        let kind_opt = if el.tag == "video" {
            Some(MediaKind::Video)
        } else if el.tag == "audio" {
            Some(MediaKind::Audio)
        } else {
            None
        };
        if let Some(kind) = kind_opt {
            if let Some(url) = resolve_media_element_url(doc, node_id, base_url) {
                if !out.iter().any(|r| r.url == url && r.kind == kind) {
                    out.push(MediaRequestSpec { url, kind });
                }
            }
            return;
        }
    }
    for &child in &node.children {
        walk_media_nodes(doc, child, base_url, depth + 1, out);
    }
}

pub fn resolve_media_element_url(
    doc: &Document,
    node_id: NodeId,
    base_url: &Url,
) -> Option<Url> {
    let node = doc.nodes.get(node_id)?;
    let NodeData::Element(el) = &node.data else {
        return None;
    };
    if let Some(src) = el.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(resolved) = base_url.join(src) {
            return Some(resolved);
        }
    }
    for &child_id in &node.children {
        if let Some(child_node) = doc.nodes.get(child_id) {
            if let NodeData::Element(child_el) = &child_node.data {
                if child_el.tag == "source" {
                    if let Some(src) = child_el.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                        if let Ok(resolved) = base_url.join(src) {
                            return Some(resolved);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Decode WebM/MKV (`V_AV1` + audio), IVF AV1, or Symphonia audio into bounded in-RAM buffers.
pub fn decode_media_bytes(
    bytes: &[u8],
    content_type: Option<&str>,
    url_hint: Option<&str>,
) -> Result<DecodedMedia, String> {
    if bytes.is_empty() {
        return Err("Empty media payload".to_string());
    }
    if bytes.len() > MAX_MEDIA_BYTES {
        return Err(format!(
            "Media payload exceeds {} MiB cap",
            MAX_MEDIA_BYTES / (1024 * 1024)
        ));
    }

    let ct_lower = content_type.unwrap_or("").to_ascii_lowercase();
    let ext_hint = extract_ext_hint(url_hint);

    if bytes.starts_with(b"DKIF") || ext_hint.as_deref() == Some("ivf") {
        return decode_ivf_av1(bytes);
    }

    let looks_ebml = bytes.len() >= 4 && bytes[0..4] == [0x1A, 0x45, 0xDF, 0xA3];
    if looks_ebml
        || ct_lower.contains("webm")
        || ct_lower.contains("matroska")
        || matches!(ext_hint.as_deref(), Some("webm" | "mkv"))
    {
        if let Ok(decoded) = decode_mkv_webm(bytes, url_hint) {
            return Ok(decoded);
        }
    }

    let looks_mp4 = bytes.len() >= 12 && &bytes[4..8] == b"ftyp";
    if looks_mp4 || ct_lower.contains("mp4") || matches!(ext_hint.as_deref(), Some("mp4" | "m4v")) {
        if let Ok(decoded) = decode_mp4_video(bytes) {
            return Ok(decoded);
        }
    }

    if looks_mpegts(bytes)
        || ct_lower.contains("mp2t")
        || matches!(ext_hint.as_deref(), Some("ts" | "m2ts"))
    {
        if let Ok(decoded) = decode_mpegts_ts(bytes) {
            return Ok(decoded);
        }
    }

    let audio = decode_audio_symphonia(bytes.to_vec(), ext_hint.as_deref())?;
    let duration_secs = audio.duration_secs;
    let label = format!("Audio {}Hz {}ch", audio.sample_rate, audio.channels);
    Ok(DecodedMedia {
        duration_secs,
        video_frames: Vec::new(),
        audio: Some(audio),
        label,
    })
}

fn extract_ext_hint(url_hint: Option<&str>) -> Option<String> {
    let raw = url_hint?;
    let path_part = raw.split(['?', '#']).next().unwrap_or(raw);
    let (_, ext) = path_part.rsplit_once('.')?;
    let clean = ext.trim().to_ascii_lowercase();
    if !clean.is_empty() && clean.len() <= 8 && clean.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(clean)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub enum HlsPlaylist {
    MasterVariants(Vec<(u32, Url)>),
    MediaSegments {
        init_url: Option<Url>,
        segments: Vec<Url>,
    },
}

/// Detect whether payload/URL/Content-Type looks like an HLS `.m3u8` playlist.
pub fn is_hls_playlist(bytes: &[u8], content_type: Option<&str>, url_hint: Option<&str>) -> bool {
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let ext = extract_ext_hint(url_hint);
    ct.contains("mpegurl")
        || ext.as_deref() == Some("m3u8")
        || bytes.starts_with(b"#EXTM3U")
}

/// Parse an HLS `.m3u8` master or media playlist (rejects `#EXT-X-KEY` encrypted streams).
pub fn parse_hls_m3u8(base_url: &Url, text: &str) -> Result<HlsPlaylist, String> {
    if !text.trim_start().starts_with("#EXTM3U") {
        return Err("Invalid HLS playlist missing #EXTM3U header".to_string());
    }
    let mut variants: Vec<(u32, Url)> = Vec::new();
    let mut segments: Vec<Url> = Vec::new();
    let mut init_url: Option<Url> = None;
    let mut pending_bw: Option<u32> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line
            .strip_prefix("#EXT-X-KEY:")
            .or_else(|| line.strip_prefix("#EXT-X-SESSION-KEY:"))
        {
            let method = rest
                .split(',')
                .filter_map(|kv| kv.trim().split_once('='))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case("METHOD"))
                .map(|(_, v)| v.trim().trim_matches('"').to_ascii_uppercase());
            if method.as_deref() != Some("NONE") {
                return Err("Encrypted HLS DRM stream not supported".to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri_start) = rest.find("URI=\"") {
                let after = &rest[uri_start + 5..];
                if let Some(uri_end) = after.find('"') {
                    if let Ok(resolved) = base_url.join(&after[..uri_end]) {
                        if matches!(resolved.scheme(), "http" | "https") {
                            init_url = Some(resolved);
                        }
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let mut bw = 100_000u32;
            for part in rest.split(',') {
                if let Some(val) = part.trim().strip_prefix("BANDWIDTH=") {
                    if let Ok(parsed) = val.trim().parse::<u32>() {
                        bw = parsed;
                    }
                }
            }
            pending_bw = Some(bw);
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Ok(resolved) = base_url.join(line) {
            if !matches!(resolved.scheme(), "http" | "https") {
                continue;
            }
            if let Some(bw) = pending_bw.take() {
                if variants.len() < 16 {
                    variants.push((bw, resolved));
                }
            } else if segments.len() < 16 {
                segments.push(resolved);
            }
        }
    }

    if !variants.is_empty() {
        variants.sort_by_key(|(bw, _)| *bw);
        return Ok(HlsPlaylist::MasterVariants(variants));
    }
    if segments.is_empty() {
        return Err("HLS playlist contains no playable http(s) segments".to_string());
    }
    Ok(HlsPlaylist::MediaSegments { init_url, segments })
}

fn decode_ivf_av1(bytes: &[u8]) -> Result<DecodedMedia, String> {
    if bytes.len() < 32 || &bytes[0..4] != b"DKIF" {
        return Err("Invalid IVF header".to_string());
    }
    let fourcc = &bytes[8..12];
    let is_vp9 = match fourcc {
        b"AV01" => false,
        b"VP90" => true,
        _ => return Err("IVF stream is not AV01 or VP90".to_string()),
    };
    let width = u16::from_le_bytes([bytes[12], bytes[13]]) as u32;
    let height = u16::from_le_bytes([bytes[14], bytes[15]]) as u32;
    if width == 0 || height == 0 || width > MAX_MEDIA_WIDTH || height > MAX_MEDIA_HEIGHT {
        return Err(format!("IVF dimensions {width}x{height} out of bounds"));
    }
    let den = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]).max(1) as f64;
    let num = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]).max(1) as f64;
    let tb = num / den;

    let mut av1_decoder = if !is_vp9 {
        Some(Av1Decoder::new().map_err(|e| format!("AV1 decoder init failed: {e:?}"))?)
    } else {
        None
    };
    let mut vp9_decoder = is_vp9.then(Vp9Decoder::new);
    let mut frames = Vec::new();
    let mut total_rgba_bytes = 0usize;
    let mut off = 32usize;
    let mut last_pts = 0.0f32;

    while off + 12 <= bytes.len()
        && frames.len() < MAX_VIDEO_FRAMES
        && total_rgba_bytes < MAX_VIDEO_RGBA_BYTES
    {
        let frame_sz =
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as usize;
        let pts_raw = u64::from_le_bytes([
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
            bytes[off + 8],
            bytes[off + 9],
            bytes[off + 10],
            bytes[off + 11],
        ]);
        off += 12;
        if off.saturating_add(frame_sz) > bytes.len() {
            return Err("Truncated IVF frame payload".to_string());
        }
        let payload = &bytes[off..off + frame_sz];
        off += frame_sz;
        let pts_secs = (pts_raw as f64 * tb) as f32;
        last_pts = last_pts.max(pts_secs);

        if let Some(decoder) = av1_decoder.as_mut() {
            if let Some(frame) = decoder
                .decode(payload)
                .map_err(|e| format!("AV1 decode error: {e:?}"))?
            {
                if !push_video_frame_bounded(
                    &mut frames,
                    &mut total_rgba_bytes,
                    pts_secs,
                    av1_frame_to_sprite(&frame)?,
                ) {
                    break;
                }
            }
        } else if let Some(decoder) = vp9_decoder.as_mut() {
            let decoded_list = decoder
                .decode_frame(payload)
                .map_err(|e| format!("VP9 decode error: {e:?}"))?;
            for decoded in decoded_list {
                if let Some(frame) = decoded.frame {
                    if !push_video_frame_bounded(
                        &mut frames,
                        &mut total_rgba_bytes,
                        pts_secs,
                        vp9_frame_to_sprite(&frame)?,
                    ) {
                        break;
                    }
                }
            }
        }
    }

    if let Some(mut decoder) = av1_decoder {
        if let Ok(flushed) = decoder.flush() {
            for frame in flushed {
                if !push_video_frame_bounded(
                    &mut frames,
                    &mut total_rgba_bytes,
                    last_pts,
                    av1_frame_to_sprite(&frame)?,
                ) {
                    break;
                }
            }
        }
    }

    let codec_label = if is_vp9 { "VP9" } else { "AV1" };
    if frames.is_empty() {
        return Err(format!("IVF stream yielded zero {codec_label} video frames"));
    }

    let duration_secs = (last_pts + 1.0 / 30.0).max(0.1);
    Ok(DecodedMedia {
        duration_secs,
        video_frames: frames,
        audio: None,
        label: format!("{codec_label} {width}x{height}"),
    })
}

fn decode_mkv_webm(bytes: &[u8], url_hint: Option<&str>) -> Result<DecodedMedia, String> {
    #[derive(Clone, Copy)]
    enum MkvVideoCodec {
        Av1,
        Vp9,
    }

    let mut mkv = MatroskaFile::open(Cursor::new(bytes))
        .map_err(|e| format!("Invalid WebM/MKV container: {e}"))?;
    let ts_scale_ns = mkv.info().timestamp_scale().get() as f64;

    let mut video_track: Option<(u64, MkvVideoCodec)> = None;
    let mut opus_track_cfg: Option<(u64, usize, usize)> = None;
    for track in mkv.tracks() {
        if video_track.is_none() && track.track_type() == TrackType::Video {
            match track.codec_id() {
                "V_AV1" => video_track = Some((track.track_number().get(), MkvVideoCodec::Av1)),
                "V_VP9" => video_track = Some((track.track_number().get(), MkvVideoCodec::Vp9)),
                _ => {}
            }
        } else if opus_track_cfg.is_none()
            && track.track_type() == TrackType::Audio
            && track.codec_id() == "A_OPUS"
        {
            let priv_bytes = track.codec_private().unwrap_or(&[]);
            let valid_opus_head =
                priv_bytes.starts_with(b"OpusHead") && priv_bytes.len() >= 19 && priv_bytes[8] == 1;
            let raw_ch = if valid_opus_head {
                Some(priv_bytes[9] as usize)
            } else {
                track.audio().map(|a| a.channels().get() as usize)
            };
            if let Some(channels) = raw_ch.filter(|&c| (1..=2).contains(&c)) {
                let pre_skip = if valid_opus_head {
                    u16::from_le_bytes([priv_bytes[10], priv_bytes[11]]) as usize
                } else {
                    0
                };
                opus_track_cfg = Some((track.track_number().get(), channels, pre_skip));
            }
        }
    }

    let mut video_frames = Vec::new();
    let mut total_rgba_bytes = 0usize;
    let mut video_budget_hit = video_track.is_none();
    let mut max_video_pts = 0.0f32;
    let mut opus_packets: Vec<Vec<u8>> = Vec::new();
    let mut opus_packet_bytes = 0usize;
    let opus_track_num = opus_track_cfg.map(|(n, _, _)| n);
    let codec_label = match video_track {
        Some((_, MkvVideoCodec::Vp9)) => "VP9",
        _ => "AV1",
    };

    if let Some((v_track_num, v_codec)) = video_track {
        let mut av1_decoder = matches!(v_codec, MkvVideoCodec::Av1)
            .then(Av1Decoder::new)
            .transpose()
            .map_err(|e| format!("AV1 decoder init failed: {e:?}"))?;
        let mut vp9_decoder = matches!(v_codec, MkvVideoCodec::Vp9).then(Vp9Decoder::new);
        let mut pkt = MkvFrame::default();
        loop {
            let has_more = match mkv.next_frame(&mut pkt) {
                Ok(m) => m,
                Err(e) => {
                    if !video_frames.is_empty() || !opus_packets.is_empty() {
                        break;
                    }
                    return Err(format!("WebM frame read failed: {e}"));
                }
            };
            if !has_more {
                break;
            }
            if pkt.track == v_track_num && !pkt.data.is_empty() {
                if !video_budget_hit {
                    let pts_secs = ((pkt.timestamp as f64) * ts_scale_ns / 1_000_000_000.0) as f32;
                    max_video_pts = max_video_pts.max(pts_secs);
                    if let Some(decoder) = av1_decoder.as_mut() {
                        if let Ok(Some(frame)) = decoder.decode(&pkt.data) {
                            if !push_video_frame_bounded(
                                &mut video_frames,
                                &mut total_rgba_bytes,
                                pts_secs,
                                av1_frame_to_sprite(&frame)?,
                            ) {
                                video_budget_hit = true;
                            }
                        }
                    } else if let Some(decoder) = vp9_decoder.as_mut() {
                        if let Ok(decoded_list) = decoder.decode_frame(&pkt.data) {
                            for decoded in decoded_list {
                                if let Some(frame) = decoded.frame {
                                    if !push_video_frame_bounded(
                                        &mut video_frames,
                                        &mut total_rgba_bytes,
                                        pts_secs,
                                        vp9_frame_to_sprite(&frame)?,
                                    ) {
                                        video_budget_hit = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            } else if Some(pkt.track) == opus_track_num
                && !pkt.data.is_empty()
                && opus_packets.len() < 6000
                && opus_packet_bytes.saturating_add(pkt.data.len()) <= MAX_MEDIA_BYTES
            {
                opus_packet_bytes += pkt.data.len();
                opus_packets.push(pkt.data.clone());
            }

            let video_done = video_budget_hit || video_frames.len() >= MAX_VIDEO_FRAMES;
            let audio_done = opus_track_num.is_none() || opus_packets.len() >= 6000;
            if video_done && audio_done {
                break;
            }
        }
        if let Some(mut decoder) = av1_decoder {
            if let Ok(flushed) = decoder.flush() {
                for frame in flushed {
                    if !push_video_frame_bounded(
                        &mut video_frames,
                        &mut total_rgba_bytes,
                        max_video_pts,
                        av1_frame_to_sprite(&frame)?,
                    ) {
                        break;
                    }
                }
            }
        }
    } else if opus_track_num.is_some() {
        let mut pkt = MkvFrame::default();
        while opus_packets.len() < 6000 {
            let Ok(true) = mkv.next_frame(&mut pkt) else {
                break;
            };
            if Some(pkt.track) == opus_track_num
                && !pkt.data.is_empty()
                && opus_packet_bytes.saturating_add(pkt.data.len()) <= MAX_MEDIA_BYTES
            {
                opus_packet_bytes += pkt.data.len();
                opus_packets.push(pkt.data.clone());
            }
        }
    }

    let opus_audio = if let Some((_, channels, pre_skip)) = opus_track_cfg {
        if !opus_packets.is_empty() {
            decode_opus_packets(opus_packets.iter().map(Vec::as_slice), channels, pre_skip).ok()
        } else {
            None
        }
    } else {
        None
    };

    let ext = extract_ext_hint(url_hint).unwrap_or_else(|| "mkv".to_string());
    let audio = opus_audio.or_else(|| decode_audio_symphonia(bytes.to_vec(), Some(&ext)).ok());

    if video_frames.is_empty() && audio.is_none() {
        return Err("No supported AV1/VP9 video or audio track found in WebM/MKV".to_string());
    }

    let audio_dur = audio.as_ref().map(|a| a.duration_secs).unwrap_or(0.0);
    let duration_secs = (max_video_pts + 0.04).max(audio_dur).max(0.1);
    let label = match (video_frames.first(), &audio) {
        (Some(f), Some(a)) => format!(
            "{codec_label} {}x{} + {}Hz",
            f.sprite.width, f.sprite.height, a.sample_rate
        ),
        (Some(f), None) => format!("{codec_label} {}x{}", f.sprite.width, f.sprite.height),
        (None, Some(a)) => format!("Audio {}Hz {}ch", a.sample_rate, a.channels),
        (None, None) => "Media".to_string(),
    };

    Ok(DecodedMedia {
        duration_secs,
        video_frames,
        audio,
        label,
    })
}

const OPUS_SAMPLE_RATE: u32 = 48_000;
const OPUS_MAX_PACKET_SAMPLES: usize = 5760;

fn decode_opus_packets<'a>(
    packets: impl Iterator<Item = &'a [u8]>,
    channels: usize,
    pre_skip: usize,
) -> Result<DecodedAudioTrack, String> {
    if !(1..=2).contains(&channels) {
        return Err(format!("Unsupported Opus channel count: {channels}"));
    }
    let mut decoder = OpusDecoder::new(OPUS_SAMPLE_RATE, channels)
        .map_err(|e| format!("Opus decoder init failed: {e:?}"))?;
    let mut pcm_i16 = vec![0i16; OPUS_MAX_PACKET_SAMPLES * channels];
    let mut out_samples: Vec<f32> = Vec::new();
    let mut remaining_skip = pre_skip;

    for packet in packets {
        if out_samples.len() >= MAX_AUDIO_SAMPLES {
            break;
        }
        if packet.is_empty() {
            continue;
        }
        let Ok(raw_frames) = decoder.decode(packet, &mut pcm_i16, false) else {
            continue;
        };
        let frames_per_ch = raw_frames.min(OPUS_MAX_PACKET_SAMPLES);
        if frames_per_ch == 0 {
            continue;
        }
        let skip_frames = remaining_skip.min(frames_per_ch);
        remaining_skip -= skip_frames;
        let start_idx = skip_frames * channels;
        let end_idx = (frames_per_ch * channels).min(pcm_i16.len());
        let avail = MAX_AUDIO_SAMPLES - out_samples.len();
        for &s in pcm_i16[start_idx..end_idx].iter().take(avail) {
            out_samples.push((s as f32) / 32768.0);
        }
    }

    if out_samples.is_empty() {
        return Err("Opus stream yielded no audio samples".to_string());
    }
    let duration_secs = (out_samples.len() as f32) / (OPUS_SAMPLE_RATE as f32 * channels as f32);
    Ok(DecodedAudioTrack {
        sample_rate: OPUS_SAMPLE_RATE,
        channels: channels as u16,
        samples: out_samples,
        duration_secs,
    })
}

const MP4_MAX_SIBLING_BOXES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mp4VideoCodec {
    Av1,
    Vp9,
    #[cfg(feature = "h264")]
    H264,
}

#[derive(Debug)]
struct Mp4SampleLocation {
    offset: usize,
    len: usize,
    pts_secs: f32,
}

#[derive(Debug)]
struct Mp4VideoTrack {
    codec: Mp4VideoCodec,
    samples: Vec<Mp4SampleLocation>,
    #[cfg(feature = "h264")]
    avcc_sps_pps: Vec<u8>,
    #[cfg(feature = "h264")]
    nal_length_size: usize,
}

type Mp4BoxSpan = ([u8; 4], usize, usize, usize);

fn iter_mp4_boxes(slice: &[u8]) -> Result<Vec<([u8; 4], usize, usize)>, String> {
    Ok(iter_mp4_boxes_with_starts(slice)?
        .into_iter()
        .map(|(kind, _box_start, body_start, end)| (kind, body_start, end))
        .collect())
}

fn iter_mp4_boxes_with_starts(slice: &[u8]) -> Result<Vec<Mp4BoxSpan>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= slice.len() {
        if out.len() >= MP4_MAX_SIBLING_BOXES {
            return Err("MP4 box table limit exceeded".to_string());
        }
        let size32 = u32::from_be_bytes([slice[pos], slice[pos + 1], slice[pos + 2], slice[pos + 3]])
            as u64;
        let kind: [u8; 4] = [slice[pos + 4], slice[pos + 5], slice[pos + 6], slice[pos + 7]];
        let (header_len, total_size) = match size32 {
            0 => (8usize, (slice.len() - pos) as u64),
            1 => {
                if pos + 16 > slice.len() {
                    return Err("Truncated MP4 extended box header".to_string());
                }
                let large = u64::from_be_bytes(
                    slice[pos + 8..pos + 16]
                        .try_into()
                        .map_err(|_| "Invalid largesize")?,
                );
                if large < 16 {
                    return Err("Invalid MP4 largesize box".to_string());
                }
                (16usize, large)
            }
            n if n < 8 => return Err(format!("Invalid MP4 box size {n}")),
            n => (8usize, n),
        };
        let end_u64 = (pos as u64)
            .checked_add(total_size)
            .ok_or_else(|| "MP4 box size overflow".to_string())?;
        if end_u64 > slice.len() as u64 {
            return Err("MP4 box extends past container EOF".to_string());
        }
        let end = end_u64 as usize;
        let body_start = pos + header_len;
        if end < body_start {
            return Err("Invalid MP4 box bounds".to_string());
        }
        out.push((kind, pos, body_start, end));
        pos = end;
    }
    Ok(out)
}

fn read_be_u32(data: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    data.get(off..end)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_be_bytes)
}

fn read_be_u64(data: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    data.get(off..end)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_be_bytes)
}

fn parse_mp4_mdhd_timescale(mdhd: &[u8]) -> u32 {
    let Some(&version) = mdhd.first() else {
        return 1000;
    };
    if version == 1 {
        read_be_u32(mdhd, 20).filter(|&t| t > 0).unwrap_or(1000)
    } else {
        read_be_u32(mdhd, 12).filter(|&t| t > 0).unwrap_or(1000)
    }
}

#[cfg(feature = "h264")]
fn parse_avcc_config(avcc: &[u8]) -> (usize, Vec<u8>) {
    let mut annexb = Vec::new();
    if avcc.len() < 7 {
        return (4, annexb);
    }
    let nal_len_size = ((avcc[4] & 0x03) as usize) + 1;
    let num_sps = (avcc[5] & 0x1F) as usize;
    let mut off = 6usize;
    for _ in 0..num_sps {
        if off + 2 > avcc.len() {
            return (nal_len_size, annexb);
        }
        let len = u16::from_be_bytes([avcc[off], avcc[off + 1]]) as usize;
        off += 2;
        if off + len > avcc.len() {
            return (nal_len_size, annexb);
        }
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&avcc[off..off + len]);
        off += len;
    }
    if off >= avcc.len() {
        return (nal_len_size, annexb);
    }
    let num_pps = avcc[off] as usize;
    off += 1;
    for _ in 0..num_pps {
        if off + 2 > avcc.len() {
            break;
        }
        let len = u16::from_be_bytes([avcc[off], avcc[off + 1]]) as usize;
        off += 2;
        if off + len > avcc.len() {
            break;
        }
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&avcc[off..off + len]);
        off += len;
    }
    (nal_len_size, annexb)
}

#[cfg(feature = "h264")]
fn avcc_sample_to_annexb(sample: &[u8], nal_len_size: usize, prefix: &[u8], prepend_prefix: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(sample.len() + if prepend_prefix { prefix.len() } else { 0 } + 16);
    if prepend_prefix && !prefix.is_empty() {
        out.extend_from_slice(prefix);
    }
    let mut pos = 0usize;
    let nlen = nal_len_size.clamp(1, 4);
    while pos + nlen <= sample.len() {
        let mut size = 0usize;
        for &b in &sample[pos..pos + nlen] {
            size = (size << 8) | (b as usize);
        }
        pos += nlen;
        if size == 0 || pos.saturating_add(size) > sample.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&sample[pos..pos + size]);
        pos += size;
    }
    out
}

fn parse_mp4_stbl(stbl: &[u8], timescale: u32, total_len: usize) -> Result<Option<Mp4VideoTrack>, String> {
    let boxes = iter_mp4_boxes(stbl)?;
    let mut stsd: Option<&[u8]> = None;
    let mut stts: Option<&[u8]> = None;
    let mut stsz: Option<&[u8]> = None;
    let mut stsc: Option<&[u8]> = None;
    let mut stco: Option<&[u8]> = None;
    let mut co64: Option<&[u8]> = None;

    for (kind, s, e) in boxes {
        match &kind {
            b"stsd" => stsd = Some(&stbl[s..e]),
            b"stts" => stts = Some(&stbl[s..e]),
            b"stsz" => stsz = Some(&stbl[s..e]),
            b"stsc" => stsc = Some(&stbl[s..e]),
            b"stco" => stco = Some(&stbl[s..e]),
            b"co64" => co64 = Some(&stbl[s..e]),
            _ => {}
        }
    }

    let Some(stsd_data) = stsd else {
        return Ok(None);
    };
    if stsd_data.len() < 16 {
        return Ok(None);
    }
    let entry_count = read_be_u32(stsd_data, 4).unwrap_or(0);
    if entry_count == 0 {
        return Ok(None);
    }
    let entry_boxes = iter_mp4_boxes(&stsd_data[8..])?;
    #[allow(unused_variables)]
    let Some((codec_fourcc, entry_s, entry_e)) = entry_boxes.first().copied() else {
        return Ok(None);
    };

    #[cfg(feature = "h264")]
    let (codec, nal_length_size, avcc_sps_pps) = match &codec_fourcc {
        b"av01" => (Mp4VideoCodec::Av1, 4usize, Vec::new()),
        b"vp09" => (Mp4VideoCodec::Vp9, 4usize, Vec::new()),
        b"avc1" | b"avc3" => {
            let entry_slice = &stsd_data[8 + entry_s..8 + entry_e];
            let mut found = (4usize, Vec::new());
            if entry_slice.len() > 78 {
                if let Ok(sub_boxes) = iter_mp4_boxes(&entry_slice[78..]) {
                    for (sk, ss, se) in sub_boxes {
                        if &sk == b"avcC" {
                            found = parse_avcc_config(&entry_slice[78 + ss..78 + se]);
                            break;
                        }
                    }
                }
            }
            (Mp4VideoCodec::H264, found.0, found.1)
        }
        _ => return Ok(None),
    };
    #[cfg(not(feature = "h264"))]
    let codec = match &codec_fourcc {
        b"av01" => Mp4VideoCodec::Av1,
        b"vp09" => Mp4VideoCodec::Vp9,
        _ => return Ok(None),
    };

    let Some(stsz_data) = stsz else {
        return Ok(None);
    };
    if stsz_data.len() < 12 {
        return Ok(None);
    }
    let uniform_size = read_be_u32(stsz_data, 4).unwrap_or(0) as usize;
    let total_samples = read_be_u32(stsz_data, 8).unwrap_or(0) as usize;
    let sample_cap = total_samples.min(MAX_VIDEO_FRAMES);
    if sample_cap == 0 {
        return Ok(Some(Mp4VideoTrack {
            codec,
            samples: Vec::new(),
            #[cfg(feature = "h264")]
            avcc_sps_pps,
            #[cfg(feature = "h264")]
            nal_length_size,
        }));
    }

    let mut sample_sizes = Vec::with_capacity(sample_cap);
    if uniform_size > 0 {
        sample_sizes.resize(sample_cap, uniform_size);
    } else {
        for i in 0..sample_cap {
            let Some(sz) = read_be_u32(stsz_data, 12 + i * 4) else {
                break;
            };
            sample_sizes.push(sz as usize);
        }
    }

    let mut chunk_offsets: Vec<usize> = Vec::new();
    if let Some(stco_data) = stco {
        let count = read_be_u32(stco_data, 4).unwrap_or(0) as usize;
        for i in 0..count.min(MAX_VIDEO_FRAMES) {
            if let Some(off) = read_be_u32(stco_data, 8 + i * 4) {
                chunk_offsets.push(off as usize);
            }
        }
    } else if let Some(co64_data) = co64 {
        let count = read_be_u32(co64_data, 4).unwrap_or(0) as usize;
        for i in 0..count.min(MAX_VIDEO_FRAMES) {
            if let Some(off) = read_be_u64(co64_data, 8 + i * 8).and_then(|v| usize::try_from(v).ok()) {
                chunk_offsets.push(off);
            }
        }
    }
    if chunk_offsets.is_empty() {
        return Ok(None);
    }

    let mut stsc_runs: Vec<(usize, usize)> = Vec::new();
    if let Some(stsc_data) = stsc {
        let count = read_be_u32(stsc_data, 4).unwrap_or(0) as usize;
        for i in 0..count.min(MAX_VIDEO_FRAMES) {
            let base = 8 + i * 12;
            if let (Some(fc), Some(spc)) = (read_be_u32(stsc_data, base), read_be_u32(stsc_data, base + 4)) {
                if fc >= 1 && spc >= 1 {
                    stsc_runs.push((fc as usize - 1, spc as usize));
                }
            }
        }
    }
    if stsc_runs.is_empty() {
        stsc_runs.push((0, 1));
    }

    let mut pts_ticks: Vec<u64> = Vec::with_capacity(sample_sizes.len());
    if let Some(stts_data) = stts {
        let count = read_be_u32(stts_data, 4).unwrap_or(0) as usize;
        let mut cur_tick = 0u64;
        for i in 0..count.min(MAX_VIDEO_FRAMES) {
            let base = 8 + i * 8;
            let (Some(sc), Some(delta)) = (read_be_u32(stts_data, base), read_be_u32(stts_data, base + 4)) else {
                break;
            };
            for _ in 0..(sc as usize).min(sample_sizes.len() - pts_ticks.len()) {
                pts_ticks.push(cur_tick);
                cur_tick = cur_tick.saturating_add(delta as u64);
            }
            if pts_ticks.len() >= sample_sizes.len() {
                break;
            }
        }
    }

    let mut samples = Vec::new();
    let mut sample_idx = 0usize;
    for (chunk_idx, &chunk_base) in chunk_offsets.iter().enumerate() {
        if sample_idx >= sample_sizes.len() {
            break;
        }
        let spc = stsc_runs
            .iter()
            .rev()
            .find(|(fc, _)| chunk_idx >= *fc)
            .map(|(_, s)| *s)
            .unwrap_or(1);
        let mut cursor = chunk_base;
        for _ in 0..spc {
            if sample_idx >= sample_sizes.len() {
                break;
            }
            let len = sample_sizes[sample_idx];
            let end = cursor
                .checked_add(len)
                .ok_or_else(|| "MP4 sample offset overflow".to_string())?;
            if end > total_len {
                return Err("MP4 sample points past EOF".to_string());
            }
            let tick = pts_ticks.get(sample_idx).copied().unwrap_or(sample_idx as u64 * (timescale as u64 / 30).max(1));
            samples.push(Mp4SampleLocation {
                offset: cursor,
                len,
                pts_secs: (tick as f64 / timescale as f64) as f32,
            });
            cursor = end;
            sample_idx += 1;
        }
    }

    Ok((!samples.is_empty()).then_some(Mp4VideoTrack {
        codec,
        samples,
        #[cfg(feature = "h264")]
        avcc_sps_pps,
        #[cfg(feature = "h264")]
        nal_length_size,
    }))
}

fn parse_mp4_tkhd_id(tkhd: &[u8]) -> Option<u32> {
    let version = *tkhd.first()?;
    if version == 1 {
        read_be_u32(tkhd, 20)
    } else {
        read_be_u32(tkhd, 12)
    }
}

fn parse_mp4_moof_samples(
    bytes: &[u8],
    video_track_id: u32,
    timescale: u32,
    trex_dur: u32,
    trex_size: u32,
) -> Result<Vec<Mp4SampleLocation>, String> {
    let mut samples = Vec::new();
    for (kind, box_start, body_start, end) in iter_mp4_boxes_with_starts(bytes)? {
        if &kind != b"moof" {
            continue;
        }
        if samples.len() >= MAX_VIDEO_FRAMES {
            break;
        }
        let moof = &bytes[body_start..end];
        for (tk, ts, te) in iter_mp4_boxes(moof)? {
            if &tk != b"traf" {
                continue;
            }
            let traf = &moof[ts..te];
            let mut tfhd_track = 0u32;
            let mut base_data_offset = box_start as u64;
            let mut def_dur = trex_dur.max(1);
            let mut def_size = trex_size;
            let mut base_decode_time = 0u64;
            let mut truns: Vec<&[u8]> = Vec::new();

            for (fk, fs, fe) in iter_mp4_boxes(traf)? {
                let fdata = &traf[fs..fe];
                match &fk {
                    b"tfhd" if fdata.len() >= 8 => {
                        let flags = u32::from_be_bytes([0, fdata[1], fdata[2], fdata[3]]);
                        tfhd_track = read_be_u32(fdata, 4).unwrap_or(0);
                        let mut off = 8usize;
                        if flags & 0x01 != 0 {
                            if let Some(bdo) = read_be_u64(fdata, off) {
                                base_data_offset = bdo;
                            }
                            off += 8;
                        }
                        if flags & 0x02 != 0 {
                            off += 4;
                        }
                        if flags & 0x08 != 0 {
                            if let Some(d) = read_be_u32(fdata, off) {
                                def_dur = d.max(1);
                            }
                            off += 4;
                        }
                        if flags & 0x10 != 0 {
                            if let Some(sz) = read_be_u32(fdata, off) {
                                def_size = sz;
                            }
                        }
                    }
                    b"tfdt" if fdata.len() >= 8 => {
                        let version = fdata[0];
                        base_decode_time = if version == 1 {
                            read_be_u64(fdata, 4).unwrap_or(0)
                        } else {
                            read_be_u32(fdata, 4).unwrap_or(0) as u64
                        };
                    }
                    b"trun" if fdata.len() >= 8 => truns.push(fdata),
                    _ => {}
                }
            }
            if tfhd_track != video_track_id {
                continue;
            }
            let mut cur_tick = base_decode_time;
            let mut cursor_u64 = base_data_offset;
            for trun in truns {
                let flags = u32::from_be_u32_partial(trun);
                let count = read_be_u32(trun, 4).unwrap_or(0) as usize;
                let mut off = 8usize;
                if flags & 0x01 != 0 {
                    let Some(doff_raw) = read_be_u32(trun, off) else {
                        break;
                    };
                    let doff = doff_raw as i32 as i64;
                    let resolved_i128 = i128::from(base_data_offset) + i128::from(doff);
                    let Ok(resolved) = u64::try_from(resolved_i128) else {
                        return Err("Negative/overflow fragmented MP4 trun offset".to_string());
                    };
                    cursor_u64 = resolved;
                    off += 4;
                }
                if flags & 0x04 != 0 {
                    off += 4;
                }
                for _ in 0..count {
                    if samples.len() >= MAX_VIDEO_FRAMES {
                        break;
                    }
                    let dur = if flags & 0x100 != 0 {
                        let Some(d) = read_be_u32(trun, off) else {
                            break;
                        };
                        off += 4;
                        d
                    } else {
                        def_dur
                    };
                    let sz = if flags & 0x200 != 0 {
                        let Some(s) = read_be_u32(trun, off) else {
                            break;
                        };
                        off += 4;
                        s
                    } else {
                        def_size
                    };
                    if flags & 0x400 != 0 {
                        off += 4;
                    }
                    let cts_off: i64 = if flags & 0x800 != 0 {
                        let Some(c) = read_be_u32(trun, off) else {
                            break;
                        };
                        off += 4;
                        c as i32 as i64
                    } else {
                        0
                    };
                    let Some(offset_usize) = usize::try_from(cursor_u64).ok() else {
                        return Err("Fragmented MP4 offset overflow".to_string());
                    };
                    let len = sz as usize;
                    let end = offset_usize
                        .checked_add(len)
                        .ok_or_else(|| "Fragmented MP4 sample overflow".to_string())?;
                    if end > bytes.len() {
                        return Err("Fragmented MP4 sample points past EOF".to_string());
                    }
                    let pts_ticks = (cur_tick as i64).saturating_add(cts_off).max(0) as f64;
                    samples.push(Mp4SampleLocation {
                        offset: offset_usize,
                        len,
                        pts_secs: (pts_ticks / timescale.max(1) as f64) as f32,
                    });
                    cursor_u64 = cursor_u64.saturating_add(len as u64);
                    cur_tick = cur_tick.saturating_add(dur as u64);
                }
            }
        }
    }
    Ok(samples)
}

trait BeU32FlagsExt {
    fn from_be_u32_partial(trun: &[u8]) -> u32;
}

impl BeU32FlagsExt for u32 {
    fn from_be_u32_partial(trun: &[u8]) -> u32 {
        u32::from_be_bytes([0, trun[1], trun[2], trun[3]])
    }
}

fn find_mp4_video_track(bytes: &[u8]) -> Result<Option<Mp4VideoTrack>, String> {
    let mut trex_defaults: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut candidate: Option<(Mp4VideoTrack, u32, u32)> = None;
    for (kind, s, e) in iter_mp4_boxes(bytes)? {
        if &kind != b"moov" {
            continue;
        }
        let moov = &bytes[s..e];
        for (tk, ts, te) in iter_mp4_boxes(moov)? {
            if &tk == b"mvex" {
                let mvex = &moov[ts..te];
                for (ek, es, ee) in iter_mp4_boxes(mvex)? {
                    if &ek == b"trex" {
                        let trex = &mvex[es..ee];
                        if let (Some(tid), Some(dur), Some(sz)) = (
                            read_be_u32(trex, 4),
                            read_be_u32(trex, 12),
                            read_be_u32(trex, 16),
                        ) {
                            trex_defaults.insert(tid, (dur, sz));
                        }
                    }
                }
            }
        }
        for (tk, ts, te) in iter_mp4_boxes(moov)? {
            if &tk != b"trak" {
                continue;
            }
            let trak = &moov[ts..te];
            let mut track_id = 1u32;
            let mut timescale = 1000u32;
            let mut is_video = false;
            let mut minf_slice: Option<&[u8]> = None;
            for (mk, ms, me) in iter_mp4_boxes(trak)? {
                match &mk {
                    b"tkhd" => {
                        if let Some(id) = parse_mp4_tkhd_id(&trak[ms..me]) {
                            track_id = id;
                        }
                    }
                    b"mdia" => {
                        let mdia = &trak[ms..me];
                        for (dk, ds, de) in iter_mp4_boxes(mdia)? {
                            match &dk {
                                b"mdhd" => timescale = parse_mp4_mdhd_timescale(&mdia[ds..de]),
                                b"hdlr" => {
                                    let hdlr = &mdia[ds..de];
                                    if hdlr.len() >= 12 && &hdlr[8..12] == b"vide" {
                                        is_video = true;
                                    }
                                }
                                b"minf" => minf_slice = Some(&mdia[ds..de]),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !is_video {
                continue;
            }
            if let Some(minf) = minf_slice {
                for (sk, ss, se) in iter_mp4_boxes(minf)? {
                    if &sk == b"stbl" {
                        if let Some(track) = parse_mp4_stbl(&minf[ss..se], timescale, bytes.len())? {
                            if !track.samples.is_empty() {
                                return Ok(Some(track));
                            }
                            candidate = Some((track, track_id, timescale));
                        }
                    }
                }
            }
        }
    }
    if let Some((mut track, tid, ts)) = candidate {
        let (trex_dur, trex_sz) = trex_defaults.get(&tid).copied().unwrap_or((1, 0));
        let moof_samples = parse_mp4_moof_samples(bytes, tid, ts, trex_dur, trex_sz)?;
        if !moof_samples.is_empty() {
            track.samples = moof_samples;
            return Ok(Some(track));
        }
    }
    Ok(None)
}

#[cfg(feature = "h264")]
fn h264_yuv_to_sprite(yuv: &DecodedYUV<'_>) -> Result<RgbaSprite, String> {
    let (w, h) = yuv.dimensions();
    if w == 0 || h == 0 || w > MAX_MEDIA_WIDTH as usize || h > MAX_MEDIA_HEIGHT as usize {
        return Err(format!("Unsupported H.264 dimensions: {w}x{h}"));
    }
    let rgba_len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "H.264 frame RGBA overflow".to_string())?;
    let mut rgba = vec![0u8; rgba_len];
    yuv.write_rgba8(&mut rgba);
    Ok(RgbaSprite {
        width: w,
        height: h,
        rgba,
    })
}

fn decode_mp4_video(bytes: &[u8]) -> Result<DecodedMedia, String> {
    let track_opt = find_mp4_video_track(bytes)?;
    let mut video_frames = Vec::new();
    let mut total_rgba_bytes = 0usize;
    let mut max_video_pts = 0.0f32;
    let mut codec_name = "MP4";

    if let Some(track) = track_opt {
        match track.codec {
            Mp4VideoCodec::Av1 => {
                codec_name = "AV1";
                let mut decoder =
                    Av1Decoder::new().map_err(|e| format!("AV1 decoder init failed: {e:?}"))?;
                for sample in &track.samples {
                    if video_frames.len() >= MAX_VIDEO_FRAMES
                        || total_rgba_bytes >= MAX_VIDEO_RGBA_BYTES
                    {
                        break;
                    }
                    let pkt = &bytes[sample.offset..sample.offset + sample.len];
                    max_video_pts = max_video_pts.max(sample.pts_secs);
                    if let Ok(Some(frame)) = decoder.decode(pkt) {
                        if !push_video_frame_bounded(
                            &mut video_frames,
                            &mut total_rgba_bytes,
                            sample.pts_secs,
                            av1_frame_to_sprite(&frame)?,
                        ) {
                            break;
                        }
                    }
                }
                if let Ok(flushed) = decoder.flush() {
                    for frame in flushed {
                        if !push_video_frame_bounded(
                            &mut video_frames,
                            &mut total_rgba_bytes,
                            max_video_pts,
                            av1_frame_to_sprite(&frame)?,
                        ) {
                            break;
                        }
                    }
                }
            }
            Mp4VideoCodec::Vp9 => {
                codec_name = "VP9";
                let mut decoder = Vp9Decoder::new();
                for sample in &track.samples {
                    if video_frames.len() >= MAX_VIDEO_FRAMES
                        || total_rgba_bytes >= MAX_VIDEO_RGBA_BYTES
                    {
                        break;
                    }
                    let pkt = &bytes[sample.offset..sample.offset + sample.len];
                    max_video_pts = max_video_pts.max(sample.pts_secs);
                    if let Ok(decoded_list) = decoder.decode_frame(pkt) {
                        for decoded in decoded_list {
                            if let Some(frame) = decoded.frame {
                                if !push_video_frame_bounded(
                                    &mut video_frames,
                                    &mut total_rgba_bytes,
                                    sample.pts_secs,
                                    vp9_frame_to_sprite(&frame)?,
                                ) {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            #[cfg(feature = "h264")]
            Mp4VideoCodec::H264 => {
                codec_name = "H.264";
                let mut decoder =
                    H264Decoder::new().map_err(|e| format!("H.264 decoder init failed: {e}"))?;
                for (idx, sample) in track.samples.iter().enumerate() {
                    if video_frames.len() >= MAX_VIDEO_FRAMES
                        || total_rgba_bytes >= MAX_VIDEO_RGBA_BYTES
                    {
                        break;
                    }
                    let raw = &bytes[sample.offset..sample.offset + sample.len];
                    let annexb = avcc_sample_to_annexb(
                        raw,
                        track.nal_length_size,
                        &track.avcc_sps_pps,
                        idx == 0,
                    );
                    max_video_pts = max_video_pts.max(sample.pts_secs);
                    if let Ok(Some(yuv)) = decoder.decode(&annexb) {
                        if !push_video_frame_bounded(
                            &mut video_frames,
                            &mut total_rgba_bytes,
                            sample.pts_secs,
                            h264_yuv_to_sprite(&yuv)?,
                        ) {
                            break;
                        }
                    }
                }
                if let Ok(flushed) = decoder.flush_remaining() {
                    for yuv in flushed {
                        if !push_video_frame_bounded(
                            &mut video_frames,
                            &mut total_rgba_bytes,
                            max_video_pts,
                            h264_yuv_to_sprite(&yuv)?,
                        ) {
                            break;
                        }
                    }
                }
            }
        }
    }

    let audio = decode_audio_symphonia(bytes.to_vec(), Some("mp4")).ok();
    if video_frames.is_empty() && audio.is_none() {
        return Err("No supported video (AV1/VP9/H.264) or audio track found in MP4".to_string());
    }

    let audio_dur = audio.as_ref().map(|a| a.duration_secs).unwrap_or(0.0);
    let duration_secs = (max_video_pts + 0.04).max(audio_dur).max(0.1);
    let label = match (video_frames.first(), &audio) {
        (Some(f), Some(a)) => format!(
            "{codec_name} {}x{} + {}Hz",
            f.sprite.width, f.sprite.height, a.sample_rate
        ),
        (Some(f), None) => format!("{codec_name} {}x{}", f.sprite.width, f.sprite.height),
        (None, Some(a)) => format!("Audio {}Hz {}ch", a.sample_rate, a.channels),
        (None, None) => "MP4 Media".to_string(),
    };

    Ok(DecodedMedia {
        duration_secs,
        video_frames,
        audio,
        label,
    })
}

fn looks_mpegts(bytes: &[u8]) -> bool {
    if bytes.len() < 188 {
        return false;
    }
    for start in 0..bytes.len().min(376) {
        if bytes[start] == 0x47
            && (bytes.len() == start + 188 || bytes.get(start + 188) == Some(&0x47))
        {
            return true;
        }
    }
    false
}

fn mpegts_parse_pat(payload: &[u8]) -> Option<u16> {
    if payload.is_empty() {
        return None;
    }
    let ptr = payload[0] as usize;
    let sec = payload.get(1 + ptr..)?;
    if sec.len() < 12 || sec[0] != 0x00 {
        return None;
    }
    let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize))
        .min(sec.len().saturating_sub(3));
    let body = sec.get(8..3 + sec_len)?;
    let mut off = 0usize;
    while off + 4 <= body.len() {
        let prog_num = u16::from_be_bytes([body[off], body[off + 1]]);
        let pid = (((body[off + 2] & 0x1F) as u16) << 8) | (body[off + 3] as u16);
        if prog_num != 0 && pid != 0 {
            return Some(pid);
        }
        off += 4;
    }
    None
}

fn mpegts_parse_pmt(payload: &[u8]) -> (Option<(u16, &'static str)>, Option<u16>) {
    let mut audio_pid = None;
    let mut video_pid = None;
    if payload.is_empty() {
        return (None, None);
    }
    let ptr = payload[0] as usize;
    let Some(sec) = payload.get(1 + ptr..) else {
        return (None, None);
    };
    if sec.len() < 12 || sec[0] != 0x02 {
        return (None, None);
    }
    let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize))
        .min(sec.len().saturating_sub(3));
    let Some(body) = sec.get(..3 + sec_len) else {
        return (None, None);
    };
    if body.len() < 12 {
        return (None, None);
    }
    let prog_info_len = (((body[10] & 0x0F) as usize) << 8) | (body[11] as usize);
    let mut off = 12 + prog_info_len;
    while off + 5 <= body.len() {
        let stream_type = body[off];
        let elem_pid = (((body[off + 1] & 0x1F) as u16) << 8) | (body[off + 2] as u16);
        let es_info_len = (((body[off + 3] & 0x0F) as usize) << 8) | (body[off + 4] as usize);
        match stream_type {
            0x0F if audio_pid.is_none() => audio_pid = Some((elem_pid, "aac")),
            0x03 | 0x04 if audio_pid.is_none() => audio_pid = Some((elem_pid, "mp3")),
            0x1B if video_pid.is_none() => video_pid = Some(elem_pid),
            _ => {}
        }
        off = off.saturating_add(5 + es_info_len);
    }
    (audio_pid, video_pid)
}

fn strip_pes_header(payload: &[u8], pusi: bool) -> &[u8] {
    if !pusi || payload.len() < 9 || payload[0] != 0 || payload[1] != 0 || payload[2] != 1 {
        return payload;
    }
    let hdr_len = 9 + (payload[8] as usize);
    payload.get(hdr_len..).unwrap_or(&[])
}

fn extract_mpegts_elementary_streams(
    bytes: &[u8],
) -> (Vec<u8>, Option<&'static str>, Vec<u8>) {
    const MAX_ES_BYTES: usize = 16 * 1024 * 1024;
    let mut start = 0usize;
    while start + 188 <= bytes.len() {
        if bytes[start] == 0x47
            && (start + 188 == bytes.len() || bytes.get(start + 188) == Some(&0x47))
        {
            break;
        }
        start += 1;
    }
    let mut pmt_pid: Option<u16> = None;
    let mut audio_pid: Option<(u16, &'static str)> = None;
    let mut video_pid: Option<u16> = None;
    let mut audio_es = Vec::new();
    let mut video_es = Vec::new();

    let mut pos = start;
    while pos + 188 <= bytes.len() {
        let pkt = &bytes[pos..pos + 188];
        pos += 188;
        if pkt[0] != 0x47 {
            continue;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
        let payload_off = match afc {
            0 | 2 => continue,
            1 => 4,
            _ => 5 + (pkt[4] as usize),
        };
        if payload_off >= 188 {
            continue;
        }
        let payload = &pkt[payload_off..];
        if pid == 0 && pmt_pid.is_none() {
            pmt_pid = mpegts_parse_pat(payload);
        } else if Some(pid) == pmt_pid && (audio_pid.is_none() || video_pid.is_none()) {
            let (ap, vp) = mpegts_parse_pmt(payload);
            if audio_pid.is_none() {
                audio_pid = ap;
            }
            if video_pid.is_none() {
                video_pid = vp;
            }
        } else if audio_pid.map(|(p, _)| p == pid).unwrap_or(false) {
            let es = strip_pes_header(payload, pusi);
            let rem = MAX_ES_BYTES.saturating_sub(audio_es.len());
            if rem > 0 {
                audio_es.extend_from_slice(&es[..es.len().min(rem)]);
            }
        } else if Some(pid) == video_pid {
            let es = strip_pes_header(payload, pusi);
            let rem = MAX_ES_BYTES.saturating_sub(video_es.len());
            if rem > 0 {
                video_es.extend_from_slice(&es[..es.len().min(rem)]);
            }
        }
    }
    (audio_es, audio_pid.map(|(_, h)| h), video_es)
}

fn decode_mpegts_ts(bytes: &[u8]) -> Result<DecodedMedia, String> {
    let (audio_es, audio_hint, video_es) = extract_mpegts_elementary_streams(bytes);
    let audio = if !audio_es.is_empty() {
        decode_audio_symphonia(audio_es, audio_hint).ok()
    } else {
        None
    };

    #[cfg(not(feature = "h264"))]
    let _ = &video_es;
    #[cfg_attr(not(feature = "h264"), allow(unused_mut))]
    let mut video_frames: Vec<DecodedVideoFrame> = Vec::new();
    #[cfg(feature = "h264")]
    if !video_es.is_empty() {
        let mut total_rgba_bytes = 0usize;
        if let Ok(mut decoder) = H264Decoder::new() {
            let mut pts = 0.0f32;
            for chunk in video_es.split_inclusive(|_| false) {
                if let Ok(Some(yuv)) = decoder.decode(chunk) {
                    if let Ok(sprite) = h264_yuv_to_sprite(&yuv) {
                        if !push_video_frame_bounded(&mut video_frames, &mut total_rgba_bytes, pts, sprite) {
                            break;
                        }
                        pts += 1.0 / 30.0;
                    }
                }
            }
            if let Ok(flushed) = decoder.flush_remaining() {
                for yuv in flushed {
                    if let Ok(sprite) = h264_yuv_to_sprite(&yuv) {
                        if !push_video_frame_bounded(&mut video_frames, &mut total_rgba_bytes, pts, sprite) {
                            break;
                        }
                        pts += 1.0 / 30.0;
                    }
                }
            }
        }
    }

    if video_frames.is_empty() && audio.is_none() {
        return Err("No playable audio or H.264 stream in MPEG-TS segment".to_string());
    }
    let duration_secs = audio
        .as_ref()
        .map(|a| a.duration_secs)
        .unwrap_or_else(|| (video_frames.len() as f32 / 30.0).max(0.5));
    let label = match (video_frames.first(), &audio) {
        (Some(f), Some(a)) => format!("TS H.264 {}x{} + {}Hz", f.sprite.width, f.sprite.height, a.sample_rate),
        (Some(f), None) => format!("TS H.264 {}x{}", f.sprite.width, f.sprite.height),
        (None, Some(a)) => format!("TS Audio {}Hz {}ch", a.sample_rate, a.channels),
        (None, None) => "MPEG-TS".to_string(),
    };
    Ok(DecodedMedia {
        duration_secs,
        video_frames,
        audio,
        label,
    })
}

fn decode_audio_symphonia(
    bytes: Vec<u8>,
    ext_hint: Option<&str>,
) -> Result<DecodedAudioTrack, String> {
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = ext_hint {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("Audio probe failed: {e}"))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "No supported audio track found".to_string())?;
    let track_id = track.id;
    let track_params = track.codec_params.clone();

    let mut decoder = symphonia::default::get_codecs()
        .make(&track_params, &DecoderOptions::default())
        .map_err(|e| format!("Audio decoder init failed: {e}"))?;

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut out_samples: Vec<f32> = Vec::new();
    let mut sample_rate = track_params.sample_rate.unwrap_or(44_100);
    let mut channels = track_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(2);

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(ref err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => break,
            Err(_) => break,
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                sample_rate = spec.rate;
                channels = spec.channels.count().max(1) as u16;
                let buf = sample_buf.get_or_insert_with(|| {
                    SampleBuffer::<f32>::new(decoded.capacity() as u64, spec)
                });
                if buf.capacity() < decoded.capacity() * channels as usize {
                    *buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
                }
                buf.copy_interleaved_ref(decoded);
                let slice = buf.samples();
                let remaining = MAX_AUDIO_SAMPLES.saturating_sub(out_samples.len());
                if remaining == 0 {
                    break;
                }
                let take = slice.len().min(remaining);
                out_samples.extend_from_slice(&slice[..take]);
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(_) => break,
        }
    }

    if out_samples.is_empty() {
        return Err("Audio stream decoded zero samples".to_string());
    }

    let total_frames = out_samples.len() as f32 / (channels.max(1) as f32);
    let duration_secs = (total_frames / sample_rate.max(1) as f32).max(0.05);
    Ok(DecodedAudioTrack {
        sample_rate: sample_rate.max(1),
        channels: channels.max(1),
        samples: out_samples,
        duration_secs,
    })
}

fn vp9_plane_len(plane: &Vp9PlaneData) -> usize {
    match plane {
        Vp9PlaneData::U8(v) => v.len(),
        Vp9PlaneData::U16(v) => v.len(),
    }
}

fn vp9_plane_sample(plane: &Vp9PlaneData, idx: usize, shift: u8, default: u8) -> u8 {
    match plane {
        Vp9PlaneData::U8(v) => v.get(idx).copied().unwrap_or(default),
        Vp9PlaneData::U16(v) => v
            .get(idx)
            .map(|&s| ((s >> shift) & 0xFF) as u8)
            .unwrap_or(default),
    }
}

fn vp9_frame_to_sprite(frame: &Vp9Frame) -> Result<RgbaSprite, String> {
    let w = frame.width;
    let h = frame.height;
    if w == 0 || h == 0 || w > MAX_MEDIA_WIDTH || h > MAX_MEDIA_HEIGHT {
        return Err(format!("VP9 frame {w}x{h} exceeds media dimension bounds"));
    }
    let w_usize = w as usize;
    let h_usize = h as usize;
    let mut rgba = vec![0u8; w_usize * h_usize * 4];
    let sub_x = (frame.subsampling_x as usize).min(1);
    let sub_y = (frame.subsampling_y as usize).min(1);
    let cw = (w_usize + (1 << sub_x) - 1) >> sub_x;
    let ch = (h_usize + (1 << sub_y) - 1) >> sub_y;
    let y_stride = (vp9_plane_len(&frame.y) / h_usize.max(1)).max(w_usize);
    let u_stride = (vp9_plane_len(&frame.u) / ch.max(1)).max(cw);
    let v_stride = (vp9_plane_len(&frame.v) / ch.max(1)).max(cw);
    let shift = frame.bit_depth.saturating_sub(8).min(8);

    for py in 0..h_usize {
        let cy = (py >> sub_y).min(ch.saturating_sub(1));
        for px in 0..w_usize {
            let cx = (px >> sub_x).min(cw.saturating_sub(1));
            let y = vp9_plane_sample(&frame.y, py * y_stride + px, shift, 16);
            let u = vp9_plane_sample(&frame.u, cy * u_stride + cx, shift, 128);
            let v = vp9_plane_sample(&frame.v, cy * v_stride + cx, shift, 128);
            let (r, g, b) = yuv_to_rgb_bt601(y, u, v, false);
            let dst = (py * w_usize + px) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = 255;
        }
    }
    Ok(RgbaSprite {
        width: w_usize,
        height: h_usize,
        rgba,
    })
}

fn av1_frame_to_sprite(frame: &Av1Frame) -> Result<RgbaSprite, String> {
    let w = frame.width();
    let h = frame.height();
    if w == 0 || h == 0 || w > MAX_MEDIA_WIDTH || h > MAX_MEDIA_HEIGHT {
        return Err(format!("AV1 frame {w}x{h} exceeds media dimension bounds"));
    }
    let w_usize = w as usize;
    let h_usize = h as usize;
    let mut rgba = vec![0u8; w_usize * h_usize * 4];

    let layout = frame.pixel_layout();
    let (sub_x, sub_y) = match layout {
        PixelLayout::I400 | PixelLayout::I444 => (0usize, 0usize),
        PixelLayout::I422 => (1, 0),
        PixelLayout::I420 => (1, 1),
    };
    let full_range = matches!(frame.color_info().color_range, ColorRange::Full);

    match frame.planes() {
        Planes::Depth8(planes) => {
            let y_p = planes.y();
            let u_p = planes.u();
            let v_p = planes.v();
            for py in 0..h_usize {
                let y_row = y_p.row(py);
                let cy = py >> sub_y;
                let u_row = u_p.as_ref().map(|p| p.row(cy.min(p.height().saturating_sub(1))));
                let v_row = v_p.as_ref().map(|p| p.row(cy.min(p.height().saturating_sub(1))));
                for (px, &y) in y_row.iter().enumerate().take(w_usize) {
                    let cx = px >> sub_x;
                    let u = u_row.and_then(|r| r.get(cx).copied()).unwrap_or(128);
                    let v = v_row.and_then(|r| r.get(cx).copied()).unwrap_or(128);
                    let (r, g, b) = yuv_to_rgb_bt601(y, u, v, full_range);
                    let dst = (py * w_usize + px) * 4;
                    rgba[dst] = r;
                    rgba[dst + 1] = g;
                    rgba[dst + 2] = b;
                    rgba[dst + 3] = 255;
                }
            }
        }
        Planes::Depth16(planes) => {
            let shift = frame.bit_depth().saturating_sub(8).min(8);
            let y_p = planes.y();
            let u_p = planes.u();
            let v_p = planes.v();
            for py in 0..h_usize {
                let cy = py >> sub_y;
                for px in 0..w_usize {
                    let y = ((y_p.pixel(px, py) >> shift) & 0xFF) as u8;
                    let cx = px >> sub_x;
                    let u = u_p
                        .as_ref()
                        .map(|p| ((p.pixel(cx.min(p.width().saturating_sub(1)), cy.min(p.height().saturating_sub(1))) >> shift) & 0xFF) as u8)
                        .unwrap_or(128);
                    let v = v_p
                        .as_ref()
                        .map(|p| ((p.pixel(cx.min(p.width().saturating_sub(1)), cy.min(p.height().saturating_sub(1))) >> shift) & 0xFF) as u8)
                        .unwrap_or(128);
                    let (r, g, b) = yuv_to_rgb_bt601(y, u, v, full_range);
                    let dst = (py * w_usize + px) * 4;
                    rgba[dst] = r;
                    rgba[dst + 1] = g;
                    rgba[dst + 2] = b;
                    rgba[dst + 3] = 255;
                }
            }
        }
    }

    Ok(RgbaSprite {
        width: w_usize,
        height: h_usize,
        rgba,
    })
}

#[inline]
fn yuv_to_rgb_bt601(y: u8, u: u8, v: u8, full_range: bool) -> (u8, u8, u8) {
    let cb = u as i32 - 128;
    let cr = v as i32 - 128;
    let (r, g, b) = if full_range {
        let yf = y as i32;
        (
            yf + ((1436 * cr) >> 10),
            yf - ((352 * cb + 731 * cr) >> 10),
            yf + ((1815 * cb) >> 10),
        )
    } else {
        let c = (y as i32 - 16).max(0);
        let y298 = 298 * c;
        (
            (y298 + 409 * cr + 128) >> 8,
            (y298 - 100 * cb - 208 * cr + 128) >> 8,
            (y298 + 516 * cb + 128) >> 8,
        )
    };
    (
        r.clamp(0, 255) as u8,
        g.clamp(0, 255) as u8,
        b.clamp(0, 255) as u8,
    )
}

#[derive(Debug, Clone, Copy)]
pub struct PlaybackInit {
    pub auto_start: bool,
    pub muted: bool,
    pub volume: f32,
    pub seek_secs: Option<f32>,
}

#[derive(Debug, Clone)]
pub struct MediaRenderSnapshot {
    pub kind: MediaKind,
    pub frame: Option<Arc<RgbaSprite>>,
    pub playing: bool,
    pub muted: bool,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub status_label: String,
}

struct MediaPlayerEntry {
    kind: MediaKind,
    decoded: Option<DecodedMedia>,
    playing: bool,
    muted: bool,
    volume: f32,
    loop_playback: bool,
    position_secs: f32,
    duration_secs: f32,
    last_tick: Instant,
    status_label: String,
    sink: Option<Sink>,
}

struct AudioDevice {
    _stream: OutputStream,
    handle: OutputStreamHandle,
}

#[derive(Default)]
pub struct TabMediaState {
    players: HashMap<NodeId, MediaPlayerEntry>,
    cue_sinks: Vec<Sink>,
    audio_device: Option<AudioDevice>,
    audio_init_failed: bool,
}

impl std::fmt::Debug for TabMediaState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TabMediaState")
            .field("player_count", &self.players.len())
            .finish()
    }
}

impl TabMediaState {
    pub fn reset(&mut self) {
        for (_, mut p) in self.players.drain() {
            if let Some(sink) = p.sink.take() {
                sink.stop();
            }
        }
        for sink in self.cue_sinks.drain(..) {
            sink.stop();
        }
    }

    pub fn play_audio_cue(&mut self, bytes: &[u8], gain: f32) -> Result<(), String> {
        const MAX_CUE_BYTES: usize = 4 * 1024 * 1024;
        if bytes.is_empty() || bytes.len() > MAX_CUE_BYTES {
            return Err("AudioContext cue size outside 1B..4MiB bound".to_string());
        }
        let decoded = decode_media_bytes(bytes, None, None)?;
        let Some(audio) = decoded.audio else {
            return Err("AudioContext buffer had no decodable audio track".to_string());
        };
        self.cue_sinks.retain(|s| !s.empty());
        if self.cue_sinks.len() >= 8 {
            if let Some(oldest) = self.cue_sinks.first() {
                oldest.stop();
            }
            self.cue_sinks.remove(0);
        }
        self.ensure_audio_device();
        if let Some(dev) = self.audio_device.as_ref() {
            if let Ok(sink) = Sink::try_new(&dev.handle) {
                sink.set_volume(if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 1.0 });
                sink.append(SamplesBuffer::new(
                    audio.channels,
                    audio.sample_rate,
                    audio.samples,
                ));
                sink.play();
                self.cue_sinks.push(sink);
            }
        }
        Ok(())
    }

    pub fn populate(
        &mut self,
        doc: &Document,
        base_url: &Url,
        decoded_by_url: &HashMap<String, DecodedMedia>,
        errors_by_url: &HashMap<String, String>,
    ) {
        self.reset();
        for (node_id, node) in doc.nodes.iter().enumerate() {
            let NodeData::Element(el) = &node.data else {
                continue;
            };
            let kind = match el.tag.as_str() {
                "video" => MediaKind::Video,
                "audio" => MediaKind::Audio,
                _ => continue,
            };
            let muted = el.attr("muted").is_some();
            let loop_playback = el.attr("loop").is_some();
            // Security/privacy invariant: autoplay stays disabled until explicit user click.
            let url_opt = resolve_media_element_url(doc, node_id, base_url);
            let url_str = url_opt.as_ref().map(|u| u.as_str().to_string());
            let decoded = url_str
                .as_ref()
                .and_then(|u| decoded_by_url.get(u))
                .cloned();
            let err_label = url_str
                .as_ref()
                .and_then(|u| errors_by_url.get(u))
                .cloned();

            let (duration_secs, status_label) = if let Some(d) = &decoded {
                (d.duration_secs, d.label.clone())
            } else if let Some(err) = err_label {
                (0.0, format!("Blocked/Err: {err}"))
            } else {
                (0.0, "No media source".to_string())
            };

            self.players.insert(
                node_id,
                MediaPlayerEntry {
                    kind,
                    decoded,
                    playing: false,
                    muted,
                    volume: 1.0,
                    loop_playback,
                    position_secs: 0.0,
                    duration_secs,
                    last_tick: Instant::now(),
                    status_label,
                    sink: None,
                },
            );
        }
    }

    pub fn snapshot(&self, node_id: NodeId) -> Option<MediaRenderSnapshot> {
        let p = self.players.get(&node_id)?;
        let frame = p
            .decoded
            .as_ref()
            .and_then(|d| pick_video_frame(&d.video_frames, p.position_secs));
        Some(MediaRenderSnapshot {
            kind: p.kind,
            frame,
            playing: p.playing,
            muted: p.muted,
            position_secs: p.position_secs,
            duration_secs: p.duration_secs,
            status_label: p.status_label.clone(),
        })
    }

    pub fn toggle_play(&mut self, node_id: NodeId) {
        let should_play = self.players.get(&node_id).is_some_and(|p| !p.playing);
        self.set_playing(node_id, should_play);
    }

    pub fn set_playing(&mut self, node_id: NodeId, play: bool) {
        if play && self.players.get(&node_id).is_some_and(|p| p.decoded.is_some()) {
            self.ensure_audio_device();
        }
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        if p.decoded.is_none() || p.playing == play {
            return;
        }
        if !play {
            p.playing = false;
            if let Some(sink) = &p.sink {
                sink.pause();
            }
        } else {
            if p.duration_secs > 0.0 && p.position_secs >= p.duration_secs - 0.05 {
                p.position_secs = 0.0;
                p.sink = None;
            }
            p.playing = true;
            p.last_tick = Instant::now();
            Self::sync_audio_sink(p, self.audio_device.as_ref());
        }
    }

    pub fn set_decoded(
        &mut self,
        node_id: NodeId,
        kind: MediaKind,
        decoded: DecodedMedia,
        init: PlaybackInit,
    ) {
        if init.auto_start {
            self.ensure_audio_device();
        }
        let duration_secs = decoded.duration_secs;
        let label = decoded.label.clone();
        if let Some(old) = self.players.remove(&node_id) {
            if let Some(sink) = old.sink {
                sink.stop();
            }
        }
        let initial_pos = init
            .seek_secs
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(|s| if duration_secs > 0.0 { s.min(duration_secs) } else { s })
            .unwrap_or(0.0);
        let mut entry = MediaPlayerEntry {
            kind,
            decoded: Some(decoded),
            playing: init.auto_start,
            muted: init.muted,
            volume: init.volume.clamp(0.0, 1.0),
            loop_playback: false,
            position_secs: initial_pos,
            duration_secs,
            last_tick: Instant::now(),
            status_label: label,
            sink: None,
        };
        if init.auto_start {
            Self::sync_audio_sink(&mut entry, self.audio_device.as_ref());
        }
        self.players.insert(node_id, entry);
    }

    /// Incrementally append streamed video frames and audio chunks into a bounded ring buffer.
    pub fn append_stream_update(
        &mut self,
        node_id: NodeId,
        kind: MediaKind,
        upd: MediaStreamUpdate,
        init: PlaybackInit,
    ) {
        if !self.players.contains_key(&node_id) {
            let decoded = DecodedMedia {
                duration_secs: upd.total_duration_secs.max(0.0),
                video_frames: upd.video_frames,
                audio: upd.audio,
                label: upd.label,
            };
            self.set_decoded(node_id, kind, decoded, init);
            return;
        }
        if self.players.get(&node_id).is_some_and(|p| p.playing) {
            self.ensure_audio_device();
        }
        let audio_device = self.audio_device.as_ref();
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        let pos_cutoff = (p.position_secs - 1.5).max(0.0);
        let next_dur = p.duration_secs.max(upd.total_duration_secs);
        let is_playing = p.playing;
        let mut need_sync_sink = false;
        {
            let decoded = p.decoded.get_or_insert_with(|| DecodedMedia {
                duration_secs: 0.0,
                video_frames: Vec::new(),
                audio: None,
                label: upd.label.clone(),
            });
            for vf in upd.video_frames {
                decoded.video_frames.push(vf);
            }
            // Evict already-played frames first, then enforce hard sliding-window cap.
            if decoded.video_frames.len() > MAX_STREAM_DECODED_FRAMES {
                decoded.video_frames.retain(|f| f.pts_secs >= pos_cutoff);
                if decoded.video_frames.len() > MAX_STREAM_DECODED_FRAMES {
                    let drop_n = decoded.video_frames.len() - MAX_STREAM_DECODED_FRAMES;
                    decoded.video_frames.drain(..drop_n);
                }
            }
            if let Some(chunk_audio) = upd.audio {
                if let Some(existing) = decoded.audio.as_mut() {
                    let remaining = MAX_AUDIO_SAMPLES.saturating_sub(existing.samples.len());
                    let take_n = chunk_audio.samples.len().min(remaining);
                    if take_n > 0 {
                        existing.samples.extend_from_slice(&chunk_audio.samples[..take_n]);
                        if let Some(sink) = &p.sink {
                            sink.append(SamplesBuffer::new(
                                chunk_audio.channels,
                                chunk_audio.sample_rate,
                                chunk_audio.samples[..take_n].to_vec(),
                            ));
                        }
                    }
                    existing.duration_secs = existing.duration_secs.max(chunk_audio.duration_secs);
                } else {
                    decoded.audio = Some(chunk_audio);
                    need_sync_sink = is_playing;
                }
            }
            decoded.duration_secs = decoded.duration_secs.max(next_dur);
        }
        p.duration_secs = next_dur;
        if need_sync_sink {
            Self::sync_audio_sink(p, audio_device);
        }
        if upd.eof {
            p.status_label = upd.label;
        }
    }

    /// Push a live WebRTC remote video frame onto a `<video>` element attached via `srcObject`.
    pub fn set_live_video_frame(&mut self, node_id: NodeId, sprite: Arc<RgbaSprite>) {
        if let Some(p) = self.players.get_mut(&node_id) {
            let decoded = p.decoded.get_or_insert_with(|| DecodedMedia {
                duration_secs: 0.0,
                video_frames: Vec::new(),
                audio: None,
                label: "WebRTC live video".to_string(),
            });
            decoded.video_frames.clear();
            decoded.video_frames.push(DecodedVideoFrame {
                pts_secs: p.position_secs,
                sprite,
            });
            p.status_label = "WebRTC Live".to_string();
        } else {
            let mut frames = Vec::with_capacity(1);
            frames.push(DecodedVideoFrame {
                pts_secs: 0.0,
                sprite,
            });
            self.set_decoded(
                node_id,
                MediaKind::Video,
                DecodedMedia {
                    duration_secs: 0.0,
                    video_frames: frames,
                    audio: None,
                    label: "WebRTC Live".to_string(),
                },
                PlaybackInit {
                    auto_start: true,
                    muted: false,
                    volume: 1.0,
                    seek_secs: None,
                },
            );
        }
    }

    pub fn set_error(&mut self, node_id: NodeId, kind: MediaKind, err_msg: &str) {
        if let Some(old) = self.players.remove(&node_id) {
            if let Some(sink) = old.sink {
                sink.stop();
            }
        }
        self.players.insert(
            node_id,
            MediaPlayerEntry {
                kind,
                decoded: None,
                playing: false,
                muted: false,
                volume: 1.0,
                loop_playback: false,
                position_secs: 0.0,
                duration_secs: 0.0,
                last_tick: Instant::now(),
                status_label: format!("Blocked/Err: {err_msg}"),
                sink: None,
            },
        );
    }

    pub fn set_muted(&mut self, node_id: NodeId, muted: bool) {
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        p.muted = muted;
        if let Some(sink) = &p.sink {
            sink.set_volume(if p.muted { 0.0 } else { p.volume });
        }
    }

    pub fn set_volume(&mut self, node_id: NodeId, volume: f32) {
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        p.volume = volume.clamp(0.0, 1.0);
        if let Some(sink) = &p.sink {
            sink.set_volume(if p.muted { 0.0 } else { p.volume });
        }
    }

    pub fn seek_secs(&mut self, node_id: NodeId, secs: f32) {
        let dur = self
            .players
            .get(&node_id)
            .map(|p| p.duration_secs)
            .unwrap_or(0.0);
        if dur > 0.0 && secs.is_finite() {
            self.seek_ratio(node_id, (secs / dur).clamp(0.0, 1.0));
        }
    }

    pub fn status_map(&self) -> HashMap<NodeId, (f32, f32, bool, bool)> {
        self.players
            .iter()
            .map(|(&nid, p)| (nid, (p.position_secs, p.duration_secs, p.playing, p.muted)))
            .collect()
    }

    pub fn toggle_mute(&mut self, node_id: NodeId) {
        let next = self.players.get(&node_id).is_some_and(|p| !p.muted);
        self.set_muted(node_id, next);
    }

    pub fn seek_ratio(&mut self, node_id: NodeId, ratio: f32) {
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        if p.duration_secs <= 0.0 || !ratio.is_finite() {
            return;
        }
        p.position_secs = (ratio.clamp(0.0, 1.0)) * p.duration_secs;
        p.last_tick = Instant::now();
        if let Some(sink) = p.sink.take() {
            sink.stop();
        }
        if p.playing {
            Self::sync_audio_sink(p, self.audio_device.as_ref());
        }
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let any_playing = self.players.values().any(|p| p.playing);
        if any_playing {
            Some(Instant::now() + Duration::from_millis(33))
        } else {
            None
        }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        self.cue_sinks.retain(|s| !s.empty());
        let mut updated = false;
        for p in self.players.values_mut() {
            if !p.playing {
                continue;
            }
            let dt = now
                .saturating_duration_since(p.last_tick)
                .as_secs_f32()
                .min(0.25);
            p.last_tick = now;
            if dt <= 0.0 {
                continue;
            }
            p.position_secs += dt;
            updated = true;

            if p.duration_secs > 0.0 && p.position_secs >= p.duration_secs {
                if p.loop_playback {
                    p.position_secs = 0.0;
                    if let Some(sink) = p.sink.take() {
                        sink.stop();
                    }
                    Self::sync_audio_sink(p, self.audio_device.as_ref());
                } else {
                    p.position_secs = p.duration_secs;
                    p.playing = false;
                    if let Some(sink) = p.sink.take() {
                        sink.stop();
                    }
                }
            }
        }
        updated
    }

    fn ensure_audio_device(&mut self) {
        if self.audio_device.is_some() || self.audio_init_failed {
            return;
        }
        match OutputStream::try_default() {
            Ok((stream, handle)) => {
                self.audio_device = Some(AudioDevice {
                    _stream: stream,
                    handle,
                });
            }
            Err(_) => {
                self.audio_init_failed = true;
            }
        }
    }

    fn sync_audio_sink(p: &mut MediaPlayerEntry, device: Option<&AudioDevice>) {
        if let Some(sink) = &p.sink {
            sink.set_volume(if p.muted { 0.0 } else { p.volume });
            sink.play();
            return;
        }
        let (Some(dev), Some(audio)) = (device, p.decoded.as_ref().and_then(|d| d.audio.as_ref()))
        else {
            return;
        };
        let Ok(sink) = Sink::try_new(&dev.handle) else {
            return;
        };
        sink.set_volume(if p.muted { 0.0 } else { p.volume });
        let frame_offset = (p.position_secs.max(0.0) * audio.sample_rate as f32) as usize;
        let sample_offset = frame_offset
            .saturating_mul(audio.channels as usize)
            .min(audio.samples.len());
        let slice = audio.samples[sample_offset..].to_vec();
        sink.append(SamplesBuffer::new(
            audio.channels,
            audio.sample_rate,
            slice,
        ));
        sink.play();
        p.sink = Some(sink);
    }
}

fn pick_video_frame(frames: &[DecodedVideoFrame], pos_secs: f32) -> Option<Arc<RgbaSprite>> {
    if frames.is_empty() {
        return None;
    }
    let idx = frames.partition_point(|f| f.pts_secs <= pos_secs + 0.001);
    Some(frames[idx.saturating_sub(1)].sprite.clone())
}

pub fn format_time_mmss(secs: f32) -> String {
    let total = secs.max(0.0).floor() as u32;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_wav_pcm16(sample_rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let data_bytes = (frames * channels as usize * 2) as u32;
        let byte_rate = sample_rate * channels as u32 * 2;
        let block_align = channels * 2;
        let mut out = Vec::with_capacity(44 + data_bytes as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        for i in 0..frames * channels as usize {
            let sample = ((i as f32 * 0.05).sin() * 12000.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    #[test]
    fn decodes_pcm_wav_and_scrubs_player_safely() {
        let wav = build_wav_pcm16(22_050, 1, 2205);
        let decoded =
            decode_media_bytes(&wav, Some("audio/wav"), Some("https://example.com/tone.wav"))
                .expect("valid wav should decode cleanly");
        let audio = decoded.audio.as_ref().expect("audio track expected");
        assert_eq!(audio.sample_rate, 22_050);
        assert_eq!(audio.channels, 1);
        assert_eq!(audio.samples.len(), 2205);
        assert!(decoded.duration_secs >= 0.09);

        let doc = crate::dom::parse_html(
            "<html><body><audio src=\"/tone.wav\" loop></audio></body></html>",
        );
        let base = Url::parse("https://example.com/page.html").unwrap();
        let node_id = doc.find_first_tag("audio").unwrap();

        let mut map = HashMap::new();
        map.insert("https://example.com/tone.wav".to_string(), decoded);
        let mut state = TabMediaState::default();
        state.populate(&doc, &base, &map, &HashMap::new());

        let snap0 = state.snapshot(node_id).unwrap();
        assert!(!snap0.playing, "autoplay must default to false");
        assert!(!snap0.muted);

        state.toggle_mute(node_id);
        state.seek_ratio(node_id, 0.5);
        let snap1 = state.snapshot(node_id).unwrap();
        assert!(snap1.muted);
        assert!(snap1.position_secs > 0.0);
    }

    #[test]
    fn rejects_malformed_containers_and_oversized_ivf_without_panic() {
        assert!(decode_media_bytes(b"", None, None).is_err());
        assert!(decode_media_bytes(
            b"\x1A\x45\xDF\xA3not_valid_ebml",
            Some("video/webm"),
            Some("https://example.com/bad.webm"),
        )
        .is_err());

        let mut bad_ivf = vec![0u8; 32];
        bad_ivf[0..4].copy_from_slice(b"DKIF");
        bad_ivf[8..12].copy_from_slice(b"AV01");
        bad_ivf[12..14].copy_from_slice(&9999u16.to_le_bytes());
        bad_ivf[14..16].copy_from_slice(&9999u16.to_le_bytes());
        assert!(decode_media_bytes(&bad_ivf, None, Some("bad.ivf")).is_err());
    }

    #[test]
    fn discovers_video_and_audio_elements_with_layout_hitboxes() {
        let html = r#"<html><body>
            <video width="320" height="200"><source src="/clip.webm" type="video/webm"></video>
            <audio src="https://cdn.example.org/theme.mp3" controls></audio>
        </body></html>"#;
        let doc = crate::dom::parse_html(html);
        let base = Url::parse("https://example.com/watch").unwrap();
        let specs = discover_media_sources(&doc, &base);
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].kind, MediaKind::Video);
        assert_eq!(specs[0].url.as_str(), "https://example.com/clip.webm");
        assert_eq!(specs[1].kind, MediaKind::Audio);
        assert_eq!(specs[1].url.as_str(), "https://cdn.example.org/theme.mp3");

        let styles = crate::style::compute_styles(&doc, &[]);
        let fonts = crate::paint::FontEngine::new();
        let media = TabMediaState::default();
        let layout = crate::layout::layout_document_full(
            &doc,
            &styles,
            800.0,
            &fonts,
            Some(&base),
            &HashMap::new(),
            None,
            Some(&media),
        );
        assert_eq!(layout.media_boxes.len(), 2);
        assert_eq!(layout.media_hits.len(), 2);
        let vid_hit = &layout.media_hits[0];
        assert_eq!(
            layout.hit_test_media(vid_hit.play_rect.x + 5.0, vid_hit.play_rect.y + 5.0),
            Some((vid_hit.node_id, crate::layout::MediaHitAction::TogglePlay))
        );
        assert_eq!(
            layout.hit_test_media(vid_hit.mute_rect.x + 5.0, vid_hit.mute_rect.y + 5.0),
            Some((vid_hit.node_id, crate::layout::MediaHitAction::ToggleMute))
        );
    }

    #[test]
    fn opus_decoder_handles_valid_silence_and_rejects_bad_channels() {
        // RFC 6716 stereo 20ms CELT/FB silence packet + trailing malformed packet resilience.
        let silence_pkt: &[u8] = &[0xF8, 0xFF, 0xFE];
        let bad_pkt: &[u8] = &[0x01];
        let decoded = decode_opus_packets(
            [silence_pkt, silence_pkt, bad_pkt].into_iter(),
            2,
            312,
        )
        .unwrap();
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.channels, 2);
        // 2 * 960 frames = 1920 frames; minus pre_skip 312 = 1608 frames * 2 channels.
        assert_eq!(decoded.samples.len(), (1920 - 312) * 2);
        assert!(decode_opus_packets([silence_pkt].into_iter(), 8, 0).is_err());
    }

    fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = total.to_be_bytes().to_vec();
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn mp4_box_parser_demuxes_av01_track_and_rejects_overflow() {
        let mut bad = Vec::new();
        bad.extend_from_slice(&4u32.to_be_bytes());
        bad.extend_from_slice(b"ftyp");
        assert!(iter_mp4_boxes(&bad).is_err());

        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&mp4_box(b"av01", &[0u8; 78]));

        let mut stsz_payload = vec![0u8; 12];
        stsz_payload[4..8].copy_from_slice(&4u32.to_be_bytes()); // uniform sample size = 4
        stsz_payload[8..12].copy_from_slice(&1u32.to_be_bytes()); // 1 sample

        let mut stsc_payload = vec![0u8; 20];
        stsc_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsc_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
        stsc_payload[12..16].copy_from_slice(&1u32.to_be_bytes());
        stsc_payload[16..20].copy_from_slice(&1u32.to_be_bytes());

        let mut stco_payload = vec![0u8; 12];
        stco_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stco_payload[8..12].copy_from_slice(&0u32.to_be_bytes()); // sample points at offset 0

        let mut stts_payload = vec![0u8; 16];
        stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
        stts_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());

        let mut stbl_body = Vec::new();
        stbl_body.extend_from_slice(&mp4_box(b"stsd", &stsd_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stts", &stts_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stsz", &stsz_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stsc", &stsc_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stco", &stco_payload));

        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body));
        let mut hdlr_payload = vec![0u8; 16];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        let mut mdhd_payload = vec![0u8; 24];
        mdhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());

        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mp4_box(b"mdhd", &mdhd_payload));
        mdia_body.extend_from_slice(&mp4_box(b"hdlr", &hdlr_payload));
        mdia_body.extend_from_slice(&minf);

        let moov = mp4_box(b"moov", &mp4_box(b"trak", &mp4_box(b"mdia", &mdia_body)));
        let mut file = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00");
        file.extend_from_slice(&moov);

        let track = find_mp4_video_track(&file).unwrap().unwrap();
        assert_eq!(track.codec, Mp4VideoCodec::Av1);
        assert_eq!(track.samples.len(), 1);
        assert_eq!(track.samples[0].offset, 0);
        assert_eq!(track.samples[0].len, 4);
    }

    #[test]
    fn hls_m3u8_and_fragmented_moof_traf_parse_cleanly() {
        let base = Url::parse("https://cdn.example/live/master.m3u8").unwrap();
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nlow/index.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2400000\nhigh/index.m3u8\n";
        let HlsPlaylist::MasterVariants(vars) = parse_hls_m3u8(&base, master).unwrap() else {
            panic!("expected master playlist");
        };
        assert_eq!(vars.last().unwrap().1.as_str(), "https://cdn.example/live/high/index.m3u8");

        let drm = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://drm.example/k\"\nseg0.m4s\n";
        assert!(parse_hls_m3u8(&base, drm).is_err());

        let media_pl = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\nseg1.m4s\nseg2.m4s\n";
        let HlsPlaylist::MediaSegments { init_url, segments } =
            parse_hls_m3u8(&vars.last().unwrap().1, media_pl).unwrap()
        else {
            panic!("expected media playlist");
        };
        assert_eq!(init_url.unwrap().as_str(), "https://cdn.example/live/high/init.mp4");
        assert_eq!(segments.len(), 2);

        // Fragmented MP4: stsz has 0 samples, mvex/trex defaults + moof/traf/tfhd/tfdt/trun
        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&mp4_box(b"av01", &[0u8; 78]));
        let stsz_empty = vec![0u8; 12];
        let mut stbl_body = Vec::new();
        stbl_body.extend_from_slice(&mp4_box(b"stsd", &stsd_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stsz", &stsz_empty));

        let mut hdlr_payload = vec![0u8; 16];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        let mut mdhd_payload = vec![0u8; 24];
        mdhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mp4_box(b"mdhd", &mdhd_payload));
        mdia_body.extend_from_slice(&mp4_box(b"hdlr", &hdlr_payload));
        mdia_body.extend_from_slice(&mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body)));

        let mut tkhd_payload = vec![0u8; 24];
        tkhd_payload[12..16].copy_from_slice(&1u32.to_be_bytes());
        let mut trak_body = Vec::new();
        trak_body.extend_from_slice(&mp4_box(b"tkhd", &tkhd_payload));
        trak_body.extend_from_slice(&mp4_box(b"mdia", &mdia_body));

        let mut tfhd_payload = vec![0u8; 8];
        tfhd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        let mut tfdt_payload = vec![0u8; 8];
        tfdt_payload[4..8].copy_from_slice(&2000u32.to_be_bytes());
        let mut trun_payload = vec![0u8; 16];
        trun_payload[2] = 0x02; // sample-size-present
        trun_payload[3] = 0x01; // data-offset-present
        trun_payload[4..8].copy_from_slice(&1u32.to_be_bytes()); // 1 sample
        trun_payload[8..12].copy_from_slice(&0i32.to_be_bytes()); // offset relative to moof start = 0 (points cleanly inside file)
        trun_payload[12..16].copy_from_slice(&4u32.to_be_bytes()); // sample size = 4

        let mut traf_body = Vec::new();
        traf_body.extend_from_slice(&mp4_box(b"tfhd", &tfhd_payload));
        traf_body.extend_from_slice(&mp4_box(b"tfdt", &tfdt_payload));
        traf_body.extend_from_slice(&mp4_box(b"trun", &trun_payload));

        let mut file = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00");
        file.extend_from_slice(&mp4_box(b"moov", &mp4_box(b"trak", &trak_body)));
        file.extend_from_slice(&mp4_box(b"moof", &mp4_box(b"traf", &traf_body)));

        let track = find_mp4_video_track(&file).unwrap().unwrap();
        assert_eq!(track.samples.len(), 1);
        assert_eq!(track.samples[0].len, 4);
        assert!((track.samples[0].pts_secs - 2.0).abs() < 0.01);
    }

    #[test]
    fn recognizes_vp9_mp4_track_renders_vp9_yuv_and_bounds_audio_cue() {
        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload.extend_from_slice(&mp4_box(b"vp09", &[0u8; 78]));
        let mut stts_payload = vec![0u8; 16];
        stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
        stts_payload[12..16].copy_from_slice(&33u32.to_be_bytes());
        let mut stsz_payload = vec![0u8; 12];
        stsz_payload[4..8].copy_from_slice(&4u32.to_be_bytes());
        stsz_payload[8..12].copy_from_slice(&1u32.to_be_bytes());
        let mut stco_payload = vec![0u8; 12];
        stco_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        let mut stbl_body = Vec::new();
        stbl_body.extend_from_slice(&mp4_box(b"stsd", &stsd_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stts", &stts_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stsz", &stsz_payload));
        stbl_body.extend_from_slice(&mp4_box(b"stco", &stco_payload));
        let mut hdlr_payload = vec![0u8; 16];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        let mut mdhd_payload = vec![0u8; 24];
        mdhd_payload[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let mut mdia_body = Vec::new();
        mdia_body.extend_from_slice(&mp4_box(b"mdhd", &mdhd_payload));
        mdia_body.extend_from_slice(&mp4_box(b"hdlr", &hdlr_payload));
        mdia_body.extend_from_slice(&mp4_box(b"minf", &mp4_box(b"stbl", &stbl_body)));
        let mut file = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00");
        file.extend_from_slice(&mp4_box(b"moov", &mp4_box(b"trak", &mp4_box(b"mdia", &mdia_body))));
        let track = find_mp4_video_track(&file).unwrap().unwrap();
        assert_eq!(track.codec, Mp4VideoCodec::Vp9);

        let vp9_frame = Vp9Frame {
            width: 4,
            height: 4,
            bit_depth: 8,
            subsampling_x: 1,
            subsampling_y: 1,
            y: Vp9PlaneData::U8(vec![235u8; 16]),
            u: Vp9PlaneData::U8(vec![128u8; 4]),
            v: Vp9PlaneData::U8(vec![128u8; 4]),
        };
        let sprite = vp9_frame_to_sprite(&vp9_frame).unwrap();
        assert_eq!((sprite.width, sprite.height), (4, 4));
        assert_eq!(&sprite.rgba[0..4], &[255, 255, 255, 255]);

        let mut media = TabMediaState::default();
        assert!(media.play_audio_cue(&[], 1.0).is_err());
        assert!(media.play_audio_cue(&vec![0u8; 5 * 1024 * 1024], 1.0).is_err());
    }

    #[test]
    fn demuxes_mpegts_pat_pmt_pes_elementary_streams() {
        let mut pat = [0xFFu8; 188];
        pat[0] = 0x47;
        pat[1] = 0x40;
        pat[2] = 0x00;
        pat[3] = 0x10;
        pat[4] = 0x00; // pointer field
        // table_id=0x00, section_length=13 (0xB00D)
        pat[5] = 0x00;
        pat[6] = 0xB0;
        pat[7] = 0x0D;
        pat[8..10].copy_from_slice(&1u16.to_be_bytes());
        pat[10] = 0xC1;
        pat[11] = 0;
        pat[12] = 0;
        // program 1 -> PMT PID 0x0100
        pat[13..15].copy_from_slice(&1u16.to_be_bytes());
        pat[15..17].copy_from_slice(&0xE100u16.to_be_bytes());

        let mut pmt = [0xFFu8; 188];
        pmt[0] = 0x47;
        pmt[1] = 0x41;
        pmt[2] = 0x00;
        pmt[3] = 0x10;
        pmt[4] = 0x00;
        // table_id=0x02, section_length=18
        pmt[5] = 0x02;
        pmt[6] = 0xB0;
        pmt[7] = 0x12;
        pmt[8..10].copy_from_slice(&1u16.to_be_bytes());
        pmt[10] = 0xC1;
        pmt[13..15].copy_from_slice(&0xE101u16.to_be_bytes()); // PCR PID
        pmt[15..17].copy_from_slice(&0xF000u16.to_be_bytes()); // prog_info_len = 0
        // AAC ADTS stream_type=0x0F on PID 0x0101
        pmt[17] = 0x0F;
        pmt[18..20].copy_from_slice(&0xE101u16.to_be_bytes());
        pmt[20..22].copy_from_slice(&0xF000u16.to_be_bytes());

        let mut pes_pkt = [0xFFu8; 188];
        pes_pkt[0] = 0x47;
        pes_pkt[1] = 0x41;
        pes_pkt[2] = 0x01;
        pes_pkt[3] = 0x10;
        pes_pkt[4..13].copy_from_slice(&[0x00, 0x00, 0x01, 0xC0, 0x00, 0x10, 0x80, 0x00, 0x00]);
        pes_pkt[13..17].copy_from_slice(b"RIFF");

        let mut ts = Vec::with_capacity(188 * 3);
        ts.extend_from_slice(&pat);
        ts.extend_from_slice(&pmt);
        ts.extend_from_slice(&pes_pkt);
        assert!(looks_mpegts(&ts));
        let (audio_es, hint, _) = extract_mpegts_elementary_streams(&ts);
        assert_eq!(hint, Some("aac"));
        assert!(audio_es.starts_with(b"RIFF"));
    }

    #[test]
    fn streaming_ring_buffer_caps_decoded_frames_during_long_stream() {
        let mut media = TabMediaState::default();
        let node_id: NodeId = 42;
        let blank = Arc::new(RgbaSprite {
            width: 4,
            height: 4,
            rgba: vec![255u8; 64],
        });
        for chunk_idx in 0..10 {
            let mut frames = Vec::new();
            for j in 0..8 {
                let pts = (chunk_idx * 8 + j) as f32 * 0.5;
                frames.push(DecodedVideoFrame {
                    pts_secs: pts,
                    sprite: Arc::clone(&blank),
                });
            }
            media.append_stream_update(
                node_id,
                MediaKind::Video,
                MediaStreamUpdate {
                    video_frames: frames,
                    audio: None,
                    total_duration_secs: 40.0,
                    label: format!("Stream chunk {chunk_idx}"),
                    eof: chunk_idx == 9,
                },
                PlaybackInit {
                    auto_start: false,
                    muted: true,
                    volume: 1.0,
                    seek_secs: None,
                },
            );
            if let Some(entry) = media.players.get_mut(&node_id) {
                entry.position_secs = (chunk_idx * 4) as f32;
            }
        }
        let stored = &media.players[&node_id].decoded.as_ref().unwrap().video_frames;
        assert!(stored.len() <= MAX_STREAM_DECODED_FRAMES);
        assert!(stored.last().unwrap().pts_secs >= 39.0);
    }
}
