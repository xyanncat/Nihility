use crate::dom::{Document, ElementData, NodeData, NodeId, MAX_DOM_DEPTH};
use std::collections::HashMap;
use std::sync::Arc;

const MAX_CSS_BYTES: usize = 2 * 1024 * 1024;
const MAX_CSS_RULES: usize = 4096;
const MAX_MEDIA_DEPTH: usize = 4;
const MAX_VARS_PER_NODE: usize = 64;
const MAX_VAR_VALUE_BYTES: usize = 512;
const MAX_VAR_DEPTH: usize = 8;
const MAX_VAR_EXPANDED_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StyleViewport {
    pub width: f32,
    pub height: f32,
    pub dark_scheme: bool,
}

impl Default for StyleViewport {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            dark_scheme: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const TRANSPARENT: Self = Self { r: 0, g: 0, b: 0, a: 0 };
    pub const BLACK: Self = Self { r: 17, g: 17, b: 17, a: 255 };
    pub const WHITE: Self = Self { r: 255, g: 255, b: 255, a: 255 };

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_u32_rgb(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Display {
    Block,
    Flex,
    Grid,
    Table,
    TableRow,
    TableCell,
    Inline,
    ListItem,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionKind {
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxSizingKind {
    ContentBox,
    BorderBox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlexDirectionKind {
    Row,
    Column,
    RowReverse,
    ColumnReverse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyContentKind {
    FlexStart,
    Center,
    FlexEnd,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignItemsKind {
    Stretch,
    FlexStart,
    Center,
    FlexEnd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridTrackKind {
    Auto,
    Px(f32),
    Percent(f32),
    Fr(f32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Length {
    Auto,
    Px(f32),
    Percent(f32),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontFamilyKind {
    Sans,
    Serif,
    Monospace,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub color: Color,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinearGradient {
    pub top: Color,
    pub bottom: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CssKeyframeSpec {
    pub opacity_from: Option<f32>,
    pub opacity_to: Option<f32>,
    pub tx_from: f32,
    pub ty_from: f32,
    pub tx_to: f32,
    pub ty_to: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CssAnimation {
    pub name: String,
    pub duration_ms: u32,
    pub loop_infinite: bool,
}

#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: Display,
    pub position: PositionKind,
    pub top: Length,
    pub right: Length,
    pub bottom: Length,
    pub left: Length,
    pub z_index: i32,
    pub box_sizing: BoxSizingKind,
    pub color: Color,
    pub background_color: Color,
    pub background_gradient: Option<LinearGradient>,
    pub border_color: Color,
    pub border_width: Edges,
    pub border_radius: f32,
    pub box_shadow: Option<BoxShadow>,
    pub opacity: f32,
    pub overflow_hidden: bool,
    pub overflow_scroll: bool,
    pub transform_offset: (f32, f32),
    pub custom_font: Option<String>,
    pub animation: Option<CssAnimation>,
    pub margin: Edges,
    pub margin_auto_left: bool,
    pub margin_auto_right: bool,
    pub padding: Edges,
    pub width: Length,
    pub max_width: Length,
    pub height: Length,
    pub flex_direction: FlexDirectionKind,
    pub flex_wrap: bool,
    pub justify_content: JustifyContentKind,
    pub align_items: AlignItemsKind,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    pub row_gap: f32,
    pub column_gap: f32,
    pub grid_template_columns: Vec<GridTrackKind>,
    pub grid_template_rows: Vec<GridTrackKind>,
    pub font_size: f32,
    pub line_height_factor: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub font_family: FontFamilyKind,
    pub text_align: TextAlign,
    pub preformatted: bool,
    pub vars: Option<Arc<HashMap<String, String>>>,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            position: PositionKind::Static,
            top: Length::Auto,
            right: Length::Auto,
            bottom: Length::Auto,
            left: Length::Auto,
            z_index: 0,
            box_sizing: BoxSizingKind::ContentBox,
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            background_gradient: None,
            border_color: Color::TRANSPARENT,
            border_width: Edges::default(),
            border_radius: 0.0,
            box_shadow: None,
            opacity: 1.0,
            overflow_hidden: false,
            overflow_scroll: false,
            transform_offset: (0.0, 0.0),
            custom_font: None,
            animation: None,
            margin: Edges::default(),
            margin_auto_left: false,
            margin_auto_right: false,
            padding: Edges::default(),
            width: Length::Auto,
            max_width: Length::Auto,
            height: Length::Auto,
            flex_direction: FlexDirectionKind::Row,
            flex_wrap: false,
            justify_content: JustifyContentKind::FlexStart,
            align_items: AlignItemsKind::Stretch,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            row_gap: 0.0,
            column_gap: 0.0,
            grid_template_columns: Vec::new(),
            grid_template_rows: Vec::new(),
            font_size: 16.0,
            line_height_factor: 1.45,
            bold: false,
            italic: false,
            underline: false,
            font_family: FontFamilyKind::Sans,
            text_align: TextAlign::Left,
            preformatted: false,
            vars: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SimpleSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    pseudo_disabled: bool,
}

#[derive(Debug, Clone)]
struct Selector {
    /// Ancestor chain from rootmost to target (`[ancestor, ..., target]`).
    parts: Vec<SimpleSelector>,
}

impl Selector {
    fn specificity(&self) -> (u32, u32, u32) {
        let mut ids = 0;
        let mut classes = 0;
        let mut tags = 0;
        for part in &self.parts {
            if part.id.is_some() {
                ids += 1;
            }
            classes += part.classes.len() as u32 + part.attrs.len() as u32;
            if part.pseudo_disabled {
                classes += 1;
            }
            if part.tag.is_some() {
                tags += 1;
            }
        }
        (ids, classes, tags)
    }
}

#[derive(Debug, Clone)]
struct Declaration {
    name: String,
    value: String,
    important: bool,
}

#[derive(Debug, Clone)]
struct Rule {
    selectors: Vec<Selector>,
    declarations: Vec<Declaration>,
}

#[derive(Clone)]
pub struct StyleTree {
    pub styles: Vec<ComputedStyle>,
    pub keyframes: HashMap<String, CssKeyframeSpec>,
}

impl StyleTree {
    pub fn get(&self, id: NodeId) -> &ComputedStyle {
        &self.styles[id]
    }

    pub fn has_sticky(&self) -> bool {
        self.styles.iter().any(|s| s.position == PositionKind::Sticky)
    }

    pub fn has_animations(&self) -> bool {
        !self.keyframes.is_empty() && self.styles.iter().any(|s| s.animation.is_some())
    }

    pub fn advance_animations(&mut self, elapsed_secs: f32) -> bool {
        if !self.has_animations() || !elapsed_secs.is_finite() {
            return false;
        }
        let mut changed = false;
        for st in &mut self.styles {
            let Some(anim) = &st.animation else {
                continue;
            };
            let Some(kf) = self.keyframes.get(&anim.name) else {
                continue;
            };
            let dur = (anim.duration_ms.max(50) as f32) / 1000.0;
            let t = if anim.loop_infinite {
                (elapsed_secs % dur) / dur
            } else {
                (elapsed_secs / dur).clamp(0.0, 1.0)
            };
            if let (Some(a0), Some(a1)) = (kf.opacity_from, kf.opacity_to) {
                st.opacity = (a0 + (a1 - a0) * t).clamp(0.0, 1.0);
                changed = true;
            }
            if kf.tx_from != kf.tx_to || kf.ty_from != kf.ty_to {
                st.transform_offset = (
                    kf.tx_from + (kf.tx_to - kf.tx_from) * t,
                    kf.ty_from + (kf.ty_to - kf.ty_from) * t,
                );
                changed = true;
            }
        }
        changed
    }
}

/// Compute styles for every node in `doc` using UA defaults + external/inline CSS + inline `style`.
pub fn compute_styles(doc: &Document, external_css: &[String]) -> StyleTree {
    compute_styles_for_viewport(doc, external_css, StyleViewport::default())
}

pub fn compute_styles_for_viewport(
    doc: &Document,
    external_css: &[String],
    viewport: StyleViewport,
) -> StyleTree {
    let mut rules = parse_stylesheet_for_viewport(USER_AGENT_CSS, viewport);
    let mut keyframes = HashMap::new();
    for css in external_css {
        let (r, kf) = parse_stylesheet_and_keyframes(css, viewport);
        rules.extend(r);
        keyframes.extend(kf);
    }
    for css in doc.inline_style_blocks() {
        let (r, kf) = parse_stylesheet_and_keyframes(&css, viewport);
        rules.extend(r);
        keyframes.extend(kf);
    }

    let mut styles = vec![ComputedStyle::default(); doc.nodes.len()];
    compute_node(doc, doc.root(), None, &rules, &mut styles, 0);
    if viewport.dark_scheme {
        apply_auto_dark_scheme(&mut styles);
    }
    StyleTree { styles, keyframes }
}

fn rel_luminance(c: Color) -> f32 {
    0.2126 * (c.r as f32 / 255.0)
        + 0.7152 * (c.g as f32 / 255.0)
        + 0.0722 * (c.b as f32 / 255.0)
}

fn apply_auto_dark_scheme(styles: &mut [ComputedStyle]) {
    for st in styles.iter_mut() {
        if st.background_color.a > 24 && rel_luminance(st.background_color) > 0.62 {
            let l = rel_luminance(st.background_color);
            let tone = ((1.0 - l) * 70.0 + 18.0).clamp(16.0, 44.0) as u8;
            st.background_color = Color::rgba(tone, tone.saturating_add(4), tone.saturating_add(14), st.background_color.a);
        }
        if let Some(ref mut grad) = st.background_gradient {
            if rel_luminance(grad.top) > 0.62 {
                grad.top = Color::rgb(20, 24, 34);
            }
            if rel_luminance(grad.bottom) > 0.62 {
                grad.bottom = Color::rgb(16, 19, 28);
            }
        }
        if st.color.a > 24 && rel_luminance(st.color) < 0.36 {
            st.color = Color::rgba(232, 236, 246, st.color.a);
        }
        if st.border_color.a > 24 && rel_luminance(st.border_color) > 0.72 {
            st.border_color = Color::rgba(58, 66, 92, st.border_color.a);
        }
    }
}

type SpecificityKey = (u8, u32, u32, u32, usize);
type MatchedDecl<'a> = (SpecificityKey, &'a Declaration);

fn compute_node(
    doc: &Document,
    node_id: NodeId,
    parent_style: Option<&ComputedStyle>,
    rules: &[Rule],
    out: &mut [ComputedStyle],
    depth: usize,
) {
    let mut style = match parent_style {
        Some(parent) => inherit_from(parent),
        None => ComputedStyle {
            display: Display::Block,
            ..ComputedStyle::default()
        },
    };
    if depth > MAX_DOM_DEPTH {
        out[node_id] = style;
        return;
    }

    if let NodeData::Element(el) = &doc.nodes[node_id].data {
        let mut matched: Vec<MatchedDecl<'_>> = Vec::new();
        for (order, rule) in rules.iter().enumerate() {
            let mut best_spec: Option<(u32, u32, u32)> = None;
            for sel in &rule.selectors {
                if matches_selector(doc, node_id, sel) {
                    let spec = sel.specificity();
                    if best_spec.map(|b| spec > b).unwrap_or(true) {
                        best_spec = Some(spec);
                    }
                }
            }
            if let Some((ids, classes, tags)) = best_spec {
                for decl in &rule.declarations {
                    let imp = if decl.important { 1 } else { 0 };
                    matched.push(((imp, ids, classes, tags, order), decl));
                }
            }
        }

        let inline_decls = el
            .attr("style")
            .map(parse_declarations)
            .unwrap_or_default();
        let inline_order = rules.len() + 1;
        for decl in &inline_decls {
            let imp = if decl.important { 1 } else { 0 };
            matched.push(((imp, 10_000, 0, 0, inline_order), decl));
        }

        matched.sort_by_key(|(key, _)| *key);
        let parent_fs = parent_style.map(|p| p.font_size).unwrap_or(16.0);
        for (_, decl) in &matched {
            if decl.name.starts_with("--") {
                let can_insert = style
                    .vars
                    .as_ref()
                    .map(|m| m.contains_key(&decl.name) || m.len() < MAX_VARS_PER_NODE)
                    .unwrap_or(true);
                if can_insert {
                    let map = Arc::make_mut(
                        style.vars.get_or_insert_with(|| Arc::new(HashMap::new())),
                    );
                    map.insert(
                        decl.name.clone(),
                        truncate_utf8(decl.value.trim(), MAX_VAR_VALUE_BYTES),
                    );
                }
            }
        }
        for (_, decl) in &matched {
            if !decl.name.starts_with("--") {
                if decl.value.contains("var(") {
                    if let Some(resolved) =
                        resolve_css_vars(&decl.value, style.vars.as_deref())
                    {
                        apply_declaration_value(&mut style, &decl.name, &resolved, parent_fs);
                    }
                } else {
                    apply_declaration_value(&mut style, &decl.name, &decl.value, parent_fs);
                }
            }
        }
    }

    out[node_id] = style.clone();
    for &child_id in &doc.nodes[node_id].children {
        compute_node(doc, child_id, Some(&style), rules, out, depth + 1);
    }
}

fn inherit_from(parent: &ComputedStyle) -> ComputedStyle {
    ComputedStyle {
        color: parent.color,
        font_size: parent.font_size,
        line_height_factor: parent.line_height_factor,
        bold: parent.bold,
        italic: parent.italic,
        underline: parent.underline,
        font_family: parent.font_family,
        custom_font: parent.custom_font.clone(),
        text_align: parent.text_align,
        preformatted: parent.preformatted,
        vars: parent.vars.clone(),
        ..ComputedStyle::default()
    }
}

fn matches_selector(doc: &Document, node_id: NodeId, sel: &Selector) -> bool {
    let Some(target_part) = sel.parts.last() else {
        return false;
    };
    let NodeData::Element(el) = &doc.nodes[node_id].data else {
        return false;
    };
    if !matches_simple(el, target_part) {
        return false;
    }

    let mut cur = doc.nodes[node_id].parent;
    for part in sel.parts[..sel.parts.len() - 1].iter().rev() {
        let mut found = false;
        while let Some(anc_id) = cur {
            cur = doc.nodes[anc_id].parent;
            if let NodeData::Element(anc_el) = &doc.nodes[anc_id].data {
                if matches_simple(anc_el, part) {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            return false;
        }
    }
    true
}

fn matches_simple(el: &ElementData, sel: &SimpleSelector) -> bool {
    if let Some(tag) = &sel.tag {
        if el.tag != *tag {
            return false;
        }
    }
    if let Some(id) = &sel.id {
        if el.id.as_deref() != Some(id.as_str()) {
            return false;
        }
    }
    for cls in &sel.classes {
        if !el.classes.iter().any(|c| c == cls) {
            return false;
        }
    }
    for (attr_k, expected) in &sel.attrs {
        let Some(actual) = el.attr(attr_k) else {
            return false;
        };
        if let Some(want) = expected {
            if actual != want {
                return false;
            }
        }
    }
    !(sel.pseudo_disabled && el.attr("disabled").is_none())
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let bytes = css.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_stylesheet_for_viewport(css: &str, viewport: StyleViewport) -> Vec<Rule> {
    parse_stylesheet_and_keyframes(css, viewport).0
}

fn parse_stylesheet_and_keyframes(
    css: &str,
    viewport: StyleViewport,
) -> (Vec<Rule>, HashMap<String, CssKeyframeSpec>) {
    let mut rules = Vec::new();
    let mut keyframes = HashMap::new();
    let mut end = css.len().min(MAX_CSS_BYTES);
    while !css.is_char_boundary(end) {
        end -= 1;
    }
    let clean = strip_comments(&css[..end]);
    parse_stylesheet_inner(&clean, viewport, 0, &mut rules, &mut keyframes);
    (rules, keyframes)
}

fn parse_stylesheet_inner(
    clean: &str,
    viewport: StyleViewport,
    media_depth: usize,
    rules: &mut Vec<Rule>,
    keyframes: &mut HashMap<String, CssKeyframeSpec>,
) {
    let chars: Vec<char> = clean.chars().collect();
    let mut i = 0;

    while i < chars.len() && rules.len() < MAX_CSS_RULES {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }

        if chars[i] == '@' {
            let header_start = i;
            while i < chars.len() && chars[i] != '{' && chars[i] != ';' {
                i += 1;
            }
            let header: String = chars[header_start..i].iter().collect();
            if i < chars.len() && chars[i] == '{' {
                i += 1;
                let body_start = i;
                let mut depth = 1usize;
                while i < chars.len() && depth > 0 {
                    match chars[i] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    if depth > 0 {
                        i += 1;
                    }
                }
                let body_end = i;
                if i < chars.len() && chars[i] == '}' {
                    i += 1;
                }
                let header_trim = header.trim();
                let header_lower = header_trim.to_ascii_lowercase();
                if header_lower.starts_with("@media")
                    && media_depth < MAX_MEDIA_DEPTH
                    && eval_media_query(header_trim[6..].trim(), viewport)
                {
                    let inner: String = chars[body_start..body_end].iter().collect();
                    parse_stylesheet_inner(&inner, viewport, media_depth + 1, rules, keyframes);
                } else if (header_lower.starts_with("@keyframes")
                    || header_lower.starts_with("@-webkit-keyframes"))
                    && keyframes.len() < 64
                {
                    if let Some(kf_name) = header_trim.split_whitespace().nth(1) {
                        let inner: String = chars[body_start..body_end].iter().collect();
                        if let Some(spec) = parse_keyframes_body(&inner) {
                            keyframes.insert(kf_name.to_ascii_lowercase(), spec);
                        }
                    }
                }
            } else if i < chars.len() {
                i += 1;
            }
            continue;
        }

        let sel_start = i;
        while i < chars.len() && chars[i] != '{' {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let sel_text: String = chars[sel_start..i].iter().collect();
        i += 1;

        let body_start = i;
        let mut depth = 1usize;
        while i < chars.len() && depth > 0 {
            match chars[i] {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth > 0 {
                i += 1;
            }
        }
        let body_text: String = chars[body_start..i].iter().collect();
        if i < chars.len() && chars[i] == '}' {
            i += 1;
        }

        let selectors = parse_selector_list(&sel_text);
        let declarations = parse_declarations(&body_text);
        if !selectors.is_empty() && !declarations.is_empty() {
            rules.push(Rule {
                selectors,
                declarations,
            });
        }
    }
}

fn parse_selector_list(input: &str) -> Vec<Selector> {
    input
        .split(',')
        .filter_map(|raw| parse_selector(raw.trim()))
        .collect()
}

fn parse_selector(input: &str) -> Option<Selector> {
    if input.is_empty() {
        return None;
    }
    let normalized = input.replace('>', " ");
    let mut parts = Vec::new();
    for token in normalized.split_whitespace() {
        if token == "*" {
            parts.push(SimpleSelector {
                tag: None,
                id: None,
                classes: Vec::new(),
                attrs: Vec::new(),
                pseudo_disabled: false,
            });
            continue;
        }
        let simple = parse_simple_selector(token)?;
        parts.push(simple);
    }
    if parts.is_empty() {
        None
    } else {
        Some(Selector { parts })
    }
}

fn parse_simple_selector(token: &str) -> Option<SimpleSelector> {
    if token.trim().eq_ignore_ascii_case(":root") {
        return Some(SimpleSelector {
            tag: Some("html".to_string()),
            id: None,
            classes: Vec::new(),
            attrs: Vec::new(),
            pseudo_disabled: false,
        });
    }
    let pseudo_disabled = token.to_ascii_lowercase().contains(":disabled");
    // Strip pseudo-classes like `a:hover` or `li:first-child` cleanly without failing whole selector.
    let mut head = token.split(':').next().unwrap_or("").trim();
    let mut attrs = Vec::new();
    if let Some(open_idx) = head.find('[') {
        let close_rel = head[open_idx..].find(']')?;
        let inside = head[open_idx + 1..open_idx + close_rel].trim();
        if let Some((k, v)) = inside.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if !key.is_empty() {
                attrs.push((key, Some(val)));
            }
        } else if !inside.is_empty() {
            attrs.push((inside.to_ascii_lowercase(), None));
        }
        head = head[..open_idx].trim();
    }
    if head.is_empty() && attrs.is_empty() && !pseudo_disabled {
        return None;
    }

    let mut tag = None;
    let mut id = None;
    let mut classes = Vec::new();

    let mut mode = 't';
    let mut buf = String::new();
    for ch in head.chars() {
        if ch == '#' || ch == '.' {
            flush_selector_part(mode, &buf, &mut tag, &mut id, &mut classes);
            buf.clear();
            mode = ch;
        } else {
            buf.push(ch);
        }
    }
    flush_selector_part(mode, &buf, &mut tag, &mut id, &mut classes);

    if tag.is_none() && id.is_none() && classes.is_empty() && attrs.is_empty() && !pseudo_disabled
    {
        None
    } else {
        Some(SimpleSelector {
            tag,
            id,
            classes,
            attrs,
            pseudo_disabled,
        })
    }
}

fn flush_selector_part(
    mode: char,
    buf: &str,
    tag: &mut Option<String>,
    id: &mut Option<String>,
    classes: &mut Vec<String>,
) {
    if buf.is_empty() {
        return;
    }
    match mode {
        't' => *tag = Some(buf.to_ascii_lowercase()),
        '#' => *id = Some(buf.to_string()),
        '.' => classes.push(buf.to_string()),
        _ => {}
    }
}

fn parse_declarations(input: &str) -> Vec<Declaration> {
    let mut out = Vec::new();
    for item in input.split(';') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((raw_name, val)) = trimmed.split_once(':') else {
            continue;
        };
        let raw_name = raw_name.trim();
        let name = if raw_name.starts_with("--") {
            raw_name.to_string()
        } else {
            raw_name.to_ascii_lowercase()
        };
        let raw_val = val.trim();
        let (value, important) = if let Some(stripped) = raw_val.strip_suffix("!important") {
            (stripped.trim().to_string(), true)
        } else {
            (raw_val.to_string(), false)
        };
        if !name.is_empty() && !value.is_empty() {
            out.push(Declaration {
                name,
                value,
                important,
            });
        }
    }
    out
}

fn eval_media_query(cond: &str, vp: StyleViewport) -> bool {
    let trimmed = cond.trim();
    if trimmed.is_empty() {
        return true;
    }
    trimmed.split(',').any(|alt| eval_media_clause(alt.trim(), vp))
}

fn eval_media_clause(clause: &str, vp: StyleViewport) -> bool {
    if clause.is_empty() {
        return false;
    }
    let mut lower = clause.to_ascii_lowercase();
    let mut negate = false;
    if let Some(rest) = lower.strip_prefix("not ") {
        negate = true;
        lower = rest.trim_start().to_string();
    } else if let Some(rest) = lower.strip_prefix("only ") {
        lower = rest.trim_start().to_string();
    }

    let terms = split_media_and_terms(&lower);
    let result = !terms.is_empty() && terms.iter().all(|term| eval_media_term(term, vp));
    if negate {
        !result
    } else {
        result
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn split_media_and_terms(clause: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = clause.as_bytes();
    let mut iter = clause.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            'a' if depth == 0 && clause[i..].starts_with("and") => {
                let prev_ws = i == 0 || bytes[i - 1].is_ascii_whitespace();
                let next_ws = i + 3 >= bytes.len() || bytes[i + 3].is_ascii_whitespace();
                if prev_ws && next_ws {
                    let piece = clause[start..i].trim();
                    if !piece.is_empty() {
                        terms.push(piece.to_string());
                    }
                    // Consume 'n' and 'd' cleanly along char boundaries
                    iter.next();
                    iter.next();
                    start = i + 3;
                }
            }
            _ => {}
        }
    }
    let tail = clause[start..].trim();
    if !tail.is_empty() {
        terms.push(tail.to_string());
    }
    terms
}

fn eval_media_term(term: &str, vp: StyleViewport) -> bool {
    let t = term.trim();
    if t == "all" || t == "screen" {
        return true;
    }
    if t == "print" || t == "speech" {
        return false;
    }
    let Some(inner) = t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) else {
        return false;
    };
    let Some((feat, val)) = inner.split_once(':') else {
        return false;
    };
    let feat = feat.trim();
    let val = val.trim();
    match feat {
        "min-width" => parse_px(val, 16.0).map(|w| vp.width >= w).unwrap_or(false),
        "max-width" => parse_px(val, 16.0).map(|w| vp.width <= w).unwrap_or(false),
        "width" => parse_px(val, 16.0).map(|w| (vp.width - w).abs() < 1.0).unwrap_or(false),
        "min-height" => parse_px(val, 16.0).map(|h| vp.height >= h).unwrap_or(false),
        "max-height" => parse_px(val, 16.0).map(|h| vp.height <= h).unwrap_or(false),
        "prefers-color-scheme" => match val {
            "dark" => vp.dark_scheme,
            "light" => !vp.dark_scheme,
            _ => false,
        },
        _ => false,
    }
}

fn resolve_css_vars(raw: &str, vars: Option<&HashMap<String, String>>) -> Option<String> {
    let mut visiting = Vec::new();
    resolve_vars_opt(raw, vars, 0, &mut visiting)
}

fn resolve_vars_opt(
    input: &str,
    vars: Option<&HashMap<String, String>>,
    depth: usize,
    visiting: &mut Vec<String>,
) -> Option<String> {
    if depth >= MAX_VAR_DEPTH {
        return None;
    }
    if !input.contains("var(") {
        return Some(truncate_utf8(input, MAX_VAR_EXPANDED_BYTES));
    }
    let mut out = String::with_capacity(input.len().min(MAX_VAR_EXPANDED_BYTES));
    let mut pos = 0usize;
    while pos < input.len() && out.len() < MAX_VAR_EXPANDED_BYTES {
        let Some(rel) = input[pos..].find("var(") else {
            out.push_str(&input[pos..]);
            break;
        };
        out.push_str(&input[pos..pos + rel]);
        let arg_start = pos + rel + 4;
        let mut paren_depth = 1usize;
        let mut cursor = arg_start;
        for (off, ch) in input[arg_start..].char_indices() {
            match ch {
                '(' => paren_depth += 1,
                ')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        cursor = arg_start + off;
                        break;
                    }
                }
                _ => {}
            }
        }
        if paren_depth != 0 {
            return None;
        }
        let inner = &input[arg_start..cursor];
        let (var_name, fallback) = split_var_args(inner);
        let name_trim = var_name.trim();
        let resolved_var = if name_trim.starts_with("--")
            && !visiting.iter().any(|v| v == name_trim)
        {
            if let Some(val) = vars.and_then(|m| m.get(name_trim)) {
                visiting.push(name_trim.to_string());
                let res = resolve_vars_opt(val, vars, depth + 1, visiting);
                visiting.pop();
                res
            } else {
                None
            }
        } else {
            None
        };
        let replacement = match resolved_var {
            Some(v) => v,
            None => {
                let fb = fallback?;
                resolve_vars_opt(fb.trim(), vars, depth + 1, visiting)?
            }
        };
        out.push_str(&replacement);
        pos = cursor + 1;
    }
    Some(truncate_utf8(&out, MAX_VAR_EXPANDED_BYTES))
}

fn split_var_args(inner: &str) -> (&str, Option<&str>) {
    let mut depth = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => return (&inner[..idx], Some(&inner[idx + 1..])),
            _ => {}
        }
    }
    (inner, None)
}

fn apply_declaration_value(
    style: &mut ComputedStyle,
    name: &str,
    raw_value: &str,
    parent_font_size: f32,
) {
    let v = raw_value.trim();
    match name {
        "display" => match v.to_ascii_lowercase().as_str() {
            "block" => style.display = Display::Block,
            "flex" | "inline-flex" => style.display = Display::Flex,
            "grid" | "inline-grid" => style.display = Display::Grid,
            "table" | "inline-table" => style.display = Display::Table,
            "table-row" => style.display = Display::TableRow,
            "table-cell" => style.display = Display::TableCell,
            "inline" | "inline-block" => style.display = Display::Inline,
            "list-item" => style.display = Display::ListItem,
            "none" => style.display = Display::None,
            _ => {}
        },
        "position" => match v.to_ascii_lowercase().as_str() {
            "static" => style.position = PositionKind::Static,
            "relative" => style.position = PositionKind::Relative,
            "sticky" => style.position = PositionKind::Sticky,
            "absolute" => style.position = PositionKind::Absolute,
            "fixed" => style.position = PositionKind::Fixed,
            _ => {}
        },
        "top" => {
            if let Some(len) = parse_signed_length(v, style.font_size) {
                style.top = len;
            }
        }
        "right" => {
            if let Some(len) = parse_signed_length(v, style.font_size) {
                style.right = len;
            }
        }
        "bottom" => {
            if let Some(len) = parse_signed_length(v, style.font_size) {
                style.bottom = len;
            }
        }
        "left" => {
            if let Some(len) = parse_signed_length(v, style.font_size) {
                style.left = len;
            }
        }
        "z-index" => {
            if v.eq_ignore_ascii_case("auto") {
                style.z_index = 0;
            } else if let Ok(z) = v.trim().parse::<i32>() {
                style.z_index = z.clamp(-100_000, 100_000);
            }
        }
        "box-sizing" => match v.to_ascii_lowercase().as_str() {
            "border-box" => style.box_sizing = BoxSizingKind::BorderBox,
            "content-box" => style.box_sizing = BoxSizingKind::ContentBox,
            _ => {}
        },
        "color" => {
            if let Some(c) = parse_color(v) {
                style.color = c;
            }
        }
        "background" | "background-color" | "background-image" => {
            if let Some(grad) = parse_linear_gradient(v) {
                style.background_gradient = Some(grad);
                style.background_color = grad.top;
            } else if name != "background-image" {
                if let Some(c) = parse_color(v) {
                    style.background_color = c;
                    style.background_gradient = None;
                }
            }
        }
        "box-shadow" => {
            if v.eq_ignore_ascii_case("none") {
                style.box_shadow = None;
            } else if let Some(sh) = parse_box_shadow(v, style.font_size) {
                style.box_shadow = Some(sh);
            }
        }
        "transform" => {
            if let Some(off) = parse_transform_translate(v, style.font_size) {
                style.transform_offset = off;
            }
        }
        "animation" => {
            let mut dur_ms = 300u32;
            let mut loop_inf = false;
            let mut name_opt: Option<String> = None;
            for tok in v.split_whitespace() {
                let low = tok.trim().trim_matches(',').to_ascii_lowercase();
                if low == "infinite" {
                    loop_inf = true;
                } else if let Some(ms) = parse_duration_ms(&low) {
                    dur_ms = ms;
                } else if !matches!(
                    low.as_str(),
                    "ease" | "ease-in" | "ease-out" | "ease-in-out" | "linear" | "forwards" | "both" | "none"
                ) && name_opt.is_none()
                {
                    name_opt = Some(low);
                }
            }
            if let Some(anim_name) = name_opt {
                style.animation = Some(CssAnimation {
                    name: anim_name,
                    duration_ms: dur_ms,
                    loop_infinite: loop_inf,
                });
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(v) {
                style.border_color = c;
            }
        }
        "border" => {
            for part in v.split_whitespace() {
                if let Some(px) = parse_px(part, style.font_size) {
                    style.border_width = Edges {
                        top: px,
                        right: px,
                        bottom: px,
                        left: px,
                    };
                } else if let Some(c) = parse_color(part) {
                    style.border_color = c;
                }
            }
        }
        "border-width" => {
            if let Some((edges, _, _)) = parse_edges(v, style.font_size) {
                style.border_width = edges;
            }
        }
        "border-radius" => {
            if let Some(px) = v
                .split_whitespace()
                .next()
                .and_then(|p| parse_px(p, style.font_size))
            {
                style.border_radius = px.clamp(0.0, 500.0);
            }
        }
        "opacity" => {
            if let Some(alpha) = parse_finite_f32(v) {
                style.opacity = alpha.clamp(0.0, 1.0);
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let lower = v.to_ascii_lowercase();
            style.overflow_scroll = matches!(lower.as_str(), "scroll" | "auto");
            style.overflow_hidden = matches!(lower.as_str(), "hidden" | "clip") || style.overflow_scroll;
        }
        "border-top" | "border-bottom" => {
            for part in v.split_whitespace() {
                if let Some(px) = parse_px(part, style.font_size) {
                    if name == "border-top" {
                        style.border_width.top = px;
                    } else {
                        style.border_width.bottom = px;
                    }
                } else if let Some(c) = parse_color(part) {
                    style.border_color = c;
                }
            }
        }
        "margin" => {
            if let Some((edges, auto_l, auto_r)) = parse_edges(v, style.font_size) {
                style.margin = edges;
                style.margin_auto_left = auto_l;
                style.margin_auto_right = auto_r;
            }
        }
        "margin-top" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.margin.top = px;
            }
        }
        "margin-right" => {
            if v.eq_ignore_ascii_case("auto") {
                style.margin_auto_right = true;
            } else if let Some(px) = parse_px(v, style.font_size) {
                style.margin.right = px;
                style.margin_auto_right = false;
            }
        }
        "margin-bottom" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.margin.bottom = px;
            }
        }
        "margin-left" => {
            if v.eq_ignore_ascii_case("auto") {
                style.margin_auto_left = true;
            } else if let Some(px) = parse_px(v, style.font_size) {
                style.margin.left = px;
                style.margin_auto_left = false;
            }
        }
        "padding" => {
            if let Some((edges, _, _)) = parse_edges(v, style.font_size) {
                style.padding = edges;
            }
        }
        "padding-top" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.padding.top = px;
            }
        }
        "padding-right" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.padding.right = px;
            }
        }
        "padding-bottom" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.padding.bottom = px;
            }
        }
        "padding-left" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.padding.left = px;
            }
        }
        "width" => {
            if let Some(len) = parse_length(v, style.font_size) {
                style.width = len;
            }
        }
        "max-width" => {
            if let Some(len) = parse_length(v, style.font_size) {
                style.max_width = len;
            }
        }
        "height" => {
            if let Some(len) = parse_length(v, style.font_size) {
                style.height = len;
            }
        }
        "flex-direction" => match v.to_ascii_lowercase().as_str() {
            "row" => style.flex_direction = FlexDirectionKind::Row,
            "column" => style.flex_direction = FlexDirectionKind::Column,
            "row-reverse" => style.flex_direction = FlexDirectionKind::RowReverse,
            "column-reverse" => style.flex_direction = FlexDirectionKind::ColumnReverse,
            _ => {}
        },
        "flex-wrap" => {
            let lower = v.to_ascii_lowercase();
            style.flex_wrap = lower == "wrap" || lower == "wrap-reverse";
        }
        "justify-content" => match v.to_ascii_lowercase().as_str() {
            "flex-start" | "start" => style.justify_content = JustifyContentKind::FlexStart,
            "center" => style.justify_content = JustifyContentKind::Center,
            "flex-end" | "end" => style.justify_content = JustifyContentKind::FlexEnd,
            "space-between" => style.justify_content = JustifyContentKind::SpaceBetween,
            "space-around" => style.justify_content = JustifyContentKind::SpaceAround,
            "space-evenly" => style.justify_content = JustifyContentKind::SpaceEvenly,
            _ => {}
        },
        "align-items" => match v.to_ascii_lowercase().as_str() {
            "stretch" => style.align_items = AlignItemsKind::Stretch,
            "flex-start" | "start" => style.align_items = AlignItemsKind::FlexStart,
            "center" => style.align_items = AlignItemsKind::Center,
            "flex-end" | "end" => style.align_items = AlignItemsKind::FlexEnd,
            _ => {}
        },
        "flex-grow" => {
            if let Some(val) = parse_finite_f32(v) {
                style.flex_grow = val.clamp(0.0, 100.0);
            }
        }
        "flex-shrink" => {
            if let Some(val) = parse_finite_f32(v) {
                style.flex_shrink = val.clamp(0.0, 100.0);
            }
        }
        "flex-basis" => {
            if let Some(len) = parse_length(v, style.font_size) {
                style.flex_basis = len;
            }
        }
        "flex" => {
            let tokens: Vec<&str> = v.split_whitespace().collect();
            if tokens.len() == 1 {
                let lower = tokens[0].to_ascii_lowercase();
                if lower == "none" {
                    style.flex_grow = 0.0;
                    style.flex_shrink = 0.0;
                } else if lower == "auto" {
                    style.flex_grow = 1.0;
                    style.flex_shrink = 1.0;
                } else if let Some(g) = parse_finite_f32(&lower) {
                    style.flex_grow = g.clamp(0.0, 100.0);
                    style.flex_shrink = 1.0;
                }
            } else {
                if let Some(g) = tokens.first().and_then(|s| parse_finite_f32(s)) {
                    style.flex_grow = g.clamp(0.0, 100.0);
                }
                if let Some(sh) = tokens.get(1).and_then(|s| parse_finite_f32(s)) {
                    style.flex_shrink = sh.clamp(0.0, 100.0);
                }
                if let Some(basis) = tokens.get(2).and_then(|s| parse_length(s, style.font_size)) {
                    style.flex_basis = basis;
                }
            }
        }
        "gap" | "grid-gap" => {
            let tokens: Vec<&str> = v.split_whitespace().collect();
            if let Some(first) = tokens.first().and_then(|s| parse_px(s, style.font_size)) {
                let g1 = first.clamp(0.0, 500.0);
                let g2 = tokens
                    .get(1)
                    .and_then(|s| parse_px(s, style.font_size))
                    .map(|p| p.clamp(0.0, 500.0))
                    .unwrap_or(g1);
                style.row_gap = g1;
                style.column_gap = g2;
            }
        }
        "row-gap" | "grid-row-gap" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.row_gap = px.clamp(0.0, 500.0);
            }
        }
        "column-gap" | "grid-column-gap" => {
            if let Some(px) = parse_px(v, style.font_size) {
                style.column_gap = px.clamp(0.0, 500.0);
            }
        }
        "grid-template-columns" => {
            style.grid_template_columns = parse_grid_tracks(v, style.font_size);
        }
        "grid-template-rows" => {
            style.grid_template_rows = parse_grid_tracks(v, style.font_size);
        }
        "font-size" => {
            if let Some(px) = parse_font_size(v, parent_font_size) {
                style.font_size = px.clamp(8.0, 96.0);
            }
        }
        "line-height" => {
            if let Some(mult) = parse_finite_f32(v) {
                style.line_height_factor = mult.clamp(1.0, 3.0);
            } else if let Some(px) = parse_px(v, style.font_size) {
                let ratio = px / style.font_size.max(1.0);
                if ratio.is_finite() {
                    style.line_height_factor = ratio.clamp(1.0, 3.0);
                }
            }
        }
        "font-weight" => {
            let lower = v.to_ascii_lowercase();
            if lower == "bold" || lower == "bolder" {
                style.bold = true;
            } else if lower == "normal" {
                style.bold = false;
            } else if let Ok(w) = lower.parse::<u16>() {
                style.bold = w >= 600;
            }
        }
        "font-style" => {
            let lower = v.to_ascii_lowercase();
            style.italic = lower == "italic" || lower == "oblique";
        }
        "font-family" => {
            let lower = v.to_ascii_lowercase();
            let primary = v
                .split(',')
                .next()
                .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase())
                .unwrap_or_default();
            if !primary.is_empty()
                && !matches!(
                    primary.as_str(),
                    "sans-serif" | "serif" | "monospace" | "system-ui" | "ui-sans-serif" | "inherit"
                )
            {
                style.custom_font = Some(primary);
            }
            if lower.contains("mono") || lower.contains("consolas") || lower.contains("courier") {
                style.font_family = FontFamilyKind::Monospace;
            } else if lower.contains("serif") && !lower.contains("sans-serif") {
                style.font_family = FontFamilyKind::Serif;
            } else {
                style.font_family = FontFamilyKind::Sans;
            }
        }
        "text-align" => match v.to_ascii_lowercase().as_str() {
            "center" => style.text_align = TextAlign::Center,
            "right" => style.text_align = TextAlign::Right,
            "left" => style.text_align = TextAlign::Left,
            _ => {}
        },
        "text-decoration" => {
            let lower = v.to_ascii_lowercase();
            if lower.contains("underline") {
                style.underline = true;
            } else if lower == "none" {
                style.underline = false;
            }
        }
        "white-space" => {
            let lower = v.to_ascii_lowercase();
            style.preformatted = lower == "pre" || lower == "pre-wrap";
        }
        _ => {}
    }
}

fn parse_grid_tracks(v: &str, font_size: f32) -> Vec<GridTrackKind> {
    let mut out = Vec::new();
    let lower = v.trim().to_ascii_lowercase();
    if lower == "none" || lower.is_empty() {
        return out;
    }

    // Split top-level whitespace without splitting inside `repeat(...)`
    let mut tokens = Vec::new();
    let mut paren_depth = 0usize;
    let mut start = None;
    for (idx, ch) in lower.char_indices() {
        match ch {
            '(' => {
                if start.is_none() {
                    start = Some(idx);
                }
                paren_depth += 1;
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
            }
            c if c.is_whitespace() && paren_depth == 0 => {
                if let Some(s) = start.take() {
                    tokens.push(&lower[s..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(s) = start {
        tokens.push(&lower[s..]);
    }

    for tok in tokens {
        if out.len() >= 32 {
            break;
        }
        if let Some(inner) = tok.strip_prefix("repeat(").and_then(|r| r.strip_suffix(')')) {
            if let Some((n_str, pattern)) = inner.split_once(',') {
                if let Ok(n) = n_str.trim().parse::<usize>() {
                    let count = n.clamp(1, 16);
                    let repeated: Vec<GridTrackKind> = pattern
                        .split_whitespace()
                        .filter_map(|p| parse_single_track(p, font_size))
                        .collect();
                    for _ in 0..count {
                        for &track in &repeated {
                            if out.len() >= 32 {
                                break;
                            }
                            out.push(track);
                        }
                    }
                    continue;
                }
            }
        }
        if let Some(track) = parse_single_track(tok, font_size) {
            out.push(track);
        }
    }
    out
}

fn parse_single_track(tok: &str, font_size: f32) -> Option<GridTrackKind> {
    let t = tok.trim();
    if t == "auto" {
        return Some(GridTrackKind::Auto);
    }
    if let Some(fr_str) = t.strip_suffix("fr") {
        return parse_finite_f32(fr_str).map(|f| GridTrackKind::Fr(f.clamp(0.01, 100.0)));
    }
    if let Some(pct_str) = t.strip_suffix('%') {
        return parse_finite_f32(pct_str).map(|p| GridTrackKind::Percent(p.clamp(0.0, 1000.0)));
    }
    parse_px(t, font_size).map(|px| GridTrackKind::Px(px.clamp(0.0, 10_000.0)))
}

fn parse_finite_f32(s: &str) -> Option<f32> {
    let v = s.trim().parse::<f32>().ok()?;
    if v.is_finite() {
        Some(v)
    } else {
        None
    }
}

fn parse_font_size(v: &str, parent_size: f32) -> Option<f32> {
    let lower = v.trim().to_ascii_lowercase();
    if let Some(pct) = lower.strip_suffix('%') {
        return parse_finite_f32(pct).map(|p| (parent_size * (p / 100.0)).clamp(8.0, 96.0));
    }
    parse_px(&lower, parent_size).map(|p| p.clamp(8.0, 96.0))
}

fn parse_length(v: &str, font_size: f32) -> Option<Length> {
    let lower = v.trim().to_ascii_lowercase();
    if lower == "auto" || lower == "none" {
        return Some(Length::Auto);
    }
    if let Some(pct) = lower.strip_suffix('%') {
        return parse_finite_f32(pct).map(|p| Length::Percent(p.clamp(0.0, 1000.0)));
    }
    parse_px(&lower, font_size).map(|px| Length::Px(px.clamp(0.0, 10_000.0)))
}

fn parse_signed_length(v: &str, font_size: f32) -> Option<Length> {
    let lower = v.trim().to_ascii_lowercase();
    if lower == "auto" || lower == "none" {
        return Some(Length::Auto);
    }
    if let Some(pct) = lower.strip_suffix('%') {
        return parse_finite_f32(pct).map(|p| Length::Percent(p.clamp(-1000.0, 1000.0)));
    }
    parse_px(&lower, font_size).map(|px| Length::Px(px.clamp(-10_000.0, 10_000.0)))
}

fn parse_px(v: &str, font_size: f32) -> Option<f32> {
    let lower = v.trim().to_ascii_lowercase();
    if lower == "0" {
        return Some(0.0);
    }
    let raw = if let Some(num) = lower.strip_suffix("px") {
        parse_finite_f32(num)
    } else if let Some(num) = lower.strip_suffix("rem") {
        parse_finite_f32(num).map(|n| n * 16.0)
    } else if let Some(num) = lower.strip_suffix("em") {
        parse_finite_f32(num).map(|n| n * font_size)
    } else if let Some(num) = lower.strip_suffix("pt") {
        parse_finite_f32(num).map(|n| n * (96.0 / 72.0))
    } else {
        parse_finite_f32(&lower)
    }?;
    if raw.is_finite() {
        Some(raw.clamp(-10_000.0, 10_000.0))
    } else {
        None
    }
}

fn parse_edges(v: &str, font_size: f32) -> Option<(Edges, bool, bool)> {
    let tokens: Vec<&str> = v.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 4 {
        return None;
    }
    let parse_tok = |s: &str| -> Option<(f32, bool)> {
        if s.eq_ignore_ascii_case("auto") {
            Some((0.0, true))
        } else {
            parse_px(s, font_size).map(|px| (px, false))
        }
    };

    let (t, r, b, l) = match tokens.len() {
        1 => {
            let x = parse_tok(tokens[0])?;
            (x, x, x, x)
        }
        2 => {
            let y = parse_tok(tokens[0])?;
            let x = parse_tok(tokens[1])?;
            (y, x, y, x)
        }
        3 => {
            let t = parse_tok(tokens[0])?;
            let x = parse_tok(tokens[1])?;
            let b = parse_tok(tokens[2])?;
            (t, x, b, x)
        }
        4 => (
            parse_tok(tokens[0])?,
            parse_tok(tokens[1])?,
            parse_tok(tokens[2])?,
            parse_tok(tokens[3])?,
        ),
        _ => return None,
    };

    Some((
        Edges {
            top: t.0,
            right: r.0,
            bottom: b.0,
            left: l.0,
        },
        l.1,
        r.1,
    ))
}

pub fn parse_color(raw: &str) -> Option<Color> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some(inner) = s.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let nums: Vec<u8> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<u8>().ok())
            .collect();
        if nums.len() == 3 {
            return Some(Color::rgb(nums[0], nums[1], nums[2]));
        }
    }
    if let Some(inner) = s.strip_prefix("rgba(").and_then(|x| x.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 4 {
            let r = parts[0].trim().parse::<u8>().ok()?;
            let g = parts[1].trim().parse::<u8>().ok()?;
            let b = parts[2].trim().parse::<u8>().ok()?;
            let a_f = parts[3].trim().parse::<f32>().ok()?;
            return Some(Color::rgba(r, g, b, (a_f.clamp(0.0, 1.0) * 255.0) as u8));
        }
    }

    Some(match s.as_str() {
        "black" => Color::rgb(0, 0, 0),
        "white" => Color::rgb(255, 255, 255),
        "red" => Color::rgb(220, 38, 38),
        "green" => Color::rgb(22, 163, 74),
        "blue" => Color::rgb(37, 99, 235),
        "navy" => Color::rgb(0, 0, 128),
        "gray" | "grey" => Color::rgb(128, 128, 128),
        "lightgray" | "lightgrey" => Color::rgb(211, 211, 211),
        "silver" => Color::rgb(192, 192, 192),
        "yellow" => Color::rgb(234, 179, 8),
        "orange" => Color::rgb(249, 115, 22),
        "purple" => Color::rgb(147, 51, 234),
        "cyan" | "aqua" => Color::rgb(6, 182, 212),
        _ => return None,
    })
}

fn parse_signed_px(token: &str, font_size: f32) -> Option<f32> {
    parse_px(token, font_size).or_else(|| {
        parse_signed_length(token, font_size).and_then(|l| match l {
            Length::Px(x) => Some(x),
            _ => None,
        })
    })
}

fn split_css_func_args(inner: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(inner[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start <= inner.len() {
        let tail = inner[start..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

fn parse_linear_gradient(raw: &str) -> Option<LinearGradient> {
    let idx = raw.to_ascii_lowercase().find("linear-gradient(")?;
    let rest = &raw[idx + "linear-gradient(".len()..];
    let mut depth = 1usize;
    let mut end = None;
    for (i, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let parts = split_css_func_args(&rest[..end?]);
    let mut colors = Vec::new();
    for p in parts {
        let mut tokens = Vec::new();
        let mut cur = String::new();
        let mut p_depth = 0usize;
        for ch in p.chars() {
            if ch == '(' {
                p_depth += 1;
                cur.push(ch);
            } else if ch == ')' {
                p_depth = p_depth.saturating_sub(1);
                cur.push(ch);
            } else if ch.is_whitespace() && p_depth == 0 {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            } else {
                cur.push(ch);
            }
        }
        if !cur.is_empty() {
            tokens.push(cur);
        }
        if let Some(c) = tokens.first().and_then(|t| parse_color(t)) {
            colors.push(c);
        }
    }
    if colors.len() >= 2 {
        Some(LinearGradient {
            top: colors[0],
            bottom: *colors.last()?,
        })
    } else {
        None
    }
}

fn parse_box_shadow(raw: &str, font_size: f32) -> Option<BoxShadow> {
    let args = split_css_func_args(raw);
    let first = args.first()?.trim();
    let mut nums = Vec::new();
    let mut color = None;
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in first.chars() {
        if ch == '(' {
            depth += 1;
            cur.push(ch);
        } else if ch == ')' {
            depth = depth.saturating_sub(1);
            cur.push(ch);
        } else if ch.is_whitespace() && depth == 0 {
            if !cur.is_empty() {
                if let Some(c) = parse_color(&cur) {
                    color = Some(c);
                } else if let Some(px) = parse_signed_px(&cur, font_size) {
                    nums.push(px);
                }
                cur.clear();
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        if let Some(c) = parse_color(&cur) {
            color = Some(c);
        } else if let Some(px) = parse_signed_px(&cur, font_size) {
            nums.push(px);
        }
    }
    if nums.len() >= 2 {
        Some(BoxShadow {
            offset_x: nums[0].clamp(-64.0, 64.0),
            offset_y: nums[1].clamp(-64.0, 64.0),
            blur: nums.get(2).copied().unwrap_or(0.0).clamp(0.0, 48.0),
            color: color.unwrap_or(Color::rgba(0, 0, 0, 96)),
        })
    } else {
        None
    }
}

fn parse_transform_translate(raw: &str, font_size: f32) -> Option<(f32, f32)> {
    let lower = raw.to_ascii_lowercase();
    let mut tx = 0.0_f32;
    let mut ty = 0.0_f32;
    let mut matched = false;
    if let Some(i) = lower.find("translate(") {
        let rest = &lower[i + 10..];
        if let Some(end) = rest.find(')') {
            let mut it = rest[..end].split(',');
            if let Some(x) = it.next().and_then(|s| parse_signed_px(s.trim(), font_size)) {
                tx = x.clamp(-2000.0, 2000.0);
                matched = true;
            }
            if let Some(y) = it.next().and_then(|s| parse_signed_px(s.trim(), font_size)) {
                ty = y.clamp(-2000.0, 2000.0);
            }
        }
    }
    if let Some(i) = lower.find("translatex(") {
        let rest = &lower[i + 11..];
        if let Some(end) = rest.find(')') {
            if let Some(x) = parse_signed_px(rest[..end].trim(), font_size) {
                tx = x.clamp(-2000.0, 2000.0);
                matched = true;
            }
        }
    }
    if let Some(i) = lower.find("translatey(") {
        let rest = &lower[i + 11..];
        if let Some(end) = rest.find(')') {
            if let Some(y) = parse_signed_px(rest[..end].trim(), font_size) {
                ty = y.clamp(-2000.0, 2000.0);
                matched = true;
            }
        }
    }
    matched.then_some((tx, ty))
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let b = hex.as_bytes();
    match b.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let bl = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            Some(Color::rgb(r, g, bl))
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let bl = u8::from_str_radix(&hex[4..6], 16).ok()?;
            Some(Color::rgb(r, g, bl))
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let bl = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            Some(Color::rgba(r, g, bl, a))
        }
        _ => None,
    }
}

const USER_AGENT_CSS: &str = r#"
head, script, style, title, meta, link, noscript, template { display: none; }
html, body, div, section, article, main, header, footer, nav, aside, figure, figcaption, form, fieldset {
  display: block;
}
body { margin: 16px; color: #1a1d24; font-size: 16px; line-height: 1.5; }
h1 { display: block; font-size: 32px; font-weight: bold; margin: 16px 0 10px 0; }
h2 { display: block; font-size: 24px; font-weight: bold; margin: 14px 0 8px 0; }
h3 { display: block; font-size: 20px; font-weight: bold; margin: 12px 0 6px 0; }
h4 { display: block; font-size: 17px; font-weight: bold; margin: 10px 0 6px 0; }
h5, h6 { display: block; font-size: 15px; font-weight: bold; margin: 8px 0 4px 0; }
p, blockquote, pre { display: block; margin: 0 0 12px 0; }
blockquote { padding: 4px 0 4px 16px; border-width: 0 0 0 3px; border-color: #9aa4b8; }
pre { font-family: monospace; white-space: pre; padding: 12px; background-color: #f3f5f8; }
code { font-family: monospace; }
ul, ol { display: block; margin: 0 0 12px 0; padding: 0 0 0 24px; }
li { display: list-item; margin: 4px 0; }
hr { display: block; border-top: 1px solid #cbd2df; margin: 14px 0; }
a { color: #2563eb; text-decoration: underline; }
strong, b { font-weight: bold; }
em, i { font-style: italic; }
u { text-decoration: underline; }
small { font-size: 13px; }
table { display: table; margin: 8px 0; }
thead, tbody, tfoot { display: block; }
tr { display: table-row; }
td, th { display: table-cell; padding: 6px 10px; border-width: 1px; border-color: #d6dce6; }
th { font-weight: bold; }
iframe { display: block; box-sizing: border-box; border-width: 1px; border-color: #94a3b8; }
"#;

fn parse_duration_ms(s: &str) -> Option<u32> {
    if let Some(ms) = s.strip_suffix("ms") {
        let v = parse_finite_f32(ms)?;
        Some(v.round().clamp(50.0, 60_000.0) as u32)
    } else if let Some(sec) = s.strip_suffix('s') {
        let v = parse_finite_f32(sec)?;
        Some((v * 1000.0).round().clamp(50.0, 60_000.0) as u32)
    } else {
        None
    }
}

fn parse_keyframes_body(body: &str) -> Option<CssKeyframeSpec> {
    let mut spec = CssKeyframeSpec::default();
    let mut pos = 0usize;
    while pos < body.len() {
        let Some(open) = body[pos..].find('{') else {
            break;
        };
        let sel = body[pos..pos + open].trim().to_ascii_lowercase();
        let after_open = pos + open + 1;
        let Some(close) = body[after_open..].find('}') else {
            break;
        };
        let decls = parse_declarations(&body[after_open..after_open + close]);
        let is_from = sel == "from" || sel == "0%";
        let is_to = sel == "to" || sel == "100%";
        for d in decls {
            match d.name.as_str() {
                "opacity" => {
                    if let Some(a) = parse_finite_f32(&d.value).map(|v| v.clamp(0.0, 1.0)) {
                        if is_from {
                            spec.opacity_from = Some(a);
                        } else if is_to {
                            spec.opacity_to = Some(a);
                        }
                    }
                }
                "transform" => {
                    if let Some((tx, ty)) = parse_transform_translate(&d.value, 16.0) {
                        if is_from {
                            spec.tx_from = tx;
                            spec.ty_from = ty;
                        } else if is_to {
                            spec.tx_to = tx;
                            spec.ty_to = ty;
                        }
                    }
                }
                _ => {}
            }
        }
        pos = after_open + close + 1;
    }
    if spec.opacity_from.is_some()
        || spec.opacity_to.is_some()
        || spec.tx_from != spec.tx_to
        || spec.ty_from != spec.ty_to
    {
        Some(spec)
    } else {
        None
    }
}

/// Extract `@font-face` `(family, url)` declarations safe for fetching via Shield.
pub fn extract_font_face_urls(css: &str, base_url: &url::Url) -> Vec<(String, url::Url)> {
    let mut out = Vec::new();
    let clean_end = {
        let mut e = css.len().min(MAX_CSS_BYTES);
        while e > 0 && !css.is_char_boundary(e) {
            e -= 1;
        }
        e
    };
    let clean = strip_comments(&css[..clean_end]);
    let lower = clean.to_ascii_lowercase();
    let mut pos = 0usize;
    while pos < lower.len() && out.len() < 16 {
        let Some(at_idx) = lower[pos..].find("@font-face") else {
            break;
        };
        let after_at = pos + at_idx + 10;
        let Some(open) = clean[after_at..].find('{') else {
            break;
        };
        let body_start = after_at + open + 1;
        let Some(close) = clean[body_start..].find('}') else {
            break;
        };
        let body = &clean[body_start..body_start + close];
        let decls = parse_declarations(body);
        let mut family: Option<String> = None;
        let mut font_url: Option<url::Url> = None;
        for d in decls {
            if d.name == "font-family" {
                let f = d
                    .value
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_ascii_lowercase();
                if !f.is_empty() {
                    family = Some(f);
                }
            } else if d.name == "src" && font_url.is_none() {
                let mut rest = d.value.as_str();
                while let Some(u_idx) = rest.to_ascii_lowercase().find("url(") {
                    let after_u = &rest[u_idx + 4..];
                    let Some(u_end) = after_u.find(')') else {
                        break;
                    };
                    let raw = after_u[..u_end]
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'');
                    if let Ok(resolved) = base_url.join(raw) {
                        if matches!(resolved.scheme(), "http" | "https") {
                            let path_low = resolved.path().to_ascii_lowercase();
                            if path_low.ends_with(".woff2")
                                || path_low.ends_with(".woff")
                                || path_low.ends_with(".ttf")
                                || path_low.ends_with(".otf")
                                || font_url.is_none()
                            {
                                font_url = Some(resolved);
                                if path_low.ends_with(".woff2") || path_low.ends_with(".ttf") {
                                    break;
                                }
                            }
                        }
                    }
                    rest = &after_u[u_end + 1..];
                }
            }
        }
        if let (Some(fam), Some(u)) = (family, font_url) {
            if !out.iter().any(|(f, _)| f == &fam) {
                out.push((fam, u));
            }
        }
        pos = body_start + close + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;

    #[test]
    fn resolves_specificity_inheritance_and_display_none() {
        let html = r#"
            <html><head><style>
                body { color: #222222; }
                p { color: #ff0000; }
                .highlight { color: #00ff00; }
                #hero { color: #0000ff; margin: 10px auto; max-width: 600px; }
            </style></head>
            <body>
                <script>ignored</script>
                <p id="hero" class="highlight">Text</p>
                <p style="color: #123456">Inline</p>
            </body></html>
        "#;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);

        let mut saw_script = false;
        let mut saw_hero = false;
        let mut saw_inline = false;
        for (idx, node) in doc.nodes.iter().enumerate() {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "script" {
                    assert_eq!(styles.get(idx).display, Display::None);
                    saw_script = true;
                } else if el.id.as_deref() == Some("hero") {
                    assert_eq!(styles.get(idx).color, Color::rgb(0, 0, 255));
                    assert!(styles.get(idx).margin_auto_left);
                    assert!(styles.get(idx).margin_auto_right);
                    assert_eq!(styles.get(idx).max_width, Length::Px(600.0));
                    saw_hero = true;
                } else if el.attr("style").is_some() {
                    assert_eq!(styles.get(idx).color, Color::rgb(0x12, 0x34, 0x56));
                    saw_inline = true;
                }
            }
        }
        assert!(saw_script && saw_hero && saw_inline);
    }

    #[test]
    fn rejects_non_finite_css_numbers_and_caps_deep_dom() {
        let mut deep_html = String::from(
            r#"<html><head><style>
            p { font-size: nan%; line-height: inf; margin-top: NaNpx; width: infinity; }
            </style></head><body><p id="target">Hi</p>"#,
        );
        for _ in 0..3000 {
            deep_html.push_str("<div>");
        }
        deep_html.push_str("deep");
        for _ in 0..3000 {
            deep_html.push_str("</div>");
        }
        deep_html.push_str("</body></html>");

        let doc = parse_html(&deep_html);
        let styles = compute_styles(&doc, &[]);
        for st in &styles.styles {
            assert!(st.font_size.is_finite());
            assert!(st.line_height_factor.is_finite());
            assert!(st.margin.top.is_finite());
        }
    }

    #[test]
    fn resolves_css_vars_and_breaks_cycles_safely() {
        let html = r##"
            <html><head><style>
                :root { --accent: #7c3aed; --loop-a: var(--loop-b); --loop-b: var(--loop-a); }
                body { --panel-bg: #1e293b; }
                #card {
                    color: var(--accent);
                    background-color: var(--panel-bg);
                    border-color: var(--missing, #ef4444);
                    margin-top: var(--loop-a, 12px);
                }
            </style></head>
            <body><div id="card">Card</div></body></html>
        "##;
        let doc = parse_html(html);
        let styles = compute_styles(&doc, &[]);
        let card_id = doc
            .nodes
            .iter()
            .position(|n| matches!(&n.data, NodeData::Element(e) if e.id.as_deref() == Some("card")))
            .expect("card element");
        let st = styles.get(card_id);
        assert_eq!(st.color, Color::rgb(0x7c, 0x3a, 0xed));
        assert_eq!(st.background_color, Color::rgb(0x1e, 0x29, 0x3b));
        assert_eq!(st.border_color, Color::rgb(0xef, 0x44, 0x44));
        assert!((st.margin.top - 12.0).abs() < 0.01);
    }

    #[test]
    fn evaluates_media_queries_for_viewport_and_scheme() {
        let html = r#"
            <html><head><style>
                #box { width: 800px; color: #111111; }
                @media (max-width: 600px) {
                    #box { width: 320px; }
                }
                @media (prefers-color-scheme: dark) and (min-width: 500px) {
                    #box { color: #ffffff; }
                }
                @media (utf8-π: 1) and (min-width: 100px) {
                    #box { width: 999px; }
                }
            </style></head>
            <body><div id="box">Box</div></body></html>
        "#;
        let doc = parse_html(html);
        let box_id = doc
            .nodes
            .iter()
            .position(|n| matches!(&n.data, NodeData::Element(e) if e.id.as_deref() == Some("box")))
            .expect("box element");

        let desktop = compute_styles_for_viewport(
            &doc,
            &[],
            StyleViewport {
                width: 1280.0,
                height: 800.0,
                dark_scheme: false,
            },
        );
        assert_eq!(desktop.get(box_id).width, Length::Px(800.0));
        assert_eq!(desktop.get(box_id).color, Color::rgb(0x11, 0x11, 0x11));

        let mobile_dark = compute_styles_for_viewport(
            &doc,
            &[],
            StyleViewport {
                width: 540.0,
                height: 800.0,
                dark_scheme: true,
            },
        );
        assert_eq!(mobile_dark.get(box_id).width, Length::Px(320.0));
        assert_eq!(mobile_dark.get(box_id).color, Color::rgb(255, 255, 255));
    }

    #[test]
    fn parses_border_radius_opacity_and_overflow_clipping() {
        let html = r#"<html><body><div id="card" style="border-radius: 12px; opacity: 0.5; overflow: hidden;">x</div></body></html>"#;
        let doc = crate::dom::parse_html(html);
        let card_id = doc.find_by_id("card").unwrap();
        let styles = compute_styles(&doc, &[]);
        let st = styles.get(card_id);
        assert_eq!(st.border_radius, 12.0);
        assert_eq!(st.opacity, 0.5);
        assert!(st.overflow_hidden);
        assert!(!st.overflow_scroll);
    }

    #[test]
    fn parses_box_shadow_gradient_attr_selector_and_overflow_scroll() {
        let html = r#"<html><head><style>
            [data-pane="chat"] { box-shadow: 0px 4px 12px rgba(0, 0, 0, 0.5); background: linear-gradient(180deg, #112233, #445566); overflow: auto; transform: translate(6px, 4px); }
            button:disabled { opacity: 0.4; }
        </style></head><body><div id="p" data-pane="chat">msg</div><button id="b" disabled>x</button></body></html>"#;
        let doc = crate::dom::parse_html(html);
        let p_id = doc.find_by_id("p").unwrap();
        let b_id = doc.find_by_id("b").unwrap();
        let styles = compute_styles(&doc, &[]);
        let ps = styles.get(p_id);
        assert!(ps.overflow_scroll);
        assert!(ps.overflow_hidden);
        assert!(ps.box_shadow.is_some());
        assert_eq!(
            ps.background_gradient,
            Some(LinearGradient {
                top: Color::rgb(0x11, 0x22, 0x33),
                bottom: Color::rgb(0x44, 0x55, 0x66)
            })
        );
        assert_eq!(ps.transform_offset, (6.0, 4.0));
        assert!((styles.get(b_id).opacity - 0.4).abs() < 0.01);
    }

    #[test]
    fn parses_font_face_sticky_position_and_keyframes_animation() {
        let css = r#"
            @font-face { font-family: "NihilitySans"; src: url("/fonts/nihility.woff2") format("woff2"); }
            @keyframes fadeSlide { from { opacity: 0.0; transform: translate(0px, 10px); } to { opacity: 1.0; transform: translate(0px, 0px); } }
            .hdr { position: sticky; top: 12px; font-family: "NihilitySans", sans-serif; animation: fadeSlide 500ms infinite; }
        "#;
        let base = url::Url::parse("https://example.com/app.css").unwrap();
        let faces = extract_font_face_urls(css, &base);
        assert_eq!(faces.len(), 1);
        assert_eq!(faces[0].0, "nihilitysans");
        assert_eq!(faces[0].1.as_str(), "https://example.com/fonts/nihility.woff2");

        let html = format!("<html><head><style>{css}</style></head><body><div id=\"h\" class=\"hdr\">Top</div></body></html>");
        let doc = crate::dom::parse_html(&html);
        let h_id = doc.find_by_id("h").unwrap();
        let mut st = compute_styles(&doc, &[]);
        assert_eq!(st.get(h_id).position, PositionKind::Sticky);
        assert_eq!(st.get(h_id).custom_font.as_deref(), Some("nihilitysans"));
        assert!(st.advance_animations(0.25));
        assert!((st.get(h_id).opacity - 0.5).abs() < 0.02);
        assert!((st.get(h_id).transform_offset.1 - 5.0).abs() < 0.2);
    }

    #[test]
    fn auto_dark_scheme_inverts_bright_pages_while_preserving_dark_media_text() {
        let html = r#"<html><body id="b" style="background-color:#ffffff;color:#111111;"><p>Bright page</p></body></html>"#;
        let doc = crate::dom::parse_html(html);
        let b_id = doc.find_by_id("b").unwrap();
        let dark_tree = compute_styles_for_viewport(
            &doc,
            &[],
            StyleViewport {
                width: 1024.0,
                height: 768.0,
                dark_scheme: true,
            },
        );
        let b_style = dark_tree.get(b_id);
        assert!(b_style.background_color.r < 60);
        assert!(b_style.color.r > 200);
    }
}
