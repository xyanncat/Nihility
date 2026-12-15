use crate::net::read_file_bounded;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const MAX_IMPORT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSource {
    Chrome,
    Brave,
    Edge,
    Bitwarden,
    KeePassXC,
}

impl BrowserSource {
    pub fn label(self) -> &'static str {
        match self {
            BrowserSource::Chrome => "Google Chrome",
            BrowserSource::Brave => "Brave",
            BrowserSource::Edge => "Microsoft Edge",
            BrowserSource::Bitwarden => "Bitwarden",
            BrowserSource::KeePassXC => "KeePassXC",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    pub folder: String,
    pub source: BrowserSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultEntry {
    pub name: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub source: BrowserSource,
}

impl VaultEntry {
    pub fn wipe_secret(&mut self) {
        if !self.password.is_empty() {
            let zeros = "\0".repeat(self.password.len());
            self.password.replace_range(.., &zeros);
            std::hint::black_box(&self.password);
            self.password.clear();
        }
    }
}

impl Drop for VaultEntry {
    fn drop(&mut self) {
        self.wipe_secret();
    }
}

/// Decode UTF-8 percent-encoded URL path components safely.
pub fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Discover standard Chrome & Brave `Bookmarks` JSON files on Windows and Linux.
pub fn discover_bookmark_files() -> Vec<(BrowserSource, PathBuf)> {
    let mut roots: Vec<(BrowserSource, PathBuf)> = Vec::new();
    let profiles = ["Default", "Profile 1", "Profile 2", "Profile 3"];

    #[cfg(target_os = "windows")]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        for p in profiles {
            roots.push((
                BrowserSource::Chrome,
                base.join("Google\\Chrome\\User Data").join(p).join("Bookmarks"),
            ));
            roots.push((
                BrowserSource::Brave,
                base.join("BraveSoftware\\Brave-Browser\\User Data")
                    .join(p)
                    .join("Bookmarks"),
            ));
            roots.push((
                BrowserSource::Edge,
                base.join("Microsoft\\Edge\\User Data").join(p).join("Bookmarks"),
            ));
        }
    }

    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        let cfg = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(home).join(".config"));
        for p in profiles {
            roots.push((
                BrowserSource::Chrome,
                cfg.join("google-chrome").join(p).join("Bookmarks"),
            ));
            roots.push((
                BrowserSource::Chrome,
                cfg.join("chromium").join(p).join("Bookmarks"),
            ));
            roots.push((
                BrowserSource::Brave,
                cfg.join("BraveSoftware/Brave-Browser").join(p).join("Bookmarks"),
            ));
            roots.push((
                BrowserSource::Edge,
                cfg.join("microsoft-edge").join(p).join("Bookmarks"),
            ));
        }
    }

    roots.into_iter().filter(|(_, p)| p.is_file()).collect()
}

/// Auto-import bookmarks from discovered Chrome and Brave profiles (RAM-only).
pub fn import_bookmarks_auto() -> (Vec<Bookmark>, Vec<String>) {
    let files = discover_bookmark_files();
    if files.is_empty() {
        return (
            Vec::new(),
            vec!["No Chrome or Brave Bookmarks files found in standard profile paths.".to_string()],
        );
    }

    let mut all = Vec::new();
    let mut seen = HashSet::new();
    let mut notes = Vec::new();

    for (source, path) in files {
        match import_bookmarks_from_file(&path, source) {
            Ok(list) => {
                let mut added = 0usize;
                for bm in list {
                    if seen.insert((bm.url.clone(), bm.title.clone())) {
                        all.push(bm);
                        added += 1;
                    }
                }
                notes.push(format!(
                    "Imported {added} bookmarks from {} ({}).",
                    source.label(),
                    path.display()
                ));
            }
            Err(err) => notes.push(format!("Skipped {}: {err}", path.display())),
        }
    }

    (all, notes)
}

pub fn import_bookmarks_from_file(
    path: &Path,
    source: BrowserSource,
) -> Result<Vec<Bookmark>, String> {
    let bytes = read_file_bounded(path, MAX_IMPORT_BYTES)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("{} is not valid UTF-8 JSON", path.display()))?;
    parse_chromium_bookmarks(&text, source)
}

/// Parse Chromium `Bookmarks` JSON (`roots.bookmark_bar`, `other`, `synced`).
pub fn parse_chromium_bookmarks(
    json_text: &str,
    source: BrowserSource,
) -> Result<Vec<Bookmark>, String> {
    let root: Value =
        serde_json::from_str(json_text).map_err(|e| format!("Invalid Bookmarks JSON: {e}"))?;
    let Some(roots) = root.get("roots").and_then(Value::as_object) else {
        return Err("Missing 'roots' object in Chromium Bookmarks JSON".to_string());
    };

    let mut out = Vec::new();
    for (root_key, node) in roots {
        if node.is_object() {
            collect_bookmark_node(node, root_key, source, &mut out, 0);
        }
    }
    Ok(out)
}

fn collect_bookmark_node(
    node: &Value,
    folder: &str,
    source: BrowserSource,
    out: &mut Vec<Bookmark>,
    depth: usize,
) {
    if depth > 64 || out.len() >= 20_000 {
        return;
    }
    let kind = node.get("type").and_then(Value::as_str).unwrap_or("");
    let name = node
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Untitled")
        .trim()
        .to_string();

    if kind == "url" {
        if let Some(url) = node.get("url").and_then(Value::as_str) {
            let trimmed = url.trim();
            if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
                out.push(Bookmark {
                    title: if name.is_empty() {
                        trimmed.to_string()
                    } else {
                        name
                    },
                    url: trimmed.to_string(),
                    folder: folder.to_string(),
                    source,
                });
            }
        }
        return;
    }

    if let Some(children) = node.get("children").and_then(Value::as_array) {
        let next_folder = if name.is_empty() {
            folder.to_string()
        } else {
            format!("{folder}/{name}")
        };
        for child in children {
            collect_bookmark_node(child, &next_folder, source, out, depth + 1);
        }
    }
}

fn is_safe_web_login_url(raw: &str) -> bool {
    let t = raw.trim().to_ascii_lowercase();
    t.is_empty() || t.starts_with("https://") || t.starts_with("http://")
}

/// Import saved logins from Chrome/Brave/Edge CSV, KeePassXC CSV, or Bitwarden unencrypted JSON/CSV.
pub fn import_logins_from_file(
    path: &Path,
    source: BrowserSource,
) -> Result<Vec<VaultEntry>, String> {
    let bytes = read_file_bounded(path, MAX_IMPORT_BYTES)?;
    if bytes.starts_with(b"SQLite format 3") {
        return Err(
            "Encrypted Chromium 'Login Data' SQLite DB cannot be decrypted safely outside Chrome/Brave/Edge. Export passwords as CSV and import the CSV file."
                .to_string(),
        );
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "Login import file is not valid UTF-8 text".to_string())?;
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        parse_bitwarden_json(trimmed)
    } else {
        parse_passwords_csv(&text, source)
    }
}

/// Parse unencrypted Bitwarden JSON vault export (`items[].login`), rejecting encrypted exports.
pub fn parse_bitwarden_json(json_text: &str) -> Result<Vec<VaultEntry>, String> {
    let root: Value =
        serde_json::from_str(json_text).map_err(|e| format!("Invalid Bitwarden JSON: {e}"))?;
    if root.get("encrypted").and_then(Value::as_bool) == Some(true) {
        return Err(
            "Encrypted Bitwarden JSON cannot be unlocked natively; export unencrypted JSON or CSV into RAM."
                .to_string(),
        );
    }
    let Some(items) = root.get("items").and_then(Value::as_array) else {
        return Err("Bitwarden JSON missing 'items' array".to_string());
    };
    let mut entries = Vec::new();
    for item in items.iter().take(20_000) {
        let Some(login) = item.get("login").and_then(Value::as_object) else {
            continue;
        };
        let url = login
            .get("uris")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|u| u.get("uri"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if !is_safe_web_login_url(&url) {
            continue;
        }
        let username = login
            .get("username")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let password = login
            .get("password")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if url.is_empty() && username.is_empty() {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&url)
            .to_string();
        let note = item
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        entries.push(VaultEntry {
            name,
            url,
            username,
            password,
            note,
            source: BrowserSource::Bitwarden,
        });
    }
    Ok(entries)
}

/// Parse Chrome/Brave/Edge (`name,url,username,password,note`), KeePassXC (`Title,Username,Password,URL,Notes`), or Bitwarden CSV.
pub fn parse_passwords_csv(
    csv_text: &str,
    source: BrowserSource,
) -> Result<Vec<VaultEntry>, String> {
    let clean = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
    let rows = parse_csv_rows(clean)?;
    let Some(header) = rows.first() else {
        return Err("Empty CSV file".to_string());
    };

    let idx_any = |cols: &[&str]| {
        header.iter().position(|h| {
            let trimmed = h.trim();
            cols.iter().any(|c| trimmed.eq_ignore_ascii_case(c))
        })
    };
    let url_col = idx_any(&["url", "login_uri"]).ok_or("CSV missing 'url' header column")?;
    let user_col =
        idx_any(&["username", "login_username"]).ok_or("CSV missing 'username' header column")?;
    let pass_col =
        idx_any(&["password", "login_password"]).ok_or("CSV missing 'password' header column")?;
    let name_col = idx_any(&["name", "title"]);
    let note_col = idx_any(&["note", "notes"]);
    let resolved_source = if idx_any(&["login_uri"]).is_some() {
        BrowserSource::Bitwarden
    } else if header.iter().any(|h| h.trim() == "Title") {
        BrowserSource::KeePassXC
    } else {
        source
    };

    let mut entries = Vec::new();
    for row in rows.iter().skip(1).take(20_000) {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let get = |i: Option<usize>| -> String {
            i.and_then(|idx| row.get(idx))
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        let url = row.get(url_col).cloned().unwrap_or_default();
        if !is_safe_web_login_url(&url) {
            continue;
        }
        let username = row.get(user_col).cloned().unwrap_or_default();
        let password = row.get(pass_col).cloned().unwrap_or_default();
        if url.trim().is_empty() && username.trim().is_empty() {
            continue;
        }
        let mut name = get(name_col);
        if name.trim().is_empty() {
            name = url.clone();
        }
        entries.push(VaultEntry {
            name,
            url,
            username,
            password,
            note: get(note_col),
            source: resolved_source,
        });
    }
    Ok(entries)
}

fn parse_csv_rows(input: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(ch);
            }
        } else {
            match ch {
                '"' if field.is_empty() => in_quotes = true,
                ',' => {
                    current_row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                '\n' => {
                    current_row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut current_row));
                }
                _ => field.push(ch),
            }
        }
    }

    if in_quotes {
        return Err("Unterminated quoted field in CSV".to_string());
    }
    if !field.is_empty() || !current_row.is_empty() {
        current_row.push(field);
        rows.push(current_row);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chrome_brave_bookmarks_and_filters_javascript_urls() {
        let json = r#"{
            "roots": {
                "bookmark_bar": {
                    "type": "folder",
                    "name": "Bookmarks Bar",
                    "children": [
                        { "type": "url", "name": "Example", "url": "https://example.com" },
                        { "type": "url", "name": "Evil", "url": "javascript:alert(1)" },
                        {
                            "type": "folder",
                            "name": "Dev",
                            "children": [
                                { "type": "url", "name": "Rust", "url": "https://www.rust-lang.org" }
                            ]
                        }
                    ]
                }
            }
        }"#;

        let list = parse_chromium_bookmarks(json, BrowserSource::Brave).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "Example");
        assert_eq!(list[0].source, BrowserSource::Brave);
        assert_eq!(list[1].folder, "bookmark_bar/Bookmarks Bar/Dev");
    }

    #[test]
    fn parses_rfc4180_passwords_csv_with_quotes_and_commas_and_wipes_secret() {
        let csv = "\u{feff}name,url,username,password,note\r\n\"Example, Inc.\",https://example.com/login,alice,\"p@ss\"\",word\",work\r\n";
        let mut entries = parse_passwords_csv(csv, BrowserSource::Chrome).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Example, Inc.");
        assert_eq!(entries[0].username, "alice");
        assert_eq!(entries[0].password, "p@ss\",word");
        assert_eq!(entries[0].note, "work");
        entries[0].wipe_secret();
        assert!(entries[0].password.is_empty());
    }

    #[test]
    fn decodes_utf8_percent_encoded_import_paths() {
        assert_eq!(
            percent_decode_path("C:/Users/My%20User/Downloads/Caf%C3%A9%231.csv"),
            "C:/Users/My User/Downloads/Café#1.csv"
        );
    }

    #[test]
    fn imports_bitwarden_keepassxc_and_blocks_unsafe_login_schemes() {
        let bw = r#"{"encrypted":false,"items":[{"name":"GitHub","login":{"username":"dev","password":"pw","uris":[{"uri":"https://github.com/login"}]},"notes":"oss"},{"name":"Bad","login":{"username":"x","password":"y","uris":[{"uri":"javascript:alert(1)"}]}}]}"#;
        let parsed = parse_bitwarden_json(bw).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].source, BrowserSource::Bitwarden);

        let bw_enc = r#"{"encrypted":true,"items":[]}"#;
        assert!(parse_bitwarden_json(bw_enc).is_err());

        let kp_csv = "Title,Username,Password,URL,Notes\r\nRouter,admin,sec,https://router.example,local\r\nBad,a,b,file:///etc/passwd,n\r\n";
        let kp_rows = parse_passwords_csv(kp_csv, BrowserSource::KeePassXC).unwrap();
        assert_eq!(kp_rows.len(), 1);
        assert_eq!(kp_rows[0].source, BrowserSource::KeePassXC);
    }
}
