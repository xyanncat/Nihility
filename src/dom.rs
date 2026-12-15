use html5ever::interface::{
    Attribute, ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink,
};
use html5ever::tendril::TendrilSink;
use html5ever::{LocalName, Namespace, QualName};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use url::Url;

pub type NodeId = usize;
pub const MAX_DOM_DEPTH: usize = 256;
pub const MAX_DOM_NODES: usize = 16_384;

#[derive(Debug, Clone)]
pub enum ScriptSource {
    Inline(String),
    External(Url),
    ModuleInline(String),
    ModuleExternal(Url),
}

#[derive(Debug, Clone)]
pub struct ElementData {
    pub qual_name: QualName,
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub id: Option<String>,
    pub classes: Vec<String>,
}

impl ElementData {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Element(ElementData),
    Text(String),
    Comment,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub quirks_mode: QuirksMode,
}

impl Document {
    pub fn root(&self) -> NodeId {
        0
    }

    /// Extract the first `<title>` element's text content.
    pub fn title(&self) -> Option<String> {
        for node in &self.nodes {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "title" {
                    let text = self.collect_text(node.children.as_slice(), 0);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
            }
        }
        None
    }

    /// Collect all inline `<style>` CSS blocks in document order.
    pub fn inline_style_blocks(&self) -> Vec<String> {
        let mut blocks = Vec::new();
        for node in &self.nodes {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "style" {
                    let css = self.collect_text(&node.children, 0);
                    if !css.trim().is_empty() {
                        blocks.push(css);
                    }
                }
            }
        }
        blocks
    }

    /// Discover `<link rel="stylesheet" href="...">` URLs resolved against `base_url`.
    pub fn external_stylesheet_urls(&self, base_url: &Url) -> Vec<Url> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "link" {
                    let is_stylesheet = el
                        .attr("rel")
                        .map(|r| r.split_whitespace().any(|t| t.eq_ignore_ascii_case("stylesheet")))
                        .unwrap_or(false);
                    if is_stylesheet {
                        if let Some(href) = el.attr("href") {
                            if let Ok(resolved) = base_url.join(href.trim()) {
                                out.push(resolved);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Discover `<img src="...">` URLs resolved against `base_url` (deduplicated and capped).
    pub fn image_urls(&self, base_url: &Url) -> Vec<Url> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if out.len() >= 48 {
                break;
            }
            if let NodeData::Element(el) = &node.data {
                if el.tag.eq_ignore_ascii_case("img") {
                    if let Some(src) = el.attr("src") {
                        let trimmed = src.trim();
                        if !trimmed.is_empty() {
                            if let Ok(resolved) = base_url.join(trimmed) {
                                if !out.iter().any(|u| u == &resolved) {
                                    out.push(resolved);
                                }
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Serialize an element subtree (such as inline `<svg>`) into bounded XML.
    pub fn serialize_svg_xml(&self, node_id: NodeId) -> Option<String> {
        let mut buf = String::new();
        self.write_markup_node(node_id, 0, &mut buf, 256 * 1024, true);
        if buf.is_empty() {
            None
        } else {
            Some(buf)
        }
    }

    /// Serialize children of an element into bounded HTML markup for `element.innerHTML`.
    pub fn serialize_inner_html(&self, node_id: NodeId, max_bytes: usize) -> String {
        let Some(node) = self.nodes.get(node_id) else {
            return String::new();
        };
        let mut buf = String::new();
        for &child_id in &node.children {
            self.write_markup_node(child_id, 0, &mut buf, max_bytes, false);
        }
        buf
    }

    fn write_markup_node(
        &self,
        node_id: NodeId,
        depth: usize,
        out: &mut String,
        max_bytes: usize,
        svg_mode: bool,
    ) {
        if depth > MAX_DOM_DEPTH || out.len() >= max_bytes {
            return;
        }
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        match &node.data {
            NodeData::Element(el) => {
                if el.tag.eq_ignore_ascii_case("script") {
                    return;
                }
                out.push('<');
                out.push_str(&el.tag);
                if svg_mode
                    && el.tag.eq_ignore_ascii_case("svg")
                    && !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("xmlns"))
                {
                    out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
                }
                for (k, v) in &el.attrs {
                    if k.is_empty()
                        || !k
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
                    {
                        continue;
                    }
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    push_escaped_xml(out, v);
                    out.push('"');
                    if out.len() >= max_bytes {
                        break;
                    }
                }
                if node.children.is_empty() {
                    if svg_mode {
                        out.push_str("/>");
                    } else if matches!(
                        el.tag.as_str(),
                        "area"
                            | "base"
                            | "br"
                            | "col"
                            | "embed"
                            | "hr"
                            | "img"
                            | "input"
                            | "link"
                            | "meta"
                            | "source"
                            | "track"
                            | "wbr"
                    ) {
                        out.push('>');
                    } else {
                        out.push_str("></");
                        out.push_str(&el.tag);
                        out.push('>');
                    }
                    return;
                }
                out.push('>');
                for &child_id in &node.children {
                    self.write_markup_node(child_id, depth + 1, out, max_bytes, svg_mode);
                }
                out.push_str("</");
                out.push_str(&el.tag);
                out.push('>');
            }
            NodeData::Text(t) => {
                let avail = max_bytes.saturating_sub(out.len());
                if avail > 0 {
                    let safe_end = t
                        .char_indices()
                        .take_while(|&(i, _)| i < avail)
                        .last()
                        .map(|(i, c)| i + c.len_utf8())
                        .unwrap_or(0);
                    push_escaped_xml(out, &t[..safe_end]);
                }
            }
            NodeData::Document | NodeData::Comment => {}
        }
    }

    /// Collect readable inline text inside `node_id` up to `max_chars` (for DevTools inspector).
    pub fn node_text_preview(&self, node_id: NodeId, max_chars: usize) -> String {
        let Some(node) = self.nodes.get(node_id) else {
            return String::new();
        };
        let mut out = String::new();
        for &child in &node.children {
            let Some(ch_node) = self.nodes.get(child) else {
                continue;
            };
            if let NodeData::Text(t) = &ch_node.data {
                let collapsed: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
                if !collapsed.is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(&collapsed);
                    if out.chars().count() >= max_chars {
                        break;
                    }
                }
            }
        }
        let mut truncated: String = out.chars().take(max_chars).collect();
        if out.chars().count() > max_chars {
            truncated.push_str("...");
        }
        truncated
    }

    /// Discover `<script>` elements in document order (external URLs + inline sources, capped at 32).
    pub fn discover_scripts(&self, base_url: &Url) -> Vec<ScriptSource> {
        let mut out = Vec::new();
        self.walk_scripts(self.root(), base_url, 0, &mut out);
        out
    }

    fn walk_scripts(
        &self,
        node_id: NodeId,
        base_url: &Url,
        depth: usize,
        out: &mut Vec<ScriptSource>,
    ) {
        if depth > MAX_DOM_DEPTH || out.len() >= 32 {
            return;
        }
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        if let NodeData::Element(el) = &node.data {
            if el.tag == "template" {
                return;
            }
            if el.tag == "script" {
                let type_attr = el
                    .attr("type")
                    .map(|t| t.trim().to_ascii_lowercase())
                    .unwrap_or_default();
                let is_module = type_attr == "module";
                let is_js =
                    type_attr.is_empty() || type_attr == "text/javascript" || type_attr == "application/javascript" || is_module;
                if is_js {
                    if let Some(src) = el.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                        if let Ok(resolved) = base_url.join(src) {
                            if is_module {
                                out.push(ScriptSource::ModuleExternal(resolved));
                            } else {
                                out.push(ScriptSource::External(resolved));
                            }
                        }
                    } else {
                        let inline = self.collect_text(&node.children, 0);
                        if !inline.trim().is_empty() {
                            if is_module {
                                out.push(ScriptSource::ModuleInline(inline));
                            } else {
                                out.push(ScriptSource::Inline(inline));
                            }
                        }
                    }
                }
                return;
            }
        }
        for &child in &node.children {
            self.walk_scripts(child, base_url, depth + 1, out);
        }
    }

    /// Discover `<iframe src="...">` URLs resolved against `base_url` (deduplicated, capped at 8).
    pub fn iframe_urls(&self, base_url: &Url) -> Vec<Url> {
        let mut out = Vec::new();
        for node in &self.nodes {
            if out.len() >= 8 {
                break;
            }
            if let NodeData::Element(el) = &node.data {
                if el.tag.eq_ignore_ascii_case("iframe") {
                    if let Some(src) = el.attr("src").map(str::trim).filter(|s| !s.is_empty()) {
                        if let Ok(resolved) = base_url.join(src) {
                            if (resolved.scheme() == "https" || resolved.scheme() == "http")
                                && !out.iter().any(|u| u == &resolved)
                            {
                                out.push(resolved);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    pub fn find_first_tag(&self, tag: &str) -> Option<NodeId> {
        self.query_selector(&tag.to_ascii_lowercase())
    }

    pub fn find_by_id(&self, id: &str) -> Option<NodeId> {
        let needle = id.trim();
        if needle.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        self.walk_selector_matches(self.root(), &format!("#{needle}"), 0, 1, &mut out);
        out.into_iter().next()
    }

    pub fn query_selector(&self, selector: &str) -> Option<NodeId> {
        self.query_selector_all(selector).into_iter().next()
    }

    pub fn query_selector_all(&self, selector: &str) -> Vec<NodeId> {
        const MAX_QUERY_RESULTS: usize = 512;
        let parts: Vec<&str> = selector
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        self.walk_selector_list(self.root(), &parts, 0, MAX_QUERY_RESULTS, &mut results);
        results
    }

    fn walk_selector_matches(
        &self,
        node_id: NodeId,
        sel: &str,
        depth: usize,
        limit: usize,
        out: &mut Vec<NodeId>,
    ) {
        self.walk_selector_list(node_id, &[sel], depth, limit, out);
    }

    fn walk_selector_list(
        &self,
        node_id: NodeId,
        selectors: &[&str],
        depth: usize,
        limit: usize,
        out: &mut Vec<NodeId>,
    ) {
        if depth > MAX_DOM_DEPTH || out.len() >= limit {
            return;
        }
        let Some(node) = self.nodes.get(node_id) else {
            return;
        };
        if let NodeData::Element(el) = &node.data {
            if selectors.iter().any(|s| Self::element_matches_simple(el, s)) && !out.contains(&node_id) {
                out.push(node_id);
                if out.len() >= limit {
                    return;
                }
            }
            if el.tag == "template" {
                return;
            }
        }
        for &ch in &node.children {
            self.walk_selector_list(ch, selectors, depth + 1, limit, out);
            if out.len() >= limit {
                break;
            }
        }
    }

    fn element_matches_simple(el: &ElementData, sel: &str) -> bool {
        if let Some(id) = sel.strip_prefix('#') {
            el.id.as_deref() == Some(id)
        } else if let Some(cls_chain) = sel.strip_prefix('.') {
            !cls_chain.is_empty()
                && cls_chain
                    .split('.')
                    .all(|c| !c.is_empty() && el.classes.iter().any(|ec| ec == c))
        } else if let Some((tag_part, id_part)) = sel.split_once('#') {
            el.tag == tag_part.to_ascii_lowercase() && el.id.as_deref() == Some(id_part)
        } else if let Some((tag_part, cls_part)) = sel.split_once('.') {
            el.tag == tag_part.to_ascii_lowercase()
                && cls_part
                    .split('.')
                    .all(|c| !c.is_empty() && el.classes.iter().any(|ec| ec == c))
        } else {
            el.tag == sel.to_ascii_lowercase()
        }
    }

    pub fn create_text_node(&mut self, text: &str) -> Option<NodeId> {
        if self.nodes.len() >= MAX_DOM_NODES {
            return None;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data: NodeData::Text(text.to_string()),
        });
        Some(id)
    }

    pub fn tag_name(&self, node_id: NodeId) -> Option<String> {
        match &self.nodes.get(node_id)?.data {
            NodeData::Element(el) => Some(el.tag.to_ascii_uppercase()),
            _ => None,
        }
    }

    pub fn parent_element(&self, node_id: NodeId) -> Option<NodeId> {
        let pid = self.nodes.get(node_id)?.parent?;
        match &self.nodes.get(pid)?.data {
            NodeData::Element(_) => Some(pid),
            _ => None,
        }
    }

    pub fn element_children(&self, node_id: NodeId) -> Vec<NodeId> {
        let Some(node) = self.nodes.get(node_id) else {
            return Vec::new();
        };
        node.children
            .iter()
            .copied()
            .filter(|&cid| matches!(self.nodes.get(cid).map(|n| &n.data), Some(NodeData::Element(_))))
            .collect()
    }

    pub fn sibling_element(&self, node_id: NodeId, forward: bool) -> Option<NodeId> {
        let pid = self.nodes.get(node_id)?.parent?;
        let siblings = &self.nodes.get(pid)?.children;
        let pos = siblings.iter().position(|&c| c == node_id)?;
        if forward {
            siblings[pos + 1..]
                .iter()
                .copied()
                .find(|&c| matches!(self.nodes.get(c).map(|n| &n.data), Some(NodeData::Element(_))))
        } else {
            siblings[..pos]
                .iter()
                .rev()
                .copied()
                .find(|&c| matches!(self.nodes.get(c).map(|n| &n.data), Some(NodeData::Element(_))))
        }
    }

    pub fn insert_before(&mut self, parent: NodeId, new_child: NodeId, ref_child: Option<NodeId>) -> bool {
        let Some(rc) = ref_child else {
            return self.append_child(parent, new_child);
        };
        if parent >= self.nodes.len()
            || new_child >= self.nodes.len()
            || rc >= self.nodes.len()
            || parent == new_child
            || self.nodes[rc].parent != Some(parent)
        {
            return false;
        }
        if new_child == rc {
            return true;
        }
        let mut cur = Some(parent);
        let mut steps = 0usize;
        while let Some(id) = cur {
            if id == new_child || steps > MAX_DOM_DEPTH {
                return false;
            }
            cur = self.nodes.get(id).and_then(|n| n.parent);
            steps += 1;
        }
        if let Some(old_parent) = self.nodes[new_child].parent.take() {
            self.nodes[old_parent].children.retain(|&c| c != new_child);
        }
        self.nodes[new_child].parent = Some(parent);
        if let Some(pos) = self.nodes[parent].children.iter().position(|&c| c == rc) {
            self.nodes[parent].children.insert(pos, new_child);
        } else {
            self.nodes[parent].children.push(new_child);
        }
        true
    }

    pub fn clone_node(&mut self, node_id: NodeId, deep: bool, depth: usize) -> Option<NodeId> {
        if depth > MAX_DOM_DEPTH || self.nodes.len() >= MAX_DOM_NODES {
            return None;
        }
        let node = self.nodes.get(node_id)?.clone();
        let new_id = self.nodes.len();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data: node.data,
        });
        if deep {
            for cid in node.children {
                if let Some(cloned_child) = self.clone_node(cid, true, depth + 1) {
                    self.append_child(new_id, cloned_child);
                }
            }
        }
        Some(new_id)
    }

    pub fn create_element(&mut self, tag: &str) -> Option<NodeId> {
        if self.nodes.len() >= MAX_DOM_NODES {
            return None;
        }
        let lower = tag.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        let qual_name = QualName::new(
            None,
            html5ever::ns!(html),
            LocalName::from(lower.as_str()),
        );
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data: NodeData::Element(ElementData {
                qual_name,
                tag: lower,
                attrs: Vec::new(),
                id: None,
                classes: Vec::new(),
            }),
        });
        Some(id)
    }

    pub fn append_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if parent >= self.nodes.len() || child >= self.nodes.len() || parent == child {
            return false;
        }
        // Prevent creating ancestor cycles
        let mut cur = Some(parent);
        let mut steps = 0usize;
        while let Some(id) = cur {
            if id == child || steps > MAX_DOM_DEPTH {
                return false;
            }
            cur = self.nodes.get(id).and_then(|n| n.parent);
            steps += 1;
        }
        if let Some(old_parent) = self.nodes[child].parent.take() {
            self.nodes[old_parent].children.retain(|&c| c != child);
        }
        self.nodes[child].parent = Some(parent);
        self.nodes[parent].children.push(child);
        true
    }

    pub fn is_attached_to_root(&self, node_id: NodeId) -> bool {
        let root_id = self.root();
        let mut cur = Some(node_id);
        let mut steps = 0usize;
        while let Some(id) = cur {
            if id == root_id {
                return true;
            }
            if steps > MAX_DOM_DEPTH {
                return false;
            }
            cur = self.nodes.get(id).and_then(|n| n.parent);
            steps += 1;
        }
        false
    }

    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> bool {
        if parent >= self.nodes.len()
            || child >= self.nodes.len()
            || self.nodes[child].parent != Some(parent)
        {
            return false;
        }
        self.nodes[parent].children.retain(|&c| c != child);
        self.nodes[child].parent = None;
        true
    }

    pub fn class_list_op(&mut self, node_id: NodeId, op: &str, class_name: &str) -> bool {
        if class_name.is_empty() || class_name.chars().any(char::is_whitespace) {
            return false;
        }
        let Some(node) = self.nodes.get_mut(node_id) else {
            return false;
        };
        let NodeData::Element(el) = &mut node.data else {
            return false;
        };
        let mut changed = false;
        let result = match op {
            "contains" => return el.classes.iter().any(|c| c == class_name),
            "add" => {
                if !el.classes.iter().any(|c| c == class_name) {
                    el.classes.push(class_name.to_string());
                    changed = true;
                }
                true
            }
            "remove" => {
                let before = el.classes.len();
                el.classes.retain(|c| c != class_name);
                changed = el.classes.len() != before;
                changed
            }
            "toggle" => {
                if let Some(pos) = el.classes.iter().position(|c| c == class_name) {
                    el.classes.remove(pos);
                    changed = true;
                    false
                } else {
                    el.classes.push(class_name.to_string());
                    changed = true;
                    true
                }
            }
            _ => return false,
        };
        if changed {
            let joined = el.classes.join(" ");
            if let Some((_, val)) = el.attrs.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case("class")) {
                *val = joined;
            } else {
                el.attrs.push(("class".to_string(), joined));
            }
        }
        result
    }

    pub fn get_text_content(&self, node_id: NodeId) -> String {
        let Some(node) = self.nodes.get(node_id) else {
            return String::new();
        };
        match &node.data {
            NodeData::Text(t) => t.clone(),
            _ => self.collect_text(&node.children, 0),
        }
    }

    pub fn set_text_content(&mut self, node_id: NodeId, text: &str) {
        if node_id >= self.nodes.len() {
            return;
        }
        let old_children = std::mem::take(&mut self.nodes[node_id].children);
        for c in old_children {
            self.nodes[c].parent = None;
        }
        if !text.is_empty() && self.nodes.len() < MAX_DOM_NODES {
            let tid = self.nodes.len();
            self.nodes.push(Node {
                parent: Some(node_id),
                children: Vec::new(),
                data: NodeData::Text(text.to_string()),
            });
            self.nodes[node_id].children.push(tid);
        }
    }

    pub fn set_inner_html(&mut self, node_id: NodeId, html_fragment: &str) {
        if node_id >= self.nodes.len() {
            return;
        }
        let old_children = std::mem::take(&mut self.nodes[node_id].children);
        for c in old_children {
            self.nodes[c].parent = None;
        }
        let wrapped = format!("<!doctype html><html><body>{html_fragment}</body></html>");
        let parsed = parse_html(&wrapped);
        let Some(body_id) = parsed.find_first_tag("body") else {
            return;
        };
        let body_children = parsed.nodes[body_id].children.clone();
        for src_child in body_children {
            if let Some(cloned_id) = self.clone_subtree_from(&parsed, src_child, 0) {
                self.append_child(node_id, cloned_id);
            }
        }
    }

    fn clone_subtree_from(&mut self, src: &Document, src_id: NodeId, depth: usize) -> Option<NodeId> {
        if depth > MAX_DOM_DEPTH || self.nodes.len() >= MAX_DOM_NODES {
            return None;
        }
        let src_node = src.nodes.get(src_id)?;
        let new_id = self.nodes.len();
        self.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data: src_node.data.clone(),
        });
        for &child in &src_node.children {
            if let Some(cid) = self.clone_subtree_from(src, child, depth + 1) {
                self.nodes[cid].parent = Some(new_id);
                self.nodes[new_id].children.push(cid);
            }
        }
        Some(new_id)
    }

    pub fn get_attribute(&self, node_id: NodeId, name: &str) -> Option<String> {
        match &self.nodes.get(node_id)?.data {
            NodeData::Element(el) => el.attr(name).map(str::to_string),
            _ => None,
        }
    }

    pub fn set_attribute(&mut self, node_id: NodeId, name: &str, value: &str) {
        let Some(node) = self.nodes.get_mut(node_id) else {
            return;
        };
        let NodeData::Element(el) = &mut node.data else {
            return;
        };
        if let Some((_, existing_val)) = el
            .attrs
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            *existing_val = value.to_string();
        } else {
            el.attrs.push((name.to_ascii_lowercase(), value.to_string()));
        }
        if name.eq_ignore_ascii_case("id") {
            let trimmed = value.trim();
            el.id = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        } else if name.eq_ignore_ascii_case("class") {
            el.classes = value.split_whitespace().map(str::to_string).collect();
        }
    }

    pub fn remove_attribute(&mut self, node_id: NodeId, name: &str) {
        let Some(node) = self.nodes.get_mut(node_id) else {
            return;
        };
        let NodeData::Element(el) = &mut node.data else {
            return;
        };
        el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        if name.eq_ignore_ascii_case("id") {
            el.id = None;
        } else if name.eq_ignore_ascii_case("class") {
            el.classes.clear();
        }
    }

    pub fn set_inline_style_prop(&mut self, node_id: NodeId, prop_camel: &str, value: &str) {
        let css_prop = camel_to_kebab(prop_camel);
        let prev = self.get_attribute(node_id, "style").unwrap_or_default();
        let mut next = prev.trim().to_string();
        if !next.is_empty() && !next.ends_with(';') {
            next.push(';');
        }
        next.push_str(&format!(" {css_prop}: {value};"));
        self.set_attribute(node_id, "style", &next);
    }

    pub fn set_title(&mut self, new_title: &str) {
        if let Some(tid) = self.find_first_tag("title") {
            self.set_text_content(tid, new_title);
        }
    }

    fn collect_text(&self, ids: &[NodeId], depth: usize) -> String {
        if depth > MAX_DOM_DEPTH {
            return String::new();
        }
        let mut out = String::new();
        for &id in ids {
            match &self.nodes[id].data {
                NodeData::Text(t) => out.push_str(t),
                NodeData::Element(_) => {
                    out.push_str(&self.collect_text(&self.nodes[id].children, depth + 1))
                }
                _ => {}
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct SinkElemName {
    pub ns: Namespace,
    pub local: LocalName,
}

impl ElemName for SinkElemName {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

struct DomSink {
    doc: RefCell<Document>,
    template_contents: RefCell<HashMap<NodeId, NodeId>>,
}

impl DomSink {
    fn new() -> Self {
        let root = Node {
            parent: None,
            children: Vec::new(),
            data: NodeData::Document,
        };
        Self {
            doc: RefCell::new(Document {
                nodes: vec![root],
                quirks_mode: QuirksMode::NoQuirks,
            }),
            template_contents: RefCell::new(HashMap::new()),
        }
    }

    fn alloc_node(&self, data: NodeData) -> NodeId {
        let mut doc = self.doc.borrow_mut();
        let id = doc.nodes.len();
        doc.nodes.push(Node {
            parent: None,
            children: Vec::new(),
            data,
        });
        id
    }

    fn detach(&self, doc: &mut Document, child: NodeId) {
        if let Some(old_parent) = doc.nodes[child].parent.take() {
            doc.nodes[old_parent].children.retain(|&c| c != child);
        }
    }
}

impl TreeSink for DomSink {
    type Handle = NodeId;
    type Output = Document;
    type ElemName<'a>
        = SinkElemName
    where
        Self: 'a;

    fn finish(self) -> Self::Output {
        self.doc.into_inner()
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let doc = self.doc.borrow();
        match &doc.nodes[*target].data {
            NodeData::Element(el) => SinkElemName {
                ns: el.qual_name.ns.clone(),
                local: el.qual_name.local.clone(),
            },
            _ => panic!("elem_name called on non-element node {target}"),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let is_svg = name.ns == html5ever::ns!(svg);
        let tag = if is_svg {
            name.local.to_string()
        } else {
            name.local.to_ascii_lowercase().to_string()
        };
        let mut attr_pairs = Vec::with_capacity(attrs.len());
        let mut id = None;
        let mut classes = Vec::new();
        for attr in attrs {
            let k = if is_svg {
                attr.name.local.to_string()
            } else {
                attr.name.local.to_ascii_lowercase().to_string()
            };
            let v = attr.value.to_string();
            if k.eq_ignore_ascii_case("id") && id.is_none() {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    id = Some(trimmed.to_string());
                }
            } else if k.eq_ignore_ascii_case("class") {
                for cls in v.split_whitespace() {
                    classes.push(cls.to_string());
                }
            }
            attr_pairs.push((k, v));
        }

        let elem_id = self.alloc_node(NodeData::Element(ElementData {
            qual_name: name,
            tag,
            attrs: attr_pairs,
            id,
            classes,
        }));

        if flags.template {
            let frag = self.alloc_node(NodeData::Document);
            self.template_contents.borrow_mut().insert(elem_id, frag);
        }

        elem_id
    }

    fn create_comment(&self, _text: html5ever::tendril::StrTendril) -> Self::Handle {
        self.alloc_node(NodeData::Comment)
    }

    fn create_pi(
        &self,
        _target: html5ever::tendril::StrTendril,
        _data: html5ever::tendril::StrTendril,
    ) -> Self::Handle {
        self.alloc_node(NodeData::Comment)
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        match child {
            NodeOrText::AppendNode(child_id) => {
                let mut doc = self.doc.borrow_mut();
                self.detach(&mut doc, child_id);
                doc.nodes[child_id].parent = Some(*parent);
                doc.nodes[*parent].children.push(child_id);
            }
            NodeOrText::AppendText(text) => {
                let mut doc = self.doc.borrow_mut();
                if let Some(&last_id) = doc.nodes[*parent].children.last() {
                    if let NodeData::Text(existing) = &mut doc.nodes[last_id].data {
                        existing.push_str(&text);
                        return;
                    }
                }
                let text_id = doc.nodes.len();
                doc.nodes.push(Node {
                    parent: Some(*parent),
                    children: Vec::new(),
                    data: NodeData::Text(text.to_string()),
                });
                doc.nodes[*parent].children.push(text_id);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = self.doc.borrow().nodes[*element].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: html5ever::tendril::StrTendril,
        _public_id: html5ever::tendril::StrTendril,
        _system_id: html5ever::tendril::StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        *self
            .template_contents
            .borrow()
            .get(target)
            .expect("get_template_contents called on non-template node")
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.doc.borrow_mut().quirks_mode = mode;
    }

    fn append_before_sibling(
        &self,
        sibling: &Self::Handle,
        new_node: NodeOrText<Self::Handle>,
    ) {
        let mut doc = self.doc.borrow_mut();
        let Some(parent_id) = doc.nodes[*sibling].parent else {
            return;
        };
        let Some(pos) = doc.nodes[parent_id]
            .children
            .iter()
            .position(|&c| c == *sibling)
        else {
            return;
        };

        match new_node {
            NodeOrText::AppendNode(node_id) => {
                self.detach(&mut doc, node_id);
                let insert_pos = doc.nodes[parent_id]
                    .children
                    .iter()
                    .position(|&c| c == *sibling)
                    .unwrap_or(pos);
                doc.nodes[node_id].parent = Some(parent_id);
                doc.nodes[parent_id].children.insert(insert_pos, node_id);
            }
            NodeOrText::AppendText(text) => {
                if pos > 0 {
                    let prev_id = doc.nodes[parent_id].children[pos - 1];
                    if let NodeData::Text(existing) = &mut doc.nodes[prev_id].data {
                        existing.push_str(&text);
                        return;
                    }
                }
                let text_id = doc.nodes.len();
                doc.nodes.push(Node {
                    parent: Some(parent_id),
                    children: Vec::new(),
                    data: NodeData::Text(text.to_string()),
                });
                doc.nodes[parent_id].children.insert(pos, text_id);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        let mut doc = self.doc.borrow_mut();
        if let NodeData::Element(el) = &mut doc.nodes[*target].data {
            let is_svg = el.qual_name.ns == html5ever::ns!(svg);
            for attr in attrs {
                let k = if is_svg {
                    attr.name.local.to_string()
                } else {
                    attr.name.local.to_ascii_lowercase().to_string()
                };
                if !el
                    .attrs
                    .iter()
                    .any(|(existing, _)| existing.eq_ignore_ascii_case(&k))
                {
                    let v = attr.value.to_string();
                    if k.eq_ignore_ascii_case("id") && el.id.is_none() {
                        let trimmed = v.trim();
                        if !trimmed.is_empty() {
                            el.id = Some(trimmed.to_string());
                        }
                    } else if k.eq_ignore_ascii_case("class") {
                        for cls in v.split_whitespace() {
                            el.classes.push(cls.to_string());
                        }
                    }
                    el.attrs.push((k, v));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        let mut doc = self.doc.borrow_mut();
        self.detach(&mut doc, *target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        let mut doc = self.doc.borrow_mut();
        let children = std::mem::take(&mut doc.nodes[*node].children);
        for child_id in children {
            doc.nodes[child_id].parent = Some(*new_parent);
            doc.nodes[*new_parent].children.push(child_id);
        }
    }
}

fn camel_to_kebab(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for ch in input.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn push_escaped_xml(out: &mut String, input: &str) {
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

/// Distill a cluttered web document into a clean typographic Reader Mode HTML page.
pub fn distill_reader_html(doc: &Document, base: &Url, dark: bool) -> String {
    let title = doc
        .title()
        .unwrap_or_else(|| base.host_str().unwrap_or("Reader View").to_string());
    let mut root_id = doc.root();
    let mut best_score = 0usize;
    for (id, node) in doc.nodes.iter().enumerate() {
        if let NodeData::Element(el) = &node.data {
            if matches!(el.tag.as_str(), "article" | "main")
                || el.attr("role").is_some_and(|r| r.eq_ignore_ascii_case("main"))
            {
                let text = doc.collect_text(&node.children, 0);
                let score = text.trim().len() + if el.tag == "article" { 200 } else { 100 };
                if score > best_score {
                    best_score = score;
                    root_id = id;
                }
            }
        }
    }
    if best_score < 80 {
        for (id, node) in doc.nodes.iter().enumerate() {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "body" {
                    root_id = id;
                    break;
                }
            }
        }
    }

    let mut body_out = String::with_capacity(4096);
    emit_reader_subtree(doc, root_id, base, &mut body_out, 0);
    if body_out.trim().is_empty() {
        body_out.push_str("<p>No readable article content found on this page.</p>");
    }

    let (bg, fg, card, link) = if dark {
        ("#111520", "#e6eaf4", "#181d2b", "#a78bfa")
    } else {
        ("#faf7f0", "#1f232c", "#ffffff", "#5236c7")
    };
    let mut esc_title = String::new();
    push_escaped_xml(&mut esc_title, &title);
    let mut esc_url = String::new();
    push_escaped_xml(&mut esc_url, base.as_str());

    format!(
        r#"<!doctype html><html><head><title>{esc_title} — Reader Mode</title><style>
        body {{ background-color: {bg}; color: {fg}; padding: 36px 20px; line-height: 1.7; font-size: 18px; }}
        article {{ max-width: 740px; margin: 0 auto; background-color: {card}; padding: 32px; border-radius: 10px; }}
        h1, h2, h3 {{ line-height: 1.3; margin: 18px 0 10px 0; }}
        p {{ margin: 12px 0; }}
        blockquote {{ border-left: 3px solid {link}; padding-left: 14px; margin: 14px 0; opacity: 0.9; }}
        pre, code {{ padding: 4px 8px; opacity: 0.92; }}
        a {{ color: {link}; }}
        .meta {{ font-size: 13px; opacity: 0.72; margin-bottom: 18px; }}
        </style></head><body><article>
        <h1>{esc_title}</h1>
        <p class="meta">Nihility Reader Mode · <code>{esc_url}</code> · <a href="nihility://toggle-reader">Exit Reader Mode</a></p>
        {body_out}
        </article></body></html>"#
    )
}

fn is_reader_noise_element(el: &ElementData) -> bool {
    if matches!(
        el.tag.as_str(),
        "nav" | "aside" | "footer" | "form" | "script" | "style" | "noscript" | "svg"
    ) {
        return true;
    }
    el.classes.iter().any(|c| {
        let low = c.to_ascii_lowercase();
        low.contains("ad-")
            || low.contains("advert")
            || low.contains("promo")
            || low.contains("sidebar")
            || low.contains("cookie-banner")
    })
}

fn emit_reader_subtree(
    doc: &Document,
    node_id: NodeId,
    base: &Url,
    out: &mut String,
    depth: usize,
) {
    if depth > 64 || out.len() > 256 * 1024 {
        return;
    }
    let Some(node) = doc.nodes.get(node_id) else {
        return;
    };
    match &node.data {
        NodeData::Text(t) => {
            push_escaped_xml(out, t);
        }
        NodeData::Element(el) => {
            if is_reader_noise_element(el) {
                return;
            }
            match el.tag.as_str() {
                "h1" | "h2" | "h3" | "h4" | "p" | "blockquote" | "pre" | "code" | "ul" | "ol"
                | "li" | "strong" | "em" => {
                    out.push('<');
                    out.push_str(&el.tag);
                    out.push('>');
                    for &ch in &node.children {
                        emit_reader_subtree(doc, ch, base, out, depth + 1);
                    }
                    out.push_str("</");
                    out.push_str(&el.tag);
                    out.push('>');
                }
                "a" => {
                    if let Some(href) = el.attr("href") {
                        if let Ok(abs) = base.join(href.trim()) {
                            if matches!(abs.scheme(), "http" | "https") {
                                out.push_str("<a href=\"");
                                push_escaped_xml(out, abs.as_str());
                                out.push_str("\">");
                                for &ch in &node.children {
                                    emit_reader_subtree(doc, ch, base, out, depth + 1);
                                }
                                out.push_str("</a>");
                                return;
                            }
                        }
                    }
                    for &ch in &node.children {
                        emit_reader_subtree(doc, ch, base, out, depth + 1);
                    }
                }
                "img" => {
                    if let Some(src) = el.attr("src") {
                        if let Ok(abs) = base.join(src.trim()) {
                            if matches!(abs.scheme(), "http" | "https") {
                                out.push_str("<img src=\"");
                                push_escaped_xml(out, abs.as_str());
                                out.push_str("\">");
                            }
                        }
                    }
                }
                _ => {
                    for &ch in &node.children {
                        emit_reader_subtree(doc, ch, base, out, depth + 1);
                    }
                }
            }
        }
        _ => {
            for &ch in &node.children {
                emit_reader_subtree(doc, ch, base, out, depth + 1);
            }
        }
    }
}

/// Parse an HTML5 document into a flat arena DOM.
pub fn parse_html(html: &str) -> Document {
    html5ever::parse_document(DomSink::new(), Default::default())
        .from_utf8()
        .read_from(&mut html.as_bytes())
        .expect("in-memory byte slice read cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_malformed_html_and_extracts_metadata() {
        let html = r#"
            <html><head><title>Nihility Test</title>
            <style>h1 { color: #fff; }</style>
            <link rel="stylesheet" href="/app.css">
            </head>
            <body><div id="main" class="box hero"><p>Hello <a href="/next">World</a>
        "#;
        let doc = parse_html(html);
        assert_eq!(doc.title().as_deref(), Some("Nihility Test"));
        assert_eq!(doc.inline_style_blocks(), vec!["h1 { color: #fff; }"]);

        let base = Url::parse("https://example.com/dir/page.html").unwrap();
        let sheets = doc.external_stylesheet_urls(&base);
        assert_eq!(sheets.len(), 1);
        assert_eq!(sheets[0].as_str(), "https://example.com/app.css");

        let has_main = doc.nodes.iter().any(|n| match &n.data {
            NodeData::Element(el) => {
                el.id.as_deref() == Some("main")
                    && el.classes.contains(&"box".to_string())
                    && el.classes.contains(&"hero".to_string())
            }
            _ => false,
        });
        assert!(has_main);
    }

    #[test]
    fn distills_reader_mode_and_strips_nav_ads() {
        let html = r#"<html><head><title>Deep Rust Article</title></head><body><nav>Home | Login</nav><article><p>First clean paragraph with real content for reading cleanly.</p><div class="ad-banner">Buy now</div></article><footer>Copyright</footer></body></html>"#;
        let doc = parse_html(html);
        let url = Url::parse("https://blog.example/rust").unwrap();
        let reader = distill_reader_html(&doc, &url, true);
        assert!(reader.contains("First clean paragraph"));
        assert!(!reader.contains("Buy now"));
        assert!(!reader.contains("Home | Login"));
        assert!(reader.contains("#111520"));
    }
}
