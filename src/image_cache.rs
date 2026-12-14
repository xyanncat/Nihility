use crate::paint::RgbaSprite;
use image::{AnimationDecoder, ImageFormat, ImageReader};
use resvg::{tiny_skia, usvg};
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::Arc;

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_DIM: u32 = 4096;
pub const MAX_CACHED_IMAGES: usize = 128;
pub const MAX_CACHE_TOTAL_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ANIMATED_FRAMES: usize = 64;
pub const MAX_ANIMATED_RGBA_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct AnimatedFrame {
    pub sprite: Arc<RgbaSprite>,
    pub delay_ms: u32,
}

#[derive(Debug, Clone)]
pub struct AnimatedSprite {
    pub frames: Vec<AnimatedFrame>,
    pub current: usize,
    pub elapsed_ms: f32,
}

impl AnimatedSprite {
    pub fn tick(&mut self, delta_ms: f32) -> Option<Arc<RgbaSprite>> {
        if self.frames.len() <= 1 || !delta_ms.is_finite() || delta_ms <= 0.0 {
            return None;
        }
        self.elapsed_ms += delta_ms.min(1000.0);
        let delay = self.frames[self.current].delay_ms.max(20) as f32;
        if self.elapsed_ms < delay {
            return None;
        }
        self.elapsed_ms -= delay;
        if self.elapsed_ms >= delay {
            self.elapsed_ms = 0.0;
        }
        self.current = (self.current + 1) % self.frames.len();
        Some(self.frames[self.current].sprite.clone())
    }
}

#[derive(Debug, Default)]
pub struct ImageCache {
    entries: HashMap<String, Arc<RgbaSprite>>,
    order: VecDeque<String>,
    total_bytes: usize,
}

impl ImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(dead_code)]
    pub fn get(&self, key: &str) -> Option<Arc<RgbaSprite>> {
        self.entries.get(key).cloned()
    }

    pub fn insert(&mut self, key: String, sprite: Arc<RgbaSprite>) {
        let byte_cost = sprite.rgba.len();
        if byte_cost > MAX_CACHE_TOTAL_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.rgba.len());
            self.order.retain(|k| k != &key);
        }
        while self.entries.len() >= MAX_CACHED_IMAGES
            || self.total_bytes.saturating_add(byte_cost) > MAX_CACHE_TOTAL_BYTES
        {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.rgba.len());
            }
        }
        self.total_bytes += byte_cost;
        self.order.push_back(key.clone());
        self.entries.insert(key, sprite);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.total_bytes = 0;
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

/// Decode raster (`PNG`/`JPEG`/`WebP`/`GIF`) or `SVG`, returning primary sprite plus optional animation frames.
pub fn decode_animated_image_bytes(
    bytes: &[u8],
    content_type: Option<&str>,
    url_hint: Option<&str>,
) -> Result<(Arc<RgbaSprite>, Option<AnimatedSprite>), String> {
    if bytes.is_empty() {
        return Err("Empty image payload".to_string());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "Image payload ({} bytes) exceeds 8 MiB safety cap",
            bytes.len()
        ));
    }
    if looks_like_svg(bytes, content_type, url_hint) {
        return Ok((Arc::new(decode_svg_bytes(bytes)?), None));
    }

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Image sniff failed: {e}"))?;
    let Some(fmt) = reader.format() else {
        return Err("Unrecognized image format".to_string());
    };
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("Invalid image dimensions: {e}"))?;
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(format!(
            "Image dimensions {w}x{h} exceed 4096x4096 safety cap"
        ));
    }

    if fmt == ImageFormat::Gif || fmt == ImageFormat::WebP {
        let mut frames = Vec::new();
        let mut total_rgba = 0usize;
        if fmt == ImageFormat::Gif {
            if let Ok(dec) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)) {
                collect_animation_frames(dec.into_frames(), &mut frames, &mut total_rgba);
            }
        } else if let Ok(dec) = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)) {
            if dec.has_animation() {
                collect_animation_frames(dec.into_frames(), &mut frames, &mut total_rgba);
            }
        }
        if frames.len() > 1 {
            let first = frames[0].sprite.clone();
            return Ok((
                first,
                Some(AnimatedSprite {
                    frames,
                    current: 0,
                    elapsed_ms: 0.0,
                }),
            ));
        }
        if let Some(only) = frames.into_iter().next() {
            return Ok((only.sprite, None));
        }
    }

    let sprite = Arc::new(decode_image_bytes(bytes, content_type, url_hint)?);
    Ok((sprite, None))
}

fn collect_animation_frames<'a>(
    iter: image::Frames<'a>,
    out: &mut Vec<AnimatedFrame>,
    total_rgba: &mut usize,
) {
    for frame_res in iter {
        if out.len() >= MAX_ANIMATED_FRAMES {
            break;
        }
        let Ok(frame) = frame_res else {
            break;
        };
        let (num, denom) = frame.delay().numer_denom_ms();
        let delay_ms = (num / denom.max(1)).clamp(20, 10_000);
        let rgba_img = frame.into_buffer();
        let w = rgba_img.width();
        let h = rgba_img.height();
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
            break;
        }
        let raw = rgba_img.into_raw();
        if total_rgba.saturating_add(raw.len()) > MAX_ANIMATED_RGBA_BYTES {
            break;
        }
        *total_rgba = total_rgba.saturating_add(raw.len());
        out.push(AnimatedFrame {
            sprite: Arc::new(RgbaSprite {
                width: w as usize,
                height: h as usize,
                rgba: raw,
            }),
            delay_ms,
        });
    }
}

/// Decode raw raster (`PNG`/`JPEG`/`WebP`/`GIF`) or vector (`SVG`) bytes into RGBA pixels.
pub fn decode_image_bytes(
    bytes: &[u8],
    content_type: Option<&str>,
    url_hint: Option<&str>,
) -> Result<RgbaSprite, String> {
    if bytes.is_empty() {
        return Err("Empty image payload".to_string());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(format!(
            "Image payload ({} bytes) exceeds 8 MiB safety cap",
            bytes.len()
        ));
    }

    if looks_like_svg(bytes, content_type, url_hint) {
        return decode_svg_bytes(bytes);
    }

    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Image sniff failed: {e}"))?;

    if reader.format().is_none() {
        return Err("Unrecognized image format".to_string());
    }

    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("Invalid image dimensions: {e}"))?;
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err(format!(
            "Image dimensions {w}x{h} exceed 4096x4096 safety cap"
        ));
    }

    let decoded = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("Image reader error: {e}"))?
        .decode()
        .map_err(|e| format!("Image decode failed: {e}"))?;

    let rgba_img = decoded.to_rgba8();
    Ok(RgbaSprite {
        width: rgba_img.width() as usize,
        height: rgba_img.height() as usize,
        rgba: rgba_img.into_raw(),
    })
}

/// Render an inline `<svg>...</svg>` string into an RGBA sprite with zero disk/network lookups.
pub fn decode_svg_bytes(bytes: &[u8]) -> Result<RgbaSprite, String> {
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("SVG payload exceeds 8 MiB cap".to_string());
    }
    let opt = usvg::Options {
        resources_dir: None,
        // Explicitly disable local resource directory and external <image> href fetches for privacy/SSRF safety.
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_mime, _data, _opts| None),
            resolve_string: Box::new(|_href, _opts| None),
        },
        ..Default::default()
    };

    let tree = usvg::Tree::from_data(bytes, &opt).map_err(|e| format!("SVG parse failed: {e}"))?;
    let size = tree.size();
    let raw_w = size.width().max(1.0);
    let raw_h = size.height().max(1.0);

    let max_svg_dim = 1024.0f32;
    let scale = if raw_w > max_svg_dim || raw_h > max_svg_dim {
        (max_svg_dim / raw_w).min(max_svg_dim / raw_h)
    } else {
        1.0
    };
    let out_w = (raw_w * scale).round().clamp(1.0, max_svg_dim) as u32;
    let out_h = (raw_h * scale).round().clamp(1.0, max_svg_dim) as u32;

    let mut pixmap =
        tiny_skia::Pixmap::new(out_w, out_h).ok_or_else(|| "SVG pixmap alloc failed".to_string())?;
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let mut rgba = Vec::with_capacity((out_w * out_h * 4) as usize);
    for px in pixmap.pixels() {
        let straight = px.demultiply();
        rgba.push(straight.red());
        rgba.push(straight.green());
        rgba.push(straight.blue());
        rgba.push(straight.alpha());
    }

    Ok(RgbaSprite {
        width: out_w as usize,
        height: out_h as usize,
        rgba,
    })
}

fn looks_like_svg(bytes: &[u8], content_type: Option<&str>, url_hint: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        if ct.to_ascii_lowercase().contains("svg") {
            return true;
        }
    }
    if let Some(hint) = url_hint {
        let lower = hint.to_ascii_lowercase();
        let path_only = lower.split(['?', '#']).next().unwrap_or(&lower);
        if path_only.ends_with(".svg") || path_only.ends_with(".svgz") {
            return true;
        }
    }
    let prefix = &bytes[..bytes.len().min(512)];
    if let Ok(text) = std::str::from_utf8(prefix) {
        let t = text.trim_start_matches('\u{feff}').trim_start();
        if t.starts_with("<svg") || (t.starts_with("<?xml") && t.contains("<svg")) {
            return true;
        }
    }
    false
}

/// Decode safe `data:image/...` URIs strictly in memory (`base64` raster or SVG XML).
pub fn decode_data_image_url(url_str: &str) -> Result<(Vec<u8>, Option<String>), String> {
    decode_data_url_with_prefixes(url_str, &["image/"], MAX_IMAGE_BYTES)
}

pub(crate) fn decode_data_url_with_prefixes(
    url_str: &str,
    allowed_prefixes: &[&str],
    max_bytes: usize,
) -> Result<(Vec<u8>, Option<String>), String> {
    let rest = url_str
        .trim()
        .strip_prefix("data:")
        .or_else(|| url_str.trim().strip_prefix("DATA:"))
        .ok_or_else(|| "Not a data: URL".to_string())?;

    let (meta, payload) = rest
        .split_once(',')
        .ok_or_else(|| "Malformed data: URL missing comma".to_string())?;
    let meta_lower = meta.to_ascii_lowercase();
    let mime = meta_lower
        .split(';')
        .next()
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let allowed = mime
        .as_deref()
        .is_some_and(|m| allowed_prefixes.iter().any(|p| m.starts_with(p)));
    if !allowed {
        return Err(format!(
            "Only data:{} subresources are permitted",
            allowed_prefixes.join("|")
        ));
    }

    let is_base64 = meta_lower.split(';').any(|p| p == "base64");
    let raw_bytes = if is_base64 {
        decode_base64(payload)?
    } else {
        percent_decode_bytes(payload)
    };
    if raw_bytes.len() > max_bytes {
        return Err(format!("data: payload exceeds {max_bytes} byte cap"));
    }
    Ok((raw_bytes, mime))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    decode_base64_bounded(input, MAX_IMAGE_BYTES)
}

pub(crate) fn decode_base64_bounded(input: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let cap_est = (input.len() / 4)
        .saturating_mul(3)
        .saturating_add(3)
        .min(max_bytes);
    let mut out = Vec::with_capacity(cap_est);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return Err("Invalid base64 byte".to_string()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
            if out.len() > max_bytes {
                return Err(format!("Base64 payload exceeds {} byte cap", max_bytes));
            }
        }
    }
    Ok(out)
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_svg_png_and_data_url_with_cache_eviction() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="24"><rect width="32" height="24" fill="#7c5cff"/></svg>"##;
        let sprite = decode_image_bytes(svg, Some("image/svg+xml"), None).unwrap();
        assert_eq!(sprite.width, 32);
        assert_eq!(sprite.height, 24);
        assert_eq!(sprite.rgba.len(), 32 * 24 * 4);
        // Center pixel should be purple (#7c5cff)
        let mid = (12 * 32 + 16) * 4;
        assert_eq!(sprite.rgba[mid], 0x7c);
        assert_eq!(sprite.rgba[mid + 1], 0x5c);
        assert_eq!(sprite.rgba[mid + 2], 0xff);
        assert_eq!(sprite.rgba[mid + 3], 255);

        // 1x1 PNG encoded in base64
        let data_png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let (bytes, mime) = decode_data_image_url(data_png).unwrap();
        let png_sprite = decode_image_bytes(&bytes, mime.as_deref(), None).unwrap();
        assert_eq!((png_sprite.width, png_sprite.height), (1, 1));

        // Cache insertion + clear
        let mut cache = ImageCache::new();
        cache.insert("k1".to_string(), Arc::new(sprite));
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn rejects_oversized_payload_and_non_image_data_url() {
        let too_big = vec![0u8; MAX_IMAGE_BYTES + 1];
        assert!(decode_image_bytes(&too_big, Some("image/png"), None).is_err());
        assert!(decode_data_image_url("data:text/html,<script>1</script>").is_err());
    }

    #[test]
    fn decodes_animated_gif_frames_and_ticks_timer() {
        use image::{Delay, Frame, Rgba, RgbaImage};
        let mut gif_bytes = Vec::new();
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif_bytes);
            let f1 = Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            let f2 = Frame::from_parts(
                RgbaImage::from_pixel(2, 2, Rgba([0, 255, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(50, 1),
            );
            enc.encode_frames([f1, f2]).expect("encode gif");
        }
        let (first, anim) =
            decode_animated_image_bytes(&gif_bytes, Some("image/gif"), Some("spin.gif")).unwrap();
        assert_eq!((first.width, first.height), (2, 2));
        let mut anim = anim.expect("multi-frame animated gif");
        assert_eq!(anim.frames.len(), 2);
        assert!(anim.tick(10.0).is_none());
        let next = anim.tick(50.0).expect("advance to frame 2");
        assert_eq!(&next.rgba[..4], &[0, 255, 0, 255]);
    }
}
