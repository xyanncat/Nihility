use crate::browser::BrowserState;
use crate::devtools::{
    paint_devtools_drawer, DevToolsAction, DevToolsLayout, DevToolsState,
};
use crate::layout::{Rect, TextFragment, TextMeasurer};
use crate::paint::{paint_document, Canvas, FontEngine, RgbaSprite, TextStyle};
use crate::style::Color;

pub const MAX_PASTE_BYTES: usize = 16 * 1024;
pub const MAX_COPY_BYTES: usize = 64 * 1024;
pub const MAX_FIND_BYTES: usize = 512;

pub const TABBAR_HEIGHT: f32 = 34.0;
pub const TOOLBAR_HEIGHT: f32 = 50.0;
pub const CHROME_HEIGHT: f32 = TABBAR_HEIGHT + TOOLBAR_HEIGHT;

const TABBAR_BG: Color = Color::rgb(12, 14, 20);
const TAB_INACTIVE_BG: Color = Color::rgb(20, 23, 33);
const TAB_ACTIVE_BG: Color = Color::rgb(28, 32, 46);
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UiAction {
    SwitchTab(usize),
    CloseTab(usize),
    NewTab,
    Home,
    Back,
    Forward,
    Reload,
    UrlBar,
    Bookmarks,
    Vault,
    DevToolsToggle,
    Extensions,
    Shield,
    Toolbar,
    Viewport,
    DevToolsPanel(DevToolsAction),
}

pub struct TabHitRect {
    pub tab: Rect,
    pub close: Rect,
}

pub struct ToolbarLayout {
    pub tabs: Vec<TabHitRect>,
    pub new_tab: Rect,
    pub home: Rect,
    pub back: Rect,
    pub forward: Rect,
    pub reload: Rect,
    pub url_bar: Rect,
    pub bookmarks: Rect,
    pub vault: Rect,
    pub devtools_btn: Rect,
    pub ext_btn: Rect,
    pub shield: Rect,
    pub viewport: Rect,
    pub devtools: Option<DevToolsLayout>,
}

impl ToolbarLayout {
    pub fn compute(width: f32, height: f32, tab_count: usize, devtools_open: bool) -> Self {
        let w = width.max(240.0);

        // Top tab strip
        let count = tab_count.max(1);
        let new_tab_w = 28.0;
        let tabs_avail = (w - new_tab_w - 20.0).max(80.0);
        let tab_gap = 4.0;
        let each_w = ((tabs_avail - tab_gap * (count as f32 - 1.0)) / count as f32)
            .clamp(20.0, 180.0);
        let mut tabs = Vec::with_capacity(count);
        let mut tx = 8.0;
        for _ in 0..count {
            let tab_rect = Rect {
                x: tx,
                y: 5.0,
                width: each_w,
                height: TABBAR_HEIGHT - 6.0,
            };
            let close_sz = 16.0;
            let close_rect = Rect {
                x: tab_rect.x + tab_rect.width - close_sz - 4.0,
                y: tab_rect.y + 6.0,
                width: close_sz,
                height: close_sz,
            };
            tabs.push(TabHitRect {
                tab: tab_rect,
                close: close_rect,
            });
            tx += each_w + tab_gap;
        }
        let new_tab = Rect {
            x: tx.min(w - new_tab_w - 6.0),
            y: 5.0,
            width: new_tab_w,
            height: TABBAR_HEIGHT - 6.0,
        };

        // Main navigation toolbar row
        let btn_y = TABBAR_HEIGHT + 9.0;
        let btn_sz = 32.0;
        let gap = if w < 560.0 { 4.0 } else { 6.0 };
        let mut x = 10.0;

        let home = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let back = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let forward = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + gap;
        let reload = Rect { x, y: btn_y, width: btn_sz, height: btn_sz };
        x += btn_sz + 8.0;

        let ultra_narrow = w < 412.0;
        let right_pill_w = if ultra_narrow { 28.0 } else if w < 560.0 { 34.0 } else { 48.0 };
        let dt_w = if ultra_narrow { 24.0 } else if w < 560.0 { 28.0 } else { 36.0 };
        let ext_w = if ultra_narrow { 26.0 } else if w < 560.0 { 32.0 } else { 38.0 };
        let shield_w = if ultra_narrow { 34.0 } else if w < 560.0 { 42.0 } else { 64.0 };
        let right_total = right_pill_w * 2.0 + dt_w + ext_w + shield_w + gap * 4.0 + 10.0;
        let min_rx = if ultra_narrow { (w - right_total).max(x + 28.0) } else { x + 56.0 };
        let rx = (w - right_total).max(min_rx);

        let bookmarks = Rect { x: rx, y: btn_y, width: right_pill_w, height: btn_sz };
        let vault = Rect {
            x: rx + right_pill_w + gap,
            y: btn_y,
            width: right_pill_w,
            height: btn_sz,
        };
        let devtools_btn = Rect {
            x: rx + (right_pill_w + gap) * 2.0,
            y: btn_y,
            width: dt_w,
            height: btn_sz,
        };
        let ext_btn = Rect {
            x: devtools_btn.x + dt_w + gap,
            y: btn_y,
            width: ext_w,
            height: btn_sz,
        };
        let shield = Rect {
            x: ext_btn.x + ext_w + gap,
            y: btn_y,
            width: shield_w,
            height: btn_sz,
        };

        let url_w = (rx - x - 8.0).max(50.0);
        let url_bar = Rect {
            x,
            y: TABBAR_HEIGHT + 8.0,
            width: url_w,
            height: 34.0,
        };

        let devtools = if devtools_open {
            Some(DevToolsLayout::compute(width, height, CHROME_HEIGHT))
        } else {
            None
        };
        let dt_h = devtools.as_ref().map(|d| d.panel.height).unwrap_or(0.0);
        let viewport = Rect {
            x: 0.0,
            y: CHROME_HEIGHT,
            width: width.max(1.0),
            height: (height - CHROME_HEIGHT - dt_h).max(1.0),
        };

        Self {
            tabs,
            new_tab,
            home,
            back,
            forward,
            reload,
            url_bar,
            bookmarks,
            vault,
            devtools_btn,
            ext_btn,
            shield,
            viewport,
            devtools,
        }
    }

    pub fn autofill_rect(&self, has_download_bar: bool) -> Rect {
        let w = 230.0f32.min((self.viewport.width - 24.0).max(80.0));
        let bottom_offset = if has_download_bar { 76.0 } else { 34.0 };
        Rect {
            x: self.viewport.x + self.viewport.width - w - 14.0,
            y: self.viewport.y + self.viewport.height - bottom_offset,
            width: w,
            height: 26.0,
        }
    }

    pub fn find_bar_rect(&self) -> Rect {
        let w = 270.0f32.min((self.viewport.width - 24.0).max(120.0));
        Rect {
            x: self.viewport.x + self.viewport.width - w - 16.0,
            y: self.viewport.y + 10.0,
            width: w,
            height: 32.0,
        }
    }

    pub fn download_bar_rect(&self) -> Rect {
        let w = 440.0f32.min((self.viewport.width - 24.0).max(80.0));
        Rect {
            x: self.viewport.x + 12.0,
            y: self.viewport.y + self.viewport.height - 40.0,
            width: w,
            height: 30.0,
        }
    }

    pub fn download_save_rect(&self) -> Rect {
        let bar = self.download_bar_rect();
        Rect {
            x: bar.x + bar.width - 122.0,
            y: bar.y + 4.0,
            width: 56.0,
            height: 22.0,
        }
    }

    pub fn download_cancel_rect(&self) -> Rect {
        let bar = self.download_bar_rect();
        Rect {
            x: bar.x + bar.width - 62.0,
            y: bar.y + 4.0,
            width: 56.0,
            height: 22.0,
        }
    }

    pub fn mic_bar_rect(&self) -> Rect {
        let w = 400.0f32.min((self.viewport.width - 24.0).max(160.0));
        Rect {
            x: self.viewport.x + 12.0,
            y: self.viewport.y + 10.0,
            width: w,
            height: 30.0,
        }
    }

    pub fn mic_allow_rect(&self) -> Rect {
        let bar = self.mic_bar_rect();
        Rect {
            x: bar.x + bar.width - 122.0,
            y: bar.y + 4.0,
            width: 56.0,
            height: 22.0,
        }
    }

    pub fn mic_deny_rect(&self) -> Rect {
        let bar = self.mic_bar_rect();
        Rect {
            x: bar.x + bar.width - 62.0,
            y: bar.y + 4.0,
            width: 56.0,
            height: 22.0,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> UiAction {
        if py < TABBAR_HEIGHT {
            for (idx, t) in self.tabs.iter().enumerate() {
                if t.close.contains(px, py) {
                    return UiAction::CloseTab(idx);
                }
                if t.tab.contains(px, py) {
                    return UiAction::SwitchTab(idx);
                }
            }
            if self.new_tab.contains(px, py) {
                return UiAction::NewTab;
            }
            return UiAction::Toolbar;
        }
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
        } else if self.devtools_btn.contains(px, py) {
            UiAction::DevToolsToggle
        } else if self.ext_btn.contains(px, py) {
            UiAction::Extensions
        } else if self.shield.contains(px, py) {
            UiAction::Shield
        } else if py < CHROME_HEIGHT {
            UiAction::Toolbar
        } else if let Some(dt) = &self.devtools {
            if dt.panel.contains(px, py) {
                UiAction::DevToolsPanel(dt.hit_test(px, py))
            } else {
                UiAction::Viewport
            }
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
    pub find_open: bool,
    pub find_query: String,
    pub find_matches: Vec<Rect>,
    pub find_index: usize,
    clipboard: Option<arboard::Clipboard>,
}

impl UiState {
    pub fn new(initial_url: &str) -> Self {
        Self {
            url_input: initial_url.to_string(),
            url_focused: false,
            url_selected_all: false,
            cursor_pos: (0.0, 0.0),
            find_open: false,
            find_query: String::new(),
            find_matches: Vec::new(),
            find_index: 0,
            clipboard: None,
        }
    }

    pub fn sanitize_clipboard_text(raw: &str, allow_newlines: bool) -> String {
        Self::sanitize_clipboard_bounded(raw, allow_newlines, MAX_PASTE_BYTES)
    }

    fn sanitize_clipboard_bounded(raw: &str, allow_newlines: bool, max_bytes: usize) -> String {
        let mut out = String::new();
        for ch in raw.chars() {
            if ch == '\r' {
                continue;
            }
            if ch.is_control() && !(allow_newlines && ch == '\n') {
                continue;
            }
            if out.len() + ch.len_utf8() > max_bytes {
                break;
            }
            out.push(ch);
        }
        out
    }

    fn ensure_clipboard(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() {
            if let Ok(cb) = arboard::Clipboard::new() {
                self.clipboard = Some(cb);
            }
        }
        self.clipboard.as_mut()
    }

    pub fn copy_text(&mut self, text: &str) -> bool {
        let clean = Self::sanitize_clipboard_bounded(text, true, MAX_COPY_BYTES);
        let Some(cb) = self.ensure_clipboard() else {
            return false;
        };
        cb.set_text(clean).is_ok()
    }

    pub fn paste_text(&mut self, allow_newlines: bool) -> Option<String> {
        let cb = self.ensure_clipboard()?;
        let raw = cb.get_text().ok()?;
        let clean = Self::sanitize_clipboard_text(&raw, allow_newlines);
        if clean.is_empty() {
            None
        } else {
            Some(clean)
        }
    }

    pub fn append_find_text(&mut self, text: &str) {
        for ch in text.chars() {
            if ch.is_control() {
                continue;
            }
            if self.find_query.len() + ch.len_utf8() > MAX_FIND_BYTES {
                break;
            }
            self.find_query.push(ch);
        }
    }

    pub fn update_find_matches(&mut self, texts: &[TextFragment]) {
        self.find_matches.clear();
        self.find_index = 0;
        let q = self.find_query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        let mut start = 0usize;
        while start < texts.len() && self.find_matches.len() < 256 {
            let line_y = texts[start].y;
            let mut end = start + 1;
            while end < texts.len() && (texts[end].y - line_y).abs() < 2.5 {
                end += 1;
            }
            let line = &texts[start..end];
            if line.len() == 1 {
                if line[0].text.to_ascii_lowercase().contains(&q) {
                    self.find_matches.push(Rect {
                        x: line[0].x,
                        y: line[0].y,
                        width: line[0].width.max(12.0),
                        height: line[0].font_size * 1.35,
                    });
                }
            } else {
                let mut joined = String::new();
                let mut offsets: Vec<(usize, usize, usize)> = Vec::with_capacity(line.len());
                for (i, tf) in line.iter().enumerate() {
                    if i > 0 {
                        joined.push(' ');
                    }
                    let s_off = joined.len();
                    joined.push_str(&tf.text.to_ascii_lowercase());
                    let e_off = joined.len();
                    offsets.push((s_off, e_off, i));
                }
                let mut search_from = 0usize;
                while let Some(pos) = joined[search_from..].find(&q) {
                    let abs_start = search_from + pos;
                    let abs_end = abs_start + q.len();
                    let first_i = offsets
                        .iter()
                        .find(|&&(_, e, _)| e > abs_start)
                        .map(|&(_, _, i)| i)
                        .unwrap_or(0);
                    let last_i = offsets
                        .iter()
                        .rfind(|&&(s, _, _)| s < abs_end)
                        .map(|&(_, _, i)| i)
                        .unwrap_or(first_i);
                    let min_x = line[first_i].x;
                    let max_x = line[last_i].x + line[last_i].width.max(12.0);
                    self.find_matches.push(Rect {
                        x: min_x,
                        y: line[first_i].y,
                        width: (max_x - min_x).max(12.0),
                        height: line[first_i].font_size * 1.35,
                    });
                    if self.find_matches.len() >= 256 {
                        break;
                    }
                    search_from = abs_end.max(search_from + 1);
                }
            }
            start = end;
        }
    }

    pub fn step_find(&mut self, forward: bool) -> Option<Rect> {
        let len = self.find_matches.len();
        if len == 0 {
            return None;
        }
        self.find_index = if forward {
            (self.find_index + 1) % len
        } else {
            (self.find_index + len - 1) % len
        };
        self.find_matches.get(self.find_index).copied()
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
        for ch in text.chars() {
            if ch.is_control() {
                continue;
            }
            if self.url_input.len() + ch.len_utf8() > MAX_PASTE_BYTES {
                break;
            }
            self.url_input.push(ch);
        }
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

#[allow(clippy::too_many_arguments)]
pub fn render_browser_frame(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    fonts: &FontEngine,
    logo: Option<&RgbaSprite>,
    browser: &BrowserState,
    ui: &UiState,
    devtools: &DevToolsState,
) {
    let mut canvas = Canvas::new(pixels, width, height);
    let tb = ToolbarLayout::compute(
        width as f32,
        height as f32,
        browser.tabs.len(),
        devtools.open,
    );
    let tab = browser.active();

    // 1. Web document viewport
    paint_document(&mut canvas, fonts, &tab.layout, tb.viewport, tab.scroll_y);

    // 1b. Keyboard Tab link ring & Find-in-Page match highlights
    canvas.set_clip(tb.viewport);
    if let Some(link_idx) = tab.focused_link {
        if let Some(link) = tab.layout.links.get(link_idx) {
            let r = Rect {
                x: tb.viewport.x + link.rect.x - 2.0,
                y: tb.viewport.y + link.rect.y - tab.scroll_y - 1.0,
                width: link.rect.width + 4.0,
                height: link.rect.height + 2.0,
            };
            canvas.stroke_rect_outline(r, 1.5, ACCENT);
        }
    }
    if ui.find_open && !ui.find_matches.is_empty() {
        for (idx, m) in ui.find_matches.iter().enumerate() {
            let r = Rect {
                x: tb.viewport.x + m.x - 2.0,
                y: tb.viewport.y + m.y - tab.scroll_y - 1.0,
                width: m.width + 4.0,
                height: m.height + 2.0,
            };
            if r.y + r.height < tb.viewport.y || r.y > tb.viewport.y + tb.viewport.height {
                continue;
            }
            let col = if idx == ui.find_index {
                Color::rgb(250, 204, 21)
            } else {
                Color::rgb(139, 92, 246)
            };
            canvas.stroke_rect_outline(r, 1.5, col);
        }
    }
    if devtools.picker_active {
        if let Some(pick_r) = devtools.hovered_pick_rect {
            let r = Rect {
                x: tb.viewport.x + pick_r.x,
                y: tb.viewport.y + pick_r.y,
                width: pick_r.width,
                height: pick_r.height,
            };
            canvas.fill_rect(r, Color::rgba(56, 189, 248, 42));
            canvas.stroke_rect_outline(r, 2.0, Color::rgb(56, 189, 248));
        }
    }
    canvas.reset_clip();

    // 2. Slim custom scrollbar
    paint_scrollbar(&mut canvas, tb.viewport, tab.layout.content_height, tab.scroll_y);

    // 2b. Floating Find-in-Page bar (Ctrl+F)
    if ui.find_open {
        let fr = tb.find_bar_rect();
        canvas.fill_rounded_rect(fr, 7.0, PILL_BG);
        canvas.stroke_rect_outline(fr, 1.5, ACCENT);
        let counter = if ui.find_matches.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", ui.find_index + 1, ui.find_matches.len())
        };
        let label = if ui.find_query.is_empty() {
            "Find on page...".to_string()
        } else {
            ui.find_query.clone()
        };
        canvas.set_clip(Rect {
            x: fr.x + 8.0,
            y: fr.y + 2.0,
            width: (fr.width - 70.0).max(40.0),
            height: fr.height - 4.0,
        });
        canvas.draw_text(
            fonts,
            &label,
            fr.x + 10.0,
            fr.y + 8.0,
            TextStyle {
                font_size: 13.0,
                color: if ui.find_query.is_empty() {
                    BTN_DISABLED_TEXT
                } else {
                    BTN_TEXT
                },
                bold: false,
                mono: false,
            },
        );
        canvas.reset_clip();
        canvas.draw_text(
            fonts,
            &counter,
            fr.x + fr.width - 56.0,
            fr.y + 9.0,
            TextStyle {
                font_size: 12.0,
                color: Color::rgb(180, 188, 215),
                bold: true,
                mono: true,
            },
        );
    }

    // 2c. Prompt-gated download bar + Media capture (Mic / Camera / Screen Share) permission bar
    if let Some((kind, origin)) = tab.pending_capture_prompt() {
        let bar = tb.mic_bar_rect();
        let allow_r = tb.mic_allow_rect();
        let deny_r = tb.mic_deny_rect();
        canvas.fill_rounded_rect(bar, 7.0, PILL_BG);
        canvas.stroke_rect_outline(bar, 1.0, ACCENT);
        let msg = format!("Allow {} for {origin}?", kind.prompt_noun());
        canvas.set_clip(Rect {
            x: bar.x + 8.0,
            y: bar.y + 2.0,
            width: (allow_r.x - bar.x - 14.0).max(40.0),
            height: bar.height - 4.0,
        });
        canvas.draw_text(
            fonts,
            &msg,
            bar.x + 10.0,
            bar.y + 8.0,
            TextStyle {
                font_size: 12.0,
                color: BTN_TEXT,
                bold: false,
                mono: false,
            },
        );
        canvas.reset_clip();
        canvas.fill_rounded_rect(allow_r, 5.0, Color::rgb(16, 130, 88));
        canvas.draw_text(
            fonts,
            "Allow",
            allow_r.x + 11.0,
            allow_r.y + 4.0,
            TextStyle {
                font_size: 12.0,
                color: Color::WHITE,
                bold: true,
                mono: false,
            },
        );
        canvas.fill_rounded_rect(deny_r, 5.0, BTN_BG);
        canvas.draw_text(
            fonts,
            "Deny",
            deny_r.x + 13.0,
            deny_r.y + 4.0,
            TextStyle {
                font_size: 12.0,
                color: BTN_TEXT,
                bold: false,
                mono: false,
            },
        );
    } else {
        let badges = tab.active_capture_badges();
        if !badges.is_empty() {
            let label = badges.join(" | ");
            let bw = (label.len() as f32 * 8.0 + 24.0).max(78.0);
            let rec_r = Rect {
                x: tb.viewport.x + 12.0,
                y: tb.viewport.y + 10.0,
                width: bw,
                height: 22.0,
            };
            canvas.fill_rounded_rect(rec_r, 5.0, Color::rgb(185, 28, 28));
            canvas.draw_text(
                fonts,
                &label,
                rec_r.x + 12.0,
                rec_r.y + 4.0,
                TextStyle {
                    font_size: 11.0,
                    color: Color::WHITE,
                    bold: true,
                    mono: true,
                },
            );
        }
    }
    let has_dl_bar = tab.pending_download.is_some();
    if let Some(dl) = &tab.pending_download {
        let bar = tb.download_bar_rect();
        let save_r = tb.download_save_rect();
        let cancel_r = tb.download_cancel_rect();
        canvas.fill_rounded_rect(bar, 7.0, PILL_BG);
        canvas.stroke_rect_outline(bar, 1.0, ACCENT);
        let kb = (dl.bytes.len() as f32 / 1024.0).max(0.1);
        let msg = format!("Save {} ({:.1} KiB)?", dl.filename, kb);
        canvas.set_clip(Rect {
            x: bar.x + 8.0,
            y: bar.y + 2.0,
            width: (save_r.x - bar.x - 14.0).max(40.0),
            height: bar.height - 4.0,
        });
        canvas.draw_text(
            fonts,
            &msg,
            bar.x + 10.0,
            bar.y + 8.0,
            TextStyle {
                font_size: 12.0,
                color: BTN_TEXT,
                bold: false,
                mono: false,
            },
        );
        canvas.reset_clip();
        canvas.fill_rounded_rect(save_r, 5.0, Color::rgb(16, 130, 88));
        canvas.draw_text(
            fonts,
            "Save",
            save_r.x + 12.0,
            save_r.y + 4.0,
            TextStyle {
                font_size: 12.0,
                color: Color::WHITE,
                bold: true,
                mono: false,
            },
        );
        canvas.fill_rounded_rect(cancel_r, 5.0, BTN_BG);
        canvas.draw_text(
            fonts,
            "Cancel",
            cancel_r.x + 7.0,
            cancel_r.y + 4.0,
            TextStyle {
                font_size: 12.0,
                color: BTN_TEXT,
                bold: false,
                mono: false,
            },
        );
    }

    // 3. Bottom-left link or status preview pill + opt-in Vault Autofill banner
    if !has_dl_bar {
        if let Some(href) = &tab.hovered_link {
            paint_bottom_pill(&mut canvas, fonts, tb.viewport, href);
        } else if tab.loading && !tab.status_text.is_empty() {
            paint_bottom_pill(&mut canvas, fonts, tb.viewport, &tab.status_text);
        }
    }
    if let Some(cand) = &tab.forms.autofill {
        let ar = tb.autofill_rect(has_dl_bar);
        let bg = if ar.contains(ui.cursor_pos.0, ui.cursor_pos.1) {
            Color::rgb(139, 92, 246)
        } else {
            Color::rgb(96, 62, 210)
        };
        canvas.fill_rounded_rect(ar, 7.0, bg);
        canvas.stroke_rect_outline(ar, 1.0, Color::rgb(180, 155, 255));
        let label = format!("Autofill: {}", cand.username);
        canvas.set_clip(ar);
        canvas.draw_text(
            fonts,
            &label,
            ar.x + 10.0,
            ar.y + 6.0,
            TextStyle {
                font_size: 12.0,
                color: Color::WHITE,
                bold: true,
                mono: false,
            },
        );
        canvas.reset_clip();
    }

    // 4. DevTools drawer if open
    if devtools.open {
        if let Some(dt_layout) = &tb.devtools {
            paint_devtools_drawer(
                &mut canvas,
                fonts,
                dt_layout,
                devtools,
                &tab.doc,
                &tab.styles,
                &tab.network_log,
                &tab.console_logs,
                &tab.timings,
                &tab.script_sources,
                &browser.shield,
                ui.cursor_pos,
            );
        }
    }

    let (mx, my) = ui.cursor_pos;

    // 5. Top tab strip
    canvas.fill_rect(
        Rect {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: TABBAR_HEIGHT,
        },
        TABBAR_BG,
    );
    for (idx, tab_state) in browser.tabs.iter().enumerate() {
        let Some(hit) = tb.tabs.get(idx) else { break };
        let is_active = idx == browser.active_tab;
        let bg = if is_active {
            TAB_ACTIVE_BG
        } else if hit.tab.contains(mx, my) {
            BTN_HOVER_BG
        } else {
            TAB_INACTIVE_BG
        };
        canvas.fill_rounded_rect(hit.tab, 6.0, bg);
        if is_active {
            canvas.fill_rect(
                Rect {
                    x: hit.tab.x + 6.0,
                    y: hit.tab.y,
                    width: (hit.tab.width - 12.0).max(4.0),
                    height: 2.0,
                },
                ACCENT,
            );
        }
        canvas.set_clip(Rect {
            x: hit.tab.x + 8.0,
            y: hit.tab.y,
            width: (hit.close.x - hit.tab.x - 10.0).max(8.0),
            height: hit.tab.height,
        });
        let tab_label = if tab_state.loading {
            "..."
        } else {
            tab_state.page_title.as_str()
        };
        canvas.draw_text(
            fonts,
            tab_label,
            hit.tab.x + 8.0,
            hit.tab.y + 7.0,
            TextStyle {
                font_size: 12.0,
                color: if is_active { BTN_TEXT } else { Color::rgb(162, 170, 196) },
                bold: is_active,
                mono: false,
            },
        );
        canvas.reset_clip();

        let close_col = if hit.close.contains(mx, my) {
            Color::rgb(248, 113, 113)
        } else {
            Color::rgb(138, 146, 172)
        };
        canvas.draw_text(
            fonts,
            "x",
            hit.close.x + 4.0,
            hit.close.y + 1.0,
            TextStyle {
                font_size: 12.0,
                color: close_col,
                bold: true,
                mono: false,
            },
        );
    }
    draw_nav_btn(&mut canvas, fonts, tb.new_tab, "+", true, tb.new_tab.contains(mx, my));

    // 6. Nihility navigation toolbar chrome
    canvas.fill_rect(
        Rect {
            x: 0.0,
            y: TABBAR_HEIGHT,
            width: width as f32,
            height: TOOLBAR_HEIGHT,
        },
        CHROME_BG,
    );
    canvas.fill_rect(
        Rect {
            x: 0.0,
            y: CHROME_HEIGHT - 1.0,
            width: width as f32,
            height: 1.0,
        },
        CHROME_BORDER,
    );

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

    // Right-side privacy & devtools pills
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
    draw_pill_btn(
        &mut canvas,
        fonts,
        tb.devtools_btn,
        "DT",
        if devtools.open { ACCENT } else { BTN_TEXT },
        tb.devtools_btn.contains(mx, my),
    );
    draw_pill_btn(
        &mut canvas,
        fonts,
        tb.ext_btn,
        "Ext",
        BTN_TEXT,
        tb.ext_btn.contains(mx, my),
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

    // 7. Pill URL bar with HTTPS / privacy status indicator dot
    canvas.fill_rounded_rect(tb.url_bar, 10.0, URL_BG);
    let border_col = if ui.url_focused { ACCENT } else { URL_BORDER };
    canvas.stroke_rect_outline(tb.url_bar, 1.0, border_col);

    let dot_col = if tab.current_url.scheme() == "https" || tab.current_url.scheme() == "about" {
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

    // 8. Top loading strip
    if tab.loading {
        canvas.fill_rect(
            Rect {
                x: 0.0,
                y: CHROME_HEIGHT - 2.0,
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
    canvas.set_clip(rect);
    let tw = fonts.measure(label, 12.0, true, false);
    let tx = (rect.x + (rect.width - tw) * 0.5).max(rect.x + 2.0);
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
    canvas.reset_clip();
}

fn paint_scrollbar(canvas: &mut Canvas<'_>, viewport: Rect, content_h: f32, scroll_y: f32) {
    if content_h <= viewport.height + 1.0 {
        return;
    }
    let track_x = viewport.x + viewport.width - 8.0;
    let ratio = (viewport.height / content_h).clamp(0.08, 1.0);
    let thumb_h = (viewport.height * ratio).max(28.0);
    let max_scroll = (content_h - viewport.height).max(1.0);
    let scroll_ratio = (scroll_y / max_scroll).clamp(0.0, 1.0);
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
        let tb = ToolbarLayout::compute(420.0, 600.0, 2, true);
        assert_eq!(tb.hit_test(5.0, TABBAR_HEIGHT + 2.0), UiAction::Toolbar);
        assert_eq!(tb.hit_test(5.0, CHROME_HEIGHT + 20.0), UiAction::Viewport);
        assert!(tb.shield.x + tb.shield.width <= 420.0);
        assert!(tb.url_bar.x + tb.url_bar.width < tb.bookmarks.x);
        assert!(tb.devtools.is_some());
        assert_eq!(
            tb.hit_test(10.0, CHROME_HEIGHT + tb.viewport.height + 10.0),
            UiAction::DevToolsPanel(DevToolsAction::TogglePicker)
        );
        assert_eq!(
            tb.hit_test(70.0, CHROME_HEIGHT + tb.viewport.height + 10.0),
            UiAction::DevToolsPanel(DevToolsAction::SwitchTab(crate::devtools::DevToolsTab::Elements))
        );
    }

    #[test]
    fn sanitizes_clipboard_and_cycles_find_matches() {
        let dirty = "hello\x00\x07\r\nworld";
        assert_eq!(UiState::sanitize_clipboard_text(dirty, false), "helloworld");
        assert_eq!(UiState::sanitize_clipboard_text(dirty, true), "hello\nworld");

        let huge = "a".repeat(MAX_PASTE_BYTES + 128);
        assert_eq!(UiState::sanitize_clipboard_text(&huge, false).len(), MAX_PASTE_BYTES);

        let mut ui = UiState::new("about:nihility");
        let texts = vec![
            TextFragment {
                x: 10.0,
                y: 20.0,
                width: 80.0,
                text: "Privacy Shield".to_string(),
                color: Color::WHITE,
                font_size: 14.0,
                bold: false,
                underline: false,
                mono: false,
                custom_font: None,
                z_index: 0,
                fixed: false,
                clip: None,
                layer_tier: 0,
            },
            TextFragment {
                x: 10.0,
                y: 60.0,
                width: 90.0,
                text: "Another shield match".to_string(),
                color: Color::WHITE,
                font_size: 14.0,
                bold: false,
                underline: false,
                mono: false,
                custom_font: None,
                z_index: 0,
                fixed: false,
                clip: None,
                layer_tier: 0,
            },
        ];
        ui.find_query = "shield".to_string();
        ui.update_find_matches(&texts);
        assert_eq!(ui.find_matches.len(), 2);
        assert_eq!(ui.find_index, 0);
        let second = ui.step_find(true).unwrap();
        assert_eq!(second.y, 60.0);
        let wrapped = ui.step_find(true).unwrap();
        assert_eq!(wrapped.y, 20.0);

        let split_line = vec![
            TextFragment {
                x: 10.0,
                y: 20.0,
                width: 40.0,
                text: "Private".to_string(),
                color: Color::WHITE,
                font_size: 14.0,
                bold: false,
                underline: false,
                mono: false,
                custom_font: None,
                z_index: 0,
                fixed: false,
                clip: None,
                layer_tier: 0,
            },
            TextFragment {
                x: 56.0,
                y: 20.0,
                width: 50.0,
                text: "Browser".to_string(),
                color: Color::WHITE,
                font_size: 14.0,
                bold: false,
                underline: false,
                mono: false,
                custom_font: None,
                z_index: 0,
                fixed: false,
                clip: None,
                layer_tier: 0,
            },
        ];
        ui.find_query = "private browser".to_string();
        ui.update_find_matches(&split_line);
        assert_eq!(ui.find_matches.len(), 1);
        assert!((ui.find_matches[0].width - 96.0).abs() < 0.1);
    }
}
