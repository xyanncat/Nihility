use crate::forms::FormControlKind;
use crate::layout::{media_control_rects, LayoutOutput, Rect, TextMeasurer};
use crate::media::{format_time_mmss, MediaKind};
use crate::style::Color;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

const EMBEDDED_LOGO_JPEG: &[u8] = include_bytes!("../assets/nihility_logo.jpg");

#[derive(Debug, Clone)]
pub struct RgbaSprite {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl RgbaSprite {
    pub fn load_embedded_logo(size: usize, transparent_black: bool) -> Option<Self> {
        let img =
            image::load_from_memory_with_format(EMBEDDED_LOGO_JPEG, image::ImageFormat::Jpeg)
                .ok()?
                .to_rgba8();
        let src_w = img.width() as usize;
        let src_h = img.height() as usize;
        let src = img.into_raw();
        if src_w == 0 || src_h == 0 || size == 0 {
            return None;
        }

        let mut out = vec![0u8; size * size * 4];
        for dy in 0..size {
            let sy0 = dy * src_h / size;
            let sy1 = ((dy + 1) * src_h / size).max(sy0 + 1).min(src_h);
            for dx in 0..size {
                let sx0 = dx * src_w / size;
                let sx1 = ((dx + 1) * src_w / size).max(sx0 + 1).min(src_w);

                let mut r_sum = 0u32;
                let mut g_sum = 0u32;
                let mut b_sum = 0u32;
                let mut count = 0u32;
                for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        let i = (sy * src_w + sx) * 4;
                        r_sum += src[i] as u32;
                        g_sum += src[i + 1] as u32;
                        b_sum += src[i + 2] as u32;
                        count += 1;
                    }
                }
                let r = (r_sum / count) as u8;
                let g = (g_sum / count) as u8;
                let b = (b_sum / count) as u8;
                let a = if transparent_black {
                    let max_c = r.max(g).max(b);
                    if max_c <= 10 {
                        0
                    } else if max_c < 36 {
                        (((max_c - 10) as f32 / 26.0) * 255.0) as u8
                    } else {
                        255
                    }
                } else {
                    255
                };
                let dst_i = (dy * size + dx) * 4;
                out[dst_i] = r;
                out[dst_i + 1] = g;
                out[dst_i + 2] = b;
                out[dst_i + 3] = a;
            }
        }
        Some(Self {
            width: size,
            height: size,
            rgba: out,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TextStyle {
    pub font_size: f32,
    pub color: Color,
    pub bold: bool,
    pub mono: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    slot: u16,
    ch: char,
    size_tenths: u16,
}

type SharedFont = Arc<fontdue::Font>;
type CachedGlyph = (fontdue::Metrics, Arc<Vec<u8>>);

struct FastSystemFonts {
    sans: Option<SharedFont>,
    sans_bold: Option<SharedFont>,
    mono: Option<SharedFont>,
}

pub struct FontEngine {
    sans: Option<SharedFont>,
    sans_bold: Option<SharedFont>,
    mono: Option<SharedFont>,
    web_fonts: RefCell<HashMap<String, (u16, SharedFont)>>,
    cache: RefCell<HashMap<GlyphKey, CachedGlyph>>,
}

impl FontEngine {
    pub fn new() -> Self {
        let fast = try_load_fast_system_fonts();
        if let (Some(sans), Some(sans_bold), Some(mono)) = (fast.sans, fast.sans_bold, fast.mono) {
            return Self {
                sans: Some(sans),
                sans_bold: Some(sans_bold),
                mono: Some(mono),
                web_fonts: RefCell::new(HashMap::new()),
                cache: RefCell::new(HashMap::new()),
            };
        }

        let mut db = fontdb::Database::new();
        db.load_system_fonts();

        let sans_families = [
            fontdb::Family::Name("Segoe UI"),
            fontdb::Family::Name("Inter"),
            fontdb::Family::Name("Liberation Sans"),
            fontdb::Family::Name("DejaVu Sans"),
            fontdb::Family::Name("Arial"),
            fontdb::Family::SansSerif,
        ];
        let mono_families = [
            fontdb::Family::Name("Cascadia Mono"),
            fontdb::Family::Name("Consolas"),
            fontdb::Family::Name("DejaVu Sans Mono"),
            fontdb::Family::Name("Liberation Mono"),
            fontdb::Family::Monospace,
        ];

        let sans = load_font(&db, &sans_families, false);
        let sans_bold = load_font(&db, &sans_families, true).or_else(|| sans.clone());
        let mono = load_font(&db, &mono_families, false).or_else(|| sans.clone());

        Self {
            sans,
            sans_bold,
            mono,
            web_fonts: RefCell::new(HashMap::new()),
            cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn sync_web_fonts(&self, entries: &[(String, Vec<u8>)]) {
        self.web_fonts.borrow_mut().clear();
        self.cache.borrow_mut().clear();
        for (family, bytes) in entries.iter().take(32) {
            let _ = self.register_web_font(family, bytes);
        }
    }

    pub fn register_web_font(&self, family: &str, bytes: &[u8]) -> Result<(), String> {
        let key = family.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
        if key.is_empty() || bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
            return Err("Invalid web font family or payload size".to_string());
        }
        let sfnt = if bytes.starts_with(b"wOF2") {
            wuff::decompress_woff2(bytes).map_err(|e| format!("WOFF2 decode error: {e:?}"))?
        } else if bytes.starts_with(b"wOFF") {
            wuff::decompress_woff1(bytes).map_err(|e| format!("WOFF decode error: {e:?}"))?
        } else {
            bytes.to_vec()
        };
        let font = Arc::new(
            fontdue::Font::from_bytes(sfnt, fontdue::FontSettings::default())
                .map_err(|e| format!("Font parse error: {e}"))?,
        );
        let mut map = self.web_fonts.borrow_mut();
        if let Some(existing) = map.get_mut(&key) {
            existing.1 = Arc::clone(&font);
            self.cache.borrow_mut().clear();
            return Ok(());
        }
        if map.len() >= 32 {
            return Err("Web font registry limit reached".to_string());
        }
        let slot = (3 + map.len()) as u16;
        map.insert(key, (slot, font));
        Ok(())
    }

    fn pick_font(&self, bold: bool, mono: bool) -> (u16, Option<Arc<fontdue::Font>>) {
        if mono {
            (2, self.mono.as_ref().map(Arc::clone))
        } else if bold {
            (1, self.sans_bold.as_ref().map(Arc::clone))
        } else {
            (0, self.sans.as_ref().map(Arc::clone))
        }
    }

    fn pick_font_for(
        &self,
        custom_family: Option<&str>,
        bold: bool,
        mono: bool,
    ) -> (u16, Option<Arc<fontdue::Font>>) {
        if let Some(name) = custom_family {
            let key = name.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
            if let Some((slot, font)) = self.web_fonts.borrow().get(&key) {
                return (*slot, Some(Arc::clone(font)));
            }
        }
        self.pick_font(bold, mono)
    }

    fn rasterize_char(
        &self,
        slot: u16,
        font: &fontdue::Font,
        ch: char,
        size: f32,
    ) -> (fontdue::Metrics, Arc<Vec<u8>>) {
        let key = GlyphKey {
            slot,
            ch,
            size_tenths: (size * 10.0).round() as u16,
        };
        if let Some((metrics, bitmap)) = self.cache.borrow().get(&key) {
            return (*metrics, Arc::clone(bitmap));
        }
        let (metrics, raw) = font.rasterize(ch, size);
        let bitmap = Arc::new(raw);
        let mut cache = self.cache.borrow_mut();
        if cache.len() > 8192 {
            cache.clear();
        }
        cache.insert(key, (metrics, Arc::clone(&bitmap)));
        (metrics, bitmap)
    }
}

impl Default for FontEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TextMeasurer for FontEngine {
    fn measure(&self, text: &str, font_size: f32, bold: bool, mono: bool) -> f32 {
        self.measure_family(text, font_size, bold, mono, None)
    }

    fn measure_family(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
        custom_family: Option<&str>,
    ) -> f32 {
        let (_, Some(font)) = self.pick_font_for(custom_family, bold, mono) else {
            return text.chars().count() as f32 * (font_size * 0.55);
        };
        text.chars()
            .map(|ch| font.metrics(ch, font_size).advance_width)
            .sum()
    }
}

#[cfg(target_os = "windows")]
fn load_direct_font_candidates(dir: &std::path::Path, files: &[&str]) -> Option<SharedFont> {
    for file in files {
        let path = dir.join(file);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok(font) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
                return Some(Arc::new(font));
            }
        }
    }
    None
}

fn try_load_fast_system_fonts() -> FastSystemFonts {
    #[cfg(target_os = "windows")]
    {
        let root = std::env::var_os("SystemRoot")
            .or_else(|| std::env::var_os("WINDIR"))
            .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
        let fonts_dir = std::path::PathBuf::from(root).join("Fonts");
        let sans = load_direct_font_candidates(&fonts_dir, &["segoeui.ttf", "arial.ttf"]);
        let sans_bold =
            load_direct_font_candidates(&fonts_dir, &["segoeuib.ttf", "arialbd.ttf"])
                .or_else(|| sans.as_ref().map(Arc::clone));
        let mono =
            load_direct_font_candidates(&fonts_dir, &["consola.ttf", "cour.ttf", "lucon.ttf"])
                .or_else(|| sans.as_ref().map(Arc::clone));
        return FastSystemFonts {
            sans,
            sans_bold,
            mono,
        };
    }
    #[cfg(not(target_os = "windows"))]
    {
        FastSystemFonts {
            sans: None,
            sans_bold: None,
            mono: None,
        }
    }
}

fn load_font(
    db: &fontdb::Database,
    families: &[fontdb::Family],
    bold: bool,
) -> Option<Arc<fontdue::Font>> {
    let query = fontdb::Query {
        families,
        weight: if bold {
            fontdb::Weight::BOLD
        } else {
            fontdb::Weight::NORMAL
        },
        stretch: fontdb::Stretch::Normal,
        style: fontdb::Style::Normal,
    };
    let id = db.query(&query).or_else(|| db.faces().next().map(|f| f.id))?;
    db.with_face_data(id, |data, face_index| {
        fontdue::Font::from_bytes(
            data,
            fontdue::FontSettings {
                collection_index: face_index,
                ..Default::default()
            },
        )
        .ok()
        .map(Arc::new)
    })
    .flatten()
}

/// Software framebuffer rasterizer writing `0x00RRGGBB` pixels for `softbuffer`.
pub struct Canvas<'a> {
    pub pixels: &'a mut [u32],
    pub width: i32,
    pub height: i32,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], width: usize, height: usize) -> Self {
        Self {
            pixels,
            width: width as i32,
            height: height as i32,
            clip: Rect {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
            },
        }
    }

    pub fn set_clip(&mut self, rect: Rect) {
        if !rect_is_finite(&rect) {
            self.clip = Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            };
            return;
        }
        let max_w = self.width as f32;
        let max_h = self.height as f32;
        let x0 = rect.x.clamp(0.0, max_w);
        let y0 = rect.y.clamp(0.0, max_h);
        let x1 = (rect.x + rect.width).clamp(x0, max_w);
        let y1 = (rect.y + rect.height).clamp(y0, max_h);
        self.clip = Rect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        };
    }

    pub fn reset_clip(&mut self) {
        self.clip = Rect {
            x: 0.0,
            y: 0.0,
            width: self.width as f32,
            height: self.height as f32,
        };
    }

    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if color.a == 0 || !rect_is_finite(&rect) || rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        let x0 = rect.x.max(self.clip.x).floor() as i32;
        let y0 = rect.y.max(self.clip.y).floor() as i32;
        let x1 = (rect.x + rect.width)
            .min(self.clip.x + self.clip.width)
            .ceil() as i32;
        let y1 = (rect.y + rect.height)
            .min(self.clip.y + self.clip.height)
            .ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        if color.a == 255 {
            let packed = color.to_u32_rgb();
            for y in y0..y1 {
                let row_start = (y * self.width + x0) as usize;
                let row_end = (y * self.width + x1) as usize;
                self.pixels[row_start..row_end].fill(packed);
            }
        } else {
            for y in y0..y1 {
                for x in x0..x1 {
                    self.blend_pixel(x, y, color, color.a);
                }
            }
        }
    }

    fn for_each_rounded_pixel<F: FnMut(&mut Self, i32, i32, f32, f32)>(
        &mut self,
        rect: Rect,
        radius: f32,
        mut f: F,
    ) {
        let r = radius.min(rect.width * 0.5).min(rect.height * 0.5).max(0.0);
        let x0 = rect.x.max(self.clip.x).floor() as i32;
        let y0 = rect.y.max(self.clip.y).floor() as i32;
        let x1 = (rect.x + rect.width)
            .min(self.clip.x + self.clip.width)
            .ceil() as i32;
        let y1 = (rect.y + rect.height)
            .min(self.clip.y + self.clip.height)
            .ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let inner_left = rect.x + r;
        let inner_right = rect.x + rect.width - r;
        let inner_top = rect.y + r;
        let inner_bottom = rect.y + rect.height - r;
        let r_sq = r * r;
        let h_inv = 1.0 / rect.height.max(1.0);

        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let t = ((py - rect.y) * h_inv).clamp(0.0, 1.0);
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let dx = if px < inner_left {
                    inner_left - px
                } else if px > inner_right {
                    px - inner_right
                } else {
                    0.0
                };
                let dy = if py < inner_top {
                    inner_top - py
                } else if py > inner_bottom {
                    py - inner_bottom
                } else {
                    0.0
                };
                let d_sq = dx * dx + dy * dy;
                if d_sq <= r_sq {
                    f(self, x, y, d_sq, t);
                }
            }
        }
    }

    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: Color) {
        if color.a == 0
            || !rect_is_finite(&rect)
            || !radius.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
        {
            return;
        }
        let r = radius.min(rect.width * 0.5).min(rect.height * 0.5).max(0.0);
        if r <= 0.5 {
            self.fill_rect(rect, color);
            return;
        }
        self.for_each_rounded_pixel(rect, r, |c, x, y, _, _| {
            c.blend_pixel(x, y, color, color.a);
        });
    }

    pub fn fill_linear_gradient(
        &mut self,
        rect: Rect,
        radius: f32,
        top: Color,
        bottom: Color,
        alpha_scale: f32,
    ) {
        if !rect_is_finite(&rect) || rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        let lerp_u8 = |a: u8, b: u8, t: f32| -> u8 {
            ((a as f32) + ((b as f32) - (a as f32)) * t).round().clamp(0.0, 255.0) as u8
        };
        self.for_each_rounded_pixel(rect, radius, |c, x, y, _, t| {
            let col = Color::rgba(
                lerp_u8(top.r, bottom.r, t),
                lerp_u8(top.g, bottom.g, t),
                lerp_u8(top.b, bottom.b, t),
                ((lerp_u8(top.a, bottom.a, t) as f32) * alpha_scale).round() as u8,
            );
            if col.a > 0 {
                c.blend_pixel(x, y, col, col.a);
            }
        });
    }

    pub fn stroke_rounded_outline(&mut self, rect: Rect, radius: f32, thickness: f32, color: Color) {
        if color.a == 0 || thickness <= 0.0 || !rect_is_finite(&rect) {
            return;
        }
        let r = radius.min(rect.width * 0.5).min(rect.height * 0.5).max(0.0);
        if r <= 0.5 {
            self.stroke_rect_outline(rect, thickness, color);
            return;
        }
        let inner_left = rect.x + thickness;
        let inner_right = rect.x + rect.width - thickness;
        let inner_top = rect.y + thickness;
        let inner_bottom = rect.y + rect.height - thickness;
        let inner_r_sq = (r - thickness).max(0.0).powi(2);
        let c_left = rect.x + r;
        let c_right = rect.x + rect.width - r;
        let c_top = rect.y + r;
        let c_bottom = rect.y + rect.height - r;
        self.for_each_rounded_pixel(rect, r, |c, x, y, d_sq, _| {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let in_corner = (px < c_left || px > c_right) && (py < c_top || py > c_bottom);
            let on_edge = if in_corner {
                d_sq >= inner_r_sq
            } else {
                px < inner_left || px > inner_right || py < inner_top || py > inner_bottom
            };
            if on_edge {
                c.blend_pixel(x, y, color, color.a);
            }
        });
    }

    pub fn stroke_rect_outline(&mut self, rect: Rect, thickness: f32, color: Color) {
        if color.a == 0 || thickness <= 0.0 {
            return;
        }
        self.fill_rect(
            Rect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: thickness,
            },
            color,
        );
        self.fill_rect(
            Rect {
                x: rect.x,
                y: rect.y + rect.height - thickness,
                width: rect.width,
                height: thickness,
            },
            color,
        );
        self.fill_rect(
            Rect {
                x: rect.x,
                y: rect.y,
                width: thickness,
                height: rect.height,
            },
            color,
        );
        self.fill_rect(
            Rect {
                x: rect.x + rect.width - thickness,
                y: rect.y,
                width: thickness,
                height: rect.height,
            },
            color,
        );
    }

    pub fn draw_text(
        &mut self,
        fonts: &FontEngine,
        text: &str,
        x: f32,
        y: f32,
        style: TextStyle,
    ) -> f32 {
        self.draw_text_for_family(fonts, text, x, y, style, None)
    }

    pub fn draw_text_for_family(
        &mut self,
        fonts: &FontEngine,
        text: &str,
        x: f32,
        y: f32,
        style: TextStyle,
        custom_family: Option<&str>,
    ) -> f32 {
        if style.color.a == 0
            || text.is_empty()
            || !x.is_finite()
            || !y.is_finite()
            || !style.font_size.is_finite()
            || x < -100_000.0
            || x > 100_000.0
            || y < -100_000.0
            || y > 100_000.0
        {
            return 0.0;
        }
        let (slot, Some(font)) = fonts.pick_font_for(custom_family, style.bold, style.mono) else {
            return self.draw_fallback_text(text, x, y, style.font_size, style.color);
        };

        let ascent = font
            .horizontal_line_metrics(style.font_size)
            .map(|lm| lm.ascent)
            .unwrap_or(style.font_size * 0.8);
        let baseline_y = y + ascent;
        let mut pen_x = x;

        for ch in text.chars() {
            let (metrics, bitmap) = fonts.rasterize_char(slot, &font, ch, style.font_size);
            if metrics.width > 0 && metrics.height > 0 && pen_x.is_finite() {
                let gx = (pen_x.round() as i32).saturating_add(metrics.xmin);
                let gy = (baseline_y.round() as i32)
                    .saturating_sub(metrics.height as i32)
                    .saturating_sub(metrics.ymin);
                for row in 0..metrics.height {
                    let py = gy.saturating_add(row as i32);
                    if py < self.clip.y as i32 || py >= (self.clip.y + self.clip.height) as i32 {
                        continue;
                    }
                    for col in 0..metrics.width {
                        let px = gx.saturating_add(col as i32);
                        if px < self.clip.x as i32 || px >= (self.clip.x + self.clip.width) as i32 {
                            continue;
                        }
                        let cov = bitmap[row * metrics.width + col];
                        if cov > 0 {
                            let alpha = ((cov as u16 * style.color.a as u16) / 255) as u8;
                            self.blend_pixel(px, py, style.color, alpha);
                        }
                    }
                }
            }
            pen_x += metrics.advance_width;
            if pen_x > self.clip.x + self.clip.width + 64.0 {
                break;
            }
        }
        pen_x - x
    }

    fn draw_fallback_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        font_size: f32,
        color: Color,
    ) -> f32 {
        let cell_w = font_size * 0.55;
        let mut pen_x = x;
        for ch in text.chars() {
            if !ch.is_whitespace() {
                self.fill_rect(
                    Rect {
                        x: pen_x + 1.0,
                        y: y + font_size * 0.2,
                        width: (cell_w - 2.0).max(2.0),
                        height: (font_size * 0.65).max(3.0),
                    },
                    color,
                );
            }
            pen_x += cell_w;
        }
        pen_x - x
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, fg: Color, alpha: u8) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || alpha == 0 {
            return;
        }
        let idx = (y * self.width + x) as usize;
        if alpha == 255 {
            self.pixels[idx] = fg.to_u32_rgb();
            return;
        }
        let bg = self.pixels[idx];
        let a = alpha as u32;
        let inv = 255 - a;
        let bg_r = (bg >> 16) & 0xFF;
        let bg_g = (bg >> 8) & 0xFF;
        let bg_b = bg & 0xFF;

        let r = (fg.r as u32 * a + bg_r * inv) / 255;
        let g = (fg.g as u32 * a + bg_g * inv) / 255;
        let b = (fg.b as u32 * a + bg_b * inv) / 255;
        self.pixels[idx] = (r << 16) | (g << 8) | b;
    }

    pub fn draw_sprite(&mut self, sprite: &RgbaSprite, dst_x: i32, dst_y: i32) {
        for sy in 0..sprite.height {
            let py = dst_y + sy as i32;
            if py < self.clip.y as i32 || py >= (self.clip.y + self.clip.height) as i32 {
                continue;
            }
            for sx in 0..sprite.width {
                let px = dst_x + sx as i32;
                if px < self.clip.x as i32 || px >= (self.clip.x + self.clip.width) as i32 {
                    continue;
                }
                let i = (sy * sprite.width + sx) * 4;
                let a = sprite.rgba[i + 3];
                if a > 0 {
                    let c = Color::rgb(sprite.rgba[i], sprite.rgba[i + 1], sprite.rgba[i + 2]);
                    self.blend_pixel(px, py, c, a);
                }
            }
        }
    }

    pub fn draw_sprite_scaled(&mut self, sprite: &RgbaSprite, dst: Rect) {
        if sprite.width == 0
            || sprite.height == 0
            || !rect_is_finite(&dst)
            || dst.width <= 0.0
            || dst.height <= 0.0
        {
            return;
        }
        let dst_w = dst.width.round().max(1.0) as usize;
        let dst_h = dst.height.round().max(1.0) as usize;
        if dst_w == sprite.width && dst_h == sprite.height {
            self.draw_sprite(sprite, dst.x.round() as i32, dst.y.round() as i32);
            return;
        }

        let x0 = dst.x.max(self.clip.x).floor() as i32;
        let y0 = dst.y.max(self.clip.y).floor() as i32;
        let x1 = (dst.x + dst.width)
            .min(self.clip.x + self.clip.width)
            .ceil() as i32;
        let y1 = (dst.y + dst.height)
            .min(self.clip.y + self.clip.height)
            .ceil() as i32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let sw_max = (sprite.width - 1) as f32;
        let sh_max = (sprite.height - 1) as f32;

        for py in y0..y1 {
            let v = (((py as f32 + 0.5) - dst.y) / dst.height) * sprite.height as f32 - 0.5;
            let sy0 = v.clamp(0.0, sh_max).floor() as usize;
            let sy1 = (sy0 + 1).min(sprite.height - 1);
            let ty = (v - sy0 as f32).clamp(0.0, 1.0);

            for px in x0..x1 {
                let u = (((px as f32 + 0.5) - dst.x) / dst.width) * sprite.width as f32 - 0.5;
                let sx0 = u.clamp(0.0, sw_max).floor() as usize;
                let sx1 = (sx0 + 1).min(sprite.width - 1);
                let tx = (u - sx0 as f32).clamp(0.0, 1.0);

                let i00 = (sy0 * sprite.width + sx0) * 4;
                let i10 = (sy0 * sprite.width + sx1) * 4;
                let i01 = (sy1 * sprite.width + sx0) * 4;
                let i11 = (sy1 * sprite.width + sx1) * 4;

                let sample = |ch: usize| -> u8 {
                    let c00 = sprite.rgba[i00 + ch] as f32;
                    let c10 = sprite.rgba[i10 + ch] as f32;
                    let c01 = sprite.rgba[i01 + ch] as f32;
                    let c11 = sprite.rgba[i11 + ch] as f32;
                    let top = c00 + (c10 - c00) * tx;
                    let bot = c01 + (c11 - c01) * tx;
                    (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8
                };

                let a = sample(3);
                if a > 0 {
                    let c = Color::rgb(sample(0), sample(1), sample(2));
                    self.blend_pixel(px, py, c, a);
                }
            }
        }
    }
}

fn rect_is_finite(rect: &Rect) -> bool {
    rect.x.is_finite() && rect.y.is_finite() && rect.width.is_finite() && rect.height.is_finite()
}

fn intersect_viewport_clip(viewport: Rect, doc_clip: Option<Rect>, scroll_y: f32, fixed: bool) -> Rect {
    let Some(c) = doc_clip else {
        return viewport;
    };
    let sy = if fixed { 0.0 } else { scroll_y };
    let x1 = viewport.x.max(viewport.x + c.x);
    let y1 = viewport.y.max(viewport.y + c.y - sy);
    let x2 = (viewport.x + viewport.width).min(viewport.x + c.x + c.width);
    let y2 = (viewport.y + viewport.height).min(viewport.y + c.y - sy + c.height);
    Rect {
        x: x1,
        y: y1,
        width: (x2 - x1).max(0.0),
        height: (y2 - y1).max(0.0),
    }
}

/// Paint the web document layout into `viewport` on `canvas` with vertical scroll offset `scroll_y`.
pub fn paint_document(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    layout: &LayoutOutput,
    viewport: Rect,
    scroll_y: f32,
) {
    canvas.set_clip(viewport);
    canvas.fill_rect(viewport, layout.page_bg);

    for (z_layer, tier) in crate::layout::collect_paint_z_layers(layout) {
        for box_frag in layout
            .boxes
            .iter()
            .filter(|b| b.z_index == z_layer && b.layer_tier == tier)
        {
            let sy = if box_frag.fixed { 0.0 } else { scroll_y };
            let r = Rect {
                x: viewport.x + box_frag.rect.x,
                y: viewport.y + box_frag.rect.y - sy,
                width: box_frag.rect.width,
                height: box_frag.rect.height,
            };
            if r.y + r.height < viewport.y || r.y > viewport.y + viewport.height {
                continue;
            }
            let clip = intersect_viewport_clip(viewport, box_frag.clip, scroll_y, box_frag.fixed);
            if clip.width <= 0.0 || clip.height <= 0.0 {
                continue;
            }
            if box_frag.clip.is_some() {
                canvas.set_clip(clip);
            }
            let alpha_scale = box_frag.opacity.clamp(0.0, 1.0);
            let bg = Color::rgba(
                box_frag.background.r,
                box_frag.background.g,
                box_frag.background.b,
                ((box_frag.background.a as f32) * alpha_scale).round() as u8,
            );
            let bc = Color::rgba(
                box_frag.border_color.r,
                box_frag.border_color.g,
                box_frag.border_color.b,
                ((box_frag.border_color.a as f32) * alpha_scale).round() as u8,
            );
            if let Some(sh) = box_frag.box_shadow {
                let steps = if sh.blur > 1.0 { 3 } else { 1 };
                for s in 0..steps {
                    let spread = (sh.blur * 0.28) * ((steps - s) as f32);
                    let sr = Rect {
                        x: r.x + sh.offset_x - spread,
                        y: r.y + sh.offset_y - spread,
                        width: r.width + spread * 2.0,
                        height: r.height + spread * 2.0,
                    };
                    let sa = ((sh.color.a as f32) * alpha_scale / (steps as f32 + 0.5)).round() as u8;
                    if sa > 0 {
                        canvas.fill_rounded_rect(
                            sr,
                            box_frag.border_radius + spread,
                            Color::rgba(sh.color.r, sh.color.g, sh.color.b, sa),
                        );
                    }
                }
            }
            if let Some(grad) = box_frag.background_gradient {
                canvas.fill_linear_gradient(
                    r,
                    box_frag.border_radius,
                    grad.top,
                    grad.bottom,
                    alpha_scale,
                );
            } else if bg.a > 0 {
                if box_frag.border_radius > 0.5 {
                    canvas.fill_rounded_rect(r, box_frag.border_radius, bg);
                } else {
                    canvas.fill_rect(r, bg);
                }
            }
            let bw = box_frag.border_width;
            if bc.a > 0 {
                if box_frag.border_radius > 0.5
                    && (bw.top - bw.left).abs() < 0.5
                    && bw.top > 0.0
                {
                    canvas.stroke_rounded_outline(r, box_frag.border_radius, bw.top, bc);
                } else {
                    if bw.top > 0.0 {
                        canvas.fill_rect(
                            Rect {
                                x: r.x,
                                y: r.y,
                                width: r.width,
                                height: bw.top,
                            },
                            bc,
                        );
                    }
                    if bw.bottom > 0.0 {
                        canvas.fill_rect(
                            Rect {
                                x: r.x,
                                y: r.y + r.height - bw.bottom,
                                width: r.width,
                                height: bw.bottom,
                            },
                            bc,
                        );
                    }
                    if bw.left > 0.0 {
                        canvas.fill_rect(
                            Rect {
                                x: r.x,
                                y: r.y,
                                width: bw.left,
                                height: r.height,
                            },
                            bc,
                        );
                    }
                    if bw.right > 0.0 {
                        canvas.fill_rect(
                            Rect {
                                x: r.x + r.width - bw.right,
                                y: r.y,
                                width: bw.right,
                                height: r.height,
                            },
                            bc,
                        );
                    }
                }
            }
            if box_frag.clip.is_some() {
                canvas.set_clip(viewport);
            }
        }

        for img_frag in layout
            .images
            .iter()
            .filter(|i| i.z_index == z_layer && i.layer_tier == tier)
        {
            let sy = if img_frag.fixed { 0.0 } else { scroll_y };
            let r = Rect {
                x: viewport.x + img_frag.rect.x,
                y: viewport.y + img_frag.rect.y - sy,
                width: img_frag.rect.width,
                height: img_frag.rect.height,
            };
            if r.y + r.height < viewport.y || r.y > viewport.y + viewport.height {
                continue;
            }
            let clip = intersect_viewport_clip(viewport, img_frag.clip, scroll_y, img_frag.fixed);
            if clip.width <= 0.0 || clip.height <= 0.0 {
                continue;
            }
            if img_frag.clip.is_some() {
                canvas.set_clip(clip);
            }
            canvas.draw_sprite_scaled(&img_frag.sprite, r);
            if img_frag.clip.is_some() {
                canvas.set_clip(viewport);
            }
        }

        for ctrl in layout
            .controls
            .iter()
            .filter(|c| c.z_index == z_layer && c.layer_tier == tier)
        {
            let sy = if ctrl.fixed { 0.0 } else { scroll_y };
            let r = Rect {
                x: viewport.x + ctrl.rect.x,
                y: viewport.y + ctrl.rect.y - sy,
                width: ctrl.rect.width,
                height: ctrl.rect.height,
            };
            if r.y + r.height < viewport.y || r.y > viewport.y + viewport.height {
                continue;
            }
            let clip = intersect_viewport_clip(viewport, ctrl.clip, scroll_y, ctrl.fixed);
            if clip.width <= 0.0 || clip.height <= 0.0 {
                continue;
            }
            if ctrl.clip.is_some() {
                canvas.set_clip(clip);
            }
        match ctrl.kind {
            FormControlKind::Checkbox => {
                canvas.fill_rounded_rect(r, 3.0, Color::rgb(26, 30, 42));
                canvas.stroke_rect_outline(
                    r,
                    1.0,
                    if ctrl.checked {
                        Color::rgb(139, 92, 246)
                    } else {
                        Color::rgb(90, 98, 122)
                    },
                );
                if ctrl.checked {
                    canvas.fill_rounded_rect(
                        Rect {
                            x: r.x + 3.0,
                            y: r.y + 3.0,
                            width: (r.width - 6.0).max(2.0),
                            height: (r.height - 6.0).max(2.0),
                        },
                        2.0,
                        Color::rgb(139, 92, 246),
                    );
                }
            }
            FormControlKind::SubmitButton | FormControlKind::File => {
                let bg = if ctrl.kind == FormControlKind::File {
                    Color::rgb(46, 54, 78)
                } else {
                    Color::rgb(109, 76, 240)
                };
                canvas.fill_rounded_rect(r, 6.0, bg);
                let tw = fonts.measure(&ctrl.display_text, 13.0, true, false);
                let tx = r.x + ((r.width - tw) * 0.5).max(4.0);
                let ty = r.y + ((r.height - 14.0) * 0.5).max(3.0);
                canvas.set_clip(intersect_viewport_clip(
                    r,
                    Some(clip),
                    0.0,
                    true,
                ));
                canvas.draw_text(
                    fonts,
                    &ctrl.display_text,
                    tx,
                    ty,
                    TextStyle {
                        font_size: 13.0,
                        color: Color::WHITE,
                        bold: true,
                        mono: false,
                    },
                );
                canvas.set_clip(clip);
            }
            FormControlKind::Text | FormControlKind::Password | FormControlKind::Textarea => {
                canvas.fill_rounded_rect(r, 5.0, Color::rgb(22, 26, 36));
                canvas.stroke_rect_outline(
                    r,
                    1.5,
                    if ctrl.focused {
                        Color::rgb(139, 92, 246)
                    } else {
                        Color::rgb(64, 72, 96)
                    },
                );
                canvas.set_clip(intersect_viewport_clip(
                    Rect {
                        x: r.x + 6.0,
                        y: r.y + 2.0,
                        width: (r.width - 12.0).max(4.0),
                        height: (r.height - 4.0).max(4.0),
                    },
                    Some(clip),
                    0.0,
                    true,
                ));
                let fg = if ctrl.is_placeholder {
                    Color::rgb(120, 128, 152)
                } else {
                    Color::rgb(232, 236, 246)
                };
                let ty = r.y + 7.0;
                let drawn_w = canvas.draw_text(
                    fonts,
                    &ctrl.display_text,
                    r.x + 8.0,
                    ty,
                    TextStyle {
                        font_size: 13.0,
                        color: fg,
                        bold: false,
                        mono: false,
                    },
                );
                if ctrl.focused {
                    let caret_x = if ctrl.is_placeholder {
                        r.x + 8.0
                    } else {
                        r.x + 8.0 + drawn_w + 1.0
                    };
                    canvas.fill_rect(
                        Rect {
                            x: caret_x,
                            y: r.y + 6.0,
                            width: 1.5,
                            height: 16.0,
                        },
                        Color::rgb(167, 139, 250),
                    );
                }
                canvas.set_clip(clip);
            }
        }
        if ctrl.clip.is_some() {
            canvas.set_clip(viewport);
        }
    }

        for media_frag in layout
            .media_boxes
            .iter()
            .filter(|m| m.z_index == z_layer && m.layer_tier == tier)
        {
            let sy = if media_frag.fixed { 0.0 } else { scroll_y };
            let r = Rect {
                x: viewport.x + media_frag.rect.x,
                y: viewport.y + media_frag.rect.y - sy,
                width: media_frag.rect.width,
                height: media_frag.rect.height,
            };
            if r.y + r.height < viewport.y || r.y > viewport.y + viewport.height {
                continue;
            }
            let clip =
                intersect_viewport_clip(viewport, media_frag.clip, scroll_y, media_frag.fixed);
            if clip.width <= 0.0 || clip.height <= 0.0 {
                continue;
            }
            if media_frag.clip.is_some() {
                canvas.set_clip(clip);
            }
        canvas.fill_rounded_rect(r, 6.0, Color::rgb(14, 17, 25));
        canvas.stroke_rect_outline(r, 1.0, Color::rgb(52, 60, 84));
        let (bar_rect, play_rect, seek_rect, mute_rect) = media_control_rects(r);

        if media_frag.snapshot.kind == MediaKind::Video {
            let video_h = (bar_rect.y - r.y).max(0.0);
            if video_h > 4.0 {
                let video_rect = Rect {
                    x: r.x + 1.0,
                    y: r.y + 1.0,
                    width: (r.width - 2.0).max(1.0),
                    height: (video_h - 1.0).max(1.0),
                };
                if let Some(frame) = &media_frag.snapshot.frame {
                    canvas.draw_sprite_scaled(frame, video_rect);
                } else {
                    canvas.draw_text(
                        fonts,
                        &media_frag.snapshot.status_label,
                        video_rect.x + 12.0,
                        video_rect.y + (video_rect.height * 0.5 - 7.0).max(8.0),
                        TextStyle {
                            font_size: 13.0,
                            color: Color::rgb(176, 184, 210),
                            bold: false,
                            mono: true,
                        },
                    );
                }
            }
        }

        canvas.fill_rect(bar_rect, Color::rgb(22, 26, 38));
        let play_label = if media_frag.snapshot.playing { "||" } else { ">" };
        canvas.fill_rounded_rect(
            Rect {
                x: play_rect.x + 4.0,
                y: play_rect.y + 4.0,
                width: (play_rect.width - 8.0).max(8.0),
                height: (play_rect.height - 8.0).max(8.0),
            },
            4.0,
            Color::rgb(109, 76, 240),
        );
        canvas.draw_text(
            fonts,
            play_label,
            play_rect.x + 14.0,
            play_rect.y + 9.0,
            TextStyle {
                font_size: 13.0,
                color: Color::WHITE,
                bold: true,
                mono: true,
            },
        );

        canvas.fill_rounded_rect(seek_rect, 4.0, Color::rgb(46, 52, 72));
        let ratio = if media_frag.snapshot.duration_secs > 0.0 {
            (media_frag.snapshot.position_secs / media_frag.snapshot.duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if ratio > 0.0 {
            canvas.fill_rounded_rect(
                Rect {
                    x: seek_rect.x,
                    y: seek_rect.y,
                    width: (seek_rect.width * ratio).max(4.0),
                    height: seek_rect.height,
                },
                4.0,
                Color::rgb(139, 92, 246),
            );
        }

        let time_str = format!(
            "{}/{}",
            format_time_mmss(media_frag.snapshot.position_secs),
            format_time_mmss(media_frag.snapshot.duration_secs)
        );
        canvas.draw_text(
            fonts,
            &time_str,
            seek_rect.x + 6.0,
            bar_rect.y + 2.0,
            TextStyle {
                font_size: 10.0,
                color: Color::rgb(206, 212, 232),
                bold: false,
                mono: true,
            },
        );

        let mute_label = if media_frag.snapshot.muted { "MUTE" } else { "VOL" };
        canvas.fill_rounded_rect(
            Rect {
                x: mute_rect.x + 2.0,
                y: mute_rect.y + 4.0,
                width: (mute_rect.width - 6.0).max(8.0),
                height: (mute_rect.height - 8.0).max(8.0),
            },
            4.0,
            if media_frag.snapshot.muted {
                Color::rgb(96, 48, 60)
            } else {
                Color::rgb(42, 48, 68)
            },
        );
        canvas.draw_text(
            fonts,
            mute_label,
            mute_rect.x + 9.0,
            mute_rect.y + 10.0,
            TextStyle {
                font_size: 11.0,
                color: Color::WHITE,
                bold: true,
                mono: true,
            },
        );
            if media_frag.clip.is_some() {
                canvas.set_clip(viewport);
            }
        }

        for text_frag in layout
            .texts
            .iter()
            .filter(|t| t.z_index == z_layer && t.layer_tier == tier)
        {
            let sy = if text_frag.fixed { 0.0 } else { scroll_y };
            let draw_y = viewport.y + text_frag.y - sy;
            if draw_y + text_frag.font_size * 1.5 < viewport.y
                || draw_y > viewport.y + viewport.height
            {
                continue;
            }
            let clip =
                intersect_viewport_clip(viewport, text_frag.clip, scroll_y, text_frag.fixed);
            if clip.width <= 0.0 || clip.height <= 0.0 {
                continue;
            }
            if text_frag.clip.is_some() {
                canvas.set_clip(clip);
            }
            let draw_x = viewport.x + text_frag.x;
            let drawn_w = canvas.draw_text_for_family(
                fonts,
                &text_frag.text,
                draw_x,
                draw_y,
                TextStyle {
                    font_size: text_frag.font_size,
                    color: text_frag.color,
                    bold: text_frag.bold,
                    mono: text_frag.mono,
                },
                text_frag.custom_font.as_deref(),
            );
            if text_frag.underline {
                canvas.fill_rect(
                    Rect {
                        x: draw_x,
                        y: draw_y + text_frag.font_size * 0.92,
                        width: drawn_w.max(text_frag.width),
                        height: 1.0,
                    },
                    text_frag.color,
                );
            }
            if text_frag.clip.is_some() {
                canvas.set_clip(viewport);
            }
        }
    } // end z_layer

    for sc in &layout.scroll_containers {
        if sc.max_scroll_y <= 1.0 || sc.rect.height < 16.0 || sc.rect.width < 12.0 {
            continue;
        }
        let sy = if sc.fixed { 0.0 } else { scroll_y };
        let clip = intersect_viewport_clip(viewport, sc.clip, scroll_y, sc.fixed);
        if clip.width <= 0.0 || clip.height <= 0.0 {
            continue;
        }
        canvas.set_clip(clip);
        let track_h = sc.rect.height;
        let thumb_h = (track_h * (track_h / (track_h + sc.max_scroll_y))).clamp(18.0, track_h);
        let ratio = (sc.scroll_y / sc.max_scroll_y).clamp(0.0, 1.0);
        let thumb_y = viewport.y + sc.rect.y - sy + (track_h - thumb_h) * ratio;
        canvas.fill_rounded_rect(
            Rect {
                x: viewport.x + sc.rect.x + sc.rect.width - 7.0,
                y: thumb_y + 2.0,
                width: 4.0,
                height: (thumb_h - 4.0).max(8.0),
            },
            2.0,
            Color::rgba(148, 163, 184, 140),
        );
    }

    canvas.reset_clip();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;
    use crate::layout::layout_document;
    use crate::net::fetch_document;
    use crate::style::compute_styles;
    use url::Url;

    #[test]
    fn renders_builtin_home_to_nonempty_framebuffer() {
        let fonts = FontEngine::new();
        let resp = fetch_document(&Url::parse("about:nihility").unwrap()).unwrap();
        let doc = parse_html(&resp.body);
        let styles = compute_styles(&doc, &[]);
        let layout = layout_document(&doc, &styles, 800.0, &fonts);

        let mut pixels = vec![0u32; 800 * 600];
        let mut canvas = Canvas::new(&mut pixels, 800, 600);
        paint_document(
            &mut canvas,
            &fonts,
            &layout,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
            },
            0.0,
        );

        let bg = layout.page_bg.to_u32_rgb();
        let non_bg_pixels = pixels.iter().filter(|&&p| p != bg).count();
        assert!(non_bg_pixels > 500, "expected rendered cards and text");
        let (_, f1) = fonts.pick_font(false, false);
        let (_, f2) = fonts.pick_font(false, false);
        if let (Some(a), Some(b)) = (f1, f2) {
            assert!(Arc::ptr_eq(&a, &b), "FontEngine::pick_font must reuse shared Arc<Font>");
        }
    }

    #[test]
    fn decodes_embedded_nihility_logo_sprites() {
        let icon = RgbaSprite::load_embedded_logo(64, false).expect("icon decode failed");
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
        let toolbar = RgbaSprite::load_embedded_logo(30, true).expect("toolbar sprite decode failed");
        let opaque_pixels = toolbar
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 200)
            .count();
        assert!(opaque_pixels > 100, "expected visible purple logo pixels");
    }

    #[test]
    fn validates_web_font_registration_and_woff_headers() {
        let fonts = FontEngine::new();
        assert!(fonts.register_web_font("CustomSans", b"wOF2bad").is_err());
        assert!(fonts.register_web_font("", b"bad").is_err());
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let small_font_bytes = db.faces().find_map(|face| {
            let fontdb::Source::File(path) = &face.source else {
                return None;
            };
            let bytes = std::fs::read(path).ok()?;
            if bytes.is_empty() || bytes.len() > 4 * 1024 * 1024 {
                return None;
            }
            fontdue::Font::from_bytes(bytes.clone(), fontdue::FontSettings::default()).ok()?;
            Some(bytes)
        });
        if let Some(bytes) = small_font_bytes {
            fonts.register_web_font("NihilityTestSans", &bytes).unwrap();
            assert!(
                fonts.measure_family("Hello", 16.0, false, false, Some("NihilityTestSans"))
                    > 0.0
            );
        }
    }
}
