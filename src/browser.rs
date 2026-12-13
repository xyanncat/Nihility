use crate::dom::{parse_html, Document};
use crate::layout::{layout_document, LayoutOutput};
use crate::net::{fetch_document, fetch_stylesheets};
use crate::paint::FontEngine;
use crate::style::{compute_styles, StyleTree};
use url::Url;
use winit::event_loop::EventLoopProxy;

#[derive(Debug)]
pub enum AppEvent {
    FetchComplete {
        request_id: u64,
        push_history: bool,
        result: Result<LoadedPage, String>,
    },
}

#[derive(Debug)]
pub struct LoadedPage {
    pub final_url: Url,
    pub title: String,
    pub doc: Document,
    pub styles: StyleTree,
    pub status: u16,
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

    pub fn navigate_async(
        &mut self,
        url: Url,
        push_history: bool,
        proxy: &EventLoopProxy<AppEvent>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        self.current_url = url.clone();
        self.scroll_y = 0.0;
        self.hovered_link = None;

        if url.scheme() == "about" {
            let res = load_page_sync(&url);
            self.apply_loaded(res, push_history, fonts, viewport_w);
            return;
        }

        let request_id = self.next_request_id;
        self.next_request_id += 1;
        self.active_request_id = request_id;
        self.loading = true;
        self.status_text = format!("Loading {url}...");

        let proxy = proxy.clone();
        std::thread::spawn(move || {
            let result = load_page_sync(&url);
            let _ = proxy.send_event(AppEvent::FetchComplete {
                request_id,
                push_history,
                result,
            });
        });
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
        result: Result<LoadedPage, String>,
        fonts: &FontEngine,
        viewport_w: f32,
    ) -> bool {
        if request_id != self.active_request_id {
            return false;
        }
        self.loading = false;
        self.apply_loaded(result, push_history, fonts, viewport_w);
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

    fn apply_loaded(
        &mut self,
        result: Result<LoadedPage, String>,
        push_history: bool,
        fonts: &FontEngine,
        viewport_w: f32,
    ) {
        match result {
            Ok(page) => {
                self.current_url = page.final_url.clone();
                self.page_title = page.title;
                self.doc = page.doc;
                self.styles = page.styles;
                self.status_text = format!("HTTP {}", page.status);
                if push_history {
                    self.push_history_url(page.final_url);
                }
            }
            Err(err) => {
                let err_html = render_error_html(&self.current_url, &err);
                let doc = parse_html(&err_html);
                let css = doc.inline_style_blocks();
                let styles = compute_styles(&doc, &css);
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

pub fn load_page_sync(url: &Url) -> Result<LoadedPage, String> {
    let resp = fetch_document(url)?;
    let doc = parse_html(&resp.body);
    let title = doc
        .title()
        .unwrap_or_else(|| resp.final_url.as_str().to_string());

    let ext_urls = doc.external_stylesheet_urls(&resp.final_url);
    let mut css_blocks = fetch_stylesheets(&resp.final_url, &ext_urls);
    css_blocks.extend(doc.inline_style_blocks());
    let styles = compute_styles(&doc, &css_blocks);

    Ok(LoadedPage {
        final_url: resp.final_url,
        title,
        doc,
        styles,
        status: resp.status,
    })
}

fn render_error_html(url: &Url, err: &str) -> String {
    let escaped_url = url.as_str().replace('&', "&amp;").replace('<', "&lt;");
    let escaped_err = err.replace('&', "&amp;").replace('<', "&lt;");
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
