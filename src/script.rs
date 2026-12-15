use crate::cookies::CookieJar;
use crate::devtools::{ConsoleEntry, ConsoleLevel, NetworkEntry};
use crate::dom::{Document, NodeId};
use crate::drivers::CapturePromptKind;
use crate::gpu::WebGlContextState;
use crate::net::{
    check_cors, fetch_text_subresource, fetch_text_subresource_with_options, sanitize_fetch_method,
    ResourceResponse,
};
use crate::paint::RgbaSprite;
use crate::shield::{is_private_or_loopback_host, BlockReason, ShieldPolicy, ShieldState};
use crate::style::{
    compute_styles_for_viewport, parse_color, Color, Display, Length, PositionKind, StyleViewport,
};
use crate::webrtc::{MicCaptureHandle, MicPermissionState, RtcJsEvent, RtcManager};
use crate::ws::{
    spawn_ws_worker, validate_ws_url, WsCommand, WsEvent, WsHandle, MAX_WEBSOCKETS_PER_TAB,
    MAX_WS_MESSAGE_BYTES, MAX_WS_QUEUED_EVENTS,
};
use boa_engine::object::builtins::JsArray;
use boa_engine::{
    js_string, Context, Finalize, JsArgs, JsData, JsNativeError, JsResult, JsValue,
    NativeFunction, Source, Trace,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use url::Url;
use wasmi::{Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Val, ValType};

pub const MAX_JS_LOOP_ITERATIONS: u64 = 2_000_000;
pub const MAX_JS_STACK_SIZE: usize = 256;
pub const MAX_JS_SCRIPT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_WASM_FUEL: u64 = 500_000;
pub const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TIMERS: usize = 32;
pub const MAX_STORAGE_ENTRIES: usize = 256;
pub const MAX_INFLIGHT_JS_FETCH: usize = 4;
pub const MAX_CANVAS_COUNT: usize = 16;
pub const MAX_CANVAS_DIM: usize = 1920;
pub const MAX_WINDOW_OPENS_PER_TICK: usize = 4;
pub const MAX_CLIPBOARD_JS_BYTES: usize = 64 * 1024;

type FetchThreadOutcome = Result<Result<ResourceResponse, (Url, BlockReason)>, String>;
type FetchCompletedEntry = (u16, Vec<(String, String)>, String);

struct InflightJsFetch {
    id: i32,
    target: Url,
    rx: mpsc::Receiver<FetchThreadOutcome>,
}

#[derive(Debug, Clone)]
pub struct PendingTimer {
    pub id: i32,
    pub fire_at: Instant,
    pub interval: Option<Duration>,
}

struct WasmSlot {
    store: Store<StoreLimits>,
    instance: Instance,
}

const MAX_WEB_WORKERS: usize = 4;

struct WebWorkerHandle {
    id: i32,
    to_worker: mpsc::SyncSender<String>,
    from_worker: mpsc::Receiver<String>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for WebWorkerHandle {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
pub enum JsMediaCommand {
    Load { node_id: NodeId, src: String },
    LoadBytes {
        node_id: NodeId,
        mime: String,
        bytes: Vec<u8>,
    },
    AudioCue { bytes: Vec<u8>, gain: f32 },
    Play { node_id: NodeId },
    Pause { node_id: NodeId },
    Seek { node_id: NodeId, time_secs: f32 },
    SetMuted { node_id: NodeId, muted: bool },
    SetVolume { node_id: NodeId, volume: f32 },
    LiveVideoFrame { node_id: NodeId, sprite: Arc<RgbaSprite> },
}

pub struct ScriptHostState {
    pub doc: Document,
    pub current_url: Url,
    pub policy: ShieldPolicy,
    pub cookie_jar: CookieJar,
    pub origin_storage: HashMap<String, String>,
    pub session_storage: HashMap<String, String>,
    pub external_css: Vec<String>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub scroll_y: f32,
    pub element_rects: HashMap<NodeId, ([f32; 4], bool)>,
    pub console_logs: Vec<ConsoleEntry>,
    pub network_log: Vec<NetworkEntry>,
    pub blocked_subresources: Vec<(Url, BlockReason)>,
    pub dom_dirty: bool,
    pub pending_history_urls: Vec<(bool, Url)>,
    pub pending_timers: Vec<PendingTimer>,
    pub pending_media_cmds: Vec<JsMediaCommand>,
    pub media_status: HashMap<NodeId, (f32, f32, bool, bool)>,
    pub cookie_writes: Vec<(Option<Url>, String)>,
    pub canvas_sprites: HashMap<NodeId, Arc<RgbaSprite>>,
    pub webgl_states: HashMap<NodeId, WebGlContextState>,
    pub webgpu_states: HashMap<NodeId, crate::gpu::WebGpuState>,
    pub pending_window_opens: Vec<Url>,
    pub pending_opener_msgs: Vec<(String, String)>,
    pub pending_clipboard_write: Option<String>,
    user_activation_until: Option<Instant>,
    mse_buffers: HashMap<NodeId, Vec<u8>>,
    next_timer_id: i32,
    inflight_fetches: Vec<InflightJsFetch>,
    completed_fetches: HashMap<i32, Result<FetchCompletedEntry, String>>,
    next_fetch_id: i32,
    websockets: Vec<WsHandle>,
    next_ws_id: i32,
    started_at: Instant,
    wasm_instances: Vec<WasmSlot>,
    pub mic_permission: MicPermissionState,
    pub cam_permission: MicPermissionState,
    pub screen_permission: MicPermissionState,
    pub clipboard_read_permission: MicPermissionState,
    capture_cap_token: String,
    rtc_track_tokens: HashMap<String, CapturePromptKind>,
    gm_cap_tokens: HashMap<String, crate::userscripts::Userscript>,
    ext_cap_tokens: HashMap<String, (String, Vec<String>)>,
    pub rtc_manager: RtcManager,
    pub rtc_video_nodes: HashMap<i32, NodeId>,
    pub webrtc_udp_allowed: bool,
    pub uploaded_files: HashMap<NodeId, (String, String, Vec<u8>)>,
    web_workers: Vec<WebWorkerHandle>,
    next_worker_id: i32,
}

#[derive(Clone, Trace, Finalize, JsData)]
struct HostBridge(#[unsafe_ignore_trace] Rc<RefCell<ScriptHostState>>);

pub struct TabScriptRuntime {
    context: Box<Context>,
    host: Rc<RefCell<ScriptHostState>>,
}

fn random_hex_token() -> String {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).expect("CSPRNG failure generating capability token");
    let mut s = String::with_capacity(32);
    for b in raw {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

#[inline(never)]
fn init_script_host_state(
    doc: Document,
    current_url: &Url,
    policy: ShieldPolicy,
    cookie_jar: CookieJar,
    origin_storage: HashMap<String, String>,
    capture_cap_token: String,
) -> Rc<RefCell<ScriptHostState>> {
    Rc::new(RefCell::new(ScriptHostState {
        doc,
        current_url: current_url.clone(),
        policy,
        cookie_jar,
        origin_storage,
        session_storage: HashMap::new(),
        external_css: Vec::new(),
        viewport_w: 1120.0,
        viewport_h: 760.0,
        scroll_y: 0.0,
        element_rects: HashMap::new(),
        console_logs: Vec::new(),
        network_log: Vec::new(),
        blocked_subresources: Vec::new(),
        dom_dirty: false,
        pending_history_urls: Vec::new(),
        pending_timers: Vec::new(),
        pending_media_cmds: Vec::new(),
        media_status: HashMap::new(),
        cookie_writes: Vec::new(),
        canvas_sprites: HashMap::new(),
        webgl_states: HashMap::new(),
        webgpu_states: HashMap::new(),
        pending_window_opens: Vec::new(),
        pending_opener_msgs: Vec::new(),
        pending_clipboard_write: None,
        user_activation_until: None,
        mse_buffers: HashMap::new(),
        next_timer_id: 1,
        inflight_fetches: Vec::new(),
        completed_fetches: HashMap::new(),
        next_fetch_id: 1,
        websockets: Vec::new(),
        next_ws_id: 1,
        started_at: Instant::now(),
        wasm_instances: Vec::new(),
        mic_permission: MicPermissionState::Idle,
        cam_permission: MicPermissionState::Idle,
        screen_permission: MicPermissionState::Idle,
        clipboard_read_permission: MicPermissionState::Idle,
        capture_cap_token,
        rtc_track_tokens: HashMap::new(),
        gm_cap_tokens: HashMap::new(),
        ext_cap_tokens: HashMap::new(),
        rtc_manager: RtcManager::new(),
        rtc_video_nodes: HashMap::new(),
        webrtc_udp_allowed: crate::doh::get_net_policy().proxy == crate::doh::ProxyMode::Direct,
        uploaded_files: HashMap::new(),
        web_workers: Vec::new(),
        next_worker_id: 1,
    }))
}

#[inline(never)]
fn init_script_context(host: &Rc<RefCell<ScriptHostState>>) -> Box<Context> {
    let mut context = Box::new(Context::default());
    context
        .runtime_limits_mut()
        .set_loop_iteration_limit(MAX_JS_LOOP_ITERATIONS);
    context
        .runtime_limits_mut()
        .set_stack_size_limit(MAX_JS_STACK_SIZE);
    context
        .realm()
        .host_defined_mut()
        .insert(HostBridge(host.clone()));
    register_natives(&mut context);
    context
}

#[inline(never)]
fn eval_bootstrap_chunk(context: &mut Context, chunk: &str) {
    let _ = context.eval(Source::from_bytes(chunk.as_bytes()));
}

impl TabScriptRuntime {
    pub fn new(
        doc: Document,
        current_url: Url,
        policy: ShieldPolicy,
        cookie_jar: CookieJar,
        origin_storage: HashMap<String, String>,
    ) -> Self {
        let capture_cap_token = random_hex_token();
        let host = init_script_host_state(
            doc,
            &current_url,
            policy,
            cookie_jar,
            origin_storage,
            capture_cap_token.clone(),
        );
        let mut context = init_script_context(&host);
        let init_cap_js = format!(
            "globalThis.__nih_init_cap = {};",
            serde_json::to_string(&capture_cap_token).unwrap_or_else(|_| "\"\"".to_string())
        );
        let nav_js = build_nav_bootstrap_js(&current_url);
        for chunk in [
            BOOTSTRAP_JS_ENCODING,
            BOOTSTRAP_JS_BOM,
            BOOTSTRAP_JS_DOM,
            &nav_js,
            BOOTSTRAP_JS_NET,
            BOOTSTRAP_JS_CACHE_SW,
            &init_cap_js,
            BOOTSTRAP_JS_WEBRTC,
            BOOTSTRAP_JS_COMPONENTS,
            BOOTSTRAP_JS_EXT_SEAL,
        ] {
            eval_bootstrap_chunk(&mut context, chunk);
        }
        let _ = context.run_jobs();

        Self { context, host }
    }

    pub fn set_layout_geometry(
        &mut self,
        rects: HashMap<NodeId, ([f32; 4], bool)>,
        scroll_y: f32,
    ) {
        {
            let mut h = self.host.borrow_mut();
            h.element_rects = rects;
            h.scroll_y = scroll_y;
        }
        let _ = self.context.eval(Source::from_bytes(
            b"if (globalThis.__nih_notify_intersection) __nih_notify_intersection();",
        ));
    }
    pub fn set_style_context(&mut self, external_css: Vec<String>, vw: f32, vh: f32) {
        let mut h = self.host.borrow_mut();
        h.external_css = external_css;
        h.viewport_w = vw.max(120.0);
        h.viewport_h = vh.max(120.0);
    }

    pub fn set_webrtc_udp_allowed(&mut self, allow: bool) {
        self.host.borrow_mut().webrtc_udp_allowed = allow;
    }

    pub fn poll_web_workers(&mut self) -> bool {
        let mut msgs = Vec::new();
        {
            let mut h = self.host.borrow_mut();
            let mut disconnected = Vec::new();
            for wk in &mut h.web_workers {
                for _ in 0..32 {
                    match wk.from_worker.try_recv() {
                        Ok(json_payload) => msgs.push((wk.id, json_payload)),
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected.push(wk.id);
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
            }
            if !disconnected.is_empty() {
                h.web_workers.retain(|w| !disconnected.contains(&w.id));
            }
        }
        if msgs.is_empty() {
            return false;
        }
        for (id, json_payload) in msgs {
            let safe_json = serde_json::to_string(&json_payload).unwrap_or_else(|_| "\"null\"".to_string());
            let code = format!(
                "if (globalThis.__nih_worker_event) __nih_worker_event({id}, JSON.parse({safe_json}));"
            );
            self.eval_script(&code);
        }
        self.take_dirty()
    }

    pub fn set_uploaded_file(&mut self, node_id: NodeId, name: &str, fake_path: &str, bytes: &[u8]) {
        let mut h = self.host.borrow_mut();
        h.uploaded_files.insert(
            node_id,
            (name.to_string(), fake_path.to_string(), bytes.to_vec()),
        );
    }

    pub fn eval_module_script(&mut self, source: &str) {
        let bundled = {
            let mut h_guard = self.host.borrow_mut();
            let h = &mut *h_guard;
            let base = h.current_url.clone();
            let policy = h.policy.clone();
            let jar = h.cookie_jar.clone();
            let mut mod_ctx = ModuleBundleCtx {
                policy: &policy,
                jar: &jar,
                seen: HashSet::new(),
                total_bytes: source.len(),
                defs: Vec::new(),
                network_log: &mut h.network_log,
                blocked: &mut h.blocked_subresources,
            };
            bundle_module_graph(source, &base, &mut mod_ctx)
        };
        self.eval_script(&bundled);
    }

    #[cfg(test)]
    pub fn note_user_activation(&mut self) {
        self.host.borrow_mut().user_activation_until = Some(Instant::now() + Duration::from_secs(2));
    }

    pub fn eval_repl(&mut self, code: &str) -> String {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.len() > MAX_JS_SCRIPT_BYTES {
            let msg = "ERR: REPL input exceeds 4 MiB safety cap".to_string();
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Error,
                message: msg.clone(),
            });
            return msg;
        }
        self.host.borrow_mut().console_logs.push(ConsoleEntry {
            level: ConsoleLevel::Info,
            message: format!("> {trimmed}"),
        });
        let reply = match self.context.eval(Source::from_bytes(trimmed.as_bytes())) {
            Ok(val) => {
                let s = val
                    .to_string(&mut self.context)
                    .map(|js| js.to_std_string_escaped())
                    .unwrap_or_else(|_| "<object>".to_string());
                self.host.borrow_mut().console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Info,
                    message: format!("< {s}"),
                });
                s
            }
            Err(err) => {
                let s = format!("JS Error: {err}");
                self.host.borrow_mut().console_logs.push(ConsoleEntry {
                    level: ConsoleLevel::Error,
                    message: s.clone(),
                });
                s
            }
        };
        if let Err(err) = self.context.run_jobs() {
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Error,
                message: format!("JS Job Error: {err}"),
            });
        }
        reply
    }

    pub fn eval_script(&mut self, source: &str) {
        if source.len() > MAX_JS_SCRIPT_BYTES {
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Warn,
                message: "Skipped oversized JS script (> 4 MiB limit)".to_string(),
            });
            return;
        }
        if let Err(err) = self.context.eval(Source::from_bytes(source.as_bytes())) {
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Error,
                message: format!("JS Error: {err}"),
            });
        }
        if let Err(err) = self.context.run_jobs() {
            self.host.borrow_mut().console_logs.push(ConsoleEntry {
                level: ConsoleLevel::Error,
                message: format!("JS Job Error: {err}"),
            });
        }
    }

    pub fn dispatch_dom_content_loaded(&mut self) {
        self.eval_script(
            "if (globalThis.customElements) globalThis.customElements.upgrade(document); __nih_dispatch_doc('DOMContentLoaded');",
        );
    }

    pub fn dispatch_window_message(&mut self, origin: &str, json_payload: &str) {
        let origin_json = serde_json::to_string(origin).unwrap_or_else(|_| "\"\"".to_string());
        let data_json = if serde_json::from_str::<serde_json::Value>(json_payload).is_ok() {
            json_payload.to_string()
        } else {
            serde_json::to_string(json_payload).unwrap_or_else(|_| "null".to_string())
        };
        let code = format!("__nih_dispatch_message({origin_json}, {data_json});");
        self.eval_script(&code);
    }

    pub fn dispatch_node_event(&mut self, node_id: NodeId, event_name: &str) -> bool {
        self.host.borrow_mut().user_activation_until =
            Some(Instant::now() + Duration::from_secs(2));
        let code = format!(
            "__nih_dispatch({}, {:?});",
            node_id, event_name
        );
        self.eval_script(&code);
        self.take_dirty()
    }

    pub fn next_timer_deadline(&self) -> Option<Instant> {
        let h = self.host.borrow();
        let timer_min = h.pending_timers.iter().map(|t| t.fire_at).min();
        if !h.inflight_fetches.is_empty()
            || !h.websockets.is_empty()
            || !h.rtc_manager.peers.is_empty()
            || !h.web_workers.is_empty()
        {
            let poll_at = Instant::now() + Duration::from_millis(20);
            Some(timer_min.map(|t| t.min(poll_at)).unwrap_or(poll_at))
        } else {
            timer_min
        }
    }

    pub fn pending_capture_prompt(&self) -> Option<(CapturePromptKind, String)> {
        let h = self.host.borrow();
        if let MicPermissionState::PromptPending(orig) = &h.mic_permission {
            return Some((CapturePromptKind::Microphone, orig.clone()));
        }
        if let MicPermissionState::PromptPending(orig) = &h.cam_permission {
            return Some((CapturePromptKind::Camera, orig.clone()));
        }
        if let MicPermissionState::PromptPending(orig) = &h.screen_permission {
            return Some((CapturePromptKind::Screen, orig.clone()));
        }
        if let MicPermissionState::PromptPending(orig) = &h.clipboard_read_permission {
            return Some((CapturePromptKind::ClipboardRead, orig.clone()));
        }
        None
    }

    pub fn resolve_capture_prompt(&mut self, allow: bool) -> bool {
        let Some((kind, _)) = self.pending_capture_prompt() else {
            return false;
        };
        self.resolve_capture_kind(kind, allow)
    }

    pub fn eval_userscript(
        &mut self,
        script: &crate::userscripts::Userscript,
        stored: &HashMap<String, String>,
    ) {
        let cap_tok = random_hex_token();
        self.host
            .borrow_mut()
            .gm_cap_tokens
            .insert(cap_tok.clone(), script.clone());
        let wrapped = crate::userscripts::wrap_userscript_invocation(script, stored, &cap_tok);
        self.eval_script(&wrapped);
    }

    pub fn eval_extension_content(
        &mut self,
        ext_id: &str,
        permissions: &[String],
        code: &str,
    ) {
        let cap_tok = random_hex_token();
        self.host
            .borrow_mut()
            .ext_cap_tokens
            .insert(cap_tok.clone(), (ext_id.to_string(), permissions.to_vec()));
        let wrapped =
            crate::extensions::wrap_extension_content_script(ext_id, permissions, code, &cap_tok);
        self.eval_script(&wrapped);
    }

    pub fn resolve_capture_kind(&mut self, kind: CapturePromptKind, allow: bool) -> bool {
        let (matched, cap_tok) = {
            let mut h = self.host.borrow_mut();
            let cap = h.capture_cap_token.clone();
            let slot = match kind {
                CapturePromptKind::Microphone => &mut h.mic_permission,
                CapturePromptKind::Camera => &mut h.cam_permission,
                CapturePromptKind::Screen => &mut h.screen_permission,
                CapturePromptKind::ClipboardRead => &mut h.clipboard_read_permission,
            };
            let o = match slot {
                MicPermissionState::PromptPending(orig) => orig.clone(),
                _ => return false,
            };
            *slot = if allow {
                MicPermissionState::Granted(o)
            } else {
                MicPermissionState::Denied(o)
            };
            if allow {
                match kind {
                    CapturePromptKind::Microphone => {
                        if h.rtc_manager.mic.is_none() {
                            h.rtc_manager.mic = Some(MicCaptureHandle::start_or_silent());
                        }
                    }
                    CapturePromptKind::Camera | CapturePromptKind::Screen => {
                        h.rtc_manager.video_source = Some(kind);
                    }
                    CapturePromptKind::ClipboardRead => {}
                }
            }
            (true, cap)
        };
        if !matched {
            return false;
        }
        let kind_str = match kind {
            CapturePromptKind::Microphone => "mic",
            CapturePromptKind::Camera => "cam",
            CapturePromptKind::Screen => "screen",
            CapturePromptKind::ClipboardRead => "clipread",
        };
        let flag = if allow { "true" } else { "false" };
        let cap_json = serde_json::to_string(&cap_tok).unwrap_or_else(|_| "\"\"".to_string());
        let code = format!(
            "if (globalThis.__nih_resolve_capture) globalThis.__nih_resolve_capture({cap_json}, '{kind_str}', {flag});"
        );
        self.eval_script(&code);
        self.take_dirty()
    }

    pub fn poll_rtc_peers(&mut self, now: Instant) -> bool {
        let events = {
            let mut h = self.host.borrow_mut();
            if h.rtc_manager.peers.is_empty() {
                return false;
            }
            h.rtc_manager.poll_all(now)
        };
        if events.is_empty() {
            return false;
        }
        for ev in events {
            let code = match ev {
                RtcJsEvent::ChannelOpen { peer_id, channel_id, label } => {
                    let lbl = serde_json::to_string(&label).unwrap_or_else(|_| "\"\"".to_string());
                    format!("if (globalThis.__nih_rtc_event) __nih_rtc_event({peer_id}, 'dcopen', {channel_id}, {lbl});")
                }
                RtcJsEvent::ChannelMessage { peer_id, channel_id, data } => {
                    let payload = serde_json::to_string(&data).unwrap_or_else(|_| "\"\"".to_string());
                    format!("if (globalThis.__nih_rtc_event) __nih_rtc_event({peer_id}, 'dcmsg', {channel_id}, {payload});")
                }
                RtcJsEvent::ConnectionState { peer_id, state } => {
                    format!("if (globalThis.__nih_rtc_event) __nih_rtc_event({peer_id}, 'state', 0, {state:?});")
                }
                RtcJsEvent::IceCandidate { peer_id, candidate } => {
                    let payload = serde_json::to_string(&candidate).unwrap_or_else(|_| "\"\"".to_string());
                    format!("if (globalThis.__nih_rtc_event) __nih_rtc_event({peer_id}, 'ice', 0, {payload});")
                }
                RtcJsEvent::VideoFrame { peer_id, sprite } => {
                    let mut h = self.host.borrow_mut();
                    if let Some(&nid) = h.rtc_video_nodes.get(&peer_id) {
                        h.pending_media_cmds
                            .push(JsMediaCommand::LiveVideoFrame { node_id: nid, sprite });
                    }
                    String::new()
                }
            };
            if !code.is_empty() {
                self.eval_script(&code);
            }
        }
        self.take_dirty()
    }

    pub fn poll_websockets(&mut self) -> bool {
        let mut events: Vec<(i32, WsEvent)> = Vec::new();
        let mut closed_ids: Vec<i32> = Vec::new();
        {
            let mut h = self.host.borrow_mut();
            for ws in &mut h.websockets {
                let mut count = 0usize;
                while count < MAX_WS_QUEUED_EVENTS {
                    match ws.event_rx.try_recv() {
                        Ok(ev) => {
                            let is_close = matches!(ev, WsEvent::Close(_, _));
                            events.push((ws.id, ev));
                            count += 1;
                            if is_close {
                                closed_ids.push(ws.id);
                                break;
                            }
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            events.push((ws.id, WsEvent::Close(1006, "Disconnected".to_string())));
                            closed_ids.push(ws.id);
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                    }
                }
            }
            if !closed_ids.is_empty() {
                h.websockets.retain(|w| !closed_ids.contains(&w.id));
            }
        }
        if events.is_empty() {
            return false;
        }
        for (id, ev) in events {
            let code = match ev {
                WsEvent::Open => format!("__nih_ws_event({id}, 'open', '', 0);"),
                WsEvent::Message(msg) => {
                    let msg_json = serde_json::to_string(&msg).unwrap_or_else(|_| "\"\"".to_string());
                    format!("__nih_ws_event({id}, 'message', {msg_json}, 0);")
                }
                WsEvent::Error(err) => {
                    let err_json = serde_json::to_string(&err).unwrap_or_else(|_| "\"\"".to_string());
                    format!("__nih_ws_event({id}, 'error', {err_json}, 0);")
                }
                WsEvent::Close(code, reason) => {
                    let r_json = serde_json::to_string(&reason).unwrap_or_else(|_| "\"\"".to_string());
                    format!("__nih_ws_event({id}, 'close', {r_json}, {code});")
                }
            };
            self.eval_script(&code);
        }
        self.take_dirty()
    }

    pub fn poll_inflight_fetches(&mut self) -> bool {
        let mut completed = Vec::new();
        let page_origin = self.host.borrow().current_url.origin();
        {
            let mut h = self.host.borrow_mut();
            let mut i = 0usize;
            while i < h.inflight_fetches.len() {
                match h.inflight_fetches[i].rx.try_recv() {
                    Ok(outcome) => {
                        let slot = h.inflight_fetches.remove(i);
                        completed.push((slot.id, slot.target, outcome));
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        let slot = h.inflight_fetches.remove(i);
                        completed.push((
                            slot.id,
                            slot.target,
                            Err("Background fetch worker disconnected".to_string()),
                        ));
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        i += 1;
                    }
                }
            }
        }
        if completed.is_empty() {
            return false;
        }
        for (id, target, outcome) in completed {
            let ok = {
                let mut h = self.host.borrow_mut();
                if h.completed_fetches.len() >= 16 {
                    h.completed_fetches.clear();
                }
                match outcome {
                    Ok(Ok(resp)) => {
                        let same_orig_no_bounce =
                            target.origin() == page_origin
                                && resp.final_url.origin() == page_origin
                                && !resp.had_cross_origin_redirect;
                        let acao_ok = check_cors(
                            &page_origin,
                            &resp.final_url,
                            resp.access_control_allow_origin.as_deref(),
                        ) && (!resp.had_cross_origin_redirect
                            || resp.access_control_allow_origin.is_some());
                        if same_orig_no_bounce || (acao_ok && resp.final_url.origin() != page_origin)
                        {
                            if same_orig_no_bounce {
                                h.cookie_jar.apply_set_cookies(&resp.set_cookies);
                                for (u, c) in &resp.set_cookies {
                                    if h.cookie_writes.len() < 128 {
                                        h.cookie_writes.push((Some(u.clone()), c.clone()));
                                    }
                                }
                            }
                            if h.network_log.len() < 256 {
                                h.network_log.push(NetworkEntry {
                                    kind: "JS ",
                                    status: resp.status.to_string(),
                                    blocked: false,
                                    url: resp.final_url.as_str().to_string(),
                                });
                            }
                            h.completed_fetches
                                .insert(id, Ok((resp.status, resp.headers, resp.body)));
                            true
                        } else {
                            if h.network_log.len() < 256 {
                                h.network_log.push(NetworkEntry {
                                    kind: "JS ",
                                    status: "CORS".to_string(),
                                    blocked: true,
                                    url: resp.final_url.as_str().to_string(),
                                });
                            }
                            h.completed_fetches.insert(
                                id,
                                Err("CORS policy blocked cross-origin response".to_string()),
                            );
                            false
                        }
                    }
                    Ok(Err((blocked_url, reason))) => {
                        if h.network_log.len() < 256 {
                            h.network_log.push(NetworkEntry {
                                kind: "JS ",
                                status: "BLOCKED".to_string(),
                                blocked: true,
                                url: blocked_url.as_str().to_string(),
                            });
                        }
                        let msg = reason.to_string();
                        if h.blocked_subresources.len() < 256 {
                            h.blocked_subresources.push((blocked_url, reason));
                        }
                        h.completed_fetches.insert(id, Err(msg));
                        false
                    }
                    Err(err) => {
                        if h.network_log.len() < 256 {
                            h.network_log.push(NetworkEntry {
                                kind: "JS ",
                                status: "ERR".to_string(),
                                blocked: false,
                                url: target.as_str().to_string(),
                            });
                        }
                        h.completed_fetches.insert(id, Err(err));
                        false
                    }
                }
            };
            let code = format!("__nih_notify_fetch({id}, {ok});");
            self.eval_script(&code);
            self.host.borrow_mut().completed_fetches.remove(&id);
        }
        self.take_dirty()
    }

    pub fn tick_timers(&mut self, now: Instant) -> bool {
        let mut did_anything = self.poll_inflight_fetches();
        did_anything |= self.poll_websockets();
        did_anything |= self.poll_rtc_peers(now);
        did_anything |= self.poll_web_workers();
        let mut due = Vec::new();
        {
            let mut h = self.host.borrow_mut();
            let mut i = 0usize;
            while i < h.pending_timers.len() {
                if h.pending_timers[i].fire_at <= now {
                    let item = &mut h.pending_timers[i];
                    due.push((item.id, item.interval.is_none()));
                    if let Some(iv) = item.interval {
                        item.fire_at = now + iv;
                        i += 1;
                    } else {
                        h.pending_timers.remove(i);
                    }
                } else {
                    i += 1;
                }
            }
        }
        if !due.is_empty() {
            for (id, one_shot) in due {
                let code = format!("__nih_fire_timer({id}, {one_shot});");
                self.eval_script(&code);
            }
            did_anything |= self.take_dirty();
        }
        did_anything
    }

    pub fn take_dirty(&mut self) -> bool {
        let mut h = self.host.borrow_mut();
        let d = h.dom_dirty;
        h.dom_dirty = false;
        d
    }

    pub fn host(&self) -> &Rc<RefCell<ScriptHostState>> {
        &self.host
    }
}

fn with_bridge<R>(
    ctx: &mut Context,
    f: impl FnOnce(&mut ScriptHostState) -> JsResult<R>,
) -> JsResult<R> {
    let bridge = ctx
        .realm()
        .host_defined()
        .get::<HostBridge>()
        .map(|b| b.0.clone())
        .ok_or_else(|| JsNativeError::error().with_message("Nihility HostBridge missing"))?;
    let mut guard = bridge.borrow_mut();
    f(&mut guard)
}

type NativeHostFn = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;

fn register_natives(ctx: &mut Context) {
    let regs: &[(&str, usize, NativeHostFn)] = &[
        ("__nih_log", 2, native_log),
        ("__nih_get_by_id", 1, native_get_by_id),
        ("__nih_query", 1, native_query),
        ("__nih_query_all", 1, native_query_all),
        ("__nih_create_el", 1, native_create_el),
        ("__nih_create_text", 1, native_create_text),
        ("__nih_body_id", 0, native_body_id),
        ("__nih_head_id", 0, native_head_id),
        ("__nih_root_id", 0, native_root_id),
        ("__nih_append_child", 2, native_append_child),
        ("__nih_insert_before", 3, native_insert_before),
        ("__nih_remove_child", 2, native_remove_child),
        ("__nih_clone_node", 2, native_clone_node),
        ("__nih_tag_name", 1, native_tag_name),
        ("__nih_parent_el", 1, native_parent_el),
        ("__nih_children_ids", 1, native_children_ids),
        ("__nih_sibling_el", 2, native_sibling_el),
        ("__nih_class_list", 3, native_class_list),
        ("__nih_get_computed_style", 1, native_get_computed_style),
        ("__nih_get_text", 1, native_get_text),
        ("__nih_set_text", 2, native_set_text),
        ("__nih_get_html", 1, native_get_html),
        ("__nih_set_html", 2, native_set_html),
        ("__nih_get_attr", 2, native_get_attr),
        ("__nih_set_attr", 3, native_set_attr),
        ("__nih_remove_attr", 2, native_remove_attr),
        ("__nih_set_checked", 2, native_set_checked),
        ("__nih_set_style", 3, native_set_style),
        ("__nih_get_title", 0, native_get_title),
        ("__nih_set_title", 1, native_set_title),
        ("__nih_cookie_get", 0, native_cookie_get),
        ("__nih_cookie_set", 1, native_cookie_set),
        ("__nih_history_state", 2, native_history_state),
        ("__nih_parse_url", 2, native_parse_url),
        ("__nih_viewport", 0, native_viewport),
        ("__nih_element_rect", 1, native_element_rect),
        ("__nih_perf_now", 0, native_perf_now),
        ("__nih_crypto_random", 1, native_crypto_random),
        ("__nih_set_timer", 2, native_set_timer),
        ("__nih_clear_timer", 1, native_clear_timer),
        ("__nih_storage_get", 1, native_storage_get),
        ("__nih_storage_set", 2, native_storage_set),
        ("__nih_storage_rm", 1, native_storage_rm),
        ("__nih_storage_clear", 0, native_storage_clear),
        ("__nih_session_get", 1, native_session_get),
        ("__nih_session_set", 2, native_session_set),
        ("__nih_session_rm", 1, native_session_rm),
        ("__nih_session_clear", 0, native_session_clear),
        ("__nih_fetch_start", 4, native_fetch_start),
        ("__nih_take_fetch_result", 1, native_take_fetch_result),
        ("__nih_ws_connect", 1, native_ws_connect),
        ("__nih_ws_send", 2, native_ws_send),
        ("__nih_ws_close", 3, native_ws_close),
        ("__nih_worker_spawn", 1, native_worker_spawn),
        ("__nih_worker_post", 2, native_worker_post),
        ("__nih_worker_terminate", 1, native_worker_terminate),
        ("__nih_media_cmd", 4, native_media_cmd),
        ("__nih_media_info", 1, native_media_info),
        ("__nih_audio_cue", 2, native_audio_cue),
        ("__nih_canvas_op", 8, native_canvas_op),
        ("__nih_window_open", 1, native_window_open),
        ("__nih_post_opener", 2, native_post_opener),
        ("__nih_clipboard_write", 1, native_clipboard_write),
        ("__nih_clipboard_read", 1, native_clipboard_read),
        ("__nih_gpu_op", 7, native_gpu_op),
        ("__nih_dyn_import", 1, native_dyn_import),
        ("__nih_wasm_instantiate", 1, native_wasm_instantiate),
        ("__nih_wasm_call", 3, native_wasm_call),
        ("__nih_mic_request", 0, native_mic_request),
        ("__nih_capture_request", 1, native_capture_request),
        ("__nih_claim_track", 2, native_claim_track),
        ("__nih_stop_capture", 2, native_stop_capture),
        ("__nih_cancel_capture", 2, native_cancel_capture),
        ("__nih_gm_set", 3, native_gm_set),
        ("__nih_gm_xhr", 3, native_gm_xhr),
        ("__nih_ext_storage_get", 1, native_ext_storage_get),
        ("__nih_ext_storage_set", 3, native_ext_storage_set),
        ("__nih_ext_storage_rm", 2, native_ext_storage_rm),
        ("__nih_ext_send_bg", 2, native_ext_send_bg),
        ("__nih_ext_dnr_update", 3, native_ext_dnr_update),
        ("__nih_rtc_create", 1, native_rtc_create),
        ("__nih_rtc_create_dc", 2, native_rtc_create_dc),
        ("__nih_rtc_add_track", 3, native_rtc_add_track),
        ("__nih_rtc_bind_video", 2, native_rtc_bind_video),
        ("__nih_rtc_create_offer", 1, native_rtc_create_offer),
        ("__nih_rtc_accept_offer", 2, native_rtc_accept_offer),
        ("__nih_rtc_accept_answer", 2, native_rtc_accept_answer),
        ("__nih_rtc_add_ice", 2, native_rtc_add_ice),
        ("__nih_rtc_dc_send", 3, native_rtc_dc_send),
        ("__nih_rtc_close", 1, native_rtc_close),
        ("__nih_gl_op", 7, native_gl_op),
        ("__nih_file_info", 1, native_file_info),
        ("__nih_file_text", 1, native_file_text),
    ];
    for &(name, len, func) in regs {
        let _ = ctx.register_global_callable(
            js_string!(name),
            len,
            NativeFunction::from_fn_ptr(func),
        );
    }
}

fn arg_str(args: &[JsValue], idx: usize, ctx: &mut Context) -> JsResult<String> {
    Ok(args
        .get_or_undefined(idx)
        .to_string(ctx)?
        .to_std_string_escaped())
}

fn arg_node_id(args: &[JsValue], idx: usize, ctx: &mut Context) -> JsResult<Option<NodeId>> {
    let val = args.get_or_undefined(idx);
    if val.is_null_or_undefined() {
        return Ok(None);
    }
    let n = val.to_i32(ctx)?;
    Ok(if n >= 0 { Some(n as usize) } else { None })
}

fn native_log(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let level_num = args.get_or_undefined(0).to_i32(ctx).unwrap_or(0);
    let msg = arg_str(args, 1, ctx)?;
    let level = match level_num {
        1 => ConsoleLevel::Warn,
        2 => ConsoleLevel::Error,
        _ => ConsoleLevel::Info,
    };
    with_bridge(ctx, |h| {
        if h.console_logs.len() < 256 {
            h.console_logs.push(ConsoleEntry { level, message: msg });
        }
        Ok(JsValue::undefined())
    })
}

fn native_get_by_id(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.doc.find_by_id(&id) {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_query(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.doc.query_selector(&sel) {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_query_all(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let sel = arg_str(args, 0, ctx)?;
    let ids = with_bridge(ctx, |h| Ok(h.doc.query_selector_all(&sel)))?;
    let vals: Vec<JsValue> = ids.into_iter().map(|id| JsValue::new(id as i32)).collect();
    Ok(JsArray::from_iter(vals, ctx).into())
}

fn native_create_text(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let txt = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.doc.create_text_node(&txt) {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_head_id(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        Ok(match h.doc.find_first_tag("head") {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_insert_before(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(pid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::new(false));
    };
    let Some(cid) = arg_node_id(args, 1, ctx)? else {
        return Ok(JsValue::new(false));
    };
    let ref_id = arg_node_id(args, 2, ctx)?;
    with_bridge(ctx, |h| {
        let ok = h.doc.insert_before(pid, cid, ref_id);
        if ok {
            h.dom_dirty = true;
        }
        Ok(JsValue::new(ok))
    })
}

fn native_clone_node(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let deep = args.get_or_undefined(1).to_boolean();
    with_bridge(ctx, |h| {
        Ok(match h.doc.clone_node(nid, deep, 0) {
            Some(new_id) => JsValue::new(new_id as i32),
            None => JsValue::null(),
        })
    })
}

fn native_tag_name(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(js_string!("").into());
    };
    with_bridge(ctx, |h| {
        Ok(js_string!(h.doc.tag_name(nid).unwrap_or_default()).into())
    })
}

fn native_parent_el(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    with_bridge(ctx, |h| {
        Ok(match h.doc.parent_element(nid) {
            Some(pid) => JsValue::new(pid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_children_ids(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsArray::from_iter([], ctx).into());
    };
    let ids = with_bridge(ctx, |h| Ok(h.doc.element_children(nid)))?;
    let vals: Vec<JsValue> = ids.into_iter().map(|id| JsValue::new(id as i32)).collect();
    Ok(JsArray::from_iter(vals, ctx).into())
}

fn native_sibling_el(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let forward = args.get_or_undefined(1).to_boolean();
    with_bridge(ctx, |h| {
        Ok(match h.doc.sibling_element(nid, forward) {
            Some(sid) => JsValue::new(sid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_remove_attr(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let name = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.remove_attribute(nid, &name);
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn native_cookie_get(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        let s = h.cookie_jar.document_cookie_string(&h.current_url);
        Ok(js_string!(s).into())
    })
}

fn native_cookie_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        h.cookie_jar.set_document_cookie(&h.current_url, &raw);
        if h.cookie_writes.len() < 128 {
            h.cookie_writes.push((None, raw));
        }
        Ok(JsValue::undefined())
    })
}

fn native_viewport(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let (w, h) = with_bridge(ctx, |h| Ok((h.viewport_w as f64, h.viewport_h as f64)))?;
    Ok(JsArray::from_iter([JsValue::new(w), JsValue::new(h)], ctx).into())
}

fn native_element_rect(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let (x, y, w, h) = with_bridge(ctx, |host| {
        if let Some(([rx, ry, rw, rh], fixed)) = host.element_rects.get(&node_id).copied() {
            let vy = if fixed { ry } else { ry - host.scroll_y };
            Ok((rx as f64, vy as f64, rw as f64, rh as f64))
        } else {
            Ok((0.0, 0.0, 0.0, 0.0))
        }
    })?;
    Ok(JsArray::from_iter(
        [
            JsValue::new(x),
            JsValue::new(y),
            JsValue::new(w),
            JsValue::new(h),
        ],
        ctx,
    )
    .into())
}

fn native_perf_now(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ms = with_bridge(ctx, |h| Ok(h.started_at.elapsed().as_secs_f64() * 1000.0))?;
    Ok(JsValue::new(ms))
}

fn native_crypto_random(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let len = args.get_or_undefined(0).to_u32(ctx).unwrap_or(0) as usize;
    if len > 65_536 {
        return Err(JsNativeError::error()
            .with_message("QuotaExceededError: crypto random length > 65536")
            .into());
    }
    let mut buf = vec![0u8; len];
    getrandom::fill(&mut buf).map_err(|e| {
        JsNativeError::error().with_message(format!("OS RNG failure: {e}"))
    })?;
    let vals: Vec<JsValue> = buf.into_iter().map(|b| JsValue::new(b as i32)).collect();
    Ok(JsArray::from_iter(vals, ctx).into())
}

fn native_session_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.session_storage.get(&k) {
            Some(v) => js_string!(v.as_str()).into(),
            None => JsValue::null(),
        })
    })
}

fn native_session_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    let v = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        if k.len() + v.len() <= 4096
            && (h.session_storage.contains_key(&k)
                || h.session_storage.len() < MAX_STORAGE_ENTRIES)
        {
            h.session_storage.insert(k, v);
        }
        Ok(JsValue::undefined())
    })
}

fn native_session_rm(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        h.session_storage.remove(&k);
        Ok(JsValue::undefined())
    })
}

fn native_session_clear(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        h.session_storage.clear();
        Ok(JsValue::undefined())
    })
}

fn native_create_el(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let tag = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.doc.create_element(&tag) {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_body_id(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        Ok(match h.doc.find_first_tag("body") {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_root_id(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        Ok(match h.doc.find_first_tag("html") {
            Some(nid) => JsValue::new(nid as i32),
            None => JsValue::null(),
        })
    })
}

fn native_append_child(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(pid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::new(false));
    };
    let Some(cid) = arg_node_id(args, 1, ctx)? else {
        return Ok(JsValue::new(false));
    };
    with_bridge(ctx, |h| {
        let ok = h.doc.append_child(pid, cid);
        if ok {
            h.dom_dirty = true;
        }
        Ok(JsValue::new(ok))
    })
}

fn native_remove_child(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(pid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::new(false));
    };
    let Some(cid) = arg_node_id(args, 1, ctx)? else {
        return Ok(JsValue::new(false));
    };
    with_bridge(ctx, |h| {
        let actual_pid = if pid == cid {
            h.doc.nodes.get(cid).and_then(|n| n.parent)
        } else {
            Some(pid)
        };
        let ok = actual_pid
            .map(|p| h.doc.remove_child(p, cid))
            .unwrap_or(false);
        if ok {
            h.dom_dirty = true;
        }
        Ok(JsValue::new(ok))
    })
}

fn native_class_list(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::new(false));
    };
    let op = arg_str(args, 1, ctx)?;
    let cls = arg_str(args, 2, ctx)?;
    with_bridge(ctx, |h| {
        let res = h.doc.class_list_op(nid, &op, &cls);
        if op != "contains" {
            h.dom_dirty = true;
        }
        Ok(JsValue::new(res))
    })
}

fn native_get_computed_style(
    _: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let fields = with_bridge(ctx, |h| {
        if nid >= h.doc.nodes.len() {
            return Ok(None);
        }
        let tree = compute_styles_for_viewport(
            &h.doc,
            &h.external_css,
            StyleViewport {
                width: h.viewport_w,
                height: h.viewport_h,
                dark_scheme: false,
            },
        );
        let st = tree.get(nid);
        let disp = match st.display {
            Display::Block => "block",
            Display::Flex => "flex",
            Display::Grid => "grid",
            Display::Table => "table",
            Display::TableRow => "table-row",
            Display::TableCell => "table-cell",
            Display::Inline => "inline",
            Display::ListItem => "list-item",
            Display::None => "none",
        };
        let pos = match st.position {
            PositionKind::Static => "static",
            PositionKind::Relative => "relative",
            PositionKind::Absolute => "absolute",
            PositionKind::Fixed => "fixed",
            PositionKind::Sticky => "sticky",
        };
        let fmt_col = |c: crate::style::Color| {
            if c.a == 0 {
                "transparent".to_string()
            } else {
                format!("rgb({}, {}, {})", c.r, c.g, c.b)
            }
        };
        let fmt_len = |l: Length| match l {
            Length::Auto => "auto".to_string(),
            Length::Px(px) => format!("{px}px"),
            Length::Percent(p) => format!("{p}%"),
        };
        Ok(Some([
            disp.to_string(),
            pos.to_string(),
            fmt_col(st.color),
            fmt_col(st.background_color),
            format!("{}px", st.font_size),
            fmt_len(st.width),
            fmt_len(st.height),
        ]))
    })?;
    let Some(vals) = fields else {
        return Ok(JsValue::null());
    };
    let arr: Vec<JsValue> = vals.into_iter().map(|s| js_string!(s).into()).collect();
    Ok(JsArray::from_iter(arr, ctx).into())
}

fn native_get_text(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(js_string!("").into());
    };
    with_bridge(ctx, |h| Ok(js_string!(h.doc.get_text_content(nid)).into()))
}

fn native_set_text(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let text = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_text_content(nid, &text);
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn native_get_html(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(js_string!("").into());
    };
    with_bridge(ctx, |h| {
        Ok(js_string!(h.doc.serialize_inner_html(nid, 256 * 1024)).into())
    })
}

fn native_set_html(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let html = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_inner_html(nid, &html);
        if h.doc.is_attached_to_root(nid) {
            h.dom_dirty = true;
        }
        Ok(JsValue::undefined())
    })
}

fn native_get_attr(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let k = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.doc.get_attribute(nid, &k) {
            Some(v) => js_string!(v).into(),
            None => JsValue::null(),
        })
    })
}

fn native_set_attr(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let k = arg_str(args, 1, ctx)?;
    let v = arg_str(args, 2, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_attribute(nid, &k, &v);
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn native_set_checked(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let checked = args.get_or_undefined(1).to_boolean();
    with_bridge(ctx, |h| {
        if let Some(node) = h.doc.nodes.get_mut(nid) {
            if let crate::dom::NodeData::Element(el) = &mut node.data {
                if checked {
                    if !el.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("checked")) {
                        el.attrs.push(("checked".to_string(), "true".to_string()));
                    }
                } else {
                    el.attrs.retain(|(k, _)| !k.eq_ignore_ascii_case("checked"));
                }
                h.dom_dirty = true;
            }
        }
        Ok(JsValue::undefined())
    })
}

fn native_set_style(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let prop = arg_str(args, 1, ctx)?;
    let val = arg_str(args, 2, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_inline_style_prop(nid, &prop, &val);
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn native_get_title(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        Ok(js_string!(h.doc.title().unwrap_or_default()).into())
    })
}

fn native_set_title(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let t = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_title(&t);
        Ok(JsValue::undefined())
    })
}

fn native_history_state(
    _: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let replace = args.get_or_undefined(0).to_boolean();
    let raw_url = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        let trimmed = raw_url.trim();
        if trimmed.is_empty() {
            return Ok(js_string!(h.current_url.as_str()).into());
        }
        let target = h.current_url.join(trimmed).map_err(|e| {
            JsNativeError::syntax().with_message(format!("Invalid history URL: {e}"))
        })?;
        // Strict same-origin guard without userinfo spoofing.
        if target.origin() != h.current_url.origin()
            || !target.username().is_empty()
            || target.password().is_some()
        {
            return Err(JsNativeError::error()
                .with_message("SecurityError: cross-origin or credentialed history.pushState is blocked")
                .into());
        }
        h.current_url = target.clone();
        if h.pending_history_urls.len() < 32 {
            h.pending_history_urls.push((replace, target.clone()));
        }
        Ok(js_string!(target.as_str()).into())
    })
}

fn native_parse_url(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw = arg_str(args, 0, ctx)?;
    let base_arg = args.get_or_undefined(1);
    let parsed = if !base_arg.is_null_or_undefined() {
        let b_str = base_arg.to_string(ctx)?.to_std_string_escaped();
        let base = Url::parse(&b_str)
            .map_err(|e| JsNativeError::typ().with_message(format!("Invalid base URL: {e}")))?;
        base.join(raw.trim())
            .map_err(|e| JsNativeError::typ().with_message(format!("Invalid URL: {e}")))?
    } else {
        Url::parse(raw.trim())
            .map_err(|e| JsNativeError::typ().with_message(format!("Invalid URL: {e}")))?
    };
    let host_only = parsed.host_str().unwrap_or("").to_string();
    let port_str = parsed.port().map(|p| p.to_string()).unwrap_or_default();
    let host_with_port = if port_str.is_empty() {
        host_only.clone()
    } else {
        format!("{host_only}:{port_str}")
    };
    let search = parsed
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let hash = parsed
        .fragment()
        .map(|f| format!("#{f}"))
        .unwrap_or_default();
    let arr: [JsValue; 9] = [
        js_string!(parsed.as_str()).into(),
        js_string!(format!("{}:", parsed.scheme())).into(),
        js_string!(host_with_port).into(),
        js_string!(host_only).into(),
        js_string!(port_str).into(),
        js_string!(parsed.path()).into(),
        js_string!(search).into(),
        js_string!(hash).into(),
        js_string!(parsed.origin().ascii_serialization()).into(),
    ];
    Ok(JsArray::from_iter(arr, ctx).into())
}

fn native_set_timer(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let ms = args.get_or_undefined(0).to_i32(ctx).unwrap_or(16).clamp(16, 60_000) as u64;
    let repeat = args.get_or_undefined(1).to_boolean();
    with_bridge(ctx, |h| {
        if h.pending_timers.len() >= MAX_TIMERS {
            return Ok(JsValue::new(-1));
        }
        let id = h.next_timer_id;
        h.next_timer_id = h.next_timer_id.wrapping_add(1).max(1);
        let dur = Duration::from_millis(ms);
        h.pending_timers.push(PendingTimer {
            id,
            fire_at: Instant::now() + dur,
            interval: if repeat { Some(dur) } else { None },
        });
        Ok(JsValue::new(id))
    })
}

fn native_clear_timer(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    with_bridge(ctx, |h| {
        h.pending_timers.retain(|t| t.id != id);
        Ok(JsValue::undefined())
    })
}

fn native_storage_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        Ok(match h.origin_storage.get(&k) {
            Some(v) => js_string!(v.as_str()).into(),
            None => JsValue::null(),
        })
    })
}

fn native_storage_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    let v = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        if k.len() + v.len() <= 4096
            && (h.origin_storage.contains_key(&k) || h.origin_storage.len() < MAX_STORAGE_ENTRIES)
        {
            h.origin_storage.insert(k, v);
        }
        Ok(JsValue::undefined())
    })
}

fn native_storage_rm(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let k = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        h.origin_storage.remove(&k);
        Ok(JsValue::undefined())
    })
}

fn native_storage_clear(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        h.origin_storage.clear();
        Ok(JsValue::undefined())
    })
}

fn native_fetch_start(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw_url = arg_str(args, 0, ctx)?;
    let raw_method = {
        let v = args.get_or_undefined(1);
        if v.is_null_or_undefined() {
            "GET".to_string()
        } else {
            v.to_string(ctx)?.to_std_string_escaped()
        }
    };
    let method = match sanitize_fetch_method(&raw_method) {
        Ok(m) => m,
        Err(e) => return Ok(js_string!(e).into()),
    };
    let custom_headers: Vec<(String, String)> = {
        let v = args.get_or_undefined(2);
        if v.is_null_or_undefined() {
            Vec::new()
        } else {
            let json_s = v.to_string(ctx)?.to_std_string_escaped();
            match serde_json::from_str::<serde_json::Value>(&json_s) {
                Ok(serde_json::Value::Array(items)) => items
                    .into_iter()
                    .take(64)
                    .filter_map(|item| {
                        let arr = item.as_array()?;
                        Some((arr.first()?.as_str()?.to_string(), arr.get(1)?.as_str()?.to_string()))
                    })
                    .collect(),
                _ => Vec::new(),
            }
        }
    };
    let post_body = {
        let v = args.get_or_undefined(3);
        if v.is_null_or_undefined() || matches!(method.as_str(), "GET" | "HEAD") {
            None
        } else {
            Some(v.to_string(ctx)?.to_std_string_escaped())
        }
    };
    let (base_url, policy, jar_snapshot) = with_bridge(ctx, |h| {
        Ok((h.current_url.clone(), h.policy.clone(), h.cookie_jar.clone()))
    })?;

    let target = match base_url.join(raw_url.trim()) {
        Ok(u) => u,
        Err(e) => return Ok(js_string!(format!("Invalid fetch URL: {e}")).into()),
    };

    // Fast pre-flight Shield & SSRF check: only HTTP(S) loopback origins may access private/loopback targets.
    let base_allows_private = matches!(base_url.scheme(), "http" | "https")
        && crate::shield::is_loopback_host(base_url.host_str());
    let preflight_block: Option<BlockReason> = if target.scheme() == "file" {
        Some(BlockReason::UnsafeOriginTransition(
            "script cannot fetch local file:// resource".to_string(),
        ))
    } else if !base_allows_private && is_private_or_loopback_host(target.host_str()) {
        Some(BlockReason::UnsafeOriginTransition(
            "public or file origin cannot access private/loopback fetch".to_string(),
        ))
    } else {
        let checker = ShieldState {
            policy: policy.clone(),
            ..Default::default()
        };
        checker.check_url(&target).err()
    };

    if let Some(reason) = preflight_block {
        let msg = reason.to_string();
        with_bridge(ctx, |h| {
            if h.network_log.len() < 256 {
                h.network_log.push(NetworkEntry {
                    kind: "JS ",
                    status: "BLOCKED".to_string(),
                    blocked: true,
                    url: target.as_str().to_string(),
                });
            }
            if h.blocked_subresources.len() < 256 {
                h.blocked_subresources.push((target, reason));
            }
            Ok(())
        })?;
        return Ok(js_string!(msg).into());
    }

    let (fetch_id, rx) = with_bridge(ctx, |h| {
        if h.inflight_fetches.len() >= MAX_INFLIGHT_JS_FETCH {
            return Ok((-1, None));
        }
        let id = h.next_fetch_id;
        h.next_fetch_id = h.next_fetch_id.wrapping_add(1).max(1);
        let (tx, rx) = mpsc::channel();
        let target_clone = target.clone();
        h.inflight_fetches.push(InflightJsFetch { id, target, rx });
        Ok((id, Some((tx, target_clone))))
    })?;

    let Some((tx, target_clone)) = rx else {
        return Ok(js_string!("Too many inflight fetch requests").into());
    };
    let req_jar = if target_clone.origin() == base_url.origin() {
        jar_snapshot
    } else {
        CookieJar::new()
    };
    std::thread::spawn(move || {
        let res = fetch_text_subresource_with_options(
            &base_url,
            &target_clone,
            &policy,
            &req_jar,
            "fetch",
            &method,
            &custom_headers,
            post_body.as_deref(),
        );
        let _ = tx.send(res);
    });
    Ok(JsValue::new(fetch_id))
}

fn native_take_fetch_result(
    _: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    let outcome = with_bridge(ctx, |h| Ok(h.completed_fetches.remove(&id)))?;
    match outcome {
        Some(Ok((status, headers, body))) => {
            let hdr_json = serde_json::to_string(&headers).unwrap_or_else(|_| "[]".to_string());
            let triple = JsArray::from_iter(
                [
                    JsValue::new(status as i32),
                    js_string!(body).into(),
                    js_string!(hdr_json).into(),
                ],
                ctx,
            );
            Ok(triple.into())
        }
        Some(Err(err)) => Ok(js_string!(err).into()),
        None => Ok(js_string!("Fetch result unavailable").into()),
    }
}

fn native_ws_connect(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw_url = arg_str(args, 0, ctx)?;
    let (base_url, policy) = with_bridge(ctx, |h| Ok((h.current_url.clone(), h.policy.clone())))?;
    let target = base_url.join(raw_url.trim()).map_err(|e| {
        JsNativeError::syntax().with_message(format!("SyntaxError: Invalid WebSocket URL: {e}"))
    })?;
    if let Err(reason) = validate_ws_url(&base_url, &target, &policy) {
        let msg = reason.to_string();
        with_bridge(ctx, |h| {
            if h.network_log.len() < 256 {
                h.network_log.push(NetworkEntry {
                    kind: "WS ",
                    status: "BLOCKED".to_string(),
                    blocked: true,
                    url: target.as_str().to_string(),
                });
            }
            if h.blocked_subresources.len() < 256 {
                h.blocked_subresources.push((target.clone(), reason));
            }
            Ok(())
        })?;
        return Err(JsNativeError::error()
            .with_message(format!("SecurityError: {msg}"))
            .into());
    }

    with_bridge(ctx, |h| {
        if h.websockets.len() >= MAX_WEBSOCKETS_PER_TAB {
            return Err(JsNativeError::error()
                .with_message("Too many active WebSocket connections in tab")
                .into());
        }
        let id = h.next_ws_id;
        h.next_ws_id = h.next_ws_id.wrapping_add(1).max(1);
        let handle = spawn_ws_worker(id, base_url, target.clone());
        if h.network_log.len() < 256 {
            h.network_log.push(NetworkEntry {
                kind: "WS ",
                status: "CONNECT".to_string(),
                blocked: false,
                url: target.as_str().to_string(),
            });
        }
        h.websockets.push(handle);
        Ok(JsValue::new(id))
    })
}

fn native_ws_send(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    let data = arg_str(args, 1, ctx)?;
    if data.len() > MAX_WS_MESSAGE_BYTES {
        return Err(JsNativeError::range()
            .with_message("WebSocket payload exceeds 1 MiB cap")
            .into());
    }
    with_bridge(ctx, |h| {
        if let Some(ws) = h.websockets.iter().find(|w| w.id == id) {
            let _ = ws.cmd_tx.send(WsCommand::SendText(data));
        }
        Ok(JsValue::undefined())
    })
}

fn native_ws_close(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    let code = args.get_or_undefined(1).to_i32(ctx).unwrap_or(1000).clamp(1000, 4999) as u16;
    let reason = {
        let v = args.get_or_undefined(2);
        if v.is_null_or_undefined() {
            String::new()
        } else {
            v.to_string(ctx)?.to_std_string_escaped()
        }
    };
    with_bridge(ctx, |h| {
        if let Some(ws) = h.websockets.iter().find(|w| w.id == id) {
            let _ = ws.cmd_tx.send(WsCommand::Close(code, reason));
        }
        Ok(JsValue::undefined())
    })
}

fn native_worker_spawn(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw_url = arg_str(args, 0, ctx)?;
    let (base_url, policy, jar) = with_bridge(ctx, |h| {
        Ok((h.current_url.clone(), h.policy.clone(), h.cookie_jar.clone()))
    })?;
    let target = base_url.join(raw_url.trim()).map_err(|e| {
        JsNativeError::syntax().with_message(format!("SyntaxError: Invalid Worker URL: {e}"))
    })?;
    if !base_url.origin().is_tuple() || target.origin() != base_url.origin() {
        return Err(JsNativeError::error()
            .with_message("SecurityError: Cross-origin Web Worker blocked")
            .into());
    }

    let (worker_id, to_worker_rx, from_worker_tx, cancelled) = with_bridge(ctx, |h| {
        if h.web_workers.len() >= MAX_WEB_WORKERS {
            return Err(JsNativeError::range()
                .with_message("Worker limit (4 per tab) exceeded")
                .into());
        }
        let id = h.next_worker_id;
        h.next_worker_id = h.next_worker_id.wrapping_add(1).max(1);
        let (to_w_tx, to_w_rx) = mpsc::sync_channel::<String>(64);
        let (from_w_tx, from_w_rx) = mpsc::sync_channel::<String>(64);
        let cancel = Arc::new(AtomicBool::new(false));
        h.web_workers.push(WebWorkerHandle {
            id,
            to_worker: to_w_tx,
            from_worker: from_w_rx,
            cancelled: Arc::clone(&cancel),
        });
        Ok((id, to_w_rx, from_w_tx, cancel))
    })?;

    let script_target = target.clone();
    let _ = std::thread::Builder::new()
        .name(format!("nihility-worker-{worker_id}"))
        .stack_size(4 * 1024 * 1024)
        .spawn(move || {
            let Ok(Ok(resp)) = fetch_text_subresource(&base_url, &script_target, &policy, &jar, "script") else {
                return;
            };
            let source = resp.body;
            if source.len() > MAX_JS_SCRIPT_BYTES {
                return;
            }
            let mut w_ctx = Context::default();
            w_ctx
                .runtime_limits_mut()
                .set_loop_iteration_limit(MAX_JS_LOOP_ITERATIONS);
            w_ctx
                .runtime_limits_mut()
                .set_stack_size_limit(MAX_JS_STACK_SIZE);
            thread_local! {
                static WORKER_TX: RefCell<Option<mpsc::SyncSender<String>>> = const { RefCell::new(None) };
            }
            WORKER_TX.with(|cell| {
                *cell.borrow_mut() = Some(from_worker_tx);
            });
            let post_fn = NativeFunction::from_copy_closure(move |_this, fargs, fctx| {
                let raw = fargs.get_or_undefined(0);
                let val_str = raw.to_string(fctx)?.to_std_string_escaped();
                WORKER_TX.with(|cell| {
                    if let Some(tx) = cell.borrow().as_ref() {
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&val_str) {
                            let _ = tx.send(parsed.to_string());
                        } else if let Ok(s) = serde_json::to_string(&val_str) {
                            let _ = tx.send(s);
                        }
                    }
                });
                Ok(JsValue::undefined())
            });
            let _ = w_ctx.register_global_callable(js_string!("__nih_worker_reply"), 1, post_fn);
            let _ = w_ctx.eval(Source::from_bytes(
                b"globalThis.self = globalThis; globalThis.postMessage = function(d) { __nih_worker_reply(JSON.stringify(d === undefined ? null : d)); };",
            ));
            let _ = w_ctx.eval(Source::from_bytes(source.as_bytes()));
            let _ = w_ctx.run_jobs();

            while !cancelled.load(Ordering::Relaxed) {
                match to_worker_rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(json_msg) => {
                        if let Ok(validated) = serde_json::from_str::<serde_json::Value>(&json_msg) {
                            let literal = serde_json::to_string(&validated.to_string())
                                .unwrap_or_else(|_| "\"null\"".to_string());
                            let ev = format!(
                                "if (typeof self.onmessage === 'function') self.onmessage({{ data: JSON.parse({literal}) }});"
                            );
                            let _ = w_ctx.eval(Source::from_bytes(ev.as_bytes()));
                            let _ = w_ctx.run_jobs();
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    Ok(JsValue::new(worker_id))
}

fn native_worker_post(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    let json_payload = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        if let Some(wk) = h.web_workers.iter().find(|w| w.id == id) {
            let _ = wk.to_worker.try_send(json_payload);
        }
        Ok(JsValue::undefined())
    })
}

fn native_worker_terminate(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let id = args.get_or_undefined(0).to_i32(ctx).unwrap_or(-1);
    with_bridge(ctx, |h| {
        h.web_workers.retain(|w| w.id != id);
        Ok(JsValue::undefined())
    })
}

fn native_media_cmd(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let kind = arg_str(args, 1, ctx)?;
    let num_arg = args.get_or_undefined(2).to_number(ctx).unwrap_or(0.0) as f32;
    let str_arg = {
        let v = args.get_or_undefined(3);
        if v.is_null_or_undefined() {
            String::new()
        } else {
            v.to_string(ctx)?.to_std_string_escaped()
        }
    };
    with_bridge(ctx, |h| {
        if h.pending_media_cmds.len() >= 128 {
            return Ok(JsValue::undefined());
        }
        let cmd = match kind.as_str() {
            "load" => {
                h.doc.set_attribute(node_id, "src", &str_arg);
                h.dom_dirty = true;
                JsMediaCommand::Load { node_id, src: str_arg }
            }
            "mse_chunk" => {
                let bytes = crate::image_cache::decode_base64_bounded(&str_arg, 1024 * 1024)
                    .map_err(|e| JsNativeError::range().with_message(e))?;
                let buf = h.mse_buffers.entry(node_id).or_default();
                if buf.len().saturating_add(bytes.len()) > 16 * 1024 * 1024 {
                    return Err(JsNativeError::range()
                        .with_message("MediaSource exceeds 16 MiB cap")
                        .into());
                }
                buf.extend_from_slice(&bytes);
                return Ok(JsValue::undefined());
            }
            "mse_commit" => {
                let Some(bytes) = h.mse_buffers.remove(&node_id) else {
                    return Ok(JsValue::undefined());
                };
                if bytes.is_empty() {
                    return Ok(JsValue::undefined());
                }
                JsMediaCommand::LoadBytes {
                    node_id,
                    mime: str_arg,
                    bytes,
                }
            }
            "play" => JsMediaCommand::Play { node_id },
            "pause" => JsMediaCommand::Pause { node_id },
            "seek" if num_arg.is_finite() => JsMediaCommand::Seek {
                node_id,
                time_secs: num_arg.max(0.0),
            },
            "muted" => JsMediaCommand::SetMuted {
                node_id,
                muted: num_arg != 0.0,
            },
            "volume" if num_arg.is_finite() => JsMediaCommand::SetVolume {
                node_id,
                volume: num_arg.clamp(0.0, 1.0),
            },
            _ => return Ok(JsValue::undefined()),
        };
        h.pending_media_cmds.push(cmd);
        Ok(JsValue::undefined())
    })
}

fn native_media_info(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    let (cur, dur, playing, muted) = with_bridge(ctx, |h| {
        Ok(h.media_status
            .get(&node_id)
            .copied()
            .unwrap_or((0.0, 0.0, false, false)))
    })?;
    Ok(JsArray::from_iter(
        [
            JsValue::new(cur as f64),
            JsValue::new(dur as f64),
            JsValue::new(!playing),
            JsValue::new(muted),
        ],
        ctx,
    )
    .into())
}

fn native_audio_cue(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let b64 = arg_str(args, 0, ctx)?;
    let raw_gain = args.get_or_undefined(1).to_number(ctx).unwrap_or(1.0);
    let gain = if raw_gain.is_finite() {
        raw_gain.clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    let bytes = crate::image_cache::decode_base64_bounded(&b64, 4 * 1024 * 1024)
        .map_err(|e| JsNativeError::range().with_message(e))?;
    with_bridge(ctx, |h| {
        if h.pending_media_cmds.len() < 128 && !bytes.is_empty() {
            h.pending_media_cmds
                .push(JsMediaCommand::AudioCue { bytes, gain });
        }
        Ok(JsValue::undefined())
    })
}

fn ensure_canvas_entry(h: &mut ScriptHostState, node_id: NodeId, force_dim: Option<(usize, usize)>) -> bool {
    if !h.canvas_sprites.contains_key(&node_id) && h.canvas_sprites.len() >= MAX_CANVAS_COUNT {
        return false;
    }
    if force_dim.is_none() && h.canvas_sprites.contains_key(&node_id) {
        return true;
    }
    let (w, ch) = force_dim.unwrap_or_else(|| {
        let aw = h
            .doc
            .get_attribute(node_id, "width")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(300);
        let ah = h
            .doc
            .get_attribute(node_id, "height")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(150);
        (aw, ah)
    });
    let cw = w.clamp(1, MAX_CANVAS_DIM);
    let hh = ch.clamp(1, MAX_CANVAS_DIM);
    let Some(byte_len) = cw
        .checked_mul(hh)
        .and_then(|n| n.checked_mul(4))
        .filter(|&bytes| bytes <= MAX_CANVAS_DIM * 1080 * 4)
    else {
        return false;
    };
    h.canvas_sprites.insert(
        node_id,
        Arc::new(RgbaSprite {
            width: cw,
            height: hh,
            rgba: vec![0u8; byte_len],
        }),
    );
    true
}

fn blend_rgba_pixel(rgba: &mut [u8], w: usize, h: usize, x: i32, y: i32, c: Color) {
    if x < 0 || y < 0 || (x as usize) >= w || (y as usize) >= h || c.a == 0 {
        return;
    }
    let idx = ((y as usize) * w + (x as usize)) * 4;
    if c.a == 255 {
        rgba[idx] = c.r;
        rgba[idx + 1] = c.g;
        rgba[idx + 2] = c.b;
        rgba[idx + 3] = 255;
        return;
    }
    let sa = c.a as u32;
    let da = rgba[idx + 3] as u32;
    let inv = 255 - sa;
    rgba[idx] = (((c.r as u32) * sa + (rgba[idx] as u32) * inv) / 255) as u8;
    rgba[idx + 1] = (((c.g as u32) * sa + (rgba[idx + 1] as u32) * inv) / 255) as u8;
    rgba[idx + 2] = (((c.b as u32) * sa + (rgba[idx + 2] as u32) * inv) / 255) as u8;
    rgba[idx + 3] = (sa + (da * inv) / 255).min(255) as u8;
}

fn canvas_fill_rect_rgba(rgba: &mut [u8], dims: (usize, usize), rect: [f64; 4], c: Color) {
    let (cw, ch) = dims;
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return;
    }
    let (rx0, rx1) = if w >= 0.0 { (x, x + w) } else { (x + w, x) };
    let (ry0, ry1) = if h >= 0.0 { (y, y + h) } else { (y + h, y) };
    let x0 = (rx0.floor() as i32).max(0);
    let y0 = (ry0.floor() as i32).max(0);
    let x1 = (rx1.ceil() as i32).min(cw as i32);
    let y1 = (ry1.ceil() as i32).min(ch as i32);
    for py in y0..y1 {
        for px in x0..x1 {
            blend_rgba_pixel(rgba, cw, ch, px, py, c);
        }
    }
}

fn native_window_open(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        let active = h
            .user_activation_until
            .map(|until| Instant::now() <= until)
            .unwrap_or(false);
        if !active || h.pending_window_opens.len() >= MAX_WINDOW_OPENS_PER_TICK {
            return Ok(JsValue::new(false));
        }
        let Ok(target) = h.current_url.join(raw.trim()).or_else(|_| Url::parse(raw.trim())) else {
            return Ok(JsValue::new(false));
        };
        let checker = ShieldState {
            policy: h.policy.clone(),
            ..Default::default()
        };
        if let Err(reason) = checker.check_viewport_navigation(&h.current_url, &target) {
            h.blocked_subresources.push((target, reason));
            return Ok(JsValue::new(false));
        }
        if matches!(h.current_url.scheme(), "http" | "https")
            && !is_private_or_loopback_host(h.current_url.host_str())
            && is_private_or_loopback_host(target.host_str())
        {
            h.blocked_subresources.push((
                target,
                BlockReason::UnsafeOriginTransition(
                    "public origin cannot open private/loopback window".to_string(),
                ),
            ));
            return Ok(JsValue::new(false));
        }
        h.pending_window_opens.push(target);
        Ok(JsValue::new(true))
    })
}

fn native_post_opener(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let payload = arg_str(args, 0, ctx)?;
    let target_origin = arg_str(args, 1, ctx)?;
    if payload.len() > 256 * 1024 {
        return Err(JsNativeError::range()
            .with_message("postMessage payload exceeds 256 KiB limit")
            .into());
    }
    with_bridge(ctx, |h| {
        if h.pending_opener_msgs.len() < 32 {
            h.pending_opener_msgs.push((payload, target_origin));
        }
        Ok(JsValue::undefined())
    })
}

fn native_clipboard_write(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let text = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        let active = h
            .user_activation_until
            .map(|until| Instant::now() <= until)
            .unwrap_or(false);
        if !active {
            return Err(JsNativeError::error()
                .with_message("NotAllowedError: clipboard requires user gesture")
                .into());
        }
        h.user_activation_until = None;
        let mut clean = String::new();
        for ch in text.chars().filter(|&c| c != '\0') {
            if clean.len() + ch.len_utf8() > MAX_CLIPBOARD_JS_BYTES {
                break;
            }
            clean.push(ch);
        }
        h.pending_clipboard_write = Some(clean);
        Ok(JsValue::undefined())
    })
}

fn native_canvas_op(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let op = arg_str(args, 1, ctx)?;
    let a = args.get_or_undefined(2).to_number(ctx).unwrap_or(0.0);
    let b = args.get_or_undefined(3).to_number(ctx).unwrap_or(0.0);
    let c = args.get_or_undefined(4).to_number(ctx).unwrap_or(0.0);
    let d = args.get_or_undefined(5).to_number(ctx).unwrap_or(0.0);
    let color_str = arg_str(args, 6, ctx)?;
    let alpha = args
        .get_or_undefined(7)
        .to_number(ctx)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let parsed_c = parse_color(&color_str).unwrap_or(Color::BLACK);
    let col = Color::rgba(
        parsed_c.r,
        parsed_c.g,
        parsed_c.b,
        ((parsed_c.a as f64) * alpha).round() as u8,
    );

    with_bridge(ctx, |h| {
        if op == "init" {
            if a.is_finite() && b.is_finite() {
                let nw = (a.round().max(1.0) as usize).min(MAX_CANVAS_DIM);
                let nh = (b.round().max(1.0) as usize).min(MAX_CANVAS_DIM);
                ensure_canvas_entry(h, node_id, Some((nw, nh)));
                h.dom_dirty = true;
            }
            return Ok(JsValue::undefined());
        }
        if !ensure_canvas_entry(h, node_id, None) {
            return Ok(JsValue::undefined());
        }
        let Some(sprite_arc) = h.canvas_sprites.get_mut(&node_id) else {
            return Ok(JsValue::undefined());
        };
        let sprite = Arc::make_mut(sprite_arc);
        let cw = sprite.width;
        let ch = sprite.height;
        let rgba = &mut sprite.rgba;

        match op.as_str() {
            "clearRect" if a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite() => {
                let x0 = (a.floor() as i32).max(0);
                let y0 = (b.floor() as i32).max(0);
                let x1 = ((a + c).ceil() as i32).min(cw as i32);
                let y1 = ((b + d).ceil() as i32).min(ch as i32);
                for py in y0..y1 {
                    for px in x0..x1 {
                        let idx = ((py as usize) * cw + (px as usize)) * 4;
                        rgba[idx..idx + 4].fill(0);
                    }
                }
            }
            "fillRect" => canvas_fill_rect_rgba(rgba, (cw, ch), [a, b, c, d], col),
            "strokeRect" => {
                canvas_fill_rect_rgba(rgba, (cw, ch), [a, b, c, 1.0], col);
                canvas_fill_rect_rgba(rgba, (cw, ch), [a, b + d - 1.0, c, 1.0], col);
                canvas_fill_rect_rgba(rgba, (cw, ch), [a, b, 1.0, d], col);
                canvas_fill_rect_rgba(rgba, (cw, ch), [a + c - 1.0, b, 1.0, d], col);
            }
            "line" if a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite() => {
                let mut x0 = a.round().clamp(-4096.0, 4096.0) as i32;
                let mut y0 = b.round().clamp(-4096.0, 4096.0) as i32;
                let x1 = c.round().clamp(-4096.0, 4096.0) as i32;
                let y1 = d.round().clamp(-4096.0, 4096.0) as i32;
                let dx = (x1 - x0).abs();
                let sx = if x0 < x1 { 1 } else { -1 };
                let dy = -(y1 - y0).abs();
                let sy = if y0 < y1 { 1 } else { -1 };
                let mut err = dx + dy;
                for _ in 0..8192 {
                    blend_rgba_pixel(rgba, cw, ch, x0, y0, col);
                    if x0 == x1 && y0 == y1 {
                        break;
                    }
                    let e2 = 2 * err;
                    if e2 >= dy {
                        err += dy;
                        x0 += sx;
                    }
                    if e2 <= dx {
                        err += dx;
                        y0 += sy;
                    }
                }
            }
            "fillCircle" if a.is_finite() && b.is_finite() && c.is_finite() => {
                let r = c.abs().min(MAX_CANVAS_DIM as f64);
                let x0 = ((a - r).floor() as i32).max(0);
                let y0 = ((b - r).floor() as i32).max(0);
                let x1 = ((a + r).ceil() as i32).min(cw as i32);
                let y1 = ((b + r).ceil() as i32).min(ch as i32);
                let r2 = r * r;
                for py in y0..y1 {
                    let dy = (py as f64 + 0.5) - b;
                    for px in x0..x1 {
                        let dx = (px as f64 + 0.5) - a;
                        if dx * dx + dy * dy <= r2 {
                            blend_rgba_pixel(rgba, cw, ch, px, py, col);
                        }
                    }
                }
            }
            _ => return Ok(JsValue::undefined()),
        }
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn check_or_prompt_capture(ctx: &mut Context, kind: CapturePromptKind) -> JsResult<JsValue> {
    with_bridge(ctx, |h| {
        let origin = h.current_url.origin().ascii_serialization();
        let slot = match kind {
            CapturePromptKind::Microphone => &mut h.mic_permission,
            CapturePromptKind::Camera => &mut h.cam_permission,
            CapturePromptKind::Screen => &mut h.screen_permission,
            CapturePromptKind::ClipboardRead => &mut h.clipboard_read_permission,
        };
        if kind == CapturePromptKind::ClipboardRead {
            let active = h
                .user_activation_until
                .map(|until| Instant::now() <= until)
                .unwrap_or(false);
            if !active {
                return Ok(js_string!("denied").into());
            }
        }
        match slot {
            MicPermissionState::Granted(o) if o == &origin => Ok(js_string!("granted").into()),
            MicPermissionState::Denied(o) if o == &origin => Ok(js_string!("denied").into()),
            _ => {
                *slot = MicPermissionState::PromptPending(origin);
                Ok(js_string!("pending").into())
            }
        }
    })
}

fn native_mic_request(_: &JsValue, _args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    check_or_prompt_capture(ctx, CapturePromptKind::Microphone)
}

fn parse_capture_kind_str(raw: &str) -> CapturePromptKind {
    match raw {
        "cam" | "camera" | "video" => CapturePromptKind::Camera,
        "screen" | "display" => CapturePromptKind::Screen,
        "clipread" | "clipboard" => CapturePromptKind::ClipboardRead,
        _ => CapturePromptKind::Microphone,
    }
}

fn native_clipboard_read(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    with_bridge(ctx, |h| {
        if cap_tok != h.capture_cap_token {
            return Err(JsNativeError::error()
                .with_message("NotAllowedError: Invalid clipboard read token")
                .into());
        }
        let active = h
            .user_activation_until
            .map(|until| Instant::now() <= until)
            .unwrap_or(false);
        if !active {
            return Err(JsNativeError::error()
                .with_message("NotAllowedError: Clipboard read requires active user gesture")
                .into());
        }
        h.user_activation_until = None;
        let origin = h.current_url.origin().ascii_serialization();
        if !matches!(&h.clipboard_read_permission, MicPermissionState::Granted(o) if o == &origin) {
            return Err(JsNativeError::error()
                .with_message("NotAllowedError: Clipboard read permission not granted")
                .into());
        }
        let raw = arboard::Clipboard::new()
            .and_then(|mut cb| cb.get_text())
            .unwrap_or_default();
        let mut clean = String::new();
        for ch in raw.chars().filter(|&c| !c.is_control() || c == '\n' || c == '\t') {
            if clean.len() + ch.len_utf8() > MAX_CLIPBOARD_JS_BYTES {
                break;
            }
            clean.push(ch);
        }
        Ok(js_string!(clean.as_str()).into())
    })
}

fn canvas_dimensions(doc: &Document, node_id: NodeId) -> (usize, usize) {
    let aw = doc
        .get_attribute(node_id, "width")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(300);
    let ah = doc
        .get_attribute(node_id, "height")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(150);
    (aw, ah)
}

fn native_gpu_op(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let op = arg_str(args, 1, ctx)?;
    let a = args.get_or_undefined(2).to_number(ctx).unwrap_or(0.0) as f32;
    let b = args.get_or_undefined(3).to_number(ctx).unwrap_or(0.0) as f32;
    let c = args.get_or_undefined(4).to_number(ctx).unwrap_or(0.0) as f32;
    let d = args.get_or_undefined(5).to_number(ctx).unwrap_or(0.0) as f32;
    let extra_v = args.get_or_undefined(6);
    let extra_owned = if extra_v.is_null_or_undefined() {
        String::new()
    } else {
        extra_v.to_string(ctx)?.to_std_string_escaped()
    };
    let extra = extra_owned.as_str();
    with_bridge(ctx, |h| {
        if !h.webgpu_states.contains_key(&node_id) && h.webgpu_states.len() >= MAX_CANVAS_COUNT {
            return Err(JsNativeError::error()
                .with_message("RangeError: WebGPU canvas context limit (16) exceeded")
                .into());
        }
        let (cw, ch) = canvas_dimensions(&h.doc, node_id);
        let gpu = h
            .webgpu_states
            .entry(node_id)
            .or_insert_with(|| crate::gpu::WebGpuState::new(cw, ch));
        match op.as_str() {
            "createShaderModule" => {
                let (id, log) = gpu.create_shader_module(extra);
                if log.is_empty() {
                    return Ok(JsValue::new(id));
                }
                return Err(JsNativeError::error().with_message(log).into());
            }
            "createBuffer" => {
                let floats: Vec<f32> = extra
                    .split(',')
                    .take(crate::gpu::MAX_GPU_BUFFER_FLOATS)
                    .filter_map(|s| s.trim().parse::<f32>().ok())
                    .collect();
                return Ok(JsValue::new(gpu.create_buffer(floats)));
            }
            "createPipeline" => {
                let pid = gpu
                    .create_render_pipeline(a as i32, b as i32)
                    .map_err(|e| JsNativeError::error().with_message(e))?;
                return Ok(JsValue::new(pid));
            }
            "submit" => {
                let parts: Vec<f32> = extra
                    .split(',')
                    .take(8)
                    .filter_map(|s| s.trim().parse::<f32>().ok())
                    .collect();
                let clear = [
                    *parts.first().unwrap_or(&0.0),
                    *parts.get(1).unwrap_or(&0.0),
                    *parts.get(2).unwrap_or(&0.0),
                    *parts.get(3).unwrap_or(&1.0),
                ];
                let tint = [
                    *parts.get(4).unwrap_or(&0.5),
                    *parts.get(5).unwrap_or(&0.3),
                    *parts.get(6).unwrap_or(&1.0),
                    *parts.get(7).unwrap_or(&1.0),
                ];
                gpu.execute_pass(clear, a as i32, b as i32, (c.max(0.0)) as usize, tint);
                let _ = d;
                h.canvas_sprites.insert(node_id, Arc::new(gpu.to_sprite()));
                h.dom_dirty = true;
            }
            _ => {}
        }
        Ok(JsValue::undefined())
    })
}

fn native_dyn_import(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let spec = arg_str(args, 0, ctx)?;
    let bundled = with_bridge(ctx, |h| {
        let base = h.current_url.clone();
        let resolved = base
            .join(spec.trim())
            .map_err(|e| JsNativeError::syntax().with_message(format!("Invalid module specifier: {e}")))?;
        if resolved.scheme() == "file" {
            return Err(JsNativeError::error()
                .with_message("SecurityError: dynamic import from file:// disabled")
                .into());
        }
        if matches!(base.scheme(), "http" | "https")
            && is_private_or_loopback_host(resolved.host_str())
            && !is_private_or_loopback_host(base.host_str())
        {
            return Err(JsNativeError::error()
                .with_message("SecurityError: dynamic import blocked by SSRF policy")
                .into());
        }
        let policy = h.policy.clone();
        let same_origin = base.origin() == resolved.origin();
        let mod_jar = if same_origin { h.cookie_jar.clone() } else { CookieJar::new() };
        match fetch_text_subresource(&base, &resolved, &policy, &mod_jar, "module") {
            Ok(Ok(res)) => {
                if res.final_url.origin() != base.origin()
                    && !check_cors(&base.origin(), &res.final_url, res.access_control_allow_origin.as_deref())
                {
                    return Err(JsNativeError::error()
                        .with_message("TypeError: CORS blocked cross-origin module import")
                        .into());
                }
                let mut mod_ctx = ModuleBundleCtx {
                    policy: &policy,
                    jar: &mod_jar,
                    seen: HashSet::new(),
                    total_bytes: res.body.len(),
                    defs: Vec::new(),
                    network_log: &mut h.network_log,
                    blocked: &mut h.blocked_subresources,
                };
                Ok(bundle_module_graph(&res.body, &res.final_url, &mut mod_ctx))
            }
            Ok(Err((u, reason))) => {
                let msg = reason.to_string();
                h.blocked_subresources.push((u, reason));
                Err(JsNativeError::error().with_message(msg).into())
            }
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })?;
    ctx.eval(Source::from_bytes(bundled.as_bytes()))
}

fn native_capture_request(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw = arg_str(args, 0, ctx).unwrap_or_else(|_| "mic".to_string());
    check_or_prompt_capture(ctx, parse_capture_kind_str(&raw))
}

fn native_claim_track(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let kind_raw = arg_str(args, 1, ctx)?;
    let kind = parse_capture_kind_str(&kind_raw);
    with_bridge(ctx, |h| {
        if cap_tok != h.capture_cap_token {
            return Ok(js_string!("").into());
        }
        let origin = h.current_url.origin().ascii_serialization();
        let granted = match kind {
            CapturePromptKind::Microphone => matches!(&h.mic_permission, MicPermissionState::Granted(o) if o == &origin),
            CapturePromptKind::Camera => matches!(&h.cam_permission, MicPermissionState::Granted(o) if o == &origin),
            CapturePromptKind::Screen => matches!(&h.screen_permission, MicPermissionState::Granted(o) if o == &origin),
            CapturePromptKind::ClipboardRead => matches!(&h.clipboard_read_permission, MicPermissionState::Granted(o) if o == &origin),
        };
        if !granted {
            return Ok(js_string!("").into());
        }
        let t_tok = random_hex_token();
        h.rtc_track_tokens.insert(t_tok.clone(), kind);
        Ok(js_string!(t_tok.as_str()).into())
    })
}

fn native_stop_capture(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let kind_raw = arg_str(args, 0, ctx).unwrap_or_default();
    let track_tok = arg_str(args, 1, ctx).unwrap_or_default();
    with_bridge(ctx, |h| {
        if let Some(kind) = h.rtc_track_tokens.remove(&track_tok) {
            let still_has_kind = h.rtc_track_tokens.values().any(|&k| k == kind);
            if !still_has_kind {
                h.rtc_manager.stop_capture_kind(kind);
            }
        } else {
            let kind = parse_capture_kind_str(&kind_raw);
            if h.rtc_track_tokens.is_empty() {
                h.rtc_manager.stop_capture_kind(kind);
            }
        }
        Ok(JsValue::undefined())
    })
}

fn native_cancel_capture(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let kind_raw = arg_str(args, 1, ctx)?;
    let kind = parse_capture_kind_str(&kind_raw);
    with_bridge(ctx, |h| {
        if cap_tok == h.capture_cap_token {
            let slot = match kind {
                CapturePromptKind::Microphone => &mut h.mic_permission,
                CapturePromptKind::Camera => &mut h.cam_permission,
                CapturePromptKind::Screen => &mut h.screen_permission,
                CapturePromptKind::ClipboardRead => &mut h.clipboard_read_permission,
            };
            if matches!(slot, MicPermissionState::PromptPending(_)) {
                *slot = MicPermissionState::Idle;
            }
        }
        Ok(JsValue::undefined())
    })
}

fn native_gm_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let key = arg_str(args, 1, ctx)?;
    let val = arg_str(args, 2, ctx)?;
    let script_id = with_bridge(ctx, |h| {
        let Some(us) = h.gm_cap_tokens.get(&cap_tok) else {
            return Err(JsNativeError::error()
                .with_message("SecurityError: Invalid userscript GM_setValue token")
                .into());
        };
        if !us.has_grant("GM_setValue") {
            return Err(JsNativeError::error()
                .with_message("SecurityError: Userscript lacks @grant GM_setValue")
                .into());
        }
        Ok(us.id.clone())
    })?;
    if let Ok(mut reg) = crate::userscripts::global_userscript_registry().write() {
        let _ = reg.set_gm_value(&script_id, &key, &val);
    }
    Ok(JsValue::undefined())
}

fn native_gm_xhr(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let method = sanitize_fetch_method(&arg_str(args, 1, ctx).unwrap_or_else(|_| "GET".to_string()))
        .map_err(|e| JsNativeError::error().with_message(e))?;
    let target_raw = arg_str(args, 2, ctx)?;
    let (base_url, target_url, policy, jar) = with_bridge(ctx, |h| {
        let Some(us) = h.gm_cap_tokens.get(&cap_tok).cloned() else {
            return Err(JsNativeError::error()
                .with_message("SecurityError: Invalid userscript GM_xmlhttpRequest token")
                .into());
        };
        let target_url = crate::userscripts::validate_gm_xhr_target(&us, &h.policy, &target_raw)
            .map_err(|e| JsNativeError::error().with_message(e))?;
        Ok((h.current_url.clone(), target_url, h.policy.clone(), h.cookie_jar.clone()))
    })?;
    match fetch_text_subresource_with_options(
        &base_url,
        &target_url,
        &policy,
        &jar,
        "xhr",
        &method,
        &[],
        None,
    ) {
        Ok(Ok(res)) => Ok(js_string!(res.body.as_str()).into()),
        Ok(Err((_, reason))) => Err(JsNativeError::error().with_message(reason.to_string()).into()),
        Err(e) => Err(JsNativeError::error().with_message(e).into()),
    }
}

fn require_ext_cap(ctx: &mut Context, cap_tok: &str, needed_perm: Option<&str>) -> JsResult<String> {
    with_bridge(ctx, |h| {
        let Some((ext_id, perms)) = h.ext_cap_tokens.get(cap_tok).cloned() else {
            return Err(JsNativeError::error()
                .with_message("SecurityError: Invalid extension capability token")
                .into());
        };
        if let Some(perm) = needed_perm {
            let ok = perms.iter().any(|p| {
                p == perm
                    || (perm == "declarativeNetRequest"
                        && p == "declarativeNetRequestWithHostAccess")
            });
            if !ok {
                return Err(JsNativeError::error()
                    .with_message(format!("SecurityError: Extension lacks permission {perm}"))
                    .into());
            }
        }
        Ok(ext_id)
    })
}

fn native_ext_storage_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let ext_id = require_ext_cap(ctx, &cap_tok, Some("storage"))?;
    let json = crate::extensions::global_extension_registry()
        .read()
        .map_err(|_| JsNativeError::error().with_message("Extension registry locked"))?
        .get_storage_json(&ext_id)
        .map_err(|e| JsNativeError::error().with_message(e))?;
    Ok(js_string!(json.as_str()).into())
}

fn native_ext_storage_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let key = arg_str(args, 1, ctx)?;
    let val_json = arg_str(args, 2, ctx)?;
    if key.len() > 256 || val_json.len() > crate::extensions::MAX_EXT_STORAGE_BYTES {
        return Err(JsNativeError::range()
            .with_message("Extension storage entry exceeds size limit")
            .into());
    }
    let ext_id = require_ext_cap(ctx, &cap_tok, Some("storage"))?;
    if serde_json::from_str::<serde_json::Value>(&val_json).is_err() {
        return Err(JsNativeError::typ()
            .with_message("Extension storage value must be JSON-serializable")
            .into());
    }
    if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
        reg.set_storage_value(&ext_id, &key, &val_json)
            .map_err(|e| JsNativeError::range().with_message(e))?;
    }
    Ok(JsValue::undefined())
}

fn native_ext_storage_rm(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let raw_keys = arg_str(args, 1, ctx)?;
    if raw_keys.len() > 64 * 1024 {
        return Err(JsNativeError::range()
            .with_message("Extension remove keys payload exceeds 64 KiB cap")
            .into());
    }
    let ext_id = require_ext_cap(ctx, &cap_tok, Some("storage"))?;
    if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
        if raw_keys == "\"*\"" {
            reg.clear_storage(&ext_id)
                .map_err(|e| JsNativeError::error().with_message(e))?;
        } else if let Ok(keys) = serde_json::from_str::<Vec<String>>(&raw_keys) {
            reg.remove_storage_keys(&ext_id, &keys)
                .map_err(|e| JsNativeError::error().with_message(e))?;
        }
    }
    Ok(JsValue::undefined())
}

fn native_ext_send_bg(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let msg_json = arg_str(args, 1, ctx)?;
    if msg_json.len() > 512 * 1024 {
        return Err(JsNativeError::range()
            .with_message("Extension message exceeds 512 KiB cap")
            .into());
    }
    let ext_id = require_ext_cap(ctx, &cap_tok, None)?;
    let snapshot = crate::extensions::global_extension_registry()
        .read()
        .ok()
        .and_then(|reg| {
            let pkg = reg.extensions.iter().find(|e| e.id == ext_id && e.enabled)?.clone();
            let store = reg.storage.get(&ext_id).cloned().unwrap_or_default();
            Some((pkg, store))
        });
    let Some((pkg, store)) = snapshot else {
        return Ok(JsValue::null());
    };
    match crate::extensions::dispatch_extension_bg_message(&pkg, &store, &msg_json) {
        Ok(Some(reply_json)) => Ok(js_string!(reply_json.as_str()).into()),
        Ok(None) => Ok(JsValue::null()),
        Err(e) => Err(JsNativeError::error().with_message(e).into()),
    }
}

fn native_ext_dnr_update(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let cap_tok = arg_str(args, 0, ctx)?;
    let rm_json = arg_str(args, 1, ctx)?;
    let add_json = arg_str(args, 2, ctx)?;
    if rm_json.len() > 64 * 1024 || add_json.len() > 1024 * 1024 {
        return Err(JsNativeError::range()
            .with_message("DNR dynamic rules payload exceeds size cap")
            .into());
    }
    let ext_id = require_ext_cap(ctx, &cap_tok, Some("declarativeNetRequest"))?;
    let rm_ids: Vec<i64> = serde_json::from_str(&rm_json).unwrap_or_default();
    if let Ok(mut reg) = crate::extensions::global_extension_registry().write() {
        reg.update_dynamic_dnr(&ext_id, &rm_ids, &add_json)
            .map_err(|e| JsNativeError::error().with_message(e))?;
    }
    Ok(JsValue::undefined())
}

fn native_rtc_create(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw_ice = arg_str(args, 0, ctx).unwrap_or_default();
    let ice_servers: Vec<String> = serde_json::from_str(&raw_ice).unwrap_or_default();
    with_bridge(ctx, |h| {
        let origin = h.current_url.clone();
        let allow_udp = h.webrtc_udp_allowed
            && crate::doh::get_net_policy().proxy == crate::doh::ProxyMode::Direct;
        match h.rtc_manager.create_peer(&origin, allow_udp, &ice_servers) {
            Ok(id) => Ok(JsValue::new(id)),
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })
}

fn native_rtc_add_track(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let kind = arg_str(args, 1, ctx).unwrap_or_else(|_| "audio".to_string());
    let track_tok = arg_str(args, 2, ctx).unwrap_or_default();
    with_bridge(ctx, |h| {
        let origin = h.current_url.origin().ascii_serialization();
        let token_kind = h.rtc_track_tokens.get(&track_tok).copied();
        if kind.eq_ignore_ascii_case("audio") {
            let mic_granted =
                matches!(&h.mic_permission, MicPermissionState::Granted(o) if o == &origin);
            if !mic_granted || token_kind != Some(CapturePromptKind::Microphone) {
                return Err(JsNativeError::error()
                    .with_message("NotAllowedError: Microphone permission required before addTrack(audio)")
                    .into());
            }
            match h.rtc_manager.enable_audio_track(peer_id) {
                Ok(()) => Ok(JsValue::new(true)),
                Err(e) => Err(JsNativeError::error().with_message(e).into()),
            }
        } else if kind.eq_ignore_ascii_case("video") {
            let source = match token_kind {
                Some(CapturePromptKind::Camera)
                    if matches!(&h.cam_permission, MicPermissionState::Granted(o) if o == &origin) =>
                {
                    CapturePromptKind::Camera
                }
                Some(CapturePromptKind::Screen)
                    if matches!(&h.screen_permission, MicPermissionState::Granted(o) if o == &origin) =>
                {
                    CapturePromptKind::Screen
                }
                _ => {
                    return Err(JsNativeError::error()
                        .with_message("NotAllowedError: Camera or screen share permission token required before addTrack(video)")
                        .into());
                }
            };
            match h.rtc_manager.enable_video_track(peer_id, source) {
                Ok(()) => Ok(JsValue::new(true)),
                Err(e) => Err(JsNativeError::error().with_message(e).into()),
            }
        } else {
            Ok(JsValue::new(false))
        }
    })
}

fn native_rtc_bind_video(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let peer_id = args.get_or_undefined(1).to_i32(ctx)?;
    with_bridge(ctx, |h| {
        if peer_id > 0 {
            h.rtc_video_nodes.insert(peer_id, node_id);
        }
        Ok(JsValue::undefined())
    })
}

fn native_rtc_create_dc(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let label = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| match h.rtc_manager.create_data_channel(peer_id, &label) {
        Ok(cid) => Ok(JsValue::new(cid)),
        Err(e) => Err(JsNativeError::error().with_message(e).into()),
    })
}

fn native_rtc_create_offer(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    with_bridge(ctx, |h| match h.rtc_manager.create_offer_sdp(peer_id) {
        Ok(sdp) => Ok(js_string!(sdp.as_str()).into()),
        Err(e) => Err(JsNativeError::error().with_message(e).into()),
    })
}

fn native_rtc_accept_offer(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let sdp = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        let origin = h.current_url.clone();
        match h.rtc_manager.accept_remote_offer_and_answer(peer_id, &origin, &sdp) {
            Ok(ans) => Ok(js_string!(ans.as_str()).into()),
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })
}

fn native_rtc_accept_answer(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let sdp = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        let origin = h.current_url.clone();
        match h.rtc_manager.accept_remote_answer(peer_id, &origin, &sdp) {
            Ok(()) => Ok(JsValue::undefined()),
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })
}

fn native_rtc_add_ice(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let cand = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        let origin = h.current_url.clone();
        match h.rtc_manager.add_remote_ice_candidate(peer_id, &origin, &cand) {
            Ok(()) => Ok(JsValue::undefined()),
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })
}

fn native_rtc_dc_send(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    let channel_id = args.get_or_undefined(1).to_i32(ctx)?;
    let data = arg_str(args, 2, ctx)?;
    with_bridge(ctx, |h| {
        match h.rtc_manager.send_channel_text(peer_id, channel_id, &data) {
            Ok(()) => Ok(JsValue::undefined()),
            Err(e) => Err(JsNativeError::error().with_message(e).into()),
        }
    })
}

fn native_rtc_close(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let peer_id = args.get_or_undefined(0).to_i32(ctx)?;
    with_bridge(ctx, |h| {
        h.rtc_manager.close_peer(peer_id);
        h.rtc_video_nodes.remove(&peer_id);
        Ok(JsValue::undefined())
    })
}

fn native_gl_op(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let op = arg_str(args, 1, ctx)?;
    let a = args.get_or_undefined(2).to_number(ctx).unwrap_or(0.0) as f32;
    let b = args.get_or_undefined(3).to_number(ctx).unwrap_or(0.0) as f32;
    let c = args.get_or_undefined(4).to_number(ctx).unwrap_or(0.0) as f32;
    let d = args.get_or_undefined(5).to_number(ctx).unwrap_or(0.0) as f32;
    let extra = arg_str(args, 6, ctx).unwrap_or_default();
    with_bridge(ctx, |h| {
        if !h.webgl_states.contains_key(&node_id) {
            if h.webgl_states.len() >= MAX_CANVAS_COUNT {
                return Ok(JsValue::undefined());
            }
            let (aw, ah) = canvas_dimensions(&h.doc, node_id);
            h.webgl_states
                .insert(node_id, WebGlContextState::new(aw, ah));
        }
        let gl = h.webgl_states.get_mut(&node_id).unwrap();
        match op.as_str() {
            "clearColor" => {
                gl.set_clear_color(a, b, c, d);
                return Ok(JsValue::undefined());
            }
            "clear" => {
                gl.clear();
            }
            "createBuffer" => {
                let id = gl.create_buffer();
                return Ok(JsValue::new(id));
            }
            "bindBuffer" => {
                gl.bound_buffer = if a as i32 > 0 { Some(a as i32) } else { None };
                return Ok(JsValue::undefined());
            }
            "bufferData" => {
                let floats: Vec<f32> = extra
                    .split(',')
                    .take(crate::gpu::MAX_GL_VERTICES * 6)
                    .filter_map(|s| s.trim().parse::<f32>().ok())
                    .collect();
                gl.upload_bound_data(floats);
                return Ok(JsValue::undefined());
            }
            "stride" => {
                gl.stride_floats = (a as usize).clamp(2, 6);
                return Ok(JsValue::undefined());
            }
            "uniform4f" => {
                gl.set_uniform_color(a, b, c, d);
                return Ok(JsValue::undefined());
            }
            "uniformMatrix4fv" => {
                let floats: Vec<f32> = extra
                    .split(',')
                    .take(16)
                    .filter_map(|s| s.trim().parse::<f32>().ok())
                    .collect();
                gl.set_uniform_mat4(&floats);
                return Ok(JsValue::undefined());
            }
            "enable" => {
                if (a as i32) == 2929 {
                    gl.depth_test = true;
                }
                return Ok(JsValue::undefined());
            }
            "createShader" => {
                let id = gl.create_shader(a as i32);
                return Ok(JsValue::new(id));
            }
            "shaderSource" => {
                gl.shader_source(a as i32, extra);
                return Ok(JsValue::undefined());
            }
            "compileShader" => {
                let ok = gl.compile_shader(a as i32);
                return Ok(JsValue::new(ok));
            }
            "getShaderParameter" => {
                let ok = gl
                    .shaders
                    .get(&(a as i32))
                    .is_some_and(|s| s.compiled_wgsl.is_some());
                return Ok(JsValue::new(ok));
            }
            "getShaderInfoLog" => {
                let log = gl.shader_info_log(a as i32).to_string();
                return Ok(js_string!(log.as_str()).into());
            }
            "createProgram" => {
                let id = gl.create_program();
                return Ok(JsValue::new(id));
            }
            "attachShader" => {
                gl.attach_shader(a as i32, b as i32);
                return Ok(JsValue::undefined());
            }
            "linkProgram" => {
                let ok = gl.link_program(a as i32);
                return Ok(JsValue::new(ok));
            }
            "getProgramParameter" => {
                let ok = gl.programs.get(&(a as i32)).is_some_and(|p| p.linked);
                return Ok(JsValue::new(ok));
            }
            "getProgramInfoLog" => {
                let log = gl.program_info_log(a as i32).to_string();
                return Ok(js_string!(log.as_str()).into());
            }
            "useProgram" => {
                let pid = a as i32;
                gl.active_program = if pid > 0 { Some(pid) } else { None };
                return Ok(JsValue::undefined());
            }
            "createTexture" => {
                let tid = gl.create_texture();
                return Ok(JsValue::new(tid));
            }
            "texImage2D" => {
                let tid = a as i32;
                let src_flag = extra.trim();
                let cur_origin = h.current_url.origin().ascii_serialization();
                let is_tainted = src_flag == "tainted"
                    || (!src_flag.is_empty() && (cur_origin == "null" || src_flag != cur_origin));
                let stub = RgbaSprite {
                    width: 1,
                    height: 1,
                    rgba: vec![255, 255, 255, 255],
                };
                if let Some(gl_mut) = h.webgl_states.get_mut(&node_id) {
                    gl_mut.upload_texture(tid, &stub, is_tainted);
                }
                return Ok(JsValue::undefined());
            }
            "isOriginClean" => {
                return Ok(JsValue::new(gl.origin_clean));
            }
            "drawArrays" => {
                gl.draw_arrays(a as i32, (b.max(0.0)) as usize, (c.max(0.0)) as usize);
            }
            _ => return Ok(JsValue::undefined()),
        }
        let sprite = Arc::new(gl.to_sprite());
        h.canvas_sprites.insert(node_id, sprite);
        h.dom_dirty = true;
        Ok(JsValue::undefined())
    })
}

fn native_file_info(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::null());
    };
    with_bridge(ctx, |h| {
        let Some((name, fake_path, bytes)) = h.uploaded_files.get(&node_id) else {
            return Ok(JsValue::null());
        };
        let json = serde_json::json!({
            "name": name,
            "fakePath": fake_path,
            "size": bytes.len(),
        })
        .to_string();
        Ok(js_string!(json.as_str()).into())
    })
}

fn native_file_text(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(node_id) = arg_node_id(args, 0, ctx)? else {
        return Ok(js_string!("").into());
    };
    with_bridge(ctx, |h| {
        let txt = h
            .uploaded_files
            .get(&node_id)
            .map(|(_, _, b)| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        Ok(js_string!(txt.as_str()).into())
    })
}

const MAX_MODULE_COUNT: usize = 128;
const MAX_MODULE_DEPTH: usize = 32;
const MAX_MODULE_TOTAL_BYTES: usize = 16 * 1024 * 1024;

struct ModuleBundleCtx<'a> {
    policy: &'a ShieldPolicy,
    jar: &'a CookieJar,
    seen: HashSet<String>,
    total_bytes: usize,
    defs: Vec<String>,
    network_log: &'a mut Vec<NetworkEntry>,
    blocked: &'a mut Vec<(Url, BlockReason)>,
}

fn bundle_module_graph(entry_source: &str, entry_url: &Url, mctx: &mut ModuleBundleCtx<'_>) -> String {
    let entry_id = entry_url.as_str().to_string();
    mctx.seen.insert(entry_id.clone());
    compile_module_recursive(&entry_id, entry_source, entry_url, mctx, 0);
    let mut defs_js = String::new();
    for d in &mctx.defs {
        defs_js.push_str(d);
        defs_js.push('\n');
    }
    let entry_json = serde_json::to_string(&entry_id).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(function(){{
  var __mods = Object.create(null);
  var __fns = Object.create(null);
  function __def(id, fn) {{ if (!__fns[id]) __fns[id] = fn; }}
  function __req(id) {{
    if (String(id).indexOf('__NIH_ERR__:') === 0) throw new Error(String(id).slice(12));
    if (__mods[id]) return __mods[id].exports;
    var m = {{ exports: {{}} }};
    __mods[id] = m;
    if (__fns[id]) __fns[id](m, m.exports, __req, {{ url: id }});
    return m.exports;
  }}
  {defs_js}
  return __req({entry_json});
}})();"#
    )
}

fn is_valid_js_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || first == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn resolve_and_fetch_module(spec: &str, base_url: &Url, mctx: &mut ModuleBundleCtx<'_>, depth: usize) -> Result<String, String> {
    if depth >= MAX_MODULE_DEPTH || mctx.seen.len() >= MAX_MODULE_COUNT {
        return Err("RangeError: Module graph depth or count cap exceeded".to_string());
    }
    let resolved = base_url.join(spec).map_err(|e| format!("SyntaxError: Invalid import URL: {e}"))?;
    if resolved.scheme() == "file" {
        return Err("SecurityError: module import from file:// disabled".to_string());
    }
    let key = resolved.as_str().to_string();
    if mctx.seen.insert(key.clone()) {
        let same_origin = base_url.origin() == resolved.origin();
        let empty_jar = CookieJar::new();
        let jar = if same_origin { mctx.jar } else { &empty_jar };
        match fetch_text_subresource(base_url, &resolved, mctx.policy, jar, "module") {
            Ok(Ok(res)) => {
                if res.final_url.origin() != base_url.origin()
                    && !check_cors(&base_url.origin(), &res.final_url, res.access_control_allow_origin.as_deref())
                {
                    return Err("TypeError: CORS blocked cross-origin module".to_string());
                }
                if mctx.network_log.len() < 256 {
                    mctx.network_log.push(NetworkEntry {
                        kind: "JS ",
                        status: res.status.to_string(),
                        blocked: false,
                        url: key.clone(),
                    });
                }
                if mctx.total_bytes.saturating_add(res.body.len()) > MAX_MODULE_TOTAL_BYTES {
                    return Err("RangeError: Module bundle exceeds 16 MiB cap".to_string());
                }
                mctx.total_bytes += res.body.len();
                let final_id = res.final_url.as_str().to_string();
                compile_module_recursive(&key, &res.body, &res.final_url, mctx, depth + 1);
                if final_id != key && mctx.seen.insert(final_id.clone()) {
                    let k_json = serde_json::to_string(&key).unwrap_or_else(|_| "\"\"".to_string());
                    let f_json = serde_json::to_string(&final_id).unwrap_or_else(|_| "\"\"".to_string());
                    mctx.defs.push(format!(
                        "__def({f_json}, function(m, e, req) {{ Object.assign(e, req({k_json})); }});"
                    ));
                }
            }
            Ok(Err((bu, reason))) => {
                let msg = reason.to_string();
                if mctx.network_log.len() < 256 {
                    mctx.network_log.push(NetworkEntry {
                        kind: "JS ",
                        status: "BLOCKED".to_string(),
                        blocked: true,
                        url: bu.as_str().to_string(),
                    });
                }
                if mctx.blocked.len() < 256 {
                    mctx.blocked.push((bu, reason));
                }
                return Err(format!("SecurityError: {msg}"));
            }
            Err(e) => return Err(format!("TypeError: {e}")),
        }
    }
    Ok(key)
}

fn coalesce_esm_lines(source: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut acc = String::new();
    let mut in_multiline_esm = false;
    for raw in source.lines() {
        let trimmed = raw.trim_start();
        if !in_multiline_esm
            && (trimmed.starts_with("import {") || trimmed.starts_with("export {"))
            && !raw.contains(" from ")
            && !raw.contains('}')
        {
            acc = raw.to_string();
            in_multiline_esm = true;
            continue;
        }
        if in_multiline_esm {
            acc.push(' ');
            acc.push_str(raw.trim());
            if raw.contains(" from ") || (raw.contains('}') && !raw.contains(" from ")) {
                lines.push(std::mem::take(&mut acc));
                in_multiline_esm = false;
            }
            continue;
        }
        lines.push(raw.to_string());
    }
    if !acc.is_empty() {
        lines.push(acc);
    }
    lines
}

fn compile_module_recursive(
    mod_id: &str,
    source: &str,
    base_url: &Url,
    mctx: &mut ModuleBundleCtx<'_>,
    depth: usize,
) {
    let mut body = String::with_capacity(source.len() + 64);
    let mut tmp_idx = 0usize;
    for raw_line in coalesce_esm_lines(source) {
        let line = if raw_line.contains("import.meta.url") {
            raw_line.replace("import.meta.url", "__meta.url")
        } else {
            raw_line
        };
        let trimmed = line.trim_start();
        if let Some(after_import) = trimmed.strip_prefix("import ") {
            if let Some(spec) = extract_import_specifier(trimmed) {
                let dep_id = match resolve_and_fetch_module(&spec, base_url, mctx, depth) {
                    Ok(k) => k,
                    Err(e) => format!("__NIH_ERR__:{e}"),
                };
                let dep_json = serde_json::to_string(&dep_id).unwrap_or_else(|_| "\"\"".to_string());
                let clause = after_import.split(" from ").next().unwrap_or("").trim();
                if clause.is_empty() || trimmed.starts_with("import '") || trimmed.starts_with("import \"") {
                    body.push_str(&format!("__req({dep_json});\n"));
                } else if let Some(ns_name) = clause.strip_prefix("* as ") {
                    let ns = ns_name.trim();
                    if is_valid_js_ident(ns) {
                        body.push_str(&format!("var {ns} = __req({dep_json});\n"));
                    }
                } else if clause.starts_with('{') {
                    let inner = clause.trim_matches(['{', '}']);
                    tmp_idx += 1;
                    body.push_str(&format!("var __m{tmp_idx} = __req({dep_json});\n"));
                    for part in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some((orig, alias)) = part.split_once(" as ") {
                            let (o, a) = (orig.trim(), alias.trim());
                            if is_valid_js_ident(o) && is_valid_js_ident(a) {
                                body.push_str(&format!("var {a} = __m{tmp_idx}.{o};\n"));
                            }
                        } else if is_valid_js_ident(part) {
                            body.push_str(&format!("var {part} = __m{tmp_idx}.{part};\n"));
                        }
                    }
                } else if let Some((def_part, named_part)) = clause.split_once(',') {
                    tmp_idx += 1;
                    body.push_str(&format!("var __m{tmp_idx} = __req({dep_json});\n"));
                    let def_id = def_part.trim();
                    if is_valid_js_ident(def_id) {
                        body.push_str(&format!("var {def_id} = __m{tmp_idx}.default;\n"));
                    }
                    let inner = named_part.trim().trim_matches(['{', '}']);
                    for part in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if let Some((orig, alias)) = part.split_once(" as ") {
                            let (o, a) = (orig.trim(), alias.trim());
                            if is_valid_js_ident(o) && is_valid_js_ident(a) {
                                body.push_str(&format!("var {a} = __m{tmp_idx}.{o};\n"));
                            }
                        } else if is_valid_js_ident(part) {
                            body.push_str(&format!("var {part} = __m{tmp_idx}.{part};\n"));
                        }
                    }
                } else if is_valid_js_ident(clause) {
                    body.push_str(&format!("var {clause} = __req({dep_json}).default;\n"));
                }
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("export default ") {
            body.push_str("exports.default = ");
            body.push_str(rest);
            body.push('\n');
        } else if let Some(rest) = trimmed.strip_prefix("export * from ") {
            if let Some(spec) = extract_quoted_string(rest) {
                let dep_id = match resolve_and_fetch_module(&spec, base_url, mctx, depth) {
                    Ok(k) => k,
                    Err(e) => format!("__NIH_ERR__:{e}"),
                };
                let dep_json = serde_json::to_string(&dep_id).unwrap_or_else(|_| "\"\"".to_string());
                body.push_str(&format!("Object.assign(exports, __req({dep_json}));\n"));
            }
        } else if let Some(after_export) = trimmed.strip_prefix("export {") {
            if let Some(spec) = extract_import_specifier(trimmed) {
                let dep_id = match resolve_and_fetch_module(&spec, base_url, mctx, depth) {
                    Ok(k) => k,
                    Err(e) => format!("__NIH_ERR__:{e}"),
                };
                let dep_json = serde_json::to_string(&dep_id).unwrap_or_else(|_| "\"\"".to_string());
                let inner = after_export.split('}').next().unwrap_or("");
                tmp_idx += 1;
                body.push_str(&format!("var __re{tmp_idx} = __req({dep_json});\n"));
                for part in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some((orig, alias)) = part.split_once(" as ") {
                        let (o, a) = (orig.trim(), alias.trim());
                        if is_valid_js_ident(o) && is_valid_js_ident(a) {
                            body.push_str(&format!("exports.{a} = __re{tmp_idx}.{o};\n"));
                        }
                    } else if is_valid_js_ident(part) {
                        body.push_str(&format!("exports.{part} = __re{tmp_idx}.{part};\n"));
                    }
                }
            } else {
                let inner = trimmed.trim_start_matches("export {").trim_end_matches(['}', ';', ' ']);
                for part in inner.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if let Some((orig, alias)) = part.split_once(" as ") {
                        let (o, a) = (orig.trim(), alias.trim());
                        if is_valid_js_ident(o) && is_valid_js_ident(a) {
                            body.push_str(&format!("exports.{a} = {o};\n"));
                        }
                    } else if is_valid_js_ident(part) {
                        body.push_str(&format!("exports.{part} = {part};\n"));
                    }
                }
            }
        } else if let Some(rest) = trimmed.strip_prefix("export ") {
            body.push_str(rest);
            body.push('\n');
            if let Some(sym) = extract_exported_decl_name(rest).filter(|s| is_valid_js_ident(s)) {
                body.push_str(&format!("exports.{sym} = {sym};\n"));
            }
        } else {
            body.push_str(&line);
            body.push('\n');
        }
    }
    let id_json = serde_json::to_string(mod_id).unwrap_or_else(|_| "\"\"".to_string());
    mctx.defs.push(format!(
        "__def({id_json}, function(module, exports, __req, __meta) {{\n{body}\n}});"
    ));
}

fn extract_quoted_string(s: &str) -> Option<String> {
    let trim = s.trim();
    let q = trim.chars().next()?;
    if q != '\'' && q != '"' {
        return None;
    }
    let rest = &trim[1..];
    let end = rest.find(q)?;
    Some(rest[..end].to_string())
}

fn extract_exported_decl_name(rest: &str) -> Option<&str> {
    for kw in ["const ", "let ", "var ", "function ", "class "] {
        if let Some(after) = rest.strip_prefix(kw) {
            return after
                .split(['=', '(', '{', ';', ':', ' '])
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty());
        }
    }
    None
}

fn extract_import_specifier(line: &str) -> Option<String> {
    if let Some((_, after_from)) = line.split_once(" from ") {
        return extract_quoted_string(after_from);
    }
    if let Some(after_imp) = line.strip_prefix("import ") {
        return extract_quoted_string(after_imp);
    }
    None
}

fn native_wasm_instantiate(
    _: &JsValue,
    args: &[JsValue],
    ctx: &mut Context,
) -> JsResult<JsValue> {
    let arr_obj = args
        .get_or_undefined(0)
        .as_object()
        .ok_or_else(|| JsNativeError::typ().with_message("Expected byte array for WebAssembly"))?;
    let len = arr_obj
        .get(js_string!("length"), ctx)?
        .to_u32(ctx)? as usize;
    if len == 0 || len > MAX_WASM_BYTES {
        return Err(JsNativeError::range()
            .with_message("WebAssembly module size out of bounds (1..4 MiB)")
            .into());
    }
    let mut bytes = Vec::with_capacity(len);
    for i in 0..len {
        let b = arr_obj.get(i as u32, ctx)?.to_i32(ctx)?;
        bytes.push((b & 0xFF) as u8);
    }

    let mut cfg = Config::default();
    cfg.consume_fuel(true);
    let engine = Engine::new(&cfg);
    let module = Module::new(&engine, &bytes[..])
        .map_err(|e| JsNativeError::error().with_message(format!("WASM compile error: {e}")))?;
    let limits = StoreLimitsBuilder::new()
        .memory_size(16 * 1024 * 1024)
        .table_elements(1024)
        .tables(8)
        .instances(4)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|lim| lim);
    store
        .set_fuel(MAX_WASM_FUEL)
        .map_err(|e| JsNativeError::error().with_message(format!("WASM fuel error: {e}")))?;
    let linker = <Linker<StoreLimits>>::new(&engine);
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .map_err(|e| JsNativeError::error().with_message(format!("WASM start error: {e}")))?;

    let export_names: Vec<JsValue> = instance
        .exports(&store)
        .filter_map(|exp| {
            let name = exp.name().to_string();
            exp.into_func().map(|_| JsValue::from(js_string!(name)))
        })
        .collect();

    let inst_id = with_bridge(ctx, |h| {
        if h.wasm_instances.len() >= 16 {
            return Err(JsNativeError::range()
                .with_message("WASM instance limit (16) reached")
                .into());
        }
        let id = h.wasm_instances.len();
        h.wasm_instances.push(WasmSlot { store, instance });
        Ok(id as i32)
    })?;

    let exports_arr = JsArray::from_iter(export_names, ctx);
    let res = JsArray::from_iter([JsValue::new(inst_id), exports_arr.into()], ctx);
    Ok(res.into())
}

fn native_wasm_call(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let inst_id = args.get_or_undefined(0).to_i32(ctx)? as usize;
    let fn_name = arg_str(args, 1, ctx)?;
    let args_obj = args
        .get_or_undefined(2)
        .as_object()
        .ok_or_else(|| JsNativeError::typ().with_message("Expected argument array"))?;
    let arg_len = args_obj.get(js_string!("length"), ctx)?.to_u32(ctx)? as usize;
    let mut raw_nums = Vec::with_capacity(arg_len.min(32));
    for i in 0..arg_len.min(32) {
        raw_nums.push(args_obj.get(i as u32, ctx)?.to_number(ctx)?);
    }

    with_bridge(ctx, |h| {
        let slot = h
            .wasm_instances
            .get_mut(inst_id)
            .ok_or_else(|| JsNativeError::error().with_message("Invalid WASM instance"))?;
        let func = slot
            .instance
            .get_func(&slot.store, &fn_name)
            .ok_or_else(|| JsNativeError::error().with_message("WASM export not found"))?;
        let ty = func.ty(&slot.store);
        let mut wasm_params = Vec::with_capacity(ty.params().len());
        for (idx, pty) in ty.params().iter().enumerate() {
            let num = raw_nums.get(idx).copied().unwrap_or(0.0);
            wasm_params.push(match pty {
                ValType::I32 => Val::I32(num as i32),
                ValType::I64 => Val::I64(num as i64),
                ValType::F32 => Val::F32((num as f32).into()),
                ValType::F64 => Val::F64(num.into()),
                _ => {
                    return Err(JsNativeError::typ()
                        .with_message("Unsupported WASM param type")
                        .into())
                }
            });
        }
        let mut wasm_results = vec![Val::I32(0); ty.results().len()];
        let _ = slot.store.set_fuel(MAX_WASM_FUEL);
        func.call(&mut slot.store, &wasm_params, &mut wasm_results)
            .map_err(|e| JsNativeError::error().with_message(format!("WASM trap: {e}")))?;

        Ok(match wasm_results.first() {
            Some(Val::I32(v)) => JsValue::new(*v),
            Some(Val::I64(v)) => JsValue::new(*v as f64),
            Some(Val::F32(v)) => JsValue::new(f32::from(*v) as f64),
            Some(Val::F64(v)) => JsValue::new(f64::from(*v)),
            _ => JsValue::undefined(),
        })
    })
}

fn build_nav_bootstrap_js(current_url: &Url) -> String {
    let url_json = serde_json::to_string(current_url.as_str()).unwrap_or_else(|_| "\"\"".to_string());
    BOOTSTRAP_JS_NAV.replace("__NIHILITY_INIT_URL__", &url_json)
}

const BOOTSTRAP_JS_ENCODING: &str = r##"
(function() {
  function fmtArgs(a) {
    return Array.prototype.map.call(a, function(x) {
      return (x && typeof x === 'object') ? JSON.stringify(x) : String(x);
    }).join(' ');
  }
  globalThis.console = {
    log: function() { __nih_log(0, fmtArgs(arguments)); },
    info: function() { __nih_log(0, fmtArgs(arguments)); },
    debug: function() { __nih_log(0, fmtArgs(arguments)); },
    warn: function() { __nih_log(1, fmtArgs(arguments)); },
    error: function() { __nih_log(2, fmtArgs(arguments)); }
  };

  var __B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  function __b64FromBytes(arr) {
    var out = '', i = 0;
    while (i < arr.length) {
      var a = arr[i++] & 0xff;
      var hasB = i < arr.length, b = hasB ? (arr[i++] & 0xff) : 0;
      var hasC = i < arr.length, c = hasC ? (arr[i++] & 0xff) : 0;
      var n = (a << 16) | (b << 8) | c;
      out += __B64[(n >> 18) & 63] + __B64[(n >> 12) & 63] +
             (hasB ? __B64[(n >> 6) & 63] : '=') + (hasC ? __B64[n & 63] : '=');
    }
    return out;
  }
  globalThis.__b64FromBytes = __b64FromBytes;
  globalThis.btoa = function(str) {
    var s = String(str), bytes = [];
    for (var i = 0; i < s.length; i++) {
      var code = s.charCodeAt(i);
      if (code > 0xff) throw new Error('InvalidCharacterError: btoa out of Latin1 range');
      bytes.push(code);
    }
    return __b64FromBytes(bytes);
  };
  globalThis.atob = function(str) {
    var s = String(str).replace(/[\s=]+$/g, ''), out = '', i = 0;
    while (i < s.length) {
      var c1 = __B64.indexOf(s[i++]), c2 = __B64.indexOf(s[i++]);
      var c3 = i < s.length ? __B64.indexOf(s[i++]) : -1;
      var c4 = i < s.length ? __B64.indexOf(s[i++]) : -1;
      if (c1 < 0 || c2 < 0) break;
      out += String.fromCharCode((c1 << 2) | (c2 >> 4));
      if (c3 >= 0) out += String.fromCharCode(((c2 & 15) << 4) | (c3 >> 2));
      if (c4 >= 0) out += String.fromCharCode(((c3 & 3) << 6) | c4);
    }
    return out;
  };

  globalThis.TextEncoder = function() {
    this.encoding = 'utf-8';
    this.encode = function(str) {
      var s = String(str || ''), bytes = [];
      for (var i = 0; i < s.length; i++) {
        var code = s.charCodeAt(i);
        if (code < 0x80) bytes.push(code);
        else if (code < 0x800) bytes.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
        else if (code >= 0xd800 && code <= 0xdbff && i + 1 < s.length) {
          var next = s.charCodeAt(++i);
          var cp = 0x10000 + (((code - 0xd800) << 10) | (next - 0xdc00));
          bytes.push(0xf0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3f), 0x80 | ((cp >> 6) & 0x3f), 0x80 | (cp & 0x3f));
        } else {
          bytes.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
        }
      }
      return new Uint8Array(bytes);
    };
  };
  globalThis.TextDecoder = function() {
    this.encoding = 'utf-8';
    this.decode = function(buf) {
      if (!buf) return '';
      var arr = new Uint8Array(buf.buffer || buf);
      var out = '';
      for (var i = 0; i < arr.length;) {
        var b0 = arr[i++];
        if (b0 < 0x80) out += String.fromCharCode(b0);
        else if ((b0 & 0xe0) === 0xc0 && i < arr.length) {
          out += String.fromCharCode(((b0 & 0x1f) << 6) | (arr[i++] & 0x3f));
        } else if ((b0 & 0xf0) === 0xe0 && i + 1 < arr.length) {
          out += String.fromCharCode(((b0 & 0x0f) << 12) | ((arr[i++] & 0x3f) << 6) | (arr[i++] & 0x3f));
        } else if ((b0 & 0xf8) === 0xf0 && i + 2 < arr.length) {
          var cp = ((b0 & 0x07) << 18) | ((arr[i++] & 0x3f) << 12) | ((arr[i++] & 0x3f) << 6) | (arr[i++] & 0x3f);
          cp -= 0x10000;
          out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
        } else {
          out += '\ufffd';
        }
      }
      return out;
    };
  };

  globalThis.queueMicrotask = function(fn) {
    if (typeof fn === 'function') Promise.resolve().then(fn);
  };
  globalThis.structuredClone = function(val) {
    return val === undefined ? undefined : JSON.parse(JSON.stringify(val));
  };
  globalThis.Blob = function(parts, opts) {
    var text = Array.isArray(parts) ? parts.map(function(p) { return String(p === undefined ? '' : p); }).join('') : '';
    var bytes = new TextEncoder().encode(text);
    if (bytes.byteLength > 2 * 1024 * 1024) throw new Error('QuotaExceededError: Blob exceeds 2 MiB limit');
    var rawMime = (opts && opts.type) ? String(opts.type).split(';')[0].trim().toLowerCase() : 'application/octet-stream';
    this.type = /^[a-z0-9.+-]+\/[a-z0-9.+-]+$/.test(rawMime) ? rawMime : 'application/octet-stream';
    this.size = bytes.byteLength;
    this.__raw = text;
    this.__bytes = bytes;
    this.text = function() { return Promise.resolve(text); };
  };

  function safeDecodeQ(s) {
    try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (_e) { return s; }
  }
  globalThis.URLSearchParams = function(init) {
    var pairs = [];
    var s = String(init || '');
    if (s.charAt(0) === '?') s = s.slice(1);
    if (s.length > 0) {
      var parts = s.split('&');
      for (var i = 0; i < parts.length; i++) {
        if (!parts[i]) continue;
        var eq = parts[i].indexOf('=');
        if (eq >= 0) pairs.push([safeDecodeQ(parts[i].slice(0, eq)), safeDecodeQ(parts[i].slice(eq + 1))]);
        else pairs.push([safeDecodeQ(parts[i]), '']);
      }
    }
    this.get = function(k) { for (var i = 0; i < pairs.length; i++) if (pairs[i][0] === k) return pairs[i][1]; return null; };
    this.has = function(k) { return this.get(k) !== null; };
    this.append = function(k, v) { pairs.push([String(k), String(v)]); };
    this.set = function(k, v) { this.delete(k); pairs.push([String(k), String(v)]); };
    this.delete = function(k) { pairs = pairs.filter(function(p) { return p[0] !== k; }); };
    this.toString = function() {
      return pairs.map(function(p) { return encodeURIComponent(p[0]) + '=' + encodeURIComponent(p[1]); }).join('&');
    };
  };
  globalThis.URL = function(raw, base) {
    var parts = __nih_parse_url(String(raw), base === undefined ? null : String(base));
    this.href = parts[0];
    this.protocol = parts[1];
    this.host = parts[2];
    this.hostname = parts[3];
    this.port = parts[4];
    this.pathname = parts[5];
    this.search = parts[6];
    this.hash = parts[7];
    this.origin = parts[8];
    this.searchParams = new URLSearchParams(parts[6]);
  };
  var __blobMap = [];
  globalThis.URL.createObjectURL = function(blob) {
    var mime = (blob && blob.type) ? String(blob.type) : 'application/octet-stream';
    var rawBytes = (blob && blob.__bytes) ? blob.__bytes : new TextEncoder().encode(blob && blob.__raw !== undefined ? blob.__raw : '');
    var url = 'data:' + mime + ';base64,' + __b64FromBytes(rawBytes);
    if (__blobMap.length >= 64) __blobMap.shift();
    __blobMap.push(url);
    return url;
  };
  globalThis.URL.revokeObjectURL = function(u) {
    var s = String(u);
    __blobMap = __blobMap.filter(function(item) { return item !== s; });
  };

  globalThis.Event = function(type, init) {
    this.type = String(type);
    this.bubbles = Boolean(init && init.bubbles);
    this.cancelable = Boolean(init && init.cancelable);
    this.defaultPrevented = false;
    this.cancelBubble = false;
    this.preventDefault = function() { if (this.cancelable) this.defaultPrevented = true; };
    this.stopPropagation = function() { this.cancelBubble = true; };
  };
  globalThis.CustomEvent = function(type, init) {
    Event.call(this, type, init);
    this.detail = init ? init.detail : null;
  };

  globalThis.Headers = function(init) {
    var map = {};
    this.append = function(k, v) {
      var lk = String(k).toLowerCase();
      map[lk] = map[lk] ? (map[lk] + ', ' + String(v)) : String(v);
    };
    this.set = function(k, v) { map[String(k).toLowerCase()] = String(v); };
    this.get = function(k) { var v = map[String(k).toLowerCase()]; return v === undefined ? null : v; };
    this.has = function(k) { return Object.prototype.hasOwnProperty.call(map, String(k).toLowerCase()); };
    this.delete = function(k) { delete map[String(k).toLowerCase()]; };
    this.entries = function() {
      return Object.keys(map).map(function(k) { return [k, map[k]]; });
    };
    this.forEach = function(cb) {
      Object.keys(map).forEach(function(k) { cb(map[k], k, this); }, this);
    };
    if (Array.isArray(init)) {
      for (var i = 0; i < init.length; i++) if (init[i] && init[i].length >= 2) this.append(init[i][0], init[i][1]);
    } else if (init && typeof init === 'object') {
      Object.keys(init).forEach(function(k) { this.set(k, init[k]); }, this);
    }
  };

  globalThis.FormData = function() {
    var items = [];
    this.append = function(k, v) { items.push([String(k), String(v)]); };
    this.set = function(k, v) { this.delete(k); items.push([String(k), String(v)]); };
    this.get = function(k) { for (var i = 0; i < items.length; i++) if (items[i][0] === k) return items[i][1]; return null; };
    this.delete = function(k) { items = items.filter(function(p) { return p[0] !== k; }); };
    this.entries = function() { return items.slice(); };
    this.__encode = function() {
      return items.map(function(p) { return encodeURIComponent(p[0]) + '=' + encodeURIComponent(p[1]); }).join('&');
    };
  };

  globalThis.AbortController = function() {
    var ctrl = this;
    this.signal = { aborted: false, reason: undefined, _cbs: [], addEventListener: function(ev, fn) { if (ev === 'abort' && typeof fn === 'function') this._cbs.push(fn); } };
    this.abort = function(reason) {
      if (ctrl.signal.aborted) return;
      ctrl.signal.aborted = true;
      ctrl.signal.reason = reason || new Error('AbortError');
      for (var i = 0; i < ctrl.signal._cbs.length; i++) ctrl.signal._cbs[i]({ type: 'abort' });
    };
  };
})();
"##;

const BOOTSTRAP_JS_DOM: &str = r##"
(function() {
  var __listeners = {};
  var __docListeners = {};
  var __cache = {};
  var __observers = [];
  function __notifyMutations() {
    for (var i = 0; i < __observers.length; i++) {
      try { __observers[i]._cb([{ type: 'childList' }], __observers[i]); } catch (_e) {}
    }
  }
  globalThis.MutationObserver = function(cb) {
    this._cb = typeof cb === 'function' ? cb : function() {};
    this.observe = function() { if (__observers.indexOf(this) < 0 && __observers.length < 32) __observers.push(this); };
    this.disconnect = function() { __observers = __observers.filter(function(o) { return o !== this; }, this); };
    this.takeRecords = function() { return []; };
  };
  globalThis.ResizeObserver = function() {
    this.observe = function() {}; this.unobserve = function() {}; this.disconnect = function() {};
  };
  globalThis.IntersectionObserver = function(cb) {
    var obs = this;
    obs._cb = typeof cb === 'function' ? cb : function() {};
    obs._targets = [];
    obs._last = {};
    function checkOne(el) {
      if (!el || typeof el.getBoundingClientRect !== 'function') return null;
      var r = el.getBoundingClientRect();
      var vp = __nih_viewport();
      var vis = r.width > 0 && r.height > 0 && r.bottom > 0 && r.right > 0 && r.top < vp[1] && r.left < vp[0];
      return {
        target: el,
        boundingClientRect: r,
        intersectionRatio: vis ? 1 : 0,
        isIntersecting: vis,
        time: __nih_perf_now()
      };
    }
    obs._evaluate = function() {
      var entries = [];
      for (var i = 0; i < obs._targets.length; i++) {
        var el = obs._targets[i];
        var ent = checkOne(el);
        if (!ent) continue;
        var key = String(el.__nid);
        if (obs._last[key] !== ent.isIntersecting) {
          obs._last[key] = ent.isIntersecting;
          entries.push(ent);
        }
      }
      if (entries.length > 0) {
        try { obs._cb(entries, obs); } catch (_e) {}
      }
    };
    this.observe = function(el) {
      if (!el || obs._targets.indexOf(el) >= 0 || obs._targets.length >= 64) return;
      obs._targets.push(el);
      var ent = checkOne(el);
      if (ent) {
        obs._last[String(el.__nid)] = ent.isIntersecting;
        try { obs._cb([ent], obs); } catch (_e) {}
      }
    };
    this.unobserve = function(el) {
      obs._targets = obs._targets.filter(function(t) { return t !== el; });
    };
    this.disconnect = function() {
      obs._targets = [];
      __ioObservers = __ioObservers.filter(function(o) { return o !== obs; });
    };
    this.takeRecords = function() { return []; };
    if (__ioObservers.length < 32) __ioObservers.push(obs);
  };
  var __ioObservers = [];
  globalThis.__nih_notify_intersection = function() {
    for (var i = 0; i < __ioObservers.length; i++) __ioObservers[i]._evaluate();
  };

  function __mkCtx2d(id, el) {
    var pathPts = [];
    var arcCircle = null;
    return {
      canvas: el,
      fillStyle: '#000000',
      strokeStyle: '#000000',
      lineWidth: 1,
      globalAlpha: 1,
      font: '16px sans-serif',
      clearRect: function(x, y, w, h) { __nih_canvas_op(id, 'clearRect', x, y, w, h, '', 1); },
      fillRect: function(x, y, w, h) { __nih_canvas_op(id, 'fillRect', x, y, w, h, String(this.fillStyle), Number(this.globalAlpha)); },
      strokeRect: function(x, y, w, h) { __nih_canvas_op(id, 'strokeRect', x, y, w, h, String(this.strokeStyle), Number(this.globalAlpha)); },
      fillText: function(txt, x, y) {
        var w = Math.max(8, String(txt || '').length * 7);
        __nih_canvas_op(id, 'fillRect', x, Number(y) - 10, w, 10, String(this.fillStyle), Number(this.globalAlpha));
      },
      beginPath: function() { pathPts = []; arcCircle = null; },
      moveTo: function(x, y) { pathPts = [[Number(x), Number(y)]]; },
      lineTo: function(x, y) { pathPts.push([Number(x), Number(y)]); },
      closePath: function() { if (pathPts.length > 1) pathPts.push(pathPts[0]); },
      arc: function(x, y, r) { arcCircle = [Number(x), Number(y), Number(r)]; },
      stroke: function() {
        for (var i = 1; i < pathPts.length; i++) {
          __nih_canvas_op(id, 'line', pathPts[i - 1][0], pathPts[i - 1][1], pathPts[i][0], pathPts[i][1], String(this.strokeStyle), Number(this.globalAlpha));
        }
      },
      fill: function() {
        if (arcCircle) __nih_canvas_op(id, 'fillCircle', arcCircle[0], arcCircle[1], arcCircle[2], 0, String(this.fillStyle), Number(this.globalAlpha));
      }
    };
  }

  function wrapEl(id) {
    if (id === null || id === undefined) return null;
    if (__cache[id]) return __cache[id];
    var el = { __nid: id };
    el.style = new Proxy({}, {
      set: function(_t, prop, val) { __nih_set_style(id, String(prop), String(val)); return true; }
    });
    Object.defineProperty(el, 'tagName', { get: function() { return __nih_tag_name(id); } });
    Object.defineProperty(el, 'nodeName', { get: function() { return __nih_tag_name(id); } });
    Object.defineProperty(el, 'id', {
      get: function() { var v = __nih_get_attr(id, 'id'); return v === null ? '' : v; },
      set: function(v) { __nih_set_attr(id, 'id', String(v)); }
    });
    Object.defineProperty(el, 'className', {
      get: function() { var v = __nih_get_attr(id, 'class'); return v === null ? '' : v; },
      set: function(v) { __nih_set_attr(id, 'class', String(v)); }
    });
    Object.defineProperty(el, 'parentElement', { get: function() { return wrapEl(__nih_parent_el(id)); } });
    Object.defineProperty(el, 'parentNode', { get: function() { return wrapEl(__nih_parent_el(id)); } });
    Object.defineProperty(el, 'children', { get: function() { return __nih_children_ids(id).map(wrapEl); } });
    Object.defineProperty(el, 'firstElementChild', { get: function() { var c = __nih_children_ids(id); return c.length ? wrapEl(c[0]) : null; } });
    Object.defineProperty(el, 'nextElementSibling', { get: function() { return wrapEl(__nih_sibling_el(id, true)); } });
    Object.defineProperty(el, 'previousElementSibling', { get: function() { return wrapEl(__nih_sibling_el(id, false)); } });
    el.dataset = new Proxy({}, {
      get: function(_t, k) {
        var attr = 'data-' + String(k).replace(/([A-Z])/g, function(m) { return '-' + m.toLowerCase(); });
        var v = __nih_get_attr(id, attr);
        return v === null ? undefined : v;
      },
      set: function(_t, k, v) {
        var attr = 'data-' + String(k).replace(/([A-Z])/g, function(m) { return '-' + m.toLowerCase(); });
        __nih_set_attr(id, attr, String(v));
        return true;
      }
    });
    Object.defineProperty(el, 'textContent', {
      get: function() { return __nih_get_text(id); },
      set: function(v) { __nih_set_text(id, String(v)); __notifyMutations(); }
    });
    Object.defineProperty(el, 'innerText', {
      get: function() { return __nih_get_text(id); },
      set: function(v) { __nih_set_text(id, String(v)); __notifyMutations(); }
    });
    Object.defineProperty(el, 'innerHTML', {
      get: function() { return __nih_get_html(id); },
      set: function(v) { __nih_set_html(id, String(v)); __notifyMutations(); }
    });
    el.getAttribute = function(k) { return __nih_get_attr(id, String(k)); };
    el.setAttribute = function(k, v) { __nih_set_attr(id, String(k), String(v)); __notifyMutations(); };
    el.removeAttribute = function(k) { __nih_remove_attr(id, String(k)); __notifyMutations(); };
    el.hasAttribute = function(k) { return __nih_get_attr(id, String(k)) !== null; };
    el.appendChild = function(ch) { if (ch && ch.__nid !== undefined) { __nih_append_child(id, ch.__nid); __notifyMutations(); } return ch; };
    el.insertBefore = function(ch, r) { if (ch && ch.__nid !== undefined) { __nih_insert_before(id, ch.__nid, r && r.__nid !== undefined ? r.__nid : null); __notifyMutations(); } return ch; };
    el.replaceChild = function(newC, oldC) { if (newC && oldC && newC.__nid !== undefined && oldC.__nid !== undefined) { __nih_insert_before(id, newC.__nid, oldC.__nid); __nih_remove_child(id, oldC.__nid); __notifyMutations(); } return oldC; };
    el.removeChild = function(ch) { if (ch && ch.__nid !== undefined) { __nih_remove_child(id, ch.__nid); __notifyMutations(); } return ch; };
    el.remove = function() { __nih_remove_child(id, id); __notifyMutations(); };
    el.cloneNode = function(deep) { return wrapEl(__nih_clone_node(id, Boolean(deep))); };
    el.matches = function(sel) { return __nih_query_all(String(sel)).indexOf(id) >= 0; };
    el.closest = function(sel) {
      var cur = el;
      while (cur) { if (cur.matches(sel)) return cur; cur = cur.parentElement; }
      return null;
    };
    el.classList = {
      add: function() { for (var i = 0; i < arguments.length; i++) __nih_class_list(id, 'add', String(arguments[i])); },
      remove: function() { for (var i = 0; i < arguments.length; i++) __nih_class_list(id, 'remove', String(arguments[i])); },
      toggle: function(c) { return __nih_class_list(id, 'toggle', String(c)); },
      contains: function(c) { return __nih_class_list(id, 'contains', String(c)); }
    };
    Object.defineProperty(el, 'files', {
      get: function() {
        var raw = (typeof __nih_file_info === 'function') ? __nih_file_info(id) : null;
        if (!raw) return { length: 0, item: function() { return null; } };
        var meta = JSON.parse(raw);
        var fileObj = {
          name: meta.name,
          size: meta.size,
          type: 'application/octet-stream',
          text: function() { return Promise.resolve(__nih_file_text(id)); },
          arrayBuffer: function() {
            var s = __nih_file_text(id);
            var u8 = new TextEncoder().encode(s);
            return Promise.resolve(u8.buffer);
          }
        };
        return { 0: fileObj, length: 1, item: function(i) { return i === 0 ? fileObj : null; } };
      }
    });
    Object.defineProperty(el, 'value', {
      get: function() {
        if (__nih_tag_name(id) === 'INPUT' && (__nih_get_attr(id, 'type') || '').toLowerCase() === 'file') {
          var raw = (typeof __nih_file_info === 'function') ? __nih_file_info(id) : null;
          if (raw) return JSON.parse(raw).fakePath;
        }
        var v = __nih_get_attr(id, 'value');
        return v === null ? '' : v;
      },
      set: function(v) { __nih_set_attr(id, 'value', String(v)); }
    });
    Object.defineProperty(el, 'checked', {
      get: function() { return __nih_get_attr(id, 'checked') !== null; },
      set: function(v) { __nih_set_checked(id, Boolean(v)); }
    });
    Object.defineProperty(el, 'src', {
      get: function() { var v = __nih_get_attr(id, 'src'); return v === null ? '' : v; },
      set: function(v) {
        var s = String(v);
        var tag = __nih_tag_name(id);
        if (tag === 'AUDIO' || tag === 'VIDEO') {
          if (globalThis.__nih_mse_attach && s.indexOf('blob:nihility-mse:') === 0) { globalThis.__nih_mse_attach(id, s); }
          else { __nih_media_cmd(id, 'load', 0, s); }
        }
        else { __nih_set_attr(id, 'src', s); }
      }
    });
    Object.defineProperty(el, 'srcObject', {
      get: function() { return el.__srcObject || null; },
      set: function(stream) {
        el.__srcObject = stream || null;
        if (stream && typeof stream._peerId === 'number' && typeof __nih_rtc_bind_video === 'function') {
          __nih_rtc_bind_video(id, stream._peerId);
        }
      }
    });
    el.play = function() { __nih_media_cmd(id, 'play', 0, null); return Promise.resolve(); };
    el.pause = function() { __nih_media_cmd(id, 'pause', 0, null); };
    Object.defineProperty(el, 'currentTime', {
      get: function() { var info = __nih_media_info(id); return info ? info[0] : 0; },
      set: function(t) { __nih_media_cmd(id, 'seek', Number(t) || 0, null); }
    });
    Object.defineProperty(el, 'duration', { get: function() { var info = __nih_media_info(id); return info ? info[1] : NaN; } });
    Object.defineProperty(el, 'paused', { get: function() { var info = __nih_media_info(id); return info ? info[2] : true; } });
    Object.defineProperty(el, 'muted', {
      get: function() { var info = __nih_media_info(id); return info ? info[3] : false; },
      set: function(m) { __nih_media_cmd(id, 'muted', m ? 1 : 0, null); }
    });
    Object.defineProperty(el, 'volume', { set: function(v) { var n = Number(v); __nih_media_cmd(id, 'volume', Number.isNaN(n) ? 1 : n, null); } });
    el.canPlayType = function(mime) {
      var m = String(mime || '').toLowerCase();
      if (m.indexOf('av01') >= 0 || m.indexOf('vp9') >= 0 || m.indexOf('vp09') >= 0 || m.indexOf('opus') >= 0 || m.indexOf('webm') >= 0 || m.indexOf('mp4') >= 0 || m.indexOf('mpeg') >= 0 || m.indexOf('ogg') >= 0 || m.indexOf('wav') >= 0 || m.indexOf('flac') >= 0) return 'maybe';
      return '';
    };
    Object.defineProperty(el, 'width', {
      get: function() { return Number(__nih_get_attr(id, 'width')) || 300; },
      set: function(w) { var nw = Number(w) || 300; __nih_set_attr(id, 'width', String(nw)); if (__nih_tag_name(id) === 'CANVAS') __nih_canvas_op(id, 'init', nw, el.height, 0, 0, '', 1); }
    });
    Object.defineProperty(el, 'height', {
      get: function() { return Number(__nih_get_attr(id, 'height')) || 150; },
      set: function(h) { var nh = Number(h) || 150; __nih_set_attr(id, 'height', String(nh)); if (__nih_tag_name(id) === 'CANVAS') __nih_canvas_op(id, 'init', el.width, nh, 0, 0, '', 1); }
    });
    el.getContext = function(kind) {
      var k = String(kind || '').toLowerCase();
      if (k === '2d') {
        if (!el.__ctx2d) el.__ctx2d = __mkCtx2d(id, el);
        return el.__ctx2d;
      }
      if (k === 'webgpu') {
        if (!el.__ctxGpu) {
          el.__ctxGpu = {
            _nid: id,
            _clear: [0, 0, 0, 1],
            configure: function(cfg) { el.__gpuDevice = cfg && cfg.device; },
            getCurrentTexture: function() { return { createView: function() { return { _nid: id }; } }; }
          };
        }
        return el.__ctxGpu;
      }
      if (k === 'webgl' || k === 'webgl2' || k === 'experimental-webgl') {
        if (!el.__ctxGl) {
          el.__ctxGl = {
            ARRAY_BUFFER: 34962,
            STATIC_DRAW: 35044,
            COLOR_BUFFER_BIT: 16384,
            DEPTH_BUFFER_BIT: 256,
            DEPTH_TEST: 2929,
            TRIANGLES: 4,
            TRIANGLE_STRIP: 5,
            POINTS: 0,
            FLOAT: 5126,
            VERTEX_SHADER: 35633,
            FRAGMENT_SHADER: 35632,
            COMPILE_STATUS: 35713,
            LINK_STATUS: 35714,
            TEXTURE_2D: 3553,
            viewport: function() {},
            enable: function(cap) { __nih_gl_op(id, 'enable', Number(cap) || 0, 0, 0, 0, ''); },
            clearColor: function(r, g, b, a) { __nih_gl_op(id, 'clearColor', r, g, b, a, ''); },
            clear: function(mask) { __nih_gl_op(id, 'clear', mask || 16384, 0, 0, 0, ''); },
            createShader: function(t) { return __nih_gl_op(id, 'createShader', Number(t) || 35633, 0, 0, 0, ''); },
            shaderSource: function(sh, src) { __nih_gl_op(id, 'shaderSource', Number(sh) || 0, 0, 0, 0, String(src || '')); },
            compileShader: function(sh) { return __nih_gl_op(id, 'compileShader', Number(sh) || 0, 0, 0, 0, ''); },
            getShaderParameter: function(sh) { return Boolean(__nih_gl_op(id, 'getShaderParameter', Number(sh) || 0, 0, 0, 0, '')); },
            getShaderInfoLog: function(sh) { return String(__nih_gl_op(id, 'getShaderInfoLog', Number(sh) || 0, 0, 0, 0, '') || ''); },
            createProgram: function() { return __nih_gl_op(id, 'createProgram', 0, 0, 0, 0, ''); },
            attachShader: function(p, sh) { __nih_gl_op(id, 'attachShader', Number(p) || 0, Number(sh) || 0, 0, 0, ''); },
            linkProgram: function(p) { return Boolean(__nih_gl_op(id, 'linkProgram', Number(p) || 0, 0, 0, 0, '')); },
            getProgramParameter: function(p) { return Boolean(__nih_gl_op(id, 'getProgramParameter', Number(p) || 0, 0, 0, 0, '')); },
            getProgramInfoLog: function(p) { return String(__nih_gl_op(id, 'getProgramInfoLog', Number(p) || 0, 0, 0, 0, '') || ''); },
            useProgram: function(p) { __nih_gl_op(id, 'useProgram', Number(p) || 0, 0, 0, 0, ''); },
            getAttribLocation: function() { return 0; },
            enableVertexAttribArray: function() {},
            vertexAttribPointer: function(_idx, size) { __nih_gl_op(id, 'stride', Number(size) || 2, 0, 0, 0, ''); },
            getUniformLocation: function(_p, name) { return String(name || 'u_color'); },
            uniform4f: function(_loc, r, g, b, a) { __nih_gl_op(id, 'uniform4f', r, g, b, a, ''); },
            uniform4fv: function(_loc, v) { if (v && v.length >= 4) __nih_gl_op(id, 'uniform4f', v[0], v[1], v[2], v[3], ''); },
            uniformMatrix4fv: function(_loc, _t, v) {
              var arr = Array.prototype.slice.call(v || []);
              __nih_gl_op(id, 'uniformMatrix4fv', 0, 0, 0, 0, arr.join(','));
            },
            createTexture: function() { return __nih_gl_op(id, 'createTexture', 0, 0, 0, 0, ''); },
            bindTexture: function(_t, tex) { el.__glTex = Number(tex) || 0; },
            texImage2D: function() {
              var srcObj = arguments[arguments.length - 1];
              var flag = '';
              try {
                if (srcObj && srcObj.__ctxGl && !__nih_gl_op(srcObj.__nid, 'isOriginClean', 0, 0, 0, 0, '')) {
                  flag = 'tainted';
                } else if (srcObj && typeof srcObj.src === 'string') {
                  flag = new URL(srcObj.src, location.href).origin;
                }
              } catch (_e) { flag = 'tainted'; }
              __nih_gl_op(id, 'texImage2D', el.__glTex || 0, 0, 0, 0, flag);
            },
            createBuffer: function() { return __nih_gl_op(id, 'createBuffer', 0, 0, 0, 0, ''); },
            bindBuffer: function(_t, buf) { __nih_gl_op(id, 'bindBuffer', Number(buf) || 0, 0, 0, 0, ''); },
            bufferData: function(_t, arr) {
              var list = Array.prototype.slice.call(arr || []);
              __nih_gl_op(id, 'bufferData', 0, 0, 0, 0, list.join(','));
            },
            drawArrays: function(mode, first, count) { __nih_gl_op(id, 'drawArrays', mode, first, count, 0, ''); }
          };
        }
        return el.__ctxGl;
      }
      return null;
    };
    el.toDataURL = function() {
      if (el.__ctxGl && !__nih_gl_op(id, 'isOriginClean', 0, 0, 0, 0, '')) {
        throw new Error('SecurityError: tainted WebGL canvas cannot export image data');
      }
      return 'data:image/png;base64,';
    };
    el.getBoundingClientRect = function() {
      var r = __nih_element_rect(id) || [0, 0, 0, 0];
      var x = r[0], y = r[1], w = r[2], h = r[3];
      return { x: x, y: y, left: x, top: y, width: w, height: h, right: x + w, bottom: y + h };
    };
    el.focus = function() {};
    el.blur = function() {};
    el.scrollIntoView = function() {};
    el.dispatchEvent = function(evObj) {
      var name = (evObj && evObj.type) ? String(evObj.type) : String(evObj || '');
      __nih_dispatch(id, name);
      return !(evObj && evObj.defaultPrevented);
    };
    el.addEventListener = function(ev, fn) {
      if (typeof fn !== 'function') return;
      if (!__listeners[id]) __listeners[id] = {};
      if (!__listeners[id][ev]) __listeners[id][ev] = [];
      __listeners[id][ev].push(fn);
    };
    el.removeEventListener = function(ev, fn) {
      if (__listeners[id] && __listeners[id][ev]) {
        __listeners[id][ev] = __listeners[id][ev].filter(function(f) { return f !== fn; });
      }
    };
    __cache[id] = el;
    return el;
  }

  globalThis.Audio = function(src) {
    var a = wrapEl(__nih_create_el('audio'));
    if (a && src !== undefined && src !== null) a.src = String(src);
    return a;
  };

  globalThis.document = {
    readyState: 'complete',
    visibilityState: 'visible',
    hidden: false,
    getElementById: function(s) { return wrapEl(__nih_get_by_id(String(s))); },
    querySelector: function(s) { return wrapEl(__nih_query(String(s))); },
    querySelectorAll: function(s) { return __nih_query_all(String(s)).map(wrapEl); },
    createElement: function(t) { return wrapEl(__nih_create_el(String(t))); },
    createTextNode: function(t) { return wrapEl(__nih_create_text(String(t))); },
    createDocumentFragment: function() { return wrapEl(__nih_create_el('div')); },
    get body() { return wrapEl(__nih_body_id()); },
    get head() { return wrapEl(__nih_head_id()); },
    get documentElement() { return wrapEl(__nih_root_id()); },
    get title() { return __nih_get_title(); },
    set title(v) { __nih_set_title(String(v)); },
    get cookie() { return __nih_cookie_get(); },
    set cookie(v) { __nih_cookie_set(String(v)); },
    addEventListener: function(ev, fn) {
      if (typeof fn !== 'function') return;
      if (!__docListeners[ev]) __docListeners[ev] = [];
      __docListeners[ev].push(fn);
    },
    removeEventListener: function(ev, fn) {
      if (__docListeners[ev]) __docListeners[ev] = __docListeners[ev].filter(function(f) { return f !== fn; });
    }
  };
  globalThis.window = globalThis;
  globalThis.addEventListener = globalThis.document.addEventListener;
  globalThis.removeEventListener = globalThis.document.removeEventListener;
  globalThis.scrollTo = function() {};
  globalThis.getSelection = function() {
    return { toString: function() { return ''; }, removeAllRanges: function() {} };
  };
  globalThis.__nih_dispatch = function(nid, ev) {
    var list = __listeners[nid] && __listeners[nid][ev];
    if (list) for (var i = 0; i < list.length; i++) list[i]({ type: ev, target: wrapEl(nid), preventDefault: function() {}, stopPropagation: function() {} });
  };
  globalThis.__nih_dispatch_doc = function(ev) {
    var list = __docListeners[ev];
    if (list) for (var i = 0; i < list.length; i++) list[i]({ type: ev });
  };
})();
"##;

const BOOTSTRAP_JS_NAV: &str = r##"
(function() {
  var __parserScratch = null;
  function __subtreeMatch(rootEl, pred, firstOnly) {
    var hits = [];
    function walk(node) {
      if (!node || (firstOnly && hits.length > 0)) return;
      if (pred(node)) { hits.push(node); if (firstOnly) return; }
      var ch = node.children || [];
      for (var i = 0; i < ch.length; i++) walk(ch[i]);
    }
    var ch = rootEl ? rootEl.children : [];
    for (var i = 0; i < ch.length; i++) walk(ch[i]);
    return hits;
  }
  function __dpMakeDoc(root) {
    return {
      body: root,
      documentElement: root,
      getElementById: function(targetId) {
        var s = String(targetId);
        return __subtreeMatch(root, function(n) { return n.id === s; }, true)[0] || null;
      },
      querySelector: function(sel) {
        var s = String(sel);
        return __subtreeMatch(root, function(n) { return n.matches(s); }, true)[0] || null;
      },
      querySelectorAll: function(sel) {
        var s = String(sel);
        return __subtreeMatch(root, function(n) { return n.matches(s); }, false);
      }
    };
  }
  function __dpParse(html) {
    if (!__parserScratch) __parserScratch = document.createElement('div');
    var root = __parserScratch;
    if (root) root.innerHTML = String(html || '');
    return __dpMakeDoc(root);
  }
  globalThis.DOMParser = function() {
    this.parseFromString = __dpParse;
  };

  var __locUrl = new URL(__NIHILITY_INIT_URL__);
  globalThis.location = {
    get href() { return __locUrl.href; },
    set href(v) { __locUrl = new URL(__nih_history_state(false, String(v))); },
    get origin() { return __locUrl.origin; },
    get protocol() { return __locUrl.protocol; },
    get host() { return __locUrl.host; },
    get hostname() { return __locUrl.hostname; },
    get port() { return __locUrl.port; },
    get pathname() { return __locUrl.pathname; },
    get search() { return __locUrl.search; },
    get hash() { return __locUrl.hash; },
    assign: function(u) { this.href = u; },
    replace: function(u) { __locUrl = new URL(__nih_history_state(true, String(u))); },
    reload: function() {},
    toString: function() { return __locUrl.href; }
  };
  globalThis.history = {
    state: null,
    pushState: function(s, _t, u) {
      this.state = s === undefined ? null : s;
      if (u !== undefined && u !== null) __locUrl = new URL(__nih_history_state(false, String(u)));
    },
    replaceState: function(s, _t, u) {
      this.state = s === undefined ? null : s;
      if (u !== undefined && u !== null) __locUrl = new URL(__nih_history_state(true, String(u)));
    },
    back: function() {},
    forward: function() {}
  };
})();
"##;

const BOOTSTRAP_JS_BOM: &str = r##"
(function() {
  var __idbStores = {};
  function __idbMkReq(resVal) {
    var r = { onsuccess: null, onerror: null, result: resVal };
    queueMicrotask(function() { if (typeof r.onsuccess === 'function') r.onsuccess({ target: r }); });
    return r;
  }
  function __idbMakeStore(storeMap) {
    return {
      get: function(k) { return __idbMkReq(storeMap[String(k)]); },
      put: function(val, k) {
        var ks = String(k), enc = JSON.stringify(val);
        if (ks.length + (enc ? enc.length : 0) <= 4096 && (Object.prototype.hasOwnProperty.call(storeMap, ks) || Object.keys(storeMap).length < 256)) {
          storeMap[ks] = val;
        }
        return __idbMkReq(k);
      },
      delete: function(k) { delete storeMap[String(k)]; return __idbMkReq(undefined); },
      clear: function() { Object.keys(storeMap).forEach(function(k) { delete storeMap[k]; }); return __idbMkReq(undefined); }
    };
  }
  function __idbMakeDb(key) {
    return {
      objectStoreNames: { contains: function(s) { return Object.prototype.hasOwnProperty.call(__idbStores[key], String(s)); } },
      createObjectStore: function(s) {
        var sn = String(s);
        if (!__idbStores[key][sn] && Object.keys(__idbStores[key]).length < 8) __idbStores[key][sn] = {};
        return {};
      },
      transaction: function(stores) {
        var sName = Array.isArray(stores) ? String(stores[0]) : String(stores);
        if (!__idbStores[key][sName] && Object.keys(__idbStores[key]).length < 8) __idbStores[key][sName] = {};
        var storeObj = __idbMakeStore(__idbStores[key][sName] || {});
        return { objectStore: function() { return storeObj; } };
      }
    };
  }
  globalThis.indexedDB = {
    open: function(dbName) {
      var key = String(dbName || 'default');
      if (!__idbStores[key]) {
        if (Object.keys(__idbStores).length >= 4) throw new Error('QuotaExceededError: too many IndexedDB databases');
        __idbStores[key] = {};
      }
      var req = { onupgradeneeded: null, onsuccess: null, onerror: null, result: __idbMakeDb(key) };
      queueMicrotask(function() {
        if (typeof req.onupgradeneeded === 'function') req.onupgradeneeded({ target: req });
        if (typeof req.onsuccess === 'function') req.onsuccess({ target: req });
      });
      return req;
    }
  };

  function __gpuSubmitCmds(cmds) {
    var list = Array.isArray(cmds) ? cmds : [];
    for (var i = 0; i < list.length; i++) {
      var p = list[i];
      if (!p || !p.nid) continue;
      var vsId = p.pipeline && p.pipeline._vsCode ? __nih_gpu_op(p.nid, 'createShaderModule', 0, 0, 0, 0, p.pipeline._vsCode) : 0;
      var fsId = p.pipeline && p.pipeline._fsCode ? __nih_gpu_op(p.nid, 'createShaderModule', 0, 0, 0, 0, p.pipeline._fsCode) : 0;
      var pipeId = __nih_gpu_op(p.nid, 'createPipeline', vsId, fsId, 0, 0, '');
      var bufId = __nih_gpu_op(p.nid, 'createBuffer', 0, 0, 0, 0, (p.verts || []).slice(0, 3072).join(','));
      var cfg = p.clear.concat([0.6, 0.25, 1.0, 1.0]).join(',');
      __nih_gpu_op(p.nid, 'submit', pipeId, bufId, p.vcount, 0, cfg);
    }
  }
  function __gpuCreateEncoder() {
    var passOp = null;
    return {
      beginRenderPass: function(rDesc) {
        var ca = (rDesc && rDesc.colorAttachments && rDesc.colorAttachments[0]) || {};
        var nid = (ca.view && ca.view._nid) ? ca.view._nid : 0;
        var cv = ca.clearValue || { r: 0, g: 0, b: 0, a: 1 };
        passOp = {
          nid: nid,
          clear: [Number(cv.r) || 0, Number(cv.g) || 0, Number(cv.b) || 0, Number(cv.a === undefined ? 1 : cv.a)],
          pipeline: null,
          verts: [],
          vcount: 0
        };
        return {
          setPipeline: function(p) { if (passOp) passOp.pipeline = p; },
          setVertexBuffer: function(_slot, buf) { if (passOp && buf && Array.isArray(buf._data)) passOp.verts = buf._data; },
          draw: function(vc) { if (passOp) passOp.vcount = Number(vc) || 0; },
          end: function() {}
        };
      },
      finish: function() { return passOp; }
    };
  }
  function __gpuCreateDevice() {
    return Promise.resolve({
      createShaderModule: function(desc) { return { _code: (desc && desc.code) ? String(desc.code) : '' }; },
      createBuffer: function(desc) { return { _data: [], size: Number(desc && desc.size) || 0 }; },
      createRenderPipeline: function(desc) {
        return {
          _vsCode: (desc && desc.vertex && desc.vertex.module) ? String(desc.vertex.module._code || '') : '',
          _fsCode: (desc && desc.fragment && desc.fragment.module) ? String(desc.fragment.module._code || '') : ''
        };
      },
      createCommandEncoder: __gpuCreateEncoder,
      queue: {
        writeBuffer: function(buf, _off, arr) { if (buf) buf._data = Array.prototype.slice.call(arr || []); },
        submit: __gpuSubmitCmds
      }
    });
  }

  globalThis.navigator = {
    userAgent: 'Nihility/3.0 (Private; Rust)',
    appName: 'Nihility',
    language: 'en-US',
    languages: ['en-US', 'en'],
    platform: 'Desktop',
    onLine: true,
    cookieEnabled: true,
    hardwareConcurrency: 4,
    clipboard: {
      writeText: function(txt) {
        try { __nih_clipboard_write(String(txt === undefined ? '' : txt)); return Promise.resolve(); }
        catch (e) { return Promise.reject(e); }
      },
      readText: function() { return Promise.reject(new Error('NotAllowedError: clipboard read requires user permission')); }
    },
    gpu: {
      getPreferredCanvasFormat: function() { return 'rgba8unorm'; },
      requestAdapter: function() {
        return Promise.resolve({ name: 'Nihility wgpu Adapter', requestDevice: __gpuCreateDevice });
      }
    }
  };
  globalThis.screen = {
    get width() { return __nih_viewport()[0]; },
    get height() { return __nih_viewport()[1]; },
    get availWidth() { return __nih_viewport()[0]; },
    get availHeight() { return __nih_viewport()[1]; },
    colorDepth: 24,
    pixelDepth: 24
  };
  globalThis.devicePixelRatio = 1;
  var __perfMarks = {};
  var __perfEntries = [];
  globalThis.performance = {
    now: function() { return __nih_perf_now(); },
    mark: function(name) {
      var n = String(name), t = __nih_perf_now();
      __perfMarks[n] = t;
      if (__perfEntries.length < 128) __perfEntries.push({ name: n, entryType: 'mark', startTime: t, duration: 0 });
    },
    measure: function(name, startMark, endMark) {
      var st = (startMark && __perfMarks[startMark] !== undefined) ? __perfMarks[startMark] : 0;
      var et = (endMark && __perfMarks[endMark] !== undefined) ? __perfMarks[endMark] : __nih_perf_now();
      var e = { name: String(name), entryType: 'measure', startTime: st, duration: Math.max(0, et - st) };
      if (__perfEntries.length < 128) __perfEntries.push(e);
      return e;
    },
    getEntriesByName: function(n) { return __perfEntries.filter(function(e) { return e.name === String(n); }); },
    clearMarks: function(n) { if (n === undefined) __perfMarks = {}; else delete __perfMarks[String(n)]; }
  };
  globalThis.crypto = {
    getRandomValues: function(typedArr) {
      if (!typedArr || typedArr.byteLength === undefined) throw new TypeError('Expected TypedArray');
      var bytes = __nih_crypto_random(typedArr.byteLength);
      var view = new Uint8Array(typedArr.buffer, typedArr.byteOffset, typedArr.byteLength);
      for (var i = 0; i < bytes.length; i++) view[i] = bytes[i];
      return typedArr;
    },
    randomUUID: function() {
      var b = __nih_crypto_random(16);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      var hex = '';
      for (var i = 0; i < 16; i++) {
        hex += (b[i] < 16 ? '0' : '') + b[i].toString(16);
        if (i === 3 || i === 5 || i === 7 || i === 9) hex += '-';
      }
      return hex;
    }
  };
  globalThis.matchMedia = function(query) {
    var q = String(query || '').toLowerCase();
    var vw = __nih_viewport()[0];
    var matches = false;
    var mMax = q.match(/max-width\s*:\s*(\d+)px/);
    var mMin = q.match(/min-width\s*:\s*(\d+)px/);
    if (mMax) matches = vw <= Number(mMax[1]);
    else if (mMin) matches = vw >= Number(mMin[1]);
    else if (q.indexOf('prefers-color-scheme') >= 0 && q.indexOf('dark') >= 0) matches = true;
    return { matches: matches, media: String(query), addEventListener: function() {}, removeEventListener: function() {}, addListener: function() {}, removeListener: function() {} };
  };

  globalThis.getComputedStyle = function(el) {
    if (!el || el.__nid === undefined) return {};
    var vals = __nih_get_computed_style(el.__nid);
    if (!vals) return {};
    return {
      display: vals[0],
      position: vals[1],
      color: vals[2],
      backgroundColor: vals[3],
      fontSize: vals[4],
      width: vals[5],
      height: vals[6],
      getPropertyValue: function(p) {
        var lp = String(p).toLowerCase();
        if (lp === 'display') return vals[0];
        if (lp === 'position') return vals[1];
        if (lp === 'color') return vals[2];
        if (lp === 'background-color') return vals[3];
        if (lp === 'font-size') return vals[4];
        if (lp === 'width') return vals[5];
        if (lp === 'height') return vals[6];
        return '';
      }
    };
  };

  globalThis.localStorage = {
    getItem: function(k) { return __nih_storage_get(String(k)); },
    setItem: function(k, v) { __nih_storage_set(String(k), String(v)); },
    removeItem: function(k) { __nih_storage_rm(String(k)); },
    clear: function() { __nih_storage_clear(); }
  };
  globalThis.sessionStorage = {
    getItem: function(k) { return __nih_session_get(String(k)); },
    setItem: function(k, v) { __nih_session_set(String(k), String(v)); },
    removeItem: function(k) { __nih_session_rm(String(k)); },
    clear: function() { __nih_session_clear(); }
  };

  var __timerFns = {};
  globalThis.setTimeout = function(fn, ms) {
    if (typeof fn !== 'function') return -1;
    var id = __nih_set_timer(Number(ms) || 16, false);
    if (id >= 0) __timerFns[id] = fn;
    return id;
  };
  globalThis.clearTimeout = function(id) { delete __timerFns[id]; __nih_clear_timer(Number(id)); };
  globalThis.setInterval = function(fn, ms) {
    if (typeof fn !== 'function') return -1;
    var id = __nih_set_timer(Number(ms) || 16, true);
    if (id >= 0) __timerFns[id] = fn;
    return id;
  };
  globalThis.clearInterval = globalThis.clearTimeout;
  globalThis.requestAnimationFrame = function(fn) {
    return setTimeout(function() { fn(__nih_perf_now()); }, 16);
  };
  globalThis.cancelAnimationFrame = globalThis.clearTimeout;
  globalThis.__nih_fire_timer = function(id, oneShot) {
    var fn = __timerFns[id];
    if (oneShot) delete __timerFns[id];
    if (fn) fn();
  };
})();
"##;

const BOOTSTRAP_JS_NET: &str = r##"
(function() {
  var __pendingFetches = {};
  globalThis.__nih_notify_fetch = function(id, ok) {
    var slot = __pendingFetches[id];
    if (!slot) return;
    delete __pendingFetches[id];
    if (slot.signal && slot.signal.aborted) {
      slot.reject(slot.signal.reason || new Error('AbortError'));
      return;
    }
    var res = __nih_take_fetch_result(id);
    if (!ok || typeof res === 'string') {
      slot.reject(new Error(typeof res === 'string' ? res : 'Fetch failed'));
      return;
    }
    var status = res[0], body = res[1], hdrArr = [];
    try { hdrArr = JSON.parse(res[2] || '[]'); } catch (_e) {}
    function makeBodyStream(strData) {
      return new globalThis.ReadableStream({
        start: function(controller) {
          var enc = new TextEncoder().encode(strData || '');
          var CHUNK = 65536;
          for (var off = 0; off < enc.length; off += CHUNK) {
            controller.enqueue(enc.slice(off, Math.min(off + CHUNK, enc.length)));
          }
          controller.close();
        }
      });
    }
    slot.resolve({
      ok: status >= 200 && status < 300,
      status: status,
      headers: new Headers(hdrArr),
      body: makeBodyStream(body),
      text: function() { return Promise.resolve(body); },
      json: function() { return Promise.resolve().then(function() { return JSON.parse(body); }); },
      arrayBuffer: function() { return Promise.resolve(new TextEncoder().encode(body).buffer); }
    });
  };
  globalThis.ReadableStream = function(underlyingSource) {
    var queue = [];
    var closed = false;
    var errored = null;
    var locked = false;
    var controller = {
      desiredSize: 16,
      enqueue: function(chunk) {
        if (!closed && !errored && queue.length < 16) {
          queue.push(chunk);
        }
      },
      close: function() { closed = true; },
      error: function(err) { errored = err || new Error('StreamError'); }
    };
    if (underlyingSource && typeof underlyingSource.start === 'function') {
      underlyingSource.start(controller);
    } else {
      closed = true;
    }
    this.locked = false;
    this.getReader = function() {
      if (locked) throw new TypeError('ReadableStream is already locked');
      locked = true;
      this.locked = true;
      return {
        read: function() {
          if (errored) return Promise.reject(errored);
          if (queue.length > 0) return Promise.resolve({ value: queue.shift(), done: false });
          if (closed) return Promise.resolve({ value: undefined, done: true });
          return Promise.resolve({ value: undefined, done: true });
        },
        cancel: function() { queue = []; closed = true; return Promise.resolve(); },
        releaseLock: function() { locked = false; }
      };
    };
    this.cancel = function() { queue = []; closed = true; return Promise.resolve(); };
  };
  var __workers = {};
  globalThis.__nih_worker_event = function(id, payload) {
    var wk = __workers[id];
    if (wk && typeof wk.onmessage === 'function') wk.onmessage({ data: payload });
  };
  globalThis.Worker = function(scriptUrl) {
    var id = __nih_worker_spawn(String(scriptUrl || ''));
    this.__wid = id;
    this.onmessage = null;
    __workers[id] = this;
    this.postMessage = function(msg) {
      var s = JSON.stringify(msg === undefined ? null : msg);
      __nih_worker_post(id, s);
    };
    this.terminate = function() {
      delete __workers[id];
      __nih_worker_terminate(id);
    };
  };
  globalThis.fetch = function(url, opts) {
    if (opts && opts.signal && opts.signal.aborted) {
      return Promise.reject(opts.signal.reason || new Error('AbortError'));
    }
    var method = (opts && opts.method) ? String(opts.method).toUpperCase() : 'GET';
    var hdrPairs = [];
    if (opts && opts.headers) {
      if (typeof opts.headers.entries === 'function') hdrPairs = opts.headers.entries();
      else if (Array.isArray(opts.headers)) hdrPairs = opts.headers.filter(function(p) { return Array.isArray(p) && p.length >= 2; }).map(function(p) { return [String(p[0]), String(p[1])]; });
      else if (typeof opts.headers === 'object') Object.keys(opts.headers).forEach(function(k) { hdrPairs.push([k, String(opts.headers[k])]); });
    }
    var bodyArg = null;
    if (opts && opts.body !== undefined && opts.body !== null) {
      if (typeof opts.body.__encode === 'function') bodyArg = opts.body.__encode();
      else bodyArg = String(opts.body);
    }
    var idOrErr = __nih_fetch_start(String(url), method, JSON.stringify(hdrPairs), bodyArg);
    if (typeof idOrErr === 'string') {
      return Promise.reject(new Error(idOrErr));
    }
    return new Promise(function(resolve, reject) {
      __pendingFetches[idOrErr] = { resolve: resolve, reject: reject, signal: opts && opts.signal };
    });
  };

  var __wsMap = {};
  globalThis.__nih_ws_event = function(id, kind, data, code) {
    var ws = __wsMap[id];
    if (!ws) return;
    if (kind === 'open') {
      ws.readyState = 1;
      ws._emit('open', { type: 'open' });
    } else if (kind === 'message') {
      ws._emit('message', { type: 'message', data: data });
    } else if (kind === 'error') {
      ws._emit('error', { type: 'error', message: data });
    } else if (kind === 'close') {
      ws.readyState = 3;
      delete __wsMap[id];
      ws._emit('close', { type: 'close', code: code, reason: data, wasClean: code === 1000 });
    }
  };
  function WebSocketCtor(rawUrl) {
    var self = this;
    var u = new URL(String(rawUrl), globalThis.location.href);
    this.url = u.href;
    this.readyState = 0;
    this.onopen = null; this.onmessage = null; this.onerror = null; this.onclose = null;
    var listeners = {};
    this.addEventListener = function(ev, fn) {
      if (typeof fn !== 'function') return;
      if (!listeners[ev]) listeners[ev] = [];
      listeners[ev].push(fn);
    };
    this.removeEventListener = function(ev, fn) {
      if (listeners[ev]) listeners[ev] = listeners[ev].filter(function(f) { return f !== fn; });
    };
    this._emit = function(ev, obj) {
      var propFn = self['on' + ev];
      if (typeof propFn === 'function') propFn.call(self, obj);
      var arr = listeners[ev];
      if (arr) for (var i = 0; i < arr.length; i++) arr[i].call(self, obj);
    };
    var id = __nih_ws_connect(u.href);
    this.__wsId = id;
    __wsMap[id] = this;
    this.send = function(data) {
      if (self.readyState !== 1) throw new Error('WebSocket is not open');
      __nih_ws_send(self.__wsId, String(data));
    };
    this.close = function(code, reason) {
      if (self.readyState >= 2) return;
      self.readyState = 2;
      __nih_ws_close(self.__wsId, code === undefined ? 1000 : Number(code), reason === undefined ? '' : String(reason));
    };
  }
  WebSocketCtor.CONNECTING = 0;
  WebSocketCtor.OPEN = 1;
  WebSocketCtor.CLOSING = 2;
  WebSocketCtor.CLOSED = 3;
  globalThis.WebSocket = WebSocketCtor;

  globalThis.WebAssembly = {
    instantiate: function(buf) {
      try {
        var arr = (buf instanceof ArrayBuffer) ? Array.from(new Uint8Array(buf)) : Array.from(buf);
        var res = __nih_wasm_instantiate(arr);
        var instId = res[0], names = res[1];
        var exports = {};
        for (var i = 0; i < names.length; i++) {
          (function(fnName) {
            exports[fnName] = function() {
              return __nih_wasm_call(instId, fnName, Array.prototype.slice.call(arguments));
            };
          })(names[i]);
        }
        return Promise.resolve({ instance: { exports: exports }, module: {} });
      } catch (e) {
        return Promise.reject(e);
      }
    }
  };
})();
"##;

const BOOTSTRAP_JS_CACHE_SW: &str = r##"
(function() {
  var MAX_CACHE_BYTES = 8 * 1024 * 1024;
  var __caches = {};
  var __totalCacheBytes = 0;

  function __normUrl(req) {
    if (typeof req === 'string') return new URL(req, globalThis.location.href).href;
    if (req && req.url) return new URL(String(req.url), globalThis.location.href).href;
    return '';
  }

  function __cloneResp(status, body, headersObj) {
    var txt = String(body || '');
    var h = new Headers(headersObj && headersObj.entries ? headersObj.entries() : []);
    return {
      ok: status >= 200 && status < 300,
      status: status || 200,
      headers: h,
      _bodyText: txt,
      clone: function() { return __cloneResp(status, txt, h); },
      text: function() { return Promise.resolve(txt); },
      json: function() { return Promise.resolve().then(function() { return JSON.parse(txt); }); }
    };
  }

  globalThis.Response = function(body, init) {
    var st = (init && typeof init.status === 'number') ? init.status : 200;
    return __cloneResp(st, body === undefined || body === null ? '' : String(body), init && init.headers ? new Headers(init.headers) : new Headers());
  };

  globalThis.Request = function(input, init) {
    this.url = __normUrl(input);
    this.method = (init && init.method) ? String(init.method).toUpperCase() : ((input && input.method) ? input.method : 'GET');
    this.headers = new Headers(init && init.headers ? init.headers : (input && input.headers ? input.headers : []));
  };

  function __makeCache(store) {
    return {
      put: function(req, resp) {
        var key = __normUrl(req);
        if (!key || !resp) return Promise.resolve();
        var bodyP = (typeof resp.text === 'function') ? resp.text() : Promise.resolve(String(resp._bodyText || ''));
        return bodyP.then(function(txt) {
          var prevLen = store[key] ? store[key].body.length : 0;
          var nextTotal = __totalCacheBytes - prevLen + txt.length;
          if (nextTotal > MAX_CACHE_BYTES) {
            return Promise.reject(new Error('QuotaExceededError: CacheStorage exceeds 8 MiB per-origin limit'));
          }
          __totalCacheBytes = nextTotal;
          store[key] = {
            status: typeof resp.status === 'number' ? resp.status : 200,
            body: txt,
            headers: resp.headers && resp.headers.entries ? resp.headers.entries() : []
          };
        });
      },
      match: function(req) {
        var key = __normUrl(req);
        var entry = store[key];
        if (!entry) return Promise.resolve(undefined);
        return Promise.resolve(__cloneResp(entry.status, entry.body, new Headers(entry.headers)));
      },
      delete: function(req) {
        var key = __normUrl(req);
        if (!store[key]) return Promise.resolve(false);
        __totalCacheBytes = Math.max(0, __totalCacheBytes - store[key].body.length);
        delete store[key];
        return Promise.resolve(true);
      },
      keys: function() {
        return Promise.resolve(Object.keys(store).map(function(u) { return new globalThis.Request(u); }));
      }
    };
  }

  globalThis.caches = {
    open: function(name) {
      var k = String(name || 'default');
      if (!__caches[k]) __caches[k] = {};
      return Promise.resolve(__makeCache(__caches[k]));
    },
    has: function(name) { return Promise.resolve(Object.prototype.hasOwnProperty.call(__caches, String(name || 'default'))); },
    delete: function(name) {
      var k = String(name || 'default');
      if (!__caches[k]) return Promise.resolve(false);
      var store = __caches[k];
      Object.keys(store).forEach(function(u) { __totalCacheBytes = Math.max(0, __totalCacheBytes - store[u].body.length); });
      delete __caches[k];
      return Promise.resolve(true);
    },
    keys: function() { return Promise.resolve(Object.keys(__caches)); },
    match: function(req) {
      var names = Object.keys(__caches);
      for (var i = 0; i < names.length; i++) {
        var key = __normUrl(req);
        if (__caches[names[i]][key]) {
          var entry = __caches[names[i]][key];
          return Promise.resolve(__cloneResp(entry.status, entry.body, new Headers(entry.headers)));
        }
      }
      return Promise.resolve(undefined);
    }
  };

  var __rawFetch = globalThis.fetch;
  var __swFetchListeners = [];
  var __swRegs = {};

  globalThis.fetch = function(input, opts) {
    if (__swFetchListeners.length > 0 && !(opts && opts.__bypassSw)) {
      var req = new globalThis.Request(input, opts);
      var responded = null;
      var ev = {
        request: req,
        respondWith: function(val) { if (responded === null) responded = Promise.resolve(val); }
      };
      for (var i = 0; i < __swFetchListeners.length; i++) {
        try { __swFetchListeners[i](ev); } catch (_e) {}
        if (responded !== null) return responded;
      }
    }
    return __rawFetch(input, opts);
  };

  function __installSwCode(code, scopeUrl) {
    var listeners = { install: [], activate: [], fetch: [] };
    var swSelf = {
      addEventListener: function(ev, fn) {
        if (typeof fn === 'function' && listeners[ev]) listeners[ev].push(fn);
      },
      skipWaiting: function() { return Promise.resolve(); },
      clients: { claim: function() { return Promise.resolve(); } },
      location: new URL(scopeUrl)
    };
    var swFn = new Function('self', 'caches', 'fetch', 'Headers', 'Response', 'Request', 'URL', 'skipWaiting', 'clients', String(code || ''));
    swFn(swSelf, globalThis.caches, function(u, o) { var next = Object.assign({}, o || {}, { __bypassSw: true }); return __rawFetch(u, next); }, globalThis.Headers, globalThis.Response, globalThis.Request, globalThis.URL, swSelf.skipWaiting, swSelf.clients);
    var waits = [];
    var mkEv = function() { return { waitUntil: function(p) { waits.push(Promise.resolve(p)); } }; };
    listeners.install.forEach(function(fn) { try { fn(mkEv()); } catch (_e) {} });
    listeners.activate.forEach(function(fn) { try { fn(mkEv()); } catch (_e) {} });
    listeners.fetch.forEach(function(fn) { __swFetchListeners.push(fn); });
    return Promise.all(waits).then(function() {
      return { scope: scopeUrl, active: { state: 'activated', scriptURL: scopeUrl }, installing: null, waiting: null };
    });
  }

  if (globalThis.navigator) {
    globalThis.navigator.serviceWorker = {
      register: function(scriptUrl, opts) {
        var u;
        try { u = new URL(String(scriptUrl), globalThis.location.href); }
        catch (e) { return Promise.reject(e); }
        if (u.origin !== globalThis.location.origin) {
          return Promise.reject(new Error('SecurityError: cross-origin ServiceWorker registration blocked'));
        }
        var scope = (opts && opts.scope) ? new URL(String(opts.scope), globalThis.location.href).href : globalThis.location.origin + '/';
        if (__swRegs[u.href]) return Promise.resolve(__swRegs[u.href]);
        return __rawFetch(u.href).then(function(r) { return r.text(); }).then(function(code) {
          return __installSwCode(code, scope).then(function(reg) {
            __swRegs[u.href] = reg;
            return reg;
          });
        });
      },
      __registerInlineForSameOrigin: function(code) {
        return __installSwCode(code, globalThis.location.origin + '/');
      },
      getRegistrations: function() { return Promise.resolve(Object.keys(__swRegs).map(function(k) { return __swRegs[k]; })); },
      get ready() { return Promise.resolve({ scope: globalThis.location.origin + '/', active: { state: 'activated' } }); }
    };
  }
})();
"##;

const BOOTSTRAP_JS_WEBRTC: &str = r##"
(function() {
  var __cap = globalThis.__nih_init_cap || '';
  try { delete globalThis.__nih_init_cap; } catch (_e) {}
  var __pendingWaiters = { mic: [], cam: [], screen: [], clipread: [] };
  var __peers = {};

  function __makeSingleTrack(jsKind, capKind) {
    var tok = (typeof __nih_claim_track === 'function') ? __nih_claim_track(__cap, capKind) : '';
    return {
      kind: jsKind,
      _tok: tok,
      enabled: true,
      stop: function() {
        this.enabled = false;
        if (typeof __nih_stop_capture === 'function') __nih_stop_capture(capKind, this._tok);
      }
    };
  }

  function __makeTracks(wantAudio, wantVideo, videoCapKind) {
    var list = [];
    if (wantAudio) list.push(__makeSingleTrack('audio', 'mic'));
    if (wantVideo) list.push(__makeSingleTrack('video', videoCapKind || 'cam'));
    return list;
  }

  globalThis.MediaStream = function(tracks) {
    this.id = 'nih-stream-' + Math.floor(Math.random() * 1e6);
    this._tracks = Array.isArray(tracks) ? tracks.slice() : [];
    this.getTracks = function() { return this._tracks.slice(); };
    this.getAudioTracks = function() { return this._tracks.filter(function(t) { return t.kind === 'audio'; }); };
    this.getVideoTracks = function() { return this._tracks.filter(function(t) { return t.kind === 'video'; }); };
  };

  Object.defineProperty(globalThis, '__nih_resolve_capture', {
    writable: false,
    configurable: false,
    enumerable: false,
    value: function(tok, kind, allowed) {
      if (tok !== __cap) return;
      var list = __pendingWaiters[kind] || [];
      __pendingWaiters[kind] = [];
      for (var i = 0; i < list.length; i++) {
        var w = list[i];
        if (!allowed) {
          if (w.paired) {
            if (w.paired.failed) continue;
            w.paired.failed = true;
            var sib = (kind === 'mic') ? 'cam' : 'mic';
            __pendingWaiters[sib] = __pendingWaiters[sib].filter(function(x) { return x.paired !== w.paired; });
            if (typeof __nih_cancel_capture === 'function') __nih_cancel_capture(__cap, sib);
          }
          w.reject(new Error('NotAllowedError: ' + kind + ' permission denied by user'));
          continue;
        }
        if (w.paired) {
          if (w.paired.failed) continue;
          w.paired.pending--;
          if (w.paired.pending <= 0) w.resolve(new globalThis.MediaStream(__makeTracks(w.wantAudio, w.wantVideo, 'cam')));
        } else if (kind === 'clipread') {
          try { w.resolve(String(__nih_clipboard_read(__cap) || '')); }
          catch (err) { w.reject(err); }
        } else {
          w.resolve(new globalThis.MediaStream(__makeTracks(kind === 'mic', kind === 'cam' || kind === 'screen', kind)));
        }
      }
    }
  });

  if (globalThis.navigator && globalThis.navigator.clipboard) {
    globalThis.navigator.clipboard.readText = function() {
      var st = (typeof __nih_capture_request === 'function') ? __nih_capture_request('clipread') : 'denied';
      if (st === 'granted') {
        try { return Promise.resolve(String(__nih_clipboard_read(__cap) || '')); }
        catch (e) { return Promise.reject(e); }
      }
      if (st === 'denied') return Promise.reject(new Error('NotAllowedError: clipboard read permission denied'));
      return new Promise(function(resolve, reject) {
        __pendingWaiters.clipread.push({ resolve: resolve, reject: reject, paired: null });
      });
    };
  }

  function __requestSingleCapture(kind, wantAudio, wantVideo, paired) {
    var status = (typeof __nih_capture_request === 'function') ? __nih_capture_request(kind) : __nih_mic_request();
    if (status === 'granted') return { immediate: true, ok: true, kind: kind };
    if (status === 'denied') return { immediate: true, ok: false, kind: kind };
    return { immediate: false, kind: kind, wantAudio: wantAudio, wantVideo: wantVideo, paired: paired };
  }

  if (globalThis.navigator) {
    globalThis.navigator.mediaDevices = {
      getUserMedia: function(constraints) {
        var wantAudio = !!(constraints && constraints.audio);
        var wantVideo = !!(constraints && constraints.video);
        if (!wantAudio && !wantVideo) {
          return Promise.reject(new Error('TypeError: audio or video constraint required'));
        }
        var paired = (wantAudio && wantVideo) ? { pending: 0, failed: false } : null;
        var checks = [];
        if (wantAudio) {
          var ac = __requestSingleCapture('mic', wantAudio, wantVideo, paired);
          if (ac.immediate && !ac.ok) return Promise.reject(new Error('NotAllowedError: Microphone permission denied'));
          checks.push(ac);
        }
        if (wantVideo) {
          var vc = __requestSingleCapture('cam', wantAudio, wantVideo, paired);
          if (vc.immediate && !vc.ok) {
            if (checks.length && !checks[0].immediate && typeof __nih_cancel_capture === 'function') {
              __nih_cancel_capture(__cap, checks[0].kind);
            }
            return Promise.reject(new Error('NotAllowedError: Camera permission denied'));
          }
          checks.push(vc);
        }
        var pendingList = checks.filter(function(c) { return !c.immediate; });
        if (pendingList.length === 0) {
          return Promise.resolve(new globalThis.MediaStream(__makeTracks(wantAudio, wantVideo, 'cam')));
        }
        if (paired) paired.pending = pendingList.length;
        return new Promise(function(resolve, reject) {
          for (var j = 0; j < pendingList.length; j++) {
            __pendingWaiters[pendingList[j].kind].push({
              resolve: resolve,
              reject: reject,
              wantAudio: wantAudio,
              wantVideo: wantVideo,
              paired: paired
            });
          }
        });
      },
      getDisplayMedia: function(_constraints) {
        var req = __requestSingleCapture('screen', false, true, null);
        if (req.immediate) {
          if (req.ok) return Promise.resolve(new globalThis.MediaStream(__makeTracks(false, true, 'screen')));
          return Promise.reject(new Error('NotAllowedError: Screen share permission denied'));
        }
        return new Promise(function(resolve, reject) {
          __pendingWaiters.screen.push({ resolve: resolve, reject: reject, wantAudio: false, wantVideo: true, paired: null });
        });
      }
    };
  }

  globalThis.RTCSessionDescription = function(init) {
    this.type = init && init.type ? String(init.type) : 'offer';
    this.sdp = init && init.sdp ? String(init.sdp) : '';
  };
  globalThis.RTCIceCandidate = function(init) {
    this.candidate = init && init.candidate ? String(init.candidate) : '';
    this.sdpMid = init && init.sdpMid ? String(init.sdpMid) : '0';
  };

  globalThis.__nih_rtc_event = function(peerId, kind, chId, payload) {
    var pc = __peers[peerId];
    if (!pc) return;
    if (kind === 'dcopen') {
      var ch = pc._channels[chId] || pc._ensureCh(chId, payload);
      ch.readyState = 'open';
      if (typeof ch.onopen === 'function') ch.onopen({ type: 'open' });
      if (typeof pc.ondatachannel === 'function') pc.ondatachannel({ channel: ch });
    } else if (kind === 'dcmsg') {
      var ch2 = pc._channels[chId];
      if (ch2 && typeof ch2.onmessage === 'function') ch2.onmessage({ data: payload });
    } else if (kind === 'state') {
      pc.connectionState = payload;
      pc.iceConnectionState = payload;
      if (typeof pc.onconnectionstatechange === 'function') pc.onconnectionstatechange({ type: 'connectionstatechange' });
    } else if (kind === 'ice') {
      if (typeof pc.onicecandidate === 'function') {
        pc.onicecandidate({ candidate: payload ? { candidate: payload, sdpMid: '0', sdpMLineIndex: 0 } : null });
      }
    }
  };

  globalThis.RTCPeerConnection = function(config) {
    var pc = this;
    var iceUrls = [];
    if (config && Array.isArray(config.iceServers)) {
      for (var i = 0; i < config.iceServers.length; i++) {
        var srv = config.iceServers[i];
        if (!srv) continue;
        if (typeof srv.urls === 'string') iceUrls.push(srv.urls);
        else if (Array.isArray(srv.urls)) {
          for (var j = 0; j < srv.urls.length; j++) iceUrls.push(String(srv.urls[j]));
        }
      }
    }
    var pid = __nih_rtc_create(JSON.stringify(iceUrls));
    pc._pid = pid;
    pc._channels = {};
    pc.connectionState = 'new';
    pc.iceConnectionState = 'new';
    pc.localDescription = null;
    pc.remoteDescription = null;
    pc.onicecandidate = null;
    pc.ondatachannel = null;
    pc.ontrack = null;
    pc.onconnectionstatechange = null;
    __peers[pid] = pc;

    pc._ensureCh = function(cid, label) {
      if (pc._channels[cid]) return pc._channels[cid];
      var ch = {
        label: label || 'data',
        readyState: 'connecting',
        onopen: null,
        onmessage: null,
        send: function(txt) { __nih_rtc_dc_send(pid, cid, String(txt)); }
      };
      pc._channels[cid] = ch;
      return ch;
    };

    pc.createDataChannel = function(label) {
      var cid = __nih_rtc_create_dc(pid, String(label || 'data'));
      return pc._ensureCh(cid, label);
    };
    pc.addTrack = function(track, stream) {
      var kind = (track && track.kind) ? String(track.kind) : 'audio';
      var ttok = (track && track._tok) ? String(track._tok) : '';
      if (typeof __nih_rtc_add_track === 'function') __nih_rtc_add_track(pid, kind, ttok);
      return { track: track || null, stream: stream || null };
    };
    pc.getRemoteStream = function() { return { _peerId: pid, getTracks: function() { return []; } }; };
    pc.createOffer = function() {
      try {
        var sdp = __nih_rtc_create_offer(pid);
        return Promise.resolve(new globalThis.RTCSessionDescription({ type: 'offer', sdp: sdp }));
      } catch (e) { return Promise.reject(e); }
    };
    pc.createAnswer = function() {
      if (pc._pendingAnswer) {
        return Promise.resolve(new globalThis.RTCSessionDescription({ type: 'answer', sdp: pc._pendingAnswer }));
      }
      return Promise.reject(new Error('InvalidStateError: setRemoteDescription(offer) required first'));
    };
    pc.setLocalDescription = function(desc) {
      pc.localDescription = desc;
      return Promise.resolve();
    };
    pc.setRemoteDescription = function(desc) {
      pc.remoteDescription = desc;
      try {
        if (desc && desc.type === 'offer') {
          pc._pendingAnswer = __nih_rtc_accept_offer(pid, String(desc.sdp || ''));
        } else if (desc && desc.type === 'answer') {
          __nih_rtc_accept_answer(pid, String(desc.sdp || ''));
        }
        return Promise.resolve();
      } catch (e) { return Promise.reject(e); }
    };
    pc.addIceCandidate = function(cand) {
      try {
        var line = cand && cand.candidate ? String(cand.candidate) : String(cand || '');
        if (line) __nih_rtc_add_ice(pid, line);
        return Promise.resolve();
      } catch (e) { return Promise.reject(e); }
    };
    pc.close = function() {
      pc.connectionState = 'closed';
      delete __peers[pid];
      __nih_rtc_close(pid);
    };
  };
})();
"##;

const BOOTSTRAP_JS_COMPONENTS: &str = r##"
(function() {
  var __shadowSeq = 0;
  function __scopeSelectorList(selRaw, sid) {
    return selRaw.split(',').map(function(part) {
      var t = part.trim();
      if (!t) return '';
      if (t === ':host') return '[data-shadow-id="' + sid + '"]';
      if (t.indexOf(':host(') === 0 && t.indexOf(')') > 6) {
        var inner = t.slice(6, t.indexOf(')'));
        var tail = t.slice(t.indexOf(')') + 1);
        return '[data-shadow-id="' + sid + '"]' + inner + tail;
      }
      if (t.indexOf(':host ') === 0) return '[data-shadow-id="' + sid + '"] ' + t.slice(6);
      return '[data-shadow-root="' + sid + '"] ' + t;
    }).filter(Boolean).join(', ');
  }
  function __scopeShadowCss(cssText, sid) {
    var src = String(cssText || '');
    var out = '';
    var i = 0, n = src.length, depth = 0, start = 0;
    var inStr = '', inComment = false;
    while (i < n) {
      var ch = src[i];
      if (inComment) {
        if (ch === '*' && src[i + 1] === '/') { inComment = false; i += 2; continue; }
        i++; continue;
      }
      if (inStr) {
        if (ch === '\\') { i += 2; continue; }
        if (ch === inStr) inStr = '';
        i++; continue;
      }
      if (ch === '/' && src[i + 1] === '*') { inComment = true; i += 2; continue; }
      if (ch === '"' || ch === "'") { inStr = ch; i++; continue; }
      if (ch === '{') {
        if (depth === 0) {
          var sel = src.slice(start, i).trim();
          out += (sel.charAt(0) === '@' ? sel : __scopeSelectorList(sel, sid)) + ' {';
          start = i + 1;
        }
        depth++;
      } else if (ch === '}') {
        if (depth > 0) depth--;
        if (depth === 0) {
          out += src.slice(start, i) + '}\n';
          start = i + 1;
        } else {
          out += src.slice(start, i) + '}';
          start = i + 1;
        }
      }
      i++;
    }
    return out;
  }
  function __scopeAllSubtreeStyles(node, sid) {
    if (!node || !node.children) return;
    var ch = node.children;
    for (var i = 0; i < ch.length; i++) {
      if (String(ch[i].tagName || '').toUpperCase() === 'STYLE' && !ch[i].__nihScoped) {
        ch[i].__nihScoped = true;
        ch[i].textContent = __scopeShadowCss(ch[i].textContent, sid);
      }
      __scopeAllSubtreeStyles(ch[i], sid);
    }
  }

  function __projectShadowSlots(hostEl, sDiv) {
    var slots = [];
    function findSlots(node) {
      if (!node || !node.children) return;
      var ch = node.children;
      for (var i = 0; i < ch.length; i++) {
        if (String(ch[i].tagName || '').toUpperCase() === 'SLOT') slots.push(ch[i]);
        findSlots(ch[i]);
      }
    }
    findSlots(sDiv);
    var light = hostEl.__lightNodes || [];
    for (var j = 0; j < slots.length; j++) {
      var sl = slots[j];
      var sName = sl.getAttribute('name') || '';
      var assigned = [];
      for (var k = 0; k < light.length; k++) {
        var ln = light[k];
        if (!ln || ln === sDiv) continue;
        var lnSlot = (typeof ln.getAttribute === 'function') ? (ln.getAttribute('slot') || '') : '';
        if (lnSlot === sName) {
          assigned.push(ln);
          sl.appendChild(ln);
        }
      }
      sl.assignedNodes = (function(list, slotEl) {
        return function(opts) {
          if (list.length > 0 || !(opts && opts.flatten)) return list.slice();
          return slotEl.children ? slotEl.children.slice() : [];
        };
      })(assigned, sl);
      sl.assignedElements = sl.assignedNodes;
    }
  }

  function __shadowMatchSimple(el, part) {
    var t = part.trim();
    if (!t) return false;
    var tag = String(el.tagName || '').toLowerCase();
    var eid = String(el.id || '');
    var clsList = String(el.className || '').split(/\s+/).filter(Boolean);
    if (t.charAt(0) === '#') return eid === t.slice(1);
    if (t.charAt(0) === '.') {
      var req = t.slice(1).split('.');
      for (var r = 0; r < req.length; r++) {
        if (req[r] && clsList.indexOf(req[r]) < 0) return false;
      }
      return req.length > 0;
    }
    var hashPos = t.indexOf('#');
    if (hashPos > 0) return tag === t.slice(0, hashPos).toLowerCase() && eid === t.slice(hashPos + 1);
    var dotPos = t.indexOf('.');
    if (dotPos > 0) {
      if (tag !== t.slice(0, dotPos).toLowerCase()) return false;
      var clsReq = t.slice(dotPos + 1).split('.');
      for (var c = 0; c < clsReq.length; c++) {
        if (clsReq[c] && clsList.indexOf(clsReq[c]) < 0) return false;
      }
      return true;
    }
    return tag === t.toLowerCase();
  }
  function __shadowQueryAll(rootEl, selStr) {
    var parts = String(selStr || '').split(',').map(function(s) { return s.trim(); }).filter(Boolean);
    var out = [];
    if (!parts.length) return out;
    function walk(node) {
      var ch = node.children || [];
      for (var i = 0; i < ch.length; i++) {
        var el = ch[i];
        if (!el) continue;
        if (el.getAttribute && el.getAttribute('data-shadow-host') === '1') continue;
        for (var p = 0; p < parts.length; p++) {
          if (__shadowMatchSimple(el, parts[p]) && out.indexOf(el) < 0) {
            out.push(el);
            break;
          }
        }
        walk(el);
      }
    }
    walk(rootEl);
    return out;
  }

  function __makeShadowRoot(hostEl, modeStr) {
    __shadowSeq++;
    var sid = 'sh' + __shadowSeq;
    hostEl.setAttribute('data-shadow-id', sid);
    hostEl.__lightNodes = (hostEl.children || []).filter(function(n) { return !(n && n.getAttribute && n.getAttribute('data-shadow-host') === '1'); });
    var sDiv = document.createElement('div');
    sDiv.setAttribute('data-shadow-host', '1');
    sDiv.setAttribute('data-shadow-root', sid);
    hostEl.appendChild(sDiv);
    function __syncShadowStylesAndSlots() {
      __scopeAllSubtreeStyles(sDiv, sid);
      __projectShadowSlots(hostEl, sDiv);
    }
    return {
      host: hostEl,
      mode: modeStr === 'closed' ? 'closed' : 'open',
      get innerHTML() { return sDiv.innerHTML; },
      set innerHTML(v) {
        sDiv.innerHTML = String(v);
        __syncShadowStylesAndSlots();
      },
      get children() { return sDiv.children; },
      appendChild: function(c) {
        var res = sDiv.appendChild(c);
        __syncShadowStylesAndSlots();
        return res;
      },
      getElementById: function(id) {
        var matches = __shadowQueryAll(sDiv, '#' + String(id || ''));
        return matches.length ? matches[0] : null;
      },
      querySelector: function(sel) {
        var matches = __shadowQueryAll(sDiv, sel);
        return matches.length ? matches[0] : null;
      },
      querySelectorAll: function(sel) {
        return __shadowQueryAll(sDiv, sel);
      }
    };
  }
  function __installElementExtensions(proto) {
    if (!proto) return;
  }
  __installElementExtensions(null);

  var __origGetById = document.getElementById;
  var __origQuery = document.querySelector;
  var __origQueryAll = document.querySelectorAll;
  var __origCreateEl = document.createElement;
  function __decorateEl(el) {
    if (!el || el.__extInstalled) return el;
    el.__extInstalled = true;
    el.shadowRoot = null;
    el.attachShadow = function(opts) {
      if (el.shadowRoot) throw new Error('NotSupportedError: ShadowRoot already attached');
      var sr = __makeShadowRoot(el, opts && opts.mode);
      if (!opts || opts.mode !== 'closed') el.shadowRoot = sr;
      return sr;
    };
    if (String(el.tagName || '').toUpperCase() === 'TEMPLATE') {
      Object.defineProperty(el, 'content', {
        get: function() {
          if (!el.__tplFrag) {
            el.__tplFrag = __origCreateEl('div');
            el.__tplFrag.innerHTML = el.innerHTML;
          }
          return el.__tplFrag;
        }
      });
    }
    return el;
  }
  document.getElementById = function(s) { return __decorateEl(__origGetById(s)); };
  document.querySelector = function(s) { return __decorateEl(__origQuery(s)); };
  document.querySelectorAll = function(s) { return __origQueryAll(s).map(__decorateEl); };
  document.createElement = function(t) { return __decorateEl(__origCreateEl(t)); };

  var __ceDefs = {};
  var __ceWait = {};
  function __ceUpgradeNode(el, ctor) {
    if (!el || el.__ceUpgraded) return;
    el.__ceUpgraded = true;
    __decorateEl(el);
    try { ctor.call(el); } catch (e) { console.error('ce error:' + e); }
    if (typeof el.connectedCallback === 'function') {
      try { el.connectedCallback(); } catch (_e) {}
    }
  }
  globalThis.customElements = {
    define: function(name, ctor) {
      var tag = String(name || '').toLowerCase();
      if (tag.indexOf('-') < 0 || Object.keys(__ceDefs).length >= 64) {
        throw new Error('SyntaxError: invalid custom element name');
      }
      if (typeof ctor !== 'function') throw new TypeError('Custom element constructor must be callable');
      __ceDefs[tag] = ctor;
      var els = document.querySelectorAll(tag);
      for (var i = 0; i < els.length; i++) __ceUpgradeNode(els[i], ctor);
      if (__ceWait[tag]) {
        __ceWait[tag].forEach(function(res) { res(ctor); });
        delete __ceWait[tag];
      }
    },
    get: function(name) { return __ceDefs[String(name || '').toLowerCase()]; },
    upgrade: function(_root) {
      Object.keys(__ceDefs).forEach(function(tag) {
        var els = document.querySelectorAll(tag);
        for (var i = 0; i < els.length; i++) __ceUpgradeNode(els[i], __ceDefs[tag]);
      });
    },
    whenDefined: function(name) {
      var tag = String(name || '').toLowerCase();
      if (__ceDefs[tag]) return Promise.resolve(__ceDefs[tag]);
      return new Promise(function(resolve) {
        if (!__ceWait[tag]) __ceWait[tag] = [];
        __ceWait[tag].push(resolve);
      });
    }
  };

  function __xhrDispatch(xhr, evName) {
    var fn = xhr['on' + evName];
    if (typeof fn === 'function') fn.call(xhr, { type: evName, target: xhr });
    var list = xhr.__evs[evName];
    if (list) for (var i = 0; i < list.length; i++) list[i].call(xhr, { type: evName, target: xhr });
  }
  function __xhrFinishOk(xhr, resp, txt) {
    xhr.responseText = txt;
    xhr.response = txt;
    xhr.__respHeaders = resp.headers;
    xhr.readyState = 4;
    __xhrDispatch(xhr, 'readystatechange');
    __xhrDispatch(xhr, 'load');
  }
  function XHRCtor() {
    this.readyState = 0;
    this.status = 0;
    this.statusText = '';
    this.responseText = '';
    this.response = '';
    this.responseURL = '';
    this.onload = null; this.onerror = null; this.onabort = null; this.onreadystatechange = null;
    this.__method = 'GET';
    this.__url = '';
    this.__reqHeaders = [];
    this.__respHeaders = null;
    this.__ctrl = null;
    this.__evs = {};
  }
  XHRCtor.UNSENT = 0; XHRCtor.OPENED = 1; XHRCtor.HEADERS_RECEIVED = 2; XHRCtor.LOADING = 3; XHRCtor.DONE = 4;
  XHRCtor.prototype.addEventListener = function(ev, fn) {
    if (typeof fn !== 'function') return;
    if (!this.__evs[ev]) this.__evs[ev] = [];
    this.__evs[ev].push(fn);
  };
  XHRCtor.prototype.removeEventListener = function(ev, fn) {
    if (this.__evs[ev]) this.__evs[ev] = this.__evs[ev].filter(function(f) { return f !== fn; });
  };
  XHRCtor.prototype.open = function(method, url) {
    this.__method = String(method || 'GET').toUpperCase();
    this.__url = String(url || '');
    this.responseURL = this.__url;
    this.readyState = 1;
    __xhrDispatch(this, 'readystatechange');
  };
  XHRCtor.prototype.setRequestHeader = function(k, v) {
    this.__reqHeaders.push([String(k), String(v)]);
  };
  XHRCtor.prototype.getResponseHeader = function(k) {
    return this.__respHeaders ? this.__respHeaders.get(String(k)) : null;
  };
  XHRCtor.prototype.getAllResponseHeaders = function() {
    if (!this.__respHeaders) return '';
    return this.__respHeaders.entries().map(function(p) { return p[0] + ': ' + p[1]; }).join('\r\n');
  };
  XHRCtor.prototype.abort = function() {
    if (this.__ctrl) this.__ctrl.abort();
    this.readyState = 0;
    __xhrDispatch(this, 'abort');
  };
  XHRCtor.prototype.send = function(body) {
    var self = this;
    self.__ctrl = new AbortController();
    var opts = { method: self.__method, headers: self.__reqHeaders, signal: self.__ctrl.signal };
    if (body !== undefined && body !== null) opts.body = body;
    fetch(self.__url, opts).then(function(resp) {
      self.status = resp.status;
      self.statusText = resp.ok ? 'OK' : 'Error';
      self.readyState = 2;
      __xhrDispatch(self, 'readystatechange');
      return resp.text().then(function(txt) { __xhrFinishOk(self, resp, txt); });
    }).catch(function() {
      self.readyState = 4;
      __xhrDispatch(self, 'readystatechange');
      __xhrDispatch(self, 'error');
    });
  };
  globalThis.XMLHttpRequest = XHRCtor;

  var __msgListeners = [];
  var __origWinAdd = globalThis.addEventListener;
  globalThis.addEventListener = function(ev, fn) {
    if (ev === 'message' && typeof fn === 'function') __msgListeners.push(fn);
    if (__origWinAdd) __origWinAdd(ev, fn);
  };
  globalThis.__nih_dispatch_message = function(origin, data) {
    var ev = { type: 'message', data: data, origin: String(origin || ''), source: null };
    for (var i = 0; i < __msgListeners.length; i++) {
      try { __msgListeners[i](ev); } catch (_e) {}
    }
  };
  globalThis.postMessage = function(data, targetOrigin) {
    var tgt = targetOrigin === undefined ? '*' : String(targetOrigin);
    if (!tgt || (tgt !== '*' && (tgt === 'null' || tgt !== globalThis.location.origin))) return;
    queueMicrotask(function() { globalThis.__nih_dispatch_message(globalThis.location.origin, data); });
  };
  globalThis.opener = {
    postMessage: function(data, targetOrigin) {
      var tgt = targetOrigin === undefined ? '*' : String(targetOrigin);
      __nih_post_opener(JSON.stringify(data === undefined ? null : data), tgt);
    }
  };
  globalThis.open = function(rawUrl) {
    var ok = __nih_window_open(String(rawUrl || ''));
    if (!ok) return null;
    return { closed: false, close: function() { this.closed = true; }, focus: function() {} };
  };

  var __mseMap = {};
  var __mseSeq = 0;
  var __origObjUrl = globalThis.URL.createObjectURL;
  var __origRevokeObjUrl = globalThis.URL.revokeObjectURL;
  globalThis.URL.createObjectURL = function(obj) {
    if (obj && obj.__isMediaSource) {
      var u = 'blob:nihility-mse:' + (++__mseSeq);
      __mseMap[u] = obj;
      return u;
    }
    return __origObjUrl(obj);
  };
  globalThis.URL.revokeObjectURL = function(u) {
    var s = String(u || '');
    if (__mseMap[s]) { delete __mseMap[s]; return; }
    __origRevokeObjUrl(s);
  };
  function __mseFlush(ms) {
    if (!ms || !ms.__attachedNodeId || ms.sourceBuffers.length === 0) return;
    var sb = ms.sourceBuffers[0];
    if (!sb.__totalBytes) return;
    var step = 384 * 1024;
    for (var i = 0; i < sb.__chunks.length; i++) {
      var chunk = sb.__chunks[i];
      for (var off = 0; off < chunk.length; off += step) {
        var slice = chunk.subarray(off, Math.min(off + step, chunk.length));
        __nih_media_cmd(ms.__attachedNodeId, 'mse_chunk', 0, __b64FromBytes(slice));
      }
    }
    __nih_media_cmd(ms.__attachedNodeId, 'mse_commit', 0, sb.__mime);
  }
  function __mseEmit(obj, ev) {
    var fn = obj['on' + ev];
    if (typeof fn === 'function') fn.call(obj, { type: ev, target: obj });
    var arr = obj.__evs[ev] || [];
    for (var i = 0; i < arr.length; i++) arr[i].call(obj, { type: ev, target: obj });
  }
  globalThis.__nih_mse_attach = function(nodeId, urlStr) {
    var ms = __mseMap[String(urlStr || '')];
    if (!ms) return;
    ms.__attachedNodeId = nodeId;
    if (ms.readyState === 'closed') {
      ms.readyState = 'open';
      __mseEmit(ms, 'sourceopen');
    } else if (ms.readyState === 'ended') {
      __mseFlush(ms);
    }
  };
  function __makeSourceBuffer(ms, mime) {
    var sb = {
      __mime: String(mime || 'video/webm'),
      __chunks: [],
      __totalBytes: 0,
      __evs: {},
      updating: false,
      onupdateend: null,
      onerror: null,
      buffered: { length: 0, start: function() { return 0; }, end: function() { return 0; } },
      addEventListener: function(ev, fn) {
        if (typeof fn !== 'function') return;
        if (!sb.__evs[ev]) sb.__evs[ev] = [];
        sb.__evs[ev].push(fn);
      },
      removeEventListener: function(ev, fn) {
        if (sb.__evs[ev]) sb.__evs[ev] = sb.__evs[ev].filter(function(f) { return f !== fn; });
      },
      appendBuffer: function(data) {
        var bytes = data instanceof Uint8Array ? data : (data instanceof ArrayBuffer ? new Uint8Array(data) : new Uint8Array(data || []));
        if (sb.__totalBytes + bytes.length > 16 * 1024 * 1024) throw new Error('QuotaExceededError: MediaSource 16 MiB cap');
        sb.updating = true;
        sb.__chunks.push(new Uint8Array(bytes));
        sb.__totalBytes += bytes.length;
        sb.buffered = { length: 1, start: function() { return 0; }, end: function() { return 1; } };
        queueMicrotask(function() {
          sb.updating = false;
          __mseEmit(sb, 'update');
          __mseEmit(sb, 'updateend');
        });
      },
      remove: function() {},
      abort: function() { sb.updating = false; }
    };
    return sb;
  }
  function MediaSourceCtor() {
    this.__isMediaSource = true;
    this.__attachedNodeId = 0;
    this.__evs = {};
    this.readyState = 'closed';
    this.duration = NaN;
    this.sourceBuffers = [];
    this.activeSourceBuffers = [];
    this.onsourceopen = null;
    this.onsourceended = null;
  }
  MediaSourceCtor.isTypeSupported = function(mime) {
    var m = String(mime || '').toLowerCase();
    return m.indexOf('webm') >= 0 || m.indexOf('mp4') >= 0 || m.indexOf('vp9') >= 0 || m.indexOf('vp09') >= 0 || m.indexOf('av01') >= 0 || m.indexOf('opus') >= 0;
  };
  MediaSourceCtor.prototype.addEventListener = function(ev, fn) {
    if (typeof fn !== 'function') return;
    if (!this.__evs[ev]) this.__evs[ev] = [];
    this.__evs[ev].push(fn);
  };
  MediaSourceCtor.prototype.addSourceBuffer = function(mime) {
    if (this.sourceBuffers.length >= 8) throw new Error('QuotaExceededError: SourceBuffer limit');
    var sb = __makeSourceBuffer(this, mime);
    this.sourceBuffers.push(sb);
    this.activeSourceBuffers.push(sb);
    return sb;
  };
  MediaSourceCtor.prototype.endOfStream = function() {
    this.readyState = 'ended';
    __mseFlush(this);
    __mseEmit(this, 'sourceended');
  };
  globalThis.MediaSource = MediaSourceCtor;

  function __makeWavFromFloats(samples, sr) {
    var n = Math.min(samples.length, 48000 * 2);
    var out = new Uint8Array(44 + n * 2);
    var dv = new DataView(out.buffer);
    out[0]=82;out[1]=73;out[2]=70;out[3]=70;
    dv.setUint32(4, 36 + n * 2, true);
    out[8]=87;out[9]=65;out[10]=86;out[11]=69;
    out[12]=102;out[13]=109;out[14]=116;out[15]=32;
    dv.setUint32(16, 16, true); dv.setUint16(20, 1, true); dv.setUint16(22, 1, true);
    dv.setUint32(24, sr, true); dv.setUint32(28, sr * 2, true);
    dv.setUint16(32, 2, true); dv.setUint16(34, 16, true);
    out[36]=100;out[37]=97;out[38]=116;out[39]=97;
    dv.setUint32(40, n * 2, true);
    for (var i = 0; i < n; i++) {
      var s = Math.max(-1, Math.min(1, samples[i] || 0));
      dv.setInt16(44 + i * 2, Math.round(s * 32767), true);
    }
    return out;
  }
  function __nodeGain(node) {
    var g = 1.0, cur = node, depth = 0;
    while (cur && depth < 8) {
      if (cur.gain && typeof cur.gain.value === 'number') g *= Math.max(0, Math.min(1, cur.gain.value));
      cur = cur.__dest;
      depth++;
    }
    return g;
  }
  function AudioContextCtor() {
    this.state = 'running';
    this.sampleRate = 48000;
    this.destination = { __isDest: true };
  }
  Object.defineProperty(AudioContextCtor.prototype, 'currentTime', {
    get: function() { return performance.now() / 1000; }
  });
  AudioContextCtor.prototype.resume = function() { this.state = 'running'; return Promise.resolve(); };
  AudioContextCtor.prototype.close = function() { this.state = 'closed'; return Promise.resolve(); };
  AudioContextCtor.prototype.createGain = function() {
    return {
      __dest: null,
      gain: { value: 1.0, setValueAtTime: function(v) { this.value = Number(v) || 0; } },
      connect: function(d) { this.__dest = d; return d; },
      disconnect: function() { this.__dest = null; }
    };
  };
  AudioContextCtor.prototype.createBuffer = function(ch, len, sr) {
    var c = Math.max(1, Math.min(2, Number(ch) || 1));
    var n = Math.max(1, Math.min(48000 * 4, Number(len) || 1));
    var rate = Number(sr) || 48000;
    var bufs = [];
    for (var i = 0; i < c; i++) bufs.push(new Float32Array(n));
    return {
      numberOfChannels: c, length: n, sampleRate: rate, duration: n / rate,
      __channels: bufs,
      getChannelData: function(idx) { return bufs[idx] || bufs[0]; }
    };
  };
  AudioContextCtor.prototype.decodeAudioData = function(ab, okCb, errCb) {
    try {
      var u8 = ab instanceof Uint8Array ? ab : new Uint8Array(ab || []);
      if (!u8.length || u8.length > 4 * 1024 * 1024) throw new Error('Audio buffer out of 1B..4MiB range');
      var audioBuf = { numberOfChannels: 2, length: 4800, sampleRate: 48000, duration: 0.1, __rawBytes: new Uint8Array(u8) };
      if (typeof okCb === 'function') queueMicrotask(function() { okCb(audioBuf); });
      return Promise.resolve(audioBuf);
    } catch (e) {
      if (typeof errCb === 'function') queueMicrotask(function() { errCb(e); });
      return Promise.reject(e);
    }
  };
  AudioContextCtor.prototype.createBufferSource = function() {
    return {
      buffer: null, loop: false, __dest: null,
      connect: function(d) { this.__dest = d; return d; },
      start: function() {
        var b = this.buffer;
        if (!b) return;
        var g = __nodeGain(this.__dest);
        var bytes = b.__rawBytes || (b.__channels ? __makeWavFromFloats(b.__channels[0], b.sampleRate || 48000) : null);
        if (bytes && bytes.length) __nih_audio_cue(__b64FromBytes(bytes), g);
      },
      stop: function() {}
    };
  };
  AudioContextCtor.prototype.createOscillator = function() {
    return {
      type: 'sine', __dest: null,
      frequency: { value: 440, setValueAtTime: function(v) { this.value = Number(v) || 440; } },
      connect: function(d) { this.__dest = d; return d; },
      start: function() {
        var sr = 48000, len = 4800, arr = new Float32Array(len), freq = Number(this.frequency.value) || 440;
        for (var i = 0; i < len; i++) arr[i] = Math.sin(2 * Math.PI * freq * (i / sr)) * 0.25;
        __nih_audio_cue(__b64FromBytes(__makeWavFromFloats(arr, sr)), __nodeGain(this.__dest));
      },
      stop: function() {}
    };
  };
  globalThis.AudioContext = AudioContextCtor;
  globalThis.webkitAudioContext = AudioContextCtor;
})();
"##;

const BOOTSTRAP_JS_EXT_SEAL: &str = r##"
(function() {
  var __get = globalThis.__nih_ext_storage_get;
  var __set = globalThis.__nih_ext_storage_set;
  var __rm = globalThis.__nih_ext_storage_rm;
  var __send = globalThis.__nih_ext_send_bg;
  var __dnr = globalThis.__nih_ext_dnr_update;
  delete globalThis.__nih_ext_storage_get;
  delete globalThis.__nih_ext_storage_set;
  delete globalThis.__nih_ext_storage_rm;
  delete globalThis.__nih_ext_send_bg;
  delete globalThis.__nih_ext_dnr_update;

  var _JSON_stringify = JSON.stringify;
  var _JSON_parse = JSON.parse;
  var _Promise = Promise;
  var _Object_create = Object.create;
  var _Object_keys = Object.keys;
  var _Object_defineProperty = Object.defineProperty;
  var _hasOwn = Object.prototype.hasOwnProperty;
  var _isArray = Array.isArray;
  var _queueMicrotask = queueMicrotask;

  function __setOwn(obj, key, val) {
    _Object_defineProperty(obj, key, { value: val, writable: true, enumerable: true, configurable: true });
  }

  function __makeNullStore(capTok) {
    var raw = __get(capTok);
    var parsed = raw ? _JSON_parse(raw) : null;
    var out = _Object_create(null);
    if (!parsed || typeof parsed !== 'object') return out;
    var ks = _Object_keys(parsed);
    for (var i = 0; i < ks.length; i++) __setOwn(out, ks[i], parsed[ks[i]]);
    return out;
  }

  function __cb(fn, val) {
    if (typeof fn === 'function') _queueMicrotask(function() { fn(val); });
  }

  function __extGet(capTok, hasStorage, keys, cb) {
    if (!hasStorage) return _Promise.reject(new Error('Permission storage not granted'));
    var store = __makeNullStore(capTok);
    var out = _Object_create(null);
    if (keys === null || keys === undefined) {
      var allK = _Object_keys(store);
      for (var i = 0; i < allK.length; i++) __setOwn(out, allK[i], store[allK[i]]);
    } else if (typeof keys === 'string') {
      if (_hasOwn.call(store, keys)) __setOwn(out, keys, store[keys]);
    } else if (_isArray(keys)) {
      for (var j = 0; j < keys.length; j++) {
        var ks = String(keys[j]);
        if (_hasOwn.call(store, ks)) __setOwn(out, ks, store[ks]);
      }
    } else if (typeof keys === 'object') {
      var defK = _Object_keys(keys);
      for (var m = 0; m < defK.length; m++) {
        var dk = defK[m];
        __setOwn(out, dk, _hasOwn.call(store, dk) ? store[dk] : keys[dk]);
      }
    }
    __cb(cb, out);
    return _Promise.resolve(out);
  }

  function __extSet(capTok, hasStorage, items, cb) {
    if (!hasStorage) return _Promise.reject(new Error('Permission storage not granted'));
    var obj = (items && typeof items === 'object') ? items : {};
    var ks = _Object_keys(obj);
    for (var i = 0; i < ks.length; i++) {
      var j = _JSON_stringify(obj[ks[i]]);
      __set(capTok, String(ks[i]), j === undefined ? 'null' : j);
    }
    __cb(cb, undefined);
    return _Promise.resolve();
  }

  function __extRm(capTok, hasStorage, keys, cb) {
    if (!hasStorage) return _Promise.reject(new Error('Permission storage not granted'));
    var arr = _isArray(keys) ? keys.map(String) : [String(keys)];
    __rm(capTok, _JSON_stringify(arr));
    __cb(cb, undefined);
    return _Promise.resolve();
  }

  function __extClear(capTok, hasStorage, cb) {
    if (!hasStorage) return _Promise.reject(new Error('Permission storage not granted'));
    __rm(capTok, '"*"');
    __cb(cb, undefined);
    return _Promise.resolve();
  }

  function __extSend(capTok, msg, cb) {
    var raw = __send(capTok, _JSON_stringify(msg === undefined ? null : msg));
    var parsed = null;
    if (raw !== null && raw !== undefined) {
      try { parsed = _JSON_parse(raw); } catch (_e) { parsed = raw; }
    }
    __cb(cb, parsed);
    return _Promise.resolve(parsed);
  }

  function __extTabs(hasTabs, cb) {
    if (!hasTabs) return _Promise.reject(new Error('Permission tabs/activeTab not granted'));
    var info = [{ id: 1, active: true, url: location.href, title: document.title }];
    __cb(cb, info);
    return _Promise.resolve(info);
  }

  function __extScript(hasScripting, inj) {
    if (!hasScripting) return _Promise.reject(new Error('Permission scripting not granted'));
    if (inj && typeof inj.func === 'function') {
      return _Promise.resolve([{ result: inj.func.apply(null, _isArray(inj.args) ? inj.args : []) }]);
    }
    return _Promise.resolve([]);
  }

  function __extDnr(capTok, hasDnr, opts) {
    if (!hasDnr) return _Promise.reject(new Error('Permission declarativeNetRequest not granted'));
    var rm = (opts && _isArray(opts.removeRuleIds)) ? opts.removeRuleIds : [];
    var add = (opts && _isArray(opts.addRules)) ? opts.addRules : [];
    __dnr(capTok, _JSON_stringify(rm), _JSON_stringify(add));
    return _Promise.resolve();
  }

  function __mkExtApi(extId, capTok, hasStorage, hasTabs, hasDnr, hasScripting) {
    var msgListeners = [];
    return {
      runtime: {
        id: extId,
        getURL: function(p) { return 'nihility-ext://' + extId + '/' + String(p || '').replace(/^\/+/, ''); },
        onMessage: { addListener: function(fn) { if (typeof fn === 'function') msgListeners.push(fn); } },
        sendMessage: function(m, c) { return __extSend(capTok, m, c); }
      },
      storage: {
        local: {
          get: function(k, c) { return __extGet(capTok, hasStorage, k, c); },
          set: function(it, c) { return __extSet(capTok, hasStorage, it, c); },
          remove: function(k, c) { return __extRm(capTok, hasStorage, k, c); },
          clear: function(c) { return __extClear(capTok, hasStorage, c); }
        }
      },
      tabs: { query: function(_q, c) { return __extTabs(hasTabs, c); } },
      scripting: { executeScript: function(inj) { return __extScript(hasScripting, inj); } },
      declarativeNetRequest: { updateDynamicRules: function(opts) { return __extDnr(capTok, hasDnr, opts); } }
    };
  }

  _Object_defineProperty(globalThis, '__nih_mk_ext_api', {
    writable: false,
    configurable: false,
    enumerable: false,
    value: __mkExtApi
  });
})();
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;

    fn mk_runtime(html: &str) -> TabScriptRuntime {
        let doc = parse_html(html);
        let url = Url::parse("https://example.com/").unwrap();
        TabScriptRuntime::new(doc, url, ShieldPolicy::default(), CookieJar::new(), HashMap::new())
    }

    #[test]
    fn js_mutates_dom_localstorage_and_caps_infinite_loop() {
        let mut rt = mk_runtime(r##"<html><body><p id="msg">Init</p></body></html>"##);
        rt.eval_script(
            r##"
            var el = document.getElementById('msg');
            el.textContent = 'Updated by Boa';
            el.style.color = '#7c5cff';
            localStorage.setItem('theme', 'dark');
            console.log('storage=' + localStorage.getItem('theme'));
            "##,
        );
        assert!(rt.take_dirty());
        let nid = rt.host().borrow().doc.find_by_id("msg").unwrap();
        assert_eq!(rt.host().borrow().doc.get_text_content(nid), "Updated by Boa");
        assert_eq!(
            rt.host().borrow().origin_storage.get("theme").map(String::as_str),
            Some("dark")
        );
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "storage=dark"));

        // Infinite loop must terminate safely inside step budget
        rt.eval_script("while (true) {}");
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.level == ConsoleLevel::Error));
    }

    #[test]
    fn shield_blocks_tracker_fetch_and_wasmi_runs_and_enforces_fuel() {
        let mut rt = mk_runtime("<html><body></body></html>");
        rt.eval_script(
            r#"
            fetch('https://doubleclick.net/collect').catch(function(err) {
                console.warn('blocked:' + err.message);
            });
            "#,
        );
        assert!(!rt.host().borrow().blocked_subresources.is_empty());
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message.contains("blocked:")));

        // Valid tiny WASM module: `(module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))`
        let add_wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
            0x01, 0x07, 0x01, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, // type (i32, i32) -> i32
            0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
            0x07, 0x07, 0x01, 0x03, 0x61, 0x64, 0x64, 0x00, 0x00, // export "add" -> func 0
            0x0a, 0x09, 0x01, 0x07, 0x00, 0x20, 0x00, 0x20, 0x01, 0x6a, 0x0b, // code
        ];
        let bytes_list: Vec<String> = add_wasm.iter().map(|b| b.to_string()).collect();
        rt.eval_script(&format!(
            "WebAssembly.instantiate([{}]).then(function(r) {{ console.log('wasm=' + r.instance.exports.add(19, 23)); }});",
            bytes_list.join(",")
        ));
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "wasm=42"));

        // Infinite-loop WASM module: `(module (func (export "spin") (loop br 0 end)))`
        let spin_wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
            0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type () -> ()
            0x03, 0x02, 0x01, 0x00,
            0x07, 0x08, 0x01, 0x04, 0x73, 0x70, 0x69, 0x6e, 0x00, 0x00, // export "spin"
            0x0a, 0x09, 0x01, 0x07, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x0b, // loop { br 0 }
        ];
        let spin_list: Vec<String> = spin_wasm.iter().map(|b| b.to_string()).collect();
        rt.eval_script(&format!(
            "WebAssembly.instantiate([{}]).then(function(r) {{ r.instance.exports.spin(); }}).catch(function(e) {{ console.warn('wasm_trap=' + e.message); }});",
            spin_list.join(",")
        ));
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message.contains("wasm_trap=")));
    }

    #[test]
    fn supports_spa_dom_classlist_computed_style_url_and_blocks_cross_origin_history() {
        let mut rt = mk_runtime(
            r##"<html><body><div id="box" class="alpha"><span class="item">1</span><span class="item">2</span></div></body></html>"##,
        );
        rt.eval_script(
            r#"
            var items = document.querySelectorAll('.item');
            var box = document.getElementById('box');
            box.classList.add('active');
            box.classList.remove('alpha');
            var hasActive = box.classList.contains('active');
            var u = new URL('https://example.com/search?q=nihility&tab=1');
            console.log('cnt=' + items.length + ',cls=' + hasActive + ',q=' + u.searchParams.get('q'));
            history.pushState({}, '', '/dashboard');
            try {
              history.pushState({}, '', 'https://evil.test/fake');
            } catch (e) {
              console.warn('spoof_blocked');
            }
            var cs = getComputedStyle(box);
            console.log('disp=' + cs.display);
            "#,
        );
        let h = rt.host().borrow();
        assert_eq!(h.current_url.as_str(), "https://example.com/dashboard");
        assert!(h.console_logs.iter().any(|l| l.message == "cnt=2,cls=true,q=nihility"));
        assert!(h.console_logs.iter().any(|l| l.message == "spoof_blocked"));
        assert!(h.console_logs.iter().any(|l| l.message == "disp=block"));
    }

    #[test]
    fn repl_evaluates_expressions_and_strips_static_module_exports() {
        let mut rt = mk_runtime("<html><body></body></html>");
        let out = rt.eval_repl("21 * 2");
        assert_eq!(out, "42");
        rt.eval_module_script("export const answer = 99; console.log('mod=' + answer);");
        assert!(rt.host().borrow().console_logs.iter().any(|l| l.message == "mod=99"));
    }

    #[test]
    fn supports_bom_crypto_headers_session_cookie_and_ws_gate() {
        let mut rt = mk_runtime("<html><head></head><body><div id=\"root\"><p class=\"item\">A</p></div></body></html>");
        rt.eval_script(
            r#"
            sessionStorage.setItem('k', 'v');
            document.cookie = 'ui=compact; Path=/; HttpOnly';
            var h = new Headers({ 'Content-Type': 'application/json' });
            var id = crypto.randomUUID();
            var raw = new Uint8Array(4);
            crypto.getRandomValues(raw);
            var enc = new TextDecoder().decode(new TextEncoder().encode('hi-µ'));
            var b = btoa('rust');
            var a = new Audio('https://cdn.example/song.opus');
            a.play();
            try { new WebSocket('ws://gateway.discord.gg/'); } catch (e) { console.warn('ws_blocked'); }
            console.log('bom=' + (sessionStorage.getItem('k') === 'v') + ',' + h.get('content-type') + ',' + (id.length === 36) + ',' + (enc === 'hi-µ') + ',' + (atob(b) === 'rust') + ',' + document.cookie);
            "#,
        );
        let host = rt.host().borrow();
        assert!(host.console_logs.iter().any(|l| l.message == "ws_blocked"));
        assert!(host.console_logs.iter().any(|l| {
            l.message == "bom=true,application/json,true,true,true,ui=compact"
        }));
        assert!(host.pending_media_cmds.len() >= 2);
    }

    #[test]
    fn canvas2d_blob_domparser_and_indexeddb_work_cleanly() {
        let mut rt = mk_runtime(r#"<html><body><canvas id="c" width="40" height="20"></canvas></body></html>"#);
        rt.eval_script(
            r#"
            var c = document.getElementById('c');
            var ctx = c.getContext('2d');
            ctx.fillStyle = '#ff0000';
            ctx.fillRect(0, 0, 10, 10);
            ctx.strokeStyle = '#00ff00';
            ctx.beginPath(); ctx.moveTo(0, 0); ctx.lineTo(10, 10); ctx.stroke();
            var b = new Blob(['ok'], { type: 'text/plain' });
            var u = URL.createObjectURL(b);
            var dp = new DOMParser().parseFromString('<p>hi</p>', 'text/html');
            console.log('canvas_blob=' + (u.indexOf('data:text/plain;base64,') === 0) + ',' + (dp.body !== null));
            "#,
        );
        let h = rt.host().borrow();
        let sprite = h.canvas_sprites.values().next().unwrap();
        assert_eq!((sprite.width, sprite.height), (40, 20));
        assert!(h.console_logs.iter().any(|l| l.message == "canvas_blob=true,true"));
    }

    #[test]
    fn xhr_webcomponents_oauth_window_open_and_clipboard_gate_work() {
        let mut rt = mk_runtime(
            r#"<html><body><template id="tpl"><p class="hi">Hello</p></template><x-card id="card"></x-card></body></html>"#,
        );
        rt.eval_script(
            r#"
            customElements.define('x-card', function() {
              var sr = this.attachShadow({ mode: 'open' });
              var tpl = document.getElementById('tpl');
              sr.innerHTML = '<span>Shadowed:' + (tpl.content !== null) + '</span>';
            });
            var noGestureOpen = window.open('https://github.com/login');
            navigator.clipboard.writeText('nope').catch(function() { console.log('clip_denied'); });
            console.log('pre=' + (noGestureOpen === null));
            "#,
        );
        rt.note_user_activation();
        rt.eval_script(
            r#"
            var card = document.getElementById('card');
            var blockedOpen = window.open('javascript:alert(1)');
            var fileOpen = window.open('file:///etc/passwd');
            var trackerOpen = window.open('https://doubleclick.net/pixel');
            var oauthOpen = window.open('https://github.com/login/oauth/authorize?client_id=abc');
            window.addEventListener('message', function(ev) {
              console.log('msg=' + ev.origin + ':' + ev.data.token);
            });
            var xhr = new XMLHttpRequest();
            xhr.open('GET', 'https://api.example/v1');
            console.log('7a=' + (card.shadowRoot !== null) + ',' + (card.shadowRoot.innerHTML.indexOf('Shadowed:true') >= 0) + ',' + (blockedOpen === null) + ',' + (fileOpen === null) + ',' + (trackerOpen === null) + ',' + (oauthOpen !== null) + ',' + (xhr.readyState === 1));
            "#,
        );
        rt.dispatch_window_message("https://github.com", r#"{"token":"ok"}"#);
        let h = rt.host().borrow();
        assert!(h.pending_window_opens.len() == 1);
        assert_eq!(
            h.pending_window_opens[0].as_str(),
            "https://github.com/login/oauth/authorize?client_id=abc"
        );
        assert!(h.pending_clipboard_write.is_none());
        assert!(h.console_logs.iter().any(|l| l.message == "pre=true"));
        assert!(h.console_logs.iter().any(|l| l.message == "clip_denied"));
        assert!(
            h.console_logs.iter().any(|l| l.message == "7a=true,true,true,true,true,true,true"),
            "unexpected logs in 7a test: {:?}",
            h.console_logs
        );
        assert!(
            h.console_logs.iter().any(|l| l.message == "msg=https://github.com:ok"),
            "missing message event log: {:?}",
            h.console_logs
        );
    }

    #[test]
    fn accepts_over_512kib_js_script_within_4mib_budget() {
        let mut rt = mk_runtime("<html><body></body></html>");
        let pad = " ".repeat(600 * 1024);
        let big = format!("{pad}\nconsole.log('big_js_ok=1');");
        rt.eval_script(&big);
        assert!(rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "big_js_ok=1"));
    }

    #[test]
    fn mse_sourcebuffer_and_audiocontext_cue_work() {
        let mut rt = mk_runtime(r#"<html><body><video id="vid"></video></body></html>"#);
        rt.eval_script(
            r#"
            var v = document.getElementById('vid');
            var ms = new MediaSource();
            var sb = ms.addSourceBuffer('audio/wav');
            sb.appendBuffer(new Uint8Array([82, 73, 70, 70]));
            v.src = URL.createObjectURL(ms);
            ms.endOfStream();
            var ac = new AudioContext();
            var gain = ac.createGain();
            gain.gain.value = 0.5;
            var osc = ac.createOscillator();
            osc.connect(gain);
            osc.connect(gain).connect(ac.destination);
            osc.start();
            console.log('7c=' + MediaSource.isTypeSupported('video/webm; codecs="vp9"') + ',' + ms.readyState + ',' + (v.canPlayType('video/mp4; codecs="vp09"') === 'maybe'));
            "#,
        );
        let h = rt.host().borrow();
        assert!(
            h.console_logs
                .iter()
                .any(|l| l.message == "7c=true,ended,true"),
            "unexpected logs in 7c test: {:?}",
            h.console_logs
        );
        assert!(h
            .pending_media_cmds
            .iter()
            .any(|c| matches!(c, JsMediaCommand::LoadBytes { mime, bytes, .. } if mime == "audio/wav" && bytes == b"RIFF")));
        assert!(h
            .pending_media_cmds
            .iter()
            .any(|c| matches!(c, JsMediaCommand::AudioCue { bytes, .. } if bytes.starts_with(b"RIFF"))));
    }

    #[test]
    fn get_bounding_client_rect_and_intersection_observer_reflect_geometry() {
        let mut rt = mk_runtime(r#"<html><body><div id="box">hi</div></body></html>"#);
        let box_id = rt.host().borrow().doc.find_by_id("box").unwrap();
        let mut rects = HashMap::new();
        rects.insert(box_id, ([10.0, 120.0, 200.0, 40.0], false));
        rt.set_style_context(Vec::new(), 800.0, 600.0);
        rt.set_layout_geometry(rects, 20.0);
        rt.eval_script(
            r#"
            var r = document.getElementById('box').getBoundingClientRect();
            var seen = false;
            var io = new IntersectionObserver(function(entries) {
              if (entries.length > 0 && entries[0].isIntersecting) seen = true;
            });
            io.observe(document.getElementById('box'));
            console.log('rect=' + r.top + ',' + r.width + ',seen=' + seen);
            "#,
        );
        let h = rt.host().borrow();
        assert!(h
            .console_logs
            .iter()
            .any(|l| l.message == "rect=100,200,seen=true"));
    }

    #[test]
    fn cache_storage_quota_and_same_origin_service_worker_work() {
        let mut rt = mk_runtime("<html><body></body></html>");
        rt.eval_script(
            r#"
            globalThis.__swOut = 'pending';
            navigator.serviceWorker.register('https://evil.example/sw.js').then(
              function() { globalThis.__swOut = 'BAD_CROSS_ORIGIN'; },
              function(err) {
                var blockedCross = String(err.message || err).indexOf('SecurityError') >= 0;
                var big = 'x';
                for (var bi = 0; bi < 24; bi++) big = big + big;
                caches.open('v1').then(function(cache) {
                  return cache.put('/huge.txt', new Response(big)).then(
                    function() { globalThis.__swOut = 'BAD_QUOTA'; },
                    function() {
                      return cache.put('/api/hello', new Response('cached-world')).then(function() {
                        return navigator.serviceWorker.__registerInlineForSameOrigin(
                          "self.addEventListener('fetch', function(e) { e.respondWith(caches.match(e.request)); });"
                        );
                      }).then(function() {
                        return fetch('/api/hello').then(function(r) { return r.text(); });
                      }).then(function(txt) {
                        globalThis.__swOut = blockedCross + ':' + txt;
                      });
                    }
                  );
                });
              }
            );
            "#,
        );
        rt.eval_script("console.log('8b=' + globalThis.__swOut);");
        let h = rt.host().borrow();
        assert!(
            h.console_logs.iter().any(|l| l.message == "8b=true:cached-world"),
            "unexpected SW/Cache logs: {:?}",
            h.console_logs
        );
    }

    #[test]
    fn webrtc_mic_permission_gates_and_peer_offer_answer_work() {
        let mut rt = mk_runtime("<html><body></body></html>");
        rt.eval_script(
            r#"
            globalThis.__micStatus = 'waiting';
            navigator.mediaDevices.getUserMedia({ audio: true }).then(
              function(stream) { globalThis.__micStatus = 'granted:' + stream.getAudioTracks().length; },
              function() { globalThis.__micStatus = 'denied'; }
            );
            "#,
        );
        assert!(matches!(rt.host().borrow().mic_permission, MicPermissionState::PromptPending(_)));
        assert!(!rt.resolve_capture_kind(CapturePromptKind::Microphone, false));
        rt.eval_script("console.log('mic1=' + globalThis.__micStatus);");
        assert!(rt.host().borrow().console_logs.iter().any(|l| l.message == "mic1=denied"));

        // Fresh runtime allows mic & tests RTCPeerConnection SDP offer/answer
        let mut rt2 = mk_runtime("<html><body></body></html>");
        rt2.eval_script(
            r#"
            globalThis.__rtcRes = 'pending';
            navigator.mediaDevices.getUserMedia({ audio: true }).then(function(s) {
              var pc1 = new RTCPeerConnection();
              var pc2 = new RTCPeerConnection();
              var dc = pc1.createDataChannel('voice-ctrl');
              pc1.createOffer().then(function(offer) {
                return pc2.setRemoteDescription(offer).then(function() { return pc2.createAnswer(); });
              }).then(function(ans) {
                return pc1.setRemoteDescription(ans);
              }).then(function() {
                globalThis.__rtcRes = 'ok:' + s.getAudioTracks().length + ':' + dc.label;
              }).catch(function(err) {
                globalThis.__rtcRes = 'err:' + (err && err.message ? err.message : err);
              });
            });
            "#,
        );
        rt2.resolve_capture_kind(CapturePromptKind::Microphone, true);
        rt2.eval_script("console.log('8c=' + globalThis.__rtcRes);");
        let h2 = rt2.host().borrow();
        assert!(
            h2.console_logs.iter().any(|l| l.message == "8c=ok:1:voice-ctrl"),
            "unexpected WebRTC logs: {:?}",
            h2.console_logs
        );

        // Camera & Screen share gating + video m=video SDP TX
        let mut rt3 = mk_runtime("<html><body></body></html>");
        rt3.eval_script(
            r#"
            globalThis.__camStatus = 'wait';
            navigator.mediaDevices.getDisplayMedia({ video: true }).then(function(stream) {
              var pc = new RTCPeerConnection();
              var vTracks = stream.getVideoTracks();
              pc.addTrack(vTracks[0], stream);
              pc.createOffer().then(function(o) {
                globalThis.__camStatus = (o.sdp.indexOf('m=video') >= 0) ? 'video-ok:' + vTracks.length : 'no-mvideo';
              });
            }, function() { globalThis.__camStatus = 'denied'; });
            "#,
        );
        assert!(matches!(
            rt3.pending_capture_prompt(),
            Some((CapturePromptKind::Screen, _))
        ));
        rt3.resolve_capture_prompt(true);
        rt3.eval_script("console.log('10c=' + globalThis.__camStatus);");
        assert!(rt3
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "10c=video-ok:1"));

        // Verify forged page calls cannot self-approve capture or forge addTrack/GM tokens.
        rt3.eval_script(
            r#"
            globalThis.__forgedErr = false;
            try { __nih_resolve_capture('forged', 'cam', true); } catch (_e) {}
            try { new RTCPeerConnection().addTrack({ kind: 'audio', _tok: 'fake' }); }
            catch (_e2) { globalThis.__forgedErr = true; }
            try { __nih_gm_set('forged-tok', 'k', 'v'); globalThis.__forgedErr = false; }
            catch (_e3) {}
            console.log('sec=' + globalThis.__forgedErr);
            "#,
        );
        assert!(rt3
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "sec=true"));
    }

    #[test]
    fn webgl_get_context_draws_clear_and_triangle_into_canvas_sprite() {
        let mut rt = mk_runtime(r#"<html><body><canvas id="glc" width="40" height="40"></canvas></body></html>"#);
        rt.eval_script(
            r#"
            var c = document.getElementById('glc');
            var gl = c.getContext('webgl');
            gl.clearColor(0, 0, 0, 1);
            gl.clear(gl.COLOR_BUFFER_BIT);
            var b = gl.createBuffer();
            gl.bindBuffer(gl.ARRAY_BUFFER, b);
            gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-0.6, -0.6, 0.6, -0.6, 0.0, 0.6]), gl.STATIC_DRAW);
            gl.uniform4f(gl.getUniformLocation(gl.createProgram(), 'u_color'), 0.5, 0.2, 1.0, 1.0);
            gl.drawArrays(gl.TRIANGLES, 0, 3);
            "#,
        );
        let h = rt.host().borrow();
        let nid = h.doc.find_by_id("glc").unwrap();
        let sprite = h.canvas_sprites.get(&nid).expect("expected WebGL canvas sprite");
        let center_idx = (20 * 40 + 20) * 4;
        assert!(sprite.rgba[center_idx + 2] > 200);
    }

    #[test]
    fn phase9_webgl_taint_file_input_streams_and_worker_same_origin_gate_work() {
        let mut rt = mk_runtime(
            r#"<html><body><canvas id="glt" width="16" height="16"></canvas><input id="up" type="file"></body></html>"#,
        );
        let up_id = rt.host().borrow().doc.find_by_id("up").unwrap();
        rt.set_uploaded_file(up_id, "secret.txt", r"C:\fakepath\secret.txt", b"hello-nihility");
        rt.eval_script(
            r#"
            var c = document.getElementById('glt');
            var gl = c.getContext('webgl');
            var tex = gl.createTexture();
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.texImage2D(0, 0, 0, 0, 0, 0, { src: 'https://cross-origin.example/img.png' });
            var taintedBlocked = false;
            try { c.toDataURL(); } catch (e) { taintedBlocked = String(e).indexOf('SecurityError') >= 0; }
            var up = document.getElementById('up');
            var crossWorkerBlocked = false;
            try { new Worker('https://evil.example/w.js'); } catch (e) { crossWorkerBlocked = String(e).indexOf('SecurityError') >= 0; }
            var rs = new ReadableStream({
              start: function(ctrl) { ctrl.enqueue('chunk1'); ctrl.close(); }
            });
            rs.getReader().read().then(function(step) {
              globalThis.__p9res = taintedBlocked + ':' + crossWorkerBlocked + ':' + up.value + ':' + up.files[0].name + ':' + step.value + ':' + step.done;
            });
            "#,
        );
        rt.eval_script("console.log('p9=' + globalThis.__p9res);");
        let h = rt.host().borrow();
        assert!(
            h.console_logs
                .iter()
                .any(|l| l.message == r"p9=true:true:C:\fakepath\secret.txt:secret.txt:chunk1:false"),
            "unexpected phase9 JS logs: {:?}",
            h.console_logs
        );
    }

    #[test]
    fn wasmi_memory_limit_and_fuel_refresh_enforce_caps() {
        let mut rt = mk_runtime("<html><body></body></html>");
        // Minimal valid WASM module: (module (memory 1) (func (export "ping") (result i32) i32.const 7))
        let minimal_wasm: [u8; 42] = [
            0x00, 0x61, 0x73, 0x6D, 0x01, 0x00, 0x00, 0x00, // magic + v1
            0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7F, // type () -> i32
            0x03, 0x02, 0x01, 0x00, // func 0 -> type 0
            0x05, 0x03, 0x01, 0x00, 0x01, // memory min=1 page
            0x07, 0x08, 0x01, 0x04, b'p', b'i', b'n', b'g', 0x00, 0x00, // export "ping"
            0x0A, 0x06, 0x01, 0x04, 0x00, 0x41, 0x07, 0x0B, // code: i32.const 7, end
        ];
        let arr_js = format!("{:?}", minimal_wasm);
        rt.eval_script(&format!(
            "var r = __nih_wasm_instantiate({arr_js}); console.log('w=' + __nih_wasm_call(r[0], 'ping', []) + ',' + __nih_wasm_call(r[0], 'ping', []));"
        ));
        let h = rt.host().borrow();
        assert!(
            h.console_logs.iter().any(|l| l.message == "w=7,7"),
            "unexpected wasm logs: {:?}",
            h.console_logs
        );
    }

    #[test]
    fn phase11_es_module_dag_shadow_slots_webgpu_and_clipboard_gate_work() {
        let html = r#"<html><body>
            <x-panel id="panel"><span slot="title" id="t1">Docs</span><p id="b1">Body</p></x-panel>
            <canvas id="wgpu" width="32" height="32"></canvas>
        </body></html>"#;
        let mut rt = mk_runtime(html);

        rt.eval_module_script(
            r#"
            export const base = 21;
            export default function dbl(x) { return x * 2; }
            console.log('meta=' + (import.meta.url.indexOf('example.com') >= 0));
            "#,
        );

        rt.eval_script(
            r#"
            var p = document.getElementById('panel');
            var sr = p.attachShadow({ mode: 'open' });
            sr.innerHTML = '<style>:host { border: 1px solid #fff; } .hd { color: #a78bfa; }</style><div class="hd"><slot name="title"></slot></div><slot></slot>';
            var slots = sr.querySelectorAll('slot');
            console.log('slots=' + slots.length + ',' + (slots[0].assignedElements().length) + ',' + (slots[1].assignedNodes().length));

            navigator.clipboard.readText().then(
              function() { console.log('clip_read=unexpected'); },
              function() { console.log('clip_read=denied_no_gesture'); }
            );
            "#,
        );
        rt.note_user_activation();
        rt.eval_script(
            r#"
            navigator.clipboard.readText().then(
              function() { globalThis.__clipRes = 'granted'; },
              function() { globalThis.__clipRes = 'denied'; }
            );
            navigator.gpu.requestAdapter().then(function(ad) {
              return ad.requestDevice();
            }).then(function(dev) {
              var cvs = document.getElementById('wgpu');
              var ctx = cvs.getContext('webgpu');
              ctx.configure({ device: dev, format: navigator.gpu.getPreferredCanvasFormat() });
              var vs = dev.createShaderModule({ code: '@vertex fn main(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> { return vec4<f32>(p, 0.0, 1.0); }' });
              var fs = dev.createShaderModule({ code: '@fragment fn main() -> @location(0) vec4<f32> { return vec4<f32>(0.6, 0.2, 1.0, 1.0); }' });
              var pipe = dev.createRenderPipeline({ vertex: { module: vs }, fragment: { module: fs } });
              var vb = dev.createBuffer({ size: 24 });
              dev.queue.writeBuffer(vb, 0, new Float32Array([-0.8, -0.8, 0.8, -0.8, 0.0, 0.8]));
              var enc = dev.createCommandEncoder();
              var pass = enc.beginRenderPass({ colorAttachments: [{ view: ctx.getCurrentTexture().createView(), clearValue: { r: 0, g: 0, b: 0, a: 1 } }] });
              pass.setPipeline(pipe);
              pass.setVertexBuffer(0, vb);
              pass.draw(3);
              pass.end();
              dev.queue.submit([enc.finish()]);
              console.log('wgpu=ok');
            });
            "#,
        );
        assert!(matches!(
            rt.pending_capture_prompt(),
            Some((CapturePromptKind::ClipboardRead, _))
        ));
        rt.resolve_capture_prompt(false);
        rt.eval_script("console.log('clip_after=' + globalThis.__clipRes);");

        assert!(is_valid_js_ident("valid_$name1"));
        assert!(!is_valid_js_ident("bad;alert(1)"));
        assert!(!is_valid_js_ident("123invalid"));
        let h = rt.host().borrow();
        let wgpu_nid = h.doc.find_by_id("wgpu").unwrap();
        let sprite = h.canvas_sprites.get(&wgpu_nid).expect("expected WebGPU canvas sprite");
        let center_px = (16 * 32 + 16) * 4;
        assert!(sprite.rgba[center_px + 2] > 200);
        assert!(h.console_logs.iter().any(|l| l.message == "meta=true"));
        assert!(h.console_logs.iter().any(|l| l.message == "slots=2,1,1"));
        assert!(h.console_logs.iter().any(|l| l.message == "clip_read=denied_no_gesture"));
        assert!(h.console_logs.iter().any(|l| l.message == "clip_after=denied"));
        assert!(h.console_logs.iter().any(|l| l.message == "wgpu=ok"));
    }

    #[test]
    fn phase12_extension_content_isolation_and_capability_gate_work() {
        let zip = crate::extensions::build_test_zip(&[
            (
                "manifest.json",
                br#"{"manifest_version":3,"name":"TestExt","version":"1.0","permissions":["storage"],"host_permissions":["https://example.com/*"],"background":{"service_worker":"bg.js"}}"#,
            ),
            (
                "bg.js",
                br#"chrome.runtime.onMessage.addListener(function(m, _s, send) { send({ pong: m.v * 2 }); });"#,
            ),
        ]);
        let ext_id = crate::extensions::global_extension_registry()
            .write()
            .unwrap()
            .load_from_archive_bytes(&zip)
            .unwrap();

        let mut rt = mk_runtime("<html><body><div id='x'></div></body></html>");
        rt.eval_extension_content(
            &ext_id,
            &["storage".to_string()],
            r#"
            chrome.storage.local.set(JSON.parse('{"theme":"purple","__proto__":"safe"}'));
            chrome.storage.local.get(['theme', '__proto__']).then(function(got) {
              console.log('got=' + got.theme + ',' + got['__proto__'] + ',' + (typeof Object.prototype.theme));
            });
            chrome.runtime.sendMessage({ v: 21 }).then(function(r) { console.log('bg=' + r.pong); });
            chrome.tabs.query({}, function(){}).catch(function(e) { console.log('tabs_denied=' + (String(e).indexOf('Permission') >= 0)); });
            document.getElementById('x').setAttribute('data-ok', browser.runtime.id);
            "#,
        );
        rt.eval_script("console.log('leak=' + typeof globalThis.__nih_ext_storage_set);");
        let h = rt.host().borrow();
        assert!(
            h.console_logs.iter().any(|l| l.message == "got=purple,safe,undefined"),
            "unexpected logs: {:?}",
            h.console_logs
        );
        assert!(h.console_logs.iter().any(|l| l.message == "bg=42"));
        assert!(h.console_logs.iter().any(|l| l.message == "tabs_denied=true"));
        assert!(h.console_logs.iter().any(|l| l.message == "leak=undefined"));
        let x_id = h.doc.find_by_id("x").unwrap();
        assert_eq!(h.doc.get_attribute(x_id, "data-ok").as_deref(), Some(ext_id.as_str()));
        drop(h);

        let reg = crate::extensions::global_extension_registry().read().unwrap();
        assert_eq!(
            reg.storage.get(&ext_id).and_then(|m| m.get("theme")).map(String::as_str),
            Some("\"purple\"")
        );
    }

    #[test]
    fn phase13_daily_driver_spa_apps_and_dark_reader_work() {
        // 1. Developer/GitHub SPA fixture: Custom Element + Shadow DOM + localStorage + ES Module
        let dev_html = r#"<html><body><repo-card id="rc"><span slot="repo">Nihility</span><div id="desc">Rust Browser</div></repo-card></body></html>"#;
        let mut dev_rt = mk_runtime(dev_html);
        dev_rt.eval_module_script(
            r#"
            export const version = '3.0.0';
            localStorage.setItem('pref', 'dark');
            customElements.define('repo-card', function() {
              var sr = this.attachShadow({ mode: 'open' });
              sr.innerHTML = '<style>:host{color:#e4e7f0}</style><h2><slot name="repo"></slot></h2><slot></slot>';
              console.log('spa_repo=' + version + ':' + sr.querySelectorAll('slot').length + ':' + localStorage.getItem('pref'));
            });
            "#,
        );
        assert!(dev_rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "spa_repo=3.0.0:2:dark"));

        // 2. Discord-like Chat & Voice SPA fixture: WebRTC offer + AudioContext + MediaStream gate
        let chat_html = r#"<html><body><div id="voice"></div></body></html>"#;
        let mut chat_rt = mk_runtime(chat_html);
        chat_rt.eval_script(
            r#"
            var ac = new AudioContext();
            var g = ac.createGain();
            g.gain.setValueAtTime(0.5);
            var osc = ac.createOscillator();
            osc.connect(g);
            var pc = new RTCPeerConnection({ iceServers: [{ urls: 'turn:relay.example:3478' }] });
            pc.createOffer().then(function(off) {
              console.log('chat_rtc=' + (off && off.type === 'offer') + ':' + ac.sampleRate);
            });
            "#,
        );
        assert!(chat_rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "chat_rtc=true:48000"));

        // 3. YouTube-like Video & Reader/Dark fixture: MediaSource + Shield cosmetic/domain filter
        let vid_html = r#"<html><body><video id="vp"></video><article><h1>Rust Browser v3</h1><p>Clean daily driver content without ads.</p></article><div class="ad-banner">Buy now</div></body></html>"#;
        let mut vid_rt = mk_runtime(vid_html);
        vid_rt.eval_script(
            r#"
            var ok = MediaSource.isTypeSupported('video/webm; codecs="vp9,opus"');
            var ms = new MediaSource();
            var u = URL.createObjectURL(ms);
            console.log('yt_mse=' + ok + ':' + (u.indexOf('blob:nihility-mse:') === 0));
            "#,
        );
        assert!(vid_rt
            .host()
            .borrow()
            .console_logs
            .iter()
            .any(|l| l.message == "yt_mse=true:true"));
        let watch_url = Url::parse("https://example.com/watch").unwrap();
        let distilled = crate::dom::distill_reader_html(&crate::dom::parse_html(vid_html), &watch_url, true);
        assert!(distilled.contains("Clean daily driver content"));
    }
}
