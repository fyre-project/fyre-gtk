//! Layer 2 built-in privacy-safe GTK 4 capabilities (`SPEC.md` §8.2 Tier A):
//! - [`GtkClipboardCapability`] (`"fyre.clipboard"`): GDK clipboard (`gdk::Display::clipboard`) + in-memory fallback
//! - [`GtkFilePickerCapability`] (`"fyre.filePicker"`): user-initiated GTK 4 `FileDialog` (ZERO nested `MainLoop`,
//!   strictly rejects directory listing methods like `"list"`)
//! - [`GtkShareCapability`] (`"fyre.share"`): GTK 4 `UriLauncher` / XDG portal with strict `UrlContext::Share`
//!   (`http`/`https` ONLY — rejects `file://`, `javascript:`, `intent:`, etc.)
//! - [`GtkHapticsCapability`] (`"fyre.haptics"`): opt-in/schema-conformant haptics provider returning honest
//!   `{"ok":false}` on desktop hardware without a haptic motor
//!
//! Privacy-sensitive capabilities (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`) live
//! strictly in separate Layer-3 opt-in crates (`fyre-location`, `fyre-motion`, `fyre-notifications`)
//! and are NEVER linked here!

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreCapabilityProvider, JsonValue, UrlContext, capability_ids, sanitize_url, write_json_string,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};

// ============================================================================
// 1. fyre.clipboard — GTK 4 / GDK Clipboard + In-Memory Fallback
// ============================================================================

/// Built-in privacy-safe clipboard capability (`"fyre.clipboard"`).
///
/// Synchronizes writes with `gdk::Display::default().clipboard()` when on the GTK 4 main thread
/// without ever spinning a nested `glib::MainLoop` or re-entering GTK signal callbacks.
pub struct GtkClipboardCapability {
    buffer: Arc<Mutex<Option<String>>>,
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
        Self {
            buffer: Arc::new(Mutex::new(None)),
            use_gdk_display: true,
        }
    }

    /// Creates an in-memory-only clipboard instance (useful for isolated unit tests).
    #[must_use]
    pub fn in_memory() -> Self {
        Self {
            buffer: Arc::new(Mutex::new(None)),
            use_gdk_display: false,
        }
    }

    pub fn write_string(&self, text: &str) {
        if let Ok(mut buf) = self.buffer.lock() {
            *buf = Some(text.to_owned());
        }
        if self.use_gdk_display
            && gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            display.clipboard().set_text(text);
        }
    }

    /// Returns the current clipboard text without re-entrantly pumping the GTK main context.
    #[must_use]
    pub fn read_option(&self) -> Option<String> {
        if self.use_gdk_display
            && gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            let clipboard = display.clipboard();
            if !clipboard.is_local() {
                // Schedule a non-blocking refresh into the shared buffer for subsequent reads.
                let buf_clone = Arc::clone(&self.buffer);
                clipboard.read_text_async(gio::Cancellable::NONE, move |res| {
                    if let Ok(Some(text)) = res
                        && let Ok(mut guard) = buf_clone.lock()
                    {
                        *guard = Some(text.to_string());
                    }
                });
            }
        }
        self.buffer.lock().ok().and_then(|g| g.clone())
    }

    #[must_use]
    pub fn read_string(&self) -> String {
        self.read_option().unwrap_or_default()
    }
}

impl FyreCapabilityProvider for GtkClipboardCapability {
    fn capability_id(&self) -> &str {
        capability_ids::CLIPBOARD
    }

    fn supported_methods(&self) -> &[&str] {
        &["read", "write"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "write" => {
                if payload_json.trim().is_empty() {
                    return Err("fyre.clipboard.write requires a JSON object with string 'text'".to_owned());
                }
                let parsed = JsonValue::parse(payload_json)?;
                let text = parsed
                    .get("text")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "fyre.clipboard.write requires string field 'text'".to_owned())?;
                self.write_string(text);
                Ok(r#"{"ok":true}"#.to_owned())
            }
            "read" => match self.read_option() {
                Some(text) => {
                    let mut out = String::from(r#"{"text":"#);
                    write_json_string(&mut out, &text);
                    out.push('}');
                    Ok(out)
                }
                None => Ok(r#"{"text":null}"#.to_owned()),
            },
            other => Err(format!("Unsupported fyre.clipboard method '{other}'")),
        }
    }
}

// ============================================================================
// 2. fyre.filePicker — Non-Reentrant User-Initiated File Picker
// ============================================================================

/// Options passed into `fyre.filePicker.pick`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePickerRequest {
    pub accept: Vec<String>,
    pub multiple: bool,
    pub title: Option<String>,
}

pub type FilePickerHandler =
    Arc<dyn Fn(&FilePickerRequest) -> Result<Vec<PathBuf>, String> + Send + Sync>;

/// Built-in privacy-safe user-initiated file picker (`"fyre.filePicker"`).
///
/// Strictly rejects directory-listing methods (`"list"`, `"listDirectory"`, `"readdir"`, `"scan"`)
/// and NEVER spins a nested `glib::MainLoop` on the GTK main thread (eliminating re-entrant
/// `RefCell` borrow panics inside GTK signal callbacks).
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
        Self {
            handler: Mutex::new(None),
            last_request: Mutex::new(None),
        }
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

    /// Launches a native `gtk4::FileDialog` asynchronously on the GTK main thread without
    /// blocking or spinning a nested `glib::MainLoop`, invoking `on_complete` when the user responds.
    pub fn pick_async<F>(req: FilePickerRequest, on_complete: F)
    where
        F: FnOnce(Vec<PathBuf>) + 'static,
    {
        if !gtk4::is_initialized_main_thread() {
            on_complete(Vec::new());
            return;
        }
        let Some(win) = active_mapped_gtk_window() else {
            on_complete(Vec::new());
            return;
        };
        let dialog = Self::build_gtk_file_dialog(&req);
        if req.multiple {
            dialog.open_multiple(Some(&win), gio::Cancellable::NONE, move |res| {
                let mut paths = Vec::new();
                if let Ok(list) = res {
                    for i in 0..list.n_items() {
                        if let Some(obj) = list.item(i)
                            && let Ok(file) = obj.downcast::<gio::File>()
                            && let Some(p) = file.path()
                        {
                            paths.push(p);
                        }
                    }
                }
                on_complete(paths);
            });
        } else {
            dialog.open(Some(&win), gio::Cancellable::NONE, move |res| {
                let mut paths = Vec::new();
                if let Ok(file) = res
                    && let Some(p) = file.path()
                {
                    paths.push(p);
                }
                on_complete(paths);
            });
        }
    }

    #[must_use]
    pub fn last_request(&self) -> Option<FilePickerRequest> {
        self.last_request.lock().ok().and_then(|g| g.clone())
    }
}

impl FyreCapabilityProvider for GtkFilePickerCapability {
    fn capability_id(&self) -> &str {
        capability_ids::FILE_PICKER
    }

    fn supported_methods(&self) -> &[&str] {
        &["pick"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "list" | "listDirectory" | "readdir" | "scan" => Err(format!(
                "Forbidden fyre.filePicker method '{method}': arbitrary directory listing is disallowed; use user-initiated 'pick' only"
            )),
            "pick" => {
                let parsed = if payload_json.trim().is_empty() {
                    JsonValue::Object(BTreeMap::new())
                } else {
                    JsonValue::parse(payload_json)?
                };
                let accept = parsed
                    .get("accept")
                    .and_then(JsonValue::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(JsonValue::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                let multiple = parsed
                    .get("multiple")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let title = parsed
                    .get("title")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned);
                let req = FilePickerRequest {
                    accept,
                    multiple,
                    title,
                };
                if let Ok(mut guard) = self.last_request.lock() {
                    *guard = Some(req.clone());
                }

                let handler_opt = self.handler.lock().ok().and_then(|g| g.clone());
                if let Some(handler) = handler_opt {
                    let paths = handler(&req)?;
                    return Ok(format_file_picker_result(&paths));
                }

                // Off the GTK main thread while GTK is running: dispatch asynchronously onto the
                // main context and block strictly on a non-reentrant channel (ZERO nested MainLoop!).
                if gtk4::is_initialized() && !gtk4::is_initialized_main_thread() {
                    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<PathBuf>>(1);
                    let req_clone = req;
                    glib::MainContext::default().invoke(move || {
                        Self::pick_async(req_clone, move |paths| {
                            let _ = tx.send(paths);
                        });
                    });
                    if let Ok(paths) = rx.recv_timeout(std::time::Duration::from_secs(60)) {
                        return Ok(format_file_picker_result(&paths));
                    }
                    return Ok(r#"{"cancelled":true,"files":[]}"#.to_owned());
                }

                // On the GTK main thread without an injectable synchronous handler: NEVER spin a
                // nested `glib::MainLoop` (would trigger re-entrant RefCell BorrowMutError panics).
                Ok(r#"{"cancelled":true,"files":[]}"#.to_owned())
            }
            other => Err(format!("Unsupported fyre.filePicker method '{other}'")),
        }
    }
}

// ============================================================================
// 3. fyre.share — GTK 4 UriLauncher / XDG Portal Share + Strict URL Policy
// ============================================================================

/// Payload sent to `fyre.share.share`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharePayload {
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
}

pub type ShareHandler = Arc<dyn Fn(&SharePayload) -> Result<(), String> + Send + Sync>;

/// Built-in privacy-safe share capability (`"fyre.share"`) enforcing `UrlContext::Share`
/// (`http` / `https` ONLY — rejects `file://`, `javascript:`, `vbscript:`, `intent:`, `content:`, `data:`).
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
        Self {
            handler: Mutex::new(None),
            history: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&SharePayload) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            handler: Mutex::new(Some(Arc::new(handler))),
            history: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn history(&self) -> Vec<SharePayload> {
        self.history.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl FyreCapabilityProvider for GtkShareCapability {
    fn capability_id(&self) -> &str {
        capability_ids::SHARE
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
        let raw_url = parsed
            .get("url")
            .and_then(JsonValue::as_str)
            .map(str::to_owned);
        let validated_url = if let Some(ref url) = raw_url {
            Some(sanitize_url(url, UrlContext::Share).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let payload = SharePayload {
            title: parsed
                .get("title")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            text: parsed
                .get("text")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            url: validated_url,
        };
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
        Ok(r#"{"cancelled":false,"shared":true}"#.to_owned())
    }
}

// ============================================================================
// 4. fyre.haptics — Schema-Conformant Haptics Capability (Honest Desktop Default)
// ============================================================================

const ALLOWED_HAPTIC_STYLES: [&str; 7] = [
    "light",
    "medium",
    "heavy",
    "selection",
    "success",
    "warning",
    "error",
];

pub type HapticsHandler = Arc<dyn Fn(&str) -> Result<bool, String> + Send + Sync>;

/// Schema-conformant `"fyre.haptics"` provider (`SPEC.md` §8.2).
///
/// Desktop Linux/macOS targets typically lack haptic actuators; without an attached hardware
/// handler, `trigger` validates `style` strictly and honestly returns `{"ok":false}`.
pub struct GtkHapticsCapability {
    handler: Mutex<Option<HapticsHandler>>,
}

impl Default for GtkHapticsCapability {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkHapticsCapability {
    #[must_use]
    pub fn new() -> Self {
        Self {
            handler: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(&str) -> Result<bool, String> + Send + Sync + 'static,
    {
        Self {
            handler: Mutex::new(Some(Arc::new(handler))),
        }
    }
}

impl FyreCapabilityProvider for GtkHapticsCapability {
    fn capability_id(&self) -> &str {
        capability_ids::HAPTICS
    }

    fn supported_methods(&self) -> &[&str] {
        &["trigger"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        if method != "trigger" {
            return Err(format!("Unsupported fyre.haptics method '{method}'"));
        }
        if payload_json.trim().is_empty() {
            return Err("fyre.haptics.trigger requires a JSON object with 'style'".to_owned());
        }
        let parsed = JsonValue::parse(payload_json)?;
        let style = parsed
            .get("style")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "fyre.haptics.trigger requires string field 'style'".to_owned())?;
        if !ALLOWED_HAPTIC_STYLES.contains(&style) {
            return Err(format!(
                "Invalid fyre.haptics style '{style}'; expected one of {:?}",
                ALLOWED_HAPTIC_STYLES
            ));
        }
        let ok = if let Some(h) = self.handler.lock().ok().and_then(|g| g.clone()) {
            h(style)?
        } else {
            false
        };
        Ok(format!(r#"{{"ok":{ok}}}"#))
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

fn format_file_picker_result(paths: &[PathBuf]) -> String {
    let items: Vec<JsonValue> = paths.iter().map(|p| path_to_file_descriptor(p)).collect();
    let mut obj = BTreeMap::new();
    obj.insert("cancelled".to_owned(), JsonValue::Bool(items.is_empty()));
    obj.insert("files".to_owned(), JsonValue::Array(items));
    JsonValue::Object(obj).to_json_string()
}

fn path_to_file_descriptor(path: &Path) -> JsonValue {
    let mut obj = BTreeMap::new();
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let path_str = path.to_string_lossy();
    let uri = if path_str.starts_with("file://") {
        path_str.into_owned()
    } else if path_str.starts_with('/') {
        format!("file://{path_str}")
    } else {
        format!("file:///{path_str}")
    };
    obj.insert("name".to_owned(), JsonValue::String(name));
    obj.insert("uri".to_owned(), JsonValue::String(uri));
    if let Some(mime) = infer_mime_type(path) {
        obj.insert("mimeType".to_owned(), JsonValue::String(mime.to_owned()));
    }
    if let Ok(meta) = std::fs::metadata(path) {
        #[allow(clippy::cast_precision_loss)]
        obj.insert("size".to_owned(), JsonValue::Number(meta.len() as f64));
    }
    JsonValue::Object(obj)
}

fn infer_mime_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "txt" | "md" => Some("text/plain"),
        "json" => Some("application/json"),
        "pdf" => Some("application/pdf"),
        "vml" => Some("text/gtk+vml"),
        "vss" => Some("text/gtk+vss"),
        _ => Some("application/octet-stream"),
    }
}
