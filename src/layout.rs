use crate::dom::{Document, ElementData, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::image_cache::decode_svg_bytes;
use crate::paint::RgbaSprite;
use crate::style::{Color, ComputedStyle, Display, Edges, FontFamilyKind, Length, StyleTree, TextAlign};
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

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
pub struct ImageFragment {
    pub rect: Rect,
    pub sprite: Arc<RgbaSprite>,
}

#[derive(Debug, Clone)]
pub struct LinkHitbox {
    pub rect: Rect,
    pub href: String,
}

#[derive(Debug, Clone)]
pub struct LayoutOutput {
    pub boxes: Vec<BoxFragment>,
    pub images: Vec<ImageFragment>,
    pub texts: Vec<TextFragment>,
    pub links: Vec<LinkHitbox>,
    pub content_height: f32,
    pub page_bg: Color,
}

impl LayoutOutput {
    pub fn empty() -> Self {
        Self {
            boxes: Vec::new(),
            images: Vec::new(),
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
    Image {
        sprite: Arc<RgbaSprite>,
        width: f32,
        height: f32,
        style: ComputedStyle,
        href: Option<String>,
    },
    LineBreak,
}

struct LayoutNode {
    kind: BoxKind,
    children: Vec<LayoutNode>,
}

struct LayoutCtx<'a> {
    doc: &'a Document,
    styles: &'a StyleTree,
    measurer: &'a dyn TextMeasurer,
    out: &'a mut LayoutOutput,
}

/// Build the Nihility box tree and compute fragment coordinates for `viewport_width`.
#[allow(dead_code)]
pub fn layout_document(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
) -> LayoutOutput {
    let empty_images = HashMap::new();
    layout_document_with_images(doc, styles, viewport_width, measurer, None, &empty_images)
}

/// Layout `doc` while resolving `<img src>` and inline `<svg>` against cached RGBA sprites.
pub fn layout_document_with_images(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
) -> LayoutOutput {
    let page_bg = resolve_page_bg(doc, styles);
    let root_node = build_block_node(doc, doc.root(), styles, None, base_url, images, 0);
    let mut out = LayoutOutput {
        boxes: Vec::new(),
        images: Vec::new(),
        texts: Vec::new(),
        links: Vec::new(),
        content_height: 0.0,
        page_bg,
    };

    let mut ctx = LayoutCtx {
        doc,
        styles,
        measurer,
        out: &mut out,
    };
    let content_h = layout_block_node(&root_node, &mut ctx, 0.0, 0.0, viewport_width.max(120.0), 0);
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
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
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
            base_url,
            images,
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
            base_url,
            images,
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

#[allow(clippy::too_many_arguments)]
fn collect_children(
    doc: &Document,
    parent_id: NodeId,
    styles: &StyleTree,
    href: Option<&str>,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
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

                if el.tag.eq_ignore_ascii_case("img") || el.tag.eq_ignore_ascii_case("svg") {
                    if let Some(atom) =
                        build_media_atom(doc, child_id, el, child_style, child_href, base_url, images)
                    {
                        if matches!(child_style.display, Display::Block | Display::ListItem) {
                            flush_inline_buf(block_children, inline_buf);
                            block_children.push(LayoutNode {
                                kind: BoxKind::Block(child_id),
                                children: vec![LayoutNode {
                                    kind: BoxKind::InlineRun(vec![atom]),
                                    children: Vec::new(),
                                }],
                            });
                        } else {
                            inline_buf.push(atom);
                        }
                    }
                    continue;
                }

                match child_style.display {
                    Display::Block | Display::ListItem => {
                        flush_inline_buf(block_children, inline_buf);
                        block_children.push(build_block_node(
                            doc,
                            child_id,
                            styles,
                            child_href,
                            base_url,
                            images,
                            depth + 1,
                        ));
                    }
                    Display::Inline => {
                        collect_children(
                            doc,
                            child_id,
                            styles,
                            child_href,
                            base_url,
                            images,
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

fn build_media_atom(
    doc: &Document,
    node_id: NodeId,
    el: &ElementData,
    style: &ComputedStyle,
    href: Option<&str>,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
) -> Option<InlineAtom> {
    if el.tag.eq_ignore_ascii_case("svg") {
        let key = format!("svg:{node_id}");
        let sprite = if let Some(cached) = images.get(&key) {
            cached.clone()
        } else {
            let xml = doc.serialize_svg_xml(node_id)?;
            Arc::new(decode_svg_bytes(xml.as_bytes()).ok()?)
        };
        let (w, h) = resolve_media_box(el, style, sprite.width as f32, sprite.height as f32);
        return Some(InlineAtom::Image {
            sprite,
            width: w,
            height: h,
            style: style.clone(),
            href: href.map(str::to_string),
        });
    }

    let src = el.attr("src").map(str::trim).unwrap_or("");
    let sprite = resolve_image_sprite(src, base_url, images);
    if let Some(sprite) = sprite {
        let (w, h) = resolve_media_box(el, style, sprite.width as f32, sprite.height as f32);
        return Some(InlineAtom::Image {
            sprite,
            width: w,
            height: h,
            style: style.clone(),
            href: href.map(str::to_string),
        });
    }

    let alt = el.attr("alt").map(str::trim).unwrap_or("");
    if !alt.is_empty() {
        return Some(InlineAtom::Word {
            text: format!("[{alt}]"),
            leading_space: true,
            style: style.clone(),
            href: href.map(str::to_string),
        });
    }
    None
}

fn resolve_image_sprite(
    src: &str,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
) -> Option<Arc<RgbaSprite>> {
    if src.is_empty() {
        return None;
    }
    if let Some(s) = images.get(src) {
        return Some(s.clone());
    }
    if let Some(base) = base_url {
        if let Ok(resolved) = base.join(src) {
            if let Some(s) = images.get(resolved.as_str()) {
                return Some(s.clone());
            }
        }
    }
    None
}

fn resolve_media_box(
    el: &ElementData,
    style: &ComputedStyle,
    intrinsic_w: f32,
    intrinsic_h: f32,
) -> (f32, f32) {
    let iw = intrinsic_w.max(1.0);
    let ih = intrinsic_h.max(1.0);
    let attr_w = parse_dim_attr(el.attr("width")).or(match style.width {
        Length::Px(px) if px > 0.0 => Some(px),
        _ => None,
    });
    let attr_h = parse_dim_attr(el.attr("height"));
    match (attr_w, attr_h) {
        (Some(w), Some(h)) => (w.clamp(1.0, 4096.0), h.clamp(1.0, 4096.0)),
        (Some(w), None) => {
            let clamped_w = w.clamp(1.0, 4096.0);
            (clamped_w, ((ih / iw) * clamped_w).clamp(1.0, 4096.0))
        }
        (None, Some(h)) => {
            let clamped_h = h.clamp(1.0, 4096.0);
            (((iw / ih) * clamped_h).clamp(1.0, 4096.0), clamped_h)
        }
        (None, None) => (iw, ih),
    }
}

fn parse_dim_attr(raw: Option<&str>) -> Option<f32> {
    let s = raw?.trim().trim_end_matches("px").trim();
    let v: f32 = s.parse().ok()?;
    if v.is_finite() && v > 0.0 {
        Some(v)
    } else {
        None
    }
}

fn flush_inline_buf(block_children: &mut Vec<LayoutNode>, inline_buf: &mut Vec<InlineAtom>) {
    if inline_buf.is_empty() {
        return;
    }
    let has_content = inline_buf.iter().any(|atom| match atom {
        InlineAtom::Word { text, .. } => !text.is_empty(),
        InlineAtom::Image { .. } | InlineAtom::LineBreak => true,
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
    ctx: &mut LayoutCtx<'_>,
    origin_x: f32,
    origin_y: f32,
    available_width: f32,
    depth: usize,
) -> f32 {
    if depth > MAX_DOM_DEPTH {
        return 0.0;
    }
    match &node.kind {
        BoxKind::Block(dom_id) => {
            let style = ctx.styles.get(*dom_id);
            let is_body =
                matches!(&ctx.doc.nodes[*dom_id].data, NodeData::Element(el) if el.tag == "body");
            let is_hr =
                matches!(&ctx.doc.nodes[*dom_id].data, NodeData::Element(el) if el.tag == "hr");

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

            let margin_top = style.margin.top;
            let margin_bottom = style.margin.bottom;
            let padding_bottom = style.padding.bottom;
            let border_bottom = style.border_width.bottom;

            let box_idx = ctx.out.boxes.len();
            ctx.out.boxes.push(BoxFragment {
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
                    cursor_y +=
                        layout_block_node(child, ctx, inner_x, cursor_y, inner_w, depth + 1);
                }
            }

            let border_box_h = (cursor_y + padding_bottom + border_bottom) - box_y;
            ctx.out.boxes[box_idx].rect.height = border_box_h;

            margin_top + border_box_h + margin_bottom
        }
        BoxKind::AnonymousBlock => {
            let mut y = origin_y;
            for child in &node.children {
                y += layout_block_node(child, ctx, origin_x, y, available_width, depth + 1);
            }
            y - origin_y
        }
        BoxKind::InlineRun(atoms) => {
            layout_inline_run(atoms, origin_x, origin_y, available_width, ctx.measurer, ctx.out)
        }
    }
}

enum PendingKind {
    Word {
        text: String,
        style: ComputedStyle,
    },
    Image {
        sprite: Arc<RgbaSprite>,
        draw_h: f32,
    },
}

struct PendingLineAtom {
    x_rel: f32,
    width: f32,
    height: f32,
    kind: PendingKind,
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
            match item.kind {
                PendingKind::Word { text, style } => {
                    let text_y = y_pos + ((line_h - item.height) * 0.5).max(0.0);
                    out.texts.push(TextFragment {
                        x,
                        y: text_y,
                        width: item.width,
                        text,
                        color: style.color,
                        font_size: style.font_size,
                        bold: style.bold,
                        underline: style.underline,
                        mono: style.font_family == FontFamilyKind::Monospace,
                    });
                }
                PendingKind::Image { sprite, draw_h } => {
                    let img_y = y_pos + (line_h - draw_h).max(0.0);
                    out.images.push(ImageFragment {
                        rect: Rect {
                            x,
                            y: img_y,
                            width: item.width,
                            height: draw_h,
                        },
                        sprite,
                    });
                }
            }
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
            InlineAtom::Image {
                sprite,
                width,
                height,
                style,
                href,
            } => {
                let mut draw_w = *width;
                let mut draw_h = *height;
                if draw_w > max_width && draw_w > 0.0 {
                    let scale = (max_width / draw_w).max(0.05);
                    draw_w *= scale;
                    draw_h *= scale;
                }
                if !line_items.is_empty() && line_x + draw_w > max_width {
                    commit_line(&mut line_items, line_x, line_h, line_align, y, out);
                    y += line_h;
                    line_x = 0.0;
                    line_h = 0.0;
                } else if !line_items.is_empty() {
                    line_x += 4.0;
                }
                line_align = style.text_align;
                line_h = line_h.max(draw_h + 4.0);
                line_items.push(PendingLineAtom {
                    x_rel: line_x,
                    width: draw_w,
                    height: draw_h,
                    kind: PendingKind::Image {
                        sprite: sprite.clone(),
                        draw_h,
                    },
                    href: href.clone(),
                });
                line_x += draw_w;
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
                    kind: PendingKind::Word {
                        text: text.clone(),
                        style: style.clone(),
                    },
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

    #[test]
    fn lays_out_inline_svg_and_cached_img_with_alt_fallback() {
        let html = r##"
            <html><body>
                <a href="https://example.com/icon">
                    <svg width="24" height="24" viewBox="0 0 24 24"><rect width="24" height="24" fill="#7c5cff"/></svg>
                </a>
                <img src="https://example.com/pic.png" width="80">
                <img src="https://doubleclick.net/pixel.gif" alt="ad blocked">
            </body></html>
        "##;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let base = Url::parse("https://example.com/").unwrap();
        let mut images = HashMap::new();
        images.insert(
            "https://example.com/pic.png".to_string(),
            Arc::new(RgbaSprite {
                width: 40,
                height: 20,
                rgba: vec![255u8; 40 * 20 * 4],
            }),
        );
        let layout = layout_document_with_images(&doc, &styles, 600.0, &FixedMeasurer, Some(&base), &images);
        assert_eq!(layout.images.len(), 2);
        assert!((layout.images[0].rect.width - 24.0).abs() < 0.5);
        assert!((layout.images[1].rect.width - 80.0).abs() < 0.5);
        assert!((layout.images[1].rect.height - 40.0).abs() < 0.5);
        assert!(layout.hit_test(layout.images[0].rect.x + 2.0, layout.images[0].rect.y + 2.0) == Some("https://example.com/icon"));
        assert!(layout.texts.iter().any(|t| t.text.contains("ad blocked")));
    }
}
