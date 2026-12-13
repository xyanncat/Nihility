use crate::dom::{parse_html, Document};
use crate::importer::{
    import_bookmarks_auto, import_bookmarks_from_file, import_logins_from_file, Bookmark,
    BrowserSource, VaultEntry,
};
use crate::layout::{layout_document, LayoutOutput};
use crate::net::{fetch_document_checked, fetch_stylesheets_checked};
use crate::paint::FontEngine;
use crate::shield::{escape_html, render_blocked_html, BlockReason, ShieldPolicy, ShieldState};
use crate::style::{compute_styles, StyleTree};
use std::path::PathBuf;
use url::Url;
use winit::event_loop::EventLoopProxy;

#[derive(Debug)]
pub enum AppEvent {
    FetchComplete {
        request_id: u64,
        push_history: bool,
        result: Result<FetchOutcome, String>,
    },
}

#[derive(Debug)]
pub enum FetchOutcome {
    Loaded {
        final_url: Url,
        title: String,
        doc: Document,
        styles: StyleTree,
        status: u16,
        blocked_subresources: Vec<(Url, BlockReason)>,
    },
    Blocked {
        url: Url,
        reason: BlockReason,
    },
}

impl std::fmt::Debug for StyleTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StyleTree")
            .field("count", &self.styles.len())
            .finish()
    }
}

pub struct BrowserState {
    pub history: Vec<Url>,
    pub history_index: Option<usize>,
    pub current_url: Url,
    pub page_title: String,
    pub status_text: String,
    pub doc: Document,
    pub styles: StyleTree,
    pub layout: LayoutOutput,
    pub scroll_y: f32,
    pub loading: bool,
    pub hovered_link: Option<String>,
    pub shield: ShieldState,
    pub bookmarks: Vec<Bookmark>,
    pub vault: Vec<VaultEntry>,
    pub vault_reveal_passwords: bool,
    pub import_notes: Vec<String>,
    next_request_id: u64,
    active_request_id: u64,
}

impl BrowserState {
    pub fn new(initial_url: Url) -> Self {
        let empty_doc = parse_html("");
        let empty_styles = compute_styles(&empty_doc, &[]);
        Self {
            history: Vec::new(),
            history_index: None,
            current_url: initial_url,
            page_title: "Nihility".to_string(),
            status_text: String::new(),
            doc: empty_doc,
            styles: empty_styles,
            layout: LayoutOutput::empty(),
            scroll_y: 0.0,
            loading: false,
            hovered_link: None,
            shield: ShieldState::new(),
            bookmarks: Vec::new(),
            vault: Vec::new(),
            vault_reveal_passwords: false,
            import_notes: Vec::new(),
            next_request_id: 1,
            active_request_id: 0,
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index.map(|i| i > 0).unwrap_or(false)
    }

    pub fn can_go_forward(&self) -> bool {
        match self.history_index {
            Some(i) => i + 1 < self.history.len(),
            None => false,
        }
    }

    pub fn import_bookmarks_from_browsers(&mut self) {
        let (list, notes) = import_bookmarks_auto();
        if !list.is_empty() {
            for bm in list {
                if !self
                    .bookmarks
                    .iter()
                    .any(|e| e.url == bm.url && e.title == bm.title)
                {
                    self.bookmarks.push(bm);
                }
            }
        }
        self.import_notes = notes;
    }

    pub fn import_logins_csv_path(&mut self, path_str: &str) {
        let path = PathBuf::from(path_str.trim());
        let source = if path_str.to_ascii_lowercase().contains("brave") {
            BrowserSource::Brave
        } else {
            BrowserSource::Chrome
        };
        match import_logins_from_file(&path, source) {
            Ok(entries) => {
                let count = entries.len();
                for entry in entries {
                    if !self
                        .vault
                        .iter()
                        .any(|e| e.url == entry.url && e.username == entry.username)
                    {
                        self.vault.push(entry);
                    }
                }
                self.import_notes = vec![format!(
                    "Imported {count} logins in RAM from {}.",
                    path.display()
                )];
            }
            Err(err) => {
                self.import_notes = vec![err];
            }
        }
    }

    pub fn import_bookmarks_file_path(&mut self, path_str: &str) {
        let path = PathBuf::from(path_str.trim());
        let source = if path_str.to_ascii_lowercase().contains("brave") {
            BrowserSource::Brave
        } else {
            BrowserSource::Chrome
        };
        match import_bookmarks_from_file(&path, source) {
            Ok(list) => {
                let count = list.len();
                for bm in list {
                    if !self
                        .bookmarks
                        .iter()
                        .any(|e| e.url == bm.url && e.title == bm.title)
                    {
                        self.bookmarks.push(bm);
                    }
                }
                self.import_notes = vec![format!(
                    "Imported {count} bookmarks from {}.",
                    path.display()
                )];
            }
            Err(err) => {
                self.import_notes = vec![err];
            }
        }
    }

    pub fn navigate_async(
        &mut self,
        url: Url,
        push_history: bool,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        self.scroll_y = 0.0;
        self.hovered_link = None;

        if self.handle_internal_action(&url, fonts, viewport_w) {
            return;
        }

        self.current_url = url.clone();

        if url.scheme() == "about" {
            if let Some(outcome) = self.render_internal_about(&url) {
                self.apply_outcome(Ok(outcome), push_history, fonts, viewport_w);
                return;
            }
            let res = load_page_sync(&url, &self.shield.policy);
            self.apply_outcome(res, push_history, fonts, viewport_w);
            return;
        }

        let request_id = self.next_request_id;
        self.next_request_id += 1;
        self.active_request_id = request_id;
        self.loading = true;
        self.status_text = format!("Loading {url}...");

        let proxy = proxy.clone();
        let policy = self.shield.policy.clone();
        std::thread::spawn(move || {
            let result = load_page_sync(&url, &policy);
            let _ = proxy.send_event(AppEvent::FetchComplete {
                request_id,
                push_history,
                result,
            });
        });
    }

    fn handle_internal_action(
        &mut self,
        url: &Url,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> bool {
        match url.scheme() {
            "import-logins" => {
                let raw_path = url.path().replace("%20", " ");
                self.import_logins_csv_path(&raw_path);
                let vault_url = Url::parse("about:vault").unwrap();
                self.current_url = vault_url.clone();
                if let Some(outcome) = self.render_internal_about(&vault_url) {
                    self.apply_outcome(Ok(outcome), true, fonts, viewport_w);
                }
                true
            }
            "import-bookmarks" => {
                let raw_path = url.path().replace("%20", " ");
                self.import_bookmarks_file_path(&raw_path);
                let bm_url = Url::parse("about:bookmarks").unwrap();
                self.current_url = bm_url.clone();
                if let Some(outcome) = self.render_internal_about(&bm_url) {
                    self.apply_outcome(Ok(outcome), true, fonts, viewport_w);
                }
                true
            }
            "nihility" => {
                let action = url.host_str().unwrap_or(url.path());
                match action {
                    "import-bookmarks" => {
                        self.import_bookmarks_from_browsers();
                        let target = Url::parse("about:bookmarks").unwrap();
                        self.current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome(Ok(outcome), false, fonts, viewport_w);
                        }
                    }
                    "import-logins-downloads" => {
                        self.scan_downloads_for_password_csv();
                        let target = Url::parse("about:vault").unwrap();
                        self.current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome(Ok(outcome), false, fonts, viewport_w);
                        }
                    }
                    "toggle-vault-reveal" => {
                        self.vault_reveal_passwords = !self.vault_reveal_passwords;
                        let target = Url::parse("about:vault").unwrap();
                        self.current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome(Ok(outcome), false, fonts, viewport_w);
                        }
                    }
                    "toggle-https-only" => {
                        self.shield.policy.https_only = !self.shield.policy.https_only;
                        let target = Url::parse("about:shield").unwrap();
                        self.current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome(Ok(outcome), false, fonts, viewport_w);
                        }
                    }
                    "toggle-adblock" => {
                        self.shield.policy.block_ads_and_trackers =
                            !self.shield.policy.block_ads_and_trackers;
                        let target = Url::parse("about:shield").unwrap();
                        self.current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome(Ok(outcome), false, fonts, viewport_w);
                        }
                    }
                    "clear-session" => {
                        self.history.clear();
                        self.history_index = None;
                        self.bookmarks.clear();
                        self.vault.clear();
                        self.vault_reveal_passwords = false;
                        self.import_notes =
                            vec!["Session cleared: RAM history, bookmarks, and logins wiped.".to_string()];
                        self.shield.recent_blocked.clear();
                        let target = Url::parse("about:nihility").unwrap();
                        self.current_url = target.clone();
                        let res = load_page_sync(&target, &self.shield.policy);
                        self.apply_outcome(res, true, fonts, viewport_w);
                    }
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    fn scan_downloads_for_password_csv(&mut self) {
        let mut found = Vec::new();
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .ok();
        if let Some(h) = home {
            let dl = PathBuf::from(h).join("Downloads");
            if let Ok(entries) = std::fs::read_dir(&dl) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        let lower = name.to_ascii_lowercase();
                        if lower.ends_with(".csv")
                            && (lower.contains("password") || lower.contains("brave") || lower.contains("chrome"))
                        {
                            found.push(p);
                        }
                    }
                }
            }
        }
        if found.is_empty() {
            self.import_notes = vec![
                "No Chrome/Brave password CSV found in Downloads. Export CSV from chrome://password-manager/settings or brave://password-manager/settings, then enter import-logins:PATH_TO_CSV in the address bar."
                    .to_string(),
            ];
            return;
        }
        let mut total = 0usize;
        let mut notes = Vec::new();
        for path in found {
            let source = if path.to_string_lossy().to_ascii_lowercase().contains("brave") {
                BrowserSource::Brave
            } else {
                BrowserSource::Chrome
            };
            match import_logins_from_file(&path, source) {
                Ok(entries) => {
                    let n = entries.len();
                    total += n;
                    for entry in entries {
                        if !self
                            .vault
                            .iter()
                            .any(|e| e.url == entry.url && e.username == entry.username)
                        {
                            self.vault.push(entry);
                        }
                    }
                    notes.push(format!("Imported {n} logins from {}.", path.display()));
                }
                Err(e) => notes.push(format!("Skipped {}: {e}", path.display())),
            }
        }
        if total == 0 && notes.is_empty() {
            notes.push("No valid login entries found.".to_string());
        }
        self.import_notes = notes;
    }

    fn render_internal_about(&self, url: &Url) -> Option<FetchOutcome> {
        let html = match url.path() {
            "bookmarks" => self.render_bookmarks_html(),
            "vault" => self.render_vault_html(),
            "shield" => self.render_shield_html(),
            _ => return None,
        };
        let doc = parse_html(&html);
        let title = doc.title().unwrap_or_else(|| url.as_str().to_string());
        let styles = compute_styles(&doc, &[]);
        Some(FetchOutcome::Loaded {
            final_url: url.clone(),
            title,
            doc,
            styles,
            status: 200,
            blocked_subresources: Vec::new(),
        })
    }

    fn render_bookmarks_html(&self) -> String {
        let mut items = String::new();
        if self.bookmarks.is_empty() {
            items.push_str("<p>No bookmarks loaded in this RAM session yet.</p>");
        } else {
            items.push_str("<ul>");
            for bm in self.bookmarks.iter().take(200) {
                items.push_str(&format!(
                    r#"<li><code>{}</code> [{}] <a href="{}">{}</a></li>"#,
                    escape_html(bm.source.label()),
                    escape_html(&bm.folder),
                    escape_html(&bm.url),
                    escape_html(&bm.title)
                ));
            }
            items.push_str("</ul>");
        }
        let notes = render_notes_html(&self.import_notes);
        format!(
            r#"<!doctype html><html><head><title>Bookmarks — Nihility</title><style>
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 36px 24px; }}
            .shell {{ max-width: 820px; margin: 0 auto; }}
            .card {{ background-color: #171b26; border: 1px solid #282f42; padding: 20px; margin: 14px 0; }}
            h1 {{ color: #ffffff; font-size: 28px; margin: 0 0 8px 0; }}
            a {{ color: #9f8cff; }}
            code {{ background-color: #202636; padding: 2px 6px; }}
            </style></head><body><div class="shell">
            <h1>Imported Bookmarks ({})</h1>
            <p><a href="nihility://import-bookmarks">Scan Chrome &amp; Brave Profiles Now</a> | <a href="about:nihility">Home</a></p>
            {notes}
            <div class="card">{items}</div>
            </div></body></html>"#,
            self.bookmarks.len()
        )
    }

    fn render_vault_html(&self) -> String {
        let mut items = String::new();
        if self.vault.is_empty() {
            items.push_str("<p>No logins in memory. Export passwords as CSV from Chrome or Brave (Settings -> Password Manager -> Export passwords), then click Scan Downloads or enter <code>import-logins:C:\\path\\Passwords.csv</code> in the URL bar.</p>");
        } else {
            items.push_str("<ul>");
            for entry in self.vault.iter().take(200) {
                let pw = if self.vault_reveal_passwords {
                    escape_html(&entry.password)
                } else {
                    "••••••••".to_string()
                };
                let note_suffix = if entry.note.trim().is_empty() {
                    String::new()
                } else {
                    format!(" | note: {}", escape_html(&entry.note))
                };
                items.push_str(&format!(
                    r#"<li><code>{}</code> <strong>{}</strong> — {} | user: <code>{}</code> | pass: <code>{}</code>{}</li>"#,
                    escape_html(entry.source.label()),
                    escape_html(&entry.name),
                    escape_html(&entry.url),
                    escape_html(&entry.username),
                    pw,
                    note_suffix
                ));
            }
            items.push_str("</ul>");
        }
        let toggle_label = if self.vault_reveal_passwords {
            "Mask Passwords"
        } else {
            "Reveal Passwords"
        };
        let notes = render_notes_html(&self.import_notes);
        format!(
            r#"<!doctype html><html><head><title>In-Memory Vault — Nihility</title><style>
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 36px 24px; }}
            .shell {{ max-width: 820px; margin: 0 auto; }}
            .card {{ background-color: #171b26; border: 1px solid #282f42; padding: 20px; margin: 14px 0; }}
            h1 {{ color: #ffffff; font-size: 28px; margin: 0 0 8px 0; }}
            a {{ color: #9f8cff; }}
            code {{ background-color: #202636; padding: 2px 6px; }}
            </style></head><body><div class="shell">
            <h1>In-Memory Login Vault ({})</h1>
            <p>Zero-log invariant: credentials live strictly in RAM and wipe when Nihility exits.</p>
            <p><a href="nihility://import-logins-downloads">Scan Downloads for Chrome/Brave CSV</a> | <a href="nihility://toggle-vault-reveal">{toggle_label}</a> | <a href="about:nihility">Home</a></p>
            {notes}
            <div class="card">{items}</div>
            </div></body></html>"#,
            self.vault.len()
        )
    }

    fn render_shield_html(&self) -> String {
        let mut blocked_list = String::new();
        if self.shield.recent_blocked.is_empty() {
            blocked_list.push_str("<p>No blocked requests in this session yet.</p>");
        } else {
            blocked_list.push_str("<ul>");
            for (u, reason) in self.shield.recent_blocked.iter().rev() {
                blocked_list.push_str(&format!(
                    "<li><code>{}</code> — {}</li>",
                    escape_html(u),
                    escape_html(reason)
                ));
            }
            blocked_list.push_str("</ul>");
        }
        format!(
            r#"<!doctype html><html><head><title>Nihility Shield</title><style>
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 36px 24px; }}
            .shell {{ max-width: 820px; margin: 0 auto; }}
            .card {{ background-color: #171b26; border: 1px solid #282f42; padding: 20px; margin: 14px 0; }}
            h1 {{ color: #ffffff; font-size: 28px; margin: 0 0 8px 0; }}
            a {{ color: #9f8cff; }}
            code {{ background-color: #202636; padding: 2px 6px; }}
            </style></head><body><div class="shell">
            <h1>Nihility Privacy Shield</h1>
            <div class="card">
              <ul>
                <li>Total blocked this session: <strong>{}</strong> (Ads/Trackers: {}, Malware: {}, Insecure HTTP: {})</li>
                <li>HTTPS-Only Mode: <strong>{}</strong> (<a href="nihility://toggle-https-only">Toggle</a>)</li>
                <li>Ad &amp; Tracker Blocker: <strong>{}</strong> (<a href="nihility://toggle-adblock">Toggle</a>)</li>
                <li>Malware Domain Blocker: <strong>ON</strong></li>
                <li>Disk Logs / Cookies / Telemetry: <strong>DISABLED (RAM-only)</strong></li>
              </ul>
            </div>
            <p><a href="nihility://clear-session">Clear All Session Data</a> | <a href="about:nihility">Home</a></p>
            <div class="card"><h2>Recent Blocks (RAM only)</h2>{blocked_list}</div>
            </div></body></html>"#,
            self.shield.total_blocked(),
            self.shield.blocked_ads,
            self.shield.blocked_malware,
            self.shield.blocked_http,
            if self.shield.policy.https_only { "ON" } else { "OFF" },
            if self.shield.policy.block_ads_and_trackers { "ON" } else { "OFF" }
        )
    }

    pub fn go_back(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        if let Some(idx) = self.history_index {
            if idx > 0 {
                let new_idx = idx - 1;
                self.history_index = Some(new_idx);
                let url = self.history[new_idx].clone();
                self.navigate_async(url, false, proxy, fonts, viewport_w);
            }
        }
    }

    pub fn go_forward(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        if let Some(idx) = self.history_index {
            if idx + 1 < self.history.len() {
                let new_idx = idx + 1;
                self.history_index = Some(new_idx);
                let url = self.history[new_idx].clone();
                self.navigate_async(url, false, proxy, fonts, viewport_w);
            }
        }
    }

    pub fn reload(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let url = self.current_url.clone();
        self.navigate_async(url, false, proxy, fonts, viewport_w);
    }

    pub fn handle_fetch_complete(
        &mut self,
        request_id: u64,
        push_history: bool,
        result: Result<FetchOutcome, String>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> bool {
        if request_id != self.active_request_id {
            return false;
        }
        self.loading = false;
        self.apply_outcome(result, push_history, fonts, viewport_w);
        true
    }

    pub fn relayout(&mut self, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        self.layout = layout_document(&self.doc, &self.styles, viewport_w, fonts);
        self.clamp_scroll(viewport_h);
    }

    pub fn scroll_by(&mut self, delta_y: f32, viewport_h: f32) {
        self.scroll_y += delta_y;
        self.clamp_scroll(viewport_h);
    }

    pub fn clamp_scroll(&mut self, viewport_h: f32) {
        let max_scroll = (self.layout.content_height - viewport_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
    }

    fn apply_outcome(
        &mut self,
        result: Result<FetchOutcome, String>,
        push_history: bool,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        match result {
            Ok(FetchOutcome::Loaded {
                final_url,
                title,
                doc,
                styles,
                status,
                blocked_subresources,
            }) => {
                for (u, reason) in blocked_subresources {
                    self.shield.record_block(&u, &reason);
                }
                self.current_url = final_url.clone();
                self.page_title = title;
                self.doc = doc;
                self.styles = styles;
                self.status_text = format!("HTTP {status}");
                if push_history {
                    self.push_history_url(final_url);
                }
            }
            Ok(FetchOutcome::Blocked { url, reason }) => {
                self.shield.record_block(&url, &reason);
                let blocked_html = render_blocked_html(&url, &reason);
                let doc = parse_html(&blocked_html);
                let styles = compute_styles(&doc, &[]);
                self.current_url = url.clone();
                self.page_title = "Blocked by Nihility Shield".to_string();
                self.doc = doc;
                self.styles = styles;
                self.status_text = reason.to_string();
                if push_history {
                    self.push_history_url(url);
                }
            }
            Err(err) => {
                let err_html = render_error_html(&self.current_url, &err);
                let doc = parse_html(&err_html);
                let styles = compute_styles(&doc, &[]);
                self.page_title = "Navigation Error — Nihility".to_string();
                self.doc = doc;
                self.styles = styles;
                self.status_text = err;
                if push_history {
                    self.push_history_url(self.current_url.clone());
                }
            }
        }
        self.layout = layout_document(&self.doc, &self.styles, viewport_w, fonts);
    }

    fn push_history_url(&mut self, url: Url) {
        if let Some(idx) = self.history_index {
            if self.history.get(idx) == Some(&url) {
                return;
            }
            self.history.truncate(idx + 1);
        }
        self.history.push(url);
        self.history_index = Some(self.history.len() - 1);
    }
}

pub fn load_page_sync(url: &Url, policy: &ShieldPolicy) -> Result<FetchOutcome, String> {
    match fetch_document_checked(url, policy)? {
        Ok(resp) => {
            let doc = parse_html(&resp.body);
            let title = doc
                .title()
                .unwrap_or_else(|| resp.final_url.as_str().to_string());

            let ext_urls = doc.external_stylesheet_urls(&resp.final_url);
            let (css_blocks, blocked_subresources) =
                fetch_stylesheets_checked(&resp.final_url, &ext_urls, policy);
            let styles = compute_styles(&doc, &css_blocks);

            Ok(FetchOutcome::Loaded {
                final_url: resp.final_url,
                title,
                doc,
                styles,
                status: resp.status,
                blocked_subresources,
            })
        }
        Err((blocked_url, reason)) => Ok(FetchOutcome::Blocked {
            url: blocked_url,
            reason,
        }),
    }
}

fn render_notes_html(notes: &[String]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = String::from(r#"<div class="card"><ul>"#);
    for note in notes {
        out.push_str(&format!("<li>{}</li>", escape_html(note)));
    }
    out.push_str("</ul></div>");
    out
}

fn render_error_html(url: &Url, err: &str) -> String {
    let escaped_url = escape_html(url.as_str());
    let escaped_err = escape_html(err);
    format!(
        r#"<!doctype html><html><head><title>Error</title><style>
        body {{ background-color: #0e1017; color: #e4e7f0; padding: 48px 24px; }}
        .box {{ max-width: 680px; margin: 0 auto; background-color: #191d28; border: 1px solid #4a2431; padding: 24px; }}
        h1 {{ color: #ff7b8a; font-size: 24px; margin: 0 0 10px 0; }}
        code {{ background-color: #222738; padding: 2px 6px; }}
        a {{ color: #8b7aff; }}
        </style></head><body><div class="box">
        <h1>Unable to load page</h1>
        <p>Target: <code>{escaped_url}</code></p>
        <p>{escaped_err}</p>
        <p><a href="about:nihility">Return to Nihility Home</a></p>
        </div></body></html>"#
    )
}
