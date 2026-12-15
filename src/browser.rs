use crate::cookies::CookieJar;
use crate::devtools::{ConsoleEntry, ConsoleLevel, NetworkEntry, PageTimings, ScriptSourceInfo};
use crate::dom::{distill_reader_html, parse_html, Document, NodeId, ScriptSource};
use crate::downloads::{
    default_downloads_dir, write_confirmed_download, PendingDownload,
};
use crate::drivers::CapturePromptKind;
use crate::forms::{FormControlKind, FormMethod, FormState};
use crate::image_cache::{
    decode_animated_image_bytes, AnimatedSprite, ImageCache, MAX_IMAGE_BYTES,
};
use crate::importer::{
    import_bookmarks_auto, import_bookmarks_from_file, import_logins_from_file,
    percent_decode_path, Bookmark, BrowserSource, VaultEntry,
};
use crate::layout::{
    layout_document_with_viewport_scroll, EmbeddedFrame, LayoutOutput, MediaHitAction,
};
use crate::media::{
    decode_media_bytes, discover_media_sources, is_hls_playlist, parse_hls_m3u8, DecodedMedia,
    HlsPlaylist, MediaKind, MediaStreamUpdate, PlaybackInit, TabMediaState, MAX_MEDIA_BYTES,
    MEDIA_STREAM_WINDOW_BYTES,
};
use crate::net::{
    encode_form_urlencoded, fetch_binary_subresource, fetch_document_with_options,
    fetch_media_range_progressive, fetch_stylesheets_checked, fetch_text_subresource,
    normalize_url, stream_media_range_chunks,
};
use crate::paint::{FontEngine, RgbaSprite};
use crate::script::{JsMediaCommand, TabScriptRuntime};
use crate::shield::{escape_html, render_blocked_html, BlockReason, ShieldPolicy, ShieldState};
use crate::style::{
    compute_styles, compute_styles_for_viewport, extract_font_face_urls, StyleTree, StyleViewport,
};
use crate::webrtc::MicPermissionState;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use url::Url;
use winit::event_loop::EventLoopProxy;
use zeroize::{Zeroize, Zeroizing};

fn extract_form_query_param(query: Option<&str>, key: &str) -> Zeroizing<String> {
    let Some(q) = query else {
        return Zeroizing::new(String::new());
    };
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Zeroizing::new(percent_decode_path(&v.replace('+', " ")));
            }
        }
    }
    Zeroizing::new(String::new())
}

const MAX_CONCURRENT_FETCHES: usize = 4;
const MAX_ACTIVE_MEDIA_WORKERS: usize = 8;
static ACTIVE_MEDIA_WORKERS: AtomicUsize = AtomicUsize::new(0);
pub const MAX_TABS: usize = 16;

#[derive(Debug)]
pub enum AppEvent {
    FetchComplete {
        tab_id: u64,
        request_id: u64,
        push_history: bool,
        history_target_index: Option<usize>,
        result: Result<FetchOutcome, String>,
    },
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
pub enum FetchOutcome {
    Loaded {
        final_url: Url,
        title: String,
        doc: Document,
        external_css: Vec<String>,
        web_fonts: Vec<(String, Vec<u8>)>,
        scripts: Vec<(String, bool)>,
        status: u16,
        images: HashMap<String, Arc<RgbaSprite>>,
        animated_images: HashMap<String, AnimatedSprite>,
        frames: HashMap<String, EmbeddedFrame>,
        media: HashMap<String, DecodedMedia>,
        media_errors: HashMap<String, String>,
        set_cookies: Vec<(Url, String)>,
        blocked_subresources: Vec<(Url, BlockReason)>,
        network_log: Vec<NetworkEntry>,
        console_logs: Vec<ConsoleEntry>,
        timings: PageTimings,
        script_sources: Vec<ScriptSourceInfo>,
    },
    Blocked {
        url: Url,
        reason: BlockReason,
    },
    DownloadOffer {
        url: Url,
        pending: PendingDownload,
        status: u16,
        set_cookies: Vec<(Url, String)>,
    },
}

impl std::fmt::Debug for StyleTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StyleTree")
            .field("count", &self.styles.len())
            .finish()
    }
}

type MediaStreamOutcome = Result<Result<(Url, MediaStreamUpdate), (Url, BlockReason)>, String>;

enum MediaStreamEvent {
    Full(MediaJobOutcome),
    Chunk(MediaStreamOutcome),
}

struct InflightMediaJob {
    node_id: NodeId,
    kind: MediaKind,
    auto_play: bool,
    pending_muted: bool,
    pending_volume: f32,
    pending_seek: Option<f32>,
    rx: mpsc::Receiver<MediaStreamEvent>,
}

pub struct TabState {
    pub id: u64,
    pub history: Vec<Url>,
    pub history_index: Option<usize>,
    pub current_url: Url,
    pub page_title: String,
    pub status_text: String,
    pub doc: Document,
    pub raw_doc: Option<Document>,
    pub reader_mode: bool,
    pub styles: StyleTree,
    pub layout: LayoutOutput,
    pub page_images: HashMap<String, Arc<RgbaSprite>>,
    pub animated_images: HashMap<String, AnimatedSprite>,
    pub page_frames: HashMap<String, EmbeddedFrame>,
    pub last_anim_tick: Instant,
    pub anim_started_at: Instant,
    pub media: TabMediaState,
    inflight_media_jobs: Vec<InflightMediaJob>,
    pub external_css: Vec<String>,
    pub web_fonts: Vec<(String, Vec<u8>)>,
    pub script: Option<TabScriptRuntime>,
    pub forms: FormState,
    pub scroll_y: f32,
    pub container_scroll: HashMap<NodeId, f32>,
    pub loading: bool,
    pub hovered_link: Option<String>,
    pub focused_link: Option<usize>,
    pub pending_download: Option<PendingDownload>,
    pub network_log: Vec<NetworkEntry>,
    pub console_logs: Vec<ConsoleEntry>,
    pub timings: PageTimings,
    pub script_sources: Vec<ScriptSourceInfo>,
    pub opener_tab_id: Option<u64>,
    active_request_id: u64,
}

impl TabState {
    fn new(id: u64, initial_url: Url) -> Self {
        let empty_doc = parse_html("");
        let empty_styles = compute_styles(&empty_doc, &[]);
        Self {
            id,
            history: Vec::new(),
            history_index: None,
            current_url: initial_url,
            page_title: "Nihility".to_string(),
            status_text: String::new(),
            doc: empty_doc,
            raw_doc: None,
            reader_mode: false,
            styles: empty_styles,
            layout: LayoutOutput::empty(),
            page_images: HashMap::new(),
            animated_images: HashMap::new(),
            page_frames: HashMap::new(),
            last_anim_tick: Instant::now(),
            anim_started_at: Instant::now(),
            media: TabMediaState::default(),
            inflight_media_jobs: Vec::new(),
            external_css: Vec::new(),
            web_fonts: Vec::new(),
            script: None,
            forms: FormState::default(),
            scroll_y: 0.0,
            container_scroll: HashMap::new(),
            loading: false,
            hovered_link: None,
            focused_link: None,
            pending_download: None,
            network_log: Vec::new(),
            console_logs: Vec::new(),
            timings: PageTimings::default(),
            script_sources: Vec::new(),
            opener_tab_id: None,
            active_request_id: 0,
        }
    }

    pub fn can_go_back(&self) -> bool {
        self.history_index.map(|i| i > 0).unwrap_or(false)
    }

    pub fn pending_capture_prompt(&self) -> Option<(CapturePromptKind, String)> {
        self.script.as_ref()?.pending_capture_prompt()
    }

    pub fn active_capture_badges(&self) -> Vec<&'static str> {
        let Some(rt) = self.script.as_ref() else {
            return Vec::new();
        };
        let h = rt.host().borrow();
        let mut badges = Vec::new();
        if matches!(h.mic_permission, MicPermissionState::Granted(_)) {
            badges.push(CapturePromptKind::Microphone.active_badge());
        }
        if matches!(h.cam_permission, MicPermissionState::Granted(_)) {
            badges.push(CapturePromptKind::Camera.active_badge());
        }
        if matches!(h.screen_permission, MicPermissionState::Granted(_)) {
            badges.push(CapturePromptKind::Screen.active_badge());
        }
        if matches!(h.clipboard_read_permission, MicPermissionState::Granted(_)) {
            badges.push(CapturePromptKind::ClipboardRead.active_badge());
        }
        badges
    }

    pub fn can_go_forward(&self) -> bool {
        match self.history_index {
            Some(i) => i + 1 < self.history.len(),
            None => false,
        }
    }

    pub fn clamp_scroll(&mut self, viewport_h: f32) {
        if !self.scroll_y.is_finite() {
            self.scroll_y = 0.0;
        }
        let max_scroll = if self.layout.content_height.is_finite() && viewport_h.is_finite() {
            (self.layout.content_height - viewport_h).max(0.0)
        } else {
            0.0
        };
        self.scroll_y = self.scroll_y.clamp(0.0, max_scroll);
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

pub struct BrowserState {
    pub tabs: Vec<TabState>,
    pub active_tab: usize,
    pub shield: ShieldState,
    pub dark_mode: bool,
    pub bookmarks: Vec<Bookmark>,
    pub vault: Vec<VaultEntry>,
    pub vault_reveal_passwords: bool,
    pub vault_disk_enabled: bool,
    pub vault_disk_path: Option<PathBuf>,
    pub lan_sync: Option<crate::sync::LanSyncHandle>,
    pub import_notes: Vec<String>,
    pub image_cache: ImageCache,
    pub cookie_jar: CookieJar,
    pub local_storage: HashMap<String, HashMap<String, String>>,
    pending_window_opens: Vec<(u64, Url)>,
    pending_clipboard_writes: Vec<String>,
    next_tab_id: u64,
    next_request_id: u64,
    in_flight_fetches: Arc<AtomicUsize>,
}

impl BrowserState {
    pub fn new(initial_url: Url) -> Self {
        Self {
            tabs: vec![TabState::new(1, initial_url)],
            active_tab: 0,
            shield: ShieldState::new(),
            dark_mode: false,
            bookmarks: Vec::new(),
            vault: Vec::new(),
            vault_reveal_passwords: false,
            vault_disk_enabled: false,
            vault_disk_path: crate::vault_crypto::default_vault_path(),
            lan_sync: None,
            import_notes: Vec::new(),
            image_cache: ImageCache::new(),
            cookie_jar: CookieJar::new(),
            local_storage: HashMap::new(),
            pending_window_opens: Vec::new(),
            pending_clipboard_writes: Vec::new(),
            next_tab_id: 2,
            next_request_id: 1,
            in_flight_fetches: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn active(&self) -> &TabState {
        &self.tabs[self.active_tab]
    }

    pub fn active_mut(&mut self) -> &mut TabState {
        &mut self.tabs[self.active_tab]
    }

    pub fn can_go_back(&self) -> bool {
        self.active().can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.active().can_go_forward()
    }

    pub fn new_tab(
        &mut self,
        url: Url,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> usize {
        if self.tabs.len() >= MAX_TABS {
            self.active_mut().status_text = format!("Tab limit ({MAX_TABS}) reached.");
            return self.active_tab;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(TabState::new(id, url.clone()));
        self.active_tab = self.tabs.len() - 1;
        self.navigate_async(url, true, proxy, fonts, viewport_w);
        self.active_tab
    }

    pub fn open_popup_tab(
        &mut self,
        opener_tab_id: u64,
        url: Url,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> usize {
        if self.tabs.len() >= MAX_TABS {
            self.active_mut().status_text = format!("Tab limit ({MAX_TABS}) reached.");
            return self.active_tab;
        }
        let idx = self.new_tab(url, proxy, fonts, viewport_w);
        if let Some(tab) = self.tabs.get_mut(idx) {
            tab.opener_tab_id = Some(opener_tab_id);
        }
        idx
    }

    pub fn take_pending_window_opens(&mut self) -> Vec<(u64, Url)> {
        std::mem::take(&mut self.pending_window_opens)
    }

    pub fn take_pending_clipboard_write(&mut self) -> Option<String> {
        self.pending_clipboard_writes.drain(..).next_back()
    }

    pub fn switch_tab(
        &mut self,
        idx: usize,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if idx < self.tabs.len() {
            self.active_tab = idx;
            let wf = self.tabs[idx].web_fonts.clone();
            fonts.sync_web_fonts(&wf);
            self.relayout(fonts, viewport_w, viewport_h);
        }
    }

    pub fn cycle_tab(
        &mut self,
        forward: bool,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if self.tabs.len() <= 1 {
            return;
        }
        let next = if forward {
            (self.active_tab + 1) % self.tabs.len()
        } else if self.active_tab == 0 {
            self.tabs.len() - 1
        } else {
            self.active_tab - 1
        };
        self.switch_tab(next, fonts, viewport_w, viewport_h);
    }

    pub fn close_tab(
        &mut self,
        idx: usize,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if idx >= self.tabs.len() {
            return;
        }
        if self.tabs.len() == 1 {
            let home = Url::parse("about:nihility").unwrap();
            self.tabs[0].history.clear();
            self.tabs[0].history_index = None;
            self.tabs[0].network_log.clear();
            self.tabs[0].console_logs.clear();
            self.navigate_async(home, true, proxy, fonts, viewport_w);
            return;
        }
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if idx < self.active_tab {
            self.active_tab -= 1;
        }
        self.relayout(fonts, viewport_w, viewport_h);
    }

    pub fn import_bookmarks_from_browsers(&mut self) {
        let (list, notes) = import_bookmarks_auto();
        for bm in list {
            if !self
                .bookmarks
                .iter()
                .any(|e| e.url == bm.url && e.title == bm.title)
            {
                self.bookmarks.push(bm);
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

    /// Navigate from an untrusted/internal viewport `<a>` click with origin isolation.
    pub fn navigate_viewport_link(
        &mut self,
        href: &str,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let trimmed = href.trim();
        if trimmed.starts_with('#') {
            self.active_mut().scroll_y = 0.0;
            return;
        }
        let base_url = self.active().current_url.clone();
        let target = base_url
            .join(trimmed)
            .or_else(|_| normalize_url(trimmed));
        let Ok(url) = target else {
            return;
        };
        let is_reader_exit = self.active().reader_mode && url.as_str() == "nihility://toggle-reader";
        if !is_reader_exit {
            if let Err(reason) = self.shield.check_viewport_navigation(&base_url, &url) {
                let tab_idx = self.active_tab;
                self.cancel_pending_requests(tab_idx);
                self.apply_outcome_to_tab(
                    tab_idx,
                    Ok(FetchOutcome::Blocked { url, reason }),
                    false,
                    None,
                    fonts,
                    viewport_w,
                );
                return;
            }
        }
        let is_same_site = base_url.origin() == url.origin();
        self.navigate_with_target(
            url,
            true,
            None,
            is_same_site,
            None,
            proxy,
            fonts,
            viewport_w,
        );
    }

    fn cancel_pending_requests(&mut self, tab_idx: usize) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        if let Some(tab) = self.tabs.get_mut(tab_idx) {
            tab.active_request_id = id;
            tab.loading = false;
        }
        id
    }

    pub fn navigate_async(
        &mut self,
        url: Url,
        push_history: bool,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        self.navigate_with_target(url, push_history, None, true, None, proxy, fonts, viewport_w);
    }

    pub fn submit_form(
        &mut self,
        trigger_node: NodeId,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let base_url = self.active().current_url.clone();
        let Some(sub) =
            self.active()
                .forms
                .collect_submission(&self.active().doc, trigger_node, &base_url)
        else {
            return;
        };
        if let Err(reason) = self.shield.check_viewport_navigation(&base_url, &sub.action_url) {
            let tab_idx = self.active_tab;
            self.cancel_pending_requests(tab_idx);
            self.apply_outcome_to_tab(
                tab_idx,
                Ok(FetchOutcome::Blocked {
                    url: sub.action_url,
                    reason,
                }),
                false,
                None,
                fonts,
                viewport_w,
            );
            return;
        }
        if sub.action_url.scheme() == "nihility" && base_url.scheme() == "about" && base_url.path() == "vault" {
            let action = sub
                .action_url
                .host_str()
                .unwrap_or(sub.action_url.path())
                .to_string();
            if matches!(
                action.as_str(),
                "vault-save"
                    | "vault-unlock"
                    | "sync-webdav-push"
                    | "sync-webdav-pull"
                    | "sync-lan-host"
                    | "sync-lan-pull"
            ) {
                let mut fields = sub.fields;
                let tab_idx = self.active_tab;
                // Wipe sensitive field bytes out of form controls and DOM attributes immediately.
                for ctrl in self.tabs[tab_idx].forms.controls.values_mut() {
                    if ctrl.kind == FormControlKind::Password {
                        ctrl.text.zeroize();
                    }
                }
                for node in &mut self.tabs[tab_idx].doc.nodes {
                    if let crate::dom::NodeData::Element(el) = &mut node.data {
                        if el.tag == "input"
                            && el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password"))
                        {
                            for (k, v) in &mut el.attrs {
                                if k.eq_ignore_ascii_case("value") {
                                    v.zeroize();
                                }
                            }
                            el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("value"));
                        }
                    }
                }
                self.cancel_pending_requests(tab_idx);
                self.perform_vault_and_sync_action(tab_idx, &action, &mut fields, fonts, viewport_w);
                for (_, mut v) in fields {
                    v.zeroize();
                }
                return;
            }
        }
        let encoded = encode_form_urlencoded(&sub.fields);
        let same_site = base_url.origin() == sub.action_url.origin();
        match sub.method {
            FormMethod::Get => {
                let mut target = sub.action_url;
                target.set_query(if encoded.is_empty() {
                    None
                } else {
                    Some(&encoded)
                });
                self.navigate_with_target(target, true, None, same_site, None, proxy, fonts, viewport_w);
            }
            FormMethod::Post => {
                self.navigate_with_target(
                    sub.action_url,
                    true,
                    None,
                    same_site,
                    Some(encoded),
                    proxy,
                    fonts,
                    viewport_w,
                );
            }
        }
    }

    pub fn handle_control_click(
        &mut self,
        node_id: NodeId,
        kind: FormControlKind,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        match kind {
            FormControlKind::SubmitButton => {
                self.submit_form(node_id, proxy, fonts, viewport_w);
            }
            FormControlKind::Checkbox => {
                self.active_mut().forms.toggle_checkbox(node_id);
                let checked = self
                    .active()
                    .forms
                    .controls
                    .get(&node_id)
                    .map(|c| c.checked)
                    .unwrap_or(false);
                if let Some(node) = self.active_mut().doc.nodes.get_mut(node_id) {
                    if let crate::dom::NodeData::Element(el) = &mut node.data {
                        if checked {
                            if !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("checked")) {
                                el.attrs.push(("checked".to_string(), "true".to_string()));
                            }
                        } else {
                            el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("checked"));
                        }
                    }
                }
                self.sync_form_node_to_script(node_id, None, Some(checked), "change", fonts, viewport_w, viewport_h);
                self.relayout(fonts, viewport_w, viewport_h);
            }
            FormControlKind::Text | FormControlKind::Password | FormControlKind::Textarea => {
                let tab = &mut self.tabs[self.active_tab];
                let url_clone = tab.current_url.clone();
                tab.forms.focus_control(node_id);
                tab.forms
                    .update_autofill_offer(&tab.doc, &url_clone, &self.vault);
                self.relayout(fonts, viewport_w, viewport_h);
            }
            FormControlKind::File => {
                if let Some(res) = crate::drivers::pick_upload_file_with_rfd() {
                    match res {
                        Ok(picked) => {
                            let fake_path = picked.fake_path.clone();
                            let name = picked.display_name.clone();
                            let bytes = picked.bytes;
                            {
                                let tab = &mut self.tabs[self.active_tab];
                                tab.forms.set_uploaded_file(
                                    node_id,
                                    fake_path.clone(),
                                    name.clone(),
                                    bytes.clone(),
                                );
                                tab.doc.set_attribute(node_id, "value", &fake_path);
                                tab.status_text = format!("Selected file: {name}");
                                if let Some(rt) = &mut tab.script {
                                    rt.set_uploaded_file(node_id, &name, &fake_path, &bytes);
                                }
                            }
                            self.sync_form_node_to_script(
                                node_id,
                                Some(fake_path),
                                None,
                                "change",
                                fonts,
                                viewport_w,
                                viewport_h,
                            );
                        }
                        Err(err) => {
                            self.active_mut().status_text = format!("File pick error: {err}");
                        }
                    }
                    self.relayout(fonts, viewport_w, viewport_h);
                }
            }
        }
    }

    pub fn export_active_tab_pdf(&mut self) {
        let (title, layout) = {
            let tab = self.active();
            (tab.page_title.clone(), tab.layout.clone())
        };
        match crate::drivers::export_layout_to_pdf(&title, &layout)
            .and_then(|bytes| crate::drivers::save_pdf_with_rfd(&title, &bytes))
        {
            Ok(Some(path)) => {
                self.active_mut().status_text = format!("Exported PDF: {}", path.display());
            }
            Ok(None) => {
                self.active_mut().status_text = "PDF export cancelled".to_string();
            }
            Err(err) => {
                self.active_mut().status_text = format!("PDF export failed: {err}");
            }
        }
    }

    pub fn apply_autofill(&mut self, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        if self.active_mut().forms.apply_autofill() {
            let pairs: Vec<(NodeId, String)> = self
                .active()
                .forms
                .controls
                .iter()
                .filter(|(_, c)| !c.text.is_empty())
                .map(|(&nid, c)| (nid, c.text.clone()))
                .collect();
            for (nid, val) in pairs {
                self.active_mut().doc.set_attribute(nid, "value", &val);
            }
            self.relayout(fonts, viewport_w, viewport_h);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn navigate_with_target(
        &mut self,
        url: Url,
        push_history: bool,
        history_target_index: Option<usize>,
        is_same_site: bool,
        post_body: Option<String>,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let tab_idx = self.active_tab;
        self.tabs[tab_idx].hovered_link = None;

        if self.handle_internal_action(&url, fonts, viewport_w) {
            return;
        }

        if url.scheme() == "about" {
            self.cancel_pending_requests(tab_idx);
            self.tabs[tab_idx].current_url = url.clone();
            if let Some(outcome) = self.render_internal_about(&url) {
                self.apply_outcome_to_tab(
                    tab_idx,
                    Ok(outcome),
                    push_history,
                    history_target_index,
                    fonts,
                    viewport_w,
                );
                return;
            }
            let res = load_page_sync(&url, &self.shield.policy);
            self.apply_outcome_to_tab(tab_idx, res, push_history, history_target_index, fonts, viewport_w);
            return;
        }

        if let Err(reason) = self.shield.check_url(&url) {
            self.cancel_pending_requests(tab_idx);
            self.apply_outcome_to_tab(
                tab_idx,
                Ok(FetchOutcome::Blocked { url, reason }),
                push_history,
                history_target_index,
                fonts,
                viewport_w,
            );
            return;
        }

        if self.in_flight_fetches.load(Ordering::Relaxed) >= MAX_CONCURRENT_FETCHES {
            self.tabs[tab_idx].status_text =
                "Busy: wait for active network requests to finish.".to_string();
            return;
        }

        let tab_id = self.tabs[tab_idx].id;
        let request_id = self.cancel_pending_requests(tab_idx);
        self.tabs[tab_idx].loading = true;
        self.tabs[tab_idx].status_text = format!("Loading {url}...");

        let proxy = proxy.clone();
        let policy = self.shield.policy.clone();
        let jar_snapshot = self.cookie_jar.clone();
        let in_flight = self.in_flight_fetches.clone();
        in_flight.fetch_add(1, Ordering::Relaxed);
        std::thread::spawn(move || {
            let result = load_page_with_options(
                &url,
                &policy,
                &jar_snapshot,
                is_same_site,
                post_body.as_deref(),
            );
            in_flight.fetch_sub(1, Ordering::Relaxed);
            let _ = proxy.send_event(AppEvent::FetchComplete {
                tab_id,
                request_id,
                push_history,
                history_target_index,
                result,
            });
        });
    }

    fn perform_vault_and_sync_action(
        &mut self,
        tab_idx: usize,
        action: &str,
        fields: &mut [(String, String)],
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let mut take_field = |key: &str| -> Zeroizing<String> {
            for (k, v) in fields.iter_mut() {
                if k == key {
                    return Zeroizing::new(std::mem::take(v));
                }
            }
            Zeroizing::new(String::new())
        };
        let pass = take_field("passphrase");
        match action {
            "vault-save" | "vault-unlock" => {
                self.perform_vault_action(tab_idx, action, pass, fonts, viewport_w);
                return;
            }
            "sync-webdav-push" => {
                let ep = take_field("endpoint");
                let user = take_field("webdav_user");
                let wd_pass = take_field("webdav_pass");
                match crate::sync::sync_webdav_push(
                    &ep,
                    &user,
                    wd_pass,
                    &pass,
                    &self.bookmarks,
                    &self.vault,
                ) {
                    Ok(bytes) => {
                        self.import_notes = vec![format!(
                            "E2EE Sync Pushed {bytes} ciphertext bytes to BYO WebDAV endpoint."
                        )];
                    }
                    Err(e) => self.import_notes = vec![format!("WebDAV push failed: {e}")],
                }
            }
            "sync-webdav-pull" => {
                let ep = take_field("endpoint");
                let user = take_field("webdav_user");
                let wd_pass = take_field("webdav_pass");
                match crate::sync::sync_webdav_pull(&ep, &user, wd_pass, &pass) {
                    Ok((bms, logins)) => {
                        let (ab, al) = crate::sync::merge_synced_items(
                            &mut self.bookmarks,
                            &mut self.vault,
                            bms,
                            logins,
                        );
                        self.import_notes = vec![format!(
                            "E2EE WebDAV Pull decrypted and merged {ab} bookmark(s) and {al} login(s)."
                        )];
                    }
                    Err(e) => self.import_notes = vec![format!("WebDAV pull failed: {e}")],
                }
            }
            "sync-lan-host" => {
                if let Some(old) = self.lan_sync.take() {
                    old.stop();
                }
                match crate::sync::start_lan_sync_host(false, &pass, &self.bookmarks, &self.vault) {
                    Ok(handle) => {
                        let msg = format!(
                            "LAN E2EE Sync Host listening on http://{}:{} with one-time pairing token: {}",
                            handle.bind_ip, handle.port, handle.pair_token
                        );
                        self.lan_sync = Some(handle);
                        self.import_notes = vec![msg];
                    }
                    Err(e) => self.import_notes = vec![format!("LAN Sync host failed: {e}")],
                }
            }
            "sync-lan-pull" => {
                let peer_url = take_field("peer_url");
                let pair_tok = take_field("pair_token");
                match crate::sync::sync_lan_peer_pull(&peer_url, &pair_tok, &pass) {
                    Ok((bms, logins)) => {
                        let (ab, al) = crate::sync::merge_synced_items(
                            &mut self.bookmarks,
                            &mut self.vault,
                            bms,
                            logins,
                        );
                        self.import_notes = vec![format!(
                            "LAN Peer Sync merged {ab} bookmark(s) and {al} login(s)."
                        )];
                    }
                    Err(e) => self.import_notes = vec![format!("LAN Sync pull failed: {e}")],
                }
            }
            _ => {}
        }
        drop(pass);
        let target = Url::parse("about:vault").unwrap();
        self.tabs[tab_idx].current_url = target.clone();
        if let Some(outcome) = self.render_internal_about(&target) {
            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
        }
    }

    fn perform_vault_action(
        &mut self,
        tab_idx: usize,
        action: &str,
        pass: Zeroizing<String>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        match action {
            "vault-save" => {
                if let Some(path) = self.vault_disk_path.clone() {
                    match crate::vault_crypto::write_encrypted_vault(
                        &path,
                        &pass,
                        &self.bookmarks,
                        &self.vault,
                    ) {
                        Ok(()) => {
                            self.vault_disk_enabled = true;
                            self.import_notes = vec![format!(
                                "Encrypted {} bookmark(s) and {} login(s) to {} (Argon2id + AES-256-GCM).",
                                self.bookmarks.len(),
                                self.vault.len(),
                                path.display()
                            )];
                        }
                        Err(err) => {
                            self.import_notes = vec![format!("Encrypted vault save failed: {err}")];
                        }
                    }
                }
            }
            "vault-unlock" => {
                if let Some(path) = self.vault_disk_path.clone() {
                    match crate::vault_crypto::read_encrypted_vault(&path, &pass) {
                        Ok((bms, logins)) => {
                            for entry in &mut self.vault {
                                entry.wipe_secret();
                            }
                            self.bookmarks = bms;
                            self.vault = logins;
                            self.vault_disk_enabled = true;
                            self.import_notes = vec![format!(
                                "Unlocked encrypted vault: {} bookmark(s) and {} login(s) loaded to RAM.",
                                self.bookmarks.len(),
                                self.vault.len()
                            )];
                        }
                        Err(err) => {
                            self.import_notes = vec![format!("Vault unlock failed: {err}")];
                        }
                    }
                }
            }
            _ => {}
        }
        drop(pass);
        let target = Url::parse("about:vault").unwrap();
        self.tabs[tab_idx].current_url = target.clone();
        if let Some(outcome) = self.render_internal_about(&target) {
            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
        }
    }

    fn handle_internal_action(
        &mut self,
        url: &Url,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> bool {
        let tab_idx = self.active_tab;
        match url.scheme() {
            "import-logins" => {
                self.cancel_pending_requests(tab_idx);
                let decoded_path = percent_decode_path(url.path());
                self.import_logins_csv_path(&decoded_path);
                let vault_url = Url::parse("about:vault").unwrap();
                self.tabs[tab_idx].current_url = vault_url.clone();
                if let Some(outcome) = self.render_internal_about(&vault_url) {
                    self.apply_outcome_to_tab(tab_idx, Ok(outcome), true, None, fonts, viewport_w);
                }
                true
            }
            "import-bookmarks" => {
                self.cancel_pending_requests(tab_idx);
                let decoded_path = percent_decode_path(url.path());
                self.import_bookmarks_file_path(&decoded_path);
                let bm_url = Url::parse("about:bookmarks").unwrap();
                self.tabs[tab_idx].current_url = bm_url.clone();
                if let Some(outcome) = self.render_internal_about(&bm_url) {
                    self.apply_outcome_to_tab(tab_idx, Ok(outcome), true, None, fonts, viewport_w);
                }
                true
            }
            "nihility" => {
                self.cancel_pending_requests(tab_idx);
                let action = url.host_str().unwrap_or(url.path());
                match action {
                    "import-bookmarks" => {
                        self.import_bookmarks_from_browsers();
                        let target = Url::parse("about:bookmarks").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "import-logins-downloads" => {
                        self.scan_downloads_for_password_csv();
                        let target = Url::parse("about:vault").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-vault-reveal" => {
                        self.vault_reveal_passwords = !self.vault_reveal_passwords;
                        let target = Url::parse("about:vault").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "vault-save" | "vault-unlock" => {
                        self.import_notes = vec![
                            "Vault passphrase actions require POST submission from the about:vault form."
                                .to_string(),
                        ];
                        let target = Url::parse("about:vault").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "vault-lock" => {
                        if let Some(h) = self.lan_sync.take() {
                            h.stop();
                        }
                        for entry in &mut self.vault {
                            entry.wipe_secret();
                        }
                        self.vault.clear();
                        self.bookmarks.clear();
                        for tab in &mut self.tabs {
                            tab.forms.wipe_sensitive();
                            for node in &mut tab.doc.nodes {
                                if let crate::dom::NodeData::Element(el) = &mut node.data {
                                    if el.tag == "input"
                                        && el
                                            .attr("type")
                                            .is_some_and(|t| t.eq_ignore_ascii_case("password"))
                                    {
                                        for (k, v) in &mut el.attrs {
                                            if k.eq_ignore_ascii_case("value") {
                                                v.zeroize();
                                            }
                                        }
                                        el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("value"));
                                    }
                                }
                            }
                        }
                        self.vault_reveal_passwords = false;
                        self.vault_disk_enabled = false;
                        self.import_notes = vec![
                            "RAM vault locked and zeroized. Encrypted disk file untouched."
                                .to_string(),
                        ];
                        for idx in 0..self.tabs.len() {
                            if self.tabs[idx].current_url.as_str() == "about:vault" {
                                let target = Url::parse("about:vault").unwrap();
                                if let Some(outcome) = self.render_internal_about(&target) {
                                    self.apply_outcome_to_tab(idx, Ok(outcome), false, None, fonts, viewport_w);
                                }
                            }
                        }
                    }
                    "vault-wipe" => {
                        if let Some(path) = self.vault_disk_path.clone() {
                            match crate::vault_crypto::wipe_encrypted_vault(&path) {
                                Ok(()) => {
                                    self.vault_disk_enabled = false;
                                    self.import_notes = vec![format!(
                                        "Overwrote with zeros and deleted encrypted vault at {}.",
                                        path.display()
                                    )];
                                }
                                Err(err) => {
                                    self.import_notes = vec![format!("Vault wipe failed: {err}")];
                                }
                            }
                        }
                        let target = Url::parse("about:vault").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-https-only" => {
                        self.shield.policy.https_only = !self.shield.policy.https_only;
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-adblock" => {
                        self.shield.policy.block_ads_and_trackers =
                            !self.shield.policy.block_ads_and_trackers;
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "cycle-doh" => {
                        let mut np = crate::doh::get_net_policy();
                        np.doh = np.doh.cycle_next();
                        crate::doh::set_net_policy(np);
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-tor" => {
                        let mut np = crate::doh::get_net_policy();
                        np.proxy = match np.proxy {
                            crate::doh::ProxyMode::Direct => crate::doh::ProxyMode::Tor,
                            _ => crate::doh::ProxyMode::Direct,
                        };
                        let allow_udp = np.proxy == crate::doh::ProxyMode::Direct;
                        crate::doh::set_net_policy(np);
                        for tab in &mut self.tabs {
                            if let Some(rt) = &mut tab.script {
                                rt.set_webrtc_udp_allowed(allow_udp);
                                if !allow_udp {
                                    let mut h = rt.host().borrow_mut();
                                    h.rtc_manager.peers.clear();
                                    h.rtc_manager.mic = None;
                                    h.rtc_manager.video_source = None;
                                    h.rtc_video_nodes.clear();
                                }
                            }
                        }
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-dark" => {
                        self.toggle_dark_mode(fonts, viewport_w, 800.0);
                        if self.tabs[tab_idx].current_url.as_str() == "about:shield" {
                            let target = Url::parse("about:shield").unwrap();
                            if let Some(outcome) = self.render_internal_about(&target) {
                                self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                            }
                        }
                    }
                    "toggle-reader" => {
                        self.toggle_reader_mode(fonts, viewport_w, 800.0);
                    }
                    "import-filterlist" => {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Load EasyList / uBlock Filterlist (.txt)")
                            .add_filter("Filterlist", &["txt"])
                            .pick_file()
                        {
                            if let Ok(bytes) = crate::net::read_file_bounded(&path, 8 * 1024 * 1024) {
                                let txt = String::from_utf8_lossy(&bytes);
                                let added = crate::shield::load_custom_filterlist_text(&txt);
                                self.import_notes = vec![format!(
                                    "Loaded {added} filter rules from {}.",
                                    path.display()
                                )];
                            }
                        }
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "reset-filterlist" => {
                        crate::shield::reset_filterlist_defaults();
                        self.import_notes = vec!["Reset ad/tracker filterlist to defaults.".to_string()];
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "import-userscript" => {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Install Userscript (.user.js)")
                            .add_filter("Userscript", &["js"])
                            .pick_file()
                        {
                            if let Ok(bytes) = crate::net::read_file_bounded(
                                &path,
                                crate::userscripts::MAX_USERSCRIPT_BYTES,
                            ) {
                                let src = String::from_utf8_lossy(&bytes);
                                if let Ok(mut reg) = crate::userscripts::global_userscript_registry().write() {
                                    match reg.add_from_source(&src) {
                                        Ok(id) => self.import_notes = vec![format!("Installed userscript {id} from {}.", path.display())],
                                        Err(e) => self.import_notes = vec![format!("Userscript rejected: {e}")],
                                    }
                                }
                            }
                        }
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-userscript" => {
                        let id = extract_form_query_param(url.query(), "id");
                        if let Ok(mut reg) = crate::userscripts::global_userscript_registry().write() {
                            reg.toggle(id.as_str());
                        }
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "remove-userscript" => {
                        let id = extract_form_query_param(url.query(), "id");
                        if let Ok(mut reg) = crate::userscripts::global_userscript_registry().write() {
                            reg.remove(id.as_str());
                        }
                        let target = Url::parse("about:shield").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "import-ext-archive" => {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_title("Load WebExtension Archive (.zip / .xpi / .crx)")
                            .add_filter("WebExtension", &["zip", "xpi", "crx"])
                            .pick_file()
                        {
                            if let Ok(bytes) = crate::net::read_file_bounded(
                                &path,
                                crate::extensions::MAX_EXTENSION_ARCHIVE_BYTES,
                            ) {
                                if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                                    match reg.load_from_archive_bytes(&bytes) {
                                        Ok(id) => self.import_notes = vec![format!("Installed extension {id} from {}.", path.display())],
                                        Err(e) => self.import_notes = vec![format!("Extension rejected: {e}")],
                                    }
                                }
                            }
                        }
                        let target = Url::parse("about:extensions").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "import-ext-dir" => {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_title("Load Unpacked Extension Folder (containing manifest.json)")
                            .pick_folder()
                        {
                            if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                                match reg.load_from_dir(&dir) {
                                    Ok(id) => self.import_notes = vec![format!("Loaded unpacked extension {id} from {}.", dir.display())],
                                    Err(e) => self.import_notes = vec![format!("Unpacked extension rejected: {e}")],
                                }
                            }
                        }
                        let target = Url::parse("about:extensions").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "toggle-ext" => {
                        let id = extract_form_query_param(url.query(), "id");
                        if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                            reg.toggle(id.as_str());
                        }
                        let target = Url::parse("about:extensions").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "remove-ext" => {
                        let id = extract_form_query_param(url.query(), "id");
                        if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                            reg.remove(id.as_str());
                        }
                        let target = Url::parse("about:extensions").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "clear-ext-storage" => {
                        let id = extract_form_query_param(url.query(), "id");
                        if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                            reg.admin_clear_storage(id.as_str());
                        }
                        let target = Url::parse("about:extensions").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "sync-lan-stop" => {
                        if let Some(h) = self.lan_sync.take() {
                            h.stop();
                        }
                        self.import_notes = vec!["Stopped LAN E2EE Sync listener.".to_string()];
                        let target = Url::parse("about:vault").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        if let Some(outcome) = self.render_internal_about(&target) {
                            self.apply_outcome_to_tab(tab_idx, Ok(outcome), false, None, fonts, viewport_w);
                        }
                    }
                    "export-pdf" => {
                        self.export_active_tab_pdf();
                    }
                    "clear-session" => {
                        for idx in 0..self.tabs.len() {
                            self.cancel_pending_requests(idx);
                        }
                        for tab in &mut self.tabs {
                            tab.history.clear();
                            tab.history_index = None;
                            tab.page_title = "Nihility".to_string();
                            tab.status_text.clear();
                            tab.network_log.clear();
                            tab.console_logs.clear();
                            tab.page_images.clear();
                            tab.animated_images.clear();
                            tab.page_frames.clear();
                            tab.media.reset();
                            tab.inflight_media_jobs.clear();
                            tab.external_css.clear();
                            tab.web_fonts.clear();
                            tab.script = None;
                            tab.doc = parse_html("");
                            tab.raw_doc = None;
                            tab.reader_mode = false;
                            tab.forms.reset();
                            tab.hovered_link = None;
                            tab.focused_link = None;
                            tab.pending_download = None;
                            tab.script_sources.clear();
                            tab.opener_tab_id = None;
                        }
                        if let Ok(mut reg) = crate::userscripts::global_userscript_registry().write() {
                            reg.storage.clear();
                        }
                        crate::shield::reset_filterlist_defaults();
                        if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
                            reg.clear_runtime_session();
                        }
                        self.image_cache.clear();
                        self.cookie_jar.clear();
                        self.local_storage.clear();
                        self.pending_window_opens.clear();
                        self.pending_clipboard_writes.clear();
                        if let Some(h) = self.lan_sync.take() {
                            h.stop();
                        }
                        self.bookmarks.clear();
                        for entry in &mut self.vault {
                            entry.wipe_secret();
                        }
                        self.vault.clear();
                        self.vault_reveal_passwords = false;
                        self.vault_disk_enabled = false;
                        self.import_notes = vec![
                            "Session cleared: RAM history, bookmarks, image cache, cookies, and logins wiped."
                                .to_string(),
                        ];
                        self.shield.blocked_ads = 0;
                        self.shield.blocked_malware = 0;
                        self.shield.blocked_http = 0;
                        self.shield.recent_blocked.clear();
                        crate::doh::clear_doh_cache();
                        crate::transport::clear_alt_svc_cache();
                        fonts.sync_web_fonts(&[]);
                        let target = Url::parse("about:nihility").unwrap();
                        self.tabs[tab_idx].current_url = target.clone();
                        let res = load_page_sync(&target, &self.shield.policy);
                        self.apply_outcome_to_tab(tab_idx, res, true, None, fonts, viewport_w);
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
                            && (lower.contains("password")
                                || lower.contains("brave")
                                || lower.contains("chrome"))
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
            "extensions" => self.render_extensions_html(),
            "ext-popup" => self.render_ext_popup_html(url.query()),
            _ => return None,
        };
        let doc = parse_html(&html);
        let title = doc.title().unwrap_or_else(|| url.as_str().to_string());
        Some(FetchOutcome::Loaded {
            final_url: url.clone(),
            title,
            doc,
            status: 200,
            images: HashMap::new(),
            animated_images: HashMap::new(),
            frames: HashMap::new(),
            media: HashMap::new(),
            media_errors: HashMap::new(),
            external_css: Vec::new(),
            web_fonts: Vec::new(),
            scripts: Vec::new(),
            set_cookies: Vec::new(),
            blocked_subresources: Vec::new(),
            network_log: vec![NetworkEntry {
                kind: "DOC",
                status: "200".to_string(),
                blocked: false,
                url: url.as_str().to_string(),
            }],
            console_logs: vec![ConsoleEntry {
                level: ConsoleLevel::Info,
                message: format!("Rendered internal page {url}"),
            }],
            timings: PageTimings::default(),
            script_sources: Vec::new(),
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
            items.push_str("<p>No logins in memory. Export passwords as CSV/JSON from Chrome, Brave, Edge, Bitwarden, or KeePassXC, then click Scan Downloads or enter <code>import-logins:C:\\path\\Passwords.csv</code> in the URL bar.</p>");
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
        let disk_exists = self
            .vault_disk_path
            .as_ref()
            .map(|p| p.exists())
            .unwrap_or(false);
        let disk_status = if self.vault_disk_enabled {
            "Unlocked &amp; Opt-In Encrypted Persistence Active (Argon2id + AES-256-GCM)"
        } else if disk_exists {
            "Encrypted Vault Found on Disk (Locked — Zero-Log RAM Active)"
        } else {
            "Zero-Log RAM-Only Default (No Disk File Created)"
        };
        let lan_status = match &self.lan_sync {
            Some(h) => format!(
                "LAN E2EE Host ACTIVE on port <code>{}</code> · Pair Token: <code>{}</code> (<a href=\"nihility://sync-lan-stop\">Stop Host</a>)",
                h.port,
                escape_html(&h.pair_token)
            ),
            None => "LAN Sync Host: Offline (zero-account E2EE on demand)".to_string(),
        };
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
            <p>Status: <strong>{disk_status}</strong>. Zero-log default: zero history or tracking ever touches disk.</p>
            <p><a href="nihility://import-logins-downloads">Scan Downloads for Chrome/Brave CSV</a> | <a href="nihility://toggle-vault-reveal">{toggle_label}</a> | <a href="nihility://vault-lock">Lock RAM Vault</a> | <a href="nihility://vault-wipe">Shred Disk Vault</a> | <a href="about:nihility">Home</a></p>
            <div class="card">
              <form action="nihility://vault-save" method="POST"><label>Encrypt &amp; Save Bookmarks/Logins (Opt-In): </label><input type="password" name="passphrase" placeholder="Master passphrase"><button type="submit">Encrypt &amp; Save</button></form>
              <form action="nihility://vault-unlock" method="POST"><label>Unlock Encrypted Disk Vault: </label><input type="password" name="passphrase" placeholder="Master passphrase"><button type="submit">Unlock</button></form>
            </div>
            <div class="card">
              <h2>Zero-Account E2EE Sync (LAN Peer &amp; BYO WebDAV)</h2>
              <p>{lan_status}</p>
              <form action="nihility://sync-lan-host" method="POST"><label>Start LAN Sync Host: </label><input type="password" name="passphrase" placeholder="E2EE passphrase"><button type="submit">Start LAN Host</button></form>
              <form action="nihility://sync-lan-pull" method="POST"><label>Pull from LAN Peer: </label><input type="text" name="peer_url" placeholder="http://192.168.1.10:PORT"><input type="text" name="pair_token" placeholder="Pair token"><input type="password" name="passphrase" placeholder="E2EE passphrase"><button type="submit">Pull &amp; Decrypt</button></form>
              <form action="nihility://sync-webdav-push" method="POST"><label>Push to BYO WebDAV (HTTPS): </label><input type="text" name="endpoint" placeholder="https://dav.example/nihility/vault.nih"><input type="text" name="webdav_user" placeholder="User"><input type="password" name="webdav_pass" placeholder="WebDAV pass"><input type="password" name="passphrase" placeholder="E2EE passphrase"><button type="submit">Encrypt &amp; Push</button></form>
              <form action="nihility://sync-webdav-pull" method="POST"><label>Pull from BYO WebDAV (HTTPS): </label><input type="text" name="endpoint" placeholder="https://dav.example/nihility/vault.nih"><input type="text" name="webdav_user" placeholder="User"><input type="password" name="webdav_pass" placeholder="WebDAV pass"><input type="password" name="passphrase" placeholder="E2EE passphrase"><button type="submit">Pull &amp; Decrypt</button></form>
            </div>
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
        let (net_rules, cos_rules) = crate::shield::filterlist_rule_counts();
        let us_html = crate::userscripts::global_userscript_registry()
            .read()
            .map(|reg| {
                if reg.scripts.is_empty() {
                    "<p>No *.user.js scripts installed.</p>".to_string()
                } else {
                    let mut s = String::from("<ul>");
                    for sc in &reg.scripts {
                        let state = if sc.enabled { "ON" } else { "OFF" };
                        let eid = escape_html(&sc.id);
                        s.push_str(&format!(
                            "<li><strong>{}</strong> (v{}) [{}] <a href=\"nihility://toggle-userscript?id={}\">Toggle</a> | <a href=\"nihility://remove-userscript?id={}\">Remove</a></li>",
                            escape_html(&sc.name),
                            escape_html(&sc.version),
                            state,
                            eid,
                            eid
                        ));
                    }
                    s.push_str("</ul>");
                    s
                }
            })
            .unwrap_or_else(|_| "<p>Unavailable</p>".to_string());
        format!(
            r#"<!doctype html><html><head><title>Nihility Shield</title><style>
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 36px 24px; }}
            .shell {{ max-width: 820px; margin: 0 auto; }}
            .card {{ background-color: #171b26; border: 1px solid #282f42; padding: 20px; margin: 14px 0; }}
            h1 {{ color: #ffffff; font-size: 28px; margin: 0 0 8px 0; }}
            a {{ color: #9f8cff; }}
            code {{ background-color: #202636; padding: 2px 6px; }}
            </style></head><body><div class="shell">
            <h1>Nihility Privacy Shield &amp; Add-ons</h1>
            <div class="card">
              <ul>
                <li>Total blocked this session: <strong>{}</strong> (Ads/Trackers: {}, Malware: {}, Insecure HTTP: {})</li>
                <li>HTTPS-Only Mode: <strong>{}</strong> (<a href="nihility://toggle-https-only">Toggle</a>)</li>
                <li>Ad &amp; Tracker Blocker: <strong>{}</strong> (<a href="nihility://toggle-adblock">Toggle</a>) · Filterlists: <strong>{net_rules}</strong> network, <strong>{cos_rules}</strong> cosmetic (<a href="nihility://import-filterlist">Import .txt</a> | <a href="nihility://reset-filterlist">Reset</a>)</li>
                <li>Encrypted DNS (DoH): <strong>{}</strong> (<a href="nihility://cycle-doh">Switch Provider</a>)</li>
                <li>Routing / Proxy Mode: <strong>{}</strong> (<a href="nihility://toggle-tor">Toggle Tor SOCKS5h</a>)</li>
                <li>Auto Dark Mode: <strong>{}</strong> (<a href="nihility://toggle-dark">Toggle Alt+D</a>) · Reader Mode: <a href="nihility://toggle-reader">Toggle Alt+R</a></li>
                <li>Malware Domain Blocker: <strong>ON</strong></li>
                <li>In-Memory Session Cookies: <strong>{} active (RAM-only, wiped on clear/exit)</strong></li>
                <li>Disk Logs / Persistent Cookies / Telemetry: <strong>DISABLED</strong></li>
              </ul>
            </div>
            <div class="card"><h2>Userscripts (*.user.js)</h2><p><a href="nihility://import-userscript">Install .user.js File</a></p>{us_html}</div>
            <p><a href="about:extensions">Manage Sandboxed WebExtensions</a> | <a href="nihility://clear-session">Clear All Session Data</a> | <a href="nihility://export-pdf">Export PDF</a> | <a href="about:nihility">Home</a></p>
            <div class="card"><h2>Recent Blocks (RAM only)</h2>{blocked_list}</div>
            </div></body></html>"#,
            self.shield.total_blocked(),
            self.shield.blocked_ads,
            self.shield.blocked_malware,
            self.shield.blocked_http,
            if self.shield.policy.https_only { "ON" } else { "OFF" },
            if self.shield.policy.block_ads_and_trackers { "ON" } else { "OFF" },
            escape_html(crate::doh::get_net_policy().doh.label()),
            escape_html(&crate::doh::get_net_policy().proxy.label()),
            if self.dark_mode { "ON" } else { "OFF" },
            self.cookie_jar.len()
        )
    }

    fn render_extensions_html(&self) -> String {
        let notes_html = render_notes_html(&self.import_notes);
        let list_html = crate::extensions::global_extension_registry()
            .read()
            .map(|reg| {
                if reg.extensions.is_empty() {
                    "<p>No WebExtensions loaded yet. Supported formats: unpacked folder (<code>manifest.json</code>), <code>.zip</code>, <code>.xpi</code>, and <code>.crx</code> (CRX2/CRX3).</p>".to_string()
                } else {
                    let mut s = String::from("<ul>");
                    for ext in &reg.extensions {
                        let status = if ext.enabled { "ON" } else { "OFF" };
                        let eid = escape_html(&ext.id);
                        let perms = if ext.manifest.permissions.is_empty() {
                            "none".to_string()
                        } else {
                            ext.manifest.permissions.join(", ")
                        };
                        let kb = reg.storage_bytes_used(&ext.id) / 1024;
                        let popup_link = if ext.manifest.default_popup.is_some() {
                            format!(" | <a href=\"about:ext-popup?id={eid}\">Open Popup</a>")
                        } else {
                            String::new()
                        };
                        s.push_str(&format!(
                            "<li><strong>{}</strong> (MV{} · v{}) [{}] — Permissions: <code>{}</code> · Storage: {kb} KiB / 4096 KiB · <a href=\"nihility://toggle-ext?id={eid}\">Toggle</a>{popup_link} | <a href=\"nihility://clear-ext-storage?id={eid}\">Wipe Storage</a> | <a href=\"nihility://remove-ext?id={eid}\">Remove</a></li>",
                            escape_html(&ext.manifest.name),
                            ext.manifest.manifest_version,
                            escape_html(&ext.manifest.version),
                            status,
                            escape_html(&perms)
                        ));
                    }
                    s.push_str("</ul>");
                    s
                }
            })
            .unwrap_or_else(|_| "<p>Extensions unavailable.</p>".to_string());
        format!(
            r#"<!doctype html><html><head><title>Nihility Extensions</title><style>
            body {{ background-color: #0e1017; color: #e4e7f0; padding: 36px 24px; }}
            .shell {{ max-width: 820px; margin: 0 auto; }}
            .card {{ background-color: #171b26; border: 1px solid #282f42; padding: 20px; margin: 14px 0; }}
            h1 {{ color: #ffffff; font-size: 28px; margin: 0 0 8px 0; }}
            a {{ color: #9f8cff; }}
            code {{ background-color: #202636; padding: 2px 6px; }}
            </style></head><body><div class="shell">
            <h1>Nihility Sandboxed Extensions (MV2 / MV3)</h1>
            <p>Extensions run isolated from <code>about:*</code> pages, vault credentials, and HTTP cookies (<code>4 MiB</code> local storage cap, <code>8 MiB</code> unpacked cap).</p>
            {notes_html}
            <div class="card">
              <p><a href="nihility://import-ext-archive">Load .zip / .xpi / .crx Archive</a> | <a href="nihility://import-ext-dir">Load Unpacked Folder</a> | <a href="about:shield">Shield</a> | <a href="about:nihility">Home</a></p>
              {list_html}
            </div>
            </div></body></html>"#
        )
    }

    fn render_ext_popup_html(&self, query: Option<&str>) -> String {
        let id = extract_form_query_param(query, "id");
        crate::extensions::global_extension_registry()
            .read()
            .ok()
            .and_then(|reg| reg.render_popup_html(&id).map(|(_, html)| html))
            .unwrap_or_else(|| {
                "<!doctype html><html><head><title>Extension Popup</title></head><body style=\"background:#0e1017;color:#e4e7f0;padding:24px;\"><p>Extension popup not found.</p><p><a style=\"color:#9f8cff;\" href=\"about:extensions\">Back to Extensions</a></p></body></html>".to_string()
            })
    }

    pub fn go_back(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let tab = self.active();
        if let Some(idx) = tab.history_index {
            if idx > 0 {
                let new_idx = idx - 1;
                let url = tab.history[new_idx].clone();
                self.navigate_with_target(url, false, Some(new_idx), true, None, proxy, fonts, viewport_w);
            }
        }
    }

    pub fn go_forward(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let tab = self.active();
        if let Some(idx) = tab.history_index {
            if idx + 1 < tab.history.len() {
                let new_idx = idx + 1;
                let url = tab.history[new_idx].clone();
                self.navigate_with_target(url, false, Some(new_idx), true, None, proxy, fonts, viewport_w);
            }
        }
    }

    pub fn reload(
        &mut self,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        let url = self.active().current_url.clone();
        let idx = self.active().history_index;
        self.navigate_with_target(url, false, idx, true, None, proxy, fonts, viewport_w);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn handle_fetch_complete(
        &mut self,
        tab_id: u64,
        request_id: u64,
        push_history: bool,
        history_target_index: Option<usize>,
        result: Result<FetchOutcome, String>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> bool {
        let Some(tab_idx) = self.tabs.iter().position(|t| t.id == tab_id) else {
            return false;
        };
        if request_id != self.tabs[tab_idx].active_request_id {
            return false;
        }
        self.tabs[tab_idx].loading = false;
        self.apply_outcome_to_tab(
            tab_idx,
            result,
            push_history,
            history_target_index,
            fonts,
            viewport_w,
        );
        tab_idx == self.active_tab
    }

    pub fn relayout(&mut self, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        let tab = &mut self.tabs[self.active_tab];
        tab.styles = compute_styles_for_viewport(
            &tab.doc,
            &tab.external_css,
            StyleViewport {
                width: viewport_w,
                height: viewport_h,
                dark_scheme: self.dark_mode,
            },
        );
        if tab.styles.has_animations() {
            let total_secs = Instant::now()
                .saturating_duration_since(tab.anim_started_at)
                .as_secs_f32();
            tab.styles.advance_animations(total_secs);
        }
        tab.forms.sync_from_dom(&tab.doc);
        tab.layout = layout_document_with_viewport_scroll(
            &tab.doc,
            &tab.styles,
            viewport_w,
            fonts,
            Some(&tab.current_url),
            &tab.page_images,
            Some(&tab.forms),
            Some(&tab.media),
            &tab.page_frames,
            &tab.container_scroll,
            tab.scroll_y,
        );
        tab.clamp_scroll(viewport_h);
        if let Some(rt) = &mut tab.script {
            let rects: HashMap<NodeId, ([f32; 4], bool)> = tab
                .layout
                .boxes
                .iter()
                .map(|b| (b.node_id, ([b.rect.x, b.rect.y, b.rect.width, b.rect.height], b.fixed)))
                .collect();
            rt.set_layout_geometry(rects, tab.scroll_y);
        }
    }

    pub fn handle_media_click(
        &mut self,
        node_id: NodeId,
        action: MediaHitAction,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let tab = self.active_mut();
        match action {
            MediaHitAction::TogglePlay => tab.media.toggle_play(node_id),
            MediaHitAction::ToggleMute => tab.media.toggle_mute(node_id),
            MediaHitAction::SeekRatio(ratio) => tab.media.seek_ratio(node_id, ratio),
        }
        self.relayout(fonts, viewport_w, viewport_h);
    }

    pub fn next_media_deadline(&self) -> Option<Instant> {
        self.active().media.next_deadline()
    }

    pub fn tick_media(
        &mut self,
        now: Instant,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) -> bool {
        let updated = self.active_mut().media.tick(now);
        if updated {
            let status_map = self.active().media.status_map();
            if let Some(rt) = &self.active().script {
                rt.host().borrow_mut().media_status = status_map;
            }
            self.relayout(fonts, viewport_w, viewport_h);
        }
        updated
    }

    pub fn next_animation_deadline(&self) -> Option<Instant> {
        let tab = self.active();
        if tab.animated_images.is_empty() && !tab.styles.has_animations() {
            return None;
        }
        let img_wait_ms = tab
            .animated_images
            .values()
            .filter_map(|anim| {
                anim.frames.get(anim.current).map(|f| {
                    let rem = (f.delay_ms.max(20) as f32 - anim.elapsed_ms).clamp(16.0, 1000.0);
                    rem as u64
                })
            })
            .min()
            .unwrap_or(1000);
        let css_wait_ms = if tab.styles.has_animations() { 33 } else { 1000 };
        let min_wait_ms = img_wait_ms.min(css_wait_ms).clamp(16, 1000);
        Some(tab.last_anim_tick + Duration::from_millis(min_wait_ms))
    }

    pub fn tick_animations(
        &mut self,
        now: Instant,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) -> bool {
        let has_css_anim = self.active().styles.has_animations();
        let has_img_anim = !self.active().animated_images.is_empty();
        if !has_img_anim && !has_css_anim {
            return false;
        }
        let elapsed_ms = {
            let tab = self.active();
            now.saturating_duration_since(tab.last_anim_tick).as_secs_f32() * 1000.0
        };
        if elapsed_ms < 16.0 {
            return false;
        }
        let mut dirty = false;
        let css_ticked = {
            let tab = self.active_mut();
            tab.last_anim_tick = now;
            for (url, anim) in &mut tab.animated_images {
                if let Some(frame_sprite) = anim.tick(elapsed_ms) {
                    if let Some(old_sprite) = tab.page_images.insert(url.clone(), frame_sprite.clone()) {
                        for img_frag in &mut tab.layout.images {
                            if Arc::ptr_eq(&img_frag.sprite, &old_sprite) {
                                img_frag.sprite = frame_sprite.clone();
                            }
                        }
                    }
                    dirty = true;
                }
            }
            let total_secs = now
                .saturating_duration_since(tab.anim_started_at)
                .as_secs_f32();
            tab.styles.advance_animations(total_secs)
        };
        if css_ticked {
            self.relayout(fonts, viewport_w, viewport_h);
            dirty = true;
        }
        dirty
    }

    pub fn scroll_by(&mut self, delta_y: f32, viewport_h: f32) {
        if !delta_y.is_finite() {
            return;
        }
        let tab = self.active_mut();
        tab.scroll_y += delta_y;
        tab.clamp_scroll(viewport_h);
        let sy = tab.scroll_y;
        if let Some(rt) = &mut tab.script {
            let rects: HashMap<NodeId, ([f32; 4], bool)> = tab
                .layout
                .boxes
                .iter()
                .map(|b| (b.node_id, ([b.rect.x, b.rect.y, b.rect.width, b.rect.height], b.fixed)))
                .collect();
            rt.set_layout_geometry(rects, sy);
        }
    }

    pub fn scroll_by_with_layout(
        &mut self,
        delta_y: f32,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        self.scroll_by(delta_y, viewport_h);
        if self.active().styles.has_sticky() {
            self.relayout(fonts, viewport_w, viewport_h);
        }
    }

    pub fn scroll_at(
        &mut self,
        vp_x: f32,
        vp_y: f32,
        delta_y: f32,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if !delta_y.is_finite() {
            return;
        }
        let target_node = {
            let tab = self.active();
            tab.layout
                .scroll_containers
                .iter()
                .rev()
                .find(|sc| {
                    let y = if sc.fixed { vp_y } else { vp_y + tab.scroll_y };
                    let visible = sc.clip.map(|c| c.contains(vp_x, y)).unwrap_or(true);
                    visible && sc.rect.contains(vp_x, y) && sc.max_scroll_y > 0.5
                })
                .map(|sc| (sc.node_id, sc.max_scroll_y))
        };
        if let Some((nid, max_sy)) = target_node {
            let tab = self.active_mut();
            let cur = tab.container_scroll.get(&nid).copied().unwrap_or(0.0);
            let next = (cur + delta_y).clamp(0.0, max_sy);
            if (next - cur).abs() > 0.1 {
                tab.container_scroll.insert(nid, next);
                self.relayout(fonts, viewport_w, viewport_h);
                return;
            }
        }
        self.scroll_by_with_layout(delta_y, fonts, viewport_w, viewport_h);
    }

    pub fn scroll_rect_into_view(&mut self, rect_y: f32, rect_h: f32, viewport_h: f32) {
        if !rect_y.is_finite() || !rect_h.is_finite() || viewport_h <= 0.0 {
            return;
        }
        let tab = self.active_mut();
        let top = tab.scroll_y;
        let bottom = top + viewport_h;
        if rect_y < top + 20.0 {
            tab.scroll_y = (rect_y - 40.0).max(0.0);
        } else if rect_y + rect_h > bottom - 20.0 {
            tab.scroll_y = (rect_y + rect_h - viewport_h + 40.0).max(0.0);
        }
        tab.clamp_scroll(viewport_h);
    }

    pub fn cycle_page_focus(
        &mut self,
        forward: bool,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let tab = &mut self.tabs[self.active_tab];
        let ctrl_count = tab.layout.control_hits.len();
        let link_count = tab.layout.links.len();
        let total = ctrl_count + link_count;
        if total == 0 {
            return;
        }

        let current_slot = if let Some(fid) = tab.forms.focused {
            tab.layout.control_hits.iter().position(|c| c.node_id == fid)
        } else {
            tab.focused_link.map(|li| ctrl_count + li)
        };

        let next_slot = match current_slot {
            Some(idx) if forward => (idx + 1) % total,
            Some(idx) => (idx + total - 1) % total,
            None if forward => 0,
            None => total - 1,
        };

        let target_rect = if next_slot < ctrl_count {
            let hit = &tab.layout.control_hits[next_slot];
            let url_clone = tab.current_url.clone();
            tab.forms.focus_control(hit.node_id);
            if matches!(
                hit.kind,
                FormControlKind::Text | FormControlKind::Password | FormControlKind::Textarea
            ) {
                tab.forms
                    .update_autofill_offer(&tab.doc, &url_clone, &self.vault);
            } else {
                tab.forms.autofill = None;
            }
            tab.focused_link = None;
            hit.rect
        } else {
            let link_idx = next_slot - ctrl_count;
            tab.forms.focused = None;
            tab.forms.autofill = None;
            tab.focused_link = Some(link_idx);
            tab.layout.links[link_idx].rect
        };

        self.relayout(fonts, viewport_w, viewport_h);
        self.scroll_rect_into_view(target_rect.y, target_rect.height, viewport_h);
    }

    pub fn confirm_pending_download(&mut self) {
        let Some(dl) = self.active_mut().pending_download.take() else {
            return;
        };
        let filename = dl.filename.clone();
        match default_downloads_dir().and_then(|dir| write_confirmed_download(&dl, &dir)) {
            Ok(saved_path) => {
                let msg = format!("Saved download: {}", saved_path.display());
                let tab = self.active_mut();
                tab.status_text = format!("Saved {filename}");
                tab.console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Info,
                    message: msg,
                });
            }
            Err(err) => {
                let tab = self.active_mut();
                tab.status_text = err.clone();
                tab.console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Error,
                    message: format!("Download save failed: {err}"),
                });
            }
        }
    }

    pub fn dismiss_pending_download(&mut self) {
        if let Some(dl) = self.active_mut().pending_download.take() {
            let tab = self.active_mut();
            tab.status_text = format!("Cancelled {}", dl.filename);
        }
    }

    pub fn dispatch_click_event(&mut self, node_id: NodeId, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        let tab_idx = self.active_tab;
        if self.tabs[tab_idx].reader_mode {
            return;
        }
        let dirty = if let Some(rt) = &mut self.tabs[tab_idx].script {
            rt.dispatch_node_event(node_id, "click")
        } else {
            false
        };
        self.sync_script_changes(tab_idx, dirty, fonts, viewport_w, viewport_h);
    }

    pub fn sync_focused_form_input_to_script(
        &mut self,
        node_id: NodeId,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let (val, chk, kind) = match self.active().forms.controls.get(&node_id) {
            Some(c) => (Some(c.text.clone()), c.checked, c.kind),
            None => (None, false, FormControlKind::Text),
        };
        if kind == FormControlKind::Checkbox {
            if let Some(node) = self.active_mut().doc.nodes.get_mut(node_id) {
                if let crate::dom::NodeData::Element(el) = &mut node.data {
                    if chk {
                        if !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("checked")) {
                            el.attrs.push(("checked".to_string(), "true".to_string()));
                        }
                    } else {
                        el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("checked"));
                    }
                }
            }
            self.sync_form_node_to_script(
                node_id,
                None,
                Some(chk),
                "change",
                fonts,
                viewport_w,
                viewport_h,
            );
            return;
        }
        if let Some(ref txt) = val {
            let is_password = self.active().doc.nodes.get(node_id).is_some_and(|n| {
                matches!(&n.data, crate::dom::NodeData::Element(el) if el.tag == "input" && el.attr("type").is_some_and(|t| t.eq_ignore_ascii_case("password")))
            });
            if is_password {
                if let Some(crate::dom::NodeData::Element(el)) =
                    self.active_mut().doc.nodes.get_mut(node_id).map(|n| &mut n.data)
                {
                    for (k, v) in &mut el.attrs {
                        if k.eq_ignore_ascii_case("value") {
                            v.zeroize();
                        }
                    }
                    el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("value"));
                }
            } else {
                self.active_mut().doc.set_attribute(node_id, "value", txt);
            }
        }
        self.sync_form_node_to_script(node_id, val, None, "input", fonts, viewport_w, viewport_h);
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_form_node_to_script(
        &mut self,
        node_id: NodeId,
        value_opt: Option<String>,
        checked_opt: Option<bool>,
        event_name: &str,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let tab_idx = self.active_tab;
        let (dirty, has_logs) = if let Some(rt) = &mut self.tabs[tab_idx].script {
            {
                let mut h = rt.host().borrow_mut();
                if let Some(ref val) = value_opt {
                    h.doc.set_attribute(node_id, "value", val);
                }
                if let Some(chk) = checked_opt {
                    if let Some(node) = h.doc.nodes.get_mut(node_id) {
                        if let crate::dom::NodeData::Element(el) = &mut node.data {
                            if chk {
                                if !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("checked")) {
                                    el.attrs.push(("checked".to_string(), "true".to_string()));
                                }
                            } else {
                                el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("checked"));
                            }
                        }
                    }
                }
            }
            let d = rt.dispatch_node_event(node_id, event_name);
            let hl = host_has_pending_side_effects(&rt.host().borrow());
            (d, hl)
        } else {
            (false, false)
        };
        if dirty || has_logs {
            self.sync_script_changes(tab_idx, dirty, fonts, viewport_w, viewport_h);
        }
    }

    pub fn eval_console_repl(
        &mut self,
        code: &str,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) -> String {
        let tab_idx = self.active_tab;
        if self.tabs[tab_idx].script.is_none() {
            let tab = &self.tabs[tab_idx];
            let origin_key = tab.current_url.origin().ascii_serialization();
            let origin_storage = self
                .local_storage
                .get(&origin_key)
                .cloned()
                .unwrap_or_default();
            let mut rt = TabScriptRuntime::new(
                tab.doc.clone(),
                tab.current_url.clone(),
                self.shield.policy.clone(),
                self.cookie_jar.clone(),
                origin_storage,
            );
            rt.set_style_context(tab.external_css.clone(), viewport_w, viewport_h);
            self.tabs[tab_idx].script = Some(rt);
        }
        let (reply, dirty) = {
            let rt = self.tabs[tab_idx].script.as_mut().expect("repl runtime");
            let reply = rt.eval_repl(code);
            let dirty = rt.take_dirty();
            (reply, dirty)
        };
        self.sync_script_changes(tab_idx, dirty, fonts, viewport_w, viewport_h);
        reply
    }

    pub fn next_script_deadline(&self) -> Option<Instant> {
        let tab = self.active();
        let timer_min = tab.script.as_ref().and_then(|rt| rt.next_timer_deadline());
        if !tab.inflight_media_jobs.is_empty() {
            let poll_at = Instant::now() + Duration::from_millis(25);
            Some(timer_min.map(|t| t.min(poll_at)).unwrap_or(poll_at))
        } else {
            timer_min
        }
    }

    pub fn tick_script_timers(&mut self, now: Instant, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) -> bool {
        let tab_idx = self.active_tab;
        let media_updated = self.poll_inflight_media(tab_idx);
        let (dirty, has_logs) = {
            let Some(rt) = &mut self.tabs[tab_idx].script else {
                if media_updated {
                    self.relayout(fonts, viewport_w, viewport_h);
                }
                return media_updated;
            };
            let dirty = rt.tick_timers(now);
            let has_logs = host_has_pending_side_effects(&rt.host().borrow());
            (dirty, has_logs)
        };
        if dirty || has_logs || media_updated {
            self.sync_script_changes(tab_idx, dirty || media_updated, fonts, viewport_w, viewport_h);
            return true;
        }
        false
    }

    pub fn toggle_dark_mode(&mut self, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        self.dark_mode = !self.dark_mode;
        if self.tabs[self.active_tab].reader_mode {
            let tab = &mut self.tabs[self.active_tab];
            if let Some(orig) = tab.raw_doc.as_ref() {
                let html = distill_reader_html(orig, &tab.current_url, self.dark_mode);
                tab.doc = parse_html(&html);
            }
        }
        self.relayout(fonts, viewport_w, viewport_h);
    }

    pub fn toggle_reader_mode(&mut self, fonts: &FontEngine, viewport_w: f32, viewport_h: f32) {
        let dark = self.dark_mode;
        let tab = &mut self.tabs[self.active_tab];
        if tab.reader_mode {
            if let Some(orig) = tab.raw_doc.take() {
                tab.doc = orig;
            }
            tab.reader_mode = false;
            tab.status_text = "Exited Reader Mode".to_string();
        } else {
            let orig = tab.doc.clone();
            let reader_html = distill_reader_html(&orig, &tab.current_url, dark);
            tab.raw_doc = Some(orig);
            tab.doc = parse_html(&reader_html);
            tab.reader_mode = true;
            tab.scroll_y = 0.0;
            tab.status_text = "Reader Mode Active".to_string();
        }
        self.relayout(fonts, viewport_w, viewport_h);
    }

    pub fn resolve_capture_prompt(
        &mut self,
        allow: bool,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let tab_idx = self.active_tab;
        let (dirty, has_logs) = if let Some(rt) = &mut self.tabs[tab_idx].script {
            let dirty = rt.resolve_capture_prompt(allow);
            let has_logs = host_has_pending_side_effects(&rt.host().borrow());
            (dirty, has_logs)
        } else {
            (false, false)
        };
        if dirty || has_logs {
            self.sync_script_changes(tab_idx, dirty, fonts, viewport_w, viewport_h);
        }
    }

    fn apply_js_media_cmds(
        &mut self,
        tab_idx: usize,
        cmds: Vec<JsMediaCommand>,
        allow_autoplay: bool,
    ) {
        if cmds.is_empty() {
            return;
        }
        let policy = self.shield.policy.clone();
        let tab = &mut self.tabs[tab_idx];
        for cmd in cmds {
            match cmd {
                JsMediaCommand::Load { node_id, src } => {
                    let Ok(target_url) = tab.current_url.join(src.trim()) else {
                        continue;
                    };
                    let base_url = tab.current_url.clone();
                    let p_clone = policy.clone();
                    spawn_tab_media_stream_job(tab, node_id, move |tx| {
                        stream_media_url_worker(&base_url, &target_url, &p_clone, tx);
                    });
                }
                JsMediaCommand::LoadBytes {
                    node_id,
                    mime,
                    bytes,
                } => {
                    let base_url = tab.current_url.clone();
                    spawn_tab_media_stream_job(tab, node_id, move |tx| {
                        let res = match crate::media::decode_media_bytes(&bytes, Some(&mime), None) {
                            Ok(dec) => Ok(Ok((base_url, dec))),
                            Err(e) => Err(e),
                        };
                        let _ = tx.send(MediaStreamEvent::Full(res));
                    });
                }
                JsMediaCommand::AudioCue { bytes, gain } => {
                    let _ = tab.media.play_audio_cue(&bytes, gain);
                }
                JsMediaCommand::Play { node_id } => {
                    if !allow_autoplay {
                        continue;
                    }
                    if let Some(job) = tab
                        .inflight_media_jobs
                        .iter_mut()
                        .find(|j| j.node_id == node_id)
                    {
                        job.auto_play = true;
                    } else {
                        tab.media.set_playing(node_id, true);
                    }
                }
                JsMediaCommand::Pause { node_id } => {
                    if let Some(job) = tab
                        .inflight_media_jobs
                        .iter_mut()
                        .find(|j| j.node_id == node_id)
                    {
                        job.auto_play = false;
                    }
                    tab.media.set_playing(node_id, false);
                }
                JsMediaCommand::Seek { node_id, time_secs } => {
                    if let Some(job) = tab
                        .inflight_media_jobs
                        .iter_mut()
                        .find(|j| j.node_id == node_id)
                    {
                        job.pending_seek = Some(time_secs);
                    } else {
                        tab.media.seek_secs(node_id, time_secs);
                    }
                }
                JsMediaCommand::SetMuted { node_id, muted } => {
                    if let Some(job) = tab
                        .inflight_media_jobs
                        .iter_mut()
                        .find(|j| j.node_id == node_id)
                    {
                        job.pending_muted = muted;
                    } else {
                        tab.media.set_muted(node_id, muted);
                    }
                }
                JsMediaCommand::SetVolume { node_id, volume } => {
                    if let Some(job) = tab
                        .inflight_media_jobs
                        .iter_mut()
                        .find(|j| j.node_id == node_id)
                    {
                        job.pending_volume = volume;
                    } else {
                        tab.media.set_volume(node_id, volume);
                    }
                }
                JsMediaCommand::LiveVideoFrame { node_id, sprite } => {
                    tab.media.set_live_video_frame(node_id, sprite);
                }
            }
        }
    }

    fn poll_inflight_media(&mut self, tab_idx: usize) -> bool {
        let mut drained = Vec::new();
        {
            let tab = &mut self.tabs[tab_idx];
            let mut i = 0usize;
            while i < tab.inflight_media_jobs.len() {
                let mut remove_job = false;
                loop {
                    match tab.inflight_media_jobs[i].rx.try_recv() {
                        Ok(MediaStreamEvent::Full(outcome)) => {
                            let j = &tab.inflight_media_jobs[i];
                            drained.push((
                                j.node_id,
                                j.kind,
                                j.auto_play,
                                j.pending_muted,
                                j.pending_volume,
                                j.pending_seek,
                                MediaStreamEvent::Full(outcome),
                            ));
                            remove_job = true;
                            break;
                        }
                        Ok(MediaStreamEvent::Chunk(outcome)) => {
                            let is_terminal = match &outcome {
                                Ok(Ok((_, upd))) => upd.eof,
                                _ => true,
                            };
                            let j = &tab.inflight_media_jobs[i];
                            drained.push((
                                j.node_id,
                                j.kind,
                                j.auto_play,
                                j.pending_muted,
                                j.pending_volume,
                                j.pending_seek,
                                MediaStreamEvent::Chunk(outcome),
                            ));
                            if is_terminal {
                                remove_job = true;
                                break;
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            remove_job = true;
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
                if remove_job {
                    tab.inflight_media_jobs.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        if drained.is_empty() {
            return false;
        }
        for (node_id, kind, auto_play, muted, volume, seek_secs, ev) in drained {
            let init = PlaybackInit {
                auto_start: auto_play,
                muted,
                volume,
                seek_secs,
            };
            match ev {
                MediaStreamEvent::Full(Ok(Ok((url, decoded)))) => {
                    let tab = &mut self.tabs[tab_idx];
                    tab.network_log.push(NetworkEntry {
                        kind: "MEDIA",
                        status: "200".to_string(),
                        blocked: false,
                        url: url.as_str().to_string(),
                    });
                    tab.media.set_decoded(node_id, kind, decoded, init);
                }
                MediaStreamEvent::Chunk(Ok(Ok((url, upd)))) => {
                    let tab = &mut self.tabs[tab_idx];
                    if !tab.network_log.iter().any(|e| e.kind == "MEDIA" && e.url == url.as_str()) {
                        tab.network_log.push(NetworkEntry {
                            kind: "MEDIA",
                            status: "206".to_string(),
                            blocked: false,
                            url: url.as_str().to_string(),
                        });
                    }
                    tab.media.append_stream_update(node_id, kind, upd, init);
                }
                MediaStreamEvent::Full(Ok(Err((blocked_url, reason))))
                | MediaStreamEvent::Chunk(Ok(Err((blocked_url, reason)))) => {
                    self.shield.record_block(&blocked_url, &reason);
                    let msg = reason.to_string();
                    let tab = &mut self.tabs[tab_idx];
                    tab.network_log.push(NetworkEntry {
                        kind: "MEDIA",
                        status: "BLOCKED".to_string(),
                        blocked: true,
                        url: blocked_url.as_str().to_string(),
                    });
                    tab.console_logs.push(ConsoleEntry {
                        level: ConsoleLevel::Warn,
                        message: format!("Shield blocked dynamic media {blocked_url}: {msg}"),
                    });
                    tab.media.set_error(node_id, kind, &msg);
                }
                MediaStreamEvent::Full(Err(err)) | MediaStreamEvent::Chunk(Err(err)) => {
                    let tab = &mut self.tabs[tab_idx];
                    tab.console_logs.push(ConsoleEntry {
                        level: ConsoleLevel::Warn,
                        message: format!("Dynamic media decode failed: {err}"),
                    });
                    tab.media.set_error(node_id, kind, &err);
                }
            }
        }
        true
    }

    fn sync_script_changes(
        &mut self,
        tab_idx: usize,
        dirty: bool,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        let tab_id = self.tabs[tab_idx].id;
        let opener_tab_id = self.tabs[tab_idx].opener_tab_id;
        let tab_origin = self.tabs[tab_idx].current_url.origin().ascii_serialization();
        let tab_in_reader = self.tabs[tab_idx].reader_mode;
        let (
            doc_opt,
            cookie_writes,
            storage_key,
            storage_map,
            logs,
            nets,
            blocks,
            hist_list,
            media_cmds,
            win_opens,
            opener_msgs,
            clip_write,
        ) = {
            let Some(rt) = &mut self.tabs[tab_idx].script else {
                return;
            };
            let mut h = rt.host().borrow_mut();
            let doc_opt = if dirty && !tab_in_reader {
                Some(h.doc.clone())
            } else {
                None
            };
            let logs = std::mem::take(&mut h.console_logs);
            let nets = std::mem::take(&mut h.network_log);
            let blocks = std::mem::take(&mut h.blocked_subresources);
            let cookie_writes = std::mem::take(&mut h.cookie_writes);
            let origin_key = h.current_url.origin().ascii_serialization();
            let storage_map = h.origin_storage.clone();
            let hist_list = std::mem::take(&mut h.pending_history_urls);
            let media_cmds = std::mem::take(&mut h.pending_media_cmds);
            let win_opens = std::mem::take(&mut h.pending_window_opens);
            let opener_msgs = std::mem::take(&mut h.pending_opener_msgs);
            let clip_write = h.pending_clipboard_write.take();
            (
                doc_opt,
                cookie_writes,
                origin_key,
                storage_map,
                logs,
                nets,
                blocks,
                hist_list,
                media_cmds,
                win_opens,
                opener_msgs,
                clip_write,
            )
        };
        for u in win_opens {
            self.pending_window_opens.push((tab_id, u));
        }
        if let Some(txt) = clip_write {
            self.pending_clipboard_writes.push(txt);
        }
        if let Some(op_id) = opener_tab_id {
            self.deliver_opener_messages(op_id, &tab_origin, opener_msgs, fonts, viewport_w, viewport_h);
        }
        for (u, reason) in blocks {
            self.shield.record_block(&u, &reason);
        }
        let tab_url = self.tabs[tab_idx].current_url.clone();
        for (opt_url, raw) in cookie_writes {
            match opt_url {
                Some(u) => self.cookie_jar.store_set_cookie(&u, &raw),
                None => self.cookie_jar.set_document_cookie(&tab_url, &raw),
            }
        }
        self.local_storage.insert(storage_key, storage_map);
        self.apply_js_media_cmds(tab_idx, media_cmds, true);
        let shared_jar = self.cookie_jar.clone();
        let status_map = self.tabs[tab_idx].media.status_map();
        let canvas_updates = if let Some(rt) = &self.tabs[tab_idx].script {
            let mut h = rt.host().borrow_mut();
            h.media_status = status_map;
            h.cookie_jar = shared_jar;
            h.canvas_sprites.clone()
        } else {
            HashMap::new()
        };
        let tab = &mut self.tabs[tab_idx];
        tab.page_images.retain(|k, _| !k.starts_with("canvas:"));
        for (nid, sprite) in canvas_updates {
            tab.page_images.insert(format!("canvas:{nid}"), sprite);
        }
        tab.console_logs.extend(logs);
        tab.network_log.extend(nets);
        for (replace, new_url) in hist_list {
            tab.current_url = new_url.clone();
            if replace {
                if let Some(idx) = tab.history_index {
                    if idx < tab.history.len() {
                        tab.history[idx] = new_url;
                    }
                }
            } else {
                tab.push_history_url(new_url);
            }
        }
        if let Some(new_doc) = doc_opt {
            if let Some(t) = new_doc.title() {
                tab.page_title = t;
            }
            tab.doc = new_doc;
            tab.focused_link = None;
            tab.styles = compute_styles_for_viewport(
                &tab.doc,
                &tab.external_css,
                StyleViewport {
                    width: viewport_w,
                    height: viewport_h,
                    dark_scheme: self.dark_mode,
                },
            );
            tab.forms.sync_from_dom(&tab.doc);
            tab.layout = layout_document_with_viewport_scroll(
                &tab.doc,
                &tab.styles,
                viewport_w,
                fonts,
                Some(&tab.current_url),
                &tab.page_images,
                Some(&tab.forms),
                Some(&tab.media),
                &tab.page_frames,
                &tab.container_scroll,
                tab.scroll_y,
            );
            tab.clamp_scroll(viewport_h);
            if let Some(rt) = &mut tab.script {
                let rects: HashMap<NodeId, ([f32; 4], bool)> = tab
                    .layout
                    .boxes
                    .iter()
                    .map(|b| (b.node_id, ([b.rect.x, b.rect.y, b.rect.width, b.rect.height], b.fixed)))
                    .collect();
                rt.set_layout_geometry(rects, tab.scroll_y);
            }
        }
    }

    fn apply_outcome_to_tab(
        &mut self,
        tab_idx: usize,
        result: Result<FetchOutcome, String>,
        push_history: bool,
        history_target_index: Option<usize>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        if let Some(target_idx) = history_target_index {
            if target_idx < self.tabs[tab_idx].history.len() {
                self.tabs[tab_idx].history_index = Some(target_idx);
            }
        }
        match result {
            Ok(FetchOutcome::Loaded {
                final_url,
                title,
                doc,
                mut external_css,
                web_fonts,
                scripts,
                status,
                images,
                animated_images,
                frames,
                media,
                media_errors,
                set_cookies,
                blocked_subresources,
                network_log,
                console_logs,
                mut timings,
                script_sources,
            }) => {
                if self.shield.policy.block_ads_and_trackers {
                    let cosmetic = crate::shield::cosmetic_css_for_url(&final_url);
                    if !cosmetic.is_empty() {
                        external_css.push(cosmetic);
                    }
                }
                let (us_start, us_end) = crate::userscripts::global_userscript_registry()
                    .read()
                    .map(|reg| {
                        let mut s_list = Vec::new();
                        let mut e_list = Vec::new();
                        for sc in reg.matching_scripts(&final_url) {
                            let stored = reg.storage.get(&sc.id).cloned().unwrap_or_default();
                            if sc.run_at == crate::userscripts::RunAt::Start {
                                s_list.push((sc, stored));
                            } else {
                                e_list.push((sc, stored));
                            }
                        }
                        (s_list, e_list)
                    })
                    .unwrap_or_default();
                let ext_bundle = if matches!(final_url.scheme(), "http" | "https") {
                    crate::extensions::global_extension_registry()
                        .read()
                        .map(|reg| reg.matching_content_assets(&final_url))
                        .unwrap_or(crate::extensions::MatchedContentBundle {
                            css_blocks: Vec::new(),
                            start_scripts: Vec::new(),
                            end_scripts: Vec::new(),
                        })
                } else {
                    crate::extensions::MatchedContentBundle {
                        css_blocks: Vec::new(),
                        start_scripts: Vec::new(),
                        end_scripts: Vec::new(),
                    }
                };
                for css in ext_bundle.css_blocks {
                    external_css.push(css);
                }
                for (u, reason) in blocked_subresources {
                    self.shield.record_block(&u, &reason);
                }
                fonts.sync_web_fonts(&web_fonts);
                self.cookie_jar.apply_set_cookies(&set_cookies);
                for (k, sprite) in &images {
                    self.image_cache.insert(k.clone(), sprite.clone());
                }
                let origin_key = final_url.origin().ascii_serialization();
                let origin_storage = self
                    .local_storage
                    .get(&origin_key)
                    .cloned()
                    .unwrap_or_default();

                let viewport = StyleViewport {
                    width: viewport_w,
                    height: 800.0,
                    dark_scheme: self.dark_mode,
                };
                let mut active_script = None;
                let t_style_js = Instant::now();
                let mut js_elapsed_ms = 0u32;
                let (final_doc, final_styles, final_title, extra_logs, extra_net, init_hist) =
                    if scripts.is_empty()
                        && us_start.is_empty()
                        && us_end.is_empty()
                        && ext_bundle.start_scripts.is_empty()
                        && ext_bundle.end_scripts.is_empty()
                    {
                        let vp_styles = compute_styles_for_viewport(&doc, &external_css, viewport);
                        (doc, vp_styles, title, Vec::new(), Vec::new(), Vec::new())
                    } else {
                        let t_js = Instant::now();
                        let mut rt = TabScriptRuntime::new(
                            doc,
                            final_url.clone(),
                            self.shield.policy.clone(),
                            self.cookie_jar.clone(),
                            origin_storage,
                        );
                        rt.set_style_context(external_css.clone(), viewport_w, 800.0);
                        for (us, st) in &us_start {
                            rt.eval_userscript(us, st);
                        }
                        for (eid, _name, perms, js) in &ext_bundle.start_scripts {
                            rt.eval_extension_content(eid, perms, js);
                        }
                        for (src, is_module) in &scripts {
                            if *is_module {
                                rt.eval_module_script(src);
                            } else {
                                rt.eval_script(src);
                            }
                        }
                        for (us, st) in &us_end {
                            rt.eval_userscript(us, st);
                        }
                        for (eid, _name, perms, js) in &ext_bundle.end_scripts {
                            rt.eval_extension_content(eid, perms, js);
                        }
                        rt.dispatch_dom_content_loaded();
                        js_elapsed_ms = t_js.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        let mut h = rt.host().borrow_mut();
                        let updated_doc = h.doc.clone();
                        let updated_styles =
                            compute_styles_for_viewport(&updated_doc, &external_css, viewport);
                        let updated_title = updated_doc.title().unwrap_or(title);
                        let extra_logs = std::mem::take(&mut h.console_logs);
                        let extra_net = std::mem::take(&mut h.network_log);
                        let extra_blocks = std::mem::take(&mut h.blocked_subresources);
                        let init_hist = std::mem::take(&mut h.pending_history_urls);
                        let init_opens = std::mem::take(&mut h.pending_window_opens);
                        let init_opener_msgs = std::mem::take(&mut h.pending_opener_msgs);
                        let cur_id = self.tabs[tab_idx].id;
                        let opener_id = self.tabs[tab_idx].opener_tab_id;
                        for u in init_opens {
                            self.pending_window_opens.push((cur_id, u));
                        }
                        self.cookie_jar = h.cookie_jar.clone();
                        self.local_storage.insert(origin_key, h.origin_storage.clone());
                        drop(h);
                        if let Some(op_id) = opener_id {
                            let child_origin = final_url.origin().ascii_serialization();
                            self.deliver_opener_messages(
                                op_id,
                                &child_origin,
                                init_opener_msgs,
                                fonts,
                                viewport_w,
                                800.0,
                            );
                        }
                        for (bu, br) in extra_blocks {
                            self.shield.record_block(&bu, &br);
                        }
                        active_script = Some(rt);
                        (updated_doc, updated_styles, updated_title, extra_logs, extra_net, init_hist)
                    };

                let tab = &mut self.tabs[tab_idx];
                timings.js_ms = js_elapsed_ms;
                timings.style_ms = (t_style_js.elapsed().as_millis().min(u32::MAX as u128) as u32)
                    .saturating_sub(js_elapsed_ms);
                tab.timings = timings;
                tab.script_sources = script_sources;
                tab.current_url = final_url.clone();
                tab.page_title = final_title;
                tab.doc = final_doc;
                tab.raw_doc = None;
                tab.reader_mode = false;
                tab.styles = final_styles;
                tab.external_css = external_css;
                tab.web_fonts = web_fonts;
                tab.anim_started_at = Instant::now();
                let init_canvases = active_script
                    .as_ref()
                    .map(|rt| rt.host().borrow().canvas_sprites.clone())
                    .unwrap_or_default();
                tab.script = active_script;
                tab.page_images = images;
                for (nid, sprite) in init_canvases {
                    tab.page_images.insert(format!("canvas:{nid}"), sprite);
                }
                tab.animated_images = animated_images;
                tab.page_frames = frames;
                tab.last_anim_tick = Instant::now();
                tab.inflight_media_jobs.clear();
                tab.media
                    .populate(&tab.doc, &tab.current_url, &media, &media_errors);
                let init_media_cmds = tab
                    .script
                    .as_ref()
                    .map(|rt| std::mem::take(&mut rt.host().borrow_mut().pending_media_cmds))
                    .unwrap_or_default();
                tab.forms.reset();
                tab.focused_link = None;
                tab.scroll_y = 0.0;
                tab.container_scroll.clear();
                tab.forms.sync_from_dom(&tab.doc);
                tab.network_log = network_log;
                tab.network_log.extend(extra_net);
                tab.console_logs = console_logs;
                tab.console_logs.extend(extra_logs);
                tab.status_text = format!("HTTP {status}");
                if push_history {
                    tab.push_history_url(final_url);
                }
                for (replace, hist_url) in init_hist {
                    tab.current_url = hist_url.clone();
                    if replace {
                        if let Some(idx) = tab.history_index {
                            if idx < tab.history.len() {
                                tab.history[idx] = hist_url;
                            }
                        }
                    } else {
                        tab.push_history_url(hist_url);
                    }
                }
                self.apply_js_media_cmds(tab_idx, init_media_cmds, false);
                let init_status_map = self.tabs[tab_idx].media.status_map();
                if let Some(rt) = &self.tabs[tab_idx].script {
                    rt.host().borrow_mut().media_status = init_status_map;
                }
            }
            Ok(FetchOutcome::DownloadOffer {
                url,
                pending,
                status,
                set_cookies,
            }) => {
                self.cookie_jar.apply_set_cookies(&set_cookies);
                let kb = (pending.bytes.len() as f32 / 1024.0).max(0.1);
                let msg = format!(
                    "Download ready: {} ({:.1} KiB, {}) — click Save to store in Downloads",
                    pending.filename, kb, pending.mime
                );
                let tab = &mut self.tabs[tab_idx];
                tab.network_log.push(NetworkEntry {
                    kind: "DL",
                    status: status.to_string(),
                    blocked: false,
                    url: url.as_str().to_string(),
                });
                tab.console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Info,
                    message: msg,
                });
                tab.status_text = format!("Download ready: {}", pending.filename);
                tab.pending_download = Some(pending);
                return;
            }
            Ok(FetchOutcome::Blocked { url, reason }) => {
                self.shield.record_block(&url, &reason);
                let blocked_html = render_blocked_html(&url, &reason);
                let doc = parse_html(&blocked_html);
                let styles = compute_styles(&doc, &[]);
                let tab = &mut self.tabs[tab_idx];
                tab.current_url = url.clone();
                tab.page_title = "Blocked by Nihility Shield".to_string();
                tab.doc = doc;
                tab.styles = styles;
                tab.external_css.clear();
                tab.web_fonts.clear();
                fonts.sync_web_fonts(&[]);
                tab.script = None;
                tab.page_images.clear();
                tab.animated_images.clear();
                tab.page_frames.clear();
                tab.media.reset();
                tab.forms.reset();
                tab.timings = PageTimings::default();
                tab.script_sources.clear();
                tab.focused_link = None;
                tab.scroll_y = 0.0;
                tab.network_log = vec![NetworkEntry {
                    kind: "DOC",
                    status: "BLOCKED".to_string(),
                    blocked: true,
                    url: url.as_str().to_string(),
                }];
                tab.console_logs = vec![ConsoleEntry {
                    level: ConsoleLevel::Warn,
                    message: reason.to_string(),
                }];
                tab.status_text = reason.to_string();
                if push_history {
                    tab.push_history_url(url);
                }
            }
            Err(err) => {
                let target_url = self.tabs[tab_idx].current_url.clone();
                let err_html = render_error_html(&target_url, &err);
                let doc = parse_html(&err_html);
                let styles = compute_styles(&doc, &[]);
                let tab = &mut self.tabs[tab_idx];
                tab.page_title = "Navigation Error — Nihility".to_string();
                tab.doc = doc;
                tab.styles = styles;
                tab.external_css.clear();
                tab.web_fonts.clear();
                fonts.sync_web_fonts(&[]);
                tab.script = None;
                tab.page_images.clear();
                tab.animated_images.clear();
                tab.page_frames.clear();
                tab.media.reset();
                tab.forms.reset();
                tab.timings = PageTimings::default();
                tab.script_sources.clear();
                tab.focused_link = None;
                tab.scroll_y = 0.0;
                tab.network_log = vec![NetworkEntry {
                    kind: "DOC",
                    status: "ERR".to_string(),
                    blocked: false,
                    url: target_url.as_str().to_string(),
                }];
                tab.console_logs = vec![ConsoleEntry {
                    level: ConsoleLevel::Error,
                    message: err.clone(),
                }];
                tab.status_text = err;
                if push_history {
                    tab.push_history_url(target_url);
                }
            }
        }
        let tab = &mut self.tabs[tab_idx];
        tab.forms.sync_from_dom(&tab.doc);
        let t_layout = Instant::now();
        tab.layout = layout_document_with_viewport_scroll(
            &tab.doc,
            &tab.styles,
            viewport_w,
            fonts,
            Some(&tab.current_url),
            &tab.page_images,
            Some(&tab.forms),
            Some(&tab.media),
            &tab.page_frames,
            &tab.container_scroll,
            tab.scroll_y,
        );
        if let Some(rt) = &mut tab.script {
            let rects: HashMap<NodeId, ([f32; 4], bool)> = tab
                .layout
                .boxes
                .iter()
                .map(|b| (b.node_id, ([b.rect.x, b.rect.y, b.rect.width, b.rect.height], b.fixed)))
                .collect();
            rt.set_layout_geometry(rects, tab.scroll_y);
        }
        tab.timings.layout_ms = t_layout.elapsed().as_millis().min(u32::MAX as u128) as u32;
    }
}

pub fn load_page_sync(url: &Url, policy: &ShieldPolicy) -> Result<FetchOutcome, String> {
    let empty_jar = CookieJar::new();
    load_page_with_options(url, policy, &empty_jar, true, None)
}

pub fn load_page_with_options(
    url: &Url,
    policy: &ShieldPolicy,
    jar_snapshot: &CookieJar,
    is_same_site: bool,
    post_form_body: Option<&str>,
) -> Result<FetchOutcome, String> {
    let t_fetch = Instant::now();
    match fetch_document_with_options(url, policy, jar_snapshot, is_same_site, post_form_body)? {
        Ok(resp) => {
            let fetch_ms = t_fetch.elapsed().as_millis().min(u32::MAX as u128) as u32;
            if let Some(pending) = resp.download {
                return Ok(FetchOutcome::DownloadOffer {
                    url: resp.final_url,
                    pending,
                    status: resp.status,
                    set_cookies: resp.set_cookies,
                });
            }
            let mut network_log = vec![NetworkEntry {
                kind: if post_form_body.is_some() { "POST" } else { "DOC" },
                status: resp.status.to_string(),
                blocked: false,
                url: resp.final_url.as_str().to_string(),
            }];
            let mut set_cookies = resp.set_cookies;
            let mut console_logs = Vec::new();

            let t_parse = Instant::now();
            let doc = parse_html(&resp.body);
            let parse_ms = t_parse.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let title = doc
                .title()
                .unwrap_or_else(|| resp.final_url.as_str().to_string());

            let ext_urls = doc.external_stylesheet_urls(&resp.final_url);
            let (css_blocks, mut blocked_subresources) =
                fetch_stylesheets_checked(&resp.final_url, &ext_urls, policy);
            for (u, reason) in &blocked_subresources {
                network_log.push(NetworkEntry {
                    kind: "CSS",
                    status: "BLOCKED".to_string(),
                    blocked: true,
                    url: u.as_str().to_string(),
                });
                console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Warn,
                    message: format!("Shield blocked CSS {}: {reason}", u.as_str()),
                });
            }

            let mut web_fonts = Vec::new();
            let inline_css = doc.inline_style_blocks();
            for css in css_blocks
                .iter()
                .map(String::as_str)
                .chain(inline_css.iter().map(String::as_str))
            {
                for (family, font_url) in extract_font_face_urls(css, &resp.final_url) {
                    if web_fonts.len() >= 16 {
                        break;
                    }
                    match fetch_binary_subresource(&resp.final_url, &font_url, policy, 2 * 1024 * 1024) {
                        Ok(Ok(bin)) => {
                            network_log.push(NetworkEntry {
                                kind: "FONT",
                                status: bin.status.to_string(),
                                blocked: false,
                                url: font_url.as_str().to_string(),
                            });
                            web_fonts.push((family, bin.bytes));
                        }
                        Ok(Err((blocked_url, reason))) => {
                            network_log.push(NetworkEntry {
                                kind: "FONT",
                                status: "BLOCKED".to_string(),
                                blocked: true,
                                url: blocked_url.as_str().to_string(),
                            });
                            blocked_subresources.push((blocked_url, reason));
                        }
                        Err(_) => {
                            network_log.push(NetworkEntry {
                                kind: "FONT",
                                status: "NET_ERR".to_string(),
                                blocked: false,
                                url: font_url.as_str().to_string(),
                            });
                        }
                    }
                }
            }

            let mut images = HashMap::new();
            let mut animated_images = HashMap::new();
            for img_url in doc.image_urls(&resp.final_url) {
                match fetch_binary_subresource(&resp.final_url, &img_url, policy, MAX_IMAGE_BYTES) {
                    Ok(Ok(bin)) => {
                        match decode_animated_image_bytes(
                            &bin.bytes,
                            bin.content_type.as_deref(),
                            Some(img_url.as_str()),
                        ) {
                            Ok((sprite, anim_opt)) => {
                                let key = img_url.as_str().to_string();
                                images.insert(key.clone(), sprite);
                                if let Some(anim) = anim_opt {
                                    animated_images.insert(key, anim);
                                }
                                network_log.push(NetworkEntry {
                                    kind: "IMG",
                                    status: bin.status.to_string(),
                                    blocked: false,
                                    url: img_url.as_str().to_string(),
                                });
                            }
                            Err(e) => {
                                network_log.push(NetworkEntry {
                                    kind: "IMG",
                                    status: "DECODE_ERR".to_string(),
                                    blocked: false,
                                    url: img_url.as_str().to_string(),
                                });
                                console_logs.push(ConsoleEntry {
                                    level: ConsoleLevel::Warn,
                                    message: format!("Image decode failed ({img_url}): {e}"),
                                });
                            }
                        }
                    }
                    Ok(Err((blocked_url, reason))) => {
                        network_log.push(NetworkEntry {
                            kind: "IMG",
                            status: "BLOCKED".to_string(),
                            blocked: true,
                            url: blocked_url.as_str().to_string(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: format!("Shield blocked image {blocked_url}: {reason}"),
                        });
                        blocked_subresources.push((blocked_url, reason));
                    }
                    Err(err) => {
                        network_log.push(NetworkEntry {
                            kind: "IMG",
                            status: "NET_ERR".to_string(),
                            blocked: false,
                            url: img_url.as_str().to_string(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: err,
                        });
                    }
                }
            }

            let mut scripts = Vec::new();
            let mut script_sources = Vec::new();
            for source in doc.discover_scripts(&resp.final_url) {
                match source {
                    ScriptSource::Inline(code) => {
                        script_sources.push(ScriptSourceInfo {
                            label: "<inline script>".to_string(),
                            bytes: code.len(),
                            is_module: false,
                        });
                        scripts.push((code, false));
                    }
                    ScriptSource::ModuleInline(code) => {
                        script_sources.push(ScriptSourceInfo {
                            label: "<inline module>".to_string(),
                            bytes: code.len(),
                            is_module: true,
                        });
                        scripts.push((code, true));
                    }
                    ScriptSource::External(ref script_url) | ScriptSource::ModuleExternal(ref script_url) => {
                        let is_module = matches!(source, ScriptSource::ModuleExternal(_));
                        match fetch_text_subresource(
                            &resp.final_url,
                            script_url,
                            policy,
                            jar_snapshot,
                            "script",
                        ) {
                            Ok(Ok(res)) => {
                                network_log.push(NetworkEntry {
                                    kind: "JS",
                                    status: res.status.to_string(),
                                    blocked: false,
                                    url: script_url.as_str().to_string(),
                                });
                                set_cookies.extend(res.set_cookies);
                                script_sources.push(ScriptSourceInfo {
                                    label: script_url.as_str().to_string(),
                                    bytes: res.body.len(),
                                    is_module,
                                });
                                scripts.push((res.body, is_module));
                            }
                            Ok(Err((blocked_url, reason))) => {
                                network_log.push(NetworkEntry {
                                    kind: "JS",
                                    status: "BLOCKED".to_string(),
                                    blocked: true,
                                    url: blocked_url.as_str().to_string(),
                                });
                                console_logs.push(ConsoleEntry {
                                    level: ConsoleLevel::Warn,
                                    message: format!("Shield blocked script {blocked_url}: {reason}"),
                                });
                                blocked_subresources.push((blocked_url, reason));
                            }
                            Err(err) => {
                                network_log.push(NetworkEntry {
                                    kind: "JS",
                                    status: "NET_ERR".to_string(),
                                    blocked: false,
                                    url: script_url.as_str().to_string(),
                                });
                                console_logs.push(ConsoleEntry {
                                    level: ConsoleLevel::Warn,
                                    message: err,
                                });
                            }
                        }
                    }
                }
            }

            let mut media = HashMap::new();
            let mut media_errors = HashMap::new();
            for spec in discover_media_sources(&doc, &resp.final_url) {
                match fetch_and_decode_media_url(&resp.final_url, &spec.url, policy) {
                    Ok(Ok((resolved_url, decoded))) => {
                        let key = spec.url.as_str().to_string();
                        network_log.push(NetworkEntry {
                            kind: "MEDIA",
                            status: "200".to_string(),
                            blocked: false,
                            url: resolved_url.as_str().to_string(),
                        });
                        media.insert(key, decoded);
                    }
                    Ok(Err((blocked_url, reason))) => {
                        let req_key = spec.url.as_str().to_string();
                        let blocked_key = blocked_url.as_str().to_string();
                        network_log.push(NetworkEntry {
                            kind: "MEDIA",
                            status: "BLOCKED".to_string(),
                            blocked: true,
                            url: blocked_key.clone(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: format!("Shield blocked media {blocked_key}: {reason}"),
                        });
                        media_errors.insert(req_key, reason.to_string());
                        blocked_subresources.push((blocked_url, reason));
                    }
                    Err(err) => {
                        let key = spec.url.as_str().to_string();
                        network_log.push(NetworkEntry {
                            kind: "MEDIA",
                            status: "NET_ERR".to_string(),
                            blocked: false,
                            url: key.clone(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: err.clone(),
                        });
                        media_errors.insert(key, err);
                    }
                }
            }

            let mut frames = HashMap::new();
            let iframe_sandbox_jar = CookieJar::new();
            for iframe_url in doc.iframe_urls(&resp.final_url) {
                match fetch_text_subresource(
                    &resp.final_url,
                    &iframe_url,
                    policy,
                    &iframe_sandbox_jar,
                    "iframe",
                ) {
                    Ok(Ok(res)) => {
                        network_log.push(NetworkEntry {
                            kind: "IFRAME",
                            status: res.status.to_string(),
                            blocked: false,
                            url: iframe_url.as_str().to_string(),
                        });
                        let f_doc = parse_html(&res.body);
                        let f_styles = compute_styles(&f_doc, &[]);
                        frames.insert(
                            iframe_url.as_str().to_string(),
                            EmbeddedFrame {
                                doc: f_doc,
                                styles: f_styles,
                                base_url: Some(res.final_url),
                            },
                        );
                    }
                    Ok(Err((blocked_url, reason))) => {
                        network_log.push(NetworkEntry {
                            kind: "IFRAME",
                            status: "BLOCKED".to_string(),
                            blocked: true,
                            url: blocked_url.as_str().to_string(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: format!("Shield blocked iframe {blocked_url}: {reason}"),
                        });
                        blocked_subresources.push((blocked_url, reason));
                    }
                    Err(err) => {
                        network_log.push(NetworkEntry {
                            kind: "IFRAME",
                            status: "NET_ERR".to_string(),
                            blocked: false,
                            url: iframe_url.as_str().to_string(),
                        });
                        console_logs.push(ConsoleEntry {
                            level: ConsoleLevel::Warn,
                            message: err,
                        });
                    }
                }
            }

            console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Info,
                message: format!(
                    "Loaded {} ({} DOM nodes, {} images, {} scripts, {} media, {} frames)",
                    resp.final_url,
                    doc.nodes.len(),
                    images.len(),
                    scripts.len(),
                    media.len(),
                    frames.len()
                ),
            });

            Ok(FetchOutcome::Loaded {
                final_url: resp.final_url,
                title,
                doc,
                external_css: css_blocks,
                web_fonts,
                scripts,
                status: resp.status,
                images,
                animated_images,
                frames,
                media,
                media_errors,
                set_cookies,
                blocked_subresources,
                network_log,
                console_logs,
                timings: PageTimings {
                    fetch_ms,
                    parse_ms,
                    style_ms: 0,
                    layout_ms: 0,
                    js_ms: 0,
                },
                script_sources,
            })
        }
        Err((blocked_url, reason)) => Ok(FetchOutcome::Blocked {
            url: blocked_url,
            reason,
        }),
    }
}

type MediaJobOutcome = Result<Result<(Url, DecodedMedia), (Url, BlockReason)>, String>;

fn spawn_tab_media_stream_job<F>(tab: &mut TabState, node_id: NodeId, work: F)
where
    F: FnOnce(mpsc::SyncSender<MediaStreamEvent>) + Send + 'static,
{
    let kind = match tab.doc.tag_name(node_id).as_deref() {
        Some("VIDEO") => MediaKind::Video,
        _ => MediaKind::Audio,
    };
    if tab.inflight_media_jobs.len() >= 4
        || ACTIVE_MEDIA_WORKERS.load(Ordering::Relaxed) >= MAX_ACTIVE_MEDIA_WORKERS
    {
        return;
    }
    tab.inflight_media_jobs.retain(|j| j.node_id != node_id);
    ACTIVE_MEDIA_WORKERS.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        work(tx);
        ACTIVE_MEDIA_WORKERS.fetch_sub(1, Ordering::Relaxed);
    });
    tab.inflight_media_jobs.push(InflightMediaJob {
        node_id,
        kind,
        auto_play: false,
        pending_muted: false,
        pending_volume: 1.0,
        pending_seek: None,
        rx,
    });
}

fn stream_media_url_worker(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
    tx: mpsc::SyncSender<MediaStreamEvent>,
) {
    let mut ring_buf: Vec<u8> = Vec::new();
    let mut emitted_initial = false;
    let mut first_ct: Option<String> = None;
    let mut first_final_url = target_url.clone();
    let mut is_playlist_stream = false;
    let mut sent_video_pts = -1.0f32;
    let mut sent_audio_samples = 0usize;
    let hint = target_url.as_str().to_string();

    let stream_res = stream_media_range_chunks(
        base_url,
        target_url,
        policy,
        MEDIA_STREAM_WINDOW_BYTES,
        |chunk| {
            if first_ct.is_none() {
                first_ct = chunk.content_type.clone();
                first_final_url = chunk.final_url.clone();
                if is_hls_playlist(
                    &chunk.bytes,
                    first_ct.as_deref(),
                    Some(first_final_url.as_str()),
                ) {
                    is_playlist_stream = true;
                }
            }
            if is_playlist_stream {
                if ring_buf.len().saturating_add(chunk.bytes.len()) > MAX_MEDIA_BYTES {
                    return Err("HLS playlist exceeded 32 MiB cap".to_string());
                }
                ring_buf.extend_from_slice(&chunk.bytes);
                return Ok(!chunk.is_last);
            }

            ring_buf.extend_from_slice(&chunk.bytes);
            if ring_buf.len() > MEDIA_STREAM_WINDOW_BYTES {
                let drop_n = ring_buf.len() - MEDIA_STREAM_WINDOW_BYTES;
                ring_buf.drain(..drop_n);
            }

            if !chunk.is_last && ring_buf.len() < 8 * 1024 * 1024 && !emitted_initial {
                return Ok(true);
            }

            if let Ok(dec) = decode_media_bytes(&ring_buf, first_ct.as_deref(), Some(&hint)) {
                emitted_initial = true;
                let new_frames: Vec<_> = dec
                    .video_frames
                    .into_iter()
                    .filter(|f| f.pts_secs > sent_video_pts + 0.0005)
                    .collect();
                if let Some(last) = new_frames.last() {
                    sent_video_pts = last.pts_secs;
                }
                let audio_delta = dec.audio.map(|mut a| {
                    let skip = sent_audio_samples.min(a.samples.len());
                    sent_audio_samples = a.samples.len();
                    if skip > 0 {
                        a.samples.drain(..skip);
                    }
                    a
                });
                let upd = MediaStreamUpdate {
                    video_frames: new_frames,
                    audio: audio_delta,
                    total_duration_secs: dec.duration_secs,
                    label: dec.label,
                    eof: chunk.is_last,
                };
                if tx
                    .send(MediaStreamEvent::Chunk(Ok(Ok((
                        first_final_url.clone(),
                        upd,
                    )))))
                    .is_err()
                {
                    return Ok(false);
                }
            } else if chunk.is_last {
                return Err("Unsupported or incomplete streamed media container".to_string());
            }
            Ok(true)
        },
    );

    match stream_res {
        Ok(Ok(())) => {}
        Ok(Err(blocked)) => {
            let _ = tx.send(MediaStreamEvent::Full(Ok(Err(blocked))));
            return;
        }
        Err(e) => {
            let _ = tx.send(MediaStreamEvent::Full(Err(e)));
            return;
        }
    }

    if !is_playlist_stream {
        return;
    }

    let text = String::from_utf8_lossy(&ring_buf);
    let mut playlist = match parse_hls_m3u8(&first_final_url, &text) {
        Ok(p) => p,
        Err(e) => {
            let _ = tx.send(MediaStreamEvent::Full(Err(e)));
            return;
        }
    };
    let mut playlist_base = first_final_url.clone();
    if let HlsPlaylist::MasterVariants(variants) = playlist {
        let Some((_, best_url)) = variants.last().cloned() else {
            let _ = tx.send(MediaStreamEvent::Full(Err(
                "HLS master playlist contains no variants".to_string(),
            )));
            return;
        };
        match fetch_media_range_progressive(&playlist_base, &best_url, policy, MAX_MEDIA_BYTES) {
            Ok(Ok(sub_bin)) => {
                playlist_base = sub_bin.final_url.clone();
                let sub_text = String::from_utf8_lossy(&sub_bin.bytes);
                match parse_hls_m3u8(&playlist_base, &sub_text) {
                    Ok(p) => playlist = p,
                    Err(e) => {
                        let _ = tx.send(MediaStreamEvent::Full(Err(e)));
                        return;
                    }
                }
            }
            Ok(Err(b)) => {
                let _ = tx.send(MediaStreamEvent::Full(Ok(Err(b))));
                return;
            }
            Err(e) => {
                let _ = tx.send(MediaStreamEvent::Full(Err(e)));
                return;
            }
        }
    }

    let HlsPlaylist::MediaSegments { init_url, segments } = playlist else {
        let _ = tx.send(MediaStreamEvent::Full(Err(
            "Nested HLS master playlists not permitted".to_string(),
        )));
        return;
    };
    let mut init_bytes = Vec::new();
    if let Some(init) = init_url {
        match fetch_media_range_progressive(&playlist_base, &init, policy, 4 * 1024 * 1024) {
            Ok(Ok(b)) => init_bytes = b.bytes,
            Ok(Err(b)) => {
                let _ = tx.send(MediaStreamEvent::Full(Ok(Err(b))));
                return;
            }
            Err(e) => {
                let _ = tx.send(MediaStreamEvent::Full(Err(e)));
                return;
            }
        }
    }
    let mut pts_cursor = 0.0f32;
    let seg_count = segments.len();
    for (idx, seg) in segments.into_iter().enumerate() {
        let seg_hint = seg.as_str().to_string();
        let seg_bin = match fetch_media_range_progressive(
            &playlist_base,
            &seg,
            policy,
            MEDIA_STREAM_WINDOW_BYTES,
        ) {
            Ok(Ok(b)) => b,
            Ok(Err(b)) => {
                let _ = tx.send(MediaStreamEvent::Full(Ok(Err(b))));
                return;
            }
            Err(e) => {
                let _ = tx.send(MediaStreamEvent::Full(Err(e)));
                return;
            }
        };
        let mut buf = init_bytes.clone();
        buf.extend_from_slice(&seg_bin.bytes);
        match decode_media_bytes(&buf, seg_bin.content_type.as_deref(), Some(&seg_hint)) {
            Ok(mut dec) => {
                for vf in &mut dec.video_frames {
                    vf.pts_secs += pts_cursor;
                }
                pts_cursor += dec.duration_secs.max(0.5);
                let upd = MediaStreamUpdate {
                    video_frames: dec.video_frames,
                    audio: dec.audio,
                    total_duration_secs: pts_cursor,
                    label: dec.label,
                    eof: idx + 1 == seg_count,
                };
                if tx
                    .send(MediaStreamEvent::Chunk(Ok(Ok((playlist_base.clone(), upd)))))
                    .is_err()
                {
                    return;
                }
            }
            Err(e) => {
                let _ = tx.send(MediaStreamEvent::Full(Err(e)));
                return;
            }
        }
    }
}

fn fetch_and_decode_media_url(
    base_url: &Url,
    target_url: &Url,
    policy: &ShieldPolicy,
) -> MediaJobOutcome {
    let bin = match fetch_media_range_progressive(base_url, target_url, policy, MAX_MEDIA_BYTES)? {
        Ok(b) => b,
        Err(blocked) => return Ok(Err(blocked)),
    };
    let final_url = bin.final_url.clone();
    if !is_hls_playlist(&bin.bytes, bin.content_type.as_deref(), Some(final_url.as_str())) {
        let hint = target_url.as_str().to_string();
        return match decode_media_bytes(&bin.bytes, bin.content_type.as_deref(), Some(&hint)) {
            Ok(dec) => Ok(Ok((final_url, dec))),
            Err(e) => Err(e),
        };
    }

    let text = String::from_utf8_lossy(&bin.bytes);
    let mut playlist = parse_hls_m3u8(&final_url, &text)?;
    let mut playlist_base = final_url.clone();
    if let HlsPlaylist::MasterVariants(variants) = playlist {
        let Some((_, best_url)) = variants.last().cloned() else {
            return Err("HLS master playlist contains no variants".to_string());
        };
        let sub_bin =
            match fetch_media_range_progressive(&playlist_base, &best_url, policy, MAX_MEDIA_BYTES)?
            {
                Ok(b) => b,
                Err(blocked) => return Ok(Err(blocked)),
            };
        playlist_base = sub_bin.final_url.clone();
        let sub_text = String::from_utf8_lossy(&sub_bin.bytes);
        playlist = parse_hls_m3u8(&playlist_base, &sub_text)?;
    }

    let HlsPlaylist::MediaSegments { init_url, segments } = playlist else {
        return Err("Nested HLS master playlists not permitted".to_string());
    };
    let mut assembled = Vec::new();
    if let Some(init) = init_url {
        let init_bin =
            match fetch_media_range_progressive(&playlist_base, &init, policy, MAX_MEDIA_BYTES)? {
                Ok(b) => b,
                Err(blocked) => return Ok(Err(blocked)),
            };
        assembled.extend_from_slice(&init_bin.bytes);
    }
    let first_hint = segments
        .first()
        .map(|u| u.as_str().to_string())
        .unwrap_or_else(|| "stream.mp4".to_string());
    for seg in segments.iter().take(6) {
        if assembled.len() >= MAX_MEDIA_BYTES {
            break;
        }
        let remaining = MAX_MEDIA_BYTES - assembled.len();
        let seg_bin = match fetch_media_range_progressive(&playlist_base, seg, policy, remaining)?
        {
            Ok(b) => b,
            Err(blocked) => return Ok(Err(blocked)),
        };
        assembled.extend_from_slice(&seg_bin.bytes);
    }
    match decode_media_bytes(&assembled, None, Some(&first_hint)) {
        Ok(dec) => Ok(Ok((playlist_base, dec))),
        Err(e) => Err(e),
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

fn host_has_pending_side_effects(h: &crate::script::ScriptHostState) -> bool {
    !h.console_logs.is_empty()
        || !h.network_log.is_empty()
        || !h.pending_history_urls.is_empty()
        || !h.pending_media_cmds.is_empty()
        || !h.cookie_writes.is_empty()
        || !h.pending_window_opens.is_empty()
        || !h.pending_opener_msgs.is_empty()
        || h.pending_clipboard_write.is_some()
}

impl BrowserState {
    fn deliver_opener_messages(
        &mut self,
        opener_tab_id: u64,
        child_origin: &str,
        msgs: Vec<(String, String)>,
        fonts: &FontEngine,
        viewport_w: f32,
        viewport_h: f32,
    ) {
        if msgs.is_empty() {
            return;
        }
        let Some(op_idx) = self.tabs.iter().position(|t| t.id == opener_tab_id) else {
            return;
        };
        let opener_origin = self.tabs[op_idx].current_url.origin().ascii_serialization();
        let (dirty, has_side_effects) = if let Some(rt) = &mut self.tabs[op_idx].script {
            for (payload, target_origin) in msgs {
                let exact_match = opener_origin != "null" && target_origin == opener_origin;
                if target_origin == "*" || exact_match {
                    rt.dispatch_window_message(child_origin, &payload);
                }
            }
            let d = rt.take_dirty();
            let s = host_has_pending_side_effects(&rt.host().borrow());
            (d, s)
        } else {
            (false, false)
        };
        if dirty || has_side_effects {
            self.sync_script_changes(op_idx, dirty, fonts, viewport_w, viewport_h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancels_stale_async_request_isolates_tabs_and_sanitizes_nan_scroll() {
        let mut browser = BrowserState::new(Url::parse("about:nihility").unwrap());
        let tab1_id = browser.active().id;
        let stale_id = browser.cancel_pending_requests(0);
        browser.active_mut().loading = true;

        // Simulate user starting a newer request before slow fetch returns
        browser.cancel_pending_requests(0);
        assert!(!browser.active().loading);

        let fonts = FontEngine::new();
        let accepted = browser.handle_fetch_complete(
            tab1_id,
            stale_id,
            true,
            None,
            Err("stale".to_string()),
            &fonts,
            800.0,
        );
        assert!(!accepted);

        // Unknown/closed tab fetch completes must also be dropped safely
        let closed_accepted = browser.handle_fetch_complete(
            9999,
            1,
            true,
            None,
            Err("closed".to_string()),
            &fonts,
            800.0,
        );
        assert!(!closed_accepted);

        browser.active_mut().scroll_y = f32::NAN;
        browser.active_mut().clamp_scroll(600.0);
        assert_eq!(browser.active().scroll_y, 0.0);
    }

    #[test]
    fn delivers_oauth_opener_postmessage_only_when_target_origin_matches() {
        let mut browser = BrowserState::new(Url::parse("https://app.example/login").unwrap());
        let opener_id = browser.active().id;
        browser.tabs[0].script = Some(TabScriptRuntime::new(
            parse_html("<html><body></body></html>"),
            Url::parse("https://app.example/login").unwrap(),
            browser.shield.policy.clone(),
            browser.cookie_jar.clone(),
            HashMap::new(),
        ));
        if let Some(rt) = &mut browser.tabs[0].script {
            rt.eval_script(
                "window.addEventListener('message', function(e) { console.log('oauth=' + e.origin + ':' + e.data.code); });",
            );
        }
        let fonts = FontEngine::new();
        browser.deliver_opener_messages(
            opener_id,
            "https://github.com",
            vec![
                (r#"{"code":"bad"}"#.to_string(), "https://wrong.example".to_string()),
                (r#"{"code":"good123"}"#.to_string(), "https://app.example".to_string()),
            ],
            &fonts,
            800.0,
            600.0,
        );
        let logs = &browser.tabs[0].console_logs;
        assert!(
            logs.iter().any(|l| l.message == "oauth=https://github.com:good123"),
            "unexpected oauth logs: {:?}",
            logs
        );
        assert!(!logs.iter().any(|l| l.message.contains("bad")));
    }
}
