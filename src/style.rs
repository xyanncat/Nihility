use crate::dom::{Document, ElementData, NodeData, NodeId, MAX_DOM_DEPTH};

const MAX_CSS_BYTES: usize = 2 * 1024 * 1024;
const MAX_CSS_RULES: usize = 4096;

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
    Inline,
    ListItem,
    None,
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

#[derive(Debug, Clone)]
pub struct ComputedStyle {
    pub display: Display,
    pub box_sizing: BoxSizingKind,
    pub color: Color,
    pub background_color: Color,
    pub border_color: Color,
    pub border_width: Edges,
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
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: Display::Inline,
            box_sizing: BoxSizingKind::ContentBox,
            color: Color::BLACK,
            background_color: Color::TRANSPARENT,
            border_color: Color::TRANSPARENT,
            border_width: Edges::default(),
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
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SimpleSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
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
            classes += part.classes.len() as u32;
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

pub struct StyleTree {
    pub styles: Vec<ComputedStyle>,
}

impl StyleTree {
    pub fn get(&self, id: NodeId) -> &ComputedStyle {
        &self.styles[id]
    }
}

/// Compute styles for every node in `doc` using UA defaults + external/inline CSS + inline `style`.
pub fn compute_styles(doc: &Document, external_css: &[String]) -> StyleTree {
    let mut rules = parse_stylesheet(USER_AGENT_CSS);
    for css in external_css {
        rules.extend(parse_stylesheet(css));
    }
    for css in doc.inline_style_blocks() {
        rules.extend(parse_stylesheet(&css));
    }

    let mut styles = vec![ComputedStyle::default(); doc.nodes.len()];
    compute_node(doc, doc.root(), None, &rules, &mut styles, 0);
    StyleTree { styles }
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
        for (_, decl) in matched {
            apply_declaration(&mut style, decl, parent_fs);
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
        text_align: parent.text_align,
        preformatted: parent.preformatted,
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
    true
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

fn parse_stylesheet(css: &str) -> Vec<Rule> {
    let mut end = css.len().min(MAX_CSS_BYTES);
    while !css.is_char_boundary(end) {
        end -= 1;
    }
    let clean = strip_comments(&css[..end]);
    let mut rules = Vec::new();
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
            while i < chars.len() && chars[i] != '{' && chars[i] != ';' {
                i += 1;
            }
            if i < chars.len() && chars[i] == '{' {
                i += 1;
                let mut depth = 1usize;
                while i < chars.len() && depth > 0 {
                    match chars[i] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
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

    rules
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
    // Strip pseudo-classes like `a:hover` or `li:first-child` cleanly without failing whole selector.
    let base = token.split(':').next().unwrap_or("").trim();
    if base.is_empty() || base.contains('[') {
        return None;
    }

    let mut tag = None;
    let mut id = None;
    let mut classes = Vec::new();

    let mut mode = 't';
    let mut buf = String::new();
    for ch in base.chars() {
        if ch == '#' || ch == '.' {
            flush_selector_part(mode, &buf, &mut tag, &mut id, &mut classes);
            buf.clear();
            mode = ch;
        } else {
            buf.push(ch);
        }
    }
    flush_selector_part(mode, &buf, &mut tag, &mut id, &mut classes);

    if tag.is_none() && id.is_none() && classes.is_empty() {
        None
    } else {
        Some(SimpleSelector { tag, id, classes })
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
        let Some((name, val)) = trimmed.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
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

fn apply_declaration(style: &mut ComputedStyle, decl: &Declaration, parent_font_size: f32) {
    let v = decl.value.trim();
    match decl.name.as_str() {
        "display" => match v.to_ascii_lowercase().as_str() {
            "block" => style.display = Display::Block,
            "flex" | "inline-flex" => style.display = Display::Flex,
            "grid" | "inline-grid" => style.display = Display::Grid,
            "inline" | "inline-block" => style.display = Display::Inline,
            "list-item" => style.display = Display::ListItem,
            "none" => style.display = Display::None,
            _ => {}
        },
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
        "background" | "background-color" => {
            if let Some(c) = parse_color(v) {
                style.background_color = c;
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
        "border-top" | "border-bottom" => {
            for part in v.split_whitespace() {
                if let Some(px) = parse_px(part, style.font_size) {
                    if decl.name == "border-top" {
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
table { display: block; margin: 8px 0; }
tr { display: block; }
td, th { padding: 4px 8px; }
th { font-weight: bold; }
"#;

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
}
