use crate::dom::{Document, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::layout::{Rect, TextMeasurer};
use crate::paint::{Canvas, FontEngine, TextStyle};
use crate::shield::ShieldState;
use crate::style::Color;

pub const DEVTOOLS_DEFAULT_HEIGHT: f32 = 250.0;
const HEADER_HEIGHT: f32 = 30.0;

const PANEL_BG: Color = Color::rgb(13, 15, 22);
const HEADER_BG: Color = Color::rgb(19, 22, 32);
const BORDER_COL: Color = Color::rgb(42, 48, 66);
const TAB_ACTIVE: Color = Color::rgb(139, 92, 246);
const TEXT_MAIN: Color = Color::rgb(220, 225, 240);
const TEXT_MUTED: Color = Color::rgb(132, 140, 168);
const TEXT_WARN: Color = Color::rgb(250, 204, 21);
const TEXT_ERR: Color = Color::rgb(248, 113, 113);
const TEXT_OK: Color = Color::rgb(52, 211, 153);
const BTN_BG: Color = Color::rgb(29, 34, 48);
const BTN_HOVER: Color = Color::rgb(44, 50, 70);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevToolsTab {
    Elements,
    Network,
    Console,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct NetworkEntry {
    pub kind: &'static str,
    pub status: String,
    pub blocked: bool,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct DevToolsState {
    pub open: bool,
    pub active_tab: DevToolsTab,
    pub scroll_y: f32,
}

impl Default for DevToolsState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: DevToolsTab::Elements,
            scroll_y: 0.0,
        }
    }
}

impl DevToolsState {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.scroll_y = 0.0;
    }

    pub fn scroll_by(&mut self, dy: f32, max_content_h: f32, body_h: f32) {
        if !dy.is_finite() {
            return;
        }
        let max_scroll = (max_content_h - body_h).max(0.0);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, max_scroll);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevToolsAction {
    SwitchTab(DevToolsTab),
    Clear,
    Close,
    Body,
}

pub struct DevToolsLayout {
    pub panel: Rect,
    pub tab_elements: Rect,
    pub tab_network: Rect,
    pub tab_console: Rect,
    pub clear_btn: Rect,
    pub close_btn: Rect,
    pub body: Rect,
}

impl DevToolsLayout {
    pub fn compute(width: f32, height: f32, top_chrome_h: f32) -> Self {
        let panel_h = DEVTOOLS_DEFAULT_HEIGHT
            .min((height - top_chrome_h - 100.0).max(120.0))
            .max(0.0);
        let y0 = (height - panel_h).max(top_chrome_h);
        let panel = Rect {
            x: 0.0,
            y: y0,
            width: width.max(240.0),
            height: panel_h,
        };
        let tab_elements = Rect { x: 8.0, y: y0 + 3.0, width: 84.0, height: 24.0 };
        let tab_network = Rect { x: 96.0, y: y0 + 3.0, width: 82.0, height: 24.0 };
        let tab_console = Rect { x: 182.0, y: y0 + 3.0, width: 82.0, height: 24.0 };
        let close_btn = Rect {
            x: (width - 34.0).max(270.0),
            y: y0 + 3.0,
            width: 26.0,
            height: 24.0,
        };
        let clear_btn = Rect {
            x: (close_btn.x - 60.0).max(266.0),
            y: y0 + 3.0,
            width: 54.0,
            height: 24.0,
        };
        let body = Rect {
            x: 0.0,
            y: y0 + HEADER_HEIGHT,
            width: panel.width,
            height: (panel_h - HEADER_HEIGHT).max(1.0),
        };
        Self {
            panel,
            tab_elements,
            tab_network,
            tab_console,
            clear_btn,
            close_btn,
            body,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> DevToolsAction {
        if self.tab_elements.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Elements)
        } else if self.tab_network.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Network)
        } else if self.tab_console.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Console)
        } else if self.clear_btn.contains(px, py) {
            DevToolsAction::Clear
        } else if self.close_btn.contains(px, py) {
            DevToolsAction::Close
        } else {
            DevToolsAction::Body
        }
    }
}

pub fn build_dom_inspector_lines(doc: &Document, max_lines: usize) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    collect_dom_lines(doc, doc.root(), 0, &mut out, max_lines);
    out
}

fn collect_dom_lines(
    doc: &Document,
    node_id: NodeId,
    depth: usize,
    out: &mut Vec<(usize, String)>,
    max_lines: usize,
) {
    if depth > MAX_DOM_DEPTH || out.len() >= max_lines {
        return;
    }
    let Some(node) = doc.nodes.get(node_id) else {
        return;
    };
    if let NodeData::Element(el) = &node.data {
        let mut desc = format!("<{}", el.tag);
        if let Some(id) = &el.id {
            desc.push_str(&format!("#{id}"));
        }
        for cls in el.classes.iter().take(3) {
            desc.push('.');
            desc.push_str(cls);
        }
        if let Some(href) = el.attr("href") {
            desc.push_str(&format!(r#" href="{}""#, truncate_str(href, 36)));
        }
        if let Some(src) = el.attr("src") {
            desc.push_str(&format!(r#" src="{}""#, truncate_str(src, 36)));
        }
        desc.push('>');
        let txt = doc.node_text_preview(node_id, 48);
        if !txt.is_empty() {
            desc.push_str("  \"");
            desc.push_str(&txt);
            desc.push('"');
        }
        out.push((depth.min(12), desc));
    }
    for &child in &node.children {
        if out.len() >= max_lines {
            break;
        }
        collect_dom_lines(doc, child, depth + 1, out, max_lines);
    }
}

pub fn devtools_content_height(
    tab: DevToolsTab,
    doc: &Document,
    network_len: usize,
    console_len: usize,
) -> f32 {
    let row_h = 20.0;
    let count = match tab {
        DevToolsTab::Elements => build_dom_inspector_lines(doc, 240).len(),
        DevToolsTab::Network => network_len.max(1),
        DevToolsTab::Console => console_len.max(1),
    };
    (count as f32) * row_h + 16.0
}

#[allow(clippy::too_many_arguments)]
pub fn paint_devtools_drawer(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    layout: &DevToolsLayout,
    state: &DevToolsState,
    doc: &Document,
    network_log: &[NetworkEntry],
    console_logs: &[ConsoleEntry],
    shield: &ShieldState,
    cursor_pos: (f32, f32),
) {
    canvas.set_clip(layout.panel);
    canvas.fill_rect(layout.panel, PANEL_BG);
    canvas.fill_rect(
        Rect {
            x: layout.panel.x,
            y: layout.panel.y,
            width: layout.panel.width,
            height: HEADER_HEIGHT,
        },
        HEADER_BG,
    );
    canvas.fill_rect(
        Rect {
            x: layout.panel.x,
            y: layout.panel.y,
            width: layout.panel.width,
            height: 1.0,
        },
        BORDER_COL,
    );
    canvas.fill_rect(
        Rect {
            x: layout.panel.x,
            y: layout.panel.y + HEADER_HEIGHT - 1.0,
            width: layout.panel.width,
            height: 1.0,
        },
        BORDER_COL,
    );

    draw_tab_btn(
        canvas,
        fonts,
        layout.tab_elements,
        "Elements",
        state.active_tab == DevToolsTab::Elements,
        cursor_pos,
    );
    draw_tab_btn(
        canvas,
        fonts,
        layout.tab_network,
        &format!("Net ({})", network_log.len()),
        state.active_tab == DevToolsTab::Network,
        cursor_pos,
    );
    draw_tab_btn(
        canvas,
        fonts,
        layout.tab_console,
        &format!("Log ({})", console_logs.len()),
        state.active_tab == DevToolsTab::Console,
        cursor_pos,
    );

    if layout.panel.width > 480.0 {
        let summary = format!("Shield blocked: {}", shield.total_blocked());
        canvas.draw_text(
            fonts,
            &summary,
            274.0,
            layout.panel.y + 8.0,
            TextStyle {
                font_size: 12.0,
                color: TEXT_OK,
                bold: false,
                mono: true,
            },
        );
    }

    draw_small_btn(canvas, fonts, layout.clear_btn, "Clear", cursor_pos);
    draw_small_btn(canvas, fonts, layout.close_btn, "X", cursor_pos);

    canvas.set_clip(layout.body);
    let row_h = 20.0;
    let start_y = layout.body.y + 8.0 - state.scroll_y;

    match state.active_tab {
        DevToolsTab::Elements => {
            let lines = build_dom_inspector_lines(doc, 240);
            for (idx, (depth, text)) in lines.into_iter().enumerate() {
                let y = start_y + idx as f32 * row_h;
                if y + row_h < layout.body.y || y > layout.body.y + layout.body.height {
                    continue;
                }
                canvas.draw_text(
                    fonts,
                    &text,
                    12.0 + (depth as f32) * 14.0,
                    y,
                    TextStyle {
                        font_size: 12.0,
                        color: TEXT_MAIN,
                        bold: false,
                        mono: true,
                    },
                );
            }
        }
        DevToolsTab::Network => {
            if network_log.is_empty() {
                draw_empty_row(canvas, fonts, start_y, "No subresource or page requests recorded.");
            } else {
                for (idx, entry) in network_log.iter().enumerate() {
                    let y = start_y + idx as f32 * row_h;
                    if y + row_h < layout.body.y || y > layout.body.y + layout.body.height {
                        continue;
                    }
                    let col = if entry.blocked { TEXT_ERR } else { TEXT_OK };
                    let tag = format!("[{:>3} | {:<10}]", entry.kind, truncate_str(&entry.status, 18));
                    canvas.draw_text(
                        fonts,
                        &tag,
                        12.0,
                        y,
                        TextStyle {
                            font_size: 12.0,
                            color: col,
                            bold: true,
                            mono: true,
                        },
                    );
                    let tag_w = fonts.measure(&tag, 12.0, true, true);
                    canvas.draw_text(
                        fonts,
                        &truncate_str(&entry.url, 110),
                        20.0 + tag_w,
                        y,
                        TextStyle {
                            font_size: 12.0,
                            color: TEXT_MAIN,
                            bold: false,
                            mono: true,
                        },
                    );
                }
            }
        }
        DevToolsTab::Console => {
            if console_logs.is_empty() {
                draw_empty_row(canvas, fonts, start_y, "Console clean (JS/WASM runtime scheduled in v0.4).");
            } else {
                for (idx, entry) in console_logs.iter().enumerate() {
                    let y = start_y + idx as f32 * row_h;
                    if y + row_h < layout.body.y || y > layout.body.y + layout.body.height {
                        continue;
                    }
                    let (prefix, col) = match entry.level {
                        ConsoleLevel::Info => ("INFO", TEXT_MUTED),
                        ConsoleLevel::Warn => ("WARN", TEXT_WARN),
                        ConsoleLevel::Error => ("ERR ", TEXT_ERR),
                    };
                    let line = format!("[{prefix}] {}", entry.message);
                    canvas.draw_text(
                        fonts,
                        &truncate_str(&line, 130),
                        12.0,
                        y,
                        TextStyle {
                            font_size: 12.0,
                            color: col,
                            bold: false,
                            mono: true,
                        },
                    );
                }
            }
        }
    }

    canvas.reset_clip();
}

fn draw_empty_row(canvas: &mut Canvas<'_>, fonts: &FontEngine, y: f32, msg: &str) {
    canvas.draw_text(
        fonts,
        msg,
        12.0,
        y,
        TextStyle {
            font_size: 12.0,
            color: TEXT_MUTED,
            bold: false,
            mono: true,
        },
    );
}

fn draw_tab_btn(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    rect: Rect,
    label: &str,
    active: bool,
    cursor_pos: (f32, f32),
) {
    let hovered = rect.contains(cursor_pos.0, cursor_pos.1);
    let bg = if active {
        BTN_HOVER
    } else if hovered {
        BTN_BG
    } else {
        HEADER_BG
    };
    canvas.fill_rounded_rect(rect, 5.0, bg);
    if active {
        canvas.fill_rect(
            Rect {
                x: rect.x + 4.0,
                y: rect.y + rect.height - 2.0,
                width: (rect.width - 8.0).max(4.0),
                height: 2.0,
            },
            TAB_ACTIVE,
        );
    }
    let tw = fonts.measure(label, 12.0, active, false);
    canvas.draw_text(
        fonts,
        label,
        rect.x + (rect.width - tw) * 0.5,
        rect.y + 5.0,
        TextStyle {
            font_size: 12.0,
            color: if active { TEXT_MAIN } else { TEXT_MUTED },
            bold: active,
            mono: false,
        },
    );
}

fn draw_small_btn(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    rect: Rect,
    label: &str,
    cursor_pos: (f32, f32),
) {
    let bg = if rect.contains(cursor_pos.0, cursor_pos.1) {
        BTN_HOVER
    } else {
        BTN_BG
    };
    canvas.fill_rounded_rect(rect, 5.0, bg);
    let tw = fonts.measure(label, 12.0, true, false);
    canvas.draw_text(
        fonts,
        label,
        rect.x + (rect.width - tw) * 0.5,
        rect.y + 5.0,
        TextStyle {
            font_size: 12.0,
            color: TEXT_MAIN,
            bold: true,
            mono: false,
        },
    );
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;

    #[test]
    fn formats_dom_inspector_and_truncates_bounds() {
        let doc = parse_html(r#"<html><body><div id="app" class="shell"><a href="https://example.com">Hi</a></div></body></html>"#);
        let lines = build_dom_inspector_lines(&doc, 50);
        assert!(lines.iter().any(|(_, l)| l.contains("<div#app.shell>")));
        assert!(lines.iter().any(|(_, l)| l.contains("<a href=\"https://example.com\">")));

        let mut dt = DevToolsState::default();
        dt.toggle();
        assert!(dt.open);
        dt.scroll_by(9999.0, 200.0, 150.0);
        assert_eq!(dt.scroll_y, 50.0);
    }
}
