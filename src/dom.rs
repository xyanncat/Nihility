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
        self.write_svg_node(node_id, 0, &mut buf, 256 * 1024);
        if buf.is_empty() {
            None
        } else {
            Some(buf)
        }
    }

    fn write_svg_node(&self, node_id: NodeId, depth: usize, out: &mut String, max_bytes: usize) {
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
                if el.tag.eq_ignore_ascii_case("svg")
                    && !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("xmlns"))
                {
                    out.push_str(r#" xmlns="http://www.w3.org/2000/svg""#);
                }
                for (k, v) in &el.attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    push_escaped_xml(out, v);
                    out.push('"');
                }
                if node.children.is_empty() {
                    out.push_str("/>");
                    return;
                }
                out.push('>');
                for &child_id in &node.children {
                    self.write_svg_node(child_id, depth + 1, out, max_bytes);
                }
                out.push_str("</");
                out.push_str(&el.tag);
                out.push('>');
            }
            NodeData::Text(t) => {
                push_escaped_xml(out, t);
            }
            NodeData::Document | NodeData::Comment => {}
        }
    }

    /// Collect readable inline text inside `node_id` up to `max_chars` (for DevTools inspector).
    pub fn node_text_preview(&self, node_id: NodeId, max_chars: usize) -> String {
        let mut out = String::new();
        for &child in &self.nodes[node_id].children {
            if let NodeData::Text(t) = &self.nodes[child].data {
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
}
