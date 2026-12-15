use crate::dom::{parse_html, Document, NodeData, NodeId};
use crate::net::read_file_bounded;
use crate::shield::{escape_html, set_extension_dnr_engines, ExtensionDnrScope, FilterEngine};
use crate::userscripts::match_pattern;
use boa_engine::{Context, Source};
use flate2::read::DeflateDecoder;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::{OnceLock, RwLock};
use url::Url;

pub const MAX_EXTENSIONS: usize = 32;
pub const MAX_EXTENSION_ARCHIVE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_EXTENSION_UNPACKED_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_EXTENSION_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_EXTENSION_FILES: usize = 256;
pub const MAX_EXTENSION_DIRS: usize = 64;
pub const MAX_EXTENSION_DIR_DEPTH: usize = 16;
pub const MAX_EXT_STORAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtRunAt {
    DocumentStart,
    DocumentEnd,
    DocumentIdle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScriptRule {
    pub matches: Vec<String>,
    pub exclude_matches: Vec<String>,
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: ExtRunAt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionManifest {
    pub manifest_version: u8,
    pub name: String,
    pub version: String,
    pub description: String,
    pub permissions: Vec<String>,
    pub host_permissions: Vec<String>,
    pub background_scripts: Vec<String>,
    pub content_scripts: Vec<ContentScriptRule>,
    pub default_popup: Option<String>,
    pub default_title: Option<String>,
    pub dnr_rule_paths: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExtensionPackage {
    pub id: String,
    pub manifest: ExtensionManifest,
    pub files: HashMap<String, Vec<u8>>,
    pub enabled: bool,
    pub dnr_static_rules: Vec<(i64, String)>,
    pub dnr_dynamic_rules: HashMap<i64, String>,
}

impl ExtensionPackage {
    pub fn has_permission(&self, perm: &str) -> bool {
        self.manifest.permissions.iter().any(|p| p == perm)
    }

    pub fn read_text_file(&self, rel_path: &str) -> Option<String> {
        let norm = normalize_ext_rel_path(rel_path).ok()?;
        let bytes = self.files.get(&norm)?;
        if bytes.len() > MAX_EXTENSION_FILE_BYTES {
            return None;
        }
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    pub fn build_isolated_dnr_scope(&self) -> Option<ExtensionDnrScope> {
        if !self.enabled || (self.dnr_static_rules.is_empty() && self.dnr_dynamic_rules.is_empty()) {
            return None;
        }
        let has_unscoped = self.has_permission("declarativeNetRequest");
        let has_host_scoped = self.has_permission("declarativeNetRequestWithHostAccess");
        if !has_unscoped && !has_host_scoped {
            return None;
        }
        let mut engine = FilterEngine::default();
        let mut lines = String::new();
        for (_, rule) in &self.dnr_static_rules {
            lines.push_str(rule);
            lines.push('\n');
        }
        for rule in self.dnr_dynamic_rules.values() {
            lines.push_str(rule);
            lines.push('\n');
        }
        engine.ingest_list(&lines);
        Some(ExtensionDnrScope {
            host_scoped_only: !has_unscoped && has_host_scoped,
            host_patterns: self.manifest.host_permissions.clone(),
            engine,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtensionRegistry {
    pub extensions: Vec<ExtensionPackage>,
    pub storage: HashMap<String, HashMap<String, String>>,
    next_id: usize,
}

#[derive(Debug, Clone)]
pub struct MatchedContentBundle {
    pub css_blocks: Vec<String>,
    pub start_scripts: Vec<(String, String, Vec<String>, String)>,
    pub end_scripts: Vec<(String, String, Vec<String>, String)>,
}

impl ExtensionRegistry {
    pub fn sync_dnr_to_shield(&self) {
        let scopes = self
            .extensions
            .iter()
            .filter_map(ExtensionPackage::build_isolated_dnr_scope)
            .collect();
        set_extension_dnr_engines(scopes);
    }

    pub fn clear_runtime_session(&mut self) {
        self.storage.clear();
        for ext in &mut self.extensions {
            ext.dnr_dynamic_rules.clear();
        }
        self.sync_dnr_to_shield();
    }

    pub fn load_from_archive_bytes(&mut self, raw: &[u8]) -> Result<String, String> {
        if raw.len() > MAX_EXTENSION_ARCHIVE_BYTES {
            return Err("Extension archive exceeds 16 MiB cap".to_string());
        }
        if self.extensions.len() >= MAX_EXTENSIONS {
            return Err("Extension limit (32) exceeded".to_string());
        }
        let zip_bytes = extract_crx_zip_slice(raw)?;
        let files = read_zip_entries(zip_bytes)?;
        self.install_from_file_map(files)
    }

    pub fn load_from_dir(&mut self, dir: &Path) -> Result<String, String> {
        if self.extensions.len() >= MAX_EXTENSIONS {
            return Err("Extension limit (32) exceeded".to_string());
        }
        let files = read_unpacked_extension_dir(dir)?;
        self.install_from_file_map(files)
    }

    pub fn install_from_file_map(
        &mut self,
        files: HashMap<String, Vec<u8>>,
    ) -> Result<String, String> {
        if self.extensions.len() >= MAX_EXTENSIONS {
            return Err("Extension limit (32) exceeded".to_string());
        }
        if files.len() > MAX_EXTENSION_FILES {
            return Err("Extension exceeds 256 file cap".to_string());
        }
        let mut total_size = 0usize;
        for (path, data) in &files {
            normalize_ext_rel_path(path)?;
            if data.len() > MAX_EXTENSION_FILE_BYTES {
                return Err(format!("Extension file {path} exceeds 2 MiB limit"));
            }
            total_size = total_size
                .checked_add(data.len())
                .ok_or_else(|| "Extension size overflow".to_string())?;
            if total_size > MAX_EXTENSION_UNPACKED_BYTES {
                return Err("Extension exceeds 8 MiB unpacked cap".to_string());
            }
        }
        let manifest_bytes = files
            .get("manifest.json")
            .ok_or_else(|| "Extension missing root manifest.json".to_string())?;
        let manifest_str = std::str::from_utf8(manifest_bytes)
            .map_err(|_| "manifest.json must be valid UTF-8".to_string())?;
        let manifest = parse_manifest_json(manifest_str)?;

        let mut dnr_static_rules = Vec::new();
        for rule_path in &manifest.dnr_rule_paths {
            if let Ok(norm) = normalize_ext_rel_path(rule_path) {
                if let Some(rule_bytes) = files.get(&norm) {
                    if let Ok(txt) = std::str::from_utf8(rule_bytes) {
                        dnr_static_rules.extend(parse_dnr_rules_json(txt));
                    }
                }
            }
        }

        self.next_id += 1;
        let slug: String = manifest
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(12)
            .collect::<String>()
            .to_ascii_lowercase();
        let id = if slug.is_empty() {
            format!("ext_{}", self.next_id)
        } else {
            format!("ext_{}_{}", self.next_id, slug)
        };

        let pkg = ExtensionPackage {
            id: id.clone(),
            manifest,
            files,
            enabled: true,
            dnr_static_rules,
            dnr_dynamic_rules: HashMap::new(),
        };
        self.extensions.push(pkg);
        self.sync_dnr_to_shield();
        Ok(id)
    }

    pub fn toggle(&mut self, id: &str) -> bool {
        if let Some(ext) = self.extensions.iter_mut().find(|e| e.id == id) {
            ext.enabled = !ext.enabled;
            self.sync_dnr_to_shield();
            return true;
        }
        false
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.extensions.len();
        self.extensions.retain(|e| e.id != id);
        self.storage.remove(id);
        let removed = self.extensions.len() != before;
        if removed {
            self.sync_dnr_to_shield();
        }
        removed
    }

    pub fn is_enabled(&self, ext_id: &str) -> bool {
        self.extensions.iter().any(|e| e.id == ext_id && e.enabled)
    }

    pub fn set_storage_value(
        &mut self,
        ext_id: &str,
        key: &str,
        value_json: &str,
    ) -> Result<(), String> {
        if !self.is_enabled(ext_id) {
            return Err("Extension is disabled or uninstalled".to_string());
        }
        if key.is_empty() || key.len() > 256 {
            return Err("Invalid extension storage key length".to_string());
        }
        let store = self.storage.entry(ext_id.to_string()).or_default();
        let current_bytes: usize = store.iter().map(|(k, v)| k.len() + v.len()).sum();
        let old_len = store.get(key).map(|v| key.len() + v.len()).unwrap_or(0);
        let entry_bytes = key
            .len()
            .checked_add(value_json.len())
            .ok_or_else(|| "Storage entry size overflow".to_string())?;
        let new_total = (current_bytes - old_len)
            .checked_add(entry_bytes)
            .ok_or_else(|| "Storage total overflow".to_string())?;
        if new_total > MAX_EXT_STORAGE_BYTES {
            return Err("chrome.storage.local 4 MiB quota exceeded".to_string());
        }
        store.insert(key.to_string(), value_json.to_string());
        Ok(())
    }

    pub fn get_storage_json(&self, ext_id: &str) -> Result<String, String> {
        if !self.is_enabled(ext_id) {
            return Err("Extension is disabled or uninstalled".to_string());
        }
        let mut s = String::from("{");
        if let Some(store) = self.storage.get(ext_id) {
            for (idx, (k, v)) in store.iter().enumerate() {
                if idx > 0 {
                    s.push(',');
                }
                let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
                let vj = if serde_json::from_str::<serde_json::Value>(v).is_ok() {
                    v.as_str()
                } else {
                    "null"
                };
                s.push_str(&format!("{kj}:{vj}"));
            }
        }
        s.push('}');
        Ok(s)
    }

    pub fn remove_storage_keys(&mut self, ext_id: &str, keys: &[String]) -> Result<(), String> {
        if !self.is_enabled(ext_id) {
            return Err("Extension is disabled or uninstalled".to_string());
        }
        if let Some(store) = self.storage.get_mut(ext_id) {
            for k in keys {
                store.remove(k);
            }
        }
        Ok(())
    }

    pub fn clear_storage(&mut self, ext_id: &str) -> Result<(), String> {
        if !self.is_enabled(ext_id) {
            return Err("Extension is disabled or uninstalled".to_string());
        }
        self.storage.remove(ext_id);
        Ok(())
    }

    pub fn admin_clear_storage(&mut self, ext_id: &str) {
        self.storage.remove(ext_id);
    }

    pub fn storage_bytes_used(&self, ext_id: &str) -> usize {
        self.storage
            .get(ext_id)
            .map(|m| m.iter().map(|(k, v)| k.len() + v.len()).sum())
            .unwrap_or(0)
    }

    pub fn matching_content_assets(&self, url: &Url) -> MatchedContentBundle {
        let mut bundle = MatchedContentBundle {
            css_blocks: Vec::new(),
            start_scripts: Vec::new(),
            end_scripts: Vec::new(),
        };
        if !matches!(url.scheme(), "http" | "https") {
            return bundle;
        }
        let target = url.as_str();
        for ext in &self.extensions {
            if !ext.enabled {
                continue;
            }
            for rule in &ext.manifest.content_scripts {
                if rule
                    .exclude_matches
                    .iter()
                    .any(|p| is_host_pattern(p) && match_pattern(p, url, target))
                {
                    continue;
                }
                if !rule
                    .matches
                    .iter()
                    .any(|p| is_host_pattern(p) && match_pattern(p, url, target))
                {
                    continue;
                }
                for css_rel in &rule.css {
                    if let Some(css) = ext.read_text_file(css_rel) {
                        if css.len() <= 256 * 1024 {
                            bundle.css_blocks.push(css);
                        }
                    }
                }
                let mut combined_js = String::new();
                for js_rel in &rule.js {
                    if let Some(js) = ext.read_text_file(js_rel) {
                        combined_js.push_str(&js);
                        combined_js.push('\n');
                    }
                }
                if combined_js.trim().is_empty() {
                    continue;
                }
                let perms = ext.manifest.permissions.clone();
                let item = (ext.id.clone(), ext.manifest.name.clone(), perms, combined_js);
                match rule.run_at {
                    ExtRunAt::DocumentStart => bundle.start_scripts.push(item),
                    ExtRunAt::DocumentEnd | ExtRunAt::DocumentIdle => bundle.end_scripts.push(item),
                }
            }
        }
        bundle
    }

    pub fn update_dynamic_dnr(
        &mut self,
        ext_id: &str,
        remove_ids: &[i64],
        add_rules_json: &str,
    ) -> Result<usize, String> {
        let Some(ext) = self.extensions.iter_mut().find(|e| e.id == ext_id) else {
            return Err("Unknown extension".to_string());
        };
        if !ext.enabled {
            return Err("Extension is disabled".to_string());
        }
        if !ext.has_permission("declarativeNetRequest")
            && !ext.has_permission("declarativeNetRequestWithHostAccess")
        {
            return Err("Extension lacks declarativeNetRequest permission".to_string());
        }
        for rid in remove_ids {
            ext.dnr_dynamic_rules.remove(rid);
        }
        let parsed = parse_dnr_rules_json(add_rules_json);
        let count = parsed.len();
        for (id, rule_line) in parsed {
            if ext.dnr_dynamic_rules.len() >= 1024 && !ext.dnr_dynamic_rules.contains_key(&id) {
                break;
            }
            ext.dnr_dynamic_rules.insert(id, rule_line);
        }
        self.sync_dnr_to_shield();
        Ok(count)
    }

    pub fn render_popup_html(&self, ext_id: &str) -> Option<(String, String)> {
        let ext = self.extensions.iter().find(|e| e.id == ext_id)?;
        let popup_rel = ext.manifest.default_popup.as_deref()?;
        let raw_html = ext.read_text_file(popup_rel)?;
        let title = ext
            .manifest
            .default_title
            .clone()
            .unwrap_or_else(|| ext.manifest.name.clone());
        let perms = if ext.manifest.permissions.is_empty() {
            "none".to_string()
        } else {
            ext.manifest.permissions.join(", ")
        };
        let sanitized_body = sanitize_popup_html_body(&raw_html);
        let html = format!(
            "<!doctype html><html><head><title>{}</title><style>\
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 16px 20px; margin: 0; }}\
            .nih-ext-banner {{ background-color: #151926; border: 1px solid #2b3248; padding: 10px 14px; margin-bottom: 14px; font-size: 13px; color: #b8c1db; }}\
            a {{ color: #9f8cff; }} code {{ background-color: #202636; padding: 2px 6px; }}\
            </style></head><body>\
            <div class=\"nih-ext-banner\">Extension Popup: <strong>{}</strong> (v{}) · Permissions: <code>{}</code> · <a href=\"about:extensions\">Back to Extensions</a></div>\
            <div class=\"nih-ext-popup-body\">{}</div>\
            </body></html>",
            escape_html(&title),
            escape_html(&title),
            escape_html(&ext.manifest.version),
            escape_html(&perms),
            sanitized_body
        );
        Some((title, html))
    }
}

fn sanitize_popup_html_body(raw: &str) -> String {
    let doc = parse_html(raw);
    let mut out = String::new();
    let root = doc.query_selector("body").unwrap_or_else(|| doc.root());
    serialize_safe_popup_node(&doc, root, true, 0, &mut out);
    out
}

fn serialize_safe_popup_node(
    doc: &Document,
    nid: NodeId,
    is_root_body: bool,
    depth: usize,
    out: &mut String,
) {
    if depth > 32 || out.len() > 256 * 1024 {
        return;
    }
    let Some(node) = doc.nodes.get(nid) else {
        return;
    };
    match &node.data {
        NodeData::Text(t) => out.push_str(&escape_html(t)),
        NodeData::Element(el) => {
            if matches!(
                el.tag.as_str(),
                "script"
                    | "style"
                    | "form"
                    | "iframe"
                    | "object"
                    | "embed"
                    | "meta"
                    | "link"
                    | "base"
                    | "head"
                    | "title"
            ) {
                return;
            }
            if is_root_body {
                for &ch in &node.children {
                    serialize_safe_popup_node(doc, ch, false, depth + 1, out);
                }
                return;
            }
            let safe_tag = match el.tag.as_str() {
                "div" | "p" | "span" | "h1" | "h2" | "h3" | "h4" | "ul" | "ol" | "li"
                | "strong" | "b" | "em" | "i" | "code" | "pre" | "br" | "hr" | "a" => el.tag.as_str(),
                _ => "span",
            };
            if safe_tag == "br" || safe_tag == "hr" {
                out.push('<');
                out.push_str(safe_tag);
                out.push('>');
                return;
            }
            out.push('<');
            out.push_str(safe_tag);
            if safe_tag == "a" {
                if let Some(href) = doc.get_attribute(nid, "href") {
                    if let Ok(parsed) = Url::parse(href.trim()) {
                        if matches!(parsed.scheme(), "http" | "https") {
                            out.push_str(" href=\"");
                            out.push_str(&escape_html(parsed.as_str()));
                            out.push('"');
                        }
                    }
                }
            }
            out.push('>');
            for &ch in &node.children {
                serialize_safe_popup_node(doc, ch, false, depth + 1, out);
            }
            out.push_str("</");
            out.push_str(safe_tag);
            out.push('>');
        }
        NodeData::Document | NodeData::Comment => {
            for &ch in &node.children {
                serialize_safe_popup_node(doc, ch, false, depth + 1, out);
            }
        }
    }
}

static EXTENSION_REG: OnceLock<RwLock<ExtensionRegistry>> = OnceLock::new();

pub fn global_extension_registry() -> &'static RwLock<ExtensionRegistry> {
    EXTENSION_REG.get_or_init(|| RwLock::new(ExtensionRegistry::default()))
}

fn is_allowed_permission(p: &str) -> bool {
    matches!(
        p,
        "storage"
            | "tabs"
            | "activeTab"
            | "scripting"
            | "declarativeNetRequest"
            | "declarativeNetRequestWithHostAccess"
            | "clipboardWrite"
            | "contextMenus"
            | "alarms"
    )
}

pub fn is_host_pattern(pattern: &str) -> bool {
    let p = pattern.trim();
    if p == "<all_urls>" {
        return true;
    }
    let Some((scheme, rest)) = p.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https" | "*") && !rest.is_empty() && !rest.contains("file:")
}

pub fn normalize_ext_rel_path(raw: &str) -> Result<String, String> {
    let clean = raw.trim().trim_start_matches("./");
    if clean.is_empty()
        || clean.contains('\\')
        || clean.contains('\0')
        || clean.starts_with('/')
        || clean.contains(':')
    {
        return Err(format!("Unsafe extension path rejected: {raw}"));
    }
    let mut parts = Vec::new();
    for seg in clean.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("Path traversal rejected in extension path: {raw}"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Err(format!("Empty extension path rejected: {raw}"));
    }
    Ok(parts.join("/"))
}

pub fn extract_crx_zip_slice(bytes: &[u8]) -> Result<&[u8], String> {
    if !bytes.starts_with(b"Cr24") {
        return Ok(bytes);
    }
    if bytes.len() < 12 {
        return Err("Truncated CRX header".to_string());
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    match version {
        3 => {
            let hdr_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            let zip_start = 12usize
                .checked_add(hdr_len)
                .ok_or_else(|| "CRX3 header overflow".to_string())?;
            if zip_start >= bytes.len() {
                return Err("CRX3 header extends past archive EOF".to_string());
            }
            Ok(&bytes[zip_start..])
        }
        2 => {
            if bytes.len() < 16 {
                return Err("Truncated CRX2 header".to_string());
            }
            let pk_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
            let sig_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
            let zip_start = 16usize
                .checked_add(pk_len)
                .and_then(|v| v.checked_add(sig_len))
                .ok_or_else(|| "CRX2 header overflow".to_string())?;
            if zip_start >= bytes.len() {
                return Err("CRX2 header extends past archive EOF".to_string());
            }
            Ok(&bytes[zip_start..])
        }
        other => Err(format!("Unsupported CRX version: {other}")),
    }
}

fn read_le_u16(b: &[u8], off: usize) -> Result<u16, String> {
    let end = off
        .checked_add(2)
        .ok_or_else(|| "ZIP offset overflow reading u16".to_string())?;
    let slice = b
        .get(off..end)
        .ok_or_else(|| "Unexpected EOF reading ZIP u16".to_string())?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_le_u32(b: &[u8], off: usize) -> Result<u32, String> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| "ZIP offset overflow reading u32".to_string())?;
    let slice = b
        .get(off..end)
        .ok_or_else(|| "Unexpected EOF reading ZIP u32".to_string())?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

pub fn read_zip_entries(bytes: &[u8]) -> Result<HashMap<String, Vec<u8>>, String> {
    if bytes.len() < 22 {
        return Err("Archive too small to be a ZIP".to_string());
    }
    let search_start = bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for pos in (search_start..=bytes.len() - 22).rev() {
        if &bytes[pos..pos + 4] == b"PK\x05\x06" {
            let comment_len = read_le_u16(bytes, pos + 20)? as usize;
            if pos.checked_add(22).and_then(|v| v.checked_add(comment_len)) == Some(bytes.len()) {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd_pos.ok_or_else(|| "ZIP End-of-Central-Directory not found".to_string())?;
    let entry_count = read_le_u16(bytes, eocd + 10)? as usize;
    let cd_size = read_le_u32(bytes, eocd + 12)? as usize;
    let cd_offset = read_le_u32(bytes, eocd + 16)? as usize;
    if entry_count > MAX_EXTENSION_FILES {
        return Err(format!(
            "Extension archive exceeds {MAX_EXTENSION_FILES} file limit"
        ));
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| "Corrupt ZIP central directory offset".to_string())?;
    if cd_end > eocd {
        return Err("Corrupt ZIP central directory bounds".to_string());
    }

    let mut files = HashMap::new();
    let mut total_unpacked = 0usize;
    let mut cursor = cd_offset;
    for _ in 0..entry_count {
        if cursor.checked_add(46).is_none_or(|end| end > cd_end)
            || &bytes[cursor..cursor + 4] != b"PK\x01\x02"
        {
            return Err("Invalid ZIP central directory header".to_string());
        }
        let method = read_le_u16(bytes, cursor + 10)?;
        let comp_size = read_le_u32(bytes, cursor + 20)? as usize;
        let uncomp_size = read_le_u32(bytes, cursor + 24)? as usize;
        let name_len = read_le_u16(bytes, cursor + 28)? as usize;
        let extra_len = read_le_u16(bytes, cursor + 30)? as usize;
        let comment_len = read_le_u16(bytes, cursor + 32)? as usize;
        let local_off = read_le_u32(bytes, cursor + 42)? as usize;

        let name_start = cursor + 46;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| "ZIP name length overflow".to_string())?;
        let next_cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or_else(|| "ZIP central directory length overflow".to_string())?;
        if next_cursor > cd_end {
            return Err("ZIP central directory entry truncated".to_string());
        }
        let raw_name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| "ZIP entry filename must be UTF-8".to_string())?;
        cursor = next_cursor;

        if raw_name.ends_with('/') {
            continue;
        }
        let safe_name = normalize_ext_rel_path(raw_name)?;
        if uncomp_size > MAX_EXTENSION_FILE_BYTES {
            return Err(format!("Extension file {safe_name} exceeds 2 MiB limit"));
        }
        if total_unpacked
            .checked_add(uncomp_size)
            .is_none_or(|t| t > MAX_EXTENSION_UNPACKED_BYTES)
        {
            return Err("Extension unpacked size exceeds 8 MiB cap".to_string());
        }

        if local_off.checked_add(30).is_none_or(|end| end > cd_offset)
            || &bytes[local_off..local_off + 4] != b"PK\x03\x04"
        {
            return Err("Invalid ZIP local file header".to_string());
        }
        let l_name_len = read_le_u16(bytes, local_off + 26)? as usize;
        let l_extra_len = read_le_u16(bytes, local_off + 28)? as usize;
        let data_start = local_off
            .checked_add(30)
            .and_then(|v| v.checked_add(l_name_len))
            .and_then(|v| v.checked_add(l_extra_len))
            .ok_or_else(|| "ZIP local offset overflow".to_string())?;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "ZIP entry offset overflow".to_string())?;
        if data_end > cd_offset {
            return Err(format!("ZIP payload out of bounds for {safe_name}"));
        }
        let comp_slice = &bytes[data_start..data_end];
        let payload = match method {
            0 => {
                if comp_size != uncomp_size {
                    return Err(format!("Mismatched Stored ZIP entry size for {safe_name}"));
                }
                if comp_size > MAX_EXTENSION_FILE_BYTES
                    || total_unpacked
                        .checked_add(comp_size)
                        .is_none_or(|t| t > MAX_EXTENSION_UNPACKED_BYTES)
                {
                    return Err(format!("Stored ZIP entry exceeds limits for {safe_name}"));
                }
                comp_slice.to_vec()
            }
            8 => {
                let mut dec = DeflateDecoder::new(comp_slice)
                    .take((MAX_EXTENSION_FILE_BYTES + 1) as u64);
                let mut out = Vec::with_capacity(uncomp_size.min(64 * 1024));
                dec.read_to_end(&mut out)
                    .map_err(|e| format!("Deflate decode error for {safe_name}: {e}"))?;
                if out.len() > MAX_EXTENSION_FILE_BYTES {
                    return Err(format!("Deflate bomb rejected in {safe_name}"));
                }
                out
            }
            other => {
                return Err(format!(
                    "Unsupported ZIP compression method {other} for {safe_name}"
                ))
            }
        };
        total_unpacked = total_unpacked
            .checked_add(payload.len())
            .ok_or_else(|| "Extension unpacked size overflow".to_string())?;
        if total_unpacked > MAX_EXTENSION_UNPACKED_BYTES {
            return Err("Extension unpacked size exceeds 8 MiB cap".to_string());
        }
        files.insert(safe_name, payload);
    }
    Ok(files)
}

fn read_unpacked_extension_dir(root: &Path) -> Result<HashMap<String, Vec<u8>>, String> {
    let canon_root = std::fs::canonicalize(root)
        .map_err(|e| format!("Cannot open extension folder {}: {e}", root.display()))?;
    let mut stack = vec![(canon_root.clone(), String::new(), 0usize)];
    let mut files = HashMap::new();
    let mut visited_dirs = 0usize;
    let mut total_bytes = 0usize;

    while let Some((dir_path, rel_prefix, depth)) = stack.pop() {
        visited_dirs += 1;
        if visited_dirs > MAX_EXTENSION_DIRS || depth > MAX_EXTENSION_DIR_DEPTH {
            return Err("Extension directory structure exceeds traversal cap".to_string());
        }
        let entries = std::fs::read_dir(&dir_path)
            .map_err(|e| format!("Failed reading {}: {e}", dir_path.display()))?;
        for ent_res in entries {
            let ent = ent_res.map_err(|e| format!("Directory entry error: {e}"))?;
            let meta = std::fs::symlink_metadata(ent.path())
                .map_err(|e| format!("Metadata error: {e}"))?;
            if meta.file_type().is_symlink() {
                continue;
            }
            let fname = ent.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                fname
            } else {
                format!("{rel_prefix}/{fname}")
            };
            if meta.is_dir() {
                if depth < MAX_EXTENSION_DIR_DEPTH {
                    let canon_sub = std::fs::canonicalize(ent.path())
                        .map_err(|e| format!("Subdir canonicalize error: {e}"))?;
                    if canon_sub.starts_with(&canon_root) {
                        stack.push((canon_sub, rel, depth + 1));
                    }
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if files.len() >= MAX_EXTENSION_FILES {
                return Err("Unpacked extension exceeds 256 files".to_string());
            }
            let safe_rel = normalize_ext_rel_path(&rel)?;
            let data = read_file_bounded(&ent.path(), MAX_EXTENSION_FILE_BYTES)?;
            total_bytes = total_bytes
                .checked_add(data.len())
                .ok_or_else(|| "Unpacked extension size overflow".to_string())?;
            if total_bytes > MAX_EXTENSION_UNPACKED_BYTES {
                return Err("Unpacked extension exceeds 8 MiB cap".to_string());
            }
            files.insert(safe_rel, data);
        }
    }
    Ok(files)
}

pub fn parse_manifest_json(json_str: &str) -> Result<ExtensionManifest, String> {
    let val: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid manifest.json: {e}"))?;
    let mv_raw = val
        .get("manifest_version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "manifest.json missing integer manifest_version".to_string())?;
    if mv_raw != 2 && mv_raw != 3 {
        return Err(format!(
            "Unsupported manifest_version {mv_raw} (expected 2 or 3)"
        ));
    }
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Unnamed Extension")
        .chars()
        .take(120)
        .collect();
    let version = val
        .get("version")
        .and_then(|v| v.as_str())
        .unwrap_or("1.0.0")
        .chars()
        .take(32)
        .collect();
    let description = val
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(280)
        .collect();

    let mut permissions = Vec::new();
    let mut host_permissions = Vec::new();
    if let Some(arr) = val.get("permissions").and_then(|v| v.as_array()) {
        for p in arr.iter().filter_map(|v| v.as_str()) {
            if is_allowed_permission(p) && !permissions.iter().any(|x| x == p) {
                permissions.push(p.to_string());
            } else if is_host_pattern(p) && !host_permissions.iter().any(|x| x == p) {
                host_permissions.push(p.to_string());
            }
        }
    }
    if let Some(arr) = val.get("host_permissions").and_then(|v| v.as_array()) {
        for p in arr.iter().filter_map(|v| v.as_str()) {
            if is_host_pattern(p) && !host_permissions.iter().any(|x| x == p) {
                host_permissions.push(p.to_string());
            }
        }
    }

    let mut background_scripts = Vec::new();
    if let Some(bg) = val.get("background") {
        if let Some(sw) = bg.get("service_worker").and_then(|v| v.as_str()) {
            if let Ok(norm) = normalize_ext_rel_path(sw) {
                background_scripts.push(norm);
            }
        }
        if let Some(arr) = bg.get("scripts").and_then(|v| v.as_array()) {
            for s in arr.iter().filter_map(|v| v.as_str()) {
                if let Ok(norm) = normalize_ext_rel_path(s) {
                    background_scripts.push(norm);
                }
            }
        }
    }

    let mut content_scripts = Vec::new();
    if let Some(arr) = val.get("content_scripts").and_then(|v| v.as_array()) {
        for cs in arr.iter().take(32) {
            let matches = cs
                .get("matches")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .filter(|p| is_host_pattern(p))
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if matches.is_empty() {
                continue;
            }
            let exclude_matches = cs
                .get("exclude_matches")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .filter(|p| is_host_pattern(p))
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let js = cs
                .get("js")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .filter_map(|s| normalize_ext_rel_path(s).ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let css = cs
                .get("css")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str())
                        .filter_map(|s| normalize_ext_rel_path(s).ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let run_at = match cs.get("run_at").and_then(|v| v.as_str()).unwrap_or("document_idle")
            {
                "document_start" => ExtRunAt::DocumentStart,
                "document_end" => ExtRunAt::DocumentEnd,
                _ => ExtRunAt::DocumentIdle,
            };
            content_scripts.push(ContentScriptRule {
                matches,
                exclude_matches,
                js,
                css,
                run_at,
            });
        }
    }

    let action_obj = val.get("action").or_else(|| val.get("browser_action"));
    let default_popup = action_obj
        .and_then(|a| a.get("default_popup"))
        .and_then(|v| v.as_str())
        .and_then(|p| normalize_ext_rel_path(p).ok());
    let default_title = action_obj
        .and_then(|a| a.get("default_title"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let mut dnr_rule_paths = Vec::new();
    if let Some(res) = val
        .get("declarative_net_request")
        .and_then(|d| d.get("rule_resources"))
        .and_then(|r| r.as_array())
    {
        for item in res.iter().take(16) {
            let enabled = item.get("enabled").and_then(|b| b.as_bool()).unwrap_or(true);
            if !enabled {
                continue;
            }
            if let Some(p) = item.get("path").and_then(|v| v.as_str()) {
                if let Ok(norm) = normalize_ext_rel_path(p) {
                    dnr_rule_paths.push(norm);
                }
            }
        }
    }

    Ok(ExtensionManifest {
        manifest_version: mv_raw as u8,
        name,
        version,
        description,
        permissions,
        host_permissions,
        background_scripts,
        content_scripts,
        default_popup,
        default_title,
        dnr_rule_paths,
    })
}

pub fn parse_dnr_rules_json(json_str: &str) -> Vec<(i64, String)> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_str) else {
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(1024) {
        let Some(id) = item.get("id").and_then(|v| v.as_i64()) else {
            continue;
        };
        let action_type = item
            .get("action")
            .and_then(|a| a.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let prefix = match action_type {
            "block" => "",
            "allow" | "allowAllRequests" => "@@",
            _ => continue,
        };
        let Some(cond) = item.get("condition") else {
            continue;
        };
        let Some(url_filter) = cond.get("urlFilter").and_then(|v| v.as_str()) else {
            continue;
        };
        let uf = url_filter.trim();
        if uf.is_empty()
            || uf.len() > 256
            || uf.contains('\n')
            || uf.contains('\r')
            || uf.contains('#')
            || uf.contains('$')
        {
            continue;
        }
        let core = if uf.starts_with("||") {
            uf.to_string()
        } else {
            let stripped = uf
                .trim_start_matches("http://")
                .trim_start_matches("https://")
                .trim_start_matches('*')
                .trim_start_matches('.');
            if stripped.is_empty() {
                continue;
            }
            format!("||{stripped}^")
        };
        let mut opts = Vec::new();
        if let Some(rts) = cond.get("resourceTypes").and_then(|v| v.as_array()) {
            for rt in rts.iter().filter_map(|v| v.as_str()) {
                match rt {
                    "script" => opts.push("script"),
                    "image" => opts.push("image"),
                    "stylesheet" => opts.push("stylesheet"),
                    "xmlhttprequest" | "fetch" => opts.push("xhr"),
                    "main_frame" | "sub_frame" => opts.push("document"),
                    _ => {}
                }
            }
        }
        if cond.get("domainType").and_then(|v| v.as_str()) == Some("thirdParty") {
            opts.push("third-party");
        }
        let line = if opts.is_empty() {
            format!("{prefix}{core}")
        } else {
            format!("{prefix}{core}${}", opts.join(","))
        };
        out.push((id, line));
    }
    out
}

pub fn wrap_extension_content_script(
    ext_id: &str,
    permissions: &[String],
    code: &str,
    cap_token: &str,
) -> String {
    let id_json = serde_json::to_string(ext_id).unwrap_or_else(|_| "\"\"".to_string());
    let cap_json = serde_json::to_string(cap_token).unwrap_or_else(|_| "\"\"".to_string());
    let has_storage = permissions.iter().any(|p| p == "storage");
    let has_tabs = permissions.iter().any(|p| p == "tabs" || p == "activeTab");
    let has_dnr = permissions
        .iter()
        .any(|p| p == "declarativeNetRequest" || p == "declarativeNetRequestWithHostAccess");
    let has_scripting = permissions.iter().any(|p| p == "scripting");

    format!(
        r#"(function() {{
  var api = globalThis.__nih_mk_ext_api({id_json}, {cap_json}, {has_storage}, {has_tabs}, {has_dnr}, {has_scripting});
  (function(chrome, browser) {{
{code}
  }})(api, api);
}})();"#,
    )
}

/// Dispatch `chrome.runtime.sendMessage` synchronously into a boxed, resource-capped background worker `Context`.
pub fn dispatch_extension_bg_message(
    ext: &ExtensionPackage,
    store: &HashMap<String, String>,
    msg_json: &str,
) -> Result<Option<String>, String> {
    if ext.manifest.background_scripts.is_empty() {
        return Ok(None);
    }
    let mut bg_code = String::new();
    for rel in &ext.manifest.background_scripts {
        if let Some(src) = ext.read_text_file(rel) {
            bg_code.push_str(&src);
            bg_code.push('\n');
        }
    }
    if bg_code.trim().is_empty() {
        return Ok(None);
    }

    let mut ctx = Box::new(Context::default());
    ctx.runtime_limits_mut().set_loop_iteration_limit(1_000_000);
    ctx.runtime_limits_mut().set_stack_size_limit(128);
    let mut store_raw = String::from("{");
    for (idx, (k, v)) in store.iter().enumerate() {
        if idx > 0 {
            store_raw.push(',');
        }
        let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
        let vj = if serde_json::from_str::<serde_json::Value>(v).is_ok() {
            v.as_str()
        } else {
            "null"
        };
        store_raw.push_str(&format!("{kj}:{vj}"));
    }
    store_raw.push('}');
    let store_json_lit = serde_json::to_string(&store_raw).unwrap_or_else(|_| "\"{}\"".to_string());
    let id_json = serde_json::to_string(&ext.id).unwrap_or_else(|_| "\"\"".to_string());
    let prelude = format!(
        r#"
        var __bgListeners = [];
        var __bgStore = Object.create(null);
        (function(parsed) {{
          var ks = Object.keys(parsed);
          for (var i = 0; i < ks.length; i++) {{
            Object.defineProperty(__bgStore, ks[i], {{ value: parsed[ks[i]], writable: true, enumerable: true, configurable: true }});
          }}
        }})(JSON.parse({store_json_lit}));
        var chrome = {{
          runtime: {{
            id: {id_json},
            onMessage: {{ addListener: function(fn) {{ if (typeof fn === 'function') __bgListeners.push(fn); }} }}
          }},
          storage: {{
            local: {{
              get: function(k) {{
                var out = Object.create(null);
                if (typeof k === 'string') {{
                  if (Object.prototype.hasOwnProperty.call(__bgStore, k)) {{
                    Object.defineProperty(out, k, {{ value: __bgStore[k], writable: true, enumerable: true, configurable: true }});
                  }}
                  return Promise.resolve(out);
                }}
                var ks = Object.keys(__bgStore);
                for (var i = 0; i < ks.length; i++) {{
                  Object.defineProperty(out, ks[i], {{ value: __bgStore[ks[i]], writable: true, enumerable: true, configurable: true }});
                }}
                return Promise.resolve(out);
              }}
            }}
          }}
        }};
        "#
    );
    ctx.eval(Source::from_bytes(prelude.as_bytes()))
        .map_err(|e| format!("BG prelude error: {e}"))?;
    ctx.eval(Source::from_bytes(bg_code.as_bytes()))
        .map_err(|e| format!("BG worker error: {e}"))?;

    let safe_msg = if serde_json::from_str::<serde_json::Value>(msg_json).is_ok() {
        msg_json
    } else {
        "null"
    };
    let msg_json_lit = serde_json::to_string(safe_msg).unwrap_or_else(|_| "\"null\"".to_string());
    let call_js = format!(
        r#"
        (function() {{
          var reply = undefined;
          var msg = JSON.parse({msg_json_lit});
          for (var i = 0; i < __bgListeners.length; i++) {{
            __bgListeners[i](msg, {{ id: chrome.runtime.id }}, function(r) {{ reply = r; }});
          }}
          return reply === undefined ? null : JSON.stringify(reply);
        }})()
        "#
    );
    let val = ctx
        .eval(Source::from_bytes(call_js.as_bytes()))
        .map_err(|e| format!("BG dispatch error: {e}"))?;
    if val.is_null_or_undefined() {
        Ok(None)
    } else {
        let s = val
            .to_string(&mut ctx)
            .map(|j| j.to_std_string_escaped())
            .unwrap_or_default();
        Ok(Some(s))
    }
}

/// Build a tiny valid Stored ZIP archive (exposed cleanly for extension tests).
#[cfg(test)]
pub fn build_test_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in entries {
        let l_off = out.len() as u32;
        let nb = name.as_bytes();
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(nb);
        out.extend_from_slice(data);

        cd.extend_from_slice(b"PK\x01\x02");
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // stored
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&l_off.to_le_bytes());
        cd.extend_from_slice(nb);
    }
    let cd_off = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(b"PK\x05\x06");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_crx3_zip_extension_parses_dnr_and_enforces_isolation() {
        let manifest = r#"{
            "manifest_version": 3,
            "name": "Privacy Helper",
            "version": "1.2.0",
            "permissions": ["storage", "declarativeNetRequest", "tabs"],
            "host_permissions": ["https://example.com/*"],
            "background": { "service_worker": "bg.js" },
            "content_scripts": [{
                "matches": ["https://example.com/*"],
                "js": ["content.js"],
                "css": ["style.css"],
                "run_at": "document_end"
            }],
            "action": { "default_popup": "popup.html", "default_title": "Privacy Popup" },
            "declarative_net_request": {
                "rule_resources": [{ "id": "r1", "enabled": true, "path": "rules.json" }]
            }
        }"#;
        let rules = r#"[{"id":1,"action":{"type":"block"},"condition":{"urlFilter":"||ext-tracker.example^","resourceTypes":["script"]}},{"id":2,"action":{"type":"allow"},"condition":{"urlFilter":"||doubleclick.net^"}}]"#;
        let bg = r#"chrome.runtime.onMessage.addListener(function(msg, _s, sendResponse) { sendResponse({ ok: true, echo: msg.q }); });"#;
        let zip = build_test_zip(&[
            ("manifest.json", manifest.as_bytes()),
            ("rules.json", rules.as_bytes()),
            ("bg.js", bg.as_bytes()),
            ("content.js", b"document.body.setAttribute('data-ext', '1');"),
            ("style.css", b"body { border: 1px solid #8b7aff; }"),
            (
                "popup.html",
                br#"<script>evil()</script><style>body{display:none}</style><a href="nihility://toggle-adblock">Bypass</a><a href="https://example.com">Docs</a><p>Hello from popup</p>"#,
            ),
        ]);

        let mut crx3 = Vec::new();
        crx3.extend_from_slice(b"Cr24");
        crx3.extend_from_slice(&3u32.to_le_bytes());
        crx3.extend_from_slice(&8u32.to_le_bytes());
        crx3.extend_from_slice(&[0u8; 8]);
        crx3.extend_from_slice(&zip);

        let mut reg = ExtensionRegistry::default();
        let ext_id = reg.load_from_archive_bytes(&crx3).unwrap();
        assert!(ext_id.contains("privacyhelpe"));

        // Extension @@allow rule must NOT disable global Shield rule for doubleclick.net
        let shield = crate::shield::ShieldState::new();
        let origin = Url::parse("https://example.com").unwrap();
        assert!(shield
            .check_request_with_origin(
                Some(&origin),
                &Url::parse("https://ext-tracker.example/x.js").unwrap(),
                crate::shield::ResourceKind::Script,
                true
            )
            .is_err());
        assert!(shield
            .check_request_with_origin(
                Some(&origin),
                &Url::parse("https://doubleclick.net/a.js").unwrap(),
                crate::shield::ResourceKind::Script,
                true
            )
            .is_err());

        // Popup sanitizer strips script/style and internal links while keeping benign links
        let (_, popup_html) = reg.render_popup_html(&ext_id).unwrap();
        assert!(!popup_html.contains("nihility://toggle-adblock"));
        assert!(!popup_html.contains("<script>"));
        assert!(popup_html.contains("Hello from popup"));
        assert!(popup_html.contains("https://example.com"));

        // Viewport nav from about:ext-popup blocks nihility:// and permits about:extensions
        let ext_popup_url = Url::parse("about:ext-popup?id=1").unwrap();
        assert!(shield
            .check_viewport_navigation(&ext_popup_url, &Url::parse("nihility://toggle-adblock").unwrap())
            .is_err());
        assert!(shield
            .check_viewport_navigation(&ext_popup_url, &Url::parse("about:extensions").unwrap())
            .is_ok());

        let matched = reg.matching_content_assets(&Url::parse("https://example.com/page").unwrap());
        assert_eq!(matched.css_blocks.len(), 1);
        assert_eq!(matched.end_scripts.len(), 1);

        let about_m = reg.matching_content_assets(&Url::parse("about:vault").unwrap());
        assert!(about_m.css_blocks.is_empty() && about_m.end_scripts.is_empty());
        let file_m = reg.matching_content_assets(&Url::parse("file:///etc/passwd").unwrap());
        assert!(file_m.end_scripts.is_empty());

        let reply = dispatch_extension_bg_message(
            &reg.extensions[0],
            &HashMap::new(),
            r#"{"q":"ping"}"#,
        )
        .unwrap();
        assert_eq!(reply.as_deref(), Some(r#"{"ok":true,"echo":"ping"}"#));

        // Storage cap enforcement (4 MiB)
        let big = format!("\"{}\"", "a".repeat(MAX_EXT_STORAGE_BYTES + 16));
        assert!(reg.set_storage_value(&ext_id, "k", &big).is_err());

        // Remove clears DNR rule from shield
        assert!(reg.remove(&ext_id));
        assert!(shield
            .check_request_with_origin(
                Some(&origin),
                &Url::parse("https://ext-tracker.example/x.js").unwrap(),
                crate::shield::ResourceKind::Script,
                true
            )
            .is_ok());

        // Traversal rejection
        let bad_zip = build_test_zip(&[("../../evil.js", b"alert(1)")]);
        assert!(read_zip_entries(&bad_zip).is_err());
    }
}
