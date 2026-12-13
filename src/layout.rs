use crate::dom::{Document, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::style::{Color, ComputedStyle, Display, Edges, FontFamilyKind, Length, StyleTree, TextAlign};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }
}

#[derive(Debug, Clone)]
pub struct BoxFragment {
    pub rect: Rect,
    pub background: Color,
    pub border_color: Color,
    pub border_width: Edges,
}

#[derive(Debug, Clone)]
pub struct TextFragment {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub text: String,
    pub color: Color,
    pub font_size: f32,
    pub bold: bool,
    pub underline: bool,
    pub mono: bool,
}

#[derive(Debug, Clone)]
pub struct LinkHitbox {
    pub rect: Rect,
    pub href: String,
}

#[derive(Debug, Clone)]
pub struct LayoutOutput {
    pub boxes: Vec<BoxFragment>,
    pub texts: Vec<TextFragment>,
    pub links: Vec<LinkHitbox>,
    pub content_height: f32,
    pub page_bg: Color,
}

impl LayoutOutput {
    pub fn empty() -> Self {
        Self {
            boxes: Vec::new(),
            texts: Vec::new(),
            links: Vec::new(),
            content_height: 0.0,
            page_bg: Color::WHITE,
        }
    }

    pub fn hit_test(&self, doc_x: f32, doc_y: f32) -> Option<&str> {
        for link in self.links.iter().rev() {
            if link.rect.contains(doc_x, doc_y) {
                return Some(&link.href);
            }
        }
        None
    }
}

pub trait TextMeasurer {
    fn measure(&self, text: &str, font_size: f32, bold: bool, mono: bool) -> f32;
}

#[derive(Debug, Clone)]
enum BoxKind {
    Block(NodeId),
    InlineRun(Vec<InlineAtom>),
    AnonymousBlock,
}

#[derive(Debug, Clone)]
enum InlineAtom {
    Word {
        text: String,
        leading_space: bool,
        style: ComputedStyle,
        href: Option<String>,
    },
    LineBreak,
}

struct LayoutNode {
    kind: BoxKind,
    children: Vec<LayoutNode>,
}

/// Build the Servo-inspired box tree and compute fragment coordinates for `viewport_width`.
pub fn layout_document(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
) -> LayoutOutput {
    let page_bg = resolve_page_bg(doc, styles);
    let root_node = build_block_node(doc, doc.root(), styles, None, 0);
    let mut out = LayoutOutput {
        boxes: Vec::new(),
        texts: Vec::new(),
        links: Vec::new(),
        content_height: 0.0,
        page_bg,
    };

    let content_h = layout_block_node(
        &root_node,
        doc,
        styles,
        0.0,
        0.0,
        viewport_width.max(120.0),
        measurer,
        &mut out,
        0,
    );
    out.content_height = if content_h.is_finite() {
        content_h.max(0.0)
    } else {
        0.0
    };
    out
}

fn resolve_page_bg(doc: &Document, styles: &StyleTree) -> Color {
    for (id, node) in doc.nodes.iter().enumerate() {
        if let NodeData::Element(el) = &node.data {
            if el.tag == "body" && styles.get(id).background_color.a > 0 {
                return styles.get(id).background_color;
            }
        }
    }
    for (id, node) in doc.nodes.iter().enumerate() {
        if let NodeData::Element(el) = &node.data {
            if el.tag == "html" && styles.get(id).background_color.a > 0 {
                return styles.get(id).background_color;
            }
        }
    }
    Color::WHITE
}

fn build_block_node(
    doc: &Document,
    node_id: NodeId,
    styles: &StyleTree,
    inherited_href: Option<&str>,
    depth: usize,
) -> LayoutNode {
    if depth > MAX_DOM_DEPTH {
        return LayoutNode {
            kind: BoxKind::Block(node_id),
            children: Vec::new(),
        };
    }
    let mut children = Vec::new();
    let mut inline_buf = Vec::new();

    if let NodeData::Element(el) = &doc.nodes[node_id].data {
        if styles.get(node_id).display == Display::ListItem {
            inline_buf.push(InlineAtom::Word {
                text: "• ".to_string(),
                leading_space: false,
                style: styles.get(node_id).clone(),
                href: None,
            });
        }
        let next_href = if el.tag == "a" {
            el.attr("href").or(inherited_href)
        } else {
            inherited_href
        };
        collect_children(
            doc,
            node_id,
            styles,
            next_href,
            &mut children,
            &mut inline_buf,
            depth + 1,
        );
    } else {
        collect_children(
            doc,
            node_id,
            styles,
            inherited_href,
            &mut children,
            &mut inline_buf,
            depth + 1,
        );
    }

    flush_inline_buf(&mut children, &mut inline_buf);

    LayoutNode {
        kind: BoxKind::Block(node_id),
        children,
    }
}

fn collect_children(
    doc: &Document,
    parent_id: NodeId,
    styles: &StyleTree,
    href: Option<&str>,
    block_children: &mut Vec<LayoutNode>,
    inline_buf: &mut Vec<InlineAtom>,
    depth: usize,
) {
    if depth > MAX_DOM_DEPTH {
        return;
    }
    for &child_id in &doc.nodes[parent_id].children {
        match &doc.nodes[child_id].data {
            NodeData::Text(raw) => {
                let style = styles.get(parent_id);
                if style.display == Display::None {
                    continue;
                }
                push_text_atoms(raw, style, href, inline_buf);
            }
            NodeData::Element(el) => {
                let child_style = styles.get(child_id);
                if child_style.display == Display::None {
                    continue;
                }
                if el.tag == "br" {
                    inline_buf.push(InlineAtom::LineBreak);
                    continue;
                }
                let child_href = if el.tag == "a" {
                    el.attr("href").or(href)
                } else {
                    href
                };
                match child_style.display {
                    Display::Block | Display::ListItem => {
                        flush_inline_buf(block_children, inline_buf);
                        block_children.push(build_block_node(
                            doc,
                            child_id,
                            styles,
                            child_href,
                            depth + 1,
                        ));
                    }
                    Display::Inline => {
                        collect_children(
                            doc,
                            child_id,
                            styles,
                            child_href,
                            block_children,
                            inline_buf,
                            depth + 1,
                        );
                    }
                    Display::None => {}
                }
            }
            NodeData::Document | NodeData::Comment => {}
        }
    }
}

fn flush_inline_buf(block_children: &mut Vec<LayoutNode>, inline_buf: &mut Vec<InlineAtom>) {
    if inline_buf.is_empty() {
        return;
    }
    let has_content = inline_buf.iter().any(|atom| match atom {
        InlineAtom::Word { text, .. } => !text.is_empty(),
        InlineAtom::LineBreak => true,
    });
    if has_content {
        block_children.push(LayoutNode {
            kind: BoxKind::AnonymousBlock,
            children: vec![LayoutNode {
                kind: BoxKind::InlineRun(std::mem::take(inline_buf)),
                children: Vec::new(),
            }],
        });
    } else {
        inline_buf.clear();
    }
}

fn push_text_atoms(
    raw: &str,
    style: &ComputedStyle,
    href: Option<&str>,
    out: &mut Vec<InlineAtom>,
) {
    if style.preformatted {
        for (line_idx, line) in raw.split('\n').enumerate() {
            if line_idx > 0 {
                out.push(InlineAtom::LineBreak);
            }
            if !line.is_empty() {
                out.push(InlineAtom::Word {
                    text: line.to_string(),
                    leading_space: false,
                    style: style.clone(),
                    href: href.map(str::to_string),
                });
            }
        }
        return;
    }

    let mut had_space = false;
    for ch_ws_split in split_preserving_ws(raw) {
        if ch_ws_split.chars().all(char::is_whitespace) {
            had_space = true;
        } else {
            let need_space = had_space && !out.is_empty();
            out.push(InlineAtom::Word {
                text: ch_ws_split.to_string(),
                leading_space: need_space,
                style: style.clone(),
                href: href.map(str::to_string),
            });
            had_space = false;
        }
    }
}

fn split_preserving_ws(input: &str) -> Vec<&str> {
    let mut slices = Vec::new();
    let mut start = 0usize;
    let mut in_ws = None;
    for (idx, ch) in input.char_indices() {
        let ws = ch.is_whitespace();
        match in_ws {
            None => in_ws = Some(ws),
            Some(prev) if prev != ws => {
                slices.push(&input[start..idx]);
                start = idx;
                in_ws = Some(ws);
            }
            _ => {}
        }
    }
    if start < input.len() {
        slices.push(&input[start..]);
    }
    slices
}

fn resolve_width(len: Length, available: f32) -> Option<f32> {
    match len {
        Length::Auto => None,
        Length::Px(px) => Some(px.max(0.0)),
        Length::Percent(pct) => Some((available * pct / 100.0).max(0.0)),
    }
}

fn layout_block_node(
    node: &LayoutNode,
    doc: &Document,
    styles: &StyleTree,
    origin_x: f32,
    origin_y: f32,
    available_width: f32,
    measurer: &dyn TextMeasurer,
    out: &mut LayoutOutput,
    depth: usize,
) -> f32 {
    if depth > MAX_DOM_DEPTH {
        return 0.0;
    }
    match &node.kind {
        BoxKind::Block(dom_id) => {
            let style = styles.get(*dom_id);
            let is_body = matches!(&doc.nodes[*dom_id].data, NodeData::Element(el) if el.tag == "body");
            let is_hr = matches!(&doc.nodes[*dom_id].data, NodeData::Element(el) if el.tag == "hr");

            let h_chrome = style.padding.left
                + style.padding.right
                + style.border_width.left
                + style.border_width.right;

            let mut border_box_w = match resolve_width(style.width, available_width) {
                Some(w) => (w + h_chrome).min(available_width),
                None => (available_width - style.margin.left - style.margin.right).max(40.0),
            };
            if let Some(max_w) = resolve_width(style.max_width, available_width) {
                border_box_w = border_box_w.min(max_w + h_chrome);
            }

            let box_x = if style.margin_auto_left && style.margin_auto_right {
                origin_x + ((available_width - border_box_w) * 0.5).max(0.0)
            } else {
                origin_x + style.margin.left
            };
            let box_y = origin_y + style.margin.top;

            let inner_x = box_x + style.border_width.left + style.padding.left;
            let mut cursor_y = box_y + style.border_width.top + style.padding.top;
            let inner_w = (border_box_w - h_chrome).max(20.0);

            let box_idx = out.boxes.len();
            out.boxes.push(BoxFragment {
                rect: Rect {
                    x: box_x,
                    y: box_y,
                    width: border_box_w,
                    height: 0.0,
                },
                background: if is_body {
                    Color::TRANSPARENT
                } else {
                    style.background_color
                },
                border_color: style.border_color,
                border_width: style.border_width,
            });

            if is_hr {
                cursor_y += 1.0;
            } else {
                for child in &node.children {
                    cursor_y += layout_block_node(
                        child,
                        doc,
                        styles,
                        inner_x,
                        cursor_y,
                        inner_w,
                        measurer,
                        out,
                        depth + 1,
                    );
                }
            }

            let border_box_h = (cursor_y + style.padding.bottom + style.border_width.bottom) - box_y;
            out.boxes[box_idx].rect.height = border_box_h;

            style.margin.top + border_box_h + style.margin.bottom
        }
        BoxKind::AnonymousBlock => {
            let mut y = origin_y;
            for child in &node.children {
                y += layout_block_node(
                    child,
                    doc,
                    styles,
                    origin_x,
                    y,
                    available_width,
                    measurer,
                    out,
                    depth + 1,
                );
            }
            y - origin_y
        }
        BoxKind::InlineRun(atoms) => {
            layout_inline_run(atoms, origin_x, origin_y, available_width, measurer, out)
        }
    }
}

struct PendingLineAtom {
    x_rel: f32,
    width: f32,
    height: f32,
    text: String,
    style: ComputedStyle,
    href: Option<String>,
}

fn layout_inline_run(
    atoms: &[InlineAtom],
    origin_x: f32,
    origin_y: f32,
    max_width: f32,
    measurer: &dyn TextMeasurer,
    out: &mut LayoutOutput,
) -> f32 {
    let mut y = origin_y;
    let mut line_x = 0.0f32;
    let mut line_h = 0.0f32;
    let mut line_align = TextAlign::Left;
    let mut line_items: Vec<PendingLineAtom> = Vec::new();

    let commit_line = |line_items: &mut Vec<PendingLineAtom>,
                       line_w: f32,
                       line_h: f32,
                       align: TextAlign,
                       y_pos: f32,
                       out: &mut LayoutOutput| {
        if line_items.is_empty() {
            return;
        }
        let align_offset = match align {
            TextAlign::Left => 0.0,
            TextAlign::Center => ((max_width - line_w) * 0.5).max(0.0),
            TextAlign::Right => (max_width - line_w).max(0.0),
        };
        for item in line_items.drain(..) {
            let x = origin_x + align_offset + item.x_rel;
            let text_y = y_pos + ((line_h - item.height) * 0.5).max(0.0);
            if let Some(href) = item.href {
                out.links.push(LinkHitbox {
                    rect: Rect {
                        x,
                        y: y_pos,
                        width: item.width,
                        height: line_h,
                    },
                    href,
                });
            }
            out.texts.push(TextFragment {
                x,
                y: text_y,
                width: item.width,
                text: item.text,
                color: item.style.color,
                font_size: item.style.font_size,
                bold: item.style.bold,
                underline: item.style.underline,
                mono: item.style.font_family == FontFamilyKind::Monospace,
            });
        }
    };

    for atom in atoms {
        match atom {
            InlineAtom::LineBreak => {
                let lh = if line_h > 0.0 { line_h } else { 20.0 };
                commit_line(&mut line_items, line_x, lh, line_align, y, out);
                y += lh;
                line_x = 0.0;
                line_h = 0.0;
            }
            InlineAtom::Word {
                text,
                leading_space,
                style,
                href,
            } => {
                let mono = style.font_family == FontFamilyKind::Monospace;
                let space_w = if *leading_space && !line_items.is_empty() {
                    measurer.measure(" ", style.font_size, style.bold, mono)
                } else {
                    0.0
                };
                let word_w = measurer.measure(text, style.font_size, style.bold, mono);
                let item_lh = style.font_size * style.line_height_factor;

                if !line_items.is_empty() && line_x + space_w + word_w > max_width {
                    commit_line(&mut line_items, line_x, line_h, line_align, y, out);
                    y += line_h;
                    line_x = 0.0;
                    line_h = 0.0;
                } else if !line_items.is_empty() {
                    line_x += space_w;
                }

                line_align = style.text_align;
                line_h = line_h.max(item_lh);
                line_items.push(PendingLineAtom {
                    x_rel: line_x,
                    width: word_w,
                    height: style.font_size,
                    text: text.clone(),
                    style: style.clone(),
                    href: href.clone(),
                });
                line_x += word_w;
            }
        }
    }

    if !line_items.is_empty() {
        commit_line(&mut line_items, line_x, line_h, line_align, y, out);
        y += line_h;
    }

    y - origin_y
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;
    use crate::style::compute_styles;

    struct FixedMeasurer;
    impl TextMeasurer for FixedMeasurer {
        fn measure(&self, text: &str, font_size: f32, _bold: bool, _mono: bool) -> f32 {
            text.chars().count() as f32 * (font_size * 0.55)
        }
    }

    #[test]
    fn lays_out_centered_box_wrapped_text_and_link_hitbox() {
        let html = r#"
            <html><head><style>
                body { margin: 0; }
                .wrap { max-width: 200px; margin: 0 auto; padding: 10px; }
            </style></head>
            <body><div class="wrap">
                <p>Alpha beta gamma delta epsilon zeta eta theta</p>
                <a href="https://example.com">Go</a>
            </div></body></html>
        "#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let layout = layout_document(&doc, &styles, 800.0, &FixedMeasurer);

        // Centered `.wrap` (width 200 + 20 padding = 220) inside 800px viewport -> x = 290
        let centered_box = layout
            .boxes
            .iter()
            .find(|b| (b.rect.width - 220.0).abs() < 1.0)
            .expect("expected centered wrap box");
        assert!((centered_box.rect.x - 290.0).abs() < 1.0);

        // Text should wrap across multiple lines (>1 y positions)
        let first_y = layout.texts.first().unwrap().y;
        assert!(layout.texts.iter().any(|t| t.y > first_y + 1.0));

        // Link hitbox should respond to hit_test
        let link = layout.links.first().expect("expected link hitbox");
        let hit = layout.hit_test(link.rect.x + 2.0, link.rect.y + 2.0);
        assert_eq!(hit, Some("https://example.com"));
    }

    #[test]
    fn survives_5000_nested_divs_load_test() {
        let mut html = String::from("<html><body>");
        for _ in 0..5000 {
            html.push_str("<div>");
        }
        html.push_str("ok");
        for _ in 0..5000 {
            html.push_str("</div>");
        }
        html.push_str("</body></html>");

        let doc = parse_html(&html);
        let styles = compute_styles(&doc, &[]);
        let layout = layout_document(&doc, &styles, 800.0, &FixedMeasurer);
        assert!(layout.content_height.is_finite());
    }
}
