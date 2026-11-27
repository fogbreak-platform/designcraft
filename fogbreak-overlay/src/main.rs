//! Fogbreak Design — WebGPU/WASM host overlay.

#[cfg(target_arch = "wasm32")]
mod host_bridge;
mod theme;

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("fogbreak-design must be compiled and served for wasm32-unknown-unknown (via Trunk)");
}

#[cfg(target_arch = "wasm32")]
fn main() {
    wasm_bindgen_futures::spawn_local(async {
        if let Err(err) = start().await {
            show_error(&err);
            host_bridge::emit_failed(&err);
        }
    });
}

#[cfg(target_arch = "wasm32")]
mod web {
    use designcraft_engine::Session;
    use designcraft_ui_egui::{DesignApp, ImportRequest, ImportedFile, Inbox, Services};
    use serde_json::json;
    use wasm_bindgen::JsCast;

    use crate::{host_bridge, theme};

    pub struct FogbreakDesignApp {
        app: DesignApp,
        bridge: host_bridge::SharedBridge,
        inbox: Inbox,
        last_dark: bool,
        last_dirty: Option<(Option<usize>, bool, Option<String>)>,
        ready_emitted: bool,
    }

    pub async fn start() -> Result<(), String> {
        let doc = web_sys::window().and_then(|w| w.document()).ok_or("document unavailable")?;
        let canvas_el = doc.get_element_by_id(host_bridge::CANVAS_ID).ok_or("canvas element not found")?;
        let canvas: web_sys::HtmlCanvasElement = canvas_el.dyn_into().map_err(|_| "element is not a canvas".to_string())?;

        let dark = theme::initial_dark_mode();
        theme::sync_document_theme(dark);

        let inbox: Inbox = Inbox::default();
        let bridge = host_bridge::new_shared(inbox.clone(), dark);
        host_bridge::install(&bridge)?;

        let options = eframe::WebOptions::default();
        let runner = eframe::WebRunner::new();
        let bridge_for_app = std::rc::Rc::clone(&bridge);
        let inbox_for_app = inbox.clone();

        runner
            .start(
                canvas,
                options,
                Box::new(move |cc| Ok(Box::new(build_app(&cc.egui_ctx, bridge_for_app, inbox_for_app, dark)))),
            )
            .await
            .map_err(|e| format!("WebRunner start failed: {e:?}"))
    }

    fn build_app(ctx: &egui::Context, bridge: host_bridge::SharedBridge, inbox: Inbox, dark: bool) -> FogbreakDesignApp {
        theme::apply_palette(ctx, dark);
        let services = build_services(inbox.clone(), ctx.clone());
        let mut session = Session::new();
        if let Some(doc_param) = query_param("sample")
            && matches!(doc_param.as_str(), "1" | "true" | "yes")
        {
            let _ = session.execute("file.newSample", &json!({}));
        }
        let mut app = DesignApp::new(session, services);
        let target = if dark { "dark" } else { "light" };
        let _ = app.run("window.brightness", json!({ "brightness": target }));
        host_bridge::attach_ctx(&bridge, ctx, &app);
        FogbreakDesignApp {
            app,
            bridge,
            inbox,
            last_dark: dark,
            last_dirty: None,
            ready_emitted: false,
        }
    }

    fn build_services(inbox: Inbox, ctx: egui::Context) -> Services {
        let open_inbox = inbox.clone();
        let open_ctx = ctx.clone();
        Services {
            open_async: Some(Box::new(move |request: ImportRequest| {
                let inbox_clone = open_inbox.clone();
                let ctx_clone = open_ctx.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let multi = request.purpose == "place";
                    let dialog = rfd::AsyncFileDialog::new();
                    if multi {
                        if let Some(handles) = dialog.pick_files().await {
                            for handle in handles {
                                let name = handle.file_name();
                                let bytes = handle.read().await;
                                push_imported(&inbox_clone, request.clone(), name, bytes);
                            }
                            ctx_clone.request_repaint();
                        }
                    } else if let Some(handle) = dialog.pick_file().await {
                        let name = handle.file_name();
                        let bytes = handle.read().await;
                        push_imported(&inbox_clone, request, name, bytes);
                        ctx_clone.request_repaint();
                    }
                });
            })),
            download: Some(Box::new(|name: &str, bytes: &[u8]| trigger_browser_download(name, bytes))),
            write: Some(Box::new(|path: &str, bytes: &[u8]| trigger_browser_download(path, bytes))),
            inbox: Some(inbox),
            ..Default::default()
        }
    }

    fn push_imported(inbox: &Inbox, request: ImportRequest, name: String, bytes: Vec<u8>) {
        if let Ok(mut guard) = inbox.lock() {
            guard.push(ImportedFile { request, name, bytes });
        }
    }

    fn trigger_browser_download(name: &str, bytes: &[u8]) -> Result<(), String> {
        let doc = web_sys::window().and_then(|w| w.document()).ok_or("document unavailable")?;
        let arr = js_sys::Uint8Array::from(bytes);
        let parts = js_sys::Array::of1(&arr);
        let opts = web_sys::BlobPropertyBag::new();
        opts.set_type("application/octet-stream");
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &opts).map_err(|_| "blob creation failed".to_string())?;
        let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|_| "object URL creation failed".to_string())?;
        let el = doc.create_element("a").map_err(|_| "anchor creation failed".to_string())?;
        let anchor: web_sys::HtmlAnchorElement = el.dyn_into().map_err(|_| "element is not anchor".to_string())?;
        let filename = std::path::Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("export.bin");
        anchor.set_href(&url);
        anchor.set_download(filename);
        if let Some(body) = doc.body() {
            let _ = body.append_child(&anchor);
            anchor.click();
            let _ = body.remove_child(&anchor);
        }
        let _ = web_sys::Url::revoke_object_url(&url);
        host_bridge::emit_save(filename, None, bytes);
        Ok(())
    }

    impl eframe::App for FogbreakDesignApp {
        fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
            self.enqueue_dropped_files(ctx);
            self.app.logic(ctx);
            let dark = host_bridge::drain_bridge(&self.bridge, &mut self.app, ctx);
            if dark != self.last_dark {
                self.last_dark = dark;
                theme::sync_document_theme(dark);
                theme::apply_palette(ctx, dark);
                host_bridge::emit_theme(dark);
            }
            self.sync_dirty_event();
        }

        fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
            self.app.raw_input_hook(ctx, raw);
        }

        fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
            self.app.ui(ui);
            if !self.ready_emitted {
                self.ready_emitted = true;
                hide_loading();
                let rpc_key = self.bridge.borrow().rpc_key.clone();
                let count = self.bridge.borrow().commands.len();
                host_bridge::emit_ready(&rpc_key, count);
            }
        }
    }

    impl FogbreakDesignApp {
        fn enqueue_dropped_files(&self, ctx: &egui::Context) {
            let dropped = ctx.input(|i| i.raw.dropped_files.clone());
            if dropped.is_empty() {
                return;
            }
            let target = self.app.session.active().map(|d| d.uid);
            for file in dropped {
                let inbox = self.inbox.clone();
                let ctx_c = ctx.clone();
                let name = egui::DroppedFile::path(file.as_ref())
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("dropped")
                    .to_string();
                wasm_bindgen_futures::spawn_local(async move {
                    if let Ok(bytes) = egui::DroppedFile::bytes_async(file.as_ref()).await {
                        push_imported(
                            &inbox,
                            ImportRequest { purpose: "drop".to_string(), target, wanted: Vec::new() },
                            name,
                            bytes,
                        );
                        ctx_c.request_repaint();
                    }
                });
            }
        }

        fn sync_dirty_event(&mut self) {
            let idx = self.app.session.active_index();
            let active = self.app.session.active();
            let dirty = active.is_some_and(|d| d.is_dirty());
            let title = active.map(|d| d.title());
            let state = (idx, dirty, title.clone());
            if self.last_dirty.as_ref() != Some(&state) {
                self.last_dirty = Some(state);
                host_bridge::emit_dirty(dirty, idx, title.as_deref());
            }
        }
    }

    fn query_param(key: &str) -> Option<String> {
        let search = web_sys::window()?.location().search().ok()?;
        let query = search.strip_prefix('?').unwrap_or(&search);
        form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
    }

    fn hide_loading() {
        if let Some(doc) = web_sys::window().and_then(|w| w.document())
            && let Some(el) = doc.get_element_by_id("fogbreak_loading")
        {
            let _ = el.set_attribute("hidden", "true");
        }
    }

    pub fn show_error(msg: &str) {
        hide_loading();
        if let Some(doc) = web_sys::window().and_then(|w| w.document()) {
            if let Some(txt) = doc.get_element_by_id("fogbreak_error_message") {
                txt.set_text_content(Some(msg));
            }
            if let Some(box_el) = doc.get_element_by_id("fogbreak_error") {
                let _ = box_el.remove_attribute("hidden");
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
use web::{show_error, start};
