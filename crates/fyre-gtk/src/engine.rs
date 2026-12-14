//! Core Layer 2 runtime orchestrators (`FyreEngine`, `FyreTabSession`, `FyreReachabilityMonitor`)
//! implementing the boot-time immutable `DialectManifest` protocol (`SPEC.md` §3),
//! atomic `RenderCommit` application + automatic resync (`SPEC.md` §4.4),
//! memory pressure / storage flush hooks, and PWA-aware connectivity (`SPEC.md` §9.4).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};

#[cfg(debug_assertions)]
use fyre_bridge::{FyreDevToolsInfo, FyreDevToolsOptions};
use fyre_bridge::{
    FyreCapability, FyreClientProfile, FyreConnectionState, FyreCssEnv, FyreDiagnostic,
    FyreDiagnosticLog, FyreDialectManifest, FyreDialogKind, FyreDialogRequest,
    FyreDialogResponse, FyreElementDefinitionSpec, FyreFontFacePayload, FyreHost, FyreHostEvent,
    FyreInputEvent, FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateTier,
    FyreMemoryPressureLevel, FyreNavigationEvent, FyrePresentationHint, FyreReachabilityState,
    FyreTabId, FyreUserPreferences, FyreViewportMetrics, GeometrySnapshot, LocalVmlMockHost,
    RenderCommit, diag_codes, validate_custom_event_json,
};

use crate::capabilities::{
    GtkClipboardCapability, GtkFilePickerCapability, GtkShareCapability,
};
use crate::media::{FyreFontRegistry, FyreImageLoader};
use crate::modifiers::CustomModifierHandler;
use crate::navigation::NavigationCoordinator;
use crate::registry::{
    FyreElementRegistry, GtkThrowingViewBuilder, GtkViewBuilder, NativeFunctionHandler,
};
use crate::store::{CommitApplyReport, FyreNodeStore, PendingScrollCommand};

/// Runtime context used to substitute `<Text context="errorMessage|statusCode|failedURL">`
/// inside VML `<head>` lifecycle templates (`SPEC.md` §9.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineLifecycleContext {
    pub error_message: Option<String>,
    pub status_code: Option<String>,
    pub failed_url: Option<String>,
}

/// Network reachability monitor forwarding OS connectivity transitions to the engine host
/// without conflating OS reachability with engine-owned `ConnectionState` (`SPEC.md` §9.4).
#[derive(Debug, Clone)]
pub struct FyreReachabilityMonitor {
    state: Arc<RwLock<FyreReachabilityState>>,
    auto_reload_on_reconnect: Arc<AtomicBool>,
}

impl Default for FyreReachabilityMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreReachabilityMonitor {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(RwLock::new(FyreReachabilityState::default())),
            auto_reload_on_reconnect: Arc::new(AtomicBool::new(true)),
        }
    }

    #[must_use]
    pub fn state(&self) -> FyreReachabilityState {
        self.state.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Updates reachability state and returns `true` iff this transitioned from offline -> online.
    pub fn update(&self, next: FyreReachabilityState) -> bool {
        let was_connected = self.state.read().map(|g| g.is_connected).unwrap_or(true);
        let now_connected = next.is_connected;
        if let Ok(mut guard) = self.state.write() {
            *guard = next;
        }
        !was_connected && now_connected
    }

    pub fn set_auto_reload_on_reconnect(&self, enabled: bool) {
        self.auto_reload_on_reconnect.store(enabled, Ordering::SeqCst);
    }

    #[must_use]
    pub fn auto_reload_on_reconnect(&self) -> bool {
        self.auto_reload_on_reconnect.load(Ordering::SeqCst)
    }
}

/// Per-tab reactive state owned by [`FyreEngine`] (`SPEC.md` §4.1).
pub struct FyreTabSession {
    pub tab_id: FyreTabId,
    pub store: FyreNodeStore,
    pub navigation: NavigationCoordinator,
    pub geometry: Arc<GeometrySnapshot>,
    pub connection_state: FyreConnectionState,
    pub active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    pub lifecycle_context: OfflineLifecycleContext,
    pub last_failed_url: Option<String>,
    pub pending_scroll_commands: Vec<PendingScrollCommand>,
    pub reduced_motion: bool,
}

impl std::fmt::Debug for FyreTabSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreTabSession")
            .field("tab_id", &self.tab_id)
            .field("nodes", &self.store.node_count())
            .field("connection_state", &self.connection_state)
            .finish()
    }
}

impl FyreTabSession {
    #[must_use]
    pub fn new(tab_id: FyreTabId, geometry: Arc<GeometrySnapshot>) -> Self {
        Self {
            tab_id,
            store: FyreNodeStore::new(),
            navigation: NavigationCoordinator::new(),
            geometry,
            connection_state: FyreConnectionState::Launch,
            active_lifecycle: None,
            lifecycle_context: OfflineLifecycleContext::default(),
            last_failed_url: None,
            pending_scroll_commands: Vec::new(),
            reduced_motion: false,
        }
    }

    #[must_use]
    pub fn has_rendered_body(&self) -> bool {
        !self.store.is_empty()
    }

    /// Computes effective lifecycle presentation (`overlay` vs `replace`) honoring `SPEC.md` §9.4:
    /// cold start (`has_rendered_body == false`) always renders full-screen (`Replace`);
    /// live session (`has_rendered_body == true`) maps `Automatic` -> `Overlay`.
    #[must_use]
    pub fn effective_lifecycle_presentation(&self) -> Option<FyreLifecyclePresentation> {
        let (tpl, _) = self.active_lifecycle.as_ref()?;
        if !self.has_rendered_body() {
            return Some(FyreLifecyclePresentation::Replace);
        }
        Some(match tpl.presentation {
            FyreLifecyclePresentation::Automatic | FyreLifecyclePresentation::Overlay => {
                FyreLifecyclePresentation::Overlay
            }
            FyreLifecyclePresentation::Replace => FyreLifecyclePresentation::Replace,
        })
    }

    /// Applies a [`RenderCommit`] atomically and cleans up removed geometry nodes.
    pub fn apply_commit(&mut self, commit: &RenderCommit) -> CommitApplyReport {
        let report = self.store.apply_commit(commit);
        if report.applied {
            for removed in &report.removed_nodes {
                self.geometry.remove_node(*removed);
            }
            self.pending_scroll_commands.extend(report.scroll_commands.clone());
        }
        report
    }

    pub fn take_scroll_commands(&mut self) -> Vec<PendingScrollCommand> {
        std::mem::take(&mut self.pending_scroll_commands)
    }
}

/// Top-level Layer 2 native GTK 4 runtime engine (`SPEC.md` §3 & §4.1).
///
/// Lifecycle contract (`SPEC.md` §3.5):
/// 1. Construct `FyreEngine::new(host)`
/// 2. Register any custom views, custom modifiers, native functions, and opt-in Layer-3 capabilities
/// 3. Call `engine.start()` — atomically freezes the boot-time `DialectManifest`, publishes it to
///    `crane-mock`, wires the lock-free `@supports` probe and JS->Native capability/function hooks
/// 4. Open tabs (`open_tab`), navigate, reconcile GTK widgets, and pump events!
pub struct FyreEngine<H: FyreHost = LocalVmlMockHost> {
    host: H,
    started: bool,
    registry: Arc<FyreElementRegistry>,
    font_registry: Arc<FyreFontRegistry>,
    image_loader: Arc<FyreImageLoader>,
    reachability: FyreReachabilityMonitor,
    diagnostics: Arc<Mutex<FyreDiagnosticLog>>,
    tabs: BTreeMap<FyreTabId, FyreTabSession>,
    event_rx: Receiver<FyreHostEvent>,
    boot_manifest: Option<FyreDialectManifest>,
    #[cfg(debug_assertions)]
    devtools_server: Option<crate::devtools::FyreDevToolsServer>,
}

impl<H: FyreHost> FyreEngine<H> {
    /// Creates a new [`FyreEngine`] pre-populated with all 60+ built-in GTK 4 / Libadwaita elements
    /// and Tier-A privacy-safe capabilities (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`).
    #[must_use]
    pub fn new(mut host: H) -> Self {
        let event_rx = host.subscribe_events();
        let registry = Arc::new(FyreElementRegistry::new());
        // Register Tier-A privacy-safe built-in capabilities (`SPEC.md` §8.2)
        let _ = registry.register_capability(Arc::new(GtkClipboardCapability::new()));
        let _ = registry.register_capability(Arc::new(GtkFilePickerCapability::new()));
        let _ = registry.register_capability(Arc::new(GtkShareCapability::new()));

        Self {
            host,
            started: false,
            registry,
            font_registry: Arc::new(FyreFontRegistry::new()),
            image_loader: Arc::new(FyreImageLoader::new()),
            reachability: FyreReachabilityMonitor::new(),
            diagnostics: Arc::new(Mutex::new(FyreDiagnosticLog::new())),
            tabs: BTreeMap::new(),
            event_rx,
            boot_manifest: None,
            #[cfg(debug_assertions)]
            devtools_server: None,
        }
    }

    // ---- Pre-Boot Registration APIs (`SPEC.md` §3.5 & §7) ----

    pub fn register_view(
        &mut self,
        tag_name: impl Into<String>,
        spec: Option<FyreElementDefinitionSpec>,
        builder: GtkViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        self.registry.register_view(tag_name, spec, builder)
    }

    pub fn register_throwing_view(
        &mut self,
        tag_name: impl Into<String>,
        spec: Option<FyreElementDefinitionSpec>,
        builder: GtkThrowingViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        self.registry.register_throwing_view(tag_name, spec, builder)
    }

    pub fn register_modifier(
        &mut self,
        name: impl Into<String>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        self.registry.register_modifier(name, handler)
    }

    pub fn register_context_modifier(
        &mut self,
        name: impl Into<String>,
        allowed_tags: Vec<String>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        self.registry
            .register_context_modifier(name, Some(allowed_tags), handler)
    }

    pub fn register_function(
        &mut self,
        name: impl Into<String>,
        handler: NativeFunctionHandler,
    ) -> Result<(), FyreDiagnostic> {
        self.registry.register_function(name, handler)
    }

    /// Registers a Layer-2 or opt-in Layer-3 capability (e.g., `fyre-location`, `fyre-motion`,
    /// `fyre-notifications`) before `start()`.
    pub fn register_capability(
        &mut self,
        capability: Arc<dyn FyreCapability>,
    ) -> Result<String, FyreDiagnostic> {
        self.registry.register_capability(capability)
    }

    /// Executes Step 3–6 of the normative boot sequence (`SPEC.md` §3.1 & §3.5):
    /// freezes the registry, publishes the immutable `DialectManifest` and `DialectCapabilities`
    /// with lock-free `@supports` probe, registers all capability IDs, and installs the
    /// capability & native-function invocation hooks on the engine host.
    pub fn start(&mut self) -> Result<&FyreDialectManifest, i32> {
        if !self.started {
            let _ = self.host.start();
            let (manifest, caps) = self.registry.freeze_at_boot();

            // Register capability IDs and install JS->Native hooks
            for cap_id in &manifest.capability_ids {
                self.host.register_capability_id(cap_id);
            }
            let cap_reg = self.registry.capability_registry().clone();
            self.host.set_capability_hook(Some(Arc::new(move |id, method, payload| {
                cap_reg.invoke(id, method, payload)
            })));
            let fn_reg = Arc::clone(&self.registry);
            self.host.set_native_function_hook(Some(Arc::new(
                move |tab_id, node_id, fn_name, arg_json| {
                    fn_reg.invoke_function(tab_id, node_id, fn_name, arg_json)
                },
            )));

            // Publish immutable DialectManifest & DialectCapabilities + @supports probe
            self.host.register_dialect_manifest(&manifest)?;
            self.host.set_dialect_capabilities(caps);

            // Sync initial preferences from profile
            let profile = self.host.client_profile().clone();
            self.host.set_preferences(FyreUserPreferences {
                color_scheme: profile.color_scheme,
                reduced_motion: profile.reduced_motion,
                high_contrast: profile.contrast == fyre_bridge::FyreContrast::Increased,
            });
            self.host.set_network_reachability(self.reachability.state());

            self.boot_manifest = Some(manifest);
            self.started = true;
        }
        Ok(self.boot_manifest.as_ref().expect("set above"))
    }

    #[must_use]
    pub const fn is_started(&self) -> bool {
        self.started
    }

    #[must_use]
    pub fn boot_manifest(&self) -> Option<&FyreDialectManifest> {
        self.boot_manifest.as_ref()
    }

    #[must_use]
    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    #[must_use]
    pub fn registry(&self) -> &Arc<FyreElementRegistry> {
        &self.registry
    }

    #[must_use]
    pub fn font_registry(&self) -> &Arc<FyreFontRegistry> {
        &self.font_registry
    }

    #[must_use]
    pub fn image_loader(&self) -> &Arc<FyreImageLoader> {
        &self.image_loader
    }

    #[must_use]
    pub fn reachability(&self) -> &FyreReachabilityMonitor {
        &self.reachability
    }

    #[must_use]
    pub fn diagnostics_log(&self) -> &Arc<Mutex<FyreDiagnosticLog>> {
        &self.diagnostics
    }

    pub fn record_diagnostic(&self, diag: FyreDiagnostic) {
        if let Ok(mut log) = self.diagnostics.lock() {
            log.record(diag);
        }
    }

    #[must_use]
    pub fn diagnostics_entries(&self) -> Vec<FyreDiagnostic> {
        self.diagnostics
            .lock()
            .map(|g| g.entries().to_vec())
            .unwrap_or_default()
    }

    pub fn clear_diagnostics(&self) {
        if let Ok(mut log) = self.diagnostics.lock() {
            log.clear();
        }
    }

    // ---- Tab Management & Navigation ----

    /// Opens a tab (auto-starting the engine if `start()` has not yet been called).
    pub fn open_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        if !self.started {
            let _ = self.start();
        }
        let tab_id = self.host.create_tab(None);
        let geom = self
            .host
            .geometry_snapshot(tab_id)
            .unwrap_or_else(|| Arc::new(GeometrySnapshot::new()));
        let mut session = FyreTabSession::new(tab_id, geom);
        session.reduced_motion = self.host.client_profile().reduced_motion;
        self.tabs.insert(tab_id, session);
        if let Some(url) = initial_url {
            self.navigate(tab_id, url);
        }
        self.pump_events();
        tab_id
    }

    pub fn close_tab(&mut self, tab_id: FyreTabId) {
        self.tabs.remove(&tab_id);
        self.host.close_tab(tab_id);
        self.pump_events();
    }

    #[must_use]
    pub fn session(&self, tab_id: FyreTabId) -> Option<&FyreTabSession> {
        self.tabs.get(&tab_id)
    }

    pub fn session_mut(&mut self, tab_id: FyreTabId) -> Option<&mut FyreTabSession> {
        self.tabs.get_mut(&tab_id)
    }

    pub fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        self.host.navigate(tab_id, url);
        self.pump_events();
    }

    pub fn reload(&mut self, tab_id: FyreTabId) {
        self.host.reload(tab_id);
        self.pump_events();
    }

    pub fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        if let Some(session) = self.tabs.get_mut(&tab_id)
            && session.navigation.dismiss_modal()
        {
            let _ = self.host.go_back(tab_id);
            self.pump_events();
            return true;
        }
        let ok = self.host.go_back(tab_id);
        self.pump_events();
        ok
    }

    pub fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        let ok = self.host.go_forward(tab_id);
        self.pump_events();
        ok
    }

    pub fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        let Some(clamped) = NavigationCoordinator::clamp_history_delta(delta) else {
            return false;
        };
        let ok = self.host.go_history(tab_id, clamped);
        self.pump_events();
        ok
    }

    pub fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let ok = self.host.pop_to_root(tab_id);
        self.pump_events();
        ok
    }

    /// Executes a zero-JS declarative lifecycle button action (`retry`, `reload`, `back`) (`SPEC.md` §9.4).
    pub fn trigger_offline_action(&mut self, tab_id: FyreTabId, action: &str) -> bool {
        match action.trim().to_ascii_lowercase().as_str() {
            "retry" => {
                let target = self
                    .tabs
                    .get(&tab_id)
                    .and_then(|s| s.last_failed_url.clone().or_else(|| s.navigation.current_url().map(str::to_owned)));
                if let Some(url) = target {
                    self.navigate(tab_id, &url);
                } else {
                    self.reload(tab_id);
                }
                true
            }
            "reload" => {
                self.reload(tab_id);
                true
            }
            "back" => {
                if let Some(session) = self.tabs.get_mut(&tab_id)
                    && session.has_rendered_body()
                    && session.active_lifecycle.is_some()
                {
                    session.active_lifecycle = None;
                    session.connection_state = FyreConnectionState::Connected;
                    session.navigation.dismiss_error_banner();
                    return true;
                }
                self.go_back(tab_id)
            }
            _ => false,
        }
    }

    // ---- Input Dispatch with Frozen-Snapshot & Disabled Suppression (`FYRE-EVT-001` / `002`) ----

    pub fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) -> bool {
        let Some(session) = self.tabs.get_mut(&tab_id) else {
            self.record_diagnostic(FyreDiagnostic::warning(
                diag_codes::ENV_MISSING,
                format!("Input dispatched to non-existent {tab_id}."),
            ));
            return false;
        };

        // Suppress interactive events while rendering a frozen back-stack snapshot (`SPEC.md` §5.4)
        if session.navigation.is_frozen_snapshot_active() {
            self.record_diagnostic(FyreDiagnostic::warning(
                diag_codes::EVT_SUPPRESSED,
                "Suppressed interactive input event on frozen navigation snapshot.",
            ));
            return false;
        }

        // Check disabled state or missing node for node-targeted events
        let target_node = match &event {
            FyreInputEvent::Activate { node_id }
            | FyreInputEvent::EditControl { node_id, .. }
            | FyreInputEvent::Ime { node_id, .. }
            | FyreInputEvent::Hover { node_id, .. }
            | FyreInputEvent::CustomEvent { node_id, .. }
            | FyreInputEvent::AttributeMutation { node_id, .. } => Some(*node_id),
            FyreInputEvent::Key { node_id, .. } | FyreInputEvent::Focus { node_id } => *node_id,
        };
        if let Some(nid) = target_node
            && let Some(node) = session.store.node(nid)
            && node.interaction_states.contains(fyre_bridge::FyreInteractionStates::DISABLED)
            && matches!(
                event,
                FyreInputEvent::Activate { .. } | FyreInputEvent::EditControl { .. }
            )
        {
            self.record_diagnostic(
                FyreDiagnostic::info(
                    diag_codes::EVT_SUPPRESSED,
                    format!("Suppressed input on disabled node {nid}."),
                )
                .with_node(nid),
            );
            return false;
        }

        // Validate CustomEvent / AttributeMutation JSON payloads (`FYRE-EVT-001`)
        match &event {
            FyreInputEvent::CustomEvent { node_id, name, detail_json: Some(json) } => {
                if let Err(diag) = validate_custom_event_json(*node_id, name, json) {
                    self.record_diagnostic(diag);
                    return false;
                }
            }
            FyreInputEvent::AttributeMutation {
                node_id,
                name,
                value,
                event_name,
                detail_json,
            } => {
                if let Some(json) = detail_json
                    && let Err(diag) = validate_custom_event_json(*node_id, event_name, json)
                {
                    self.record_diagnostic(diag);
                    return false;
                }
                // Optimistic local attribute update (`SPEC.md` §7.4)
                session
                    .store
                    .set_local_attribute(*node_id, name.clone(), value.clone());
            }
            FyreInputEvent::EditControl { node_id, state } => {
                session.store.set_local_control_state(*node_id, state.clone());
            }
            _ => {}
        }

        self.host.dispatch_input(tab_id, event);
        self.pump_events();
        true
    }

    pub fn respond_dialog(&mut self, tab_id: FyreTabId, request_id: u64, response: FyreDialogResponse) -> bool {
        if let Some(session) = self.tabs.get_mut(&tab_id) {
            session.navigation.dequeue_dialog(request_id);
        }
        let ok = self.host.respond_dialog(request_id, response);
        self.pump_events();
        ok
    }

    // ---- Environment Synchronization (`SPEC.md` §2.3) ----

    pub fn set_client_profile(&mut self, profile: FyreClientProfile) {
        let reduced = profile.reduced_motion;
        let prefs = FyreUserPreferences {
            color_scheme: profile.color_scheme,
            reduced_motion: reduced,
            high_contrast: profile.contrast == fyre_bridge::FyreContrast::Increased,
        };
        for session in self.tabs.values_mut() {
            session.reduced_motion = reduced;
        }
        self.host.sync_client_profile(profile);
        self.host.set_preferences(prefs);
        self.pump_events();
    }

    pub fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        self.host.set_viewport(tab_id, metrics);
        self.host.notify_layout_updated(tab_id);
    }

    pub fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        self.host.set_css_env(tab_id, env);
    }

    pub fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        self.host.set_visibility(tab_id, visible);
    }

    /// Updates OS network reachability and honors PWA `auto_reload_on_reconnect` (`SPEC.md` §9.4):
    /// retries disconnected/error tabs on reconnect while NEVER disrupting healthy offline-connected PWA tabs.
    pub fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        let reconnected = self.reachability.update(state.clone());
        self.host.set_network_reachability(state);
        if reconnected && self.reachability.auto_reload_on_reconnect() {
            let tabs_to_retry: Vec<(FyreTabId, Option<String>)> = self
                .tabs
                .iter()
                .filter(|(_, s)| {
                    matches!(
                        s.connection_state,
                        FyreConnectionState::Disconnected { .. } | FyreConnectionState::Error { .. }
                    )
                })
                .map(|(&id, s)| (id, s.last_failed_url.clone()))
                .collect();
            for (tab_id, failed_url) in tabs_to_retry {
                if let Some(url) = failed_url {
                    self.navigate(tab_id, &url);
                } else {
                    self.reload(tab_id);
                }
            }
        }
    }

    /// Handles OS memory pressure (`SPEC.md` §4.4): trims modifier LRU, image cache,
    /// frozen back-stack snapshots, shrinks node stores, and notifies host.
    pub fn handle_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        self.registry.modifier_engine().clear_cache();
        self.image_loader.clear_cache();
        for session in self.tabs.values_mut() {
            session.navigation.clear_frozen_snapshots();
            session.store.shrink_if_needed();
        }
        self.host.notify_memory_pressure(level);
    }

    /// Flushes Tier-2 lifecycle disk cache and host storage (`SPEC.md` §4.4).
    pub fn flush_storage(&mut self) {
        self.host.flush_storage();
    }

    // ---- Debug-Only DevTools Lifecycle (`SPEC.md` §11.3–§11.4) ----

    #[cfg(debug_assertions)]
    pub fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, FyreDiagnostic> {
        let host_info = self.host.start_devtools(options).unwrap_or_default();
        let manifest_json = self
            .boot_manifest
            .as_ref()
            .and_then(LocalVmlMockHost::dialect_manifest_to_json)
            .unwrap_or_else(|| "{}".to_owned());
        let server = crate::devtools::FyreDevToolsServer::start(
            options,
            host_info,
            manifest_json,
            Some(self.registry.capability_registry().clone()),
            Some(Arc::clone(&self.registry)),
        )?;
        let info = server.info().clone();
        self.devtools_server = Some(server);
        Ok(info)
    }

    #[cfg(debug_assertions)]
    pub fn stop_devtools(&mut self) {
        if let Some(mut srv) = self.devtools_server.take() {
            srv.stop();
        }
        self.host.stop_devtools();
    }

    #[cfg(debug_assertions)]
    #[must_use]
    pub fn devtools_server(&self) -> Option<&crate::devtools::FyreDevToolsServer> {
        self.devtools_server.as_ref()
    }

    // ---- Host Event Pump ----

    /// Drains all pending events from the host channel, updating tab stores, navigation stacks,
    /// dialog queues, font registry, diagnostics, and automatic resync on `FYRE-BRIDGE-001`.
    pub fn pump_events(&mut self) -> usize {
        let mut drained = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            drained.push(ev);
        }
        let count = drained.len();
        let mut resync_tabs: Vec<FyreTabId> = Vec::new();
        let mut font_events: Vec<FyreFontFacePayload> = Vec::new();

        for ev in drained {
            match ev {
                FyreHostEvent::Commit(commit) => {
                    let tab_id = commit.tab_id;
                    for d in &commit.diagnostics {
                        self.record_diagnostic(d.clone());
                    }
                    let commit_diags = if let Some(session) = self.tabs.get_mut(&tab_id) {
                        let report = session.apply_commit(&commit);
                        if report.resync_required {
                            session.store.reset_sequence_for_resync();
                            resync_tabs.push(tab_id);
                        }
                        report.diagnostics
                    } else {
                        Vec::new()
                    };
                    for d in commit_diags {
                        self.record_diagnostic(d);
                    }
                }
                FyreHostEvent::Navigation(nav) => {
                    let tab_id = match &nav {
                        FyreNavigationEvent::Started { tab_id, .. }
                        | FyreNavigationEvent::Committed { tab_id, .. } => *tab_id,
                        FyreNavigationEvent::Failed(f) => f.tab_id,
                    };
                    if let Some(session) = self.tabs.get_mut(&tab_id) {
                        let has_body = session.has_rendered_body();
                        let outgoing_snap = match &nav {
                            FyreNavigationEvent::Committed { .. } if has_body => {
                                let prev_url =
                                    session.navigation.current_url().unwrap_or("").to_owned();
                                let prev_title = session
                                    .navigation
                                    .current_entry()
                                    .and_then(|e| e.title.clone());
                                session.store.capture_snapshot(prev_url, prev_title)
                            }
                            _ => None,
                        };
                        if let FyreNavigationEvent::Failed(ref fail) = nav {
                            session.last_failed_url = Some(fail.url.clone());
                            session.lifecycle_context = OfflineLifecycleContext {
                                error_message: Some(fail.message.clone()),
                                status_code: fail.status_code.map(|c| c.to_string()),
                                failed_url: Some(fail.url.clone()),
                            };
                        } else if matches!(nav, FyreNavigationEvent::Committed { .. }) {
                            session.last_failed_url = None;
                            session.active_lifecycle = None;
                            session.connection_state = FyreConnectionState::Connected;
                        }
                        session
                            .navigation
                            .apply_navigation_event(&nav, outgoing_snap, has_body);
                        for d in session.navigation.drain_diagnostics() {
                            self.record_diagnostic(d);
                        }
                    }
                }
                FyreHostEvent::DialogRequested(req) => {
                    if let Some(session) = self.tabs.get_mut(&req.tab_id) {
                        session.navigation.enqueue_dialog(req);
                    }
                }
                FyreHostEvent::ConnectionChanged { tab_id, state } => {
                    if let Some(session) = self.tabs.get_mut(&tab_id) {
                        if let FyreConnectionState::Error { status_code, message, failed_url } =
                            &state
                        {
                            session.lifecycle_context = OfflineLifecycleContext {
                                error_message: Some(message.clone()),
                                status_code: status_code.map(|c| c.to_string()),
                                failed_url: failed_url.clone(),
                            };
                            if let Some(u) = failed_url {
                                session.last_failed_url = Some(u.clone());
                            }
                        } else if let FyreConnectionState::Disconnected { reason } = &state {
                            session.lifecycle_context.error_message = reason.clone();
                        }
                        session.connection_state = state;
                    }
                }
                FyreHostEvent::LifecycleTemplateChanged { tab_id, active } => {
                    if let Some(session) = self.tabs.get_mut(&tab_id) {
                        session.active_lifecycle = active;
                    }
                }
                FyreHostEvent::Console(msg) => {
                    self.record_diagnostic(msg.to_diagnostic());
                }
                FyreHostEvent::FontFace(ff) => {
                    font_events.push(ff);
                }
                FyreHostEvent::Diagnostic { diagnostic, .. } => {
                    self.record_diagnostic(diagnostic);
                }
            }
        }

        // Drain any Tier-2 lifecycle disk cache diagnostics (`FYRE-LIFECYCLE-001`)
        if let Some(store) = self.host.lifecycle_templates_mut() {
            for d in store.drain_diagnostics() {
                self.record_diagnostic(d);
            }
        }

        for ff in font_events {
            if let Err(diag) = self.font_registry.load_font_face(&ff, None) {
                self.record_diagnostic(diag);
            }
        }

        for tab_id in resync_tabs {
            self.host.request_resync(tab_id);
        }

        #[cfg(debug_assertions)]
        if let Some(ref srv) = self.devtools_server
            && let Some(first_tab) = self.tabs.values().next()
        {
            let tree_json = first_tab
                .store
                .root_id()
                .and_then(|rid| first_tab.store.export_subtree(rid))
                .map_or_else(|| "{}".to_owned(), |n| n.to_json_value().to_json_string());
            srv.update_snapshot(
                tree_json,
                self.diagnostics_entries(),
                Some(Arc::clone(&first_tab.geometry)),
            );
        }

        count
    }

    /// Convenience helper for loading a VML fragment/document with explicit presentation hint.
    pub fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        let ok = self.host.load_vml_with_hint(tab_id, url, vml, hint);
        self.pump_events();
        ok
    }

    /// Convenience helper to present a synthetic dialog in tests/showcase on a `LocalVmlMockHost`.
    pub fn active_dialog(&self, tab_id: FyreTabId) -> Option<&FyreDialogRequest> {
        self.tabs.get(&tab_id).and_then(|s| s.navigation.active_dialog())
    }
}

/// Helper building a standard `adw::AlertDialog` from a [`FyreDialogRequest`] (`SPEC.md` §9.2).
#[must_use]
pub fn build_gtk_alert_dialog(req: &FyreDialogRequest) -> (libadwaita::AlertDialog, Option<gtk4::Entry>) {
    use libadwaita::prelude::*;
    match &req.kind {
        FyreDialogKind::Alert(msg) => {
            let dlg = libadwaita::AlertDialog::new(Some("Alert"), Some(msg));
            dlg.add_response("ok", "OK");
            dlg.set_default_response(Some("ok"));
            dlg.set_close_response("ok");
            (dlg, None)
        }
        FyreDialogKind::Confirm(msg) => {
            let dlg = libadwaita::AlertDialog::new(Some("Confirm"), Some(msg));
            dlg.add_response("cancel", "Cancel");
            dlg.add_response("ok", "Confirm");
            dlg.set_response_appearance("ok", libadwaita::ResponseAppearance::Suggested);
            dlg.set_default_response(Some("ok"));
            dlg.set_close_response("cancel");
            (dlg, None)
        }
        FyreDialogKind::Prompt { message, default_text } => {
            let dlg = libadwaita::AlertDialog::new(Some("Prompt"), Some(message));
            let entry = gtk4::Entry::new();
            entry.set_text(default_text);
            dlg.set_extra_child(Some(&entry));
            dlg.add_response("cancel", "Cancel");
            dlg.add_response("ok", "Submit");
            dlg.set_response_appearance("ok", libadwaita::ResponseAppearance::Suggested);
            dlg.set_default_response(Some("ok"));
            dlg.set_close_response("cancel");
            (dlg, Some(entry))
        }
    }
}

/// Live GTK 4 + Libadwaita host widget rendering `<head>` lifecycle templates
/// (`session.active_lifecycle`, distinguishing `Overlay` vs `Replace`) and non-blocking
/// `NavigationErrorBanner` (`session.navigation.error_banner()`) (`SPEC.md` §9.4).
pub struct FyreLifecycleOverlayHost {
    overlay_container: gtk4::Box,
    surface_frame: gtk4::Box,
    tier_badge: gtk4::Label,
    error_banner: libadwaita::Banner,
    reconciler: crate::reconciler::FyreGtkReconciler,
    template_store: FyreNodeStore,
    next_seq: u64,
    last_sig: Option<String>,
}

impl FyreLifecycleOverlayHost {
    #[must_use]
    pub fn new(registry: Arc<FyreElementRegistry>, image_loader: Arc<FyreImageLoader>) -> Self {
        use gtk4::prelude::*;

        let overlay_container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay_container.set_hexpand(true);
        overlay_container.set_vexpand(true);
        overlay_container.set_visible(false);

        let surface_frame = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
        surface_frame.set_halign(gtk4::Align::Center);
        surface_frame.set_valign(gtk4::Align::Center);

        let tier_badge = gtk4::Label::new(None);
        tier_badge.add_css_class("fyre-badge");
        tier_badge.set_halign(gtk4::Align::Center);

        let reconciler = crate::reconciler::FyreGtkReconciler::new(registry, image_loader);
        surface_frame.append(&tier_badge);
        surface_frame.append(reconciler.root_widget());
        overlay_container.append(&surface_frame);

        let error_banner = libadwaita::Banner::new("");
        error_banner.set_button_label(Some("Retry"));
        error_banner.set_revealed(false);

        Self {
            overlay_container,
            surface_frame,
            tier_badge,
            error_banner,
            reconciler,
            template_store: FyreNodeStore::new(),
            next_seq: 1,
            last_sig: None,
        }
    }

    #[must_use]
    pub fn overlay_widget(&self) -> &gtk4::Box {
        &self.overlay_container
    }

    #[must_use]
    pub fn banner_widget(&self) -> &libadwaita::Banner {
        &self.error_banner
    }

    #[must_use]
    pub fn reconciler(&self) -> &crate::reconciler::FyreGtkReconciler {
        &self.reconciler
    }

    pub fn reconciler_mut(&mut self) -> &mut crate::reconciler::FyreGtkReconciler {
        &mut self.reconciler
    }

    #[must_use]
    pub fn is_overlay_visible(&self) -> bool {
        use gtk4::prelude::*;
        self.overlay_container.is_visible()
    }

    /// Synchronizes both the `<head>` lifecycle overlay (`Overlay` vs `Replace`) and the
    /// navigation error banner with `session`.
    pub fn sync(&mut self, session: &FyreTabSession) {
        use gtk4::prelude::*;

        if let Some((tpl, tier)) = &session.active_lifecycle {
            let presentation = session
                .effective_lifecycle_presentation()
                .unwrap_or(FyreLifecyclePresentation::Overlay);
            let sig = format!(
                "{:?}:{:?}:{:?}:{:?}:{:?}:{:?}",
                tpl.kind,
                tier,
                presentation,
                session.lifecycle_context.error_message,
                session.lifecycle_context.status_code,
                session.lifecycle_context.failed_url
            );

            self.error_banner.set_revealed(false);

            if self.last_sig.as_deref() != Some(sig.as_str()) {
                let tier_text = match tier {
                    FyreLifecycleTemplateTier::LiveHead => "Tier 1 · Live <head> Template",
                    FyreLifecycleTemplateTier::PersistedHead => "Tier 2 · Cached Origin Template",
                    FyreLifecycleTemplateTier::AppBundled => "Tier 3 · App-Bundled Template",
                    FyreLifecycleTemplateTier::BuiltIn => "Tier 4 · Built-In Fallback",
                };
                self.tier_badge.set_text(tier_text);

                // Configure Overlay (floating card + scrim) vs Replace (full-screen cover)
                match presentation {
                    FyreLifecyclePresentation::Overlay | FyreLifecyclePresentation::Automatic => {
                        self.overlay_container.remove_css_class("fyre-lifecycle-replace");
                        self.overlay_container.add_css_class("fyre-lifecycle-scrim");
                        self.surface_frame.add_css_class("fyre-lifecycle-card");
                        self.surface_frame.set_halign(gtk4::Align::Center);
                        self.surface_frame.set_valign(gtk4::Align::Center);
                        self.surface_frame.set_hexpand(false);
                        self.surface_frame.set_vexpand(false);
                        self.surface_frame.set_size_request(460, -1);
                    }
                    FyreLifecyclePresentation::Replace => {
                        self.overlay_container.remove_css_class("fyre-lifecycle-scrim");
                        self.overlay_container.add_css_class("fyre-lifecycle-replace");
                        self.surface_frame.remove_css_class("fyre-lifecycle-card");
                        self.surface_frame.set_halign(gtk4::Align::Fill);
                        self.surface_frame.set_valign(gtk4::Align::Fill);
                        self.surface_frame.set_hexpand(true);
                        self.surface_frame.set_vexpand(true);
                        self.surface_frame.set_size_request(-1, -1);
                    }
                }

                let seq = self.next_seq;
                self.next_seq = self.next_seq.saturating_add(1).max(1);
                let commit = RenderCommit {
                    tab_id: session.tab_id,
                    sequence: seq,
                    timestamp_ns: 0,
                    style_table: Vec::new(),
                    ops: vec![fyre_bridge::RenderOp::ResetDocument { root: tpl.root.clone() }],
                    diagnostics: Vec::new(),
                };
                self.template_store.reset_sequence_for_resync();
                let _ = self.template_store.apply_commit(&commit);
                self.reconciler.reconcile(
                    &self.template_store,
                    &[],
                    session.reduced_motion,
                    Some(&session.lifecycle_context),
                    None,
                );
                self.last_sig = Some(sig);
            }
            self.overlay_container.set_visible(true);
        } else {
            self.overlay_container.set_visible(false);
            self.last_sig = None;
            if let Some(banner) = session.navigation.error_banner() {
                let code_prefix = banner
                    .status_code
                    .map(|c| format!("HTTP {c} — "))
                    .unwrap_or_default();
                self.error_banner
                    .set_title(&format!("{code_prefix}{}", banner.message));
                self.error_banner.set_revealed(true);
            } else {
                self.error_banner.set_revealed(false);
            }
        }
    }
}
