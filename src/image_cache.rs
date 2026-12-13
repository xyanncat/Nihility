use crate::paint::RgbaSprite;
use image::ImageReader;
use resvg::{tiny_skia, usvg};
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::sync::Arc;

pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_DIM: u32 = 4096;
pub const MAX_CACHED_IMAGES: usize = 128;
pub const MAX_CACHE_TOTAL_BYTES: usize = 64 * 1024 * 1024;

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
    let is_image = mime
        .as_deref()
        .map(|m| m.starts_with("image/"))
        .unwrap_or(false);
    if !is_image {
        return Err("Only data:image/* subresources are permitted".to_string());
    }

    let is_base64 = meta_lower.split(';').any(|p| p == "base64");
    let raw_bytes = if is_base64 {
        decode_base64(payload)?
    } else {
        percent_decode_bytes(payload)
    };
    if raw_bytes.len() > MAX_IMAGE_BYTES {
        return Err("data:image payload exceeds 8 MiB cap".to_string());
    }
    Ok((raw_bytes, mime))
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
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
            _ => return Err("Invalid base64 byte in data:image URL".to_string()),
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
            if out.len() > MAX_IMAGE_BYTES {
                return Err("Base64 data:image payload exceeds 8 MiB cap".to_string());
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
}
