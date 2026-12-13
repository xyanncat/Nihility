use crate::dom::{Document, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::paint::RgbaSprite;
use matroska_demuxer::{Frame as MkvFrame, MatroskaFile, TrackType};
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

pub const MAX_MEDIA_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_MEDIA_WIDTH: u32 = 1920;
pub const MAX_MEDIA_HEIGHT: u32 = 1080;
pub const MAX_VIDEO_FRAMES: usize = 600;
pub const MAX_AUDIO_SAMPLES: usize = 48_000 * 2 * 120;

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
    pub kind: MediaKind,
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
    kind: MediaKind,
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
        if let Ok(decoded) = decode_mkv_webm(bytes, url_hint, kind) {
            return Ok(decoded);
        }
    }

    let audio = decode_audio_symphonia(bytes.to_vec(), ext_hint.as_deref())?;
    let duration_secs = audio.duration_secs;
    let label = format!("Audio {}Hz {}ch", audio.sample_rate, audio.channels);
    Ok(DecodedMedia {
        kind,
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

fn decode_ivf_av1(bytes: &[u8]) -> Result<DecodedMedia, String> {
    if bytes.len() < 32 || &bytes[0..4] != b"DKIF" {
        return Err("Invalid IVF header".to_string());
    }
    if &bytes[8..12] != b"AV01" {
        return Err("IVF stream is not AV01".to_string());
    }
    let width = u16::from_le_bytes([bytes[12], bytes[13]]) as u32;
    let height = u16::from_le_bytes([bytes[14], bytes[15]]) as u32;
    if width == 0 || height == 0 || width > MAX_MEDIA_WIDTH || height > MAX_MEDIA_HEIGHT {
        return Err(format!("IVF dimensions {width}x{height} out of bounds"));
    }
    let den = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]).max(1) as f64;
    let num = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]).max(1) as f64;
    let tb = num / den;

    let mut decoder =
        Av1Decoder::new().map_err(|e| format!("AV1 decoder init failed: {e:?}"))?;
    let mut frames = Vec::new();
    let mut off = 32usize;
    let mut last_pts = 0.0f32;

    while off + 12 <= bytes.len() && frames.len() < MAX_VIDEO_FRAMES {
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

        if let Some(frame) = decoder
            .decode(payload)
            .map_err(|e| format!("AV1 decode error: {e:?}"))?
        {
            frames.push(DecodedVideoFrame {
                pts_secs,
                sprite: Arc::new(av1_frame_to_sprite(&frame)?),
            });
        }
    }

    if let Ok(flushed) = decoder.flush() {
        for frame in flushed {
            if frames.len() >= MAX_VIDEO_FRAMES {
                break;
            }
            frames.push(DecodedVideoFrame {
                pts_secs: last_pts,
                sprite: Arc::new(av1_frame_to_sprite(&frame)?),
            });
        }
    }

    if frames.is_empty() {
        return Err("IVF stream yielded zero AV1 video frames".to_string());
    }

    let duration_secs = (last_pts + 1.0 / 30.0).max(0.1);
    Ok(DecodedMedia {
        kind: MediaKind::Video,
        duration_secs,
        video_frames: frames,
        audio: None,
        label: format!("AV1 {width}x{height}"),
    })
}

fn decode_mkv_webm(
    bytes: &[u8],
    url_hint: Option<&str>,
    kind: MediaKind,
) -> Result<DecodedMedia, String> {
    let mut mkv = MatroskaFile::open(Cursor::new(bytes))
        .map_err(|e| format!("Invalid WebM/MKV container: {e}"))?;
    let ts_scale_ns = mkv.info().timestamp_scale().get() as f64;

    let mut av1_video_track: Option<u64> = None;
    for track in mkv.tracks() {
        if track.track_type() == TrackType::Video && track.codec_id() == "V_AV1" {
            av1_video_track = Some(track.track_number().get());
            break;
        }
    }

    let mut video_frames = Vec::new();
    let mut max_video_pts = 0.0f32;
    if let Some(vtrack) = av1_video_track {
        let mut decoder =
            Av1Decoder::new().map_err(|e| format!("AV1 decoder init failed: {e:?}"))?;
        let mut pkt = MkvFrame::default();
        while mkv
            .next_frame(&mut pkt)
            .map_err(|e| format!("WebM frame read failed: {e}"))?
        {
            if pkt.track != vtrack || pkt.data.is_empty() {
                continue;
            }
            let pts_secs = ((pkt.timestamp as f64) * ts_scale_ns / 1_000_000_000.0) as f32;
            max_video_pts = max_video_pts.max(pts_secs);
            if let Ok(Some(frame)) = decoder.decode(&pkt.data) {
                if video_frames.len() < MAX_VIDEO_FRAMES {
                    video_frames.push(DecodedVideoFrame {
                        pts_secs,
                        sprite: Arc::new(av1_frame_to_sprite(&frame)?),
                    });
                }
            }
            if video_frames.len() >= MAX_VIDEO_FRAMES {
                break;
            }
        }
        if let Ok(flushed) = decoder.flush() {
            for frame in flushed {
                if video_frames.len() >= MAX_VIDEO_FRAMES {
                    break;
                }
                video_frames.push(DecodedVideoFrame {
                    pts_secs: max_video_pts,
                    sprite: Arc::new(av1_frame_to_sprite(&frame)?),
                });
            }
        }
    }

    let ext = extract_ext_hint(url_hint).unwrap_or_else(|| "mkv".to_string());
    let audio = decode_audio_symphonia(bytes.to_vec(), Some(&ext)).ok();

    if video_frames.is_empty() && audio.is_none() {
        return Err("No supported AV1 video or audio track found in WebM/MKV".to_string());
    }

    let audio_dur = audio.as_ref().map(|a| a.duration_secs).unwrap_or(0.0);
    let duration_secs = (max_video_pts + 0.04).max(audio_dur).max(0.1);
    let label = match (video_frames.first(), &audio) {
        (Some(f), Some(a)) => format!(
            "AV1 {}x{} + {}Hz",
            f.sprite.width, f.sprite.height, a.sample_rate
        ),
        (Some(f), None) => format!("AV1 {}x{}", f.sprite.width, f.sprite.height),
        (None, Some(a)) => format!("Audio {}Hz {}ch", a.sample_rate, a.channels),
        (None, None) => "Media".to_string(),
    };

    Ok(DecodedMedia {
        kind,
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
                for px in 0..w_usize {
                    let y = y_row[px];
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
            let shift = frame.bit_depth().saturating_sub(8);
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
        let can_start = self
            .players
            .get(&node_id)
            .is_some_and(|p| p.decoded.is_some() && !p.playing);
        if can_start {
            self.ensure_audio_device();
        }
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        if p.decoded.is_none() {
            return;
        }
        if p.playing {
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

    pub fn toggle_mute(&mut self, node_id: NodeId) {
        let Some(p) = self.players.get_mut(&node_id) else {
            return;
        };
        p.muted = !p.muted;
        if let Some(sink) = &p.sink {
            sink.set_volume(if p.muted { 0.0 } else { 1.0 });
        }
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
            sink.set_volume(if p.muted { 0.0 } else { 1.0 });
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
        sink.set_volume(if p.muted { 0.0 } else { 1.0 });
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
            decode_media_bytes(&wav, Some("audio/wav"), Some("https://example.com/tone.wav"), MediaKind::Audio)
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
        assert!(decode_media_bytes(b"", None, None, MediaKind::Video).is_err());
        assert!(decode_media_bytes(
            b"\x1A\x45\xDF\xA3not_valid_ebml",
            Some("video/webm"),
            Some("https://example.com/bad.webm"),
            MediaKind::Video
        )
        .is_err());

        let mut bad_ivf = vec![0u8; 32];
        bad_ivf[0..4].copy_from_slice(b"DKIF");
        bad_ivf[8..12].copy_from_slice(b"AV01");
        bad_ivf[12..14].copy_from_slice(&9999u16.to_le_bytes());
        bad_ivf[14..16].copy_from_slice(&9999u16.to_le_bytes());
        assert!(decode_media_bytes(&bad_ivf, None, Some("bad.ivf"), MediaKind::Video).is_err());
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
}
