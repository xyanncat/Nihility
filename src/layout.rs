use crate::dom::{Document, ElementData, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::forms::{classify_control, FormControlKind, FormState};
use crate::image_cache::decode_svg_bytes;
use crate::media::{MediaKind, MediaRenderSnapshot, TabMediaState};
use crate::paint::RgbaSprite;
use crate::style::{
    AlignItemsKind, BoxShadow, BoxSizingKind, Color, ComputedStyle, Display, Edges,
    FlexDirectionKind, FontFamilyKind, GridTrackKind, JustifyContentKind, Length, LinearGradient,
    PositionKind, StyleTree, TextAlign,
};
use std::collections::{BTreeSet, HashMap};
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
    pub node_id: NodeId,
    pub rect: Rect,
    pub background: Color,
    pub background_gradient: Option<LinearGradient>,
    pub border_color: Color,
    pub border_width: Edges,
    pub border_radius: f32,
    pub box_shadow: Option<BoxShadow>,
    pub opacity: f32,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
    pub(crate) layer_tier: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct ScrollContainerHitbox {
    pub node_id: NodeId,
    pub rect: Rect,
    pub max_scroll_y: f32,
    pub scroll_y: f32,
    pub fixed: bool,
    pub clip: Option<Rect>,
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
    pub custom_font: Option<String>,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
    pub(crate) layer_tier: u8,
}

#[derive(Debug, Clone)]
pub struct ImageFragment {
    pub rect: Rect,
    pub sprite: Arc<RgbaSprite>,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
    pub(crate) layer_tier: u8,
}

#[derive(Debug, Clone)]
pub struct EmbeddedFrame {
    pub doc: Document,
    pub styles: StyleTree,
    pub base_url: Option<Url>,
}

#[derive(Debug, Clone)]
pub struct ControlFragment {
    pub rect: Rect,
    pub kind: FormControlKind,
    pub display_text: String,
    pub is_placeholder: bool,
    pub checked: bool,
    pub focused: bool,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
    pub(crate) layer_tier: u8,
}

#[derive(Debug, Clone)]
pub struct ControlHitbox {
    pub rect: Rect,
    pub node_id: NodeId,
    pub kind: FormControlKind,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
}

#[derive(Debug, Clone)]
pub struct LinkHitbox {
    pub rect: Rect,
    pub href: String,
    pub z_index: i32,
    pub fixed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaHitAction {
    TogglePlay,
    ToggleMute,
    SeekRatio(f32),
}

#[derive(Debug, Clone)]
pub struct MediaFragment {
    pub rect: Rect,
    pub snapshot: MediaRenderSnapshot,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
    pub(crate) layer_tier: u8,
}

#[derive(Debug, Clone)]
pub struct MediaHitbox {
    pub node_id: NodeId,
    pub rect: Rect,
    pub play_rect: Rect,
    pub seek_rect: Rect,
    pub mute_rect: Rect,
    pub z_index: i32,
    pub fixed: bool,
    pub clip: Option<Rect>,
}

/// Shared sub-rectangle layout for the dark `<video>` / `<audio>` control bar.
pub fn media_control_rects(rect: Rect) -> (Rect, Rect, Rect, Rect) {
    let bar_h = 34.0_f32.min(rect.height);
    let bar_y = rect.y + rect.height - bar_h;
    let bar_rect = Rect {
        x: rect.x,
        y: bar_y,
        width: rect.width,
        height: bar_h,
    };
    let play_w = 40.0_f32.min(rect.width * 0.25);
    let mute_w = 46.0_f32.min(rect.width * 0.25);
    let play_rect = Rect {
        x: rect.x,
        y: bar_y,
        width: play_w,
        height: bar_h,
    };
    let mute_rect = Rect {
        x: rect.x + rect.width - mute_w,
        y: bar_y,
        width: mute_w,
        height: bar_h,
    };
    let seek_x = play_rect.x + play_rect.width + 8.0;
    let seek_w = (mute_rect.x - 8.0 - seek_x).max(20.0);
    let seek_rect = Rect {
        x: seek_x,
        y: bar_y + (bar_h - 8.0) * 0.5,
        width: seek_w,
        height: 8.0,
    };
    (bar_rect, play_rect, seek_rect, mute_rect)
}

#[derive(Debug, Clone)]
pub struct LayoutOutput {
    pub boxes: Vec<BoxFragment>,
    pub images: Vec<ImageFragment>,
    pub controls: Vec<ControlFragment>,
    pub media_boxes: Vec<MediaFragment>,
    pub texts: Vec<TextFragment>,
    pub control_hits: Vec<ControlHitbox>,
    pub media_hits: Vec<MediaHitbox>,
    pub links: Vec<LinkHitbox>,
    pub scroll_containers: Vec<ScrollContainerHitbox>,
    pub content_height: f32,
    pub page_bg: Color,
}

impl LayoutOutput {
    pub fn empty() -> Self {
        Self {
            boxes: Vec::new(),
            images: Vec::new(),
            controls: Vec::new(),
            media_boxes: Vec::new(),
            texts: Vec::new(),
            control_hits: Vec::new(),
            media_hits: Vec::new(),
            links: Vec::new(),
            scroll_containers: Vec::new(),
            content_height: 0.0,
            page_bg: Color::WHITE,
        }
    }

    #[allow(dead_code)]
    pub fn hit_test_media(&self, doc_x: f32, doc_y: f32) -> Option<(NodeId, MediaHitAction)> {
        self.hit_test_media_viewport(doc_x, doc_y, 0.0)
    }

    pub fn hit_test_media_viewport(
        &self,
        vp_x: f32,
        vp_y: f32,
        scroll_y: f32,
    ) -> Option<(NodeId, MediaHitAction)> {
        let mut best: Option<(i32, NodeId, MediaHitAction)> = None;
        for hit in self.media_hits.iter().rev() {
            let y = if hit.fixed { vp_y } else { vp_y + scroll_y };
            if let Some(c) = hit.clip {
                if !c.contains(vp_x, y) {
                    continue;
                }
            }
            if hit.rect.contains(vp_x, y) {
                let action = if hit.play_rect.contains(vp_x, y) {
                    MediaHitAction::TogglePlay
                } else if hit.mute_rect.contains(vp_x, y) {
                    MediaHitAction::ToggleMute
                } else if hit.seek_rect.contains(vp_x, y) {
                    let ratio =
                        ((vp_x - hit.seek_rect.x) / hit.seek_rect.width.max(1.0)).clamp(0.0, 1.0);
                    MediaHitAction::SeekRatio(ratio)
                } else {
                    MediaHitAction::TogglePlay
                };
                if best.map(|b| hit.z_index > b.0).unwrap_or(true) {
                    best = Some((hit.z_index, hit.node_id, action));
                }
            }
        }
        let (_, nid, action) = best?;
        Some((nid, action))
    }

    #[allow(dead_code)]
    pub fn hit_test_control(&self, doc_x: f32, doc_y: f32) -> Option<(NodeId, FormControlKind)> {
        self.hit_test_control_viewport(doc_x, doc_y, 0.0)
    }

    pub fn hit_test_control_viewport(
        &self,
        vp_x: f32,
        vp_y: f32,
        scroll_y: f32,
    ) -> Option<(NodeId, FormControlKind)> {
        let mut best: Option<(i32, NodeId, FormControlKind)> = None;
        for hit in self.control_hits.iter().rev() {
            let y = if hit.fixed { vp_y } else { vp_y + scroll_y };
            if let Some(c) = hit.clip {
                if !c.contains(vp_x, y) {
                    continue;
                }
            }
            if hit.rect.contains(vp_x, y) && best.map(|b| hit.z_index > b.0).unwrap_or(true) {
                best = Some((hit.z_index, hit.node_id, hit.kind));
            }
        }
        let (_, nid, kind) = best?;
        Some((nid, kind))
    }

    #[allow(dead_code)]
    pub fn hit_test_node(&self, doc_x: f32, doc_y: f32) -> Option<NodeId> {
        self.hit_test_node_viewport(doc_x, doc_y, 0.0)
    }

    pub fn hit_test_node_viewport(&self, vp_x: f32, vp_y: f32, scroll_y: f32) -> Option<NodeId> {
        if let Some((nid, _)) = self.hit_test_control_viewport(vp_x, vp_y, scroll_y) {
            return Some(nid);
        }
        if let Some((nid, _)) = self.hit_test_media_viewport(vp_x, vp_y, scroll_y) {
            return Some(nid);
        }
        for b in self.boxes.iter().rev() {
            let y = if b.fixed { vp_y } else { vp_y + scroll_y };
            if let Some(c) = b.clip {
                if !c.contains(vp_x, y) {
                    continue;
                }
            }
            if b.rect.contains(vp_x, y) {
                return Some(b.node_id);
            }
        }
        None
    }

    #[allow(dead_code)]
    pub fn hit_test(&self, doc_x: f32, doc_y: f32) -> Option<&str> {
        self.hit_test_viewport(doc_x, doc_y, 0.0)
    }

    pub fn hit_test_viewport(&self, vp_x: f32, vp_y: f32, scroll_y: f32) -> Option<&str> {
        let mut top_opaque_z = i32::MIN;
        for b in self.boxes.iter().rev() {
            if b.background.a > 0 {
                let y = if b.fixed { vp_y } else { vp_y + scroll_y };
                let in_clip = b.clip.map(|c| c.contains(vp_x, y)).unwrap_or(true);
                if in_clip && b.rect.contains(vp_x, y) {
                    top_opaque_z = top_opaque_z.max(b.z_index);
                }
            }
        }
        let mut best: Option<(i32, &str)> = None;
        for link in self.links.iter().rev() {
            let y = if link.fixed { vp_y } else { vp_y + scroll_y };
            if link.rect.contains(vp_x, y)
                && link.z_index >= top_opaque_z
                && best.map(|b| link.z_index > b.0).unwrap_or(true)
            {
                best = Some((link.z_index, link.href.as_str()));
            }
        }
        best.map(|(_, href)| href)
    }
}

pub trait TextMeasurer {
    fn measure(&self, text: &str, font_size: f32, bold: bool, mono: bool) -> f32;

    fn measure_family(
        &self,
        text: &str,
        font_size: f32,
        bold: bool,
        mono: bool,
        _custom_family: Option<&str>,
    ) -> f32 {
        self.measure(text, font_size, bold, mono)
    }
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
    Control {
        node_id: NodeId,
        kind: FormControlKind,
        width: f32,
        height: f32,
        display_text: String,
        is_placeholder: bool,
        checked: bool,
        focused: bool,
        style: ComputedStyle,
    },
    Media {
        node_id: NodeId,
        snapshot: MediaRenderSnapshot,
        width: f32,
        height: f32,
        style: ComputedStyle,
    },
    LineBreak,
}

struct LayoutNode {
    kind: BoxKind,
    children: Vec<LayoutNode>,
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
    layout_document_with_assets(doc, styles, viewport_width, measurer, None, &empty_images, None)
}

/// Layout `doc` while resolving `<img src>` and inline `<svg>` against cached RGBA sprites.
#[allow(dead_code)]
pub fn layout_document_with_images(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
) -> LayoutOutput {
    layout_document_with_assets(doc, styles, viewport_width, measurer, base_url, images, None)
}

/// Layout `doc` with cached images, inline SVG, CSS Flexbox/Grid (`taffy`), and interactive form controls.
#[allow(dead_code)]
pub fn layout_document_with_assets(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
) -> LayoutOutput {
    layout_document_full(
        doc,
        styles,
        viewport_width,
        measurer,
        base_url,
        images,
        forms,
        None,
    )
}

/// Full layout including cached images, forms, and live `<video>`/`<audio>` media widgets.
#[allow(clippy::too_many_arguments)]
pub fn layout_document_full(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
) -> LayoutOutput {
    let empty_frames = HashMap::new();
    layout_document_with_frames(
        doc,
        styles,
        viewport_width,
        measurer,
        base_url,
        images,
        forms,
        media,
        &empty_frames,
    )
}

/// Full layout including sandboxed nested `<iframe>` sub-documents (depth-capped at 1).
#[allow(clippy::too_many_arguments)]
pub fn layout_document_with_frames(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    frames: &HashMap<String, EmbeddedFrame>,
) -> LayoutOutput {
    let empty_scrolls = HashMap::new();
    layout_document_with_scrolls(
        doc,
        styles,
        viewport_width,
        measurer,
        base_url,
        images,
        forms,
        media,
        frames,
        &empty_scrolls,
    )
}

/// Full layout with per-container `overflow: auto | scroll` vertical scroll offsets.
#[allow(clippy::too_many_arguments)]
pub fn layout_document_with_scrolls(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    frames: &HashMap<String, EmbeddedFrame>,
    container_scrolls: &HashMap<NodeId, f32>,
) -> LayoutOutput {
    layout_document_with_viewport_scroll(
        doc,
        styles,
        viewport_width,
        measurer,
        base_url,
        images,
        forms,
        media,
        frames,
        container_scrolls,
        0.0,
    )
}

/// Full layout including page scroll offset for `position: sticky` clamping.
#[allow(clippy::too_many_arguments)]
pub fn layout_document_with_viewport_scroll(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    frames: &HashMap<String, EmbeddedFrame>,
    container_scrolls: &HashMap<NodeId, f32>,
    page_scroll_y: f32,
) -> LayoutOutput {
    layout_document_inner(
        doc,
        styles,
        viewport_width,
        measurer,
        base_url,
        images,
        forms,
        media,
        frames,
        container_scrolls,
        page_scroll_y,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
fn layout_document_inner(
    doc: &Document,
    styles: &StyleTree,
    viewport_width: f32,
    measurer: &dyn TextMeasurer,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    frames: &HashMap<String, EmbeddedFrame>,
    container_scrolls: &HashMap<NodeId, f32>,
    page_scroll_y: f32,
    frame_depth: usize,
) -> LayoutOutput {
    let page_bg = resolve_page_bg(doc, styles);
    let root_node = build_block_node(
        doc,
        doc.root(),
        styles,
        None,
        base_url,
        images,
        forms,
        media,
        measurer,
        0,
    );
    let mut out = LayoutOutput {
        boxes: Vec::new(),
        images: Vec::new(),
        controls: Vec::new(),
        media_boxes: Vec::new(),
        texts: Vec::new(),
        control_hits: Vec::new(),
        media_hits: Vec::new(),
        links: Vec::new(),
        scroll_containers: Vec::new(),
        content_height: 0.0,
        page_bg,
    };

    let vw = viewport_width.max(120.0);
    let mut tree: taffy::TaffyTree<usize> = taffy::TaffyTree::new();
    let mut runs: Vec<&[InlineAtom]> = Vec::new();

    let Some(taffy_root) = build_taffy_tree(&mut tree, &root_node, doc, styles, &mut runs) else {
        return out;
    };

    let _ = tree.compute_layout_with_measure(
        taffy_root.taffy_id,
        taffy::Size {
            width: taffy::AvailableSpace::Definite(vw),
            height: taffy::AvailableSpace::MaxContent,
        },
        |known_dimensions: taffy::Size<Option<f32>>,
         available_space: taffy::Size<taffy::AvailableSpace>,
         _node_id,
         node_ctx,
         _style| {
            let Some(&run_idx) = node_ctx.as_deref() else {
                return taffy::Size::ZERO;
            };
            let avail_w = known_dimensions
                .width
                .unwrap_or(match available_space.width {
                    taffy::AvailableSpace::Definite(w) => w,
                    taffy::AvailableSpace::MinContent => 1.0,
                    taffy::AvailableSpace::MaxContent => 10_000.0,
                })
                .max(1.0);
            let (w, h) = measure_inline_run(runs[run_idx], avail_w, measurer);
            taffy::Size {
                width: known_dimensions.width.unwrap_or(w),
                height: known_dimensions.height.unwrap_or(h),
            }
        },
    );

    let ctx = EmitContext {
        doc,
        styles,
        measurer,
        base_url,
        images,
        frames,
        container_scrolls,
        page_scroll_y,
        frame_depth,
        viewport_w: vw,
    };
    emit_taffy_fragments(
        &tree,
        &taffy_root,
        0.0,
        0.0,
        f32::INFINITY,
        &ctx,
        PaintMeta::default(),
        &mut out,
    );
    out.boxes.sort_by_key(|b| (b.z_index, b.layer_tier));
    out.images.sort_by_key(|i| (i.z_index, i.layer_tier));
    out.texts.sort_by_key(|t| (t.z_index, t.layer_tier));
    out.controls.sort_by_key(|c| (c.z_index, c.layer_tier));
    out.media_boxes.sort_by_key(|m| (m.z_index, m.layer_tier));

    let clamp_bottom = |rect: Rect, clip: Option<Rect>| -> f32 {
        let bottom = rect.y + rect.height;
        match clip {
            Some(c) => bottom.min(c.y + c.height),
            None => bottom,
        }
    };
    let root_h = tree.layout(taffy_root.taffy_id).map(|l| l.size.height).unwrap_or(0.0);
    let max_frag_h = out
        .boxes
        .iter()
        .filter(|b| !b.fixed)
        .map(|b| clamp_bottom(b.rect, b.clip))
        .chain(out.images.iter().filter(|i| !i.fixed).map(|i| clamp_bottom(i.rect, i.clip)))
        .chain(out.controls.iter().filter(|c| !c.fixed).map(|c| clamp_bottom(c.rect, c.clip)))
        .chain(out.media_boxes.iter().filter(|m| !m.fixed).map(|m| clamp_bottom(m.rect, m.clip)))
        .fold(root_h, f32::max);
    out.content_height = if max_frag_h.is_finite() {
        max_frag_h.max(0.0)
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

#[allow(clippy::too_many_arguments)]
fn build_block_node(
    doc: &Document,
    node_id: NodeId,
    styles: &StyleTree,
    inherited_href: Option<&str>,
    base_url: Option<&Url>,
    images: &HashMap<String, Arc<RgbaSprite>>,
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    measurer: &dyn TextMeasurer,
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
            forms,
            media,
            measurer,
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
            forms,
            media,
            measurer,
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
    forms: Option<&FormState>,
    media: Option<&TabMediaState>,
    measurer: &dyn TextMeasurer,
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

                if let Some(ctrl_kind) = classify_control(el) {
                    let atom = build_control_atom(
                        doc,
                        child_id,
                        el,
                        ctrl_kind,
                        child_style,
                        forms,
                        measurer,
                    );
                    if matches!(
                        child_style.display,
                        Display::Block
                            | Display::Flex
                            | Display::Grid
                            | Display::ListItem
                            | Display::Table
                            | Display::TableRow
                            | Display::TableCell
                    ) {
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
                    continue;
                }

                if el.tag == "video" || el.tag == "audio" {
                    let kind = if el.tag == "video" {
                        MediaKind::Video
                    } else {
                        MediaKind::Audio
                    };
                    let snapshot = media
                        .and_then(|m| m.snapshot(child_id))
                        .unwrap_or_else(|| MediaRenderSnapshot {
                            kind,
                            frame: None,
                            playing: false,
                            muted: el.attr("muted").is_some(),
                            position_secs: 0.0,
                            duration_secs: 0.0,
                            status_label: if kind == MediaKind::Video {
                                "Video".to_string()
                            } else {
                                "Audio".to_string()
                            },
                        });
                    let (def_w, def_h) = match kind {
                        MediaKind::Video => {
                            if let Some(frame) = &snapshot.frame {
                                let fw = (frame.width as f32).clamp(160.0, 640.0);
                                let fh = ((frame.height as f32) * (fw / frame.width.max(1) as f32))
                                    + 34.0;
                                (fw, fh.clamp(120.0, 520.0))
                            } else {
                                (320.0, 214.0)
                            }
                        }
                        MediaKind::Audio => (320.0, 38.0),
                    };
                    let (w, h) = resolve_media_box(el, child_style, def_w, def_h);
                    let atom = InlineAtom::Media {
                        node_id: child_id,
                        snapshot,
                        width: w,
                        height: h,
                        style: child_style.clone(),
                    };
                    if matches!(
                        child_style.display,
                        Display::Block
                            | Display::Flex
                            | Display::Grid
                            | Display::ListItem
                            | Display::Table
                            | Display::TableRow
                            | Display::TableCell
                    ) {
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
                    continue;
                }

                if el.tag.eq_ignore_ascii_case("img")
                    || el.tag.eq_ignore_ascii_case("svg")
                    || el.tag.eq_ignore_ascii_case("canvas")
                {
                    if let Some(atom) =
                        build_media_atom(doc, child_id, el, child_style, child_href, base_url, images)
                    {
                        if matches!(
                            child_style.display,
                            Display::Block
                                | Display::Flex
                                | Display::Grid
                                | Display::ListItem
                                | Display::Table
                                | Display::TableRow
                                | Display::TableCell
                        ) {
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
                    Display::Block
                    | Display::Flex
                    | Display::Grid
                    | Display::ListItem
                    | Display::Table
                    | Display::TableRow
                    | Display::TableCell => {
                        flush_inline_buf(block_children, inline_buf);
                        block_children.push(build_block_node(
                            doc,
                            child_id,
                            styles,
                            child_href,
                            base_url,
                            images,
                            forms,
                            media,
                            measurer,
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
                            forms,
                            media,
                            measurer,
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

fn build_control_atom(
    doc: &Document,
    node_id: NodeId,
    el: &ElementData,
    kind: FormControlKind,
    style: &ComputedStyle,
    forms: Option<&FormState>,
    measurer: &dyn TextMeasurer,
) -> InlineAtom {
    let val = forms.and_then(|f| f.controls.get(&node_id));
    let focused = forms.and_then(|f| f.focused) == Some(node_id);
    let checked = val
        .map(|v| v.checked)
        .unwrap_or_else(|| el.attr("checked").is_some());

    let (display_text, is_placeholder) = match kind {
        FormControlKind::Checkbox => (String::new(), false),
        FormControlKind::SubmitButton => {
            let label = val
                .map(|v| v.label.clone())
                .unwrap_or_else(|| {
                    let inner = doc.node_text_preview(node_id, 64);
                    if inner.is_empty() {
                        el.attr("value").unwrap_or("Submit").to_string()
                    } else {
                        inner
                    }
                });
            (label, false)
        }
        FormControlKind::File => {
            let label = val
                .and_then(|v| v.uploaded_file.as_ref().map(|(n, _)| format!("File: {n}")))
                .unwrap_or_else(|| "Choose File...".to_string());
            (label, val.and_then(|v| v.uploaded_file.as_ref()).is_none())
        }
        FormControlKind::Password => {
            let raw = val
                .map(|v| v.text.as_str())
                .unwrap_or_else(|| el.attr("value").unwrap_or(""));
            if raw.is_empty() {
                (el.attr("placeholder").unwrap_or("").to_string(), true)
            } else {
                ("•".repeat(raw.chars().count().min(48)), false)
            }
        }
        FormControlKind::Text | FormControlKind::Textarea => {
            let raw = val
                .map(|v| v.text.as_str())
                .unwrap_or_else(|| el.attr("value").unwrap_or(""));
            if raw.is_empty() {
                let ph = val
                    .map(|v| v.placeholder.as_str())
                    .unwrap_or_else(|| el.attr("placeholder").unwrap_or(""));
                (ph.to_string(), !ph.is_empty())
            } else {
                (raw.to_string(), false)
            }
        }
    };

    let (default_w, default_h) = match kind {
        FormControlKind::Checkbox => (16.0, 16.0),
        FormControlKind::Textarea => (260.0, 68.0),
        FormControlKind::SubmitButton | FormControlKind::File => {
            let tw = measurer.measure(&display_text, 14.0, true, false);
            ((tw + 24.0).clamp(64.0, 320.0), 30.0)
        }
        FormControlKind::Text | FormControlKind::Password => (200.0, 30.0),
    };
    let width = match style.width {
        Length::Px(px) if px > 0.0 => px.clamp(12.0, 1200.0),
        _ => default_w,
    };
    let height = match style.height {
        Length::Px(px) if px > 0.0 => px.clamp(12.0, 600.0),
        _ => default_h,
    };

    InlineAtom::Control {
        node_id,
        kind,
        width,
        height,
        display_text,
        is_placeholder,
        checked,
        focused,
        style: style.clone(),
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

    if el.tag.eq_ignore_ascii_case("canvas") {
        let key = format!("canvas:{node_id}");
        let cw = parse_dim_attr(el.attr("width")).unwrap_or(300.0).clamp(1.0, 1920.0);
        let ch = parse_dim_attr(el.attr("height")).unwrap_or(150.0).clamp(1.0, 1080.0);
        let sprite = if let Some(cached) = images.get(&key) {
            cached.clone()
        } else {
            Arc::new(RgbaSprite {
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 0],
            })
        };
        let (w, h) = resolve_media_box(el, style, cw, ch);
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
        InlineAtom::Image { .. }
        | InlineAtom::Control { .. }
        | InlineAtom::Media { .. }
        | InlineAtom::LineBreak => true,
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

struct TaffyHandle<'a> {
    taffy_id: taffy::NodeId,
    node: &'a LayoutNode,
    children: Vec<TaffyHandle<'a>>,
}

fn to_taffy_dim(len: Length) -> taffy::Dimension {
    match len {
        Length::Auto => taffy::prelude::auto(),
        Length::Px(px) => taffy::prelude::length(px.max(0.0)),
        Length::Percent(pct) => taffy::prelude::percent((pct / 100.0).max(0.0)),
    }
}

fn to_grid_track(track: &GridTrackKind) -> taffy::GridTemplateComponent<String> {
    match *track {
        GridTrackKind::Auto => taffy::prelude::auto(),
        GridTrackKind::Px(px) => taffy::prelude::length(px.max(0.0)),
        GridTrackKind::Percent(pct) => taffy::prelude::percent((pct / 100.0).max(0.0)),
        GridTrackKind::Fr(f) => taffy::prelude::fr(f.max(0.01)),
    }
}

fn to_taffy_inset(len: Length) -> taffy::LengthPercentageAuto {
    match len {
        Length::Auto => taffy::prelude::auto(),
        Length::Px(px) => taffy::prelude::length(px),
        Length::Percent(pct) => taffy::prelude::percent(pct / 100.0),
    }
}

fn to_taffy_style(style: &ComputedStyle, el: Option<&ElementData>) -> taffy::Style {
    let is_hr = el.map(|e| e.tag == "hr").unwrap_or(false);
    let is_iframe = el.map(|e| e.tag == "iframe").unwrap_or(false);
    let (display, override_dir) = match style.display {
        Display::None => (taffy::Display::None, None),
        Display::Flex => (taffy::Display::Flex, None),
        Display::Grid => (taffy::Display::Grid, None),
        Display::Table => (taffy::Display::Flex, Some(taffy::FlexDirection::Column)),
        Display::TableRow => (taffy::Display::Flex, Some(taffy::FlexDirection::Row)),
        Display::Block | Display::ListItem | Display::Inline | Display::TableCell => {
            (taffy::Display::Block, None)
        }
    };
    let box_sizing = match style.box_sizing {
        BoxSizingKind::BorderBox => taffy::BoxSizing::BorderBox,
        BoxSizingKind::ContentBox => taffy::BoxSizing::ContentBox,
    };
    let flex_direction = override_dir.unwrap_or(match style.flex_direction {
        FlexDirectionKind::Row => taffy::FlexDirection::Row,
        FlexDirectionKind::Column => taffy::FlexDirection::Column,
        FlexDirectionKind::RowReverse => taffy::FlexDirection::RowReverse,
        FlexDirectionKind::ColumnReverse => taffy::FlexDirection::ColumnReverse,
    });
    let position = match style.position {
        PositionKind::Static | PositionKind::Relative | PositionKind::Sticky => {
            taffy::Position::Relative
        }
        PositionKind::Absolute | PositionKind::Fixed => taffy::Position::Absolute,
    };
    let inset = if style.position == PositionKind::Static {
        taffy::Rect::auto()
    } else {
        taffy::Rect {
            top: to_taffy_inset(style.top),
            right: to_taffy_inset(style.right),
            bottom: to_taffy_inset(style.bottom),
            left: to_taffy_inset(style.left),
        }
    };
    let justify_content = match style.justify_content {
        JustifyContentKind::FlexStart => Some(taffy::JustifyContent::FlexStart),
        JustifyContentKind::Center => Some(taffy::JustifyContent::Center),
        JustifyContentKind::FlexEnd => Some(taffy::JustifyContent::FlexEnd),
        JustifyContentKind::SpaceBetween => Some(taffy::JustifyContent::SpaceBetween),
        JustifyContentKind::SpaceAround => Some(taffy::JustifyContent::SpaceAround),
        JustifyContentKind::SpaceEvenly => Some(taffy::JustifyContent::SpaceEvenly),
    };
    let align_items = match style.align_items {
        AlignItemsKind::Stretch => Some(taffy::AlignItems::Stretch),
        AlignItemsKind::FlexStart => Some(taffy::AlignItems::FlexStart),
        AlignItemsKind::Center => Some(taffy::AlignItems::Center),
        AlignItemsKind::FlexEnd => Some(taffy::AlignItems::FlexEnd),
    };

    let width = if is_iframe && style.width == Length::Auto {
        let attr_w = el
            .and_then(|e| e.attr("width"))
            .and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(300.0)
            .clamp(40.0, 2000.0);
        taffy::prelude::length(attr_w)
    } else {
        to_taffy_dim(style.width)
    };

    let height = if is_hr && style.height == Length::Auto {
        taffy::prelude::length(1.0_f32)
    } else if is_iframe && style.height == Length::Auto {
        let attr_h = el
            .and_then(|e| e.attr("height"))
            .and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(150.0)
            .clamp(30.0, 2000.0);
        taffy::prelude::length(attr_h)
    } else {
        to_taffy_dim(style.height)
    };

    let (flex_grow, flex_basis) = if style.display == Display::TableCell {
        if matches!(style.width, Length::Auto) {
            (
                if style.flex_grow == 0.0 {
                    1.0
                } else {
                    style.flex_grow
                },
                taffy::prelude::length(0.0_f32),
            )
        } else {
            (style.flex_grow, to_taffy_dim(style.width))
        }
    } else {
        (style.flex_grow, to_taffy_dim(style.flex_basis))
    };

    taffy::Style {
        display,
        position,
        inset,
        box_sizing,
        size: taffy::Size { width, height },
        max_size: taffy::Size {
            width: to_taffy_dim(style.max_width),
            height: taffy::prelude::auto(),
        },
        margin: taffy::Rect {
            top: taffy::prelude::length(style.margin.top),
            bottom: taffy::prelude::length(style.margin.bottom),
            left: if style.margin_auto_left {
                taffy::prelude::auto()
            } else {
                taffy::prelude::length(style.margin.left)
            },
            right: if style.margin_auto_right {
                taffy::prelude::auto()
            } else {
                taffy::prelude::length(style.margin.right)
            },
        },
        padding: taffy::Rect {
            top: taffy::prelude::length(style.padding.top),
            bottom: taffy::prelude::length(style.padding.bottom),
            left: taffy::prelude::length(style.padding.left),
            right: taffy::prelude::length(style.padding.right),
        },
        border: taffy::Rect {
            top: taffy::prelude::length(style.border_width.top),
            bottom: taffy::prelude::length(style.border_width.bottom),
            left: taffy::prelude::length(style.border_width.left),
            right: taffy::prelude::length(style.border_width.right),
        },
        flex_direction,
        flex_wrap: if style.flex_wrap {
            taffy::FlexWrap::Wrap
        } else {
            taffy::FlexWrap::NoWrap
        },
        justify_content,
        align_items,
        flex_grow,
        flex_shrink: style.flex_shrink,
        flex_basis,
        gap: taffy::Size {
            width: taffy::prelude::length(style.column_gap),
            height: taffy::prelude::length(style.row_gap),
        },
        grid_template_columns: style.grid_template_columns.iter().map(to_grid_track).collect(),
        grid_template_rows: style.grid_template_rows.iter().map(to_grid_track).collect(),
        ..Default::default()
    }
}

#[derive(Debug, Clone, Copy)]
struct PaintMeta {
    z_index: i32,
    fixed: bool,
    layer_tier: u8,
    clip: Option<Rect>,
    opacity: f32,
}

impl Default for PaintMeta {
    fn default() -> Self {
        Self {
            z_index: 0,
            fixed: false,
            layer_tier: 0,
            clip: None,
            opacity: 1.0,
        }
    }
}

struct EmitContext<'a> {
    doc: &'a Document,
    styles: &'a StyleTree,
    measurer: &'a dyn TextMeasurer,
    base_url: Option<&'a Url>,
    images: &'a HashMap<String, Arc<RgbaSprite>>,
    frames: &'a HashMap<String, EmbeddedFrame>,
    container_scrolls: &'a HashMap<NodeId, f32>,
    page_scroll_y: f32,
    frame_depth: usize,
    viewport_w: f32,
}

fn intersect_rect(a: Rect, b: Rect) -> Rect {
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = (a.x + a.width).min(b.x + b.width);
    let y2 = (a.y + a.height).min(b.y + b.height);
    Rect {
        x: x1,
        y: y1,
        width: (x2 - x1).max(0.0),
        height: (y2 - y1).max(0.0),
    }
}

fn merge_clip(existing: Option<Rect>, clip: Rect) -> Option<Rect> {
    Some(match existing {
        Some(prev) => intersect_rect(prev, clip),
        None => clip,
    })
}

fn build_taffy_tree<'a>(
    tree: &mut taffy::TaffyTree<usize>,
    node: &'a LayoutNode,
    doc: &Document,
    styles: &StyleTree,
    runs: &mut Vec<&'a [InlineAtom]>,
) -> Option<TaffyHandle<'a>> {
    match &node.kind {
        BoxKind::Block(dom_id) => {
            let style = styles.get(*dom_id);
            let el = match &doc.nodes[*dom_id].data {
                NodeData::Element(e) => Some(e),
                _ => None,
            };
            let is_leaf_tag = el.map(|e| e.tag == "hr" || e.tag == "iframe").unwrap_or(false);
            let t_style = to_taffy_style(style, el);
            let mut child_handles = Vec::with_capacity(node.children.len());
            let mut child_ids = Vec::with_capacity(node.children.len());
            if !is_leaf_tag {
                for ch in &node.children {
                    if let Some(h) = build_taffy_tree(tree, ch, doc, styles, runs) {
                        child_ids.push(h.taffy_id);
                        child_handles.push(h);
                    }
                }
            }
            let taffy_id = tree.new_with_children(t_style, &child_ids).ok()?;
            Some(TaffyHandle {
                taffy_id,
                node,
                children: child_handles,
            })
        }
        BoxKind::AnonymousBlock => {
            let mut child_handles = Vec::with_capacity(node.children.len());
            let mut child_ids = Vec::with_capacity(node.children.len());
            for ch in &node.children {
                if let Some(h) = build_taffy_tree(tree, ch, doc, styles, runs) {
                    child_ids.push(h.taffy_id);
                    child_handles.push(h);
                }
            }
            let taffy_id = tree
                .new_with_children(
                    taffy::Style {
                        display: taffy::Display::Block,
                        box_sizing: taffy::BoxSizing::ContentBox,
                        ..Default::default()
                    },
                    &child_ids,
                )
                .ok()?;
            Some(TaffyHandle {
                taffy_id,
                node,
                children: child_handles,
            })
        }
        BoxKind::InlineRun(atoms) => {
            let run_idx = runs.len();
            runs.push(atoms.as_slice());
            let taffy_id = tree
                .new_leaf_with_context(
                    taffy::Style {
                        box_sizing: taffy::BoxSizing::ContentBox,
                        ..Default::default()
                    },
                    run_idx,
                )
                .ok()?;
            Some(TaffyHandle {
                taffy_id,
                node,
                children: Vec::new(),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_taffy_fragments(
    tree: &taffy::TaffyTree<usize>,
    handle: &TaffyHandle<'_>,
    parent_x: f32,
    parent_y: f32,
    parent_bottom: f32,
    ctx: &EmitContext<'_>,
    parent_meta: PaintMeta,
    out: &mut LayoutOutput,
) {
    let Ok(layout) = tree.layout(handle.taffy_id) else {
        return;
    };
    let mut abs_x = parent_x + layout.location.x;
    let mut abs_y = parent_y + layout.location.y;

    match &handle.node.kind {
        BoxKind::Block(dom_id) => {
            let style = ctx.styles.get(*dom_id);
            if style.position == PositionKind::Fixed {
                match style.left {
                    Length::Px(px) => abs_x = px,
                    Length::Percent(pct) => abs_x = ctx.viewport_w * (pct / 100.0),
                    Length::Auto => match style.right {
                        Length::Px(rx) => abs_x = (ctx.viewport_w - layout.size.width - rx).max(0.0),
                        Length::Percent(pct) => {
                            let rx = ctx.viewport_w * (pct / 100.0);
                            abs_x = (ctx.viewport_w - layout.size.width - rx).max(0.0);
                        }
                        Length::Auto => {}
                    },
                }
                if let Length::Px(py) = style.top {
                    abs_y = py;
                }
            } else if style.position == PositionKind::Sticky {
                if let Length::Px(top_px) = style.top {
                    let stuck_y = ctx.page_scroll_y + top_px;
                    if stuck_y > abs_y {
                        let max_y = (parent_bottom - layout.size.height).max(abs_y);
                        abs_y = stuck_y.min(max_y);
                    }
                }
            }
            abs_x += style.transform_offset.0;
            abs_y += style.transform_offset.1;
            let el_opt = match &ctx.doc.nodes[*dom_id].data {
                NodeData::Element(el) => Some(el),
                _ => None,
            };
            let is_positioned = style.position != PositionKind::Static;
            let box_rect = Rect {
                x: abs_x,
                y: abs_y,
                width: layout.size.width,
                height: layout.size.height,
            };
            let child_clip = if style.overflow_hidden && style.display != Display::None {
                merge_clip(parent_meta.clip, box_rect)
            } else {
                parent_meta.clip
            };
            let eff_opacity = (parent_meta.opacity * style.opacity).clamp(0.0, 1.0);
            let meta = PaintMeta {
                z_index: if is_positioned || style.z_index != 0 {
                    style.z_index
                } else {
                    parent_meta.z_index
                },
                fixed: parent_meta.fixed || style.position == PositionKind::Fixed,
                layer_tier: if is_positioned {
                    parent_meta.layer_tier.saturating_add(1).min(200)
                } else {
                    parent_meta.layer_tier
                },
                clip: child_clip,
                opacity: eff_opacity,
            };
            let is_body = el_opt.map(|el| el.tag == "body").unwrap_or(false);
            if style.display != Display::None {
                out.boxes.push(BoxFragment {
                    node_id: *dom_id,
                    rect: box_rect,
                    background: if is_body {
                        Color::TRANSPARENT
                    } else {
                        style.background_color
                    },
                    background_gradient: if is_body {
                        None
                    } else {
                        style.background_gradient
                    },
                    border_color: style.border_color,
                    border_width: style.border_width,
                    border_radius: style.border_radius,
                    box_shadow: style.box_shadow,
                    opacity: eff_opacity,
                    z_index: meta.z_index,
                    fixed: meta.fixed,
                    clip: parent_meta.clip,
                    layer_tier: meta.layer_tier,
                });
            }
            if ctx.frame_depth == 0 {
                if let Some(el) = el_opt {
                    if el.tag == "iframe" {
                        let inner = Rect {
                            x: abs_x + style.border_width.left + style.padding.left,
                            y: abs_y + style.border_width.top + style.padding.top,
                            width: (layout.size.width
                                - style.border_width.left
                                - style.border_width.right
                                - style.padding.left
                                - style.padding.right)
                                .max(1.0),
                            height: (layout.size.height
                                - style.border_width.top
                                - style.border_width.bottom
                                - style.padding.top
                                - style.padding.bottom)
                                .max(1.0),
                        };
                        emit_iframe_sublayout(el, inner, ctx, meta, out);
                        return;
                    }
                }
            }
            let scroll_offset_y = if style.overflow_scroll && style.display != Display::None {
                let child_content_h = handle
                    .children
                    .iter()
                    .filter_map(|c| tree.layout(c.taffy_id).ok())
                    .map(|cl| cl.location.y + cl.size.height.max(cl.content_size.height))
                    .fold(layout.content_size.height, f32::max);
                let max_scroll_y = (child_content_h - layout.size.height).max(0.0);
                let sy = ctx
                    .container_scrolls
                    .get(dom_id)
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, max_scroll_y);
                if max_scroll_y > 0.5 {
                    out.scroll_containers.push(ScrollContainerHitbox {
                        node_id: *dom_id,
                        rect: box_rect,
                        max_scroll_y,
                        scroll_y: sy,
                        fixed: meta.fixed,
                        clip: parent_meta.clip,
                    });
                }
                sy
            } else {
                0.0
            };
            let next_bottom = if layout.size.height > 1.0 && !is_body {
                abs_y + layout.size.height - style.padding.bottom - style.border_width.bottom
            } else {
                f32::INFINITY
            };
            for ch in &handle.children {
                emit_taffy_fragments(
                    tree,
                    ch,
                    abs_x,
                    abs_y - scroll_offset_y,
                    next_bottom,
                    ctx,
                    meta,
                    out,
                );
            }
        }
        BoxKind::AnonymousBlock => {
            for ch in &handle.children {
                emit_taffy_fragments(tree, ch, abs_x, abs_y, parent_bottom, ctx, parent_meta, out);
            }
        }
        BoxKind::InlineRun(atoms) => {
            run_inline_pass(
                atoms,
                abs_x,
                abs_y,
                layout.size.width.max(1.0),
                ctx.measurer,
                parent_meta,
                Some(out),
            );
        }
    }
}

fn emit_iframe_sublayout(
    el: &ElementData,
    inner: Rect,
    ctx: &EmitContext<'_>,
    meta: PaintMeta,
    out: &mut LayoutOutput,
) {
    let Some(src) = el.attr("src").map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let resolved = ctx
        .base_url
        .and_then(|b| b.join(src).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| src.to_string());
    let Some(frame) = ctx.frames.get(&resolved) else {
        return;
    };

    let empty_scrolls = HashMap::new();
    let child_out = layout_document_inner(
        &frame.doc,
        &frame.styles,
        inner.width.max(120.0),
        ctx.measurer,
        frame.base_url.as_ref(),
        ctx.images,
        None,
        None,
        &HashMap::new(),
        &empty_scrolls,
        0.0,
        ctx.frame_depth + 1,
    );

    let frame_tier = meta.layer_tier.saturating_add(1).min(200);
    out.boxes.push(BoxFragment {
        node_id: 0,
        rect: inner,
        background: child_out.page_bg,
        background_gradient: None,
        border_color: Color::TRANSPARENT,
        border_width: Edges::default(),
        border_radius: 0.0,
        box_shadow: None,
        opacity: 1.0,
        z_index: meta.z_index,
        fixed: meta.fixed,
        clip: Some(inner),
        layer_tier: frame_tier,
    });

    for mut b in child_out.boxes {
        b.rect.x += inner.x;
        b.rect.y += inner.y;
        b.z_index += meta.z_index;
        b.fixed = meta.fixed;
        b.layer_tier = frame_tier.saturating_add(b.layer_tier).min(200);
        b.clip = merge_clip(
            b.clip.map(|c| Rect {
                x: c.x + inner.x,
                y: c.y + inner.y,
                width: c.width,
                height: c.height,
            }),
            inner,
        );
        out.boxes.push(b);
    }
    for mut img in child_out.images {
        img.rect.x += inner.x;
        img.rect.y += inner.y;
        img.z_index += meta.z_index;
        img.fixed = meta.fixed;
        img.layer_tier = frame_tier.saturating_add(img.layer_tier).min(200);
        img.clip = merge_clip(
            img.clip.map(|c| Rect {
                x: c.x + inner.x,
                y: c.y + inner.y,
                width: c.width,
                height: c.height,
            }),
            inner,
        );
        out.images.push(img);
    }
    for mut ctrl in child_out.controls {
        ctrl.rect.x += inner.x;
        ctrl.rect.y += inner.y;
        ctrl.z_index += meta.z_index;
        ctrl.fixed = meta.fixed;
        ctrl.layer_tier = frame_tier.saturating_add(ctrl.layer_tier).min(200);
        ctrl.clip = merge_clip(
            ctrl.clip.map(|c| Rect {
                x: c.x + inner.x,
                y: c.y + inner.y,
                width: c.width,
                height: c.height,
            }),
            inner,
        );
        out.controls.push(ctrl);
    }
    for mut m in child_out.media_boxes {
        m.rect.x += inner.x;
        m.rect.y += inner.y;
        m.z_index += meta.z_index;
        m.fixed = meta.fixed;
        m.layer_tier = frame_tier.saturating_add(m.layer_tier).min(200);
        m.clip = merge_clip(
            m.clip.map(|c| Rect {
                x: c.x + inner.x,
                y: c.y + inner.y,
                width: c.width,
                height: c.height,
            }),
            inner,
        );
        out.media_boxes.push(m);
    }
    for mut txt in child_out.texts {
        txt.x += inner.x;
        txt.y += inner.y;
        txt.z_index += meta.z_index;
        txt.fixed = meta.fixed;
        txt.layer_tier = frame_tier.saturating_add(txt.layer_tier).min(200);
        txt.clip = merge_clip(
            txt.clip.map(|c| Rect {
                x: c.x + inner.x,
                y: c.y + inner.y,
                width: c.width,
                height: c.height,
            }),
            inner,
        );
        out.texts.push(txt);
    }
    for mut link in child_out.links {
        // Resolve link strictly against iframe base URL and allow only http/https schemes.
        let safe_href = frame
            .base_url
            .as_ref()
            .and_then(|b| b.join(link.href.trim()).ok())
            .filter(|u| u.scheme() == "https" || u.scheme() == "http");
        let Some(resolved_href) = safe_href else {
            continue;
        };
        link.href = resolved_href.to_string();
        link.rect.x += inner.x;
        link.rect.y += inner.y;
        link.z_index += meta.z_index;
        link.fixed = meta.fixed;
        let clipped = intersect_rect(link.rect, inner);
        if clipped.width > 0.0 && clipped.height > 0.0 {
            link.rect = clipped;
            out.links.push(link);
        }
    }
}

pub(crate) fn collect_paint_z_layers(layout: &LayoutOutput) -> Vec<(i32, u8)> {
    let mut set = BTreeSet::new();
    for b in &layout.boxes {
        set.insert((b.z_index, b.layer_tier));
    }
    for i in &layout.images {
        set.insert((i.z_index, i.layer_tier));
    }
    for c in &layout.controls {
        set.insert((c.z_index, c.layer_tier));
    }
    for m in &layout.media_boxes {
        set.insert((m.z_index, m.layer_tier));
    }
    for t in &layout.texts {
        set.insert((t.z_index, t.layer_tier));
    }
    if set.is_empty() {
        set.insert((0, 0));
    }
    set.into_iter().collect()
}

#[allow(clippy::large_enum_variant)]
enum PendingKind {
    Word {
        text: String,
        style: ComputedStyle,
    },
    Image {
        sprite: Arc<RgbaSprite>,
        draw_h: f32,
    },
    Control {
        node_id: NodeId,
        kind: FormControlKind,
        draw_h: f32,
        display_text: String,
        is_placeholder: bool,
        checked: bool,
        focused: bool,
    },
    Media {
        node_id: NodeId,
        snapshot: MediaRenderSnapshot,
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

fn measure_inline_run(
    atoms: &[InlineAtom],
    max_width: f32,
    measurer: &dyn TextMeasurer,
) -> (f32, f32) {
    run_inline_pass(atoms, 0.0, 0.0, max_width, measurer, PaintMeta::default(), None)
}

fn run_inline_pass(
    atoms: &[InlineAtom],
    origin_x: f32,
    origin_y: f32,
    max_width: f32,
    measurer: &dyn TextMeasurer,
    meta: PaintMeta,
    mut out: Option<&mut LayoutOutput>,
) -> (f32, f32) {
    let mut y = origin_y;
    let mut line_x = 0.0f32;
    let mut line_h = 0.0f32;
    let mut max_seen_w = 0.0f32;
    let mut line_align = TextAlign::Left;
    let mut line_items: Vec<PendingLineAtom> = Vec::new();

    let commit_line = |line_items: &mut Vec<PendingLineAtom>,
                       line_w: f32,
                       line_h: f32,
                       align: TextAlign,
                       y_pos: f32,
                       out: &mut Option<&mut LayoutOutput>| {
        if line_items.is_empty() {
            return;
        }
        let Some(out) = out.as_deref_mut() else {
            line_items.clear();
            return;
        };
        let align_offset = match align {
            TextAlign::Left => 0.0,
            TextAlign::Center => ((max_width - line_w) * 0.5).max(0.0),
            TextAlign::Right => (max_width - line_w).max(0.0),
        };
        for item in line_items.drain(..) {
            let x = origin_x + align_offset + item.x_rel;
            if let Some(href) = item.href {
                let raw_rect = Rect {
                    x,
                    y: y_pos,
                    width: item.width,
                    height: line_h,
                };
                let link_rect = match meta.clip {
                    Some(c) => intersect_rect(raw_rect, c),
                    None => raw_rect,
                };
                if link_rect.width > 0.0 && link_rect.height > 0.0 {
                    out.links.push(LinkHitbox {
                        rect: link_rect,
                        href,
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                    });
                }
            }
            match item.kind {
                PendingKind::Word { text, style } => {
                    let text_y = y_pos + ((line_h - item.height) * 0.5).max(0.0);
                    let scaled_color = Color::rgba(
                        style.color.r,
                        style.color.g,
                        style.color.b,
                        ((style.color.a as f32) * meta.opacity).round() as u8,
                    );
                    out.texts.push(TextFragment {
                        x,
                        y: text_y,
                        width: item.width,
                        text,
                        color: scaled_color,
                        font_size: style.font_size,
                        bold: style.bold,
                        underline: style.underline,
                        mono: style.font_family == FontFamilyKind::Monospace,
                        custom_font: style.custom_font.clone(),
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                        layer_tier: meta.layer_tier,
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
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                        layer_tier: meta.layer_tier,
                    });
                }
                PendingKind::Control {
                    node_id,
                    kind,
                    draw_h,
                    display_text,
                    is_placeholder,
                    checked,
                    focused,
                } => {
                    let ctrl_y = y_pos + ((line_h - draw_h) * 0.5).max(0.0);
                    let rect = Rect {
                        x,
                        y: ctrl_y,
                        width: item.width,
                        height: draw_h,
                    };
                    out.control_hits.push(ControlHitbox {
                        rect,
                        node_id,
                        kind,
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                    });
                    out.controls.push(ControlFragment {
                        rect,
                        kind,
                        display_text,
                        is_placeholder,
                        checked,
                        focused,
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                        layer_tier: meta.layer_tier,
                    });
                }
                PendingKind::Media {
                    node_id,
                    snapshot,
                    draw_h,
                } => {
                    let media_y = y_pos + (line_h - draw_h).max(0.0);
                    let rect = Rect {
                        x,
                        y: media_y,
                        width: item.width,
                        height: draw_h,
                    };
                    let (_bar, play_rect, seek_rect, mute_rect) = media_control_rects(rect);
                    out.media_hits.push(MediaHitbox {
                        node_id,
                        rect,
                        play_rect,
                        seek_rect,
                        mute_rect,
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                    });
                    out.media_boxes.push(MediaFragment {
                        rect,
                        snapshot,
                        z_index: meta.z_index,
                        fixed: meta.fixed,
                        clip: meta.clip,
                        layer_tier: meta.layer_tier,
                    });
                }
            }
        }
    };

    for atom in atoms {
        match atom {
            InlineAtom::LineBreak => {
                max_seen_w = max_seen_w.max(line_x);
                let lh = if line_h > 0.0 { line_h } else { 20.0 };
                commit_line(&mut line_items, line_x, lh, line_align, y, &mut out);
                y += lh;
                line_x = 0.0;
                line_h = 0.0;
            }
            InlineAtom::Control {
                node_id,
                kind,
                width,
                height,
                display_text,
                is_placeholder,
                checked,
                focused,
                style,
            } => {
                let draw_w = width.min(max_width.max(*width));
                let draw_h = *height;
                if !line_items.is_empty() && line_x + draw_w > max_width {
                    max_seen_w = max_seen_w.max(line_x);
                    commit_line(&mut line_items, line_x, line_h, line_align, y, &mut out);
                    y += line_h;
                    line_x = 0.0;
                    line_h = 0.0;
                } else if !line_items.is_empty() {
                    line_x += 6.0;
                }
                line_align = style.text_align;
                line_h = line_h.max(draw_h + 6.0);
                line_items.push(PendingLineAtom {
                    x_rel: line_x,
                    width: draw_w,
                    height: draw_h,
                    kind: PendingKind::Control {
                        node_id: *node_id,
                        kind: *kind,
                        draw_h,
                        display_text: display_text.clone(),
                        is_placeholder: *is_placeholder,
                        checked: *checked,
                        focused: *focused,
                    },
                    href: None,
                });
                line_x += draw_w;
            }
            InlineAtom::Media {
                node_id,
                snapshot,
                width,
                height,
                style,
            } => {
                let mut draw_w = *width;
                let mut draw_h = *height;
                if draw_w > max_width && draw_w > 0.0 {
                    let scale = (max_width / draw_w).max(0.1);
                    draw_w *= scale;
                    draw_h *= scale;
                }
                if !line_items.is_empty() && line_x + draw_w > max_width {
                    max_seen_w = max_seen_w.max(line_x);
                    commit_line(&mut line_items, line_x, line_h, line_align, y, &mut out);
                    y += line_h;
                    line_x = 0.0;
                    line_h = 0.0;
                } else if !line_items.is_empty() {
                    line_x += 4.0;
                }
                line_align = style.text_align;
                line_h = line_h.max(draw_h + 6.0);
                line_items.push(PendingLineAtom {
                    x_rel: line_x,
                    width: draw_w,
                    height: draw_h,
                    kind: PendingKind::Media {
                        node_id: *node_id,
                        snapshot: snapshot.clone(),
                        draw_h,
                    },
                    href: None,
                });
                line_x += draw_w;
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
                    max_seen_w = max_seen_w.max(line_x);
                    commit_line(&mut line_items, line_x, line_h, line_align, y, &mut out);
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
                let cf = style.custom_font.as_deref();
                let space_w = if *leading_space && !line_items.is_empty() {
                    measurer.measure_family(" ", style.font_size, style.bold, mono, cf)
                } else {
                    0.0
                };
                let word_w = measurer.measure_family(text, style.font_size, style.bold, mono, cf);
                let item_lh = style.font_size * style.line_height_factor;

                if !line_items.is_empty() && line_x + space_w + word_w > max_width {
                    max_seen_w = max_seen_w.max(line_x);
                    commit_line(&mut line_items, line_x, line_h, line_align, y, &mut out);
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
        max_seen_w = max_seen_w.max(line_x);
        commit_line(&mut line_items, line_x, line_h, line_align, y, &mut out);
        y += line_h;
    }

    (max_seen_w.max(line_x), (y - origin_y).max(0.0))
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

    #[test]
    fn lays_out_flexbox_row_and_css_grid_tracks() {
        let html = r#"
            <html><head><style>
                body { margin: 0; }
                .row { display: flex; gap: 20px; }
                .col { flex: 1; }
                .grid { display: grid; grid-template-columns: repeat(2, 1fr); gap: 10px; }
                .cell { height: 40px; }
            </style></head><body>
                <div class="row">
                    <div id="f1" class="col">One</div>
                    <div id="f2" class="col">Two</div>
                </div>
                <div class="grid">
                    <div id="g1" class="cell">A</div>
                    <div id="g2" class="cell">B</div>
                </div>
            </body></html>
        "#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let layout = layout_document(&doc, &styles, 620.0, &FixedMeasurer);

        let f_boxes: Vec<&BoxFragment> = layout
            .boxes
            .iter()
            .filter(|b| (b.rect.width - 300.0).abs() < 1.5 && b.rect.height < 40.0)
            .collect();
        assert_eq!(f_boxes.len(), 2);
        assert!(f_boxes[1].rect.x > f_boxes[0].rect.x + 310.0);

        let g_boxes: Vec<&BoxFragment> = layout
            .boxes
            .iter()
            .filter(|b| (b.rect.height - 40.0).abs() < 1.0 && (b.rect.width - 305.0).abs() < 1.5)
            .collect();
        assert_eq!(g_boxes.len(), 2);
        assert!((g_boxes[0].rect.y - g_boxes[1].rect.y).abs() < 1.0);
        assert!(g_boxes[1].rect.x > g_boxes[0].rect.x + 310.0);
    }

    #[test]
    fn lays_out_position_z_index_table_and_clipped_iframe() {
        let html = r#"
            <html><head><style>
                body { margin: 0; }
                .back { position: relative; z-index: 1; height: 40px; background-color: #111111; }
                .front { position: fixed; top: 0; left: 0; width: 120px; height: 30px; z-index: 10; background-color: #222222; }
            </style></head><body>
                <div class="front">Sticky</div>
                <div class="back">Back</div>
                <table>
                    <tr><td id="c1">A</td><td id="c2">B</td></tr>
                </table>
                <iframe src="https://example.com/embed.html" width="180" height="90"></iframe>
            </body></html>
        "#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let base = Url::parse("https://example.com/").unwrap();
        let iframe_doc = parse_html(r#"<html><body><p>Inside</p><iframe src="https://example.com/nested"></iframe></body></html>"#);
        let iframe_styles = compute_styles(&iframe_doc, &[]);
        let mut frames = HashMap::new();
        frames.insert(
            "https://example.com/embed.html".to_string(),
            EmbeddedFrame {
                doc: iframe_doc,
                styles: iframe_styles,
                base_url: Some(Url::parse("https://example.com/embed.html").unwrap()),
            },
        );
        let layout = layout_document_with_frames(
            &doc,
            &styles,
            600.0,
            &FixedMeasurer,
            Some(&base),
            &HashMap::new(),
            None,
            None,
            &frames,
        );
        let front_idx = layout.boxes.iter().position(|b| b.z_index == 10).unwrap();
        let back_idx = layout.boxes.iter().position(|b| b.z_index == 1).unwrap();
        assert!(front_idx > back_idx);
        assert!(layout.boxes[front_idx].fixed);

        let cells: Vec<&BoxFragment> = layout
            .boxes
            .iter()
            .filter(|b| {
                matches!(&doc.nodes[b.node_id].data, NodeData::Element(e) if e.tag == "td")
            })
            .collect();
        assert_eq!(cells.len(), 2);
        assert!(cells[1].rect.x > cells[0].rect.x);
        assert!((cells[0].rect.y - cells[1].rect.y).abs() < 1.0);

        let iframe_txt = layout.texts.iter().find(|t| t.text == "Inside").unwrap();
        let clip = iframe_txt.clip.expect("iframe text clipped");
        assert!((clip.width - 178.0).abs() < 1.0);
        // Fixed navbar remains clickable while viewport is scrolled
        assert!(layout.hit_test_viewport(20.0, 10.0, 500.0).is_none());
    }

    #[test]
    fn iframe_sanitizes_unsafe_links_and_aligns_table_columns() {
        let html = r#"
            <html><body>
                <table>
                    <tr><td>Short</td><td>MuchLongerHeaderText</td></tr>
                    <tr><td>A</td><td>B</td></tr>
                </table>
                <iframe src="https://example.com/frame.html" width="240" height="80"></iframe>
            </body></html>
        "#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let base = Url::parse("https://example.com/").unwrap();
        let iframe_doc = parse_html(
            r#"<html><body><a href="/sub">Ok</a> <a href="file:///etc/passwd">Evil</a></body></html>"#,
        );
        let iframe_styles = compute_styles(&iframe_doc, &[]);
        let mut frames = HashMap::new();
        frames.insert(
            "https://example.com/frame.html".to_string(),
            EmbeddedFrame {
                doc: iframe_doc,
                styles: iframe_styles,
                base_url: Some(Url::parse("https://example.com/frame.html").unwrap()),
            },
        );
        let layout = layout_document_with_frames(
            &doc,
            &styles,
            600.0,
            &FixedMeasurer,
            Some(&base),
            &HashMap::new(),
            None,
            None,
            &frames,
        );
        let cells: Vec<&BoxFragment> = layout
            .boxes
            .iter()
            .filter(|b| matches!(&doc.nodes[b.node_id].data, NodeData::Element(e) if e.tag == "td"))
            .collect();
        assert_eq!(cells.len(), 4);
        assert!((cells[0].rect.x - cells[2].rect.x).abs() < 1.0);
        assert!((cells[1].rect.x - cells[3].rect.x).abs() < 1.0);
        assert!(layout.links.iter().any(|l| l.href == "https://example.com/sub"));
        assert!(!layout.links.iter().any(|l| l.href.starts_with("file:")));
    }

    #[test]
    fn overflow_scroll_container_offsets_children_and_propagates_opacity() {
        let html = r#"<html><body>
            <div id="scroller" style="height: 80px; overflow: auto; opacity: 0.5;">
                <p>LineOne</p><p>LineTwo</p><p>LineThree</p><p>LineFour</p><p>LineFive</p>
            </div>
        </body></html>"#;
        let doc = parse_html(html);
        let scroller_id = doc.find_by_id("scroller").unwrap();
        let styles = compute_styles(&doc, &[]);
        let mut scrolls = HashMap::new();
        let lo0 = layout_document_with_scrolls(
            &doc,
            &styles,
            400.0,
            &FixedMeasurer,
            None,
            &HashMap::new(),
            None,
            None,
            &HashMap::new(),
            &scrolls,
        );
        assert_eq!(lo0.scroll_containers.len(), 1);
        assert!(lo0.scroll_containers[0].max_scroll_y > 0.0);
        let y0 = lo0.texts.iter().find(|t| t.text == "LineOne").unwrap().y;
        assert!(lo0.texts.iter().all(|t| t.color.a <= 130));

        scrolls.insert(scroller_id, 20.0);
        let lo1 = layout_document_with_scrolls(
            &doc,
            &styles,
            400.0,
            &FixedMeasurer,
            None,
            &HashMap::new(),
            None,
            None,
            &HashMap::new(),
            &scrolls,
        );
        let y1 = lo1.texts.iter().find(|t| t.text == "LineOne").unwrap().y;
        assert!((y0 - y1 - 20.0).abs() < 0.5);
    }
}
