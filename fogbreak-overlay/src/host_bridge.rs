//! Host bridge for Fogbreak Design (`fogbreak-design`).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use designcraft_ui_egui::{DesignApp, ImportRequest, ImportedFile, Inbox, control};
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

pub const ENGINE_ID: &str = "fogbreak-design";
pub const DEFAULT_HOST_KEY: &str = "fogbreakDesignHost";
pub const CANVAS_ID: &str = "fogbreak_canvas";

struct PendingRpc {
    method: String,
    params: Value,
    resolve: js_sys::Function,
    reject: js_sys::Function,
}

enum SyncAction {
    OpenBytes { name: String, bytes: Vec<u8> },
    SetTheme { dark: bool },
}

pub struct HostBridge {
    pub rpc_key: String,
    pub dark: bool,
    pub commands: Vec<Value>,
    pending_rpcs: VecDeque<PendingRpc>,
    pending_sync: VecDeque<SyncAction>,
    egui_ctx: Option<egui::Context>,
    inbox: Inbox,
    no_arg_ret: Vec<Closure<dyn FnMut() -> JsValue>>,
    one_arg_ret: Vec<Closure<dyn FnMut(JsValue) -> JsValue>>,
    one_arg_promise: Vec<Closure<dyn FnMut(JsValue) -> js_sys::Promise>>,
    two_arg_ret: Vec<Closure<dyn FnMut(JsValue, JsValue) -> JsValue>>,
    two_arg_promise: Vec<Closure<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>>,
}

pub type SharedBridge = Rc<RefCell<HostBridge>>;

pub fn new_shared(inbox: Inbox, dark: bool) -> SharedBridge {
    let rpc_key = detect_rpc_key();
    Rc::new(RefCell::new(HostBridge {
        rpc_key,
        dark,
        commands: Vec::new(),
        pending_rpcs: VecDeque::new(),
        pending_sync: VecDeque::new(),
        egui_ctx: None,
        inbox,
        no_arg_ret: Vec::new(),
        one_arg_ret: Vec::new(),
        one_arg_promise: Vec::new(),
        two_arg_ret: Vec::new(),
        two_arg_promise: Vec::new(),
    }))
}

pub fn attach_ctx(bridge: &SharedBridge, ctx: &egui::Context, app: &DesignApp) {
    let mut b = bridge.borrow_mut();
    b.egui_ctx = Some(ctx.clone());
    refresh_commands_inner(&mut b, app);
}

pub fn refresh_commands(bridge: &SharedBridge, app: &DesignApp) {
    let mut b = bridge.borrow_mut();
    refresh_commands_inner(&mut b, app);
}

fn refresh_commands_inner(b: &mut HostBridge, app: &DesignApp) {
    if let Value::Array(items) = control::all_commands(app) {
        b.commands = items;
    }
}

pub fn detect_rpc_key() -> String {
    let fallback = DEFAULT_HOST_KEY.to_string();
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return fallback;
    };
    if let Some(el) = doc.get_element_by_id(CANVAS_ID)
        && let Some(key) = el.get_attribute("data-rpc-key")
    {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    fallback
}

pub fn install(bridge: &SharedBridge) -> Result<(), String> {
    let win = web_sys::window().ok_or_else(|| "window missing".to_string())?;
    let host_obj = js_sys::Object::new();

    set_prop(&host_obj, "engine", &JsValue::from_str(ENGINE_ID))?;
    set_prop(&host_obj, "rpcKey", &JsValue::from_str(&bridge.borrow().rpc_key))?;

    install_command_methods(bridge, &host_obj)?;
    install_async_methods(bridge, &host_obj)?;
    install_lifecycle_methods(bridge, &host_obj)?;
    install_theme_and_io(bridge, &host_obj)?;

    let key = bridge.borrow().rpc_key.clone();
    set_prop(&win, &key, &host_obj)?;
    Ok(())
}

fn install_command_methods(bridge: &SharedBridge, host_obj: &js_sys::Object) -> Result<(), String> {
    let b1 = Rc::clone(bridge);
    let commands_fn = Closure::wrap(Box::new(move || to_js(&Value::Array(b1.borrow().commands.clone()))) as Box<dyn FnMut() -> JsValue>);
    set_prop(host_obj, "commands", commands_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_no_arg_other(commands_fn);

    let b2 = Rc::clone(bridge);
    let list_fn = Closure::wrap(Box::new(move |query: JsValue| {
        let q = query.as_string().unwrap_or_default();
        to_js(&filter_commands(&b2.borrow().commands, &q))
    }) as Box<dyn FnMut(JsValue) -> JsValue>);
    set_prop(host_obj, "listCommands", list_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_one_arg_ret(list_fn);

    let b3 = Rc::clone(bridge);
    let desc_fn = Closure::wrap(Box::new(move |id: JsValue| {
        let wanted = id.as_string().unwrap_or_default();
        let val = find_command(&b3.borrow().commands, &wanted).unwrap_or(Value::Null);
        to_js(&val)
    }) as Box<dyn FnMut(JsValue) -> JsValue>);
    set_prop(host_obj, "describeCommand", desc_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_one_arg_ret(desc_fn);
    Ok(())
}

fn install_async_methods(bridge: &SharedBridge, host_obj: &js_sys::Object) -> Result<(), String> {
    register_two_arg_promise(bridge, host_obj, "execute", |method_js, params_js| {
        let cmd = method_js.as_string().unwrap_or_default();
        let params = from_js(&params_js);
        ("engine.execute".to_string(), json!({ "command": cmd, "params": params }))
    })?;
    register_two_arg_promise(bridge, host_obj, "executeCommand", |method_js, params_js| {
        let cmd = method_js.as_string().unwrap_or_default();
        let params = from_js(&params_js);
        ("engine.execute".to_string(), json!({ "command": cmd, "params": params }))
    })?;
    register_two_arg_promise(bridge, host_obj, "request", |method_js, params_js| {
        let method = method_js.as_string().unwrap_or_default();
        let params = from_js(&params_js);
        (method, params)
    })?;

    for (js_name, rpc_name) in [
        ("docInspect", "document.inspect"),
        ("uiInspect", "ui.inspect"),
        ("inspect", "fogbreak.inspect"),
        ("screenshot", "fogbreak.screenshot"),
    ] {
        let b = Rc::clone(bridge);
        let rpc = rpc_name.to_string();
        let cb = Closure::wrap(Box::new(move |params_js: JsValue| enqueue_promise(&b, &rpc, from_js(&params_js))) as Box<dyn FnMut(JsValue) -> js_sys::Promise>);
        set_prop(host_obj, js_name, cb.as_ref().unchecked_ref())?;
        bridge.borrow_mut().keep_one_arg_promise(cb);
    }
    Ok(())
}

fn install_lifecycle_methods(bridge: &SharedBridge, host_obj: &js_sys::Object) -> Result<(), String> {
    let b_open = Rc::clone(bridge);
    let open_fn = Closure::wrap(Box::new(move |name_js: JsValue, bytes_js: JsValue| {
        let name = name_js.as_string().unwrap_or_else(|| "document.designcraft".to_string());
        match decode_bytes(&bytes_js) {
            Ok(bytes) => {
                let len = bytes.len();
                let mut guard = b_open.borrow_mut();
                guard.pending_sync.push_back(SyncAction::OpenBytes { name: name.clone(), bytes });
                if let Some(ctx) = &guard.egui_ctx {
                    ctx.request_repaint();
                }
                drop(guard);
                emit_open(&name, len);
                to_js(&json!({ "ok": true, "name": name, "bytes": len }))
            }
            Err(err) => to_js(&json!({ "ok": false, "error": err })),
        }
    }) as Box<dyn FnMut(JsValue, JsValue) -> JsValue>);
    set_prop(host_obj, "open", open_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_two_arg_ret(open_fn);

    let handoff_fn = Closure::wrap(Box::new(move |target_js: JsValue, payload_js: JsValue| {
        let target = target_js.as_string().unwrap_or_default();
        let payload = from_js(&payload_js);
        emit_handoff(&target, &payload);
        to_js(&json!({ "ok": true, "target": target }))
    }) as Box<dyn FnMut(JsValue, JsValue) -> JsValue>);
    set_prop(host_obj, "emitHandoff", handoff_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_two_arg_ret(handoff_fn);

    let b_theme = Rc::clone(bridge);
    let theme_fn = Closure::wrap(Box::new(move |mode_js: JsValue| {
        let dark = set_theme_sync(&b_theme, mode_js.as_string().as_deref());
        to_js(&json!({ "theme": if dark { "dark" } else { "light" }, "dark": dark }))
    }) as Box<dyn FnMut(JsValue) -> JsValue>);
    set_prop(host_obj, "setTheme", theme_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_one_arg_ret(theme_fn);
    Ok(())
}

fn install_theme_and_io(bridge: &SharedBridge, host_obj: &js_sys::Object) -> Result<(), String> {
    let theme_obj = js_sys::Object::new();
    let bt1 = Rc::clone(bridge);
    let theme_get = Closure::wrap(Box::new(move || {
        let dark = bt1.borrow().dark;
        to_js(&json!({ "theme": if dark { "dark" } else { "light" }, "dark": dark }))
    }) as Box<dyn FnMut() -> JsValue>);
    set_prop(&theme_obj, "get", theme_get.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_no_arg_other(theme_get);

    let bt2 = Rc::clone(bridge);
    let theme_set = Closure::wrap(Box::new(move |mode_js: JsValue| {
        let dark = set_theme_sync(&bt2, mode_js.as_string().as_deref());
        to_js(&json!({ "theme": if dark { "dark" } else { "light" }, "dark": dark }))
    }) as Box<dyn FnMut(JsValue) -> JsValue>);
    set_prop(&theme_obj, "set", theme_set.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_one_arg_ret(theme_set);
    set_prop(host_obj, "theme", &theme_obj)?;

    let io_obj = js_sys::Object::new();
    let formats_fn = Closure::wrap(Box::new(move || to_js(&io_formats_value())) as Box<dyn FnMut() -> JsValue>);
    set_prop(&io_obj, "formats", formats_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_no_arg_other(formats_fn);

    register_two_arg_promise(bridge, &io_obj, "import", |name_js, bytes_js| {
        let name = name_js.as_string().unwrap_or_else(|| "document.designcraft".to_string());
        match decode_bytes(&bytes_js) {
            Ok(bytes) => {
                let b64 = designcraft_engine::cmd::base64_encode(&bytes);
                ("io.import".to_string(), json!({ "name": name, "base64": b64 }))
            }
            Err(err) => ("io.importError".to_string(), json!({ "error": err })),
        }
    })?;

    let b_exp = Rc::clone(bridge);
    let export_fn = Closure::wrap(Box::new(move |opts_js: JsValue| enqueue_promise(&b_exp, "io.export", from_js(&opts_js))) as Box<dyn FnMut(JsValue) -> js_sys::Promise>);
    set_prop(&io_obj, "export", export_fn.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_one_arg_promise(export_fn);

    set_prop(host_obj, "io", &io_obj)?;
    Ok(())
}

fn set_theme_sync(bridge: &SharedBridge, mode: Option<&str>) -> bool {
    let current = bridge.borrow().dark;
    let dark = match mode.map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("dark") => true,
        Some(m) if m.eq_ignore_ascii_case("light") => false,
        Some(m) if m.eq_ignore_ascii_case("toggle") || m.is_empty() => !current,
        _ => current,
    };
    {
        let mut guard = bridge.borrow_mut();
        guard.dark = dark;
        guard.pending_sync.push_back(SyncAction::SetTheme { dark });
        if let Some(ctx) = &guard.egui_ctx {
            ctx.request_repaint();
        }
    }
    crate::theme::sync_document_theme(dark);
    emit_theme(dark);
    dark
}

fn enqueue_promise(bridge: &SharedBridge, method: &str, params: Value) -> js_sys::Promise {
    let b = Rc::clone(bridge);
    let m = method.to_string();
    js_sys::Promise::new(&mut |resolve, reject| {
        let mut guard = b.borrow_mut();
        guard.pending_rpcs.push_back(PendingRpc { method: m.clone(), params: params.clone(), resolve, reject });
        if let Some(ctx) = &guard.egui_ctx {
            ctx.request_repaint();
        }
    })
}

fn register_two_arg_promise<F>(bridge: &SharedBridge, target: &js_sys::Object, prop: &str, map_args: F) -> Result<(), String>
where
    F: Fn(JsValue, JsValue) -> (String, Value) + 'static,
{
    let b = Rc::clone(bridge);
    let cb = Closure::wrap(Box::new(move |a: JsValue, c: JsValue| {
        let (method, params) = map_args(a, c);
        enqueue_promise(&b, &method, params)
    }) as Box<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>);
    set_prop(target, prop, cb.as_ref().unchecked_ref())?;
    bridge.borrow_mut().keep_two_arg_promise(cb);
    Ok(())
}

/// Drain synchronous & async host queue items inside `eframe::App::logic`.
pub fn drain_bridge(bridge: &SharedBridge, app: &mut DesignApp, ctx: &egui::Context) -> bool {
    let (sync_actions, rpcs) = {
        let mut guard = bridge.borrow_mut();
        guard.egui_ctx = Some(ctx.clone());
        let syncs: Vec<_> = guard.pending_sync.drain(..).collect();
        let rpcs: Vec<_> = guard.pending_rpcs.drain(..).collect();
        (syncs, rpcs)
    };
    let mut theme_override = None;
    for action in sync_actions {
        match action {
            SyncAction::OpenBytes { name, bytes } => {
                let _ = open_or_place_bytes(bridge, app, &name, bytes);
            }
            SyncAction::SetTheme { dark } => {
                apply_theme_to_app(app, ctx, dark);
                theme_override = Some(dark);
            }
        }
    }
    for rpc in rpcs {
        let result = dispatch_rpc(bridge, app, ctx, &rpc.method, rpc.params);
        match result {
            Ok(val) => {
                let _ = rpc.resolve.call1(&JsValue::NULL, &to_js(&val));
            }
            Err(msg) => {
                let _ = rpc.reject.call1(&JsValue::NULL, &JsValue::from_str(&msg));
            }
        }
    }
    refresh_commands(bridge, app);
    theme_override.unwrap_or_else(|| app_is_dark(app))
}

pub fn app_is_dark(app: &DesignApp) -> bool {
    matches!(
        app.ui.brightness,
        designcraft_ui_egui::theme::Brightness::Dark
            | designcraft_ui_egui::theme::Brightness::MediumDark
            | designcraft_ui_egui::theme::Brightness::HighContrast
    )
}

fn apply_theme_to_app(app: &mut DesignApp, ctx: &egui::Context, dark: bool) {
    let target = if dark { "dark" } else { "light" };
    let _ = app.run("window.brightness", json!({ "brightness": target }));
    crate::theme::sync_document_theme(dark);
    crate::theme::apply_palette(ctx, dark);
    ctx.request_repaint();
}

fn dispatch_rpc(bridge: &SharedBridge, app: &mut DesignApp, ctx: &egui::Context, method: &str, params: Value) -> Result<Value, String> {
    match method {
        "commands.list" | "engine.commands" => Ok(Value::Array(control::all_commands(app).as_array().cloned().unwrap_or_default())),
        "commands.describe" => {
            let id = params.get("id").or_else(|| params.get("command")).and_then(Value::as_str).unwrap_or("");
            Ok(find_command(&bridge.borrow().commands, id).unwrap_or(Value::Null))
        }
        "theme.get" => {
            let dark = app_is_dark(app);
            Ok(json!({ "theme": if dark { "dark" } else { "light" }, "dark": dark }))
        }
        "theme.set" => {
            let mode = params.get("theme").or_else(|| params.get("mode")).and_then(Value::as_str);
            let dark = set_theme_sync(bridge, mode);
            apply_theme_to_app(app, ctx, dark);
            Ok(json!({ "theme": if dark { "dark" } else { "light" }, "dark": dark }))
        }
        "io.formats" => Ok(io_formats_value()),
        "io.importError" => Err(params.get("error").and_then(Value::as_str).unwrap_or("invalid byte payload").to_string()),
        "io.import" => handle_io_import(bridge, app, &params),
        "io.export" => handle_io_export(app, ctx, &params),
        "handoff.emit" => {
            let target = params.get("target").and_then(Value::as_str).unwrap_or("");
            let payload = params.get("payload").cloned().unwrap_or(Value::Null);
            emit_handoff(target, &payload);
            Ok(json!({ "ok": true, "target": target }))
        }
        "fogbreak.inspect" => Ok(json!({
            "engine": ENGINE_ID,
            "document": app.run("document.inspect", json!({})).ok(),
            "ui": control::inspect(app, ctx),
        })),
        "fogbreak.screenshot" | "ui.screenshot" => capture_canvas_png(),
        "engine.execute" | "command" => {
            let id = params.get("command").or_else(|| params.get("id")).and_then(Value::as_str).ok_or("missing `command`")?;
            let args = params.get("params").cloned().unwrap_or_else(|| json!({}));
            run_app_command(app, ctx, id, args)
        }
        "document.inspect" => app.run("document.inspect", json!({})),
        "ui.inspect" => Ok(control::inspect(app, ctx)),
        "file.openBytes" => handle_io_import(bridge, app, &params),
        "app.open" | "app.export" => forward_to_control(app, ctx, method, params),
        other if other.starts_with("ui.") => forward_to_control(app, ctx, other, params),
        other => run_app_command(app, ctx, other, params),
    }
}

fn forward_to_control(app: &mut DesignApp, ctx: &egui::Context, method: &str, params: Value) -> Result<Value, String> {
    let (req, _rx) = control::ControlRequest::new(method, params);
    match control::handle(app, ctx, &req) {
        control::Outcome::Done(v) => {
            if v.get("ok").and_then(Value::as_bool) == Some(false) {
                Err(v.get("error").and_then(Value::as_str).unwrap_or("control call failed").to_string())
            } else {
                Ok(v.get("result").cloned().unwrap_or(v))
            }
        }
        control::Outcome::Screenshot { .. } => capture_canvas_png(),
    }
}

fn run_app_command(app: &mut DesignApp, ctx: &egui::Context, id: &str, params: Value) -> Result<Value, String> {
    let normalized = if params.is_null() { json!({}) } else { params };
    let res = app.run(id, normalized);
    ctx.request_repaint();
    res
}

fn handle_io_import(bridge: &SharedBridge, app: &mut DesignApp, params: &Value) -> Result<Value, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("document.designcraft");
    let b64 = params.get("base64").and_then(Value::as_str).ok_or("missing `base64`")?;
    let bytes = designcraft_engine::cmd::base64_decode(b64);
    let len = bytes.len();
    let result = open_or_place_bytes(bridge, app, name, bytes)?;
    emit_open(name, len);
    Ok(json!({ "ok": true, "name": name, "bytes": len, "result": result }))
}

fn open_or_place_bytes(bridge: &SharedBridge, app: &mut DesignApp, name: &str, bytes: Vec<u8>) -> Result<Value, String> {
    let lower = name.to_ascii_lowercase();
    let is_doc = lower.ends_with(".designcraft") || lower.ends_with(".idml") || lower.ends_with(".json");
    if is_doc {
        let b64 = designcraft_engine::cmd::base64_encode(&bytes);
        return app.run("file.openBytes", json!({ "name": name, "base64": b64 }));
    }
    let inbox = bridge.borrow().inbox.clone();
    let target = app.session.active().map(|d| d.uid);
    if let Ok(mut guard) = inbox.lock() {
        guard.push(ImportedFile {
            request: ImportRequest { purpose: "open".to_string(), target, wanted: Vec::new() },
            name: name.to_string(),
            bytes,
        });
    }
    Ok(json!({ "queued": true, "name": name }))
}

fn handle_io_export(app: &mut DesignApp, ctx: &egui::Context, params: &Value) -> Result<Value, String> {
    let doc_title = app.session.active().map(|d| d.doc.title.clone()).unwrap_or_else(|| "untitled".to_string());
    let fmt = params.get("format").and_then(Value::as_str).unwrap_or("designcraft").trim().to_ascii_lowercase();
    let (ext, mime, bytes) = export_bytes_by_format(app, ctx, params, &fmt)?;
    let filename = params
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{doc_title}.{ext}"));
    let b64 = designcraft_engine::cmd::base64_encode(&bytes);
    emit_save(&filename, Some(&fmt), &bytes);
    Ok(json!({
        "name": filename,
        "format": fmt,
        "mimeType": mime,
        "bytes": bytes.len(),
        "base64": b64,
    }))
}

fn export_bytes_by_format(app: &mut DesignApp, ctx: &egui::Context, params: &Value, fmt: &str) -> Result<(&'static str, &'static str, Vec<u8>), String> {
    match fmt {
        "designcraft" | "" => {
            let res = app.run("file.serialize", json!({}))?;
            Ok(("designcraft", "application/vnd.fogbreak.design+zip", decode_b64_field(&res)?))
        }
        "idml" => {
            let res = app.run("file.exportIdml", clean_export_params(params))?;
            Ok(("idml", "application/vnd.adobe.indesign-idml-package", decode_b64_field(&res)?))
        }
        "pdf" => {
            let res = app.run("file.exportPdf", clean_export_params(params))?;
            Ok(("pdf", "application/pdf", decode_b64_field(&res)?))
        }
        "epub" => {
            let res = app.run("file.exportEpub", clean_export_params(params))?;
            Ok(("epub", "application/epub+zip", decode_b64_field(&res)?))
        }
        "fixed-epub" | "fixedepub" => {
            let res = app.run("file.exportFixedEpub", clean_export_params(params))?;
            Ok(("epub", "application/epub+zip", decode_b64_field(&res)?))
        }
        "html" => {
            let res = app.run("file.exportHtml", clean_export_params(params))?;
            let text = res.get("text").and_then(Value::as_str).ok_or("missing `text` in HTML export")?;
            Ok(("html", "text/html; charset=utf-8", text.as_bytes().to_vec()))
        }
        "pptx" => {
            let res = app.run("file.exportPptx", clean_export_params(params))?;
            Ok(("pptx", "application/vnd.openxmlformats-officedocument.presentationml.presentation", decode_b64_field(&res)?))
        }
        "txt" | "rtf" | "tagged" => {
            let mut opts = clean_export_params(params);
            if let Some(obj) = opts.as_object_mut() {
                obj.insert("format".into(), json!(fmt));
            }
            let res = app.run("file.exportText", opts)?;
            let text = res.get("text").and_then(Value::as_str).ok_or("missing `text` in text export")?;
            let (ext, mime) = if fmt == "rtf" { ("rtf", "application/rtf") } else { ("txt", "text/plain; charset=utf-8") };
            Ok((ext, mime, text.as_bytes().to_vec()))
        }
        "png" => {
            let res = forward_to_control(app, ctx, "ui.render", clean_export_params(params))?;
            let b64 = res.get("pngBase64").and_then(Value::as_str).ok_or("missing `pngBase64`")?;
            Ok(("png", "image/png", designcraft_engine::cmd::base64_decode(b64)))
        }
        "jpg" | "jpeg" => {
            let bytes = render_jpeg_page(app, ctx, params)?;
            Ok(("jpg", "image/jpeg", bytes))
        }
        other => Err(format!("unsupported export format `{other}`")),
    }
}

fn render_jpeg_page(app: &DesignApp, ctx: &egui::Context, params: &Value) -> Result<Vec<u8>, String> {
    let st = app.session.active().ok_or("no document")?;
    let current = control::inspect(app, ctx).get("currentPage").and_then(Value::as_u64).unwrap_or(0) as usize;
    let page = params.get("page").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(current);
    let scale = params.get("scale").and_then(Value::as_f64).unwrap_or(2.0);
    let quality = params.get("quality").and_then(Value::as_u64).unwrap_or(90).clamp(1, 100) as u8;
    let mut renderer = designcraft_render::Renderer::new();
    let img = renderer
        .render_page(
            &st.doc,
            &app.session.cache,
            page,
            scale,
            params.get("bleed").and_then(Value::as_bool).unwrap_or(false),
            &designcraft_render::RenderOptions { printing_only: true, ..Default::default() },
        )
        .ok_or("no such page")?;
    Ok(img.to_jpeg(quality))
}

fn clean_export_params(params: &Value) -> Value {
    let Some(obj) = params.as_object() else {
        return json!({});
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        if !matches!(k.as_str(), "format" | "name" | "path" | "quality") {
            out.insert(k.clone(), v.clone());
        }
    }
    Value::Object(out)
}

fn decode_b64_field(res: &Value) -> Result<Vec<u8>, String> {
    let b64 = res.get("base64").and_then(Value::as_str).ok_or("missing `base64` payload")?;
    Ok(designcraft_engine::cmd::base64_decode(b64))
}

fn capture_canvas_png() -> Result<Value, String> {
    let doc = web_sys::window().and_then(|w| w.document()).ok_or("document unavailable")?;
    let el = doc.get_element_by_id(CANVAS_ID).ok_or("canvas element not found")?;
    let canvas: web_sys::HtmlCanvasElement = el.dyn_into().map_err(|_| "element is not a canvas".to_string())?;
    let url = canvas.to_data_url_with_type("image/png").map_err(|_| "canvas capture failed".to_string())?;
    Ok(json!({
        "dataUrl": url,
        "mimeType": "image/png",
        "width": canvas.width(),
        "height": canvas.height(),
    }))
}

fn io_formats_value() -> Value {
    json!({
        "import": ["designcraft", "idml", "pdf", "svg", "png", "jpg", "jpeg", "webp", "tif", "tiff", "psd", "eps", "docx", "rtf", "txt", "md", "ase"],
        "export": ["designcraft", "idml", "pdf", "epub", "fixed-epub", "html", "pptx", "png", "jpg", "jpeg", "txt", "rtf"],
    })
}

fn filter_commands(commands: &[Value], query: &str) -> Value {
    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return Value::Array(commands.to_vec());
    }
    let filtered: Vec<Value> = commands
        .iter()
        .filter(|entry| command_matches(entry, &needle))
        .cloned()
        .collect();
    Value::Array(filtered)
}

fn command_matches(entry: &Value, needle: &str) -> bool {
    ["id", "label", "params", "shortcut"].iter().any(|field| {
        entry
            .get(*field)
            .and_then(Value::as_str)
            .is_some_and(|val| val.to_ascii_lowercase().contains(needle))
    })
}

fn find_command(commands: &[Value], wanted: &str) -> Option<Value> {
    let w = wanted.trim();
    if w.is_empty() {
        return None;
    }
    commands
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(w))
        .cloned()
}

fn decode_bytes(val: &JsValue) -> Result<Vec<u8>, String> {
    if let Some(s) = val.as_string() {
        return Ok(designcraft_engine::cmd::base64_decode(&s));
    }
    if val.is_instance_of::<js_sys::Uint8Array>() {
        let arr = js_sys::Uint8Array::new(val);
        return Ok(arr.to_vec());
    }
    if val.is_instance_of::<js_sys::ArrayBuffer>() {
        let arr = js_sys::Uint8Array::new(val);
        return Ok(arr.to_vec());
    }
    if js_sys::Array::is_array(val) {
        let arr = js_sys::Array::from(val);
        let mut out = Vec::with_capacity(arr.length() as usize);
        for item in arr.iter() {
            let n = item.as_f64().ok_or("byte array element must be numeric")?;
            out.push((n as i64).clamp(0, 255) as u8);
        }
        return Ok(out);
    }
    Err("expected Uint8Array, ArrayBuffer, number[], or base64 string".to_string())
}

pub fn emit_ready(rpc_key: &str, command_count: usize) {
    emit_event(
        "ready",
        &json!({
            "engine": ENGINE_ID,
            "rpcKey": rpc_key,
            "commandCount": command_count,
            "version": env!("CARGO_PKG_VERSION"),
        }),
    );
}

pub fn emit_failed(error: &str) {
    emit_event("failed", &json!({ "engine": ENGINE_ID, "error": error }));
}

pub fn emit_dirty(dirty: bool, active_document: Option<usize>, title: Option<&str>) {
    emit_event(
        "dirty",
        &json!({
            "engine": ENGINE_ID,
            "dirty": dirty,
            "activeDocument": active_document,
            "title": title,
        }),
    );
}

pub fn emit_save(name: &str, format: Option<&str>, bytes: &[u8]) {
    emit_event(
        "save",
        &json!({
            "engine": ENGINE_ID,
            "name": name,
            "format": format,
            "bytes": bytes.len(),
            "base64": designcraft_engine::cmd::base64_encode(bytes),
        }),
    );
}

pub fn emit_open(name: &str, byte_count: usize) {
    emit_event("open", &json!({ "engine": ENGINE_ID, "name": name, "bytes": byte_count }));
}

pub fn emit_handoff(target: &str, payload: &Value) {
    emit_event("handoff", &json!({ "engine": ENGINE_ID, "target": target, "payload": payload }));
}

pub fn emit_theme(dark: bool) {
    emit_event(
        "theme",
        &json!({
            "engine": ENGINE_ID,
            "theme": if dark { "dark" } else { "light" },
            "dark": dark,
        }),
    );
}

fn emit_event(suffix: &str, detail: &Value) {
    let Some(win) = web_sys::window() else {
        return;
    };
    let name = format!("{ENGINE_ID}:{suffix}");
    let init = web_sys::CustomEventInit::new();
    init.set_bubbles(true);
    init.set_detail(&to_js(detail));
    let Ok(ev) = web_sys::CustomEvent::new_with_event_init_dict(&name, &init) else {
        return;
    };
    let _ = win.dispatch_event(&ev);
    if let Some(canvas) = win.document().and_then(|d| d.get_element_by_id(CANVAS_ID)) {
        let _ = canvas.dispatch_event(&ev);
    }
}

fn to_js(val: &Value) -> JsValue {
    let s = serde_json::to_string(val).unwrap_or_else(|_| "null".to_string());
    js_sys::JSON::parse(&s).unwrap_or(JsValue::NULL)
}

fn from_js(val: &JsValue) -> Value {
    if val.is_null() || val.is_undefined() {
        return Value::Null;
    }
    let Ok(s) = js_sys::JSON::stringify(val) else {
        return Value::Null;
    };
    s.as_string()
        .and_then(|txt| serde_json::from_str::<Value>(&txt).ok())
        .unwrap_or(Value::Null)
}

fn set_prop(target: &JsValue, key: &str, val: &JsValue) -> Result<(), String> {
    js_sys::Reflect::set(target, &JsValue::from_str(key), val).map(|_| ()).map_err(|_| format!("failed to set host property `{key}`"))
}

trait ClosureExt {
    fn keep_no_arg_other(&mut self, c: Closure<dyn FnMut() -> JsValue>);
    fn keep_one_arg_ret(&mut self, c: Closure<dyn FnMut(JsValue) -> JsValue>);
    fn keep_one_arg_promise(&mut self, c: Closure<dyn FnMut(JsValue) -> js_sys::Promise>);
    fn keep_two_arg_ret(&mut self, c: Closure<dyn FnMut(JsValue, JsValue) -> JsValue>);
    fn keep_two_arg_promise(&mut self, c: Closure<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>);
}

impl ClosureExt for HostBridge {
    fn keep_no_arg_other(&mut self, c: Closure<dyn FnMut() -> JsValue>) {
        self.no_arg_ret.push(c);
    }
    fn keep_one_arg_ret(&mut self, c: Closure<dyn FnMut(JsValue) -> JsValue>) {
        self.one_arg_ret.push(c);
    }
    fn keep_one_arg_promise(&mut self, c: Closure<dyn FnMut(JsValue) -> js_sys::Promise>) {
        self.one_arg_promise.push(c);
    }
    fn keep_two_arg_ret(&mut self, c: Closure<dyn FnMut(JsValue, JsValue) -> JsValue>) {
        self.two_arg_ret.push(c);
    }
    fn keep_two_arg_promise(&mut self, c: Closure<dyn FnMut(JsValue, JsValue) -> js_sys::Promise>) {
        self.two_arg_promise.push(c);
    }
}
