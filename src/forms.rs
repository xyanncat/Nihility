use crate::dom::{Document, ElementData, NodeData, NodeId, MAX_DOM_DEPTH};
use crate::importer::VaultEntry;
use std::collections::HashMap;
use url::Url;
use zeroize::Zeroize;

pub const MAX_FORM_INPUT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormControlKind {
    Text,
    Password,
    Textarea,
    Checkbox,
    SubmitButton,
    File,
}

#[derive(Debug, Clone)]
pub struct FormControlValue {
    pub kind: FormControlKind,
    pub text: String,
    pub checked: bool,
    pub placeholder: String,
    pub label: String,
    pub uploaded_file: Option<(String, Vec<u8>)>,
}

impl Drop for FormControlValue {
    fn drop(&mut self) {
        if self.kind == FormControlKind::Password {
            self.text.zeroize();
        }
    }
}

#[derive(Debug, Clone)]
pub struct AutofillCandidate {
    pub username_node: Option<NodeId>,
    pub password_node: Option<NodeId>,
    pub username: String,
    pub password: String,
}

impl Drop for AutofillCandidate {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormMethod {
    Get,
    Post,
}

#[derive(Debug, Clone)]
pub struct FormSubmission {
    pub action_url: Url,
    pub method: FormMethod,
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Default, Clone)]
pub struct FormState {
    pub controls: HashMap<NodeId, FormControlValue>,
    pub focused: Option<NodeId>,
    pub autofill: Option<AutofillCandidate>,
}

impl FormState {
    pub fn wipe_sensitive(&mut self) {
        for ctrl in self.controls.values_mut() {
            if ctrl.kind == FormControlKind::Password {
                ctrl.text.zeroize();
            }
        }
        if let Some(mut cand) = self.autofill.take() {
            cand.password.zeroize();
        }
    }

    pub fn reset(&mut self) {
        self.wipe_sensitive();
        self.controls.clear();
        self.focused = None;
    }

    /// Populate controls from `doc`, syncing latest DOM values/checked state across layout passes.
    pub fn sync_from_dom(&mut self, doc: &Document) {
        let mut next = HashMap::new();
        for (id, node) in doc.nodes.iter().enumerate() {
            let NodeData::Element(el) = &node.data else {
                continue;
            };
            let Some(kind) = classify_control(el) else {
                continue;
            };
            let text = match el.tag.as_str() {
                "textarea" => {
                    if let Some(v_attr) = el.attr("value") {
                        v_attr.to_string()
                    } else {
                        collect_node_plain_text(doc, id)
                    }
                }
                _ => el.attr("value").unwrap_or("").to_string(),
            };
            let label = match el.tag.as_str() {
                "button" => {
                    let t = collect_node_plain_text(doc, id);
                    if t.trim().is_empty() {
                        el.attr("value").unwrap_or("Submit").to_string()
                    } else {
                        t
                    }
                }
                _ => el.attr("value").unwrap_or("Submit").to_string(),
            };
            let checked = el.attr("checked").is_some();
            let placeholder = el.attr("placeholder").unwrap_or("").to_string();
            let existing = self.controls.get(&id);
            let merged_text = if let Some(prev) = existing {
                if prev.kind == kind && text.is_empty() && self.focused == Some(id) {
                    prev.text.clone()
                } else {
                    text
                }
            } else {
                text
            };
            next.insert(
                id,
                FormControlValue {
                    kind,
                    text: merged_text,
                    checked,
                    placeholder,
                    label,
                    uploaded_file: existing.and_then(|e| e.uploaded_file.clone()),
                },
            );
        }
        self.controls = next;
        if let Some(fid) = self.focused {
            if !self.controls.contains_key(&fid) {
                self.focused = None;
            }
        }
    }

    pub fn focus_control(&mut self, node_id: NodeId) {
        if self.controls.contains_key(&node_id) {
            self.focused = Some(node_id);
        }
    }

    pub fn set_uploaded_file(&mut self, node_id: NodeId, fake_path: String, name: String, bytes: Vec<u8>) {
        if let Some(ctrl) = self.controls.get_mut(&node_id) {
            if ctrl.kind == FormControlKind::File {
                ctrl.text = fake_path;
                ctrl.label = format!("File: {name}");
                ctrl.uploaded_file = Some((name, bytes));
            }
        }
    }

    pub fn toggle_checkbox(&mut self, node_id: NodeId) {
        if let Some(ctrl) = self.controls.get_mut(&node_id) {
            if ctrl.kind == FormControlKind::Checkbox {
                ctrl.checked = !ctrl.checked;
            }
        }
    }

    pub fn push_text_to_focused(&mut self, s: &str) -> bool {
        let Some(fid) = self.focused else {
            return false;
        };
        let Some(ctrl) = self.controls.get_mut(&fid) else {
            return false;
        };
        if !matches!(
            ctrl.kind,
            FormControlKind::Text | FormControlKind::Password | FormControlKind::Textarea
        ) {
            return false;
        }
        if ctrl.text.len() + s.len() > MAX_FORM_INPUT_BYTES {
            return false;
        }
        ctrl.text.push_str(s);
        true
    }

    pub fn backspace_focused(&mut self) -> bool {
        let Some(fid) = self.focused else {
            return false;
        };
        let Some(ctrl) = self.controls.get_mut(&fid) else {
            return false;
        };
        if !matches!(
            ctrl.kind,
            FormControlKind::Text | FormControlKind::Password | FormControlKind::Textarea
        ) {
            return false;
        }
        ctrl.text.pop().is_some()
    }

    /// Return focused field value for Ctrl+C/X, blocking Password fields to prevent secret leakage.
    pub fn focused_copy_text(&self) -> Option<String> {
        let fid = self.focused?;
        let ctrl = self.controls.get(&fid)?;
        match ctrl.kind {
            FormControlKind::Text | FormControlKind::Textarea => Some(ctrl.text.clone()),
            FormControlKind::Password
            | FormControlKind::Checkbox
            | FormControlKind::SubmitButton
            | FormControlKind::File => {
                None
            }
        }
    }

    pub fn clear_focused(&mut self) -> bool {
        let Some(fid) = self.focused else {
            return false;
        };
        let Some(ctrl) = self.controls.get_mut(&fid) else {
            return false;
        };
        if matches!(ctrl.kind, FormControlKind::Text | FormControlKind::Textarea)
            && !ctrl.text.is_empty()
        {
            ctrl.text.clear();
            true
        } else {
            false
        }
    }

    /// Find an opt-in Vault autofill candidate when focusing a form on a matching HTTPS/loopback host.
    pub fn update_autofill_offer(
        &mut self,
        doc: &Document,
        page_url: &Url,
        vault: &[VaultEntry],
    ) {
        self.autofill = None;
        let Some(fid) = self.focused else {
            return;
        };
        let Some(host) = page_url.host_str().map(str::to_ascii_lowercase) else {
            return;
        };
        if page_url.scheme() != "https" && !matches!(host.as_str(), "localhost" | "127.0.0.1") {
            return;
        }

        let form_root = find_enclosing_form(doc, fid);
        let scope_nodes = collect_scope_elements(doc, form_root);
        let mut user_node = None;
        let mut pass_node = None;
        for nid in scope_nodes {
            if let Some(ctrl) = self.controls.get(&nid) {
                match ctrl.kind {
                    FormControlKind::Password if pass_node.is_none() => pass_node = Some(nid),
                    FormControlKind::Text if user_node.is_none() => user_node = Some(nid),
                    _ => {}
                }
            }
        }
        if pass_node.is_none() {
            return;
        }

        for entry in vault {
            if let Ok(entry_url) = Url::parse(&entry.url) {
                if let Some(eh) = entry_url.host_str() {
                    let eh_low = eh.to_ascii_lowercase();
                    if eh_low == host || host.ends_with(&format!(".{eh_low}")) {
                        self.autofill = Some(AutofillCandidate {
                            username_node: user_node,
                            password_node: pass_node,
                            username: entry.username.clone(),
                            password: entry.password.clone(),
                        });
                        return;
                    }
                }
            }
        }
    }

    /// Explicitly fill username + password into DOM controls only after user clicks Autofill.
    pub fn apply_autofill(&mut self) -> bool {
        let Some(mut cand) = self.autofill.take() else {
            return false;
        };
        if let Some(uid) = cand.username_node {
            if let Some(c) = self.controls.get_mut(&uid) {
                c.text = std::mem::take(&mut cand.username);
            }
        }
        if let Some(pid) = cand.password_node {
            if let Some(c) = self.controls.get_mut(&pid) {
                c.text = std::mem::take(&mut cand.password);
            }
        }
        true
    }

    pub fn collect_submission(
        &self,
        doc: &Document,
        trigger_node: NodeId,
        base_url: &Url,
    ) -> Option<FormSubmission> {
        let form_id = find_enclosing_form(doc, trigger_node)?;
        let NodeData::Element(form_el) = &doc.nodes[form_id].data else {
            return None;
        };
        let raw_action = form_el.attr("action").unwrap_or("").trim();
        let action_url = if raw_action.is_empty() {
            base_url.clone()
        } else {
            base_url.join(raw_action).ok()?
        };
        let method = if form_el
            .attr("method")
            .map(|m| m.trim().eq_ignore_ascii_case("post"))
            .unwrap_or(false)
        {
            FormMethod::Post
        } else {
            FormMethod::Get
        };

        let mut fields = Vec::new();
        for nid in collect_scope_elements(doc, Some(form_id)) {
            let NodeData::Element(el) = &doc.nodes[nid].data else {
                continue;
            };
            let Some(name) = el.attr("name").map(str::trim).filter(|n| !n.is_empty()) else {
                continue;
            };
            if el.tag == "input"
                && el
                    .attr("type")
                    .map(|t| t.trim().eq_ignore_ascii_case("hidden"))
                    .unwrap_or(false)
            {
                fields.push((name.to_string(), el.attr("value").unwrap_or("").to_string()));
                continue;
            }
            if let Some(ctrl) = self.controls.get(&nid) {
                match ctrl.kind {
                    FormControlKind::Checkbox => {
                        if ctrl.checked {
                            let val = el.attr("value").unwrap_or("on").to_string();
                            fields.push((name.to_string(), val));
                        }
                    }
                    FormControlKind::SubmitButton => {
                        if nid == trigger_node {
                            fields.push((name.to_string(), ctrl.label.clone()));
                        }
                    }
                    FormControlKind::Text
                    | FormControlKind::Password
                    | FormControlKind::Textarea
                    | FormControlKind::File => {
                        fields.push((name.to_string(), ctrl.text.clone()));
                    }
                }
            }
        }

        Some(FormSubmission {
            action_url,
            method,
            fields,
        })
    }
}

pub fn classify_control(el: &ElementData) -> Option<FormControlKind> {
    match el.tag.as_str() {
        "textarea" => Some(FormControlKind::Textarea),
        "button" => {
            let btn_type = el.attr("type").unwrap_or("submit").trim();
            if btn_type.eq_ignore_ascii_case("reset") {
                None
            } else {
                Some(FormControlKind::SubmitButton)
            }
        }
        "input" => {
            let kind = el.attr("type").unwrap_or("text").trim().to_ascii_lowercase();
            match kind.as_str() {
                "hidden" => None,
                "password" => Some(FormControlKind::Password),
                "checkbox" | "radio" => Some(FormControlKind::Checkbox),
                "submit" | "button" => Some(FormControlKind::SubmitButton),
                "file" => Some(FormControlKind::File),
                _ => Some(FormControlKind::Text),
            }
        }
        _ => None,
    }
}

fn find_enclosing_form(doc: &Document, node_id: NodeId) -> Option<NodeId> {
    let mut cur = Some(node_id);
    let mut steps = 0usize;
    while let Some(id) = cur {
        if steps > MAX_DOM_DEPTH {
            break;
        }
        if let Some(node) = doc.nodes.get(id) {
            if let NodeData::Element(el) = &node.data {
                if el.tag == "form" {
                    return Some(id);
                }
            }
            cur = node.parent;
        } else {
            break;
        }
        steps += 1;
    }
    None
}

fn collect_scope_elements(doc: &Document, root: Option<NodeId>) -> Vec<NodeId> {
    let Some(root_id) = root else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_subtree(doc, root_id, 0, &mut out);
    out
}

fn collect_subtree(doc: &Document, id: NodeId, depth: usize, out: &mut Vec<NodeId>) {
    if depth > MAX_DOM_DEPTH || out.len() > 256 {
        return;
    }
    out.push(id);
    if let Some(node) = doc.nodes.get(id) {
        for &child in &node.children {
            collect_subtree(doc, child, depth + 1, out);
        }
    }
}

fn collect_node_plain_text(doc: &Document, node_id: NodeId) -> String {
    let mut out = String::new();
    if let Some(node) = doc.nodes.get(node_id) {
        for &child in &node.children {
            if let Some(NodeData::Text(t)) = doc.nodes.get(child).map(|n| &n.data) {
                out.push_str(t);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;
    use crate::importer::BrowserSource;

    #[test]
    fn collects_form_edits_and_requires_opt_in_for_vault_autofill() {
        let html = r#"
            <html><body>
                <form action="/login" method="POST">
                    <input id="u" type="text" name="user" value="">
                    <input id="p" type="password" name="pass" value="">
                    <input id="rem" type="checkbox" name="remember" value="1">
                    <button id="go" type="submit">Sign In</button>
                </form>
            </body></html>
        "#;
        let doc = parse_html(html);
        let mut forms = FormState::default();
        forms.sync_from_dom(&doc);

        let user_id = doc.nodes.iter().position(|n| matches!(&n.data, NodeData::Element(e) if e.id.as_deref() == Some("u"))).unwrap();
        let chk_id = doc.nodes.iter().position(|n| matches!(&n.data, NodeData::Element(e) if e.id.as_deref() == Some("rem"))).unwrap();
        let btn_id = doc.nodes.iter().position(|n| matches!(&n.data, NodeData::Element(e) if e.id.as_deref() == Some("go"))).unwrap();

        forms.focus_control(user_id);
        let vault = vec![VaultEntry {
            source: BrowserSource::Chrome,
            name: "Example".to_string(),
            url: "https://example.com/login".to_string(),
            username: "alice".to_string(),
            password: "secret".to_string(),
            note: String::new(),
        }];
        let base = Url::parse("https://example.com/auth").unwrap();
        forms.update_autofill_offer(&doc, &base, &vault);
        assert!(forms.autofill.is_some());
        // Not filled automatically without explicit user action
        assert_eq!(forms.controls[&user_id].text, "");

        assert!(forms.apply_autofill());
        assert_eq!(forms.controls[&user_id].text, "alice");
        forms.toggle_checkbox(chk_id);

        let sub = forms.collect_submission(&doc, btn_id, &base).unwrap();
        assert_eq!(sub.method, FormMethod::Post);
        assert_eq!(sub.action_url.as_str(), "https://example.com/login");
        assert!(sub.fields.iter().any(|(k, v)| k == "user" && v == "alice"));
        assert!(sub.fields.iter().any(|(k, v)| k == "pass" && v == "secret"));
        assert!(sub.fields.iter().any(|(k, v)| k == "remember" && v == "1"));
    }
}
