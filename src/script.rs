use crate::cookies::CookieJar;
use crate::devtools::{ConsoleEntry, ConsoleLevel, NetworkEntry};
use crate::dom::{Document, NodeId};
use crate::net::fetch_text_subresource;
use crate::shield::{BlockReason, ShieldPolicy};
use boa_engine::object::builtins::JsArray;
use boa_engine::{
    js_string, Context, Finalize, JsArgs, JsData, JsNativeError, JsResult, JsValue,
    NativeFunction, Source, Trace,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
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
    pub console_logs: Vec<ConsoleEntry>,
    pub network_log: Vec<NetworkEntry>,
    pub blocked_subresources: Vec<(Url, BlockReason)>,
    pub dom_dirty: bool,
    pub pending_timers: Vec<PendingTimer>,
    next_timer_id: i32,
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
            console_logs: Vec::new(),
            network_log: Vec::new(),
            blocked_subresources: Vec::new(),
            dom_dirty: false,
            pending_timers: Vec::new(),
            next_timer_id: 1,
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
        self.host
            .borrow()
            .pending_timers
            .iter()
            .map(|t| t.fire_at)
            .min()
    }

    pub fn tick_timers(&mut self, now: Instant) -> bool {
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
        if due.is_empty() {
            return false;
        }
        for (id, one_shot) in due {
            let code = format!("__nih_fire_timer({id}, {one_shot});");
            self.eval_script(&code);
        }
        self.take_dirty()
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
        ("__nih_create_el", 1, native_create_el),
        ("__nih_body_id", 0, native_body_id),
        ("__nih_root_id", 0, native_root_id),
        ("__nih_append_child", 2, native_append_child),
        ("__nih_get_text", 1, native_get_text),
        ("__nih_set_text", 2, native_set_text),
        ("__nih_set_html", 2, native_set_html),
        ("__nih_get_attr", 2, native_get_attr),
        ("__nih_set_attr", 3, native_set_attr),
        ("__nih_set_style", 3, native_set_style),
        ("__nih_get_title", 0, native_get_title),
        ("__nih_set_title", 1, native_set_title),
        ("__nih_set_timer", 2, native_set_timer),
        ("__nih_clear_timer", 1, native_clear_timer),
        ("__nih_storage_get", 1, native_storage_get),
        ("__nih_storage_set", 2, native_storage_set),
        ("__nih_storage_rm", 1, native_storage_rm),
        ("__nih_storage_clear", 0, native_storage_clear),
        ("__nih_fetch_sync", 1, native_fetch_sync),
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

fn native_fetch_sync(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let raw_url = arg_str(args, 0, ctx)?;
    let (base_url, policy, jar_snapshot) = with_bridge(ctx, |h| {
        Ok((h.current_url.clone(), h.policy.clone(), h.cookie_jar.clone()))
    })?;

    let target = base_url
        .join(raw_url.trim())
        .map_err(|e| JsNativeError::error().with_message(format!("Invalid fetch URL: {e}")))?;

    match fetch_text_subresource(&base_url, &target, &policy, &jar_snapshot, "fetch") {
        Ok(Ok(resp)) => {
            with_bridge(ctx, |h| {
                h.cookie_jar.apply_set_cookies(&resp.set_cookies);
                h.network_log.push(NetworkEntry {
                    kind: "JS ",
                    status: resp.status.to_string(),
                    blocked: false,
                    url: resp.final_url.as_str().to_string(),
                });
                Ok(())
            })?;
            let pair = JsArray::from_iter(
                [JsValue::new(resp.status as i32), js_string!(resp.body).into()],
                ctx,
            );
            Ok(pair.into())
        }
        Ok(Err((blocked_url, reason))) => {
            with_bridge(ctx, |h| {
                h.network_log.push(NetworkEntry {
                    kind: "JS ",
                    status: "BLOCKED".to_string(),
                    blocked: true,
                    url: blocked_url.as_str().to_string(),
                });
                h.blocked_subresources.push((blocked_url, reason.clone()));
                Ok(())
            })?;
            Err(JsNativeError::error().with_message(reason.to_string()).into())
        }
        Err(err) => {
            with_bridge(ctx, |h| {
                h.network_log.push(NetworkEntry {
                    kind: "JS ",
                    status: "ERR".to_string(),
                    blocked: false,
                    url: target.as_str().to_string(),
                });
                Ok(())
            })?;
            Err(JsNativeError::error().with_message(err).into())
        }
    }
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
  globalThis.location = {{ href: {url_json} }};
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
  globalThis.fetch = function(url) {{
    try {{
      var res = __nih_fetch_sync(String(url));
      var status = res[0], body = res[1];
      return Promise.resolve({{
        ok: status >= 200 && status < 300,
        status: status,
        text: function() {{ return Promise.resolve(body); }},
        json: function() {{ return Promise.resolve(JSON.parse(body)); }}
      }});
    }} catch (e) {{
      return Promise.reject(e);
    }}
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
}
