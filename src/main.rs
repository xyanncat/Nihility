mod browser;
mod dom;
mod importer;
mod layout;
mod net;
mod paint;
mod shield;
mod style;
mod ui;

use crate::browser::{load_page_sync, AppEvent, BrowserState, FetchOutcome};
use crate::layout::layout_document;
use crate::net::normalize_url;
use crate::paint::{paint_document, Canvas, FontEngine, RgbaSprite};
use crate::shield::ShieldPolicy;
use crate::ui::{render_browser_frame, ToolbarLayout, UiAction, UiState};
use std::num::NonZeroU32;
use std::rc::Rc;
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Cursor, CursorIcon, Icon, Window, WindowId};

struct NihilityApp {
    proxy: EventLoopProxy<AppEvent>,
    fonts: FontEngine,
    toolbar_logo: Option<RgbaSprite>,
    browser: BrowserState,
    ui: UiState,
    modifiers: ModifiersState,
    was_in_toolbar: bool,
    window: Option<Rc<Window>>,
    _context: Option<softbuffer::Context<Rc<Window>>>,
    surface: Option<softbuffer::Surface<Rc<Window>, Rc<Window>>>,
}

impl NihilityApp {
    fn new(
        proxy: EventLoopProxy<AppEvent>,
        initial_url: Url,
        import_logins_csv: Option<String>,
        import_bookmarks_json: Option<String>,
    ) -> Self {
        let initial_str = initial_url.as_str().to_string();
        let mut browser = BrowserState::new(initial_url);
        if let Some(bm_path) = import_bookmarks_json {
            browser.import_bookmarks_file_path(&bm_path);
        }
        if let Some(csv_path) = import_logins_csv {
            browser.import_logins_csv_path(&csv_path);
        }

        Self {
            proxy,
            fonts: FontEngine::new(),
            toolbar_logo: RgbaSprite::load_embedded_logo(28, true),
            browser,
            ui: UiState::new(&initial_str),
            modifiers: ModifiersState::default(),
            was_in_toolbar: false,
            window: None,
            _context: None,
            surface: None,
        }
    }

    fn viewport_dims(&self) -> (f32, f32) {
        if let Some(win) = &self.window {
            let sz = win.inner_size();
            let tb = ToolbarLayout::compute(sz.width as f32, sz.height as f32);
            (tb.viewport.width, tb.viewport.height)
        } else {
            (1120.0, 708.0)
        }
    }

    fn sync_window_and_redraw(&mut self) {
        self.ui.sync_url(self.browser.current_url.as_str());
        if let Some(win) = &self.window {
            win.set_title(&format!("{} — Nihility", self.browser.page_title));
            win.request_redraw();
        }
    }

    fn update_hover(&mut self) {
        let Some(win) = &self.window else { return };
        let sz = win.inner_size();
        let tb = ToolbarLayout::compute(sz.width as f32, sz.height as f32);
        let (mx, my) = self.ui.cursor_pos;
        match tb.hit_test(mx, my) {
            UiAction::UrlBar => {
                self.browser.hovered_link = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Text));
            }
            UiAction::Home
            | UiAction::Back
            | UiAction::Forward
            | UiAction::Reload
            | UiAction::Bookmarks
            | UiAction::Vault
            | UiAction::Shield => {
                self.browser.hovered_link = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Pointer));
            }
            UiAction::Toolbar => {
                self.browser.hovered_link = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Default));
            }
            UiAction::Viewport => {
                let doc_x = mx - tb.viewport.x;
                let doc_y = (my - tb.viewport.y) + self.browser.scroll_y;
                let next_hover = self.browser.layout.hit_test(doc_x, doc_y).map(str::to_string);
                if next_hover != self.browser.hovered_link {
                    self.browser.hovered_link = next_hover;
                    win.request_redraw();
                }
                let icon = if self.browser.hovered_link.is_some() {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                };
                win.set_cursor(Cursor::Icon(icon));
            }
        }
    }

    fn navigate_to(&mut self, url: Url, push_history: bool) {
        let (vw, _) = self.viewport_dims();
        self.ui.url_focused = false;
        self.ui.url_selected_all = false;
        self.browser
            .navigate_async(url, push_history, &self.proxy, &self.fonts, vw);
        self.sync_window_and_redraw();
    }
}

fn load_window_icon() -> Option<Icon> {
    let sprite = RgbaSprite::load_embedded_logo(64, false)?;
    Icon::from_rgba(sprite.rgba, sprite.width as u32, sprite.height as u32).ok()
}

impl ApplicationHandler<AppEvent> for NihilityApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("Nihility")
            .with_inner_size(LogicalSize::new(1120.0, 760.0))
            .with_window_icon(load_window_icon());
        let window = Rc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create Nihility window"),
        );
        let context =
            softbuffer::Context::new(window.clone()).expect("failed to create softbuffer context");
        let surface =
            softbuffer::Surface::new(&context, window.clone()).expect("failed to create surface");

        self.window = Some(window);
        self._context = Some(context);
        self.surface = Some(surface);

        let initial = self.browser.current_url.clone();
        self.navigate_to(initial, true);
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::FetchComplete {
                request_id,
                push_history,
                history_target_index,
                result,
            } => {
                let (vw, _) = self.viewport_dims();
                if self.browser.handle_fetch_complete(
                    request_id,
                    push_history,
                    history_target_index,
                    result,
                    &self.fonts,
                    vw,
                ) {
                    self.sync_window_and_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(new_size) => {
                if new_size.width > 0 && new_size.height > 0 {
                    let tb = ToolbarLayout::compute(new_size.width as f32, new_size.height as f32);
                    self.browser
                        .relayout(&self.fonts, tb.viewport.width, tb.viewport.height);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.ui.cursor_pos = (position.x as f32, position.y as f32);
                self.update_hover();
                let in_toolbar = self.ui.cursor_pos.1 <= crate::ui::TOOLBAR_HEIGHT;
                if let Some(win) = &self.window {
                    if in_toolbar || self.was_in_toolbar {
                        win.request_redraw();
                    }
                }
                self.was_in_toolbar = in_toolbar;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let (vw, _) = self.viewport_dims();
                let Some(win) = &self.window else { return };
                let sz = win.inner_size();
                let tb = ToolbarLayout::compute(sz.width as f32, sz.height as f32);
                let (mx, my) = self.ui.cursor_pos;

                match tb.hit_test(mx, my) {
                    UiAction::Home => {
                        if let Ok(home) = Url::parse("about:nihility") {
                            self.navigate_to(home, true);
                        }
                    }
                    UiAction::Back => {
                        self.ui.url_focused = false;
                        self.browser.go_back(&self.proxy, &self.fonts, vw);
                        self.sync_window_and_redraw();
                    }
                    UiAction::Forward => {
                        self.ui.url_focused = false;
                        self.browser.go_forward(&self.proxy, &self.fonts, vw);
                        self.sync_window_and_redraw();
                    }
                    UiAction::Reload => {
                        self.ui.url_focused = false;
                        self.browser.reload(&self.proxy, &self.fonts, vw);
                        self.sync_window_and_redraw();
                    }
                    UiAction::Bookmarks => {
                        if let Ok(u) = Url::parse("about:bookmarks") {
                            self.navigate_to(u, true);
                        }
                    }
                    UiAction::Vault => {
                        if let Ok(u) = Url::parse("about:vault") {
                            self.navigate_to(u, true);
                        }
                    }
                    UiAction::Shield => {
                        if let Ok(u) = Url::parse("about:shield") {
                            self.navigate_to(u, true);
                        }
                    }
                    UiAction::UrlBar => {
                        let already_focused = self.ui.url_focused;
                        self.ui.focus_url_bar(self.browser.current_url.as_str());
                        if already_focused {
                            self.ui.url_selected_all = false;
                        }
                        win.request_redraw();
                    }
                    UiAction::Toolbar => {
                        self.ui.url_focused = false;
                        self.ui.url_selected_all = false;
                        win.request_redraw();
                    }
                    UiAction::Viewport => {
                        self.ui.url_focused = false;
                        self.ui.url_selected_all = false;
                        let doc_x = mx - tb.viewport.x;
                        let doc_y = (my - tb.viewport.y) + self.browser.scroll_y;
                        if let Some(href) =
                            self.browser.layout.hit_test(doc_x, doc_y).map(str::to_string)
                        {
                            self.browser
                                .navigate_viewport_link(&href, &self.proxy, &self.fonts, vw);
                            self.sync_window_and_redraw();
                            return;
                        }
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -y * 48.0,
                    MouseScrollDelta::PixelDelta(pos) => -pos.y as f32,
                };
                let (_, vh) = self.viewport_dims();
                self.browser.scroll_by(dy, vh);
                self.update_hover();
                if let Some(win) = &self.window {
                    win.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
                let alt = self.modifiers.alt_key();

                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("l"))
                {
                    self.ui.focus_url_bar(self.browser.current_url.as_str());
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if (ctrl
                    && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("r")))
                    || event.logical_key == Key::Named(NamedKey::F5)
                {
                    let (vw, _) = self.viewport_dims();
                    self.browser.reload(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && event.logical_key == Key::Named(NamedKey::ArrowLeft) {
                    let (vw, _) = self.viewport_dims();
                    self.browser.go_back(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && event.logical_key == Key::Named(NamedKey::ArrowRight) {
                    let (vw, _) = self.viewport_dims();
                    self.browser.go_forward(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }

                if self.ui.url_focused {
                    match &event.logical_key {
                        Key::Named(NamedKey::Enter) => {
                            let input = self.ui.url_input.clone();
                            match normalize_url(&input) {
                                Ok(url) => self.navigate_to(url, true),
                                Err(err) => {
                                    self.browser.status_text = err;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                            }
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.ui.url_focused = false;
                            self.ui.url_selected_all = false;
                            self.ui.sync_url(self.browser.current_url.as_str());
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.ui.backspace();
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        _ => {
                            if !ctrl && !alt {
                                if let Some(txt) = &event.text {
                                    let printable: String = txt
                                        .chars()
                                        .filter(|c| !c.is_control())
                                        .collect();
                                    if !printable.is_empty() {
                                        self.ui.push_text(&printable);
                                        if let Some(win) = &self.window {
                                            win.request_redraw();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    return;
                }

                let (_, vh) = self.viewport_dims();
                let delta = match &event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => Some(48.0),
                    Key::Named(NamedKey::ArrowUp) => Some(-48.0),
                    Key::Named(NamedKey::PageDown) | Key::Named(NamedKey::Space) => {
                        Some((vh * 0.85).max(120.0))
                    }
                    Key::Named(NamedKey::PageUp) => Some(-(vh * 0.85).max(120.0)),
                    Key::Named(NamedKey::Home) => Some(-self.browser.scroll_y),
                    Key::Named(NamedKey::End) => Some(self.browser.layout.content_height),
                    _ => None,
                };
                if let Some(dy) = delta {
                    self.browser.scroll_by(dy, vh);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let (Some(window), Some(surface)) = (&self.window, &mut self.surface) else {
                    return;
                };
                let size = window.inner_size();
                let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
                else {
                    return;
                };
                if surface.resize(w, h).is_err() {
                    return;
                }
                let Ok(mut buffer) = surface.buffer_mut() else {
                    return;
                };
                render_browser_frame(
                    &mut buffer,
                    size.width as usize,
                    size.height as usize,
                    &self.fonts,
                    self.toolbar_logo.as_ref(),
                    &self.browser,
                    &self.ui,
                );
                let _ = buffer.present();
            }
            _ => {}
        }
    }
}

fn run_headless_check(target: &str) -> Result<(), String> {
    let url = normalize_url(target)?;
    let policy = ShieldPolicy::default();
    match load_page_sync(&url, &policy)? {
        FetchOutcome::Loaded {
            final_url,
            title,
            doc,
            styles,
            status,
            blocked_subresources,
        } => {
            let fonts = FontEngine::new();
            let layout = layout_document(&doc, &styles, 1120.0, &fonts);
            let mut pixels = vec![0u32; 1120 * 760];
            let mut canvas = Canvas::new(&mut pixels, 1120, 760);
            paint_document(
                &mut canvas,
                &fonts,
                &layout,
                crate::layout::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1120.0,
                    height: 760.0,
                },
                0.0,
            );
            let bg = layout.page_bg.to_u32_rgb();
            let painted = pixels.iter().filter(|&&p| p != bg).count();
            println!(
                "HEADLESS_OK url={} title={:?} status={} nodes={} boxes={} texts={} links={} blocked_sub={} height={:.1} painted_pixels={}",
                final_url,
                title,
                status,
                doc.nodes.len(),
                layout.boxes.len(),
                layout.texts.len(),
                layout.links.len(),
                blocked_subresources.len(),
                layout.content_height,
                painted
            );
        }
        FetchOutcome::Blocked { url, reason } => {
            println!("HEADLESS_BLOCKED url={} reason={:?}", url, reason.to_string());
        }
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|s| s.as_str()) == Some("--headless-check") {
        let target = args.get(1).map(|s| s.as_str()).unwrap_or("about:nihility");
        if let Err(err) = run_headless_check(target) {
            eprintln!("HEADLESS_ERR: {err}");
            std::process::exit(1);
        }
        return;
    }

    let mut initial_url = Url::parse("about:nihility").unwrap();
    let mut import_logins_csv = None;
    let mut import_bookmarks_json = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--import-logins" => {
                if let Some(p) = args.get(i + 1) {
                    import_logins_csv = Some(p.clone());
                    i += 2;
                    continue;
                }
            }
            "--import-bookmarks" => {
                if let Some(p) = args.get(i + 1) {
                    import_bookmarks_json = Some(p.clone());
                    i += 2;
                    continue;
                }
            }
            raw => {
                if let Ok(u) = normalize_url(raw) {
                    initial_url = u;
                }
            }
        }
        i += 1;
    }

    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("failed to create event loop");
    let proxy = event_loop.create_proxy();
    let mut app = NihilityApp::new(proxy, initial_url, import_logins_csv, import_bookmarks_json);
    event_loop
        .run_app(&mut app)
        .expect("event loop terminated with error");
}
