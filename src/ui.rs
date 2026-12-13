use crate::browser::BrowserState;
use crate::layout::{Rect, TextMeasurer};
use crate::paint::{paint_document, Canvas, FontEngine, RgbaSprite, TextStyle};
use crate::style::Color;

pub const TOOLBAR_HEIGHT: f32 = 52.0;

const CHROME_BG: Color = Color::rgb(17, 19, 26);
const CHROME_BORDER: Color = Color::rgb(37, 41, 56);
const BTN_BG: Color = Color::rgb(26, 30, 41);
const BTN_HOVER_BG: Color = Color::rgb(39, 44, 61);
const BTN_TEXT: Color = Color::rgb(228, 231, 240);
const BTN_DISABLED_TEXT: Color = Color::rgb(90, 96, 118);
const URL_BG: Color = Color::rgb(25, 29, 40);
const URL_BORDER: Color = Color::rgb(42, 48, 66);
const ACCENT: Color = Color::rgb(124, 92, 255);
const SHIELD_OK: Color = Color::rgb(52, 211, 153);
const SELECTION_BG: Color = Color::rgb(57, 44, 122);
const PILL_BG: Color = Color::rgb(20, 23, 34);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    Home,
    Back,
    Forward,
    Reload,
    UrlBar,
    Bookmarks,
    Vault,
    Shield,
    Toolbar,
    Viewport,
}

pub struct ToolbarLayout {
    pub home: Rect,
    pub back: Rect,
    pub forward: Rect,
    pub reload: Rect,
    pub url_bar: Rect,
    pub bookmarks: Rect,
    pub vault: Rect,
    pub shield: Rect,
    pub viewport: Rect,
}

impl ToolbarLayout {
    pub fn compute(width: f32, height: f32) -> Self {
        let w = width.max(240.0);
        let btn_y = 10.0;
        let btn_sz = 32.0;
        let gap = if w < 520.0 { 4.0 } else { 6.0 };
        let mut x = 10.0;

        let home = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let back = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let forward = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let reload = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + 8.0;

        let right_pill_w = if w < 520.0 { 42.0 } else { 56.0 };
        let shield_w = if w < 520.0 { 48.0 } else { 72.0 };
        let right_total = right_pill_w * 2.0 + shield_w + gap * 2.0 + 10.0;
        let rx = (w - right_total).max(x + 60.0).min(w - right_total);

        let bookmarks = Rect { x: rx, y: btn_y, width: right_pill_w, height: btn_sz };
        let vault = Rect {
            x: rx + right_pill_w + gap,
            y: btn_y,
            width: right_pill_w,
            height: btn_sz,
        };
        let shield = Rect {
            x: rx + (right_pill_w + gap) * 2.0,
            y: btn_y,
            width: shield_w,
            height: btn_sz,
        };

        let url_w = (rx - x - 8.0).max(50.0);
        let url_bar = Rect {
            x,
            y: 9.0,
            width: url_w,
            height: 34.0,
        };
        let viewport = Rect {
            x: 0.0,
            y: TOOLBAR_HEIGHT,
            width: width.max(1.0),
            height: (height - TOOLBAR_HEIGHT).max(1.0),
        };

        Self {
            home,
            back,
            forward,
            reload,
            url_bar,
            bookmarks,
            vault,
            shield,
            viewport,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> UiAction {
        if self.home.contains(px, py) {
            UiAction::Home
        } else if self.back.contains(px, py) {
            UiAction::Back
        } else if self.forward.contains(px, py) {
            UiAction::Forward
        } else if self.reload.contains(px, py) {
            UiAction::Reload
        } else if self.url_bar.contains(px, py) {
            UiAction::UrlBar
        } else if self.bookmarks.contains(px, py) {
            UiAction::Bookmarks
        } else if self.vault.contains(px, py) {
            UiAction::Vault
        } else if self.shield.contains(px, py) {
            UiAction::Shield
        } else if py < TOOLBAR_HEIGHT {
            UiAction::Toolbar
        } else {
            UiAction::Viewport
        }
    }
}

pub struct UiState {
    pub url_input: String,
    pub url_focused: bool,
    pub url_selected_all: bool,
    pub cursor_pos: (f32, f32),
}

impl UiState {
    pub fn new(initial_url: &str) -> Self {
        Self {
            url_input: initial_url.to_string(),
            url_focused: false,
            url_selected_all: false,
            cursor_pos: (0.0, 0.0),
        }
    }

    pub fn sync_url(&mut self, url: &str) {
        if !self.url_focused {
            self.url_input = url.to_string();
        }
    }

    pub fn focus_url_bar(&mut self, current_url: &str) {
        self.url_focused = true;
        self.url_input = current_url.to_string();
        self.url_selected_all = true;
    }

    pub fn push_text(&mut self, text: &str) {
        if self.url_selected_all {
            self.url_input.clear();
            self.url_selected_all = false;
        }
        self.url_input.push_str(text);
    }

    pub fn backspace(&mut self) {
        if self.url_selected_all {
            self.url_input.clear();
            self.url_selected_all = false;
        } else {
            self.url_input.pop();
        }
    }
}

pub fn render_browser_frame(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    fonts: &FontEngine,
    logo: Option<&RgbaSprite>,
    browser: &BrowserState,
    ui: &UiState,
) {
    let mut canvas = Canvas::new(pixels, width, height);
    let tb = ToolbarLayout::compute(width as f32, height as f32);

    // 1. Web document viewport
    paint_document(&mut canvas, fonts, &browser.layout, tb.viewport, browser.scroll_y);

    // 2. Slim custom scrollbar
    paint_scrollbar(&mut canvas, tb.viewport, browser);

    // 3. Bottom-left link or status preview pill
    if let Some(href) = &browser.hovered_link {
        paint_bottom_pill(&mut canvas, fonts, tb.viewport, href);
    } else if browser.loading && !browser.status_text.is_empty() {
        paint_bottom_pill(&mut canvas, fonts, tb.viewport, &browser.status_text);
    }

    // 4. Nihility top toolbar chrome
    canvas.fill_rect(
        Rect {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: TOOLBAR_HEIGHT,
        },
        CHROME_BG,
    );
    canvas.fill_rect(
        Rect {
            x: 0.0,
            y: TOOLBAR_HEIGHT - 1.0,
            width: width as f32,
            height: 1.0,
        },
        CHROME_BORDER,
    );

    let (mx, my) = ui.cursor_pos;

    // Logo Home button
    let home_bg = if tb.home.contains(mx, my) { BTN_HOVER_BG } else { BTN_BG };
    canvas.fill_rounded_rect(tb.home, 8.0, home_bg);
    if let Some(sprite) = logo {
        let lx = (tb.home.x + (tb.home.width - sprite.width as f32) * 0.5).round() as i32;
        let ly = (tb.home.y + (tb.home.height - sprite.height as f32) * 0.5).round() as i32;
        canvas.draw_sprite(sprite, lx, ly);
    } else {
        draw_nav_btn(&mut canvas, fonts, tb.home, "N", true, tb.home.contains(mx, my));
    }

    draw_nav_btn(&mut canvas, fonts, tb.back, "<", browser.can_go_back(), tb.back.contains(mx, my));
    draw_nav_btn(
        &mut canvas,
        fonts,
        tb.forward,
        ">",
        browser.can_go_forward(),
        tb.forward.contains(mx, my),
    );
    draw_nav_btn(&mut canvas, fonts, tb.reload, "R", true, tb.reload.contains(mx, my));

    // Right-side privacy & import pills
    draw_pill_btn(
        &mut canvas,
        fonts,
        tb.bookmarks,
        "BM",
        BTN_TEXT,
        tb.bookmarks.contains(mx, my),
    );
    draw_pill_btn(
        &mut canvas,
        fonts,
        tb.vault,
        "Vault",
        BTN_TEXT,
        tb.vault.contains(mx, my),
    );
    let shield_label = format!("S:{}", browser.shield.total_blocked());
    draw_pill_btn(
        &mut canvas,
        fonts,
        tb.shield,
        &shield_label,
        SHIELD_OK,
        tb.shield.contains(mx, my),
    );

    // 5. Pill URL bar with HTTPS / privacy status indicator dot
    canvas.fill_rounded_rect(tb.url_bar, 10.0, URL_BG);
    let border_col = if ui.url_focused { ACCENT } else { URL_BORDER };
    canvas.stroke_rect_outline(tb.url_bar, 1.0, border_col);

    let dot_col = if browser.current_url.scheme() == "https" || browser.current_url.scheme() == "about" {
        SHIELD_OK
    } else {
        ACCENT
    };
    canvas.fill_rounded_rect(
        Rect {
            x: tb.url_bar.x + 12.0,
            y: tb.url_bar.y + 13.0,
            width: 8.0,
            height: 8.0,
        },
        4.0,
        dot_col,
    );

    canvas.set_clip(Rect {
        x: tb.url_bar.x + 26.0,
        y: tb.url_bar.y + 4.0,
        width: (tb.url_bar.width - 36.0).max(1.0),
        height: tb.url_bar.height - 8.0,
    });

    let text_x = tb.url_bar.x + 28.0;
    let text_y = tb.url_bar.y + 9.0;
    let url_font_size = 14.0;
    let text_w = fonts.measure(&ui.url_input, url_font_size, false, false);

    if ui.url_focused && ui.url_selected_all && !ui.url_input.is_empty() {
        canvas.fill_rect(
            Rect {
                x: text_x - 2.0,
                y: tb.url_bar.y + 7.0,
                width: text_w + 4.0,
                height: 20.0,
            },
            SELECTION_BG,
        );
    }

    canvas.draw_text(
        fonts,
        &ui.url_input,
        text_x,
        text_y,
        TextStyle {
            font_size: url_font_size,
            color: BTN_TEXT,
            bold: false,
            mono: false,
        },
    );

    if ui.url_focused && !ui.url_selected_all {
        canvas.fill_rect(
            Rect {
                x: text_x + text_w + 1.0,
                y: tb.url_bar.y + 8.0,
                width: 1.5,
                height: 18.0,
            },
            ACCENT,
        );
    }
    canvas.reset_clip();

    // 6. Top loading strip
    if browser.loading {
        canvas.fill_rect(
            Rect {
                x: 0.0,
                y: TOOLBAR_HEIGHT - 2.0,
                width: (width as f32) * 0.45,
                height: 2.0,
            },
            ACCENT,
        );
    }
}

fn draw_nav_btn(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    rect: Rect,
    label: &str,
    enabled: bool,
    hovered: bool,
) {
    let bg = if enabled && hovered { BTN_HOVER_BG } else { BTN_BG };
    canvas.fill_rounded_rect(rect, 8.0, bg);
    let fg = if enabled { BTN_TEXT } else { BTN_DISABLED_TEXT };
    let tw = fonts.measure(label, 14.0, true, false);
    let tx = rect.x + (rect.width - tw) * 0.5;
    let ty = rect.y + 8.0;
    canvas.draw_text(
        fonts,
        label,
        tx,
        ty,
        TextStyle {
            font_size: 14.0,
            color: fg,
            bold: true,
            mono: false,
        },
    );
}

fn draw_pill_btn(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    rect: Rect,
    label: &str,
    fg: Color,
    hovered: bool,
) {
    let bg = if hovered { BTN_HOVER_BG } else { BTN_BG };
    canvas.fill_rounded_rect(rect, 8.0, bg);
    let tw = fonts.measure(label, 12.0, true, false);
    let tx = rect.x + (rect.width - tw) * 0.5;
    let ty = rect.y + 9.0;
    canvas.draw_text(
        fonts,
        label,
        tx,
        ty,
        TextStyle {
            font_size: 12.0,
            color: fg,
            bold: true,
            mono: false,
        },
    );
}

fn paint_scrollbar(canvas: &mut Canvas<'_>, viewport: Rect, browser: &BrowserState) {
    let content_h = browser.layout.content_height;
    if content_h <= viewport.height + 1.0 {
        return;
    }
    let track_x = viewport.x + viewport.width - 8.0;
    let ratio = (viewport.height / content_h).clamp(0.08, 1.0);
    let thumb_h = (viewport.height * ratio).max(28.0);
    let max_scroll = (content_h - viewport.height).max(1.0);
    let scroll_ratio = (browser.scroll_y / max_scroll).clamp(0.0, 1.0);
    let thumb_y = viewport.y + scroll_ratio * (viewport.height - thumb_h);

    canvas.fill_rounded_rect(
        Rect {
            x: track_x,
            y: thumb_y + 2.0,
            width: 5.0,
            height: (thumb_h - 4.0).max(12.0),
        },
        2.5,
        Color::rgba(130, 140, 170, 150),
    );
}

fn paint_bottom_pill(canvas: &mut Canvas<'_>, fonts: &FontEngine, viewport: Rect, text: &str) {
    let max_chars = 88usize;
    let display: String = if text.chars().count() > max_chars {
        let mut s: String = text.chars().take(max_chars - 3).collect();
        s.push_str("...");
        s
    } else {
        text.to_string()
    };
    let text_w = fonts.measure(&display, 12.0, false, false);
    let pill = Rect {
        x: viewport.x + 10.0,
        y: viewport.y + viewport.height - 30.0,
        width: (text_w + 18.0).min(viewport.width - 24.0),
        height: 22.0,
    };
    canvas.fill_rounded_rect(pill, 6.0, PILL_BG);
    canvas.stroke_rect_outline(pill, 1.0, URL_BORDER);
    canvas.set_clip(pill);
    canvas.draw_text(
        fonts,
        &display,
        pill.x + 9.0,
        pill.y + 4.0,
        TextStyle {
            font_size: 12.0,
            color: Color::rgb(185, 194, 220),
            bold: false,
            mono: false,
        },
    );
    canvas.reset_clip();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_empty_space_does_not_hit_viewport_and_stays_in_bounds() {
        let tb = ToolbarLayout::compute(420.0, 600.0);
        assert_eq!(tb.hit_test(5.0, 2.0), UiAction::Toolbar);
        assert_eq!(tb.hit_test(5.0, 60.0), UiAction::Viewport);
        assert!(tb.shield.x + tb.shield.width <= 420.0);
        assert!(tb.url_bar.x + tb.url_bar.width < tb.bookmarks.x);
    }
}
