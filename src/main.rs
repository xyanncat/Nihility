#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod browser;
mod cookies;
mod devtools;
mod doh;
mod dom;
mod downloads;
mod drivers;
mod extensions;
mod forms;
mod gpu;
mod image_cache;
mod importer;
mod layout;
mod media;
mod net;
mod paint;
mod script;
mod shield;
mod style;
mod sync;
mod transport;
mod ui;
mod userscripts;
mod vault_crypto;
mod webrtc;
mod ws;

use crate::browser::{load_page_sync, AppEvent, BrowserState, FetchOutcome};
use crate::cookies::CookieJar;
use crate::devtools::{
    build_dom_inspector_nodes, devtools_content_height, format_network_entry_as_curl,
    DevToolsAction, DevToolsState, DevToolsTab, NET_FILTER_BAR_HEIGHT,
};
use crate::forms::FormControlKind;
use crate::gpu::CompositorSurface;
use crate::layout::layout_document_with_frames;
use crate::media::TabMediaState;
use crate::net::normalize_url;
use crate::paint::{paint_document, Canvas, FontEngine, RgbaSprite};
use crate::script::TabScriptRuntime;
use crate::shield::ShieldPolicy;
use crate::style::{compute_styles_for_viewport, StyleViewport};
use crate::ui::{render_browser_frame, ToolbarLayout, UiAction, UiState, CHROME_HEIGHT};
use std::sync::Arc;
use std::time::Instant;
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Cursor, CursorIcon, Icon, Window, WindowId};

struct StartupTrace {
    started: Option<Instant>,
}

impl StartupTrace {
    fn new(enabled: bool) -> Self {
        let env_enabled = matches!(
            std::env::var("NIHILITY_STARTUP_TRACE").as_deref(),
            Ok("1" | "true" | "yes")
        );
        Self {
            started: (enabled || env_enabled).then(Instant::now),
        }
    }

    fn mark(&self, stage: &str) {
        if let Some(t0) = self.started {
            eprintln!("[startup-trace +{}ms] {stage}", t0.elapsed().as_millis());
        }
    }
}

struct NihilityApp {
    proxy: EventLoopProxy<AppEvent>,
    trace: StartupTrace,
    fonts: FontEngine,
    toolbar_logo: Option<RgbaSprite>,
    browser: BrowserState,
    ui: UiState,
    devtools: DevToolsState,
    modifiers: ModifiersState,
    was_in_chrome: bool,
    first_present_logged: bool,
    window: Option<Arc<Window>>,
    compositor: Option<CompositorSurface>,
}

impl NihilityApp {
    fn new(
        proxy: EventLoopProxy<AppEvent>,
        trace: StartupTrace,
        initial_url: Url,
        import_logins_csv: Option<String>,
        import_bookmarks_json: Option<String>,
    ) -> Self {
        let initial_str = initial_url.as_str().to_string();
        trace.mark("browser_state_start");
        let mut browser = BrowserState::new(initial_url);
        if let Some(bm_path) = import_bookmarks_json {
            browser.import_bookmarks_file_path(&bm_path);
        }
        if let Some(csv_path) = import_logins_csv {
            browser.import_logins_csv_path(&csv_path);
        }
        trace.mark("font_engine_start");
        let fonts = FontEngine::new();
        trace.mark("font_engine_done");

        Self {
            proxy,
            trace,
            fonts,
            toolbar_logo: RgbaSprite::load_embedded_logo(28, true),
            browser,
            ui: UiState::new(&initial_str),
            devtools: DevToolsState::default(),
            modifiers: ModifiersState::default(),
            was_in_chrome: false,
            first_present_logged: false,
            window: None,
            compositor: None,
        }
    }

    fn toolbar_layout(&self) -> ToolbarLayout {
        if let Some(win) = &self.window {
            let sz = win.inner_size();
            ToolbarLayout::compute(
                sz.width as f32,
                sz.height as f32,
                self.browser.tabs.len(),
                self.devtools.open,
            )
        } else {
            ToolbarLayout::compute(1120.0, 760.0, self.browser.tabs.len(), self.devtools.open)
        }
    }

    fn viewport_dims(&self) -> (f32, f32) {
        let tb = self.toolbar_layout();
        (tb.viewport.width, tb.viewport.height)
    }

    fn sync_window_and_redraw(&mut self) {
        let vw = self.viewport_dims().0;
        for (opener_id, url) in self.browser.take_pending_window_opens() {
            self.browser
                .open_popup_tab(opener_id, url, &self.proxy, &self.fonts, vw);
        }
        if let Some(clip) = self.browser.take_pending_clipboard_write() {
            if self.ui.copy_text(&clip) {
                self.browser.active_mut().status_text = "Copied to clipboard".to_string();
            }
        }
        let active = self.browser.active();
        let url_str = active.current_url.as_str().to_string();
        let title = active.page_title.clone();
        self.ui.sync_url(&url_str);
        if self.ui.find_open {
            self.ui.update_find_matches(&active.layout.texts);
        } else if !self.ui.find_matches.is_empty() {
            self.ui.find_matches.clear();
        }
        if let Some(win) = &self.window {
            win.set_title(&format!("{title} — Nihility"));
            win.request_redraw();
        }
    }

    fn update_hover(&mut self) {
        let tb = self.toolbar_layout();
        let Some(win) = &self.window else { return };
        let (mx, my) = self.ui.cursor_pos;
        match tb.hit_test(mx, my) {
            UiAction::UrlBar => {
                self.browser.active_mut().hovered_link = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Text));
            }
            UiAction::SwitchTab(_)
            | UiAction::CloseTab(_)
            | UiAction::NewTab
            | UiAction::Home
            | UiAction::Back
            | UiAction::Forward
            | UiAction::Reload
            | UiAction::Bookmarks
            | UiAction::Vault
            | UiAction::DevToolsToggle
            | UiAction::Extensions
            | UiAction::Shield
            | UiAction::DevToolsPanel(
                DevToolsAction::SwitchTab(_)
                | DevToolsAction::TogglePicker
                | DevToolsAction::Clear
                | DevToolsAction::Close,
            ) => {
                self.browser.active_mut().hovered_link = None;
                self.devtools.hovered_pick_rect = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Pointer));
            }
            UiAction::Toolbar | UiAction::DevToolsPanel(DevToolsAction::BodyClick(_, _)) => {
                self.browser.active_mut().hovered_link = None;
                self.devtools.hovered_pick_rect = None;
                win.set_cursor(Cursor::Icon(CursorIcon::Default));
            }
            UiAction::Viewport => {
                if self.devtools.picker_active {
                    let doc_x = mx - tb.viewport.x;
                    let vp_y = my - tb.viewport.y;
                    let scroll_y = self.browser.active().scroll_y;
                    let picked_rect = self
                        .browser
                        .active()
                        .layout
                        .boxes
                        .iter()
                        .enumerate()
                        .filter(|(_, b)| {
                            b.node_id != 0 && {
                                let y = if b.fixed { vp_y } else { vp_y + scroll_y };
                                b.clip.map(|c| c.contains(doc_x, y)).unwrap_or(true)
                                    && b.rect.contains(doc_x, y)
                            }
                        })
                        .max_by_key(|(idx, b)| ((b.z_index, b.layer_tier), *idx))
                        .map(|(_, b)| crate::layout::Rect {
                            x: b.rect.x,
                            y: if b.fixed { b.rect.y } else { b.rect.y - scroll_y },
                            width: b.rect.width,
                            height: b.rect.height,
                        });
                    if picked_rect != self.devtools.hovered_pick_rect {
                        self.devtools.hovered_pick_rect = picked_rect;
                        win.request_redraw();
                    }
                    win.set_cursor(Cursor::Icon(CursorIcon::Crosshair));
                    return;
                }
                self.devtools.hovered_pick_rect = None;
                let has_dl = self.browser.active().pending_download.is_some();
                if has_dl
                    && (tb.download_save_rect().contains(mx, my)
                        || tb.download_cancel_rect().contains(mx, my))
                {
                    self.browser.active_mut().hovered_link = None;
                    win.set_cursor(Cursor::Icon(CursorIcon::Pointer));
                    return;
                }
                if (has_dl && tb.download_bar_rect().contains(mx, my))
                    || (self.ui.find_open && tb.find_bar_rect().contains(mx, my))
                {
                    self.browser.active_mut().hovered_link = None;
                    win.set_cursor(Cursor::Icon(CursorIcon::Text));
                    return;
                }
                if self.browser.active().forms.autofill.is_some()
                    && tb.autofill_rect(has_dl).contains(mx, my)
                {
                    self.browser.active_mut().hovered_link = None;
                    win.set_cursor(Cursor::Icon(CursorIcon::Pointer));
                    return;
                }
                let doc_x = mx - tb.viewport.x;
                let vp_y = my - tb.viewport.y;
                let scroll_y = self.browser.active().scroll_y;
                if let Some((_, ctrl_kind)) =
                    self.browser
                        .active()
                        .layout
                        .hit_test_control_viewport(doc_x, vp_y, scroll_y)
                {
                    self.browser.active_mut().hovered_link = None;
                    let icon = match ctrl_kind {
                        FormControlKind::Text
                        | FormControlKind::Password
                        | FormControlKind::Textarea => CursorIcon::Text,
                        FormControlKind::Checkbox
                        | FormControlKind::SubmitButton
                        | FormControlKind::File => {
                            CursorIcon::Pointer
                        }
                    };
                    win.set_cursor(Cursor::Icon(icon));
                    return;
                }
                let next_hover = self
                    .browser
                    .active()
                    .layout
                    .hit_test_viewport(doc_x, vp_y, scroll_y)
                    .map(str::to_string);
                if next_hover != self.browser.active().hovered_link {
                    self.browser.active_mut().hovered_link = next_hover;
                    win.request_redraw();
                }
                let icon = if self.browser.active().hovered_link.is_some() {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                };
                win.set_cursor(Cursor::Icon(icon));
            }
        }
    }

    fn toggle_devtools(&mut self) {
        self.devtools.toggle();
        let (vw, vh) = self.viewport_dims();
        self.browser.relayout(&self.fonts, vw, vh);
        if let Some(win) = &self.window {
            win.request_redraw();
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

    fn present_current_frame(&mut self) {
        let (Some(window), Some(compositor)) = (&self.window, &mut self.compositor) else {
            return;
        };
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        let fonts = &self.fonts;
        let logo = self.toolbar_logo.as_ref();
        let browser = &self.browser;
        let ui = &self.ui;
        let devtools = &self.devtools;
        compositor.render_and_present(size.width, size.height, |buffer| {
            render_browser_frame(
                buffer,
                size.width as usize,
                size.height as usize,
                fonts,
                logo,
                browser,
                ui,
                devtools,
            );
        });
        if !self.first_present_logged {
            self.first_present_logged = true;
            self.trace.mark("first_present_done");
        }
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
        self.trace.mark("resumed_start");
        let attrs = Window::default_attributes()
            .with_title("Nihility")
            .with_inner_size(LogicalSize::new(1120.0, 760.0))
            .with_visible(false)
            .with_window_icon(load_window_icon());
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create Nihility window"),
        );
        self.trace.mark("create_window_done");
        let compositor =
            CompositorSurface::new(Arc::clone(&window)).expect("failed to init compositor");
        self.trace
            .mark(&format!("compositor_done:{}", compositor.backend_name()));

        self.window = Some(Arc::clone(&window));
        self.compositor = Some(compositor);

        let initial = self.browser.active().current_url.clone();
        self.navigate_to(initial, true);
        self.trace.mark("initial_navigate_done");
        self.present_current_frame();
        window.set_visible(true);
        self.trace.mark("window_visible_done");
        window.request_redraw();
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::FetchComplete {
                tab_id,
                request_id,
                push_history,
                history_target_index,
                result,
            } => {
                let (vw, _) = self.viewport_dims();
                let is_active = self.browser.handle_fetch_complete(
                    tab_id,
                    request_id,
                    push_history,
                    history_target_index,
                    result,
                    &self.fonts,
                    vw,
                );
                if is_active {
                    self.sync_window_and_redraw();
                } else if let Some(win) = &self.window {
                    win.request_redraw();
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
                    let tb = ToolbarLayout::compute(
                        new_size.width as f32,
                        new_size.height as f32,
                        self.browser.tabs.len(),
                        self.devtools.open,
                    );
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
                let in_chrome = self.ui.cursor_pos.1 <= CHROME_HEIGHT || self.devtools.open;
                if let Some(win) = &self.window {
                    if in_chrome || self.was_in_chrome {
                        win.request_redraw();
                    }
                }
                self.was_in_chrome = in_chrome;
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let tb = self.toolbar_layout();
                let (vw, vh) = (tb.viewport.width, tb.viewport.height);
                let (mx, my) = self.ui.cursor_pos;

                match tb.hit_test(mx, my) {
                    UiAction::SwitchTab(idx) => {
                        self.ui.url_focused = false;
                        self.browser.switch_tab(idx, &self.fonts, vw, vh);
                        self.sync_window_and_redraw();
                    }
                    UiAction::CloseTab(idx) => {
                        self.ui.url_focused = false;
                        self.browser.close_tab(idx, &self.proxy, &self.fonts, vw, vh);
                        self.sync_window_and_redraw();
                    }
                    UiAction::NewTab => {
                        if let Ok(home) = Url::parse("about:nihility") {
                            self.browser.new_tab(home, &self.proxy, &self.fonts, vw);
                            self.ui.focus_url_bar(self.browser.active().current_url.as_str());
                            if let Some(win) = &self.window {
                                win.set_title(&format!("{} — Nihility", self.browser.active().page_title));
                                win.request_redraw();
                            }
                        }
                    }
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
                    UiAction::DevToolsToggle => {
                        self.toggle_devtools();
                    }
                    UiAction::Extensions => {
                        if let Ok(u) = Url::parse("about:extensions") {
                            self.navigate_to(u, true);
                        }
                    }
                    UiAction::Shield => {
                        if let Ok(u) = Url::parse("about:shield") {
                            self.navigate_to(u, true);
                        }
                    }
                    UiAction::UrlBar => {
                        self.ui.find_open = false;
                        let already_focused = self.ui.url_focused;
                        let url_now = self.browser.active().current_url.as_str().to_string();
                        self.ui.focus_url_bar(&url_now);
                        if already_focused {
                            self.ui.url_selected_all = false;
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    UiAction::Toolbar => {
                        self.ui.url_focused = false;
                        self.ui.url_selected_all = false;
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    UiAction::DevToolsPanel(dt_action) => {
                        self.ui.url_focused = false;
                        self.browser.active_mut().forms.focused = None;
                        match dt_action {
                            DevToolsAction::TogglePicker => {
                                self.devtools.picker_active = !self.devtools.picker_active;
                                self.devtools.hovered_pick_rect = None;
                            }
                            DevToolsAction::SwitchTab(tab) => {
                                self.devtools.active_tab = tab;
                                self.devtools.picker_active = false;
                                self.devtools.hovered_pick_rect = None;
                                self.devtools.repl_focused = tab == DevToolsTab::Console;
                                self.devtools.scroll_y = 0.0;
                            }
                            DevToolsAction::Clear => {
                                let tab = self.browser.active_mut();
                                match self.devtools.active_tab {
                                    DevToolsTab::Console => tab.console_logs.clear(),
                                    DevToolsTab::Network => tab.network_log.clear(),
                                    DevToolsTab::Elements => self.devtools.picked_node = None,
                                    DevToolsTab::Perf => {}
                                }
                                self.devtools.scroll_y = 0.0;
                            }
                            DevToolsAction::Close => {
                                self.toggle_devtools();
                                return;
                            }
                            DevToolsAction::BodyClick(px, py) => {
                                self.devtools.repl_focused = false;
                                if let Some(dt_layout) = &tb.devtools {
                                    match self.devtools.active_tab {
                                        DevToolsTab::Network => {
                                            let mut matched_filter = false;
                                            for (filter, rect) in dt_layout.net_filters {
                                                if rect.contains(px, py) {
                                                    self.devtools.network_filter = filter;
                                                    self.devtools.scroll_y = 0.0;
                                                    matched_filter = true;
                                                    break;
                                                }
                                            }
                                            let list_y = dt_layout.body.y + NET_FILTER_BAR_HEIGHT;
                                            if !matched_filter && py >= list_y + 4.0 {
                                                let rel_y = (py - (list_y + 4.0))
                                                    + self.devtools.scroll_y;
                                                let row_idx = (rel_y / 20.0) as usize;
                                                let filter = self.devtools.network_filter;
                                                let curl_cmd = self
                                                    .browser
                                                    .active()
                                                    .network_log
                                                    .iter()
                                                    .filter(|e| filter.matches(e))
                                                    .nth(row_idx)
                                                    .map(format_network_entry_as_curl);
                                                if let Some(cmd) = curl_cmd {
                                                    if self.ui.copy_text(&cmd) {
                                                        let tab = self.browser.active_mut();
                                                        tab.status_text = "Copied cURL to clipboard".to_string();
                                                        tab.console_logs.push(crate::devtools::ConsoleEntry {
                                                            level: crate::devtools::ConsoleLevel::Info,
                                                            message: format!("Copied cURL: {cmd}"),
                                                        });
                                                    }
                                                }
                                            }
                                        }
                                        DevToolsTab::Perf => {}
                                        DevToolsTab::Console => {
                                            if dt_layout.repl_box.contains(px, py) {
                                                self.devtools.repl_focused = true;
                                            }
                                        }
                                        DevToolsTab::Elements => {
                                            let banner_off = if self
                                                .devtools
                                                .picked_node
                                                .is_some_and(|n| {
                                                    n < self.browser.active().doc.nodes.len()
                                                }) {
                                                46.0
                                            } else {
                                                8.0
                                            };
                                            if py >= dt_layout.body.y + banner_off {
                                                let rel_y = (py - (dt_layout.body.y + banner_off))
                                                    + self.devtools.scroll_y;
                                                let row_idx = (rel_y / 20.0) as usize;
                                                let nodes = build_dom_inspector_nodes(
                                                    &self.browser.active().doc,
                                                    240,
                                                );
                                                if let Some((nid, _, _)) = nodes.get(row_idx) {
                                                    self.devtools.picked_node = Some(*nid);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    UiAction::Viewport => {
                        self.ui.url_focused = false;
                        self.ui.url_selected_all = false;
                        self.devtools.repl_focused = false;
                        if self.devtools.picker_active {
                            let doc_x = mx - tb.viewport.x;
                            let vp_y = my - tb.viewport.y;
                            let scroll_y = self.browser.active().scroll_y;
                            if let Some(nid) = self
                                .browser
                                .active()
                                .layout
                                .boxes
                                .iter()
                                .enumerate()
                                .filter(|(_, b)| {
                                    b.node_id != 0 && {
                                        let y = if b.fixed { vp_y } else { vp_y + scroll_y };
                                        b.clip.map(|c| c.contains(doc_x, y)).unwrap_or(true)
                                            && b.rect.contains(doc_x, y)
                                    }
                                })
                                .max_by_key(|(idx, b)| ((b.z_index, b.layer_tier), *idx))
                                .map(|(_, b)| b.node_id)
                            {
                                self.devtools.picked_node = Some(nid);
                            }
                            self.devtools.picker_active = false;
                            self.devtools.hovered_pick_rect = None;
                            self.devtools.active_tab = DevToolsTab::Elements;
                            self.devtools.scroll_y = 0.0;
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        let has_dl = self.browser.active().pending_download.is_some();
                        if has_dl && tb.download_bar_rect().contains(mx, my) {
                            if tb.download_save_rect().contains(mx, my) {
                                self.browser.confirm_pending_download();
                                self.sync_window_and_redraw();
                            } else if tb.download_cancel_rect().contains(mx, my) {
                                self.browser.dismiss_pending_download();
                                self.sync_window_and_redraw();
                            }
                            return;
                        }
                        if self.browser.active().pending_capture_prompt().is_some()
                            && tb.mic_bar_rect().contains(mx, my)
                        {
                            if tb.mic_allow_rect().contains(mx, my) {
                                self.browser.resolve_capture_prompt(true, &self.fonts, vw, vh);
                                self.sync_window_and_redraw();
                            } else if tb.mic_deny_rect().contains(mx, my) {
                                self.browser.resolve_capture_prompt(false, &self.fonts, vw, vh);
                                self.sync_window_and_redraw();
                            }
                            return;
                        }
                        if self.ui.find_open && tb.find_bar_rect().contains(mx, my) {
                            self.browser.active_mut().forms.focused = None;
                            return;
                        }
                        if self.browser.active().forms.autofill.is_some()
                            && tb.autofill_rect(has_dl).contains(mx, my)
                        {
                            self.browser.apply_autofill(&self.fonts, vw, vh);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                            return;
                        }
                        let doc_x = mx - tb.viewport.x;
                        let vp_y = my - tb.viewport.y;
                        let scroll_y = self.browser.active().scroll_y;
                        let clicked_node = self
                            .browser
                            .active()
                            .layout
                            .hit_test_node_viewport(doc_x, vp_y, scroll_y);
                        if let Some((node_id, kind)) = self
                            .browser
                            .active()
                            .layout
                            .hit_test_control_viewport(doc_x, vp_y, scroll_y)
                        {
                            self.ui.find_open = false;
                            self.browser
                                .handle_control_click(node_id, kind, &self.proxy, &self.fonts, vw, vh);
                            if kind != FormControlKind::SubmitButton {
                                self.browser
                                    .dispatch_click_event(node_id, &self.fonts, vw, vh);
                            }
                            self.sync_window_and_redraw();
                            return;
                        }
                        if let Some((node_id, action)) = self
                            .browser
                            .active()
                            .layout
                            .hit_test_media_viewport(doc_x, vp_y, scroll_y)
                        {
                            self.browser
                                .handle_media_click(node_id, action, &self.fonts, vw, vh);
                            self.browser
                                .dispatch_click_event(node_id, &self.fonts, vw, vh);
                            self.sync_window_and_redraw();
                            return;
                        }
                        if self.browser.active().forms.focused.is_some() {
                            self.browser.active_mut().forms.focused = None;
                            self.browser.active_mut().forms.autofill = None;
                            self.browser.relayout(&self.fonts, vw, vh);
                        }
                        if let Some(href) = self
                            .browser
                            .active()
                            .layout
                            .hit_test_viewport(doc_x, vp_y, scroll_y)
                            .map(str::to_string)
                        {
                            self.browser
                                .navigate_viewport_link(&href, &self.proxy, &self.fonts, vw);
                            self.sync_window_and_redraw();
                            return;
                        }
                        if let Some(node_id) = clicked_node {
                            self.browser
                                .dispatch_click_event(node_id, &self.fonts, vw, vh);
                            self.sync_window_and_redraw();
                            return;
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => -y * 48.0,
                    MouseScrollDelta::PixelDelta(pos) => -pos.y as f32,
                };
                let tb = self.toolbar_layout();
                let (mx, my) = self.ui.cursor_pos;
                if let Some(dt_layout) = &tb.devtools {
                    if dt_layout.panel.contains(mx, my) {
                        let tab = self.browser.active();
                        let net_count = tab
                            .network_log
                            .iter()
                            .filter(|e| self.devtools.network_filter.matches(e))
                            .count();
                        let max_h = devtools_content_height(
                            self.devtools.active_tab,
                            &tab.doc,
                            net_count,
                            tab.console_logs.len(),
                            tab.script_sources.len(),
                        );
                        self.devtools.scroll_by(dy, max_h, dt_layout.body.height);
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                }
                let vp_x = mx - tb.viewport.x;
                let vp_y = my - tb.viewport.y;
                if tb.viewport.contains(mx, my) {
                    self.browser.scroll_at(
                        vp_x,
                        vp_y,
                        dy,
                        &self.fonts,
                        tb.viewport.width,
                        tb.viewport.height,
                    );
                } else {
                    self.browser
                        .scroll_by_with_layout(dy, &self.fonts, tb.viewport.width, tb.viewport.height);
                }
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
                let shift = self.modifiers.shift_key();

                if event.logical_key == Key::Named(NamedKey::F12)
                    || (ctrl
                        && shift
                        && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("i")))
                {
                    self.toggle_devtools();
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("t"))
                {
                    let (vw, _) = self.viewport_dims();
                    if let Ok(home) = Url::parse("about:nihility") {
                        self.browser.new_tab(home, &self.proxy, &self.fonts, vw);
                        self.ui.focus_url_bar(self.browser.active().current_url.as_str());
                        if let Some(win) = &self.window {
                            win.set_title(&format!("{} — Nihility", self.browser.active().page_title));
                            win.request_redraw();
                        }
                    }
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("w"))
                {
                    let (vw, vh) = self.viewport_dims();
                    let active_idx = self.browser.active_tab;
                    self.browser
                        .close_tab(active_idx, &self.proxy, &self.fonts, vw, vh);
                    self.sync_window_and_redraw();
                    return;
                }
                if ctrl && event.logical_key == Key::Named(NamedKey::Tab) {
                    let (vw, vh) = self.viewport_dims();
                    self.ui.url_focused = false;
                    self.browser.cycle_tab(!shift, &self.fonts, vw, vh);
                    self.sync_window_and_redraw();
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("l"))
                {
                    self.ui.find_open = false;
                    let url_now = self.browser.active().current_url.as_str().to_string();
                    self.ui.focus_url_bar(&url_now);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("p"))
                {
                    self.browser.export_active_tab_pdf();
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if (ctrl
                    && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("r")))
                    || event.logical_key == Key::Named(NamedKey::F5)
                {
                    self.ui.url_focused = false;
                    let (vw, _) = self.viewport_dims();
                    self.browser.reload(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && event.logical_key == Key::Named(NamedKey::ArrowLeft) {
                    self.ui.url_focused = false;
                    let (vw, _) = self.viewport_dims();
                    self.browser.go_back(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && event.logical_key == Key::Named(NamedKey::ArrowRight) {
                    self.ui.url_focused = false;
                    let (vw, _) = self.viewport_dims();
                    self.browser.go_forward(&self.proxy, &self.fonts, vw);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("d"))
                {
                    let (vw, vh) = self.viewport_dims();
                    self.browser.toggle_dark_mode(&self.fonts, vw, vh);
                    self.sync_window_and_redraw();
                    return;
                }
                if alt && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("r"))
                {
                    let (vw, vh) = self.viewport_dims();
                    self.browser.toggle_reader_mode(&self.fonts, vw, vh);
                    self.sync_window_and_redraw();
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("f"))
                {
                    self.ui.url_focused = false;
                    self.devtools.repl_focused = false;
                    if self.browser.active().forms.focused.is_some() {
                        let (vw, vh) = self.viewport_dims();
                        self.browser.active_mut().forms.focused = None;
                        self.browser.active_mut().forms.autofill = None;
                        self.browser.relayout(&self.fonts, vw, vh);
                    }
                    self.ui.find_open = true;
                    self.ui.update_find_matches(&self.browser.active().layout.texts);
                    if let Some(first) = self.ui.find_matches.first().copied() {
                        let (_, vh) = self.viewport_dims();
                        self.browser.scroll_rect_into_view(first.y, first.height, vh);
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if event.logical_key == Key::Named(NamedKey::F3) {
                    if !self.ui.find_matches.is_empty() {
                        if let Some(hit) = self.ui.step_find(!shift) {
                            let (_, vh) = self.viewport_dims();
                            self.browser.scroll_rect_into_view(hit.y, hit.height, vh);
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                    }
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
                {
                    if self.devtools.open
                        && self.devtools.active_tab == DevToolsTab::Console
                        && self.devtools.repl_focused
                        && self.devtools.repl_input.is_empty()
                        && !self.devtools.last_repl_output.is_empty()
                    {
                        if self.ui.copy_text(&self.devtools.last_repl_output) {
                            self.browser.active_mut().status_text =
                                "Copied REPL output".to_string();
                        }
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                    if let Some(fid) = self.browser.active().forms.focused {
                        if let Some(ft) = self.browser.active().forms.focused_copy_text() {
                            if self.ui.copy_text(&ft) {
                                self.browser.active_mut().status_text =
                                    "Copied to clipboard".to_string();
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        let _ = fid;
                        return;
                    }
                    let to_copy = if self.ui.url_focused {
                        Some(self.ui.url_input.clone())
                    } else if self.ui.find_open && !self.ui.find_query.is_empty() {
                        Some(self.ui.find_query.clone())
                    } else {
                        self.browser
                            .active()
                            .hovered_link
                            .clone()
                            .or_else(|| Some(self.browser.active().current_url.as_str().to_string()))
                    };
                    if let Some(txt) = to_copy {
                        if self.ui.copy_text(&txt) {
                            self.browser.active_mut().status_text = "Copied to clipboard".to_string();
                        }
                    }
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("x"))
                {
                    if self.ui.url_focused {
                        let cur = self.ui.url_input.clone();
                        let _ = self.ui.copy_text(&cur);
                        self.ui.url_input.clear();
                        self.ui.url_selected_all = false;
                        if let Some(win) = &self.window {
                            win.request_redraw();
                        }
                        return;
                    }
                    if let Some(fid) = self.browser.active().forms.focused {
                        if let Some(ft) = self.browser.active().forms.focused_copy_text() {
                            let _ = self.ui.copy_text(&ft);
                            if self.browser.active_mut().forms.clear_focused() {
                                let (vw, vh) = self.viewport_dims();
                                self.browser
                                    .sync_focused_form_input_to_script(fid, &self.fonts, vw, vh);
                                self.browser.relayout(&self.fonts, vw, vh);
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        return;
                    }
                    return;
                }
                if ctrl && matches!(&event.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("v"))
                {
                    if self.devtools.open
                        && self.devtools.active_tab == DevToolsTab::Console
                        && self.devtools.repl_focused
                    {
                        if let Some(pasted) = self.ui.paste_text(false) {
                            let next_len = self.devtools.repl_input.len() + pasted.len();
                            if next_len <= 1024 {
                                self.devtools.repl_input.push_str(&pasted);
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        return;
                    }
                    if self.ui.url_focused {
                        if let Some(pasted) = self.ui.paste_text(false) {
                            self.ui.push_text(&pasted);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        return;
                    }
                    if let Some(fid) = self.browser.active().forms.focused {
                        let allow_nl = self
                            .browser
                            .active()
                            .forms
                            .controls
                            .get(&fid)
                            .is_some_and(|c| c.kind == FormControlKind::Textarea);
                        if let Some(pasted) = self.ui.paste_text(allow_nl) {
                            if self.browser.active_mut().forms.push_text_to_focused(&pasted) {
                                let (vw, vh) = self.viewport_dims();
                                self.browser
                                    .sync_focused_form_input_to_script(fid, &self.fonts, vw, vh);
                                self.browser.relayout(&self.fonts, vw, vh);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                            }
                        }
                        return;
                    }
                    if self.ui.find_open {
                        if let Some(pasted) = self.ui.paste_text(false) {
                            self.ui.append_find_text(&pasted);
                            self.ui.update_find_matches(&self.browser.active().layout.texts);
                            if let Some(first) = self.ui.find_matches.first().copied() {
                                let (_, vh) = self.viewport_dims();
                                self.browser.scroll_rect_into_view(first.y, first.height, vh);
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        return;
                    }
                    return;
                }
                if self.devtools.open
                    && self.devtools.active_tab == DevToolsTab::Console
                    && self.devtools.repl_focused
                    && !self.ui.url_focused
                    && self.browser.active().forms.focused.is_none()
                {
                    let (vw, vh) = self.viewport_dims();
                    match &event.logical_key {
                        Key::Named(NamedKey::Enter) => {
                            let code = std::mem::take(&mut self.devtools.repl_input);
                            if !code.trim().is_empty() {
                                self.devtools.last_repl_output =
                                    self.browser.eval_console_repl(&code, &self.fonts, vw, vh);
                            }
                            self.sync_window_and_redraw();
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.devtools.repl_focused = false;
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.devtools.repl_input.pop();
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        _ => {
                            if !ctrl && !alt {
                                if let Some(txt) = &event.text {
                                    let printable: String =
                                        txt.chars().filter(|c| !c.is_control()).collect();
                                    if !printable.is_empty()
                                        && self.devtools.repl_input.len() + printable.len() <= 1024
                                    {
                                        self.devtools.repl_input.push_str(&printable);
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
                if !ctrl && !alt && event.logical_key == Key::Named(NamedKey::Tab) {
                    self.ui.url_focused = false;
                    self.ui.find_open = false;
                    let (vw, vh) = self.viewport_dims();
                    self.browser.cycle_page_focus(!shift, &self.fonts, vw, vh);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                    return;
                }
                if self.ui.find_open && !self.ui.url_focused && self.browser.active().forms.focused.is_none()
                {
                    match &event.logical_key {
                        Key::Named(NamedKey::Escape) => {
                            self.ui.find_open = false;
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Enter) => {
                            if let Some(hit) = self.ui.step_find(!shift) {
                                let (_, vh) = self.viewport_dims();
                                self.browser.scroll_rect_into_view(hit.y, hit.height, vh);
                            }
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Backspace) => {
                            self.ui.find_query.pop();
                            self.ui.update_find_matches(&self.browser.active().layout.texts);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        _ => {
                            if !ctrl && !alt {
                                if let Some(txt) = &event.text {
                                    self.ui.append_find_text(txt);
                                    self.ui
                                        .update_find_matches(&self.browser.active().layout.texts);
                                    if let Some(first) = self.ui.find_matches.first().copied() {
                                        let (_, vh) = self.viewport_dims();
                                        self.browser
                                            .scroll_rect_into_view(first.y, first.height, vh);
                                    }
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                            }
                        }
                    }
                    return;
                }

                if self.ui.url_focused {
                    match &event.logical_key {
                        Key::Named(NamedKey::Enter) => {
                            let input = self.ui.url_input.clone();
                            match normalize_url(&input) {
                                Ok(url) => self.navigate_to(url, true),
                                Err(err) => {
                                    self.browser.active_mut().status_text = err;
                                    if let Some(win) = &self.window {
                                        win.request_redraw();
                                    }
                                }
                            }
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.ui.url_focused = false;
                            self.ui.url_selected_all = false;
                            let url_now = self.browser.active().current_url.as_str().to_string();
                            self.ui.sync_url(&url_now);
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

                if self.browser.active().forms.focused.is_some() {
                    let (vw, vh) = self.viewport_dims();
                    let focused_id = self.browser.active().forms.focused.unwrap();
                    let focused_kind = self
                        .browser
                        .active()
                        .forms
                        .controls
                        .get(&focused_id)
                        .map(|c| c.kind);
                    let is_textarea = focused_kind == Some(FormControlKind::Textarea);
                    let is_checkbox = focused_kind == Some(FormControlKind::Checkbox);
                    match &event.logical_key {
                        Key::Named(NamedKey::Space) if is_checkbox => {
                            self.browser.active_mut().forms.toggle_checkbox(focused_id);
                            self.browser.sync_focused_form_input_to_script(
                                focused_id,
                                &self.fonts,
                                vw,
                                vh,
                            );
                            self.browser.relayout(&self.fonts, vw, vh);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Enter) if !is_textarea && !is_checkbox => {
                            self.browser
                                .submit_form(focused_id, &self.proxy, &self.fonts, vw);
                            self.sync_window_and_redraw();
                        }
                        Key::Named(NamedKey::Escape) => {
                            self.browser.active_mut().forms.focused = None;
                            self.browser.active_mut().forms.autofill = None;
                            self.browser.relayout(&self.fonts, vw, vh);
                            if let Some(win) = &self.window {
                                win.request_redraw();
                            }
                        }
                        Key::Named(NamedKey::Backspace) => {
                            if self.browser.active_mut().forms.backspace_focused() {
                                self.browser
                                    .sync_focused_form_input_to_script(focused_id, &self.fonts, vw, vh);
                                self.browser.relayout(&self.fonts, vw, vh);
                                if let Some(win) = &self.window {
                                    win.request_redraw();
                                }
                            }
                        }
                        _ => {
                            if !ctrl && !alt {
                                if let Some(txt) = &event.text {
                                    let printable: String = txt
                                        .chars()
                                        .filter(|c| !c.is_control() || (is_textarea && *c == '\n'))
                                        .collect();
                                    if !printable.is_empty()
                                        && self.browser.active_mut().forms.push_text_to_focused(&printable)
                                    {
                                        self.browser.sync_focused_form_input_to_script(
                                            focused_id,
                                            &self.fonts,
                                            vw,
                                            vh,
                                        );
                                        self.browser.relayout(&self.fonts, vw, vh);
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

                let (vw, vh) = self.viewport_dims();
                let active_scroll = self.browser.active().scroll_y;
                let active_h = self.browser.active().layout.content_height;
                if event.logical_key == Key::Named(NamedKey::Enter) {
                    if let Some(link_idx) = self.browser.active().focused_link {
                        if let Some(href) = self
                            .browser
                            .active()
                            .layout
                            .links
                            .get(link_idx)
                            .map(|l| l.href.clone())
                        {
                            let (vw, _) = self.viewport_dims();
                            self.browser
                                .navigate_viewport_link(&href, &self.proxy, &self.fonts, vw);
                            self.sync_window_and_redraw();
                            return;
                        }
                    }
                }
                let delta = match &event.logical_key {
                    Key::Named(NamedKey::ArrowDown) => Some(48.0),
                    Key::Named(NamedKey::ArrowUp) => Some(-48.0),
                    Key::Named(NamedKey::PageDown) | Key::Named(NamedKey::Space) => {
                        Some((vh * 0.85).max(120.0))
                    }
                    Key::Named(NamedKey::PageUp) => Some(-(vh * 0.85).max(120.0)),
                    Key::Named(NamedKey::Home) => Some(-active_scroll),
                    Key::Named(NamedKey::End) => Some(active_h),
                    _ => None,
                };
                if let Some(dy) = delta {
                    self.browser.scroll_by_with_layout(dy, &self.fonts, vw, vh);
                    if let Some(win) = &self.window {
                        win.request_redraw();
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                self.present_current_frame();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let tb = self.toolbar_layout();
        let now = Instant::now();
        let script_dirty = self.browser.tick_script_timers(
            now,
            &self.fonts,
            tb.viewport.width,
            tb.viewport.height,
        );
        let media_dirty = self.browser.tick_media(
            now,
            &self.fonts,
            tb.viewport.width,
            tb.viewport.height,
        );
        let anim_dirty = self.browser.tick_animations(
            now,
            &self.fonts,
            tb.viewport.width,
            tb.viewport.height,
        );
        if script_dirty || media_dirty || anim_dirty {
            self.sync_window_and_redraw();
        }
        let next_deadline = [
            self.browser.next_script_deadline(),
            self.browser.next_media_deadline(),
            self.browser.next_animation_deadline(),
        ]
        .into_iter()
        .flatten()
        .min();
        if let Some(deadline) = next_deadline {
            event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

fn run_headless_check(target: &str) -> Result<(), String> {
    let url = normalize_url(target)?;
    let policy = ShieldPolicy::default();
    match load_page_sync(&url, &policy)? {
        FetchOutcome::Loaded {
            final_url,
            mut title,
            mut doc,
            external_css,
            scripts,
            status,
            images,
            frames,
            media,
            media_errors,
            mut blocked_subresources,
            ..
        } => {
            let vp = StyleViewport {
                width: 1120.0,
                height: 760.0,
                dark_scheme: false,
            };
            if !scripts.is_empty() {
                let mut rt = TabScriptRuntime::new(
                    doc,
                    final_url.clone(),
                    policy,
                    CookieJar::new(),
                    std::collections::HashMap::new(),
                );
                rt.set_style_context(external_css.clone(), 1120.0, 760.0);
                for (src, is_module) in &scripts {
                    if *is_module {
                        rt.eval_module_script(src);
                    } else {
                        rt.eval_script(src);
                    }
                }
                rt.dispatch_dom_content_loaded();
                let mut h = rt.host().borrow_mut();
                doc = h.doc.clone();
                if let Some(t) = doc.title() {
                    title = t;
                }
                blocked_subresources.extend(std::mem::take(&mut h.blocked_subresources));
            }
            let styles = compute_styles_for_viewport(&doc, &external_css, vp);
            let mut media_state = TabMediaState::default();
            media_state.populate(&doc, &final_url, &media, &media_errors);
            let fonts = FontEngine::new();
            let layout = layout_document_with_frames(
                &doc,
                &styles,
                1120.0,
                &fonts,
                Some(&final_url),
                &images,
                None,
                Some(&media_state),
                &frames,
            );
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
                "HEADLESS_OK url={} title={:?} status={} nodes={} boxes={} imgs={} texts={} links={} blocked_sub={} height={:.1} painted_pixels={}",
                final_url,
                title,
                status,
                doc.nodes.len(),
                layout.boxes.len(),
                layout.images.len(),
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
        FetchOutcome::DownloadOffer {
            url,
            pending,
            status,
            ..
        } => {
            println!(
                "HEADLESS_DOWNLOAD url={} status={} filename={:?} bytes={}",
                url,
                status,
                pending.filename,
                pending.bytes.len()
            );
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
    let mut startup_trace = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--startup-trace" => {
                startup_trace = true;
            }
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

    let trace = StartupTrace::new(startup_trace);
    trace.mark("main_start");
    let event_loop = EventLoop::<AppEvent>::with_user_event()
        .build()
        .expect("failed to create event loop");
    let proxy = event_loop.create_proxy();
    let mut app = NihilityApp::new(
        proxy,
        trace,
        initial_url,
        import_logins_csv,
        import_bookmarks_json,
    );
    event_loop
        .run_app(&mut app)
        .expect("event loop terminated with error");
}
