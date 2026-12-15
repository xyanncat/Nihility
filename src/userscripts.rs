use crate::shield::{ShieldPolicy, ShieldState};
use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};
use url::Url;

pub const MAX_USERSCRIPTS: usize = 32;
pub const MAX_USERSCRIPT_BYTES: usize = 512 * 1024;
pub const MAX_GM_STORAGE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunAt {
    DocumentStart,
    DocumentEnd,
    DocumentIdle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Userscript {
    pub id: String,
    pub name: String,
    pub namespace: String,
    pub version: String,
    pub matches: Vec<String>,
    pub excludes: Vec<String>,
    pub grants: Vec<String>,
    pub run_at: RunAt,
    pub enabled: bool,
    pub code: String,
}

impl Userscript {
    pub fn has_grant(&self, cap: &str) -> bool {
        self.grants.iter().any(|g| g == cap)
    }

    pub fn matches_url(&self, url: &Url) -> bool {
        if !matches!(url.scheme(), "http" | "https") {
            return false;
        }
        let target = url.as_str();
        if self.excludes.iter().any(|p| match_pattern(p, url, target)) {
            return false;
        }
        self.matches.iter().any(|p| match_pattern(p, url, target))
    }
}

#[derive(Debug, Clone, Default)]
pub struct UserscriptRegistry {
    pub scripts: Vec<Userscript>,
    pub storage: HashMap<String, HashMap<String, String>>,
    next_id: usize,
}

impl UserscriptRegistry {
    pub fn add_from_source(&mut self, source: &str) -> Result<String, String> {
        if source.len() > MAX_USERSCRIPT_BYTES {
            return Err("Userscript exceeds 512 KiB size cap".to_string());
        }
        if self.scripts.len() >= MAX_USERSCRIPTS {
            return Err("Userscript limit (32) exceeded".to_string());
        }
        let mut parsed = parse_userscript(source)?;
        self.next_id += 1;
        parsed.id = format!("us_{}", self.next_id);
        let id = parsed.id.clone();
        self.scripts.push(parsed);
        Ok(id)
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.scripts.len();
        self.scripts.retain(|s| s.id != id);
        self.storage.remove(id);
        self.scripts.len() != before
    }

    pub fn toggle(&mut self, id: &str) -> bool {
        if let Some(s) = self.scripts.iter_mut().find(|s| s.id == id) {
            s.enabled = !s.enabled;
            return true;
        }
        false
    }

    pub fn set_gm_value(&mut self, script_id: &str, key: &str, value: &str) -> Result<(), String> {
        let store = self.storage.entry(script_id.to_string()).or_default();
        let current_bytes: usize = store.iter().map(|(k, v)| k.len() + v.len()).sum();
        let old_len = store
            .get(key)
            .map(|v| key.len() + v.len())
            .unwrap_or(0);
        let new_total = current_bytes - old_len + key.len() + value.len();
        if new_total > MAX_GM_STORAGE_BYTES {
            return Err("GM storage quota (512 KiB per script) exceeded".to_string());
        }
        store.insert(key.to_string(), value.to_string());
        Ok(())
    }

    pub fn get_gm_value(&self, script_id: &str, key: &str) -> Option<String> {
        self.storage
            .get(script_id)
            .and_then(|m| m.get(key))
            .cloned()
    }

    pub fn matching_scripts(&self, url: &Url) -> Vec<Userscript> {
        self.scripts
            .iter()
            .filter(|s| s.enabled && s.matches_url(url))
            .cloned()
            .collect()
    }
}

static USERSCRIPT_REG: OnceLock<RwLock<UserscriptRegistry>> = OnceLock::new();

pub fn global_userscript_registry() -> &'static RwLock<UserscriptRegistry> {
    USERSCRIPT_REG.get_or_init(|| RwLock::new(UserscriptRegistry::default()))
}

pub fn parse_userscript(source: &str) -> Result<Userscript, String> {
    let mut in_header = false;
    let mut found_header = false;
    let mut name = String::new();
    let mut namespace = "nihility.local".to_string();
    let mut version = "1.0.0".to_string();
    let mut matches = Vec::new();
    let mut excludes = Vec::new();
    let mut grants = Vec::new();
    let mut run_at = RunAt::DocumentEnd;

    for raw in source.lines() {
        let line = raw.trim();
        if line == "// ==UserScript==" {
            in_header = true;
            found_header = true;
            continue;
        }
        if line == "// ==/UserScript==" {
            break;
        }
        if !in_header {
            continue;
        }
        let Some(rest) = line.strip_prefix("//") else {
            continue;
        };
        let rest = rest.trim();
        let Some(at_rest) = rest.strip_prefix('@') else {
            continue;
        };
        let mut parts = at_rest.splitn(2, char::is_whitespace);
        let key = parts.next().unwrap_or("").trim();
        let val = parts.next().unwrap_or("").trim();
        if val.is_empty() {
            continue;
        }
        match key {
            "name" => name = val.to_string(),
            "namespace" => namespace = val.to_string(),
            "version" => version = val.to_string(),
            "match" | "include" => matches.push(val.to_string()),
            "exclude" => excludes.push(val.to_string()),
            "grant" => grants.push(val.to_string()),
            "run-at" => {
                run_at = match val {
                    "document-start" => RunAt::DocumentStart,
                    "document-idle" => RunAt::DocumentIdle,
                    _ => RunAt::DocumentEnd,
                };
            }
            _ => {}
        }
    }

    if !found_header {
        return Err("Missing // ==UserScript== header".to_string());
    }
    if name.is_empty() {
        name = "Unnamed Userscript".to_string();
    }
    if matches.is_empty() {
        return Err("Userscript must specify at least one @match or @include pattern".to_string());
    }
    Ok(Userscript {
        id: String::new(),
        name,
        namespace,
        version,
        matches,
        excludes,
        grants,
        run_at,
        enabled: true,
        code: source.to_string(),
    })
}

/// Match standard WebExtension / Userscript `@match` URL patterns (`*://*.example.com/*`).
pub fn match_pattern(pattern: &str, url: &Url, full_str: &str) -> bool {
    if pattern == "<all_urls>" {
        return matches!(url.scheme(), "http" | "https");
    }
    if let Some((scheme_pat, rest)) = pattern.split_once("://") {
        let scheme_ok = scheme_pat == "*" || scheme_pat.eq_ignore_ascii_case(url.scheme());
        if !scheme_ok {
            return false;
        }
        let Some((host_pat, path_pat)) = rest.split_once('/') else {
            return false;
        };
        let Some(host) = url.host_str() else {
            return false;
        };
        let host_ok = if host_pat == "*" {
            true
        } else if let Some(sub) = host_pat.strip_prefix("*.") {
            host.eq_ignore_ascii_case(sub)
                || host
                    .to_ascii_lowercase()
                    .ends_with(&format!(".{}", sub.to_ascii_lowercase()))
        } else {
            host.eq_ignore_ascii_case(host_pat)
        };
        if !host_ok {
            return false;
        }
        let target_path = if let Some(q) = url.query() {
            format!("{}?{}", url.path(), q)
        } else {
            url.path().to_string()
        };
        return wildcard_match(&format!("/{path_pat}"), &target_path);
    }
    wildcard_match(pattern, full_str)
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<&str> = pattern.split('*').collect();
    if p.len() == 1 {
        return pattern == text;
    }
    let mut pos = 0usize;
    for (idx, part) in p.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !text.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if idx == p.len() - 1 && !pattern.ends_with('*') {
            return text[pos..].ends_with(part);
        } else if let Some(found) = text[pos..].find(part) {
            pos += found + part.len();
        } else {
            return false;
        }
    }
    true
}

/// Sanitize a script payload for `GM_xmlhttpRequest` policy verification.
pub fn validate_gm_xhr_target(
    script: &Userscript,
    policy: &ShieldPolicy,
    target_raw: &str,
) -> Result<Url, String> {
    if !script.has_grant("GM_xmlhttpRequest") {
        return Err("Userscript lacks @grant GM_xmlhttpRequest".to_string());
    }
    let url = Url::parse(target_raw.trim()).map_err(|e| format!("Invalid URL: {e}"))?;
    let shield = ShieldState {
        policy: policy.clone(),
        ..ShieldState::new()
    };
    shield.check_url(&url).map_err(|r| r.to_string())?;
    if crate::shield::is_private_or_loopback_host(url.host_str()) {
        return Err("Blocked private/loopback GM_xmlhttpRequest target".to_string());
    }
    Ok(url)
}

/// Build an isolated JS wrapper string running a single userscript with scoped GM_* helpers.
pub fn wrap_userscript_invocation(
    script: &Userscript,
    stored: &HashMap<String, String>,
    cap_token: &str,
) -> String {
    let cap_json = serde_json::to_string(cap_token).unwrap_or_else(|_| "\"\"".to_string());
    let store_json = serde_json::to_string(stored).unwrap_or_else(|_| "{}".to_string());
    let can_get = script.has_grant("GM_getValue");
    let can_set = script.has_grant("GM_setValue");
    let can_style = script.has_grant("GM_addStyle");
    let can_xhr = script.has_grant("GM_xmlhttpRequest");
    format!(
        r#"(function(){{
  var __gmCap = {cap_json};
  var __gmRaw = {store_json};
  var __gmCache = Object.create(null);
  for (var __k in __gmRaw) {{
    if (Object.prototype.hasOwnProperty.call(__gmRaw, __k)) __gmCache[__k] = __gmRaw[__k];
  }}
  var __gmNativeSet = (typeof globalThis.__nih_gm_set === 'function') ? globalThis.__nih_gm_set : null;
  var __gmNativeXhr = (typeof globalThis.__nih_gm_xhr === 'function') ? globalThis.__nih_gm_xhr : null;
  var GM_info = {{ script: {{ name: {name_json}, version: {ver_json} }} }};
  function GM_getValue(k, d) {{
    if (!{can_get}) return d;
    var key = String(k);
    return Object.prototype.hasOwnProperty.call(__gmCache, key) ? __gmCache[key] : d;
  }}
  function GM_setValue(k, v) {{
    if (!{can_set}) return;
    var key = String(k), val = String(v === undefined ? '' : v);
    __gmCache[key] = val;
    if (__gmNativeSet) __gmNativeSet(__gmCap, key, val);
  }}
  function GM_addStyle(css) {{
    if (!{can_style}) return;
    if (typeof document !== 'undefined' && document.head) {{
      var st = document.createElement('style');
      st.textContent = String(css || '').replace(/<\/style/gi, '<\\/style');
      document.head.appendChild(st);
    }}
  }}
  function GM_xmlhttpRequest(opts) {{
    if (!{can_xhr} || !opts || !opts.url || !__gmNativeXhr) return;
    try {{
      var bodyText = __gmNativeXhr(__gmCap, String(opts.method || 'GET'), String(opts.url));
      if (typeof opts.onload === 'function') opts.onload({{ status: 200, responseText: bodyText }});
    }} catch (err) {{
      if (typeof opts.onerror === 'function') opts.onerror(err);
    }}
  }}
  try {{
{code}
  }} catch (e) {{
    if (typeof console !== 'undefined') console.error('userscript err: ' + e);
  }}
}})();"#,
        name_json = serde_json::to_string(&script.name).unwrap_or_else(|_| "\"\"".to_string()),
        ver_json = serde_json::to_string(&script.version).unwrap_or_else(|_| "\"\"".to_string()),
        code = script.code
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_userscript_matches_url_and_isolates_storage() {
        let src = r#"// ==UserScript==
// @name        Clean Docs
// @namespace   https://nihility.local
// @version     1.2
// @match       *://*.github.com/*
// @exclude     *://gist.github.com/*
// @grant       GM_getValue
// @grant       GM_setValue
// @grant       GM_addStyle
// @run-at      document-end
// ==/UserScript==
GM_setValue('theme', 'dark');
GM_addStyle('body { color: #eee; }');
"#;
        let mut reg = UserscriptRegistry::default();
        let id = reg.add_from_source(src).unwrap();
        let s = &reg.scripts[0];
        assert!(s.matches_url(&Url::parse("https://github.com/xyanncat/Nihility").unwrap()));
        assert!(!s.matches_url(&Url::parse("https://gist.github.com/test").unwrap()));
        assert!(!s.matches_url(&Url::parse("about:shield").unwrap()));
        assert!(validate_gm_xhr_target(s, &ShieldPolicy::default(), "https://example.com").is_err());

        reg.set_gm_value(&id, "k", "v").unwrap();
        assert_eq!(reg.get_gm_value(&id, "k").as_deref(), Some("v"));
        let wrapped = wrap_userscript_invocation(s, reg.storage.get(&id).unwrap(), "tok-test");
        assert!(wrapped.contains("GM_addStyle"));
        assert!(wrapped.contains("Object.create(null)"));
    }
}
