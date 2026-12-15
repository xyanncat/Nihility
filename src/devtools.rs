use crate::dom::{Document, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::layout::{Rect, TextMeasurer};
use crate::paint::{Canvas, FontEngine, TextStyle};
use crate::shield::ShieldState;
use crate::style::{Color, Display, PositionKind, StyleTree};

pub const DEVTOOLS_DEFAULT_HEIGHT: f32 = 250.0;
const HEADER_HEIGHT: f32 = 30.0;
const REPL_BAR_HEIGHT: f32 = 26.0;
pub const NET_FILTER_BAR_HEIGHT: f32 = 26.0;
pub const ELEM_BANNER_HEIGHT: f32 = 46.0;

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
    Perf,
}

#[derive(Debug, Clone, Default)]
pub struct PageTimings {
    pub fetch_ms: u32,
    pub parse_ms: u32,
    pub style_ms: u32,
    pub layout_ms: u32,
    pub js_ms: u32,
}

#[derive(Debug, Clone)]
pub struct ScriptSourceInfo {
    pub label: String,
    pub bytes: usize,
    pub is_module: bool,
}

pub fn format_network_entry_as_curl(entry: &NetworkEntry) -> String {
    let clean_url: String = entry
        .url
        .chars()
        .filter(|&c| !c.is_control())
        .collect();
    let escaped = clean_url.replace('\'', "'\\''");
    if entry.kind.trim() == "POST" {
        format!("curl -sS -X POST '{escaped}'")
    } else {
        format!("curl -sS '{escaped}'")
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkFilter {
    All,
    Doc,
    Js,
    Css,
    Img,
    Media,
    Blocked,
}

impl NetworkFilter {
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Doc,
        Self::Js,
        Self::Css,
        Self::Img,
        Self::Media,
        Self::Blocked,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::Doc => "DOC",
            Self::Js => "JS",
            Self::Css => "CSS",
            Self::Img => "IMG",
            Self::Media => "MEDIA",
            Self::Blocked => "BLOCKED",
        }
    }

    pub fn matches(self, entry: &NetworkEntry) -> bool {
        let kind_trim = entry.kind.trim();
        match self {
            Self::All => true,
            Self::Doc => {
                kind_trim == "DOC"
                    || kind_trim == "POST"
                    || kind_trim == "IFRAME"
                    || kind_trim == "DL"
            }
            Self::Js => kind_trim == "JS",
            Self::Css => kind_trim == "CSS",
            Self::Img => kind_trim == "IMG",
            Self::Media => kind_trim == "MEDIA",
            Self::Blocked => entry.blocked,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DevToolsState {
    pub open: bool,
    pub active_tab: DevToolsTab,
    pub scroll_y: f32,
    pub picker_active: bool,
    pub picked_node: Option<NodeId>,
    pub hovered_pick_rect: Option<Rect>,
    pub network_filter: NetworkFilter,
    pub repl_input: String,
    pub repl_focused: bool,
    pub last_repl_output: String,
}

impl Default for DevToolsState {
    fn default() -> Self {
        Self {
            open: false,
            active_tab: DevToolsTab::Elements,
            scroll_y: 0.0,
            picker_active: false,
            picked_node: None,
            hovered_pick_rect: None,
            network_filter: NetworkFilter::All,
            repl_input: String::new(),
            repl_focused: false,
            last_repl_output: String::new(),
        }
    }
}

impl DevToolsState {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.scroll_y = 0.0;
        if !self.open {
            self.picker_active = false;
            self.hovered_pick_rect = None;
            self.repl_focused = false;
        }
    }

    pub fn scroll_by(&mut self, dy: f32, max_content_h: f32, body_h: f32) {
        if !dy.is_finite() {
            return;
        }
        let max_scroll = (max_content_h - body_h).max(0.0);
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, max_scroll);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DevToolsAction {
    SwitchTab(DevToolsTab),
    TogglePicker,
    Clear,
    Close,
    BodyClick(f32, f32),
}

pub struct DevToolsLayout {
    pub panel: Rect,
    pub pick_btn: Rect,
    pub tab_elements: Rect,
    pub tab_network: Rect,
    pub tab_console: Rect,
    pub tab_perf: Rect,
    pub clear_btn: Rect,
    pub close_btn: Rect,
    pub body: Rect,
    pub net_filters: [(NetworkFilter, Rect); 7],
    pub repl_box: Rect,
}

impl DevToolsLayout {
    pub fn compute(width: f32, height: f32, top_chrome_h: f32) -> Self {
        let avail_h = (height - top_chrome_h).max(60.0);
        let panel_h = DEVTOOLS_DEFAULT_HEIGHT
            .min((height - top_chrome_h - 100.0).max(120.0))
            .min(avail_h)
            .max(40.0);
        let y0 = (height - panel_h).max(top_chrome_h);
        let safe_w = width.max(240.0);
        let panel = Rect {
            x: 0.0,
            y: y0,
            width: safe_w,
            height: panel_h,
        };
        let close_btn = Rect {
            x: (safe_w - 34.0).max(8.0),
            y: y0 + 3.0,
            width: 26.0,
            height: 24.0,
        };
        let clear_btn = Rect {
            x: (close_btn.x - 60.0).max(8.0),
            y: y0 + 3.0,
            width: 54.0,
            height: 24.0,
        };
        let compact = clear_btn.x < 392.0;
        let pick_w = if compact { 38.0 } else { 52.0 };
        let el_w = if compact { 58.0 } else { 80.0 };
        let net_w = if compact { 58.0 } else { 82.0 };
        let con_w = if compact { 58.0 } else { 82.0 };
        let perf_w = if compact { 44.0 } else { 64.0 };
        let mut hx = 8.0;
        let pick_btn = Rect { x: hx, y: y0 + 3.0, width: pick_w, height: 24.0 };
        hx += pick_w + 4.0;
        let tab_elements = Rect { x: hx, y: y0 + 3.0, width: el_w, height: 24.0 };
        hx += el_w + 4.0;
        let tab_network = Rect { x: hx, y: y0 + 3.0, width: net_w, height: 24.0 };
        hx += net_w + 4.0;
        let tab_console = Rect { x: hx, y: y0 + 3.0, width: con_w, height: 24.0 };
        hx += con_w + 4.0;
        let tab_perf = Rect { x: hx, y: y0 + 3.0, width: perf_w, height: 24.0 };
        let body = Rect {
            x: 0.0,
            y: y0 + HEADER_HEIGHT,
            width: panel.width,
            height: (panel_h - HEADER_HEIGHT).max(1.0),
        };
        let mut fx = 8.0;
        let net_filters = NetworkFilter::ALL.map(|f| {
            let w = match f {
                NetworkFilter::Blocked => 66.0,
                NetworkFilter::Media => 54.0,
                _ => 42.0,
            };
            let rect = Rect {
                x: fx,
                y: body.y + 3.0,
                width: w,
                height: 20.0,
            };
            fx += w + 6.0;
            (f, rect)
        });
        let repl_box = Rect {
            x: 6.0,
            y: body.y + (body.height - REPL_BAR_HEIGHT - 4.0).max(20.0),
            width: (panel.width - 12.0).max(120.0),
            height: REPL_BAR_HEIGHT,
        };
        Self {
            panel,
            pick_btn,
            tab_elements,
            tab_network,
            tab_console,
            tab_perf,
            clear_btn,
            close_btn,
            body,
            net_filters,
            repl_box,
        }
    }

    pub fn hit_test(&self, px: f32, py: f32) -> DevToolsAction {
        if self.pick_btn.contains(px, py) {
            DevToolsAction::TogglePicker
        } else if self.tab_elements.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Elements)
        } else if self.tab_network.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Network)
        } else if self.tab_console.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Console)
        } else if self.tab_perf.contains(px, py) {
            DevToolsAction::SwitchTab(DevToolsTab::Perf)
        } else if self.clear_btn.contains(px, py) {
            DevToolsAction::Clear
        } else if self.close_btn.contains(px, py) {
            DevToolsAction::Close
        } else {
            DevToolsAction::BodyClick(px, py)
        }
    }
}

pub fn build_dom_inspector_nodes(doc: &Document, max_lines: usize) -> Vec<(NodeId, usize, String)> {
    let mut out = Vec::new();
    collect_dom_lines(doc, doc.root(), 0, &mut out, max_lines);
    out
}

pub fn build_dom_inspector_lines(doc: &Document, max_lines: usize) -> Vec<(usize, String)> {
    build_dom_inspector_nodes(doc, max_lines)
        .into_iter()
        .map(|(_, d, s)| (d, s))
        .collect()
}

fn collect_dom_lines(
    doc: &Document,
    node_id: NodeId,
    depth: usize,
    out: &mut Vec<(NodeId, usize, String)>,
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
        out.push((node_id, depth.min(12), desc));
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
    sources_len: usize,
) -> f32 {
    let row_h = 20.0;
    let (count, extra) = match tab {
        DevToolsTab::Elements => (build_dom_inspector_lines(doc, 240).len(), ELEM_BANNER_HEIGHT),
        DevToolsTab::Network => (network_len.max(1), NET_FILTER_BAR_HEIGHT),
        DevToolsTab::Console => (console_len.max(1), REPL_BAR_HEIGHT + 8.0),
        DevToolsTab::Perf => ((sources_len + 7).max(7), 0.0),
    };
    (count as f32) * row_h + 16.0 + extra
}

#[allow(clippy::too_many_arguments)]
pub fn paint_devtools_drawer(
    canvas: &mut Canvas<'_>,
    fonts: &FontEngine,
    layout: &DevToolsLayout,
    state: &DevToolsState,
    doc: &Document,
    styles: &StyleTree,
    network_log: &[NetworkEntry],
    console_logs: &[ConsoleEntry],
    timings: &PageTimings,
    script_sources: &[ScriptSourceInfo],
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
        layout.pick_btn,
        if state.picker_active { "Pick*" } else { "Pick" },
        state.picker_active,
        cursor_pos,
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
    draw_tab_btn(
        canvas,
        fonts,
        layout.tab_perf,
        "Perf",
        state.active_tab == DevToolsTab::Perf,
        cursor_pos,
    );

    if layout.panel.width > 610.0 {
        let summary = format!("Shield blocked: {}", shield.total_blocked());
        canvas.draw_text(
            fonts,
            &summary,
            394.0,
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

    match state.active_tab {
        DevToolsTab::Elements => {
            let mut elem_top = layout.body.y + 8.0;
            if let Some(nid) = state.picked_node {
                if nid < doc.nodes.len() && nid < styles.styles.len() {
                    let banner = Rect {
                        x: 6.0,
                        y: layout.body.y + 4.0,
                        width: (layout.panel.width - 12.0).max(120.0),
                        height: 36.0,
                    };
                    canvas.fill_rounded_rect(banner, 4.0, BTN_BG);
                    canvas.stroke_rect_outline(banner, 1.0, TAB_ACTIVE);
                    let st = styles.get(nid);
                    let disp = match st.display {
                        Display::Block => "block",
                        Display::Flex => "flex",
                        Display::Grid => "grid",
                        Display::Table => "table",
                        Display::TableRow => "table-row",
                        Display::TableCell => "table-cell",
                        Display::Inline => "inline",
                        Display::ListItem => "list-item",
                        Display::None => "none",
                    };
                    let pos = match st.position {
                        PositionKind::Static => "static",
                        PositionKind::Relative => "relative",
                        PositionKind::Absolute => "absolute",
                        PositionKind::Fixed => "fixed",
                        PositionKind::Sticky => "sticky",
                    };
                    let tag_name = match &doc.nodes[nid].data {
                        NodeData::Element(e) => e.tag.as_str(),
                        _ => "node",
                    };
                    let line1 = format!(
                        "<{tag_name}> display:{disp} position:{pos} font:{:.0}px z:{}",
                        st.font_size, st.z_index
                    );
                    let line2 = format!(
                        "fg:rgb({},{},{}) bg:rgba({},{},{},{}) pad:{:.0}/{:.0}/{:.0}/{:.0} mar:{:.0}/{:.0}/{:.0}/{:.0}",
                        st.color.r, st.color.g, st.color.b,
                        st.background_color.r, st.background_color.g, st.background_color.b, st.background_color.a,
                        st.padding.top, st.padding.right, st.padding.bottom, st.padding.left,
                        st.margin.top, st.margin.right, st.margin.bottom, st.margin.left,
                    );
                    canvas.draw_text(
                        fonts,
                        &truncate_str(&line1, 110),
                        12.0,
                        banner.y + 4.0,
                        TextStyle {
                            font_size: 11.5,
                            color: TAB_ACTIVE,
                            bold: true,
                            mono: true,
                        },
                    );
                    canvas.draw_text(
                        fonts,
                        &truncate_str(&line2, 120),
                        12.0,
                        banner.y + 19.0,
                        TextStyle {
                            font_size: 11.0,
                            color: TEXT_MAIN,
                            bold: false,
                            mono: true,
                        },
                    );
                    elem_top = banner.y + banner.height + 6.0;
                }
            }

            let list_clip = Rect {
                x: layout.body.x,
                y: elem_top,
                width: layout.body.width,
                height: (layout.body.y + layout.body.height - elem_top).max(1.0),
            };
            canvas.set_clip(list_clip);
            let start_y = elem_top - state.scroll_y;
            let lines = build_dom_inspector_nodes(doc, 240);
            for (idx, (nid, depth, text)) in lines.into_iter().enumerate() {
                let y = start_y + idx as f32 * row_h;
                if y + row_h < list_clip.y || y > list_clip.y + list_clip.height {
                    continue;
                }
                if state.picked_node == Some(nid) {
                    canvas.fill_rect(
                        Rect {
                            x: 4.0,
                            y: y - 1.0,
                            width: (layout.panel.width - 8.0).max(80.0),
                            height: row_h,
                        },
                        Color::rgba(139, 92, 246, 48),
                    );
                }
                canvas.draw_text(
                    fonts,
                    &text,
                    12.0 + (depth as f32) * 14.0,
                    y,
                    TextStyle {
                        font_size: 12.0,
                        color: TEXT_MAIN,
                        bold: state.picked_node == Some(nid),
                        mono: true,
                    },
                );
            }
        }
        DevToolsTab::Network => {
            for (filter, rect) in layout.net_filters {
                let active = state.network_filter == filter;
                draw_tab_btn(canvas, fonts, rect, filter.label(), active, cursor_pos);
            }
            let list_y = layout.body.y + NET_FILTER_BAR_HEIGHT;
            let list_clip = Rect {
                x: layout.body.x,
                y: list_y,
                width: layout.body.width,
                height: (layout.body.y + layout.body.height - list_y).max(1.0),
            };
            canvas.set_clip(list_clip);
            let start_y = list_y + 4.0 - state.scroll_y;
            let filtered: Vec<&NetworkEntry> = network_log
                .iter()
                .filter(|e| state.network_filter.matches(e))
                .collect();
            if filtered.is_empty() {
                draw_empty_row(
                    canvas,
                    fonts,
                    start_y,
                    "No matching subresource or page requests recorded.",
                );
            } else {
                for (idx, entry) in filtered.into_iter().enumerate() {
                    let y = start_y + idx as f32 * row_h;
                    if y + row_h < list_clip.y || y > list_clip.y + list_clip.height {
                        continue;
                    }
                    let col = if entry.blocked { TEXT_ERR } else { TEXT_OK };
                    let tag = format!("[{:>3} | {:<10}] [cURL]", entry.kind, truncate_str(&entry.status, 18));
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
            let log_clip = Rect {
                x: layout.body.x,
                y: layout.body.y,
                width: layout.body.width,
                height: (layout.repl_box.y - layout.body.y - 4.0).max(1.0),
            };
            canvas.set_clip(log_clip);
            let start_y = layout.body.y + 8.0 - state.scroll_y;
            if console_logs.is_empty() {
                draw_empty_row(
                    canvas,
                    fonts,
                    start_y,
                    "Console clean. Type JS expression below and press Enter.",
                );
            } else {
                for (idx, entry) in console_logs.iter().enumerate() {
                    let y = start_y + idx as f32 * row_h;
                    if y + row_h < log_clip.y || y > log_clip.y + log_clip.height {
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

            canvas.set_clip(layout.body);
            canvas.fill_rounded_rect(layout.repl_box, 4.0, HEADER_BG);
            canvas.stroke_rect_outline(
                layout.repl_box,
                1.0,
                if state.repl_focused { TAB_ACTIVE } else { BORDER_COL },
            );
            let prompt = if state.repl_input.is_empty() && !state.repl_focused {
                "> Evaluate JS in active tab (Enter to run, Ctrl+C copies last output)".to_string()
            } else if state.repl_focused {
                format!("> {}_", state.repl_input)
            } else {
                format!("> {}", state.repl_input)
            };
            canvas.draw_text(
                fonts,
                &truncate_str(&prompt, 128),
                layout.repl_box.x + 8.0,
                layout.repl_box.y + 6.0,
                TextStyle {
                    font_size: 12.0,
                    color: if state.repl_input.is_empty() && !state.repl_focused {
                        TEXT_MUTED
                    } else {
                        TEXT_MAIN
                    },
                    bold: false,
                    mono: true,
                },
            );
        }
        DevToolsTab::Perf => {
            canvas.set_clip(layout.body);
            let start_y = layout.body.y + 8.0 - state.scroll_y;
            let metrics = [
                ("Fetch", timings.fetch_ms, Color::rgb(96, 165, 250)),
                ("Parse", timings.parse_ms, Color::rgb(52, 211, 153)),
                ("Style", timings.style_ms, Color::rgb(167, 139, 250)),
                ("Layout", timings.layout_ms, Color::rgb(251, 191, 36)),
                ("JS Eval", timings.js_ms, Color::rgb(244, 114, 182)),
            ];
            let max_ms = metrics.iter().map(|(_, m, _)| *m).max().unwrap_or(1).max(1) as f32;
            for (idx, (name, ms, bar_col)) in metrics.into_iter().enumerate() {
                let y = start_y + idx as f32 * row_h;
                if y + row_h < layout.body.y || y > layout.body.y + layout.body.height {
                    continue;
                }
                let lbl = format!("{name:<8} {:>5} ms", ms);
                canvas.draw_text(
                    fonts,
                    &lbl,
                    12.0,
                    y,
                    TextStyle {
                        font_size: 12.0,
                        color: TEXT_MAIN,
                        bold: true,
                        mono: true,
                    },
                );
                let bar_w = ((ms as f32 / max_ms) * 180.0).max(2.0);
                canvas.fill_rounded_rect(
                    Rect {
                        x: 156.0,
                        y: y + 4.0,
                        width: bar_w,
                        height: 10.0,
                    },
                    3.0,
                    bar_col,
                );
            }
            let hdr_y = start_y + 5.0 * row_h + 6.0;
            canvas.draw_text(
                fonts,
                &format!("Script Sources ({}):", script_sources.len()),
                12.0,
                hdr_y,
                TextStyle {
                    font_size: 12.0,
                    color: TEXT_MUTED,
                    bold: true,
                    mono: false,
                },
            );
            for (idx, src) in script_sources.iter().enumerate() {
                let y = hdr_y + (idx as f32 + 1.0) * row_h;
                if y + row_h < layout.body.y || y > layout.body.y + layout.body.height {
                    continue;
                }
                let kind_tag = if src.is_module { "ESM" } else { "JS " };
                let row_txt = format!(
                    "[{kind_tag} | {:>7} B] {}",
                    src.bytes,
                    truncate_str(&src.label, 96)
                );
                canvas.draw_text(
                    fonts,
                    &row_txt,
                    16.0,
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

        let blocked_entry = NetworkEntry {
            kind: "JS",
            status: "BLOCKED".to_string(),
            blocked: true,
            url: "https://doubleclick.net/pixel.js".to_string(),
        };
        assert!(NetworkFilter::Blocked.matches(&blocked_entry));
        assert!(NetworkFilter::Js.matches(&blocked_entry));
        assert!(!NetworkFilter::Css.matches(&blocked_entry));

        let layout = DevToolsLayout::compute(900.0, 760.0, 72.0);
        assert_eq!(
            layout.hit_test(layout.pick_btn.x + 4.0, layout.pick_btn.y + 4.0),
            DevToolsAction::TogglePicker
        );
        assert_eq!(
            layout.hit_test(layout.tab_perf.x + 4.0, layout.tab_perf.y + 4.0),
            DevToolsAction::SwitchTab(DevToolsTab::Perf)
        );
        let curl = format_network_entry_as_curl(&NetworkEntry {
            kind: "POST",
            status: "200".to_string(),
            blocked: false,
            url: "https://example.com/a?x='1'\n".to_string(),
        });
        assert_eq!(curl, "curl -sS -X POST 'https://example.com/a?x='\\''1'\\'''");
        assert!(devtools_content_height(DevToolsTab::Perf, &doc, 0, 0, 2) >= 150.0);
    }
}
