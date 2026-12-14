use crate::cookies::CookieJar;
use crate::devtools::{ConsoleEntry, ConsoleLevel, NetworkEntry};
use crate::dom::{Document, NodeId};
use crate::net::{
    check_cors, fetch_text_subresource, fetch_text_subresource_with_body, ResourceResponse,
};
use crate::shield::{is_private_or_loopback_host, BlockReason, ShieldPolicy, ShieldState};
use crate::style::{
    compute_styles_for_viewport, Display, Length, PositionKind, StyleViewport,
};
use boa_engine::object::builtins::JsArray;
use boa_engine::{
    js_string, Context, Finalize, JsArgs, JsData, JsNativeError, JsResult, JsValue,
    NativeFunction, Source, Trace,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use url::Url;
use wasmi::{Config, Engine, Instance, Linker, Module, Store, Val, ValType};

pub const MAX_JS_LOOP_ITERATIONS: u64 = 200_000;
pub const MAX_JS_STACK_SIZE: usize = 256;
pub const MAX_JS_SCRIPT_BYTES: usize = 512 * 1024;
pub const MAX_WASM_FUEL: u64 = 500_000;
pub const MAX_WASM_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TIMERS: usize = 32;
pub const MAX_STORAGE_ENTRIES: usize = 256;
pub const MAX_INFLIGHT_JS_FETCH: usize = 4;

type FetchThreadOutcome = Result<Result<ResourceResponse, (Url, BlockReason)>, String>;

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
    store: Store<()>,
    instance: Instance,
}

pub struct ScriptHostState {
    pub doc: Document,
    pub current_url: Url,
    pub policy: ShieldPolicy,
    pub cookie_jar: CookieJar,
    pub origin_storage: HashMap<String, String>,
    pub external_css: Vec<String>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub console_logs: Vec<ConsoleEntry>,
    pub network_log: Vec<NetworkEntry>,
    pub blocked_subresources: Vec<(Url, BlockReason)>,
    pub dom_dirty: bool,
    pub pending_history_urls: Vec<(bool, Url)>,
    pub pending_timers: Vec<PendingTimer>,
    next_timer_id: i32,
    inflight_fetches: Vec<InflightJsFetch>,
    completed_fetches: HashMap<i32, Result<(u16, String), String>>,
    next_fetch_id: i32,
    wasm_instances: Vec<WasmSlot>,
}

#[derive(Clone, Trace, Finalize, JsData)]
struct HostBridge(#[unsafe_ignore_trace] Rc<RefCell<ScriptHostState>>);

pub struct TabScriptRuntime {
    context: Context,
    host: Rc<RefCell<ScriptHostState>>,
}

impl TabScriptRuntime {
    pub fn new(
        doc: Document,
        current_url: Url,
        policy: ShieldPolicy,
        cookie_jar: CookieJar,
        origin_storage: HashMap<String, String>,
    ) -> Self {
        let host = Rc::new(RefCell::new(ScriptHostState {
            doc,
            current_url: current_url.clone(),
            policy,
            cookie_jar,
            origin_storage,
            external_css: Vec::new(),
            viewport_w: 1120.0,
            viewport_h: 760.0,
            console_logs: Vec::new(),
            network_log: Vec::new(),
            blocked_subresources: Vec::new(),
            dom_dirty: false,
            pending_history_urls: Vec::new(),
            pending_timers: Vec::new(),
            next_timer_id: 1,
            inflight_fetches: Vec::new(),
            completed_fetches: HashMap::new(),
            next_fetch_id: 1,
            wasm_instances: Vec::new(),
        }));

        let mut context = Context::default();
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
        let bootstrap = build_bootstrap_js(&current_url);
        let _ = context.eval(Source::from_bytes(bootstrap.as_bytes()));
        let _ = context.run_jobs();

        Self { context, host }
    }

    pub fn set_style_context(&mut self, external_css: Vec<String>, vw: f32, vh: f32) {
        let mut h = self.host.borrow_mut();
        h.external_css = external_css;
        h.viewport_w = vw.max(120.0);
        h.viewport_h = vh.max(120.0);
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
                network_log: &mut h.network_log,
                blocked: &mut h.blocked_subresources,
            };
            let code = preprocess_module_source(source, &base, &mut mod_ctx, 0);
            format!("(function(){{\n{code}\n}})();")
        };
        self.eval_script(&bundled);
    }

    pub fn eval_repl(&mut self, code: &str) -> String {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.len() > MAX_JS_SCRIPT_BYTES {
            let msg = "ERR: REPL input exceeds 512 KiB safety cap".to_string();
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
                message: "Skipped oversized JS script (> 512 KiB limit)".to_string(),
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
        self.eval_script("__nih_dispatch_doc('DOMContentLoaded');");
    }

    pub fn dispatch_node_event(&mut self, node_id: NodeId, event_name: &str) -> bool {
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
        if !h.inflight_fetches.is_empty() {
            let poll_at = Instant::now() + Duration::from_millis(20);
            Some(timer_min.map(|t| t.min(poll_at)).unwrap_or(poll_at))
        } else {
            timer_min
        }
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
                            &target.origin() == &page_origin
                                && &resp.final_url.origin() == &page_origin
                                && !resp.had_cross_origin_redirect;
                        let acao_ok = check_cors(
                            &page_origin,
                            &resp.final_url,
                            resp.access_control_allow_origin.as_deref(),
                        ) && (!resp.had_cross_origin_redirect
                            || resp.access_control_allow_origin.is_some());
                        if same_orig_no_bounce || (acao_ok && &resp.final_url.origin() != &page_origin)
                        {
                            h.cookie_jar.apply_set_cookies(&resp.set_cookies);
                            if h.network_log.len() < 256 {
                                h.network_log.push(NetworkEntry {
                                    kind: "JS ",
                                    status: resp.status.to_string(),
                                    blocked: false,
                                    url: resp.final_url.as_str().to_string(),
                                });
                            }
                            h.completed_fetches.insert(id, Ok((resp.status, resp.body)));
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
        ("__nih_body_id", 0, native_body_id),
        ("__nih_root_id", 0, native_root_id),
        ("__nih_append_child", 2, native_append_child),
        ("__nih_remove_child", 2, native_remove_child),
        ("__nih_class_list", 3, native_class_list),
        ("__nih_get_computed_style", 1, native_get_computed_style),
        ("__nih_get_text", 1, native_get_text),
        ("__nih_set_text", 2, native_set_text),
        ("__nih_set_html", 2, native_set_html),
        ("__nih_get_attr", 2, native_get_attr),
        ("__nih_set_attr", 3, native_set_attr),
        ("__nih_set_checked", 2, native_set_checked),
        ("__nih_set_style", 3, native_set_style),
        ("__nih_get_title", 0, native_get_title),
        ("__nih_set_title", 1, native_set_title),
        ("__nih_history_state", 2, native_history_state),
        ("__nih_parse_url", 2, native_parse_url),
        ("__nih_set_timer", 2, native_set_timer),
        ("__nih_clear_timer", 1, native_clear_timer),
        ("__nih_storage_get", 1, native_storage_get),
        ("__nih_storage_set", 2, native_storage_set),
        ("__nih_storage_rm", 1, native_storage_rm),
        ("__nih_storage_clear", 0, native_storage_clear),
        ("__nih_fetch_start", 2, native_fetch_start),
        ("__nih_take_fetch_result", 1, native_take_fetch_result),
        ("__nih_wasm_instantiate", 1, native_wasm_instantiate),
        ("__nih_wasm_call", 3, native_wasm_call),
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

fn native_set_html(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let Some(nid) = arg_node_id(args, 0, ctx)? else {
        return Ok(JsValue::undefined());
    };
    let html = arg_str(args, 1, ctx)?;
    with_bridge(ctx, |h| {
        h.doc.set_inner_html(nid, &html);
        h.dom_dirty = true;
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
    let post_body = {
        let v = args.get_or_undefined(1);
        if v.is_null_or_undefined() {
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

    // Fast pre-flight Shield & SSRF check: unconditionally block local file:// access from scripts.
    let base_is_web = matches!(base_url.scheme(), "http" | "https");
    let preflight_block: Option<BlockReason> = if target.scheme() == "file" {
        Some(BlockReason::UnsafeOriginTransition(
            "script cannot fetch local file:// resource".to_string(),
        ))
    } else if base_is_web
        && !is_private_or_loopback_host(base_url.host_str())
        && is_private_or_loopback_host(target.host_str())
    {
        Some(BlockReason::UnsafeOriginTransition(
            "public origin cannot access private/loopback fetch".to_string(),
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
        let res = fetch_text_subresource_with_body(
            &base_url,
            &target_clone,
            &policy,
            &req_jar,
            "fetch",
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
        Some(Ok((status, body))) => {
            let pair = JsArray::from_iter(
                [JsValue::new(status as i32), js_string!(body).into()],
                ctx,
            );
            Ok(pair.into())
        }
        Some(Err(err)) => Ok(js_string!(err).into()),
        None => Ok(js_string!("Fetch result unavailable").into()),
    }
}

struct ModuleBundleCtx<'a> {
    policy: &'a ShieldPolicy,
    jar: &'a CookieJar,
    seen: HashSet<String>,
    network_log: &'a mut Vec<NetworkEntry>,
    blocked: &'a mut Vec<(Url, BlockReason)>,
}

fn preprocess_module_source(
    source: &str,
    base_url: &Url,
    mctx: &mut ModuleBundleCtx<'_>,
    depth: usize,
) -> String {
    if depth > 2 || mctx.seen.len() >= 8 {
        return String::new();
    }
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") {
            if let Some(spec) = extract_import_specifier(trimmed) {
                if let Ok(resolved) = base_url.join(&spec) {
                    if resolved.scheme() == "file" {
                        continue;
                    }
                    let key = resolved.as_str().to_string();
                    if mctx.seen.insert(key.clone()) && mctx.seen.len() <= 8 {
                        match fetch_text_subresource(base_url, &resolved, mctx.policy, mctx.jar, "module") {
                            Ok(Ok(res)) => {
                                if mctx.network_log.len() < 256 {
                                    mctx.network_log.push(NetworkEntry {
                                        kind: "JS ",
                                        status: res.status.to_string(),
                                        blocked: false,
                                        url: key,
                                    });
                                }
                                let nested = preprocess_module_source(
                                    &res.body,
                                    &res.final_url,
                                    mctx,
                                    depth + 1,
                                );
                                out.push_str(&nested);
                                out.push('\n');
                            }
                            Ok(Err((bu, reason))) => {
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
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("export default ") {
            out.push_str(rest);
            out.push('\n');
        } else if let Some(rest) = trimmed.strip_prefix("export ") {
            out.push_str(rest);
            out.push('\n');
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn extract_import_specifier(line: &str) -> Option<String> {
    let after_from = line.split_once(" from ")?.1.trim();
    let quote = after_from.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let rest = &after_from[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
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
    let mut store = Store::new(&engine, ());
    store
        .set_fuel(MAX_WASM_FUEL)
        .map_err(|e| JsNativeError::error().with_message(format!("WASM fuel error: {e}")))?;
    let linker = <Linker<()>>::new(&engine);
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

fn build_bootstrap_js(current_url: &Url) -> String {
    let url_json = serde_json::to_string(current_url.as_str()).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r##"
(function() {{
  function fmtArgs(a) {{
    return Array.prototype.map.call(a, function(x) {{
      return (x && typeof x === 'object') ? JSON.stringify(x) : String(x);
    }}).join(' ');
  }}
  globalThis.console = {{
    log: function() {{ __nih_log(0, fmtArgs(arguments)); }},
    warn: function() {{ __nih_log(1, fmtArgs(arguments)); }},
    error: function() {{ __nih_log(2, fmtArgs(arguments)); }}
  }};
  var __listeners = {{}};
  var __docListeners = {{}};
  var __timerFns = {{}};
  var __cache = {{}};
  function wrapEl(id) {{
    if (id === null || id === undefined) return null;
    if (__cache[id]) return __cache[id];
    var el = {{ __nid: id }};
    el.style = new Proxy({{}}, {{
      set: function(_t, prop, val) {{ __nih_set_style(id, String(prop), String(val)); return true; }}
    }});
    Object.defineProperty(el, 'textContent', {{
      get: function() {{ return __nih_get_text(id); }},
      set: function(v) {{ __nih_set_text(id, String(v)); }}
    }});
    Object.defineProperty(el, 'innerText', {{
      get: function() {{ return __nih_get_text(id); }},
      set: function(v) {{ __nih_set_text(id, String(v)); }}
    }});
    Object.defineProperty(el, 'innerHTML', {{
      set: function(v) {{ __nih_set_html(id, String(v)); }}
    }});
    el.getAttribute = function(k) {{ return __nih_get_attr(id, String(k)); }};
    el.setAttribute = function(k, v) {{ __nih_set_attr(id, String(k), String(v)); }};
    el.appendChild = function(ch) {{ if (ch && ch.__nid !== undefined) __nih_append_child(id, ch.__nid); return ch; }};
    el.removeChild = function(ch) {{ if (ch && ch.__nid !== undefined) __nih_remove_child(id, ch.__nid); return ch; }};
    el.remove = function() {{ __nih_remove_child(id, id); }};
    el.classList = {{
      add: function() {{ for (var i = 0; i < arguments.length; i++) __nih_class_list(id, 'add', String(arguments[i])); }},
      remove: function() {{ for (var i = 0; i < arguments.length; i++) __nih_class_list(id, 'remove', String(arguments[i])); }},
      toggle: function(c) {{ return __nih_class_list(id, 'toggle', String(c)); }},
      contains: function(c) {{ return __nih_class_list(id, 'contains', String(c)); }}
    }};
    Object.defineProperty(el, 'value', {{
      get: function() {{ var v = __nih_get_attr(id, 'value'); return v === null ? '' : v; }},
      set: function(v) {{ __nih_set_attr(id, 'value', String(v)); }}
    }});
    Object.defineProperty(el, 'checked', {{
      get: function() {{ return __nih_get_attr(id, 'checked') !== null; }},
      set: function(v) {{ __nih_set_checked(id, Boolean(v)); }}
    }});
    el.dispatchEvent = function(evObj) {{
      var name = (evObj && evObj.type) ? String(evObj.type) : String(evObj || '');
      __nih_dispatch(id, name);
      return true;
    }};
    el.addEventListener = function(ev, fn) {{
      if (typeof fn !== 'function') return;
      if (!__listeners[id]) __listeners[id] = {{}};
      if (!__listeners[id][ev]) __listeners[id][ev] = [];
      __listeners[id][ev].push(fn);
    }};
    __cache[id] = el;
    return el;
  }}
  globalThis.document = {{
    getElementById: function(s) {{ return wrapEl(__nih_get_by_id(String(s))); }},
    querySelector: function(s) {{ return wrapEl(__nih_query(String(s))); }},
    querySelectorAll: function(s) {{ return __nih_query_all(String(s)).map(wrapEl); }},
    createElement: function(t) {{ return wrapEl(__nih_create_el(String(t))); }},
    get body() {{ return wrapEl(__nih_body_id()); }},
    get documentElement() {{ return wrapEl(__nih_root_id()); }},
    get title() {{ return __nih_get_title(); }},
    set title(v) {{ __nih_set_title(String(v)); }},
    addEventListener: function(ev, fn) {{
      if (typeof fn !== 'function') return;
      if (!__docListeners[ev]) __docListeners[ev] = [];
      __docListeners[ev].push(fn);
    }}
  }};
  globalThis.window = globalThis;
  globalThis.location = {{ href: {url_json}, toString: function() {{ return this.href; }} }};
  globalThis.history = {{
    pushState: function(_s, _t, u) {{
      if (u !== undefined && u !== null) globalThis.location.href = __nih_history_state(false, String(u));
    }},
    replaceState: function(_s, _t, u) {{
      if (u !== undefined && u !== null) globalThis.location.href = __nih_history_state(true, String(u));
    }}
  }};
  globalThis.getComputedStyle = function(el) {{
    if (!el || el.__nid === undefined) return {{}};
    var vals = __nih_get_computed_style(el.__nid);
    if (!vals) return {{}};
    return {{
      display: vals[0],
      position: vals[1],
      color: vals[2],
      backgroundColor: vals[3],
      fontSize: vals[4],
      width: vals[5],
      height: vals[6],
      getPropertyValue: function(p) {{
        var lp = String(p).toLowerCase();
        if (lp === 'display') return vals[0];
        if (lp === 'position') return vals[1];
        if (lp === 'color') return vals[2];
        if (lp === 'background-color') return vals[3];
        if (lp === 'font-size') return vals[4];
        if (lp === 'width') return vals[5];
        if (lp === 'height') return vals[6];
        return '';
      }}
    }};
  }};
  function safeDecodeQ(s) {{
    try {{ return decodeURIComponent(s.replace(/\+/g, ' ')); }} catch (_e) {{ return s; }}
  }}
  globalThis.URLSearchParams = function(init) {{
    var pairs = [];
    var s = String(init || '');
    if (s.charAt(0) === '?') s = s.slice(1);
    if (s.length > 0) {{
      var parts = s.split('&');
      for (var i = 0; i < parts.length; i++) {{
        if (!parts[i]) continue;
        var eq = parts[i].indexOf('=');
        if (eq >= 0) pairs.push([safeDecodeQ(parts[i].slice(0, eq)), safeDecodeQ(parts[i].slice(eq + 1))]);
        else pairs.push([safeDecodeQ(parts[i]), '']);
      }}
    }}
    this.get = function(k) {{ for (var i = 0; i < pairs.length; i++) if (pairs[i][0] === k) return pairs[i][1]; return null; }};
    this.has = function(k) {{ return this.get(k) !== null; }};
    this.append = function(k, v) {{ pairs.push([String(k), String(v)]); }};
    this.set = function(k, v) {{ this.delete(k); pairs.push([String(k), String(v)]); }};
    this.delete = function(k) {{ pairs = pairs.filter(function(p) {{ return p[0] !== k; }}); }};
    this.toString = function() {{
      return pairs.map(function(p) {{ return encodeURIComponent(p[0]) + '=' + encodeURIComponent(p[1]); }}).join('&');
    }};
  }};
  globalThis.URL = function(raw, base) {{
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
  }};
  globalThis.localStorage = {{
    getItem: function(k) {{ return __nih_storage_get(String(k)); }},
    setItem: function(k, v) {{ __nih_storage_set(String(k), String(v)); }},
    removeItem: function(k) {{ __nih_storage_rm(String(k)); }},
    clear: function() {{ __nih_storage_clear(); }}
  }};
  globalThis.setTimeout = function(fn, ms) {{
    if (typeof fn !== 'function') return -1;
    var id = __nih_set_timer(Number(ms) || 16, false);
    if (id >= 0) __timerFns[id] = fn;
    return id;
  }};
  globalThis.clearTimeout = function(id) {{ delete __timerFns[id]; __nih_clear_timer(Number(id)); }};
  globalThis.setInterval = function(fn, ms) {{
    if (typeof fn !== 'function') return -1;
    var id = __nih_set_timer(Number(ms) || 16, true);
    if (id >= 0) __timerFns[id] = fn;
    return id;
  }};
  globalThis.clearInterval = globalThis.clearTimeout;
  var __pendingFetches = {{}};
  globalThis.__nih_notify_fetch = function(id, ok) {{
    var slot = __pendingFetches[id];
    if (!slot) return;
    delete __pendingFetches[id];
    var res = __nih_take_fetch_result(id);
    if (!ok || typeof res === 'string') {{
      slot.reject(new Error(typeof res === 'string' ? res : 'Fetch failed'));
      return;
    }}
    var status = res[0], body = res[1];
    slot.resolve({{
      ok: status >= 200 && status < 300,
      status: status,
      text: function() {{ return Promise.resolve(body); }},
      json: function() {{ return Promise.resolve(JSON.parse(body)); }}
    }});
  }};
  globalThis.fetch = function(url, opts) {{
    var bodyArg = null;
    if (opts && opts.method && String(opts.method).toUpperCase() === 'POST' && opts.body !== undefined) {{
      bodyArg = String(opts.body);
    }}
    var idOrErr = __nih_fetch_start(String(url), bodyArg);
    if (typeof idOrErr === 'string') {{
      return Promise.reject(new Error(idOrErr));
    }}
    return new Promise(function(resolve, reject) {{
      __pendingFetches[idOrErr] = {{ resolve: resolve, reject: reject }};
    }});
  }};
  globalThis.WebAssembly = {{
    instantiate: function(buf) {{
      try {{
        var arr = (buf instanceof ArrayBuffer) ? Array.from(new Uint8Array(buf)) : Array.from(buf);
        var res = __nih_wasm_instantiate(arr);
        var instId = res[0], names = res[1];
        var exports = {{}};
        for (var i = 0; i < names.length; i++) {{
          (function(fnName) {{
            exports[fnName] = function() {{
              return __nih_wasm_call(instId, fnName, Array.prototype.slice.call(arguments));
            }};
          }})(names[i]);
        }}
        return Promise.resolve({{ instance: {{ exports: exports }}, module: {{}} }});
      }} catch (e) {{
        return Promise.reject(e);
      }}
    }}
  }};
  globalThis.__nih_dispatch = function(nid, ev) {{
    var list = __listeners[nid] && __listeners[nid][ev];
    if (list) for (var i = 0; i < list.length; i++) list[i]({{ type: ev, target: wrapEl(nid) }});
  }};
  globalThis.__nih_dispatch_doc = function(ev) {{
    var list = __docListeners[ev];
    if (list) for (var i = 0; i < list.length; i++) list[i]({{ type: ev }});
  }};
  globalThis.__nih_fire_timer = function(id, oneShot) {{
    var fn = __timerFns[id];
    if (oneShot) delete __timerFns[id];
    if (fn) fn();
  }};
}})();
"##
    )
}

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
}
