//! Synchronous, channel-friendly [`FyreHost`] trait, [`LocalVmlMockHost`] (mode 0), and
//! [`ProgrammaticMockHost`] (mode 1) backed by the shared Zig `crane-mock` `v0.2.0` engine.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::ffi::{
    self, CRANE_EVENT_CONNECTION_STATE, CRANE_EVENT_CONSOLE, CRANE_EVENT_DIALOG_REQUEST,
    CRANE_EVENT_FONT_FACE, CRANE_EVENT_NAVIGATION, CRANE_EVENT_NAVIGATION_FAILURE,
    CRANE_EVENT_RENDER_COMMIT, CRANE_HOST_MODE_LOCAL_VML, CRANE_HOST_MODE_PROGRAMMATIC,
    CRANE_MOCK_OK, CRANE_QUERY_CAPABILITY_IDS, CRANE_QUERY_DEVTOOLS_INFO,
    CRANE_QUERY_DIALECT_MANIFEST, CRANE_QUERY_LAST_ACCEPT_HEADER, CRANE_QUERY_TAB_HISTORY,
    CRANE_QUERY_TAB_TREE, CRANE_WIRE_KIND_DIALECT_MANIFEST, CraneBytes, CraneMockHost,
    CraneMockHostOptions, CraneOwnedBytes, OwnedBytes,
};
use crate::geometry::{FyreViewportMetrics, GeometrySnapshot};
use crate::profile::FyreClientProfile;
use crate::types::{
    FyreConnectionState, FyreConsoleLevel, FyreConsoleMessage, FyreCssEnv, FyreDevToolsInfo,
    FyreDevToolsOptions, FyreDiagnostic, FyreDialectManifest, FyreDialogKind, FyreDialogRequest,
    FyreDialogResponse, FyreFontFacePayload, FyreInputEvent, FyreLifecycleTemplate,
    FyreLifecycleTemplateKind, FyreLifecycleTemplateStore, FyreLifecycleTemplateTier,
    FyreMemoryPressureLevel, FyreNavigationEvent, FyreNavigationFailure, FyreNavigationKind,
    FyreNodeId, FyrePresentationHint, FyreReachabilityState, FyreSubtreeNode, FyreTabId,
    FyreUserPreferences, RenderCommit, RenderOp, diag_codes, validate_custom_event_json,
};
use crate::vml_parser::LocalVmlParser;
use crate::vss::{FyreDialectCapabilities, SignatureProbe};
use crate::wire::{
    WireClientProfile, WireDialogRequest, WireDialogResponse, WireNavigationEvent, WireReader,
    WireRenderOp, WireWriter, encode_client_profile, encode_ops_list, encode_render_commit,
};
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE};

/// Maximum magnitude for `go_history(delta)` per `SPEC.md` §9.1 (`[-1024, +1024]`).
pub const MAX_HISTORY_DELTA: isize = 1024;

/// Callback invoked when JS/host invokes a registered native capability.
pub type CapabilityHookFn =
    Arc<dyn Fn(&str, &str, &str) -> Result<String, String> + Send + Sync>;

/// Callback invoked when JS/host invokes a registered native function on a node.
pub type NativeFunctionHookFn =
    Arc<dyn Fn(FyreTabId, FyreNodeId, &str, &str) -> Result<String, String> + Send + Sync>;

/// All 7 normative host event types delivered over [`FyreHost::subscribe_events`].
#[derive(Debug, Clone, PartialEq)]
pub enum FyreHostEvent {
    Commit(RenderCommit),
    Navigation(FyreNavigationEvent),
    DialogRequested(FyreDialogRequest),
    ConnectionChanged { tab_id: FyreTabId, state: FyreConnectionState },
    LifecycleTemplateChanged {
        tab_id: FyreTabId,
        active: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    },
    Console(FyreConsoleMessage),
    FontFace(FyreFontFacePayload),
    Diagnostic { tab_id: Option<FyreTabId>, diagnostic: FyreDiagnostic },
}

/// Response returned by a dynamic route handler in [`LocalVmlMockHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreRouteResponse {
    Ok { content_type: String, body: String },
    NotFound { message: String },
    ServiceUnavailable { message: String },
    HttpError { status_code: u16, message: String },
}

impl FyreRouteResponse {
    #[must_use]
    pub fn vml(body: impl Into<String>) -> Self {
        Self::Ok { content_type: VML_MEDIA_TYPE.to_owned(), body: body.into() }
    }

    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound { message: message.into() }
    }

    #[must_use]
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::ServiceUnavailable { message: message.into() }
    }
}

/// Engine host contract implemented by [`LocalVmlMockHost`], [`ProgrammaticMockHost`],
/// and future real Crane adapters (`SPEC.md` §4.1).
pub trait FyreHost {
    fn start(&mut self) -> bool {
        true
    }
    fn shutdown(&mut self) {}
    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId;
    fn close_tab(&mut self, tab_id: FyreTabId);
    fn navigate(&mut self, tab_id: FyreTabId, url: &str);
    fn go_back(&mut self, tab_id: FyreTabId) -> bool;
    fn go_forward(&mut self, tab_id: FyreTabId) -> bool;
    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool;
    fn reload(&mut self, tab_id: FyreTabId);
    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool;
    fn request_resync(&mut self, tab_id: FyreTabId);
    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent);
    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool;
    fn sync_client_profile(&mut self, profile: FyreClientProfile);
    fn client_profile(&self) -> &FyreClientProfile;
    fn set_preferences(&mut self, prefs: FyreUserPreferences);
    fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv);
    fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics);
    fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool);
    fn set_network_reachability(&mut self, state: FyreReachabilityState);
    fn notify_layout_updated(&mut self, tab_id: FyreTabId);
    fn notify_memory_pressure(&mut self, level: FyreMemoryPressureLevel);
    fn flush_storage(&mut self);
    fn register_capability_id(&mut self, capability_id: &str);
    fn unregister_capability_id(&mut self, capability_id: &str);
    fn set_capability_hook(&mut self, hook: Option<CapabilityHookFn>);
    fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String>;
    fn set_native_function_hook(&mut self, hook: Option<NativeFunctionHookFn>);
    fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String>;
    fn register_dialect_manifest(&mut self, manifest: &FyreDialectManifest) -> Result<(), i32>;
    fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities);
    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest>;
    fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String>;
    fn stop_devtools(&mut self);
    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo>;
    fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool;
    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode>;
    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState>;
    fn geometry_snapshot(&self, tab_id: FyreTabId) -> Option<Arc<GeometrySnapshot>>;
    fn pending_dialogs(&self) -> Vec<FyreDialogRequest>;
    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore;
    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore>;
    fn subscribe_commits(&mut self) -> Receiver<RenderCommit>;
    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent>;
}

type RouteHandler = Arc<dyn Fn(&FyreClientProfile, &str) -> FyreRouteResponse + Send + Sync>;
type InputCallback = Box<dyn FnMut(&mut LocalVmlMockHost, FyreTabId, &FyreInputEvent) + Send>;
type DialogCallback = Box<dyn FnMut(&mut LocalVmlMockHost, u64, &FyreDialogResponse) + Send>;

#[derive(Debug, Clone)]
struct RegisteredStylesheet {
    content_type: String,
    body: String,
}

#[derive(Debug, Clone)]
enum DynamicRouteOutcome {
    Ok { url: String, vml: String },
    Error,
}

struct RawZigEvent {
    kind: u32,
    tab_id: u64,
    payload: Vec<u8>,
}

struct EventSink {
    events: Mutex<VecDeque<RawZigEvent>>,
}

impl EventSink {
    fn new() -> Self {
        Self { events: Mutex::new(VecDeque::new()) }
    }

    fn drain(&self) -> Vec<RawZigEvent> {
        self.events.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }
}

struct DynamicRouteCtx {
    handler: RouteHandler,
    outcome_sink: Arc<Mutex<Option<DynamicRouteOutcome>>>,
}

struct ProbeCtx {
    probe: SignatureProbe,
}

struct CapabilityHookCtx {
    hook: CapabilityHookFn,
}

struct NativeFunctionHookCtx {
    hook: NativeFunctionHookFn,
}

struct CraneHostHandle(*mut CraneMockHost);

// SAFETY: `crane_mock_host_t` is internally mutex-synchronized in Zig (`crane-mock`).
unsafe impl Send for CraneHostHandle {}
unsafe impl Sync for CraneHostHandle {}

impl Drop for CraneHostHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Clear delegate & hooks before destroying host so no callback fires during drop.
            unsafe {
                ffi::crane_mock_host_set_delegate(self.0, None, ptr::null_mut());
                ffi::crane_mock_host_set_capability_hook(self.0, None, ptr::null_mut(), None);
                ffi::crane_mock_host_set_native_function_hook(self.0, None, ptr::null_mut(), None);
                ffi::crane_mock_host_stop_devtools(self.0);
                ffi::crane_mock_host_destroy(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn zig_event_trampoline(
    ctx: *mut c_void,
    kind: u32,
    tab_id: u64,
    payload: CraneBytes,
) {
    if ctx.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` points to `EventSink` which outlives `CraneHostHandle` via field drop order.
        let sink = unsafe { &*(ctx.cast::<EventSink>()) };
        let bytes = unsafe { payload.as_slice() };
        if let Ok(mut queue) = sink.events.lock() {
            queue.push_back(RawZigEvent { kind, tab_id, payload: bytes.to_vec() });
        }
    }));
}

unsafe extern "C" fn zig_dynamic_route_trampoline(
    ctx: *mut c_void,
    url: CraneBytes,
    accept_header: CraneBytes,
    parsed_profile_wire: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` points to a live `DynamicRouteCtx` freed only by `destroy_dynamic_route_ctx`.
        let route_ctx = unsafe { &*(ctx.cast::<DynamicRouteCtx>()) };
        let url_str = String::from_utf8_lossy(unsafe { url.as_slice() }).into_owned();
        let accept_str = String::from_utf8_lossy(unsafe { accept_header.as_slice() }).into_owned();
        let profile = WireReader::new(unsafe { parsed_profile_wire.as_slice() })
            .read_client_profile()
            .map(|w| FyreClientProfile::from_wire_profile(&w))
            .unwrap_or_default();

        let (outcome, ret) = match (route_ctx.handler)(&profile, &accept_str) {
            FyreRouteResponse::Ok { body, .. } => {
                let bytes = ffi::alloc_crane_bytes(body.as_bytes());
                (DynamicRouteOutcome::Ok { url: url_str, vml: body }, bytes)
            }
            FyreRouteResponse::NotFound { .. }
            | FyreRouteResponse::ServiceUnavailable { .. }
            | FyreRouteResponse::HttpError { .. } => {
                (DynamicRouteOutcome::Error, CraneOwnedBytes::empty())
            }
        };
        if let Ok(mut guard) = route_ctx.outcome_sink.lock() {
            *guard = Some(outcome);
        }
        ret
    }))
    .unwrap_or_else(|_| CraneOwnedBytes::empty())
}

unsafe extern "C" fn destroy_dynamic_route_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `ctx` was allocated via `Box::into_raw(Box::new(DynamicRouteCtx { ... }))`.
            unsafe { drop(Box::from_raw(ctx.cast::<DynamicRouteCtx>())) };
        }));
    }
}

unsafe extern "C" fn zig_probe_trampoline(ctx: *mut c_void, stmt: CraneBytes) -> bool {
    if ctx.is_null() {
        return false;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` is a live `ProbeCtx` freed only by `destroy_probe_ctx`.
        let probe_ctx = unsafe { &*(ctx.cast::<ProbeCtx>()) };
        std::str::from_utf8(unsafe { stmt.as_slice() }).is_ok_and(|t| (probe_ctx.probe)(t))
    }))
    .unwrap_or(false)
}

unsafe extern "C" fn destroy_probe_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `ctx` was allocated via `Box::into_raw(Box::new(ProbeCtx { ... }))`.
            unsafe { drop(Box::from_raw(ctx.cast::<ProbeCtx>())) };
        }));
    }
}

unsafe extern "C" fn zig_capability_trampoline(
    ctx: *mut c_void,
    capability_id: CraneBytes,
    method: CraneBytes,
    payload_json: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` points to a live `CapabilityHookCtx` freed by `destroy_capability_ctx`.
        let hook_ctx = unsafe { &*(ctx.cast::<CapabilityHookCtx>()) };
        let cap_id = String::from_utf8_lossy(unsafe { capability_id.as_slice() });
        let meth = String::from_utf8_lossy(unsafe { method.as_slice() });
        let payload = String::from_utf8_lossy(unsafe { payload_json.as_slice() });
        let json = match (hook_ctx.hook)(&cap_id, &meth, &payload) {
            Ok(res) => res,
            Err(err) => {
                let mut out = String::from("{\"error\":");
                crate::json::write_json_string(&mut out, &err);
                out.push('}');
                out
            }
        };
        ffi::alloc_crane_bytes(json.as_bytes())
    }))
    .unwrap_or_else(|_| ffi::alloc_crane_bytes(br#"{"error":"capability callback panicked"}"#))
}

unsafe extern "C" fn destroy_capability_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `ctx` was allocated via `Box::into_raw(Box::new(CapabilityHookCtx { ... }))`.
            unsafe { drop(Box::from_raw(ctx.cast::<CapabilityHookCtx>())) };
        }));
    }
}

unsafe extern "C" fn zig_native_function_trampoline(
    ctx: *mut c_void,
    tab_id: u64,
    node_id: u64,
    fn_name: CraneBytes,
    arg_json: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` points to a live `NativeFunctionHookCtx` freed by `destroy_native_fn_ctx`.
        let hook_ctx = unsafe { &*(ctx.cast::<NativeFunctionHookCtx>()) };
        let name = String::from_utf8_lossy(unsafe { fn_name.as_slice() });
        let arg = String::from_utf8_lossy(unsafe { arg_json.as_slice() });
        let json = match (hook_ctx.hook)(FyreTabId(tab_id), FyreNodeId(node_id), &name, &arg) {
            Ok(res) => res,
            Err(err) => {
                let mut out = String::from("{\"error\":");
                crate::json::write_json_string(&mut out, &err);
                out.push('}');
                out
            }
        };
        ffi::alloc_crane_bytes(json.as_bytes())
    }))
    .unwrap_or_else(|_| ffi::alloc_crane_bytes(br#"{"error":"native function callback panicked"}"#))
}

unsafe extern "C" fn destroy_native_fn_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `ctx` was allocated via `Box::into_raw(Box::new(NativeFunctionHookCtx { ... }))`.
            unsafe { drop(Box::from_raw(ctx.cast::<NativeFunctionHookCtx>())) };
        }));
    }
}

struct TabMeta {
    history: Vec<String>,
    history_index: Option<usize>,
    last_requested_url: Option<String>,
    connection_state: FyreConnectionState,
    active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    geometry: Arc<GeometrySnapshot>,
    last_commit: Option<RenderCommit>,
}

impl TabMeta {
    fn new() -> Self {
        Self {
            history: Vec::new(),
            history_index: None,
            last_requested_url: None,
            connection_state: FyreConnectionState::Launch,
            active_lifecycle: None,
            geometry: Arc::new(GeometrySnapshot::new()),
            last_commit: None,
        }
    }

    fn current_url(&self) -> Option<&str> {
        self.history_index
            .and_then(|idx| self.history.get(idx))
            .map(String::as_str)
            .or(self.last_requested_url.as_deref())
    }

    fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    fn can_go_forward(&self) -> bool {
        self.history_index.is_some_and(|idx| idx + 1 < self.history.len())
    }
}

// ============================================================================
// LocalVmlMockHost (CRANE_HOST_MODE_LOCAL_VML = 0)
// ============================================================================

/// Full local VML 2.0 + VSS 1.0 mock host backed by `crane-mock` (`CRANE_HOST_MODE_LOCAL_VML`).
pub struct LocalVmlMockHost {
    /// Declared before `event_sink` so `CraneHostHandle::drop` clears callbacks before freeing `event_sink`.
    handle: CraneHostHandle,
    event_sink: Box<EventSink>,
    outcome_sink: Arc<Mutex<Option<DynamicRouteOutcome>>>,
    profile: FyreClientProfile,
    capabilities: FyreDialectCapabilities,
    lifecycle_store: FyreLifecycleTemplateStore,
    next_dialog_id: u64,
    tabs: BTreeMap<FyreTabId, TabMeta>,
    static_route_vml: BTreeMap<String, String>,
    stylesheets: BTreeMap<String, RegisteredStylesheet>,
    cached_routes: HashSet<String>,
    simulated_route_status: BTreeMap<String, u16>,
    global_simulated_status: Option<u16>,
    pending_dialogs: BTreeMap<u64, FyreDialogRequest>,
    commit_subscribers: Vec<Sender<RenderCommit>>,
    event_subscribers: Vec<Sender<FyreHostEvent>>,
    input_callbacks: Vec<InputCallback>,
    dialog_callbacks: Vec<DialogCallback>,
}

impl Default for LocalVmlMockHost {
    fn default() -> Self {
        Self::new(FyreClientProfile::default())
    }
}

impl LocalVmlMockHost {
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        let event_sink = Box::new(EventSink::new());
        let sink_ptr: *mut c_void = (&*event_sink as *const EventSink).cast_mut().cast();
        let opts = CraneMockHostOptions {
            struct_size: u32::try_from(std::mem::size_of::<CraneMockHostOptions>())
                .expect("options struct fits in u32"),
            mode: CRANE_HOST_MODE_LOCAL_VML,
            dialect: CraneBytes::from_str(FYRE_DIALECT),
            on_event: Some(zig_event_trampoline),
            event_ctx: sink_ptr,
        };
        // SAFETY: `opts` is valid for the call and `event_sink` outlives `handle`.
        let raw_host = unsafe { ffi::crane_mock_host_create(&opts) };
        assert!(!raw_host.is_null(), "crane_mock_host_create returned NULL");
        // SAFETY: `raw_host` is a newly created valid `CraneMockHost`.
        unsafe {
            let _ = ffi::crane_mock_host_start(raw_host);
        }

        let capabilities = FyreDialectCapabilities::gtk_default();
        let host = Self {
            handle: CraneHostHandle(raw_host),
            event_sink,
            outcome_sink: Arc::new(Mutex::new(None)),
            profile: profile.clone(),
            capabilities: capabilities.clone(),
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            next_dialog_id: 1,
            tabs: BTreeMap::new(),
            static_route_vml: BTreeMap::new(),
            stylesheets: BTreeMap::new(),
            cached_routes: HashSet::new(),
            simulated_route_status: BTreeMap::new(),
            global_simulated_status: None,
            pending_dialogs: BTreeMap::new(),
            commit_subscribers: Vec::new(),
            event_subscribers: Vec::new(),
            input_callbacks: Vec::new(),
            dialog_callbacks: Vec::new(),
        };
        host.push_profile_to_zig(&profile);
        host.push_capabilities_to_zig(&capabilities);
        let _ = host.event_sink.drain();
        host
    }

    pub fn register_route<F>(&mut self, path: impl Into<String>, handler: F)
    where
        F: Fn(&FyreClientProfile, &str) -> FyreRouteResponse + Send + Sync + 'static,
    {
        let key = path.into();
        let arc_handler: RouteHandler = Arc::new(handler);
        self.static_route_vml.remove(&key);
        let ctx = Box::into_raw(Box::new(DynamicRouteCtx {
            handler: arc_handler,
            outcome_sink: Arc::clone(&self.outcome_sink),
        }));
        // SAFETY: `destroy_dynamic_route_ctx` frees `ctx` on eviction or host destruction.
        let status = unsafe {
            ffi::crane_mock_host_register_dynamic_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                Some(zig_dynamic_route_trampoline),
                ctx.cast::<c_void>(),
                Some(destroy_dynamic_route_ctx),
                false,
            )
        };
        if status != CRANE_MOCK_OK {
            // SAFETY: Registration failed before Zig took ownership of `ctx`.
            unsafe { destroy_dynamic_route_ctx(ctx.cast::<c_void>()) };
        }
    }

    pub fn register_static_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        let key = path.into();
        let body = vml.into();
        self.static_route_vml.insert(key.clone(), body.clone());
        // SAFETY: `self.handle.0` and slices are valid for the call.
        unsafe {
            let _ = ffi::crane_mock_host_register_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                CraneBytes::from_str(&body),
                false,
            );
        }
    }

    pub fn register_failing_route(
        &mut self,
        path: impl Into<String>,
        status_code: Option<i32>,
        message: impl Into<String>,
        is_offline: bool,
    ) {
        let key = path.into();
        let msg = message.into();
        // SAFETY: `self.handle.0` and slices are valid.
        unsafe {
            let _ = ffi::crane_mock_host_register_failing_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                status_code.is_some(),
                status_code.unwrap_or(0),
                CraneBytes::from_str(&msg),
                is_offline,
            );
        }
    }

    pub fn register_stylesheet(
        &mut self,
        path: impl Into<String>,
        content_type: impl Into<String>,
        body: impl Into<String>,
    ) {
        let (key, ct, body) = (path.into(), content_type.into(), body.into());
        self.stylesheets
            .insert(key.clone(), RegisteredStylesheet { content_type: ct.clone(), body: body.clone() });
        // SAFETY: Register in both online and offline maps for PWA offline styling.
        unsafe {
            for cached in [false, true] {
                let _ = ffi::crane_mock_host_register_stylesheet(
                    self.handle.0,
                    CraneBytes::from_str(&key),
                    CraneBytes::from_str(&ct),
                    CraneBytes::from_str(&body),
                    cached,
                );
            }
        }
    }

    pub fn set_simulated_offline(&mut self, offline: bool) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_set_simulated_offline(self.handle.0, offline) };
    }

    #[must_use]
    pub fn is_simulated_offline(&self) -> bool {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_is_simulated_offline(self.handle.0) }
    }

    pub fn set_simulated_status(&mut self, path: impl Into<String>, status_code: Option<u16>) {
        let key = path.into();
        if let Some(code) = status_code {
            self.simulated_route_status.insert(key, code);
        } else {
            self.simulated_route_status.remove(&key);
        }
    }

    pub fn set_global_simulated_status(&mut self, status_code: Option<u16>) {
        self.global_simulated_status = status_code;
    }

    pub fn mark_cached_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        let key = path.into();
        let body = vml.into();
        self.cached_routes.insert(key.clone());
        // SAFETY: `self.handle.0` and slices are valid.
        unsafe {
            let _ = ffi::crane_mock_host_register_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                CraneBytes::from_str(&body),
                true,
            );
        }
    }

    #[must_use]
    pub fn is_route_cached(&self, path: &str) -> bool {
        self.cached_routes.contains(path)
    }

    pub fn clear_cache(&mut self) {
        self.cached_routes.clear();
        for (path, sheet) in &self.stylesheets {
            // SAFETY: Unregister then re-register online-only so offline lookups miss.
            unsafe {
                ffi::crane_mock_host_unregister_stylesheet(self.handle.0, CraneBytes::from_str(path));
                let _ = ffi::crane_mock_host_register_stylesheet(
                    self.handle.0,
                    CraneBytes::from_str(path),
                    CraneBytes::from_str(&sheet.content_type),
                    CraneBytes::from_str(&sheet.body),
                    false,
                );
            }
        }
    }

    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.lifecycle_store.set_app_bundled_template(template);
    }

    pub fn on_input<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, FyreTabId, &FyreInputEvent) + Send + 'static,
    {
        self.input_callbacks.push(Box::new(callback));
    }

    pub fn on_dialog_response<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, u64, &FyreDialogResponse) + Send + 'static,
    {
        self.dialog_callbacks.push(Box::new(callback));
    }

    pub fn request_dialog(&mut self, tab_id: FyreTabId, kind: FyreDialogKind) -> FyreDialogRequest {
        let id = self.next_dialog_id;
        self.next_dialog_id = self.next_dialog_id.saturating_add(1);
        let req = FyreDialogRequest { id, tab_id, kind: kind.clone() };
        let (wire_kind, message, default_text) = match kind {
            FyreDialogKind::Alert(m) => (0u8, m, String::new()),
            FyreDialogKind::Confirm(m) => (1u8, m, String::new()),
            FyreDialogKind::Prompt { message, default_text } => (2u8, message, default_text),
        };
        let mut w = WireWriter::new();
        w.write_dialog_request(&WireDialogRequest { id, tab_id: tab_id.0, kind: wire_kind, message, default_text });
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and wire bytes are valid.
        unsafe { ffi::crane_mock_host_emit_dialog(self.handle.0, CraneBytes::from_slice(&bytes)) };
        self.drain_and_dispatch_zig_events(None);
        if let std::collections::btree_map::Entry::Vacant(entry) = self.pending_dialogs.entry(id) {
            entry.insert(req.clone());
            self.broadcast_event(FyreHostEvent::DialogRequested(req.clone()));
        }
        req
    }

    pub fn emit_console(&mut self, level: FyreConsoleLevel, message: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_emit_console(self.handle.0, level as u8, CraneBytes::from_str(message));
        }
        self.drain_and_dispatch_zig_events(None);
    }

    pub fn emit_font_face(&mut self, font_face: &FyreFontFacePayload) {
        let mut w = WireWriter::new();
        w.write_font_face(font_face);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_emit_font_face(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_and_dispatch_zig_events(None);
    }

    pub fn simulate_connection_state(&mut self, tab_id: FyreTabId, state: FyreConnectionState) {
        let mut w = WireWriter::new();
        w.write_connection_state(tab_id.0, &state);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and wire bytes are valid.
        unsafe {
            ffi::crane_mock_host_simulate_connection_state(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);
    }

    #[must_use]
    pub fn last_accept_header(&self) -> Option<String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_LAST_ACCEPT_HEADER, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty()).then(|| {
            WireReader::new(guard.as_slice())
                .read_str()
                .unwrap_or_else(|_| guard.to_string_lossy())
        })
    }

    #[must_use]
    pub fn query_capability_ids(&self) -> Vec<String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_CAPABILITY_IDS, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK && !guard.as_slice().is_empty() {
            WireReader::new(guard.as_slice()).read_str_list().unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    #[must_use]
    pub fn dialect_manifest_to_json(manifest: &FyreDialectManifest) -> Option<String> {
        let bytes = crate::wire::encode_dialect_manifest(manifest);
        ffi::wire_to_json(CRANE_WIRE_KIND_DIALECT_MANIFEST, &bytes).ok()
    }

    pub fn allocate_node_ids(&self, tab_id: FyreTabId, count: u64) -> Option<FyreNodeId> {
        let mut base_id = 0u64;
        // SAFETY: `self.handle.0` and stack out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_allocate_node_ids(self.handle.0, tab_id.0, count, &mut base_id)
        };
        (status == CRANE_MOCK_OK && base_id > 0).then_some(FyreNodeId(base_id))
    }

    pub fn emit_ops(&mut self, tab_id: FyreTabId, ops: Vec<RenderOp>) -> Option<RenderCommit> {
        self.emit_ops_inner(tab_id, ops, None)
    }

    pub fn emit_ops_with_sequence(
        &mut self,
        tab_id: FyreTabId,
        ops: Vec<RenderOp>,
        explicit_sequence: u64,
    ) -> Option<RenderCommit> {
        self.emit_ops_inner(tab_id, ops, Some(explicit_sequence))
    }

    fn emit_ops_inner(
        &mut self,
        tab_id: FyreTabId,
        ops: Vec<RenderOp>,
        explicit_seq: Option<u64>,
    ) -> Option<RenderCommit> {
        let wire_ops: Vec<WireRenderOp> = ops.iter().map(WireRenderOp::from_fyre).collect();
        let bytes = encode_ops_list(&wire_ops);
        let mut out_commit = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_emit_ops(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
                explicit_seq.is_some(),
                explicit_seq.unwrap_or(0),
                &mut out_commit,
            )
        };
        let _guard = OwnedBytes::from_raw(out_commit);
        self.drain_and_dispatch_zig_events(None);
        if status == CRANE_MOCK_OK {
            self.tabs.get(&tab_id).and_then(|t| t.last_commit.clone())
        } else {
            None
        }
    }

    fn push_profile_to_zig(&self, profile: &FyreClientProfile) {
        let wire = WireClientProfile::from_fyre(profile);
        let bytes = encode_client_profile(&wire);
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_client_profile(self.handle.0, CraneBytes::from_slice(&bytes));
        }
    }

    fn push_capabilities_to_zig(&self, caps: &FyreDialectCapabilities) {
        let wire_caps = caps.to_wire();
        let mut w = WireWriter::new();
        w.write_dialect_capabilities(&wire_caps);
        let bytes = w.into_bytes();
        if let Some(probe_arc) = caps.memoized_probe_arc() {
            let ctx = Box::into_raw(Box::new(ProbeCtx { probe: probe_arc }));
            // SAFETY: `destroy_probe_ctx` frees `ctx` on replacement or host destroy.
            unsafe {
                ffi::crane_mock_host_set_dialect_capabilities(
                    self.handle.0,
                    CraneBytes::from_slice(&bytes),
                    Some(zig_probe_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_probe_ctx),
                );
            }
        } else {
            // SAFETY: `self.handle.0` and bytes are valid.
            unsafe {
                ffi::crane_mock_host_set_dialect_capabilities(
                    self.handle.0,
                    CraneBytes::from_slice(&bytes),
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn broadcast_commit(&mut self, commit: RenderCommit) {
        self.commit_subscribers.retain(|tx| tx.send(commit.clone()).is_ok());
        self.broadcast_event(FyreHostEvent::Commit(commit));
    }

    fn broadcast_event(&mut self, event: FyreHostEvent) {
        self.event_subscribers.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn sync_tab_history(&mut self, tab_id: FyreTabId) {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_TAB_HISTORY, tab_id.0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK
            && let Ok(hist) = WireReader::new(guard.as_slice()).read_tab_history()
            && let Some(meta) = self.tabs.get_mut(&tab_id)
        {
            meta.history = hist.urls;
            meta.history_index = usize::try_from(hist.current_index)
                .ok()
                .filter(|&i| i < meta.history.len());
        }
    }

    fn sync_lifecycle_templates_from_vml(&mut self, url: &str, vml: &str) {
        self.lifecycle_store.set_origin_from_url(url);
        if let Ok(parsed) = LocalVmlParser::parse(vml) {
            if !parsed.head.lifecycle_templates.is_empty() {
                self.lifecycle_store
                    .set_live_templates(parsed.head.lifecycle_templates, true);
            }
            for ff in parsed.head.font_faces {
                self.broadcast_event(FyreHostEvent::FontFace(ff));
            }
        }
    }

    fn drain_and_dispatch_zig_events(&mut self, route_url_hint: Option<&str>) {
        if let Some(outcome) = self.outcome_sink.lock().ok().and_then(|mut g| g.take())
            && let DynamicRouteOutcome::Ok { url, vml } = outcome
        {
            self.sync_lifecycle_templates_from_vml(&url, &vml);
        } else if let Some(url) = route_url_hint {
            let path_key = extract_path_key(url);
            if let Some(vml) = self
                .static_route_vml
                .get(&path_key)
                .or_else(|| self.static_route_vml.get(url))
                .cloned()
            {
                self.sync_lifecycle_templates_from_vml(url, &vml);
            }
        }

        let raw_events = self.event_sink.drain();
        for ev in raw_events {
            let tab_id = FyreTabId(ev.tab_id);
            match ev.kind {
                CRANE_EVENT_RENDER_COMMIT => {
                    if let Ok(wire_commit) = WireReader::new(&ev.payload).read_render_commit() {
                        let commit = wire_commit.to_fyre();
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.last_commit = Some(commit.clone());
                        }
                        self.broadcast_commit(commit);
                    }
                }
                CRANE_EVENT_NAVIGATION => {
                    if let Ok(nav) = WireReader::new(&ev.payload).read_navigation_event() {
                        self.sync_tab_history(tab_id);
                        self.lifecycle_store.set_origin_from_url(&nav.url);
                        let (can_back, can_fwd) = self
                            .tabs
                            .get(&tab_id)
                            .map_or((false, false), |m| (m.can_go_back(), m.can_go_forward()));
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.last_requested_url = Some(nav.url.clone());
                            meta.connection_state = FyreConnectionState::Connected;
                            meta.active_lifecycle = None;
                        }
                        self.broadcast_event(FyreHostEvent::Navigation(
                            FyreNavigationEvent::Committed {
                                tab_id,
                                url: nav.url,
                                title: nav.title,
                                entry_index: usize::try_from(nav.entry_index).unwrap_or(0),
                                entry_key: nav.entry_key,
                                can_go_back: can_back,
                                can_go_forward: can_fwd,
                                presentation_hint: nav.presentation_hint,
                                navigation_kind: nav.kind,
                            },
                        ));
                    }
                }
                CRANE_EVENT_DIALOG_REQUEST => {
                    if let Ok(req) = WireReader::new(&ev.payload).read_dialog_request() {
                        let kind = match req.kind {
                            1 => FyreDialogKind::Confirm(req.message),
                            2 => FyreDialogKind::Prompt {
                                message: req.message,
                                default_text: req.default_text,
                            },
                            _ => FyreDialogKind::Alert(req.message),
                        };
                        let dialog = FyreDialogRequest {
                            id: req.id,
                            tab_id: FyreTabId(req.tab_id),
                            kind,
                        };
                        self.pending_dialogs.insert(dialog.id, dialog.clone());
                        self.broadcast_event(FyreHostEvent::DialogRequested(dialog));
                    }
                }
                CRANE_EVENT_CONSOLE => {
                    if let Ok(msg) = WireReader::new(&ev.payload).read_console_event() {
                        self.broadcast_event(FyreHostEvent::Console(msg));
                    }
                }
                CRANE_EVENT_NAVIGATION_FAILURE => {
                    if let Ok(fail) = WireReader::new(&ev.payload).read_navigation_failure() {
                        let kind = if fail.is_offline {
                            FyreLifecycleTemplateKind::Disconnected
                        } else if fail.status_code == Some(404) {
                            FyreLifecycleTemplateKind::NotFound
                        } else {
                            FyreLifecycleTemplateKind::Error
                        };
                        let active_tpl = self
                            .lifecycle_store
                            .resolve(kind)
                            .map(|(t, tier)| (t.clone(), tier));
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.active_lifecycle.clone_from(&active_tpl);
                            meta.connection_state = if fail.is_offline {
                                FyreConnectionState::Disconnected {
                                    reason: Some(fail.message.clone()),
                                }
                            } else {
                                FyreConnectionState::Error {
                                    status_code: fail.status_code.and_then(|c| u16::try_from(c).ok()),
                                    message: fail.message.clone(),
                                    failed_url: (!fail.url.is_empty()).then_some(fail.url.clone()),
                                }
                            };
                        }
                        self.broadcast_event(FyreHostEvent::Navigation(
                            FyreNavigationEvent::Failed(fail),
                        ));
                        self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
                            tab_id,
                            active: active_tpl,
                        });
                    }
                }
                CRANE_EVENT_CONNECTION_STATE => {
                    if let Ok(state) = WireReader::new(&ev.payload).read_connection_state() {
                        let tpl_kind = match &state {
                            FyreConnectionState::Launch => Some(FyreLifecycleTemplateKind::Launch),
                            FyreConnectionState::Connecting => {
                                Some(FyreLifecycleTemplateKind::Connecting)
                            }
                            FyreConnectionState::Connected => None,
                            FyreConnectionState::Disconnected { .. } => {
                                Some(FyreLifecycleTemplateKind::Disconnected)
                            }
                            FyreConnectionState::Error { status_code: Some(404), .. } => {
                                Some(FyreLifecycleTemplateKind::NotFound)
                            }
                            FyreConnectionState::Error { .. } => {
                                Some(FyreLifecycleTemplateKind::Error)
                            }
                        };
                        let active_tpl = tpl_kind
                            .and_then(|k| self.lifecycle_store.resolve(k))
                            .map(|(t, tier)| (t.clone(), tier));
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.connection_state = state.clone();
                            meta.active_lifecycle.clone_from(&active_tpl);
                        }
                        self.broadcast_event(FyreHostEvent::ConnectionChanged { tab_id, state });
                        self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
                            tab_id,
                            active: active_tpl,
                        });
                    }
                }
                CRANE_EVENT_FONT_FACE => {
                    if let Ok(ff) = WireReader::new(&ev.payload).read_font_face() {
                        self.broadcast_event(FyreHostEvent::FontFace(ff));
                    }
                }
                _ => {}
            }
        }
    }
}

impl FyreHost for LocalVmlMockHost {
    fn start(&mut self) -> bool {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_start(self.handle.0) == CRANE_MOCK_OK }
    }

    fn shutdown(&mut self) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_shutdown(self.handle.0) };
    }

    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        let mut raw_id = 0u64;
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_create_tab(self.handle.0, CraneBytes::empty(), &mut raw_id)
        };
        assert_eq!(status, CRANE_MOCK_OK, "crane_mock_host_create_tab failed");
        let tab_id = FyreTabId(raw_id);
        self.tabs.insert(tab_id, TabMeta::new());
        if let Some(url) = initial_url {
            self.navigate(tab_id, url);
        }
        tab_id
    }

    fn close_tab(&mut self, tab_id: FyreTabId) {
        // Auto-cancel pending dialogs for closed tab (`SPEC.md` §9.2)
        let to_cancel: Vec<u64> = self
            .pending_dialogs
            .iter()
            .filter_map(|(&id, req)| (req.tab_id == tab_id).then_some(id))
            .collect();
        for id in to_cancel {
            self.respond_dialog(id, FyreDialogResponse::Dismissed);
        }
        self.tabs.remove(&tab_id);
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_close_tab(self.handle.0, tab_id.0) };
        self.drain_and_dispatch_zig_events(None);
    }

    fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        if !self.tabs.contains_key(&tab_id) {
            return;
        }
        let path_key = extract_path_key(url);
        if let Some(meta) = self.tabs.get_mut(&tab_id) {
            meta.last_requested_url = Some(url.to_owned());
        }
        self.lifecycle_store.set_origin_from_url(url);
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
            tab_id,
            url: url.to_owned(),
        }));

        if let Some(code) = self
            .simulated_route_status
            .get(&path_key)
            .copied()
            .or(self.global_simulated_status)
        {
            let fail = FyreNavigationFailure {
                tab_id,
                url: url.to_owned(),
                message: format!("Simulated HTTP {code} failure for '{url}'."),
                status_code: Some(i32::from(code)),
                is_offline: false,
            };
            let mut w = WireWriter::new();
            w.write_navigation_failure(&fail);
            let bytes = w.into_bytes();
            // SAFETY: `self.handle.0` and bytes are valid.
            unsafe {
                ffi::crane_mock_host_emit_navigation_failure(
                    self.handle.0,
                    tab_id.0,
                    CraneBytes::from_slice(&bytes),
                );
            }
            self.drain_and_dispatch_zig_events(None);
            return;
        }

        // SAFETY: `self.handle.0` and slice are valid.
        unsafe { ffi::crane_mock_host_navigate(self.handle.0, tab_id.0, CraneBytes::from_str(url)) };
        self.drain_and_dispatch_zig_events(Some(url));
    }

    fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        self.go_history(tab_id, -1)
    }

    fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        self.go_history(tab_id, 1)
    }

    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let clamped = delta.clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA);
        let prev_idx = self.tabs.get(&tab_id).and_then(|m| m.history_index);
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_go_history(self.handle.0, tab_id.0, clamped as i64) };
        self.drain_and_dispatch_zig_events(None);
        self.sync_tab_history(tab_id);
        self.tabs.get(&tab_id).and_then(|m| m.history_index) != prev_idx
    }

    fn reload(&mut self, tab_id: FyreTabId) {
        let current_url = self
            .tabs
            .get(&tab_id)
            .and_then(TabMeta::current_url)
            .map(str::to_owned);
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_reload(self.handle.0, tab_id.0) };
        self.drain_and_dispatch_zig_events(current_url.as_deref());
    }

    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let Some(idx) = self.tabs.get(&tab_id).and_then(|m| m.history_index) else {
            return false;
        };
        if idx == 0 {
            return false;
        }
        let delta = -(isize::try_from(idx).unwrap_or(MAX_HISTORY_DELTA));
        self.go_history(tab_id, delta)
    }

    fn request_resync(&mut self, tab_id: FyreTabId) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_request_resync(self.handle.0, tab_id.0) };
        self.drain_and_dispatch_zig_events(None);
    }

    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        match &event {
            FyreInputEvent::CustomEvent { node_id, name, detail_json: Some(json) } => {
                if let Err(diag) = validate_custom_event_json(*node_id, name, json) {
                    self.broadcast_event(FyreHostEvent::Diagnostic {
                        tab_id: Some(tab_id),
                        diagnostic: diag,
                    });
                    return;
                }
            }
            FyreInputEvent::AttributeMutation {
                node_id,
                event_name,
                detail_json: Some(json),
                ..
            } => {
                if let Err(diag) = validate_custom_event_json(*node_id, event_name, json) {
                    self.broadcast_event(FyreHostEvent::Diagnostic {
                        tab_id: Some(tab_id),
                        diagnostic: diag,
                    });
                    return;
                }
            }
            _ => {}
        }

        let bytes = crate::wire::encode_input_event(&event);
        // SAFETY: `self.handle.0` and wire bytes are valid.
        unsafe {
            ffi::crane_mock_host_dispatch_input(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);

        let mut callbacks = std::mem::take(&mut self.input_callbacks);
        for cb in &mut callbacks {
            cb(self, tab_id, &event);
        }
        callbacks.append(&mut self.input_callbacks);
        self.input_callbacks = callbacks;
    }

    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        if self.pending_dialogs.remove(&request_id).is_none() {
            return false;
        }
        let wire_resp = match &response {
            FyreDialogResponse::Accepted(text) => {
                WireDialogResponse { accepted: true, text: text.clone() }
            }
            FyreDialogResponse::Dismissed => WireDialogResponse { accepted: false, text: None },
        };
        let mut w = WireWriter::new();
        w.write_dialog_response(&wire_resp);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_respond_dialog(
                self.handle.0,
                request_id,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);

        let mut callbacks = std::mem::take(&mut self.dialog_callbacks);
        for cb in &mut callbacks {
            cb(self, request_id, &response);
        }
        callbacks.append(&mut self.dialog_callbacks);
        self.dialog_callbacks = callbacks;
        true
    }

    fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        self.profile = profile.clone();
        self.push_profile_to_zig(&profile);
        self.drain_and_dispatch_zig_events(None);
    }

    fn client_profile(&self) -> &FyreClientProfile {
        &self.profile
    }

    fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        let mut w = WireWriter::new();
        w.write_user_preferences(&prefs);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_preferences(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_and_dispatch_zig_events(None);
    }

    fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        let mut w = WireWriter::new();
        w.write_css_env(&env);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_css_env(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
    }

    fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        if let Some(meta) = self.tabs.get(&tab_id) {
            meta.geometry.update_viewport(metrics);
        }
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_set_viewport(self.handle.0, tab_id.0, metrics.to_ffi()) };
    }

    fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_set_visibility(self.handle.0, tab_id.0, visible) };
    }

    fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        let mut w = WireWriter::new();
        w.write_reachability(&state);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_network_reachability(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            );
        }
    }

    fn notify_layout_updated(&mut self, tab_id: FyreTabId) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_notify_layout_updated(self.handle.0, tab_id.0) };
    }

    fn notify_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_notify_memory_pressure(self.handle.0, level as u8) };
    }

    fn flush_storage(&mut self) {
        self.lifecycle_store.flush_to_disk();
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_flush_storage(self.handle.0) };
    }

    fn register_capability_id(&mut self, capability_id: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_register_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn unregister_capability_id(&mut self, capability_id: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_unregister_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn set_capability_hook(&mut self, hook: Option<CapabilityHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(CapabilityHookCtx { hook: h }));
            // SAFETY: `destroy_capability_ctx` frees `ctx` on replacement or drop.
            unsafe {
                ffi::crane_mock_host_set_capability_hook(
                    self.handle.0,
                    Some(zig_capability_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_capability_ctx),
                );
            }
        } else {
            // SAFETY: Clearing hook with NULL context.
            unsafe {
                ffi::crane_mock_host_set_capability_hook(
                    self.handle.0,
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_invoke_capability(
                self.handle.0,
                CraneBytes::from_str(capability_id),
                CraneBytes::from_str(method),
                CraneBytes::from_str(payload_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_capability failed with status {status}"))
        }
    }

    fn set_native_function_hook(&mut self, hook: Option<NativeFunctionHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(NativeFunctionHookCtx { hook: h }));
            // SAFETY: `destroy_native_fn_ctx` frees `ctx` on replacement or drop.
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    Some(zig_native_function_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_native_fn_ctx),
                );
            }
        } else {
            // SAFETY: Clearing hook with NULL context.
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_invoke_native_function(
                self.handle.0,
                tab_id.0,
                node_id.0,
                CraneBytes::from_str(fn_name),
                CraneBytes::from_str(arg_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_native_function failed with status {status}"))
        }
    }

    fn register_dialect_manifest(&mut self, manifest: &FyreDialectManifest) -> Result<(), i32> {
        let bytes = crate::wire::encode_dialect_manifest(manifest);
        // SAFETY: `self.handle.0` and bytes are valid.
        let status = unsafe {
            ffi::crane_mock_host_register_dialect_manifest(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            )
        };
        if status == CRANE_MOCK_OK { Ok(()) } else { Err(status) }
    }

    fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities) {
        self.capabilities = capabilities.clone();
        self.push_capabilities_to_zig(&capabilities);
        self.drain_and_dispatch_zig_events(None);
    }

    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DIALECT_MANIFEST, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_dialect_manifest().ok())
            .flatten()
    }

    fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String> {
        let mut w = WireWriter::new();
        w.write_devtools_options(options);
        let bytes = w.into_bytes();
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_start_devtools(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status != CRANE_MOCK_OK {
            return Err(format!(
                "{}: crane_mock_host_start_devtools failed with status {status}",
                diag_codes::DEVTOOLS_ERROR
            ));
        }
        WireReader::new(guard.as_slice())
            .read_devtools_info()
            .map_err(|e| format!("{}: failed decoding DevToolsInfo: {e:?}", diag_codes::DEVTOOLS_ERROR))
    }

    fn stop_devtools(&mut self) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_stop_devtools(self.handle.0) };
    }

    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DEVTOOLS_INFO, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_devtools_info().ok())
            .flatten()
    }

    fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        self.sync_lifecycle_templates_from_vml(url, vml);
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_load_vml_ex(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_str(url),
                CraneBytes::from_str(vml),
                hint as u8,
                &mut out,
            )
        };
        let _guard = OwnedBytes::from_raw(out);
        self.drain_and_dispatch_zig_events(None);
        status == CRANE_MOCK_OK
    }

    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_TAB_TREE, tab_id.0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_subtree_node().ok().map(|w| w.to_fyre()))
            .flatten()
    }

    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState> {
        self.tabs.get(&tab_id).map(|m| m.connection_state.clone())
    }

    fn geometry_snapshot(&self, tab_id: FyreTabId) -> Option<Arc<GeometrySnapshot>> {
        self.tabs.get(&tab_id).map(|m| Arc::clone(&m.geometry))
    }

    fn pending_dialogs(&self) -> Vec<FyreDialogRequest> {
        self.pending_dialogs.values().cloned().collect()
    }

    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore {
        &self.lifecycle_store
    }

    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore> {
        Some(&mut self.lifecycle_store)
    }

    fn subscribe_commits(&mut self) -> Receiver<RenderCommit> {
        let (tx, rx) = mpsc::channel();
        self.commit_subscribers.push(tx);
        rx
    }

    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent> {
        let (tx, rx) = mpsc::channel();
        self.event_subscribers.push(tx);
        rx
    }
}

// ============================================================================
// ProgrammaticMockHost (CRANE_HOST_MODE_PROGRAMMATIC = 1)
// ============================================================================

/// Programmatic mock host (`CRANE_HOST_MODE_PROGRAMMATIC = 1`) for unit & conformance tests
/// driving raw `RenderCommit`s, navigation events, dialogs, font faces, and connection states
/// directly through `crane-mock`.
pub struct ProgrammaticMockHost {
    handle: CraneHostHandle,
    event_sink: Box<EventSink>,
    profile: FyreClientProfile,
    lifecycle_store: FyreLifecycleTemplateStore,
    tabs: BTreeMap<FyreTabId, TabMeta>,
    pending_dialogs: BTreeMap<u64, FyreDialogRequest>,
    commit_subscribers: Vec<Sender<RenderCommit>>,
    event_subscribers: Vec<Sender<FyreHostEvent>>,
    recorded_inputs: Vec<(FyreTabId, FyreInputEvent)>,
}

impl Default for ProgrammaticMockHost {
    fn default() -> Self {
        Self::new(FyreClientProfile::default())
    }
}

impl ProgrammaticMockHost {
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        let event_sink = Box::new(EventSink::new());
        let sink_ptr: *mut c_void = (&*event_sink as *const EventSink).cast_mut().cast();
        let opts = CraneMockHostOptions {
            struct_size: u32::try_from(std::mem::size_of::<CraneMockHostOptions>())
                .expect("options struct fits in u32"),
            mode: CRANE_HOST_MODE_PROGRAMMATIC,
            dialect: CraneBytes::from_str(FYRE_DIALECT),
            on_event: Some(zig_event_trampoline),
            event_ctx: sink_ptr,
        };
        // SAFETY: `opts` is valid and `event_sink` outlives `handle`.
        let raw_host = unsafe { ffi::crane_mock_host_create(&opts) };
        assert!(!raw_host.is_null(), "crane_mock_host_create returned NULL");
        // SAFETY: `raw_host` is newly created.
        unsafe {
            let _ = ffi::crane_mock_host_start(raw_host);
        }
        let host = Self {
            handle: CraneHostHandle(raw_host),
            event_sink,
            profile: profile.clone(),
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            tabs: BTreeMap::new(),
            pending_dialogs: BTreeMap::new(),
            commit_subscribers: Vec::new(),
            event_subscribers: Vec::new(),
            recorded_inputs: Vec::new(),
        };
        let wire = WireClientProfile::from_fyre(&profile);
        let bytes = encode_client_profile(&wire);
        // SAFETY: `host.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_client_profile(host.handle.0, CraneBytes::from_slice(&bytes));
        }
        let _ = host.event_sink.drain();
        host
    }

    /// Emits a raw [`RenderCommit`] directly via `crane_mock_host_emit_commit`.
    pub fn emit_commit(&mut self, commit: &RenderCommit) {
        let bytes = encode_render_commit(commit);
        // SAFETY: `self.handle.0` and wire bytes are valid.
        unsafe {
            ffi::crane_mock_host_emit_commit(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_events();
    }

    /// Emits a synthetic navigation event via `crane_mock_host_emit_navigation`.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_navigation(
        &mut self,
        tab_id: FyreTabId,
        kind: FyreNavigationKind,
        url: &str,
        title: Option<&str>,
        entry_index: i32,
        entry_key: &str,
        presentation_hint: FyrePresentationHint,
    ) {
        let mut w = WireWriter::new();
        w.write_navigation_event(&WireNavigationEvent {
            tab_id: tab_id.0,
            kind,
            url: url.to_owned(),
            title: title.map(str::to_owned),
            entry_index,
            entry_key: entry_key.to_owned(),
            presentation_hint,
        });
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_emit_navigation(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_events();
    }

    /// Emits a `CRANE_EVENT_FONT_FACE` event via `crane_mock_host_emit_font_face`.
    pub fn emit_font_face(&mut self, font_face: &FyreFontFacePayload) {
        let mut w = WireWriter::new();
        w.write_font_face(font_face);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_emit_font_face(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_events();
    }

    /// Emits a `CRANE_EVENT_DIALOG_REQUEST` via `crane_mock_host_emit_dialog`.
    pub fn emit_dialog(&mut self, req: &FyreDialogRequest) {
        let (kind, message, default_text) = match &req.kind {
            FyreDialogKind::Alert(m) => (0u8, m.clone(), String::new()),
            FyreDialogKind::Confirm(m) => (1u8, m.clone(), String::new()),
            FyreDialogKind::Prompt { message, default_text } => {
                (2u8, message.clone(), default_text.clone())
            }
        };
        let mut w = WireWriter::new();
        w.write_dialog_request(&WireDialogRequest {
            id: req.id,
            tab_id: req.tab_id.0,
            kind,
            message,
            default_text,
        });
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_emit_dialog(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_events();
    }

    /// Emits a `CRANE_EVENT_CONSOLE` message via `crane_mock_host_emit_console`.
    pub fn emit_console(&mut self, level: FyreConsoleLevel, message: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_emit_console(self.handle.0, level as u8, CraneBytes::from_str(message));
        }
        self.drain_events();
    }

    /// Emits a `CRANE_EVENT_CONNECTION_STATE` via `crane_mock_host_simulate_connection_state`.
    pub fn simulate_connection_state(&mut self, tab_id: FyreTabId, state: FyreConnectionState) {
        let mut w = WireWriter::new();
        w.write_connection_state(tab_id.0, &state);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_simulate_connection_state(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_events();
    }

    /// Returns all input events dispatched through this programmatic mock host.
    #[must_use]
    pub fn recorded_inputs(&self) -> &[(FyreTabId, FyreInputEvent)] {
        &self.recorded_inputs
    }

    fn broadcast_event(&mut self, event: FyreHostEvent) {
        self.event_subscribers.retain(|tx| tx.send(event.clone()).is_ok());
    }

    fn drain_events(&mut self) {
        let raw_events = self.event_sink.drain();
        for ev in raw_events {
            let tab_id = FyreTabId(ev.tab_id);
            match ev.kind {
                CRANE_EVENT_RENDER_COMMIT => {
                    if let Ok(wire_commit) = WireReader::new(&ev.payload).read_render_commit() {
                        let commit = wire_commit.to_fyre();
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.last_commit = Some(commit.clone());
                        }
                        self.commit_subscribers.retain(|tx| tx.send(commit.clone()).is_ok());
                        self.broadcast_event(FyreHostEvent::Commit(commit));
                    }
                }
                CRANE_EVENT_NAVIGATION => {
                    if let Ok(nav) = WireReader::new(&ev.payload).read_navigation_event() {
                        self.broadcast_event(FyreHostEvent::Navigation(
                            FyreNavigationEvent::Committed {
                                tab_id,
                                url: nav.url,
                                title: nav.title,
                                entry_index: usize::try_from(nav.entry_index).unwrap_or(0),
                                entry_key: nav.entry_key,
                                can_go_back: nav.entry_index > 0,
                                can_go_forward: false,
                                presentation_hint: nav.presentation_hint,
                                navigation_kind: nav.kind,
                            },
                        ));
                    }
                }
                CRANE_EVENT_DIALOG_REQUEST => {
                    if let Ok(req) = WireReader::new(&ev.payload).read_dialog_request() {
                        let kind = match req.kind {
                            1 => FyreDialogKind::Confirm(req.message),
                            2 => FyreDialogKind::Prompt {
                                message: req.message,
                                default_text: req.default_text,
                            },
                            _ => FyreDialogKind::Alert(req.message),
                        };
                        let dialog = FyreDialogRequest {
                            id: req.id,
                            tab_id: FyreTabId(req.tab_id),
                            kind,
                        };
                        self.pending_dialogs.insert(dialog.id, dialog.clone());
                        self.broadcast_event(FyreHostEvent::DialogRequested(dialog));
                    }
                }
                CRANE_EVENT_CONSOLE => {
                    if let Ok(msg) = WireReader::new(&ev.payload).read_console_event() {
                        self.broadcast_event(FyreHostEvent::Console(msg));
                    }
                }
                CRANE_EVENT_NAVIGATION_FAILURE => {
                    if let Ok(fail) = WireReader::new(&ev.payload).read_navigation_failure() {
                        self.broadcast_event(FyreHostEvent::Navigation(
                            FyreNavigationEvent::Failed(fail),
                        ));
                    }
                }
                CRANE_EVENT_CONNECTION_STATE => {
                    if let Ok(state) = WireReader::new(&ev.payload).read_connection_state() {
                        if let Some(meta) = self.tabs.get_mut(&tab_id) {
                            meta.connection_state = state.clone();
                        }
                        self.broadcast_event(FyreHostEvent::ConnectionChanged { tab_id, state });
                    }
                }
                CRANE_EVENT_FONT_FACE => {
                    if let Ok(ff) = WireReader::new(&ev.payload).read_font_face() {
                        self.broadcast_event(FyreHostEvent::FontFace(ff));
                    }
                }
                _ => {}
            }
        }
    }
}

impl FyreHost for ProgrammaticMockHost {
    fn start(&mut self) -> bool {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_start(self.handle.0) == CRANE_MOCK_OK }
    }

    fn shutdown(&mut self) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_shutdown(self.handle.0) };
    }

    fn create_tab(&mut self, _initial_url: Option<&str>) -> FyreTabId {
        let mut raw_id = 0u64;
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_create_tab(self.handle.0, CraneBytes::empty(), &mut raw_id)
        };
        assert_eq!(status, CRANE_MOCK_OK, "crane_mock_host_create_tab failed");
        let tab_id = FyreTabId(raw_id);
        self.tabs.insert(tab_id, TabMeta::new());
        tab_id
    }

    fn close_tab(&mut self, tab_id: FyreTabId) {
        self.tabs.remove(&tab_id);
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_close_tab(self.handle.0, tab_id.0) };
    }

    fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe { ffi::crane_mock_host_navigate(self.handle.0, tab_id.0, CraneBytes::from_str(url)) };
        self.drain_events();
    }

    fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        self.go_history(tab_id, -1)
    }

    fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        self.go_history(tab_id, 1)
    }

    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        if delta == 0 {
            return false;
        }
        let clamped = delta.clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA);
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_go_history(self.handle.0, tab_id.0, clamped as i64) };
        self.drain_events();
        true
    }

    fn reload(&mut self, tab_id: FyreTabId) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_reload(self.handle.0, tab_id.0) };
        self.drain_events();
    }

    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        self.go_history(tab_id, -MAX_HISTORY_DELTA)
    }

    fn request_resync(&mut self, tab_id: FyreTabId) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_request_resync(self.handle.0, tab_id.0) };
        self.drain_events();
    }

    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        let bytes = crate::wire::encode_input_event(&event);
        self.recorded_inputs.push((tab_id, event));
        // SAFETY: `self.handle.0` and wire bytes are valid.
        unsafe {
            ffi::crane_mock_host_dispatch_input(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_events();
    }

    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        if self.pending_dialogs.remove(&request_id).is_none() {
            return false;
        }
        let wire_resp = match response {
            FyreDialogResponse::Accepted(text) => WireDialogResponse { accepted: true, text },
            FyreDialogResponse::Dismissed => WireDialogResponse { accepted: false, text: None },
        };
        let mut w = WireWriter::new();
        w.write_dialog_response(&wire_resp);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_respond_dialog(
                self.handle.0,
                request_id,
                CraneBytes::from_slice(&bytes),
            );
        }
        true
    }

    fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        self.profile = profile.clone();
        let wire = WireClientProfile::from_fyre(&profile);
        let bytes = encode_client_profile(&wire);
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_client_profile(self.handle.0, CraneBytes::from_slice(&bytes));
        }
    }

    fn client_profile(&self) -> &FyreClientProfile {
        &self.profile
    }

    fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        let mut w = WireWriter::new();
        w.write_user_preferences(&prefs);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_preferences(self.handle.0, CraneBytes::from_slice(&bytes));
        }
    }

    fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        let mut w = WireWriter::new();
        w.write_css_env(&env);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_css_env(self.handle.0, tab_id.0, CraneBytes::from_slice(&bytes));
        }
    }

    fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        if let Some(meta) = self.tabs.get(&tab_id) {
            meta.geometry.update_viewport(metrics);
        }
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_set_viewport(self.handle.0, tab_id.0, metrics.to_ffi()) };
    }

    fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_set_visibility(self.handle.0, tab_id.0, visible) };
    }

    fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        let mut w = WireWriter::new();
        w.write_reachability(&state);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_network_reachability(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            );
        }
    }

    fn notify_layout_updated(&mut self, tab_id: FyreTabId) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_notify_layout_updated(self.handle.0, tab_id.0) };
    }

    fn notify_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_notify_memory_pressure(self.handle.0, level as u8) };
    }

    fn flush_storage(&mut self) {
        self.lifecycle_store.flush_to_disk();
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_flush_storage(self.handle.0) };
    }

    fn register_capability_id(&mut self, capability_id: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_register_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn unregister_capability_id(&mut self, capability_id: &str) {
        // SAFETY: `self.handle.0` and slice are valid.
        unsafe {
            ffi::crane_mock_host_unregister_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn set_capability_hook(&mut self, hook: Option<CapabilityHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(CapabilityHookCtx { hook: h }));
            // SAFETY: `destroy_capability_ctx` frees `ctx`.
            unsafe {
                ffi::crane_mock_host_set_capability_hook(
                    self.handle.0,
                    Some(zig_capability_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_capability_ctx),
                );
            }
        } else {
            // SAFETY: Clearing hook.
            unsafe {
                ffi::crane_mock_host_set_capability_hook(self.handle.0, None, ptr::null_mut(), None);
            }
        }
    }

    fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_invoke_capability(
                self.handle.0,
                CraneBytes::from_str(capability_id),
                CraneBytes::from_str(method),
                CraneBytes::from_str(payload_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_capability failed with status {status}"))
        }
    }

    fn set_native_function_hook(&mut self, hook: Option<NativeFunctionHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(NativeFunctionHookCtx { hook: h }));
            // SAFETY: `destroy_native_fn_ctx` frees `ctx`.
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    Some(zig_native_function_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_native_fn_ctx),
                );
            }
        } else {
            // SAFETY: Clearing hook.
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_invoke_native_function(
                self.handle.0,
                tab_id.0,
                node_id.0,
                CraneBytes::from_str(fn_name),
                CraneBytes::from_str(arg_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_native_function failed with status {status}"))
        }
    }

    fn register_dialect_manifest(&mut self, manifest: &FyreDialectManifest) -> Result<(), i32> {
        let bytes = crate::wire::encode_dialect_manifest(manifest);
        // SAFETY: `self.handle.0` and bytes are valid.
        let status = unsafe {
            ffi::crane_mock_host_register_dialect_manifest(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            )
        };
        if status == CRANE_MOCK_OK { Ok(()) } else { Err(status) }
    }

    fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities) {
        let wire_caps = capabilities.to_wire();
        let mut w = WireWriter::new();
        w.write_dialect_capabilities(&wire_caps);
        let bytes = w.into_bytes();
        // SAFETY: `self.handle.0` and bytes are valid.
        unsafe {
            ffi::crane_mock_host_set_dialect_capabilities(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
                None,
                ptr::null_mut(),
                None,
            );
        }
    }

    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DIALECT_MANIFEST, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_dialect_manifest().ok())
            .flatten()
    }

    fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String> {
        let mut w = WireWriter::new();
        w.write_devtools_options(options);
        let bytes = w.into_bytes();
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_start_devtools(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status != CRANE_MOCK_OK {
            return Err(format!("crane_mock_host_start_devtools failed with status {status}"));
        }
        WireReader::new(guard.as_slice())
            .read_devtools_info()
            .map_err(|e| format!("failed decoding DevToolsInfo: {e:?}"))
    }

    fn stop_devtools(&mut self) {
        // SAFETY: `self.handle.0` is valid.
        unsafe { ffi::crane_mock_host_stop_devtools(self.handle.0) };
    }

    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DEVTOOLS_INFO, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_devtools_info().ok())
            .flatten()
    }

    fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and slices are valid.
        let status = unsafe {
            ffi::crane_mock_host_load_vml_ex(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_str(url),
                CraneBytes::from_str(vml),
                hint as u8,
                &mut out,
            )
        };
        let _guard = OwnedBytes::from_raw(out);
        self.drain_events();
        status == CRANE_MOCK_OK
    }

    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode> {
        let mut out = CraneOwnedBytes::empty();
        // SAFETY: `self.handle.0` and out-pointer are valid.
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_TAB_TREE, tab_id.0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_subtree_node().ok().map(|w| w.to_fyre()))
            .flatten()
    }

    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState> {
        self.tabs.get(&tab_id).map(|m| m.connection_state.clone())
    }

    fn geometry_snapshot(&self, tab_id: FyreTabId) -> Option<Arc<GeometrySnapshot>> {
        self.tabs.get(&tab_id).map(|m| Arc::clone(&m.geometry))
    }

    fn pending_dialogs(&self) -> Vec<FyreDialogRequest> {
        self.pending_dialogs.values().cloned().collect()
    }

    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore {
        &self.lifecycle_store
    }

    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore> {
        Some(&mut self.lifecycle_store)
    }

    fn subscribe_commits(&mut self) -> Receiver<RenderCommit> {
        let (tx, rx) = mpsc::channel();
        self.commit_subscribers.push(tx);
        rx
    }

    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent> {
        let (tx, rx) = mpsc::channel();
        self.event_subscribers.push(tx);
        rx
    }
}

fn extract_path_key(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((_, rest)) = trimmed.split_once("://") {
        if let Some(slash) = rest.find('/') {
            let path = &rest[slash..];
            return path.split(['?', '#']).next().unwrap_or("/").to_owned();
        }
        return "/".to_owned();
    }
    trimmed.split(['?', '#']).next().unwrap_or(trimmed).to_owned()
}
