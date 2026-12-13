use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSource {
    Chrome,
    Brave,
}

impl BrowserSource {
    pub fn label(self) -> &'static str {
        match self {
            BrowserSource::Chrome => "Google Chrome",
            BrowserSource::Brave => "Brave",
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
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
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
            collect_bookmark_node(node, root_key, source, &mut out);
        }
    }
    Ok(out)
}

fn collect_bookmark_node(
    node: &Value,
    folder: &str,
    source: BrowserSource,
    out: &mut Vec<Bookmark>,
) {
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
            // Reject javascript: bookmarklets for security.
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
            collect_bookmark_node(child, &next_folder, source, out);
        }
    }
}

/// Import saved logins from Chrome or Brave exported `Passwords.csv`.
pub fn import_logins_from_file(
    path: &Path,
    source: BrowserSource,
) -> Result<Vec<VaultEntry>, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if bytes.starts_with(b"SQLite format 3") {
        return Err(
            "Encrypted Chromium 'Login Data' SQLite DB cannot be decrypted safely outside Chrome/Brave. Export passwords as CSV (Settings -> Password Manager -> Export passwords) and import the CSV file."
                .to_string(),
        );
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "Login import file is not valid UTF-8 CSV".to_string())?;
    parse_passwords_csv(&text, source)
}

/// Parse Chrome/Brave `Passwords.csv` (`name,url,username,password,note`) using RFC-4180 CSV rules.
pub fn parse_passwords_csv(
    csv_text: &str,
    source: BrowserSource,
) -> Result<Vec<VaultEntry>, String> {
    let clean = csv_text.strip_prefix('\u{feff}').unwrap_or(csv_text);
    let rows = parse_csv_rows(clean)?;
    let Some(header) = rows.first() else {
        return Err("Empty CSV file".to_string());
    };

    let idx = |col: &str| {
        header
            .iter()
            .position(|h| h.trim().eq_ignore_ascii_case(col))
    };
    let url_col = idx("url").ok_or("CSV missing 'url' header column")?;
    let user_col = idx("username").ok_or("CSV missing 'username' header column")?;
    let pass_col = idx("password").ok_or("CSV missing 'password' header column")?;
    let name_col = idx("name");
    let note_col = idx("note");

    let mut entries = Vec::new();
    for row in rows.iter().skip(1) {
        if row.iter().all(|c| c.trim().is_empty()) {
            continue;
        }
        let get = |i: Option<usize>| -> String {
            i.and_then(|idx| row.get(idx))
                .map(|s| s.to_string())
                .unwrap_or_default()
        };
        let url = row.get(url_col).cloned().unwrap_or_default();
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
            source,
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
    fn parses_rfc4180_passwords_csv_with_quotes_and_commas() {
        let csv = "\u{feff}name,url,username,password,note\r\n\"Example, Inc.\",https://example.com/login,alice,\"p@ss\"\",word\",work\r\n";
        let entries = parse_passwords_csv(csv, BrowserSource::Chrome).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "Example, Inc.");
        assert_eq!(entries[0].username, "alice");
        assert_eq!(entries[0].password, "p@ss\",word");
        assert_eq!(entries[0].note, "work");
    }
}
