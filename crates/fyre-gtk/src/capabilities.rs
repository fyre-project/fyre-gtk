//! Layer 2 built-in privacy-safe GTK 4 capabilities (`SPEC.md` §8.2 Tier A):
//! - [`GtkClipboardCapability`] (`"fyre.clipboard"`): GDK clipboard (`gdk::Display::clipboard`) + injectable/in-memory fallback
//! - [`GtkFilePickerCapability`] (`"fyre.filePicker"`): GTK 4 `FileDialog` hook + injectable handler
//! - [`GtkShareCapability`] (`"fyre.share"`): GTK 4 `UriLauncher` / XDG portal hook + injectable handler
//!
//! Desktop haptics (`fyre.haptics`) is skipped under `SPEC.md` §1.3 (no desktop haptic motor).
//! Privacy-sensitive capabilities (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`) live
//! strictly in separate Layer-3 opt-in crates (`fyre-location`, `fyre-motion`, `fyre-notifications`)
//! and are NEVER linked here!

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fyre_bridge::{FyreCapability, JsonValue, write_json_string};
use gtk4::{gdk, gio, glib};
use gtk4::prelude::*;

// ============================================================================
// 1. fyre.clipboard — GTK 4 / GDK Clipboard + Injectable Fallback
// ============================================================================

/// Built-in privacy-safe clipboard capability (`"fyre.clipboard"`).
/// Synchronizes with `gdk::Display::default().clipboard()` when running on an active
/// GTK 4 main thread, and maintains a thread-safe in-memory buffer for deterministic
/// headless / unit testing.
pub struct GtkClipboardCapability {
    buffer: Mutex<String>,
    use_gdk_display: bool,
}

impl Default for GtkClipboardCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkClipboardCapability {
    #[must_use]
    pub fn new() -> Self {
        Self { buffer: Mutex::new(String::new()), use_gdk_display: true }
    }

    /// Creates an in-memory-only clipboard instance (useful for isolated unit tests).
    #[must_use]
    pub fn in_memory() -> Self {
        Self { buffer: Mutex::new(String::new()), use_gdk_display: false }
    }

    pub fn write_string(&self, text: &str) {
        if let Ok(mut buf) = self.buffer.lock() {
            buf.clear();
            buf.push_str(text);
        }
        if self.use_gdk_display
            && gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            display.clipboard().set_text(text);
        }
    }

    #[must_use]
    pub fn read_string(&self) -> String {
        if self.use_gdk_display
            && gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            let clipboard = display.clipboard();
            let cached = self.buffer.lock().map(|g| g.clone()).unwrap_or_default();
            if clipboard.is_local() && !cached.is_empty() {
                return cached;
            }
            let result: Rc<RefCell<Option<Option<String>>>> = Rc::new(RefCell::new(None));
            let res_c = Rc::clone(&result);
            clipboard.read_text_async(gio::Cancellable::NONE, move |res| {
                let text = res.ok().flatten().map(|s| s.to_string());
                *res_c.borrow_mut() = Some(text);
            });
            let ctx = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_millis(50);
            while result.borrow().is_none() && Instant::now() < deadline {
                if !ctx.iteration(false) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            if let Some(Some(text)) = result.borrow_mut().take() {
                if let Ok(mut buf) = self.buffer.lock() {
                    *buf = text.clone();
                }
                return text;
            }
            return cached;
        }
        self.buffer.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapability for GtkClipboardCapability {
    fn id(&self) -> &str {
        "fyre.clipboard"
    }

    fn supported_methods(&self) -> &[&str] {
        &["read", "write", "readString", "writeString"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "write" | "writeString" | "writeText" => {
                let text = if payload_json.trim().is_empty() {
                    String::new()
                } else {
                    let parsed = JsonValue::parse(payload_json)?;
                    parsed
                        .get("text")
                        .or_else(|| parsed.get("value"))
                        .and_then(JsonValue::as_str)
                        .or_else(|| parsed.as_str())
                        .unwrap_or("")
                        .to_owned()
                };
                self.write_string(&text);
                Ok(format!("{{\"ok\":true,\"bytes\":{}}}", text.len()))
            }
            "read" | "readString" | "readText" => {
                let text = self.read_string();
                let mut out = String::from("{\"text\":");
                write_json_string(&mut out, &text);
                out.push('}');
                Ok(out)
            }
            other => Err(format!("Unsupported fyre.clipboard method '{other}'")),
        }
    }
}

// ============================================================================
// 2. fyre.filePicker — GTK 4 FileDialog + Injectable Handler
// ============================================================================

/// Options passed into `fyre.filePicker.pick` / `pickFiles`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePickerRequest {
    pub accept: Vec<String>,
    pub multiple: bool,
    pub title: Option<String>,
}

pub type FilePickerHandler =
    Arc<dyn Fn(&FilePickerRequest) -> Result<Vec<PathBuf>, String> + Send + Sync>;

/// Built-in privacy-safe user-initiated file picker (`"fyre.filePicker"`).
pub struct GtkFilePickerCapability {
    handler: Mutex<Option<FilePickerHandler>>,
    last_request: Mutex<Option<FilePickerRequest>>,
}

impl Default for GtkFilePickerCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkFilePickerCapability {
    #[must_use]
    pub fn new() -> Self {
        Self { handler: Mutex::new(None), last_request: Mutex::new(None) }
    }

    /// Creates a file picker backed by a deterministic injectable handler (tests or host dialog bridge).
    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&FilePickerRequest) -> Result<Vec<PathBuf>, String> + Send + Sync + 'static,
    {
        Self {
            handler: Mutex::new(Some(Arc::new(handler))),
            last_request: Mutex::new(None),
        }
    }

    /// Configures a native `gtk4::FileDialog` matching `req` on the GTK main thread.
    #[must_use]
    pub fn build_gtk_file_dialog(req: &FilePickerRequest) -> gtk4::FileDialog {
        let dialog = gtk4::FileDialog::builder()
            .modal(true)
            .title(req.title.as_deref().unwrap_or("Select File"))
            .build();
        if !req.accept.is_empty() {
            let filter = gtk4::FileFilter::new();
            for pat in &req.accept {
                if pat.contains('/') {
                    filter.add_mime_type(pat);
                } else {
                    filter.add_suffix(pat.trim_start_matches('.'));
                }
            }
            dialog.set_default_filter(Some(&filter));
        }
        dialog
    }

    #[must_use]
    pub fn last_request(&self) -> Option<FilePickerRequest> {
        self.last_request.lock().ok().and_then(|g| g.clone())
    }
}

impl FyreCapability for GtkFilePickerCapability {
    fn id(&self) -> &str {
        "fyre.filePicker"
    }

    fn supported_methods(&self) -> &[&str] {
        &["pick", "pickFiles"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "pick" | "pickFiles" => {
                let parsed = if payload_json.trim().is_empty() {
                    JsonValue::Object(BTreeMap::new())
                } else {
                    JsonValue::parse(payload_json)?
                };
                let accept = parsed
                    .get("accept")
                    .and_then(JsonValue::as_array)
                    .map(|arr| arr.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                let multiple = parsed.get("multiple").and_then(JsonValue::as_bool).unwrap_or(false);
                let title = parsed.get("title").and_then(JsonValue::as_str).map(str::to_owned);
                let req = FilePickerRequest { accept, multiple, title };
                if let Ok(mut guard) = self.last_request.lock() {
                    *guard = Some(req.clone());
                }

                let handler_opt = self.handler.lock().ok().and_then(|g| g.clone());
                if let Some(handler) = handler_opt {
                    let paths = handler(&req)?;
                    return Ok(format_file_picker_result(&paths, false));
                }
                if gtk4::is_initialized_main_thread()
                    && let Some(win) = active_mapped_gtk_window()
                {
                    let dialog = Self::build_gtk_file_dialog(&req);
                    let picked: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
                    let main_loop = glib::MainLoop::new(None, false);
                    let picked_c = Rc::clone(&picked);
                    let loop_c = main_loop.clone();
                    if req.multiple {
                        dialog.open_multiple(Some(&win), gio::Cancellable::NONE, move |res| {
                            if let Ok(list) = res {
                                let mut out = picked_c.borrow_mut();
                                for i in 0..list.n_items() {
                                    if let Some(obj) = list.item(i)
                                        && let Ok(file) = obj.downcast::<gio::File>()
                                        && let Some(p) = file.path()
                                    {
                                        out.push(p);
                                    }
                                }
                            }
                            loop_c.quit();
                        });
                    } else {
                        dialog.open(Some(&win), gio::Cancellable::NONE, move |res| {
                            if let Ok(file) = res
                                && let Some(p) = file.path()
                            {
                                picked_c.borrow_mut().push(p);
                            }
                            loop_c.quit();
                        });
                    }
                    main_loop.run();
                    let paths = picked.borrow().clone();
                    return Ok(format_file_picker_result(&paths, true));
                }
                Ok("{\"cancelled\":true,\"files\":[],\"portal\":\"gtk4::FileDialog\"}".to_owned())
            }
            other => Err(format!("Unsupported fyre.filePicker method '{other}'")),
        }
    }
}

// ============================================================================
// 3. fyre.share — GTK 4 UriLauncher / XDG Portal Share + Injectable Handler
// ============================================================================

/// Payload sent to `fyre.share.share`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharePayload {
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
}

pub type ShareHandler = Arc<dyn Fn(&SharePayload) -> Result<(), String> + Send + Sync>;

/// Built-in privacy-safe share capability (`"fyre.share"`) using `gtk4::UriLauncher` / XDG portal
/// when live and an injectable handler for tests.
pub struct GtkShareCapability {
    handler: Mutex<Option<ShareHandler>>,
    history: Mutex<Vec<SharePayload>>,
}

impl Default for GtkShareCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkShareCapability {
    #[must_use]
    pub fn new() -> Self {
        Self { handler: Mutex::new(None), history: Mutex::new(Vec::new()) }
    }

    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&SharePayload) -> Result<(), String> + Send + Sync + 'static,
    {
        Self { handler: Mutex::new(Some(Arc::new(handler))), history: Mutex::new(Vec::new()) }
    }

    #[must_use]
    pub fn history(&self) -> Vec<SharePayload> {
        self.history.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapability for GtkShareCapability {
    fn id(&self) -> &str {
        "fyre.share"
    }

    fn supported_methods(&self) -> &[&str] {
        &["share"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "share" {
            return Err(format!("Unsupported fyre.share method '{method}'"));
        }
        let parsed = if payload_json.trim().is_empty() {
            JsonValue::Object(BTreeMap::new())
        } else {
            JsonValue::parse(payload_json)?
        };
        let payload = SharePayload {
            title: parsed.get("title").and_then(JsonValue::as_str).map(str::to_owned),
            text: parsed.get("text").and_then(JsonValue::as_str).map(str::to_owned),
            url: parsed.get("url").and_then(JsonValue::as_str).map(str::to_owned),
        };
        if let Some(ref url) = payload.url {
            crate::attributes::sanitize_url(url, false)?;
        }
        if let Ok(mut hist) = self.history.lock() {
            hist.push(payload.clone());
        }
        let handler_opt = self.handler.lock().ok().and_then(|g| g.clone());
        if let Some(handler) = handler_opt {
            handler(&payload)?;
        } else if gtk4::is_initialized_main_thread() {
            if let Some(ref uri) = payload.url {
                let win = active_mapped_gtk_window();
                let launcher = gtk4::UriLauncher::new(uri);
                launcher.launch(win.as_ref(), gio::Cancellable::NONE, |_| {});
            } else if let Some(ref text) = payload.text
                && let Some(display) = gdk::Display::default()
            {
                display.clipboard().set_text(text);
            }
        }
        Ok("{\"ok\":true,\"shared\":true}".to_owned())
    }
}

fn active_mapped_gtk_window() -> Option<gtk4::Window> {
    for w in gtk4::Window::list_toplevels() {
        if let Ok(win) = w.downcast::<gtk4::Window>()
            && win.is_visible()
            && win.is_mapped()
        {
            return Some(win);
        }
    }
    None
}

fn format_file_picker_result(paths: &[PathBuf], include_portal: bool) -> String {
    let items: Vec<JsonValue> = paths
        .iter()
        .map(|p| JsonValue::String(p.to_string_lossy().into_owned()))
        .collect();
    let mut obj = BTreeMap::new();
    obj.insert("cancelled".to_owned(), JsonValue::Bool(items.is_empty()));
    obj.insert("files".to_owned(), JsonValue::Array(items));
    if include_portal {
        obj.insert("portal".to_owned(), JsonValue::String("gtk4::FileDialog".to_owned()));
    }
    JsonValue::Object(obj).to_json_string()
}
