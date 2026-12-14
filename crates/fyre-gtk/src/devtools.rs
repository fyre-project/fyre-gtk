//! Debug-only DevTools, MCP Server & Inspection Overlays (`SPEC.md` §11.3–§11.4).
//!
//! **CRITICAL RELEASE HARDENING GATE:** This entire module is compiled strictly under
//! `#[cfg(debug_assertions)]` so ZERO symbols for `FyreDevToolsServer`,
//! `FyreDiagnosticsOverlay`, `FyreNodeHighlightOverlay`, or `devtools_guard` ever appear
//! in Release binaries!
//!
//! Security & Reliability Guarantees:
//! - Enforces `fyre_bridge::devtools_guard::DevToolsSecurityGuard`:
//!   - Loopback-only binding (`127.0.0.1` / `::1`; rejects `0.0.0.0`, LAN IPs)
//!   - 256-bit OS-CSPRNG Bearer token (`401 Unauthorized` on missing/wrong token)
//!   - Cross-origin `Origin` & DNS-rebinding `Host` rejection (`403 Forbidden`)
//! - Bounded full-body HTTP reader (`Content-Length` loop capped at 1 MiB)
//! - Deadlock-free `stop()` safe to call from the GTK main thread even while a worker
//!   request is queued on `glib::MainContext::default().invoke(...)`!

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use fyre_bridge::devtools_guard::{DevToolsHttpRejection, DevToolsSecurityGuard};
use fyre_bridge::{
    FyreCapabilityRegistry, FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic, FyreNodeId,
    FyreTabId, GeometrySnapshot, JsonValue, diag_codes, write_json_string,
};
use gtk4::prelude::*;

use crate::registry::FyreElementRegistry;

const MAX_DEVTOOLS_HEADER_BYTES: usize = 16 * 1024;
const MAX_DEVTOOLS_BODY_BYTES: usize = 1024 * 1024;

/// Shared live inspection state served over [`FyreDevToolsServer`].
#[derive(Default)]
pub struct DevToolsSnapshot {
    pub manifest_json: String,
    pub tree_json: String,
    pub diagnostics: Vec<FyreDiagnostic>,
    pub geometry: Option<Arc<GeometrySnapshot>>,
    pub highlighted_node: Option<FyreNodeId>,
    pub info: FyreDevToolsInfo,
    pub capabilities: Option<FyreCapabilityRegistry>,
    pub registry: Option<Arc<FyreElementRegistry>>,
}

/// Debug-only local loopback HTTP / JSON-RPC 2.0 / MCP inspection server exposing all 7
/// normative Fyre MCP tools (`fyre.getManifest`, `fyre.getTree`, `fyre.getGeometry`,
/// `fyre.getDiagnostics`, `fyre.highlightNode`, `fyre.invokeCapability`, `fyre.invokeFunction`),
/// protected by [`DevToolsSecurityGuard`].
pub struct FyreDevToolsServer {
    addr: SocketAddr,
    info: FyreDevToolsInfo,
    guard: DevToolsSecurityGuard,
    state: Arc<RwLock<DevToolsSnapshot>>,
    running: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FyreDevToolsServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreDevToolsServer")
            .field("addr", &self.addr)
            .field("info", &self.info)
            .field("guard", &self.guard)
            .finish()
    }
}

struct ExitFlagGuard(Arc<AtomicBool>);

impl Drop for ExitFlagGuard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl FyreDevToolsServer {
    pub fn start(
        options: &FyreDevToolsOptions,
        mut host_info: FyreDevToolsInfo,
        initial_manifest_json: String,
        capabilities: Option<FyreCapabilityRegistry>,
        registry: Option<Arc<FyreElementRegistry>>,
    ) -> Result<Self, FyreDiagnostic> {
        let bind_host = if options.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            options.host.trim()
        };

        // 1. Validate strictly loopback bind & generate 256-bit OS-CSPRNG Bearer token BEFORE bind!
        let mut guard = DevToolsSecurityGuard::new(bind_host, options.port)
            .map_err(|err| err.to_diagnostic())?;

        let listener = TcpListener::bind(guard.bind_addr()).map_err(|err| {
            FyreDiagnostic::warning(
                diag_codes::DEVTOOLS_ERROR,
                format!(
                    "Failed to bind FyreDevToolsServer on {}: {err}",
                    guard.bind_addr()
                ),
            )
            .with_hint("Use port = 0 for an ephemeral loopback port.")
        })?;
        let _ = listener.set_nonblocking(true);
        let addr = listener.local_addr().map_err(|err| {
            FyreDiagnostic::warning(
                diag_codes::DEVTOOLS_ERROR,
                format!("Failed resolving local DevTools address: {err}"),
            )
        })?;
        guard.set_bound_port(addr.port());

        host_info.active = true;
        host_info.port = addr.port();
        if host_info.frontend_url.is_empty() || options.port == 0 {
            host_info.frontend_url = format!("http://{}:{}/", addr.ip(), addr.port());
        }
        if host_info.inspector_url.is_empty() || options.port == 0 {
            host_info.inspector_url = format!("http://{}:{}/rpc", addr.ip(), addr.port());
        }
        if options.enable_mcp && (host_info.mcp_url.is_empty() || options.port == 0) {
            host_info.mcp_url = format!("http://{}:{}/mcp", addr.ip(), addr.port());
        }

        let state = Arc::new(RwLock::new(DevToolsSnapshot {
            manifest_json: initial_manifest_json,
            tree_json: "{}".to_owned(),
            diagnostics: Vec::new(),
            geometry: None,
            highlighted_node: None,
            info: host_info.clone(),
            capabilities,
            registry,
        }));
        let running = Arc::new(AtomicBool::new(true));
        let exited = Arc::new(AtomicBool::new(false));

        let worker_state = Arc::clone(&state);
        let worker_running = Arc::clone(&running);
        let worker_exited = Arc::clone(&exited);
        let worker_guard = guard.clone();
        let worker = thread::spawn(move || {
            let _exit_flag = ExitFlagGuard(worker_exited);
            while worker_running.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        if !worker_running.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                        handle_http_connection(
                            &mut stream,
                            &worker_state,
                            &worker_guard,
                            &worker_running,
                        );
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            addr,
            info: host_info,
            guard,
            state,
            running,
            exited,
            worker: Some(worker),
        })
    }

    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    #[must_use]
    pub const fn info(&self) -> &FyreDevToolsInfo {
        &self.info
    }

    /// Returns the 256-bit OS-CSPRNG Bearer token required in `Authorization: Bearer <token>`.
    #[must_use]
    pub fn bearer_token(&self) -> &str {
        self.guard.bearer_token()
    }

    /// Returns the active [`DevToolsSecurityGuard`].
    #[must_use]
    pub const fn security_guard(&self) -> &DevToolsSecurityGuard {
        &self.guard
    }

    pub fn update_snapshot(
        &self,
        tree_json: String,
        diagnostics: Vec<FyreDiagnostic>,
        geometry: Option<Arc<GeometrySnapshot>>,
    ) {
        if let Ok(mut guard) = self.state.write() {
            guard.tree_json = tree_json;
            guard.diagnostics = diagnostics;
            guard.geometry = geometry;
        }
    }

    #[must_use]
    pub fn highlighted_node(&self) -> Option<FyreNodeId> {
        self.state.read().ok().and_then(|g| g.highlighted_node)
    }

    pub fn set_highlighted_node(&self, node_id: Option<FyreNodeId>) {
        if let Ok(mut guard) = self.state.write() {
            guard.highlighted_node = node_id;
        }
    }

    /// Stops the DevTools server cleanly without deadlocking the GTK main thread.
    ///
    /// If invoked on the GTK main thread while a worker request is waiting on a main-thread
    /// dispatch (`glib::MainContext::default().invoke(...)`), pumps pending main-context events
    /// briefly while the worker observes `running == false` and exits, then joins the thread.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if !self.exited.load(Ordering::Acquire) {
            // Best-effort non-blocking wakeup for any sleeping accept loop.
            let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(25));
        }

        if let Some(handle) = self.worker.take() {
            let on_gtk_main = gtk4::is_initialized_main_thread();
            if on_gtk_main {
                let ctx = gtk4::glib::MainContext::default();
                let deadline = Instant::now() + Duration::from_millis(750);
                while !self.exited.load(Ordering::Acquire) && Instant::now() < deadline {
                    if !ctx.iteration(false) {
                        thread::sleep(Duration::from_millis(2));
                    }
                }
            }
            if self.exited.load(Ordering::Acquire) || !on_gtk_main {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for FyreDevToolsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Debug-only GTK 4 diagnostics pill + expandable drawer (`SPEC.md` §11.3).
pub struct FyreDiagnosticsOverlay {
    root: gtk4::Box,
    pill_button: gtk4::ToggleButton,
    list_box: gtk4::ListBox,
    revealer: gtk4::Revealer,
}

impl FyreDiagnosticsOverlay {
    #[must_use]
    pub fn new() -> Self {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        root.set_halign(gtk4::Align::End);
        root.set_valign(gtk4::Align::End);
        root.set_margin_end(12);
        root.set_margin_bottom(12);
        root.add_css_class("fyre-diagnostics-overlay");

        let pill_button = gtk4::ToggleButton::with_label("FYRE Diagnostics (0)");
        pill_button.add_css_class("pill");

        let list_box = gtk4::ListBox::new();
        let scroll = gtk4::ScrolledWindow::builder()
            .min_content_width(360)
            .min_content_height(140)
            .child(&list_box)
            .build();
        let revealer = gtk4::Revealer::builder()
            .reveal_child(false)
            .child(&scroll)
            .build();

        let rev_clone = revealer.clone();
        pill_button.connect_toggled(move |btn| {
            rev_clone.set_reveal_child(btn.is_active());
        });

        root.append(&revealer);
        root.append(&pill_button);
        Self {
            root,
            pill_button,
            list_box,
            revealer,
        }
    }

    #[must_use]
    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn update(&self, diagnostics: &[FyreDiagnostic]) {
        self.pill_button
            .set_label(&format!("FYRE Diagnostics ({})", diagnostics.len()));
        while let Some(child) = self.list_box.first_child() {
            self.list_box.remove(&child);
        }
        for d in diagnostics.iter().rev().take(64) {
            let lbl = gtk4::Label::new(Some(&format!("[{}] {}", d.code, d.message)));
            lbl.set_xalign(0.0);
            lbl.set_wrap(true);
            self.list_box.append(&lbl);
        }
        self.revealer.set_visible(!diagnostics.is_empty());
    }
}

impl Default for FyreDiagnosticsOverlay {
    fn default() -> Self {
        Self::new()
    }
}

/// Debug-only GTK 4 bounding-box highlight overlay driven by `GeometrySnapshot` (`SPEC.md` §11.3).
pub struct FyreNodeHighlightOverlay {
    frame: gtk4::Frame,
    badge: gtk4::Label,
}

impl FyreNodeHighlightOverlay {
    #[must_use]
    pub fn new() -> Self {
        let badge = gtk4::Label::new(None);
        badge.set_halign(gtk4::Align::Start);
        badge.set_valign(gtk4::Align::Start);
        let frame = gtk4::Frame::new(None);
        frame.set_child(Some(&badge));
        frame.add_css_class("fyre-node-highlight-overlay");
        frame.set_can_target(false);
        frame.set_visible(false);
        Self { frame, badge }
    }

    #[must_use]
    pub fn widget(&self) -> &gtk4::Frame {
        &self.frame
    }

    pub fn highlight(&self, node_id: Option<FyreNodeId>, tag: &str, geometry: &GeometrySnapshot) {
        let Some(id) = node_id else {
            self.frame.set_visible(false);
            return;
        };
        if let Some(rect) = geometry.layout_box(id) {
            #[allow(clippy::cast_possible_truncation)]
            {
                self.frame.set_margin_start(rect.x.max(0.0) as i32);
                self.frame.set_margin_top(rect.y.max(0.0) as i32);
                self.frame.set_size_request(
                    rect.width.max(1.0) as i32,
                    rect.height.max(1.0) as i32,
                );
            }
            self.badge.set_text(&format!(
                "<{tag}#{}> {:.0}x{:.0}",
                id.0, rect.width, rect.height
            ));
            self.frame.set_visible(true);
        } else {
            self.frame.set_visible(false);
        }
    }
}

impl Default for FyreNodeHighlightOverlay {
    fn default() -> Self {
        Self::new()
    }
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: String,
}

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedHttpRequest> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;

    while header_end.is_none() {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return None,
        };
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&raw) {
            header_end = Some(pos);
            break;
        }
        if raw.len() > MAX_DEVTOOLS_HEADER_BYTES {
            return None;
        }
    }

    let hdr_end = header_end?;
    let header_text = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_DEVTOOLS_BODY_BYTES {
        return None;
    }

    let body_start = hdr_end + 4;
    let mut body_bytes = if raw.len() > body_start {
        raw[body_start..].to_vec()
    } else {
        Vec::new()
    };

    while body_bytes.len() < content_length {
        let remaining = content_length - body_bytes.len();
        let to_read = remaining.min(chunk.len());
        match stream.read(&mut chunk[..to_read]) {
            Ok(0) => break,
            Ok(n) => body_bytes.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    }
    if body_bytes.len() > content_length && content_length > 0 {
        body_bytes.truncate(content_length);
    }

    let body = String::from_utf8_lossy(&body_bytes).trim().to_owned();
    Some(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn handle_http_connection(
    stream: &mut TcpStream,
    state: &Arc<RwLock<DevToolsSnapshot>>,
    guard: &DevToolsSecurityGuard,
    running: &Arc<AtomicBool>,
) {
    let Some(req) = read_http_request(stream) else {
        return;
    };

    let auth = req.headers.get("authorization").map(String::as_str);
    let origin = req.headers.get("origin").map(String::as_str);
    let host = req.headers.get("host").map(String::as_str);

    if let Err(rejection) = guard.authorize_request(auth, origin, host) {
        let (status, body) = match rejection {
            DevToolsHttpRejection::Unauthorized => (
                "401 Unauthorized",
                r#"{"error":"unauthorized","message":"Missing or invalid Authorization: Bearer token"}"#
                    .to_owned(),
            ),
            DevToolsHttpRejection::ForbiddenCrossOrigin => (
                "403 Forbidden",
                r#"{"error":"forbidden_origin","message":"Cross-origin or non-loopback Host/Origin rejected"}"#
                    .to_owned(),
            ),
        };
        write_http_response(stream, status, &body);
        return;
    }

    let (status, resp_body) = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/" | "/json") => {
            let info_json = state.read().map_or_else(
                |_| "{}".to_owned(),
                |g| {
                    let mut m = BTreeMap::new();
                    m.insert("active".to_owned(), JsonValue::Bool(g.info.active));
                    m.insert("dialect".to_owned(), JsonValue::String("gtk".to_owned()));
                    m.insert(
                        "inspectorUrl".to_owned(),
                        JsonValue::String(g.info.inspector_url.clone()),
                    );
                    m.insert(
                        "frontendUrl".to_owned(),
                        JsonValue::String(g.info.frontend_url.clone()),
                    );
                    m.insert(
                        "mcpUrl".to_owned(),
                        JsonValue::String(g.info.mcp_url.clone()),
                    );
                    m.insert("port".to_owned(), JsonValue::Number(f64::from(g.info.port)));
                    JsonValue::Object(m).to_json_string()
                },
            );
            ("200 OK", info_json)
        }
        ("GET", "/manifest") => (
            "200 OK",
            state
                .read()
                .map(|g| g.manifest_json.clone())
                .unwrap_or_else(|_| "{}".to_owned()),
        ),
        ("GET", "/tree") => (
            "200 OK",
            state
                .read()
                .map(|g| g.tree_json.clone())
                .unwrap_or_else(|_| "{}".to_owned()),
        ),
        ("GET", "/diagnostics") => ("200 OK", diagnostics_to_json(state)),
        ("POST", "/rpc" | "/mcp") => ("200 OK", dispatch_json_rpc(&req.body, state, running)),
        _ => ("404 Not Found", r#"{"error":"not found"}"#.to_owned()),
    };

    write_http_response(stream, status, &resp_body);
}

fn write_http_response(stream: &mut TcpStream, status: &str, resp_body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn diagnostics_to_json(state: &Arc<RwLock<DevToolsSnapshot>>) -> String {
    let items: Vec<JsonValue> = state
        .read()
        .map(|g| {
            g.diagnostics
                .iter()
                .map(|d| {
                    let mut obj = BTreeMap::new();
                    obj.insert("code".to_owned(), JsonValue::String(d.code.clone()));
                    obj.insert("category".to_owned(), JsonValue::String(d.category.clone()));
                    obj.insert("message".to_owned(), JsonValue::String(d.message.clone()));
                    if let Some(nid) = d.node_id {
                        #[allow(clippy::cast_precision_loss)]
                        obj.insert("nodeId".to_owned(), JsonValue::Number(nid.0 as f64));
                    }
                    JsonValue::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();
    JsonValue::Array(items).to_json_string()
}

fn dispatch_json_rpc(
    body: &str,
    state: &Arc<RwLock<DevToolsSnapshot>>,
    running: &Arc<AtomicBool>,
) -> String {
    let Ok(parsed) = JsonValue::parse(body) else {
        return format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":\"{}: invalid JSON-RPC payload\"}}}}",
            diag_codes::DEVTOOLS_ERROR
        );
    };
    let id_json = parsed
        .get("id")
        .map_or_else(|| "null".to_owned(), JsonValue::to_json_string);
    let method = parsed
        .get("method")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let params = parsed.get("params");

    match method {
        "fyre.getManifest" => {
            let m = state
                .read()
                .map(|g| g.manifest_json.clone())
                .unwrap_or_else(|_| "{}".into());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{m}}}")
        }
        "fyre.getTree" => {
            let t = state
                .read()
                .map(|g| g.tree_json.clone())
                .unwrap_or_else(|_| "{}".into());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{t}}}")
        }
        "fyre.getDiagnostics" => {
            let d = diagnostics_to_json(state);
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{d}}}")
        }
        "fyre.highlightNode" => {
            let nid = params
                .and_then(|p| p.get("nodeId"))
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId);
            if let Ok(mut guard) = state.write() {
                guard.highlighted_node = nid;
            }
            let out_nid = nid.map_or_else(|| "null".to_owned(), |id| id.0.to_string());
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{{\"highlightedNodeId\":{out_nid}}}}}"
            )
        }
        "fyre.getGeometry" => {
            let nid = params
                .and_then(|p| p.get("nodeId"))
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId);
            let geom_json = state.read().ok().and_then(|g| {
                let snap = g.geometry.as_ref()?;
                let id = nid?;
                let rect = snap.layout_box(id)?;
                let mut m = BTreeMap::new();
                m.insert("x".to_owned(), JsonValue::Number(rect.x));
                m.insert("y".to_owned(), JsonValue::Number(rect.y));
                m.insert("width".to_owned(), JsonValue::Number(rect.width));
                m.insert("height".to_owned(), JsonValue::Number(rect.height));
                m.insert("rendered".to_owned(), JsonValue::Bool(snap.is_rendered(id)));
                Some(JsonValue::Object(m).to_json_string())
            });
            let res = geom_json.unwrap_or_else(|| "null".to_owned());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{res}}}")
        }
        "fyre.invokeCapability" => {
            let cap_id = params
                .and_then(|p| p.get("capabilityId"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned();
            let meth = params
                .and_then(|p| p.get("method"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned();
            let payload = params
                .and_then(|p| p.get("payload"))
                .map_or_else(|| "{}".to_owned(), JsonValue::to_json_string);
            let caps = state.read().ok().and_then(|g| g.capabilities.clone());
            let invoked = caps.map(|c| {
                run_on_gtk_main_thread(running, move || c.invoke(&cap_id, &meth, &payload))
                    .unwrap_or_else(|| Err("GTK main thread dispatch timed out or shutting down".to_owned()))
            });
            match invoked {
                Some(Ok(res)) => {
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{res}}}")
                }
                Some(Err(err)) => {
                    let mut msg = String::new();
                    write_json_string(&mut msg, &err);
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32000,\"message\":{msg}}}}}"
                    )
                }
                None => format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32000,\"message\":\"no capability registry\"}}}}"
                ),
            }
        }
        "fyre.invokeFunction" => {
            let tab_id = FyreTabId(
                params
                    .and_then(|p| p.get("tabId"))
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(1),
            );
            let node_id = FyreNodeId(
                params
                    .and_then(|p| p.get("nodeId"))
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(1),
            );
            let fn_name = params
                .and_then(|p| p.get("name"))
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_owned();
            let arg = params
                .and_then(|p| p.get("argument"))
                .map_or_else(|| "{}".to_owned(), JsonValue::to_json_string);
            let reg = state.read().ok().and_then(|g| g.registry.clone());
            let invoked = reg.map(|r| {
                run_on_gtk_main_thread(running, move || {
                    r.invoke_function(tab_id, node_id, &fn_name, &arg)
                })
                .unwrap_or_else(|| {
                    Err("GTK main thread dispatch timed out or shutting down".to_owned())
                })
            });
            match invoked {
                Some(Ok(res)) => {
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{res}}}")
                }
                Some(Err(err)) => {
                    let mut msg = String::new();
                    write_json_string(&mut msg, &err);
                    format!(
                        "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32000,\"message\":{msg}}}}}"
                    )
                }
                None => format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32000,\"message\":\"no registry\"}}}}"
                ),
            }
        }
        "tools/list" => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{{\"tools\":[{{\"name\":\"fyre.getManifest\"}},{{\"name\":\"fyre.getTree\"}},{{\"name\":\"fyre.getGeometry\"}},{{\"name\":\"fyre.getDiagnostics\"}},{{\"name\":\"fyre.highlightNode\"}},{{\"name\":\"fyre.invokeCapability\"}},{{\"name\":\"fyre.invokeFunction\"}}]}}}}"
        ),
        other => {
            let mut msg = String::new();
            write_json_string(
                &mut msg,
                &format!("{}: unknown method '{other}'", diag_codes::DEVTOOLS_ERROR),
            );
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32601,\"message\":{msg}}}}}"
            )
        }
    }
}

/// Runs `f` on the GTK main thread when GTK is initialized and the caller is on a background
/// thread, polling `running` in short slices so shutdown (`stop()`) NEVER deadlocks.
fn run_on_gtk_main_thread<T, F>(running: &Arc<AtomicBool>, f: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    if !gtk4::is_initialized() || gtk4::is_initialized_main_thread() {
        return Some(f());
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let running_cb = Arc::clone(running);
    gtk4::glib::MainContext::default().invoke(move || {
        if running_cb.load(Ordering::Acquire) {
            let _ = tx.send(f());
        }
    });
    let deadline = Instant::now() + Duration::from_millis(500);
    while running.load(Ordering::Acquire) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(v) => return Some(v),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}
