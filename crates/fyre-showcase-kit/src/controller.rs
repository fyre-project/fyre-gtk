//! End-to-end `ShowcaseController` driving all 16 canonical routes through `crane-mock`
//! and [`FyreEngine`], supporting interactive controls, 3-tab Source Inspector inspection,
//! and headless zero-diagnostic verification (`--check`).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use fyre_bridge::{
    FyreClientProfile, FyreColorScheme, FyreCssEnv, FyreDiagnostic, FyreDiagnosticSeverity,
    FyreDialogKind, FyreDialogResponse, FyreHost, FyreInputEvent, FyreNodeId, FyrePresentationHint,
    FyreRouteResponse, FyreTabId, FyreViewportMetrics, LocalVmlMockHost, RenderOp,
    VSS_GENERIC_MEDIA_TYPE,
};
use fyre_gtk::{
    FYRE_DIALECT, FetchedResource, FyreEngine, FyreFontResourceFetcher, FyreGtkReconciler,
    FyreImageResourceFetcher, GtkReconcilerEvent, VSS_MEDIA_TYPE, gtk_profile_gnome_wayland_dark,
    gtk_profile_gnome_wayland_light, gtk_profile_macos_quartz, gtk_profile_mobile_linux_phosh,
};

use crate::fixtures;
use crate::inspector::InspectorTab;
use crate::routes::{SHOWCASE_ROUTES, ShowcaseRoute};
use crate::vss_fixtures::{GTK_VSS, TOKENS_VSS};

/// Summary returned by [`ShowcaseController::run_16_route_check`].
#[derive(Debug, Clone)]
pub struct RouteCheckResult {
    pub path: String,
    pub node_count: usize,
    pub diagnostic_count: usize,
    pub unexpected_diagnostics: Vec<FyreDiagnostic>,
}

/// Interactive showcase controller coordinating `FyreEngine<LocalVmlMockHost>`, all 16 routes,
/// dynamic RFC 9110 `Accept` presets, live source snapshots, and the 3-tab Source Inspector.
pub struct ShowcaseController {
    engine: FyreEngine<LocalVmlMockHost>,
    tab_id: FyreTabId,
    active_route: String,
    active_vml_source: String,
    inspector_open: bool,
    inspector_tab: InspectorTab,
    counter: Arc<AtomicI64>,
    button_clicks: Arc<AtomicU32>,
    last_bench_us: Arc<AtomicU64>,
    pending_async_images: Vec<FyreNodeId>,
    last_toast: Option<String>,
}

impl ShowcaseController {
    /// Boots a full 16-route showcase engine backed by `crane-mock`.
    #[must_use]
    pub fn new(initial_profile: FyreClientProfile) -> Self {
        let mut host = LocalVmlMockHost::new(initial_profile);

        // Register real VSS 1.0 stylesheets (`/styles/tokens.vss` + `/styles/gtk.vss`)
        host.register_stylesheet("/styles/tokens.vss", VSS_GENERIC_MEDIA_TYPE, TOKENS_VSS);
        host.register_stylesheet("/styles/gtk.vss", VSS_MEDIA_TYPE, GTK_VSS);

        let counter = Arc::new(AtomicI64::new(0));
        let button_clicks = Arc::new(AtomicU32::new(0));
        let last_bench_us = Arc::new(AtomicU64::new(0));

        // 01. /counter (dynamic so it reflects latest count on reload)
        {
            let ctr = Arc::clone(&counter);
            host.register_route("/counter", move |_, _| {
                FyreRouteResponse::vml(fixtures::route_counter(ctr.load(Ordering::SeqCst)))
            });
        }
        // 02. /desktop-native (REAL dynamic RFC 9110 Accept negotiation!)
        host.register_route("/desktop-native", |profile, accept| {
            let hdr = if accept.is_empty() {
                profile.accept_header()
            } else {
                accept.to_owned()
            };
            FyreRouteResponse::vml(fixtures::route_desktop_native(profile, &hdr))
        });
        // 03..16 routes
        host.register_static_route("/vss", fixtures::route_vss());
        host.register_static_route("/typography", fixtures::route_typography());
        {
            let clicks = Arc::clone(&button_clicks);
            host.register_route("/buttons", move |_, _| {
                FyreRouteResponse::vml(fixtures::route_buttons(clicks.load(Ordering::SeqCst)))
            });
        }
        host.register_static_route("/forms", fixtures::route_forms());
        host.register_static_route("/indicators", fixtures::route_indicators());
        host.register_static_route("/layout", fixtures::route_layout());
        host.register_static_route("/collections", fixtures::route_collections());
        host.register_static_route("/graphics", fixtures::route_graphics());
        host.register_route("/animations", |profile, _| {
            FyreRouteResponse::vml(fixtures::route_animations(profile.reduced_motion))
        });
        host.register_static_route("/media", fixtures::route_media());
        host.register_static_route("/navigation", fixtures::route_navigation());
        host.register_static_route("/navigation/detail-1", fixtures::route_navigation_detail(1));
        host.register_static_route("/navigation/detail-2", fixtures::route_navigation_detail(2));
        host.register_static_route("/lifecycle", fixtures::route_lifecycle());
        host.mark_cached_route("/lifecycle", fixtures::route_lifecycle());
        host.mark_cached_route("/counter", fixtures::route_counter(0));
        host.register_static_route("/resiliency", fixtures::route_resiliency());
        {
            let bench_us = Arc::clone(&last_bench_us);
            host.register_route("/benchmark", move |_, _| {
                FyreRouteResponse::vml(fixtures::route_benchmark(u128::from(
                    bench_us.load(Ordering::SeqCst),
                )))
            });
        }

        let mut engine = FyreEngine::new(host);

        // Provide a valid minimal TrueType SFNT font fixture for `/typography`'s `<FontFace>` demo.
        struct ShowcaseFontFetcher;
        impl FyreFontResourceFetcher for ShowcaseFontFetcher {
            fn fetch_font_data(&self, url: &str, max_bytes: usize) -> Result<FetchedResource, String> {
                if url == "https://fonts.fyre.local/fyre-display.ttf" {
                    let sfnt = fixtures::demo_sfnt_font_bytes();
                    if sfnt.len() > max_bytes {
                        return Err("font exceeds max_bytes".to_owned());
                    }
                    Ok(FetchedResource {
                        data: sfnt,
                        mime_type: Some("font/ttf".to_owned()),
                        status_code: Some(200),
                        etag: Some("\"fyre-display-v1\"".to_owned()),
                    })
                } else {
                    Err(format!("unknown showcase font URL '{url}'"))
                }
            }
        }
        let font_cache_dir = std::env::temp_dir().join("fyre-gtk-showcase-fonts");
        engine.font_registry().set_cache_dir(Some(font_cache_dir));
        engine.font_registry().set_fontconfig_hook(Arc::new(|path, _family| {
            if path.is_file() {
                Ok(())
            } else {
                Err(format!("cached SFNT missing at {}", path.display()))
            }
        }));
        engine.font_registry().set_fetcher(Arc::new(ShowcaseFontFetcher));

        // Provide a real embedded RGBA PNG fetcher for `/media`'s `<AsyncImage>` demo.
        struct ShowcaseImageFetcher;
        impl FyreImageResourceFetcher for ShowcaseImageFetcher {
            fn fetch_image_data(&self, url: &str, max_bytes: usize) -> Result<FetchedResource, String> {
                if url == "https://cdn.fyre.local/demo-banner.png" {
                    let png = fixtures::demo_banner_png_bytes();
                    if png.len() > max_bytes {
                        return Err("image exceeds max_bytes".to_owned());
                    }
                    Ok(FetchedResource {
                        data: png,
                        mime_type: Some("image/png".to_owned()),
                        status_code: Some(200),
                        etag: Some("\"demo-banner-v1\"".to_owned()),
                    })
                } else {
                    Err(format!("unknown showcase image URL '{url}'"))
                }
            }
        }
        engine.image_loader().set_fetcher(Arc::new(ShowcaseImageFetcher));

        // Register a throwing custom view used strictly by `/resiliency` (`FYRE-VIEW-001`)
        let _ = engine.register_throwing_view(
            "ThrowingProbeView",
            None,
            Arc::new(|_, _| Err("Intentional Resiliency Lab fault (FYRE-VIEW-001)".to_owned())),
        );

        // Register a showcase custom native function (`fyre.ping`)
        let _ = engine.register_function(
            "fyre.ping",
            Arc::new(|_tab, _node, arg| Ok(format!("{{\"pong\":true,\"dialect\":\"{FYRE_DIALECT}\",\"echo\":{arg}}}"))),
        );

        let _ = engine.start();
        let tab_id = engine.open_tab(Some("https://showcase.fyre.local/counter"));

        let mut ctrl = Self {
            engine,
            tab_id,
            active_route: "/counter".to_owned(),
            active_vml_source: fixtures::route_counter(0),
            inspector_open: false,
            inspector_tab: InspectorTab::Vml,
            counter,
            button_clicks,
            last_bench_us,
            pending_async_images: Vec::new(),
            last_toast: None,
        };
        ctrl.refresh_source_snapshot();
        ctrl
    }

    #[must_use]
    pub fn last_bench_us(&self) -> u128 {
        u128::from(self.last_bench_us.load(Ordering::SeqCst))
    }

    pub fn take_toast(&mut self) -> Option<String> {
        self.last_toast.take()
    }

    /// Responds to an active FIFO dialog (`Alert`, `Confirm`, `Prompt`) and records user feedback.
    pub fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        let feedback = match &response {
            FyreDialogResponse::Accepted(Some(text)) => format!("Prompt submitted: \"{text}\""),
            FyreDialogResponse::Accepted(None) => "Dialog confirmed".to_owned(),
            FyreDialogResponse::Dismissed => "Dialog cancelled".to_owned(),
        };
        let ok = self.engine.respond_dialog(self.tab_id, request_id, response);
        if ok {
            self.last_toast = Some(feedback);
        }
        ok
    }

    /// Dismisses an active `Sheet` or `FullScreenCover` modal and syncs route state back.
    pub fn dismiss_modal(&mut self) -> bool {
        let ok = self.engine.go_back(self.tab_id);
        self.sync_active_route_from_nav();
        self.refresh_source_snapshot();
        ok
    }

    /// Updates live viewport metrics and `FyreClientProfile` dimensions/scale on window resize.
    pub fn update_viewport(&mut self, width: u32, height: u32, scale: f64) {
        let w = width.max(1);
        let h = height.max(1);
        let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        self.engine.set_viewport(
            self.tab_id,
            FyreViewportMetrics {
                width: f64::from(w),
                height: f64::from(h),
                scale_factor: s,
                refresh_rate_hz: 60.0,
            },
        );
        self.engine.set_css_env(self.tab_id, FyreCssEnv::default());
        let mut prof = self.engine.host().client_profile().clone();
        if prof.width != w || prof.height != h || (prof.scale - s).abs() > 1e-3 {
            prof.width = w;
            prof.height = h;
            prof.scale = s;
            self.engine.set_client_profile(prof);
            if self.active_route == "/desktop-native" {
                self.navigate_to_route("/desktop-native");
            }
        }
    }

    /// Synchronizes `FyreClientProfile` polarity with OS `adw::StyleManager::is_dark()`.
    pub fn sync_system_color_scheme(&mut self, dark: bool) {
        let desired = if dark { FyreColorScheme::Dark } else { FyreColorScheme::Light };
        let mut prof = self.engine.host().client_profile().clone();
        if prof.color_scheme != desired {
            prof.color_scheme = desired;
            prof.theme = Some(if dark {
                "adwaita-dark".to_owned()
            } else {
                "adwaita-light".to_owned()
            });
            self.engine.set_client_profile(prof);
            let route = self.active_route.clone();
            self.navigate_to_route(&route);
        }
    }

    #[must_use]
    pub const fn tab_id(&self) -> FyreTabId {
        self.tab_id
    }

    #[must_use]
    pub fn engine(&self) -> &FyreEngine<LocalVmlMockHost> {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut FyreEngine<LocalVmlMockHost> {
        &mut self.engine
    }

    #[must_use]
    pub fn active_route(&self) -> &str {
        &self.active_route
    }

    #[must_use]
    pub fn active_vml_source(&self) -> &str {
        &self.active_vml_source
    }

    #[must_use]
    pub const fn gtk_vss_source(&self) -> &'static str {
        GTK_VSS
    }

    #[must_use]
    pub const fn tokens_vss_source(&self) -> &'static str {
        TOKENS_VSS
    }

    #[must_use]
    pub const fn inspector_open(&self) -> bool {
        self.inspector_open
    }

    pub fn set_inspector_open(&mut self, open: bool) {
        self.inspector_open = open;
    }

    #[must_use]
    pub const fn inspector_tab(&self) -> InspectorTab {
        self.inspector_tab
    }

    pub fn set_inspector_tab(&mut self, tab: InspectorTab) {
        self.inspector_tab = tab;
    }

    #[must_use]
    pub fn active_inspector_source(&self) -> &str {
        match self.inspector_tab {
            InspectorTab::Vml => &self.active_vml_source,
            InspectorTab::GtkVss => GTK_VSS,
            InspectorTab::TokensVss => TOKENS_VSS,
        }
    }

    /// Copies the currently selected Source Inspector tab contents via `fyre.clipboard`.
    pub fn copy_active_source_to_clipboard(&self) -> Result<String, String> {
        let mut payload = String::from("{\"text\":");
        fyre_bridge::write_json_string(&mut payload, self.active_inspector_source());
        payload.push('}');
        self.engine
            .host()
            .invoke_capability("fyre.clipboard", "write", &payload)
    }

    /// Navigates the showcase tab to any canonical route path (e.g. `"/vss"`).
    pub fn navigate_to_route(&mut self, route_path: &str) {
        let norm = if route_path.starts_with('/') {
            route_path.to_owned()
        } else {
            format!("/{route_path}")
        };
        let url = format!("https://showcase.fyre.local{norm}");
        self.active_route.clone_from(&norm);
        self.engine.navigate(self.tab_id, &url);
        self.refresh_source_snapshot();
    }

    /// Processes queued widget events from a [`FyreGtkReconciler`] and executes live interactive demos.
    pub fn handle_reconciler_events(&mut self, events: Vec<GtkReconcilerEvent>) {
        self.handle_reconciler_events_with_reconciler(events, None);
    }

    /// Processes queued widget events, optionally passing the live [`FyreGtkReconciler`] so
    /// `/benchmark`'s 200-op burst accurately measures end-to-end GTK widget reconciliation time.
    pub fn handle_reconciler_events_with_reconciler(
        &mut self,
        events: Vec<GtkReconcilerEvent>,
        mut reconciler: Option<&mut FyreGtkReconciler>,
    ) {
        for ev in events {
            match ev {
                GtkReconcilerEvent::OfflineAction(act) => {
                    self.engine.trigger_offline_action(self.tab_id, &act);
                    self.sync_active_route_from_nav();
                    self.refresh_source_snapshot();
                }
                GtkReconcilerEvent::NavigateHref { url, presentation } => {
                    if let Some(pres) = presentation {
                        let hint = match pres.as_str() {
                            "sheet" => FyrePresentationHint::Sheet,
                            "fullScreenCover" => FyrePresentationHint::FullScreenCover,
                            "replace" => FyrePresentationHint::Replace,
                            _ => FyrePresentationHint::Push,
                        };
                        let body = match url.as_str() {
                            "/navigation/detail-1" => fixtures::route_navigation_detail(1),
                            "/navigation/detail-2" => fixtures::route_navigation_detail(2),
                            _ => fixtures::route_navigation(),
                        };
                        self.active_route = url.clone();
                        self.engine.load_vml_with_hint(
                            self.tab_id,
                            &format!("https://showcase.fyre.local{url}"),
                            &body,
                            hint,
                        );
                    } else {
                        self.navigate_to_route(&url);
                    }
                    self.refresh_source_snapshot();
                }
                GtkReconcilerEvent::AsyncImageReady(nid) => {
                    if let Some(ref mut rec) = reconciler {
                        rec.mark_async_image_ready(nid);
                    } else {
                        self.pending_async_images.push(nid);
                    }
                }
                GtkReconcilerEvent::Input(input) => {
                    self.handle_input_event(input, reconciler.as_deref_mut());
                }
            }
        }
    }

    fn handle_input_event(
        &mut self,
        event: FyreInputEvent,
        reconciler: Option<&mut FyreGtkReconciler>,
    ) {
        if let FyreInputEvent::Activate { node_id } = &event {
            let xml_id = self
                .engine
                .session(self.tab_id)
                .and_then(|s| s.store.node(*node_id))
                .and_then(|n| n.attr("id"))
                .map(str::to_owned);
            if let Some(id_str) = xml_id {
                self.handle_button_id(&id_str, reconciler);
            }
        }
        self.engine.dispatch_input(self.tab_id, event);
    }

    fn handle_button_id(&mut self, xml_id: &str, reconciler: Option<&mut FyreGtkReconciler>) {
        match xml_id {
            "btn-inc" | "btn-dec" | "btn-reset" => {
                let next = match xml_id {
                    "btn-inc" => self.counter.fetch_add(1, Ordering::SeqCst) + 1,
                    "btn-dec" => self.counter.fetch_sub(1, Ordering::SeqCst) - 1,
                    _ => {
                        self.counter.store(0, Ordering::SeqCst);
                        0
                    }
                };
                self.update_text_by_xml_id("counter-value", &format!("Count: {next}"));
            }
            "preset-gnome-dark" => {
                self.engine.set_client_profile(gtk_profile_gnome_wayland_dark());
                self.navigate_to_route("/desktop-native");
            }
            "preset-gnome-light" => {
                self.engine.set_client_profile(gtk_profile_gnome_wayland_light());
                self.navigate_to_route("/desktop-native");
            }
            "preset-phosh" => {
                self.engine.set_client_profile(gtk_profile_mobile_linux_phosh());
                self.navigate_to_route("/desktop-native");
            }
            "preset-macos" => {
                self.engine.set_client_profile(gtk_profile_macos_quartz());
                self.navigate_to_route("/desktop-native");
            }
            "btn-suggested" | "btn-destructive" | "btn-flat" | "btn-pill" => {
                let clicks = self.button_clicks.fetch_add(1, Ordering::SeqCst) + 1;
                self.update_text_by_xml_id(
                    "buttons-click-echo",
                    &format!("Total action activations: {clicks}"),
                );
            }
            "menu-copy" => {
                let _ = self.engine.host().invoke_capability(
                    "fyre.clipboard",
                    "write",
                    r#"{"text":"https://fyre.dev/spec"}"#,
                );
                let clicks = self.button_clicks.fetch_add(1, Ordering::SeqCst) + 1;
                self.update_text_by_xml_id(
                    "buttons-click-echo",
                    &format!("Copied https://fyre.dev/spec to clipboard (activations: {clicks})"),
                );
                self.last_toast = Some("Copied https://fyre.dev/spec to clipboard".to_owned());
            }
            "menu-share" => {
                let _ = self.engine.host().invoke_capability(
                    "fyre.share",
                    "share",
                    r#"{"title":"Fyre GTK Showcase","text":"Native GTK 4 + Libadwaita VML 2.0","url":"https://fyre.dev"}"#,
                );
                let clicks = self.button_clicks.fetch_add(1, Ordering::SeqCst) + 1;
                self.update_text_by_xml_id(
                    "buttons-click-echo",
                    &format!("Shared https://fyre.dev via fyre.share (activations: {clicks})"),
                );
                self.last_toast = Some("Shared https://fyre.dev".to_owned());
            }
            "btn-toggle-reduced-motion" => {
                let mut prof = self.engine.host().client_profile().clone();
                prof.reduced_motion = !prof.reduced_motion;
                self.engine.set_client_profile(prof);
                self.navigate_to_route("/animations");
            }
            "btn-nav-back" => {
                self.engine.go_back(self.tab_id);
                self.sync_active_route_from_nav();
                self.refresh_source_snapshot();
            }
            "btn-pop-root" => {
                self.engine.pop_to_root(self.tab_id);
                self.sync_active_route_from_nav();
                self.refresh_source_snapshot();
            }
            "btn-open-sheet" => {
                self.engine.load_vml_with_hint(
                    self.tab_id,
                    "https://showcase.fyre.local/navigation/sheet",
                    &fixtures::route_navigation_detail(1),
                    FyrePresentationHint::Sheet,
                );
            }
            "btn-open-cover" => {
                self.engine.load_vml_with_hint(
                    self.tab_id,
                    "https://showcase.fyre.local/navigation/cover",
                    &fixtures::route_navigation_detail(2),
                    FyrePresentationHint::FullScreenCover,
                );
            }
            "btn-dialog-alert" => {
                self.engine
                    .host_mut()
                    .request_dialog(self.tab_id, FyreDialogKind::Alert("Native AdwAlertDialog from crane-mock!".into()));
                self.engine.pump_events();
            }
            "btn-dialog-confirm" => {
                self.engine
                    .host_mut()
                    .request_dialog(self.tab_id, FyreDialogKind::Confirm("Confirm navigation action?".into()));
                self.engine.pump_events();
            }
            "btn-dialog-prompt" => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Prompt {
                        message: "Enter custom tag name:".into(),
                        default_text: "FyreCard".into(),
                    },
                );
                self.engine.pump_events();
            }
            "btn-sim-offline" => {
                let next = !self.engine.host().is_simulated_offline();
                self.engine.host_mut().set_simulated_offline(next);
                if next {
                    self.engine.navigate(self.tab_id, "https://showcase.fyre.local/uncached-offline");
                } else {
                    self.navigate_to_route("/lifecycle");
                }
            }
            "btn-sim-error" => {
                self.engine.host_mut().set_simulated_status("/lifecycle/err", Some(503));
                self.engine.navigate(self.tab_id, "https://showcase.fyre.local/lifecycle/err");
                self.engine.host_mut().set_simulated_status("/lifecycle/err", None);
            }
            "btn-open-cached" => {
                self.navigate_to_route("/counter");
            }
            "btn-run-burst" => {
                self.run_benchmark_burst_with_reconciler(reconciler);
            }
            _ => {}
        }
    }

    fn sync_active_route_from_nav(&mut self) {
        if let Some(url) = self
            .engine
            .session(self.tab_id)
            .and_then(|s| s.navigation.current_url())
            .map(str::to_owned)
        {
            let path = url
                .strip_prefix("https://showcase.fyre.local")
                .unwrap_or(&url);
            if path.starts_with('/') {
                self.active_route = path.to_owned();
            }
        }
    }

    fn update_text_by_xml_id(&mut self, xml_id: &str, new_text: &str) {
        let target_text_node = self.engine.session(self.tab_id).and_then(|s| {
            let elem_id = s.store.find_by_xml_id(xml_id)?;
            let elem = s.store.node(elem_id)?;
            elem.child_ids.first().copied().or(Some(elem_id))
        });
        if let Some(nid) = target_text_node {
            let _ = self.engine.host_mut().emit_ops(
                self.tab_id,
                vec![RenderOp::SetText { node_id: nid, text: new_text.to_owned() }],
            );
            self.engine.pump_events();
        }
    }

    /// Runs a 200-op incremental diff burst across the 20 `/benchmark` rows and returns elapsed µs.
    pub fn run_benchmark_burst(&mut self) -> u128 {
        self.run_benchmark_burst_with_reconciler(None)
    }

    /// Runs a 200-op incremental diff burst across the 20 `/benchmark` rows, optionally timing
    /// incremental GTK 4 widget reconciliation on every batch, and updates the live UI readout.
    pub fn run_benchmark_burst_with_reconciler(
        &mut self,
        mut reconciler: Option<&mut FyreGtkReconciler>,
    ) -> u128 {
        let targets: Vec<FyreNodeId> = (1..=20)
            .filter_map(|i| {
                self.engine
                    .session(self.tab_id)
                    .and_then(|s| s.store.find_by_xml_id(&format!("bench-row-{i}")))
            })
            .collect();
        if targets.is_empty() {
            return 0;
        }
        let include_gtk = reconciler.is_some();
        let start = Instant::now();
        for step in 0..10 {
            let ops: Vec<RenderOp> = targets
                .iter()
                .enumerate()
                .map(|(idx, &nid)| RenderOp::SetAttribute {
                    node_id: nid,
                    name: "subtitle".to_owned(),
                    value: format!("Burst op #{}", step * targets.len() + idx + 1),
                })
                .collect();
            let _ = self.engine.host_mut().emit_ops(self.tab_id, ops);
            self.engine.pump_events();
            if let Some(ref mut rec) = reconciler {
                self.reconcile_into(rec);
            }
        }
        let elapsed_us = start.elapsed().as_micros();
        #[allow(clippy::cast_possible_truncation)]
        self.last_bench_us.store(elapsed_us.min(u128::from(u64::MAX)) as u64, Ordering::SeqCst);

        // Update visible benchmark card subtitle and summary text in place!
        let label_suffix = if include_gtk {
            " (200 ops + incremental GTK reconcile)"
        } else {
            " (200 ops headless)"
        };
        if let Some(card_id) = self
            .engine
            .session(self.tab_id)
            .and_then(|s| s.store.find_by_xml_id("bench-card"))
        {
            let _ = self.engine.host_mut().emit_ops(
                self.tab_id,
                vec![RenderOp::SetAttribute {
                    node_id: card_id,
                    name: "subtitle".to_owned(),
                    value: format!("Last burst duration: {elapsed_us} µs{label_suffix}"),
                }],
            );
            self.engine.pump_events();
        }
        self.update_text_by_xml_id(
            "bench-summary",
            &format!("Last 200-op incremental burst: {elapsed_us} µs{label_suffix}"),
        );
        elapsed_us
    }

    fn refresh_source_snapshot(&mut self) {
        if let Some(snap) = self.engine.host().node_snapshot(self.tab_id)
            && let Ok(serialized) = fyre_bridge::LocalVmlParser::serialize(&snap)
        {
            self.active_vml_source = serialized;
        }
    }

    /// Sweeps all 16 canonical routes end-to-end (headless — works without a display server!)
    /// evaluating every node's tag lookup and VSS/inline modifiers through the real engine and
    /// asserting 0 unexpected `FYRE-*` warnings/errors on all 15 clean routes (`SPEC.md` §12.1 #9).
    pub fn run_16_route_check(&mut self) -> Vec<RouteCheckResult> {
        let mut results = Vec::with_capacity(SHOWCASE_ROUTES.len());
        for route in &SHOWCASE_ROUTES {
            self.engine.clear_diagnostics();
            self.navigate_to_route(route.path);

            // Evaluate every mounted node's tag lookup, SafeAttributes, and ModifierParser
            let (node_count, eval_diags) = self.evaluate_active_tree_headless();
            for d in eval_diags {
                self.engine.record_diagnostic(d);
            }
            let diags = self.engine.diagnostics_entries();
            let unexpected: Vec<FyreDiagnostic> = if route.expects_resiliency_diagnostics {
                Vec::new()
            } else {
                diags
                    .iter()
                    .filter(|d| d.severity >= FyreDiagnosticSeverity::Warning)
                    .cloned()
                    .collect()
            };
            results.push(RouteCheckResult {
                path: route.path.to_owned(),
                node_count,
                diagnostic_count: diags.len(),
                unexpected_diagnostics: unexpected,
            });
        }
        results
    }

    /// Reconciles the current showcase tab onto a live [`FyreGtkReconciler`] on the GTK main thread.
    pub fn reconcile_into(&mut self, reconciler: &mut FyreGtkReconciler) {
        for nid in self.pending_async_images.drain(..) {
            reconciler.mark_async_image_ready(nid);
        }
        let Some(session) = self.engine.session_mut(self.tab_id) else {
            return;
        };
        let scroll_cmds = session.take_scroll_commands();
        let reduced = session.reduced_motion;
        let lc_ctx = session.lifecycle_context.clone();
        let geom = Arc::clone(&session.geometry);
        reconciler.set_frozen_snapshot(session.navigation.is_frozen_snapshot_active());
        reconciler.reconcile_with_geometry_arc(
            &session.store,
            &scroll_cmds,
            reduced,
            Some(&lc_ctx),
            Some(&geom),
            Some(Arc::clone(&geom)),
        );
        for d in reconciler.drain_diagnostics() {
            self.engine.record_diagnostic(d);
        }
    }

    fn evaluate_active_tree_headless(&self) -> (usize, Vec<FyreDiagnostic>) {
        let Some(session) = self.engine.session(self.tab_id) else {
            return (0, Vec::new());
        };
        let store = &session.store;
        let Some(root_id) = store.root_id() else {
            return (0, Vec::new());
        };
        let mut stack = vec![root_id];
        let mut count = 0usize;
        let mut diags = Vec::new();
        while let Some(id) = stack.pop() {
            let Some(node) = store.node(id) else { continue };
            count += 1;
            if node.kind == fyre_bridge::FyreNodeKind::Element
                && !matches!(
                    node.tag.as_str(),
                    "vml" | "head" | "body" | "meta" | "link" | "style" | "script" | "title"
                )
            {
                match self.engine.registry().lookup(&node.tag) {
                    fyre_gtk::TagLookupResult::Registered(_) => {}
                    _ => diags.push(self.engine.registry().unknown_tag_diagnostic(node)),
                }
                let (_, mod_diags) = self
                    .engine
                    .registry()
                    .modifier_engine()
                    .resolve_node_style(
                        node.id,
                        &node.tag,
                        &node.attributes,
                        &node.resolved_styles,
                        node.inline_style(),
                    );
                diags.extend(mod_diags);
                let safe = fyre_gtk::SafeAttributes::new(&node.attributes, Some(node.id));
                if node.attr("spacing").is_some() {
                    let _ = safe.non_negative_i32("spacing", 8, &mut diags);
                }
                if node.attr("destination").is_some() {
                    let _ = safe.safe_url("destination", false, &mut diags);
                }
                if node.attr("href").is_some() {
                    let _ = safe.safe_url("href", false, &mut diags);
                }
            }
            for &cid in node.child_ids.iter().rev() {
                stack.push(cid);
            }
        }
        (count, diags)
    }

    #[must_use]
    pub const fn routes() -> &'static [ShowcaseRoute; 16] {
        &SHOWCASE_ROUTES
    }
}
