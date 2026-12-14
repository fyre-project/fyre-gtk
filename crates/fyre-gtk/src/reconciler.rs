//! Real Incremental, Iterative GTK 4 + Libadwaita `FyreNodeID -> gtk4::Widget` Reconciler
//! (`FyreGtkReconciler`).
//!
//! Guarantees:
//! - True in-place incremental widget reuse keyed by `FyreNodeId` across incremental commits
//!   (`!document_reset`), preserving widget identity, keyboard focus, text cursor position,
//!   selection, open popovers/dropdowns, and scroll offsets.
//! - 100% iterative subtree build & reconciliation (zero recursion, 2,000+ nesting depth safe).
//! - Event-driven wakeup callback (`set_event_callback`) — zero 60 Hz polling loops or global
//!   `EventControllerMotion` hover storms.
//! - Post-allocation geometry & scroll command synchronization (`compute_bounds()` captures real
//!   non-zero layout boxes once widgets are mapped/allocated).
//! - Clean `Drop` removing `gtk4::CssProvider` from the display and iteratively unparenting deep
//!   trees.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fyre_bridge::{
    DraftReconcileAction, FyreControlState, FyreDiagnostic, FyreInputEvent, FyreInteractionStates,
    FyreNodeId, FyreNodeKind, FyreRect, FyreScrollMetrics, FyreTextDraftState, GeometrySnapshot,
    UrlContext, diag_codes, next_commit_sequence, utf8_byte_offset_to_utf16,
    utf16_offset_to_utf8_byte,
};
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::a11y::{
    AriaMetadata, announce_aria_live, apply_aria_relations_only, apply_aria_to_widget,
};
use crate::attributes::SafeAttributes;
use crate::engine::OfflineLifecycleContext;
use crate::media::{AsyncImagePhase, FyreImageLoader};
use crate::modifiers::{GtkTextAlign, ResolvedGtkStyle};
use crate::registry::{FyreElementRegistry, TagLookupResult};
use crate::store::{FyreNode, FyreNodeStore, PendingScrollCommand};

/// Event emitted from live GTK 4 widget signal handlers back to the Fyre host/engine.
#[derive(Debug, Clone, PartialEq)]
pub enum GtkReconcilerEvent {
    Input(FyreInputEvent),
    OfflineAction(String),
    NavigateHref { url: String, presentation: Option<String> },
    /// Emitted when an off-UI-thread `<AsyncImage>` decode finishes and its node should refresh.
    AsyncImageReady(FyreNodeId),
}

static NEXT_RECONCILER_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static MAIN_THREAD_EMITTERS: RefCell<HashMap<u64, EventEmitter>> = RefCell::new(HashMap::new());
}

type EventCallbackSlot = Rc<RefCell<Option<Box<dyn Fn()>>>>;

#[derive(Clone)]
struct EventEmitter {
    queue: Rc<RefCell<Vec<GtkReconcilerEvent>>>,
    suppress: Rc<Cell<bool>>,
    notify_cb: EventCallbackSlot,
    notify_scheduled: Rc<Cell<bool>>,
    edit_revisions: Rc<RefCell<HashMap<FyreNodeId, u64>>>,
    text_drafts: Rc<RefCell<HashMap<FyreNodeId, FyreTextDraftState>>>,
}

impl EventEmitter {
    fn new(suppress: Rc<Cell<bool>>) -> Self {
        Self {
            queue: Rc::new(RefCell::new(Vec::new())),
            suppress,
            notify_cb: Rc::new(RefCell::new(None)),
            notify_scheduled: Rc::new(Cell::new(false)),
            edit_revisions: Rc::new(RefCell::new(HashMap::new())),
            text_drafts: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    fn emit(&self, ev: GtkReconcilerEvent) {
        if self.suppress.get() {
            return;
        }
        self.queue.borrow_mut().push(ev);
        self.schedule_notify();
    }

    /// Emits a strictly unidirectional `FyreInputEvent::EditControl` with a strictly monotonic
    /// per-node `edit_revision` (`SPEC.md` §4.2 & §4.4.5).
    fn emit_edit_control(&self, node_id: FyreNodeId, state: FyreControlState) {
        if self.suppress.get() {
            return;
        }
        let rev = {
            let mut map = self.edit_revisions.borrow_mut();
            let entry = map.entry(node_id).or_insert(0);
            *entry = next_commit_sequence(*entry);
            *entry
        };
        self.queue
            .borrow_mut()
            .push(GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
                node_id,
                state,
                edit_revision: rev,
            }));
        self.schedule_notify();
    }

    /// Records a local text draft edit + UTF-16 selection and emits `EditControl` with a
    /// strictly monotonic `edit_revision` (`SPEC.md` §4.4.5).
    fn emit_text_edit(
        &self,
        node_id: FyreNodeId,
        new_text: String,
        selection_start_utf16: Option<i32>,
        selection_end_utf16: Option<i32>,
    ) {
        if self.suppress.get() {
            return;
        }
        let rev = {
            let mut drafts = self.text_drafts.borrow_mut();
            let draft = drafts
                .entry(node_id)
                .or_insert_with(|| FyreTextDraftState::new(""));
            let r = draft.record_local_edit(
                new_text.clone(),
                selection_start_utf16,
                selection_end_utf16,
            );
            self.edit_revisions.borrow_mut().insert(node_id, r);
            r
        };
        self.queue
            .borrow_mut()
            .push(GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
                node_id,
                state: FyreControlState::Text {
                    value: new_text,
                    selection_start: selection_start_utf16,
                    selection_end: selection_end_utf16,
                },
                edit_revision: rev,
            }));
        self.schedule_notify();
    }

    fn emit_unconditional(&self, ev: GtkReconcilerEvent) {
        self.queue.borrow_mut().push(ev);
        self.schedule_notify();
    }

    fn schedule_notify(&self) {
        if self.notify_cb.borrow().is_none() || self.notify_scheduled.get() {
            return;
        }
        self.notify_scheduled.set(true);
        let cb_slot = Rc::clone(&self.notify_cb);
        let sched = Rc::clone(&self.notify_scheduled);
        glib::idle_add_local_once(move || {
            sched.set(false);
            if let Some(ref cb) = *cb_slot.borrow() {
                cb();
            }
        });
    }
}

/// Lightweight row snapshot stored in `gio::ListStore` for virtualized `gtk4::ListView`
/// (`<List>`, `<LazyVStack>`, and `<Table>`). Only visible rows are bound to GTK widgets.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VirtualRowData {
    node_id: FyreNodeId,
    key: String,
    title: String,
    subtitle: Option<String>,
    icon: Option<String>,
    cells: Vec<String>,
    is_table_row: bool,
}

#[derive(Clone, Debug)]
struct ShapeDrawSpec {
    kind: String,
    fill: gdk::RGBA,
    stroke: Option<(gdk::RGBA, f64)>,
    corner_radius: f64,
}

#[derive(Default)]
enum NodeDynamicState {
    #[default]
    None,
    Button {
        offline_action: Rc<RefCell<Option<String>>>,
    },
    NavigationLink {
        dest: Rc<RefCell<Option<String>>>,
        presentation: Rc<RefCell<Option<String>>>,
    },
    Link {
        valid_uri: Rc<RefCell<Option<String>>>,
        presentation: Rc<RefCell<Option<String>>>,
    },
    Toggle {
        switch: gtk4::Switch,
        label: Option<gtk4::Label>,
    },
    Slider {
        bounds: Rc<Cell<(f64, f64, f64)>>,
    },
    Stepper {
        bounds: Rc<Cell<(f64, f64, f64)>>,
    },
    Picker {
        options: Rc<RefCell<Vec<String>>>,
    },
    SearchBar {
        last_emitted: Rc<RefCell<String>>,
    },
    TabView {
        tab_keys: Rc<RefCell<Vec<String>>>,
        tab_titles: Vec<String>,
    },
    VirtualList {
        model: gio::ListStore,
        selection: gtk4::SingleSelection,
        row_keys: Rc<RefCell<Vec<String>>>,
        row_node_ids: Rc<RefCell<Vec<FyreNodeId>>>,
        last_rows: Vec<VirtualRowData>,
        last_subtree_sig: u64,
    },
    Shape {
        spec: Rc<RefCell<ShapeDrawSpec>>,
    },
    Toast {
        revealed: bool,
        last_title: String,
    },
    AsyncImage {
        phase_sig: String,
    },
    ActionRow {
        prefix_icon: Option<gtk4::Image>,
        prefix_icon_name: Option<String>,
        child_slots: Vec<(FyreNodeId, bool)>,
    },
    HeaderBar {
        title_widget: Option<gtk4::Widget>,
        child_slots: Vec<(FyreNodeId, String)>,
    },
    NavigationSplitView {
        sidebar_id: Option<FyreNodeId>,
        content_id: Option<FyreNodeId>,
    },
    Grid {
        columns: i32,
    },
    Table {
        header_box: gtk4::Box,
        model: gio::ListStore,
        selection: gtk4::SingleSelection,
        row_keys: Rc<RefCell<Vec<String>>>,
        row_node_ids: Rc<RefCell<Vec<FyreNodeId>>>,
        col_titles: Vec<String>,
        last_rows: Vec<VirtualRowData>,
        last_subtree_sig: u64,
    },
    FlowBox {
        wrappers: Vec<gtk4::FlowBoxChild>,
    },
}

struct MountedNode {
    widget: gtk4::Widget,
    kind: FyreNodeKind,
    tag: String,
    last_version: u64,
    last_style_version: u64,
    mounted_children: Vec<FyreNodeId>,
    applied_classes: Vec<String>,
    has_focus_ctrl: bool,
    has_motion_ctrl: bool,
    has_key_ctrl: bool,
    has_click_ctrl: bool,
    on_click_event: Rc<RefCell<Option<String>>>,
    on_hover_event: Rc<RefCell<Option<String>>>,
    dynamic: NodeDynamicState,
    header_labels: Vec<gtk4::Widget>,
    inner_box: Option<gtk4::Box>,
    spinner_requested: bool,
}

#[derive(Clone)]
struct DeferredGeometryEntry {
    node_id: FyreNodeId,
    widget: gtk4::Widget,
    text: String,
}

/// Live incremental GTK 4 + Libadwaita reconciler maintaining a persistent 1:1
/// `FyreNodeId -> gtk4::Widget` table, scoped `gtk4::CssProvider`, `adw::ToastOverlay`,
/// echo-guarded signals, post-allocation geometry sync, and queued widget events.
pub struct FyreGtkReconciler {
    reconciler_id: u64,
    root_container: gtk4::Box,
    toast_overlay: adw::ToastOverlay,
    content_box: gtk4::Box,
    base_css_provider: gtk4::CssProvider,
    node_css_providers: HashMap<FyreNodeId, gtk4::CssProvider>,
    css_parse_errors: Rc<RefCell<Vec<String>>>,
    nodes: HashMap<FyreNodeId, MountedNode>,
    paint_order: Vec<FyreNodeId>,
    node_css: BTreeMap<FyreNodeId, String>,
    alert_dialogs: HashMap<FyreNodeId, adw::AlertDialog>,
    modal_dialogs: HashMap<FyreNodeId, adw::Dialog>,
    last_announced: HashMap<FyreNodeId, String>,
    announce_count: usize,
    emitter: EventEmitter,
    suppress_signals: Rc<Cell<bool>>,
    external_uri_launcher_enabled: Rc<Cell<bool>>,
    is_frozen_snapshot: bool,
    last_document_generation: u64,
    last_store_version: u64,
    last_geometry_synced_version: u64,
    last_geometry_synced_gen: u64,
    last_root_id: Option<FyreNodeId>,
    last_focused_node: Option<FyreNodeId>,
    last_reduced_motion: bool,
    last_lifecycle_ctx: Option<OfflineLifecycleContext>,
    pending_async_images: HashSet<FyreNodeId>,
    post_layout_scheduled: Rc<Cell<bool>>,
    deferred_geometry: Rc<RefCell<Vec<DeferredGeometryEntry>>>,
    deferred_geometry_target: Rc<RefCell<Option<Arc<GeometrySnapshot>>>>,
    deferred_scroll_cmds: Rc<RefCell<Vec<PendingScrollCommand>>>,
    registry: Arc<FyreElementRegistry>,
    image_loader: Arc<FyreImageLoader>,
    diagnostics: Vec<FyreDiagnostic>,
}

impl FyreGtkReconciler {
    /// Creates a new [`FyreGtkReconciler`] attached to a fresh GTK 4 container, `adw::ToastOverlay`,
    /// and `gtk4::CssProvider`. Must be called on the GTK main thread after `gtk4::init()` / `adw::init()`.
    #[must_use]
    pub fn new(registry: Arc<FyreElementRegistry>, image_loader: Arc<FyreImageLoader>) -> Self {
        let root_container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root_container.set_hexpand(true);
        root_container.set_vexpand(true);
        root_container.add_css_class("fyre-root-container");

        let content_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content_box.set_hexpand(true);
        content_box.set_vexpand(true);

        let toast_overlay = adw::ToastOverlay::new();
        toast_overlay.set_hexpand(true);
        toast_overlay.set_vexpand(true);
        toast_overlay.set_child(Some(&content_box));
        root_container.append(&toast_overlay);

        let base_css_provider = gtk4::CssProvider::new();
        let css_parse_errors: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let errs = Rc::clone(&css_parse_errors);
            base_css_provider.connect_parsing_error(move |_, section, err| {
                errs.borrow_mut().push(format!(
                    "{}:{}: {}",
                    section.start_location().lines() + 1,
                    section.start_location().line_chars() + 1,
                    err.message()
                ));
            });
        }
        base_css_provider.load_from_string(BASE_FYRE_GTK_CSS);
        if let Some(display) = gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &base_css_provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        let suppress_signals = Rc::new(Cell::new(false));
        let emitter = EventEmitter::new(Rc::clone(&suppress_signals));
        let reconciler_id = NEXT_RECONCILER_ID.fetch_add(1, Ordering::Relaxed);
        MAIN_THREAD_EMITTERS.with(|map| {
            map.borrow_mut().insert(reconciler_id, emitter.clone());
        });

        let post_layout_scheduled = Rc::new(Cell::new(false));
        let deferred_geometry: Rc<RefCell<Vec<DeferredGeometryEntry>>> =
            Rc::new(RefCell::new(Vec::new()));
        let deferred_geometry_target: Rc<RefCell<Option<Arc<GeometrySnapshot>>>> =
            Rc::new(RefCell::new(None));
        let deferred_scroll_cmds: Rc<RefCell<Vec<PendingScrollCommand>>> =
            Rc::new(RefCell::new(Vec::new()));

        // Hook GTK 4's `GdkFrameClock::after-paint` once on realize so post-allocation
        // geometry & scroll commands run strictly AFTER GTK finishes `LAYOUT` + `PAINT`.
        {
            let pending = Rc::clone(&post_layout_scheduled);
            let entries_rc = Rc::clone(&deferred_geometry);
            let target_rc = Rc::clone(&deferred_geometry_target);
            let cmds_rc = Rc::clone(&deferred_scroll_cmds);
            root_container.connect_realize(move |root| {
                if let Some(clock) = root.frame_clock() {
                    let root_weak = root.downgrade();
                    let pending_c = Rc::clone(&pending);
                    let entries_c = Rc::clone(&entries_rc);
                    let target_c = Rc::clone(&target_rc);
                    let cmds_c = Rc::clone(&cmds_rc);
                    clock.connect_after_paint(move |_| {
                        if !pending_c.get() {
                            return;
                        }
                        let Some(root_w) = root_weak.upgrade() else {
                            return;
                        };
                        if root_w.height() <= 0 {
                            return;
                        }
                        pending_c.set(false);
                        flush_deferred_post_layout(&root_w, &entries_c, &target_c, &cmds_c);
                    });
                }
            });
        }

        Self {
            reconciler_id,
            root_container,
            toast_overlay,
            content_box,
            base_css_provider,
            node_css_providers: HashMap::new(),
            css_parse_errors,
            nodes: HashMap::new(),
            paint_order: Vec::new(),
            node_css: BTreeMap::new(),
            alert_dialogs: HashMap::new(),
            modal_dialogs: HashMap::new(),
            last_announced: HashMap::new(),
            announce_count: 0,
            emitter,
            suppress_signals,
            external_uri_launcher_enabled: Rc::new(Cell::new(true)),
            is_frozen_snapshot: false,
            last_document_generation: u64::MAX,
            last_store_version: u64::MAX,
            last_geometry_synced_version: u64::MAX,
            last_geometry_synced_gen: u64::MAX,
            last_root_id: None,
            last_focused_node: None,
            last_reduced_motion: false,
            last_lifecycle_ctx: None,
            pending_async_images: HashSet::new(),
            post_layout_scheduled,
            deferred_geometry,
            deferred_geometry_target,
            deferred_scroll_cmds,
            registry,
            image_loader,
            diagnostics: Vec::new(),
        }
    }

    #[must_use]
    pub fn root_widget(&self) -> &gtk4::Box {
        &self.root_container
    }

    #[must_use]
    pub fn toast_overlay(&self) -> &adw::ToastOverlay {
        &self.toast_overlay
    }

    /// Presents a transient native Libadwaita toast on this reconciler's `adw::ToastOverlay`.
    pub fn show_toast(&self, title: &str, timeout_secs: u32) {
        let toast = adw::Toast::new(title);
        toast.set_timeout(timeout_secs);
        self.toast_overlay.add_toast(toast);
    }

    /// Installs an event-driven wakeup callback invoked via coalesced `glib::idle_add_local_once`
    /// whenever a GTK widget signal or async image decode queues a [`GtkReconcilerEvent`].
    pub fn set_event_callback<F: Fn() + 'static>(&mut self, callback: F) {
        *self.emitter.notify_cb.borrow_mut() = Some(Box::new(callback));
    }

    /// Enables or disables launching external `http://`/`https://` URIs via `gtk4::UriLauncher`
    /// on `<Link>` activation (useful to disable in automated GUI tests so no browser opens).
    pub fn set_external_uri_launcher_enabled(&self, enabled: bool) {
        self.external_uri_launcher_enabled.set(enabled);
    }

    #[must_use]
    pub fn widget(&self, node_id: FyreNodeId) -> Option<&gtk4::Widget> {
        self.nodes.get(&node_id).map(|m| &m.widget)
    }

    #[must_use]
    pub fn widget_count(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn alert_dialog(&self, node_id: FyreNodeId) -> Option<&adw::AlertDialog> {
        self.alert_dialogs.get(&node_id)
    }

    #[must_use]
    pub fn modal_dialog(&self, node_id: FyreNodeId) -> Option<&adw::Dialog> {
        self.modal_dialogs.get(&node_id)
    }

    /// Number of active per-node scoped `gtk4::CssProvider`s attached to the display.
    #[must_use]
    pub fn scoped_css_provider_count(&self) -> usize {
        self.node_css_providers.len()
    }

    /// Returns any GTK 4 CSS parser warnings/errors captured by `gtk4::CssProvider`.
    #[must_use]
    pub fn css_parse_errors(&self) -> Vec<String> {
        self.css_parse_errors.borrow().clone()
    }

    /// Number of `gtk4::Accessible::announce()` live-region calls emitted so far.
    #[must_use]
    pub const fn live_announce_count(&self) -> usize {
        self.announce_count
    }

    /// Marks an `<AsyncImage>` node as dirty so the next `reconcile()` swaps it to its decoded phase.
    pub fn mark_async_image_ready(&mut self, node_id: FyreNodeId) {
        self.pending_async_images.insert(node_id);
    }

    pub fn set_frozen_snapshot(&mut self, frozen: bool) {
        self.is_frozen_snapshot = frozen;
    }

    pub fn drain_events(&mut self) -> Vec<GtkReconcilerEvent> {
        let mut raw = self.emitter.queue.borrow_mut();
        if self.is_frozen_snapshot {
            if !raw.is_empty() {
                self.diagnostics.push(FyreDiagnostic::warning(
                    diag_codes::EVT_SUPPRESSED,
                    "Suppressed GTK widget event originating from frozen navigation snapshot.",
                ));
                raw.clear();
            }
            return Vec::new();
        }
        std::mem::take(&mut *raw)
    }

    pub fn drain_diagnostics(&mut self) -> Vec<FyreDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Returns the combined native GTK 4 CSS string currently loaded in the `gtk4::CssProvider`.
    #[must_use]
    pub fn compiled_css(&self) -> String {
        let mut css = String::from(BASE_FYRE_GTK_CSS);
        for snippet in self.node_css.values() {
            css.push_str(snippet);
        }
        css
    }

    /// Incrementally reconciles [`FyreNodeStore`] onto live GTK 4 + Libadwaita widgets in place.
    ///
    /// - On `RenderOp::ResetDocument` (`store.document_generation()` changed), iteratively tears
    ///   down the prior tree and mounts the new document.
    /// - On incremental commits (`document_generation` unchanged), reuses existing `gtk4::Widget`
    ///   instances keyed by `FyreNodeId`, updating only dirty nodes and changed child lists.
    /// - Schedules post-allocation geometry and scroll synchronization via `glib::idle_add_local_once`.
    pub fn reconcile(
        &mut self,
        store: &FyreNodeStore,
        scroll_commands: &[PendingScrollCommand],
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
        geometry: Option<&GeometrySnapshot>,
    ) {
        self.reconcile_with_geometry_arc(
            store,
            scroll_commands,
            reduced_motion,
            lifecycle_ctx,
            geometry,
            None,
        );
    }

    /// Identical to [`Self::reconcile`], additionally accepting an `Arc<GeometrySnapshot>` so
    /// post-allocation `glib::idle_add_local_once` callbacks can publish real allocated bounds
    /// after GTK completes its measure/allocate pass.
    pub fn reconcile_with_geometry_arc(
        &mut self,
        store: &FyreNodeStore,
        scroll_commands: &[PendingScrollCommand],
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
        geometry: Option<&GeometrySnapshot>,
        geometry_arc: Option<Arc<GeometrySnapshot>>,
    ) {
        let doc_gen = store.document_generation();
        let store_ver = store.version();
        let root_id = store.root_id();
        let focused_id = store.focused_node_id();
        let owned_lc = lifecycle_ctx.cloned();
        let document_reset = doc_gen != self.last_document_generation || root_id != self.last_root_id;
        let lifecycle_changed = owned_lc != self.last_lifecycle_ctx;
        let reduced_motion_changed = reduced_motion != self.last_reduced_motion;
        let has_async_ready = !self.pending_async_images.is_empty();

        // Fast O(1) no-op path when nothing changed at all (NEVER rebuild geometry if already synced!)
        if !document_reset
            && store_ver == self.last_store_version
            && !lifecycle_changed
            && !reduced_motion_changed
            && !has_async_ready
            && scroll_commands.is_empty()
            && focused_id == self.last_focused_node
        {
            if let Some(geom) = geometry
                && (self.last_geometry_synced_version != store_ver
                    || self.last_geometry_synced_gen != doc_gen)
            {
                self.sync_geometry(store, geom);
                self.last_geometry_synced_version = store_ver;
                self.last_geometry_synced_gen = doc_gen;
            }
            return;
        }

        self.suppress_signals.set(true);

        if document_reset {
            self.teardown_all_iterative();
        }

        // Remove any nodes deleted from `store` during incremental updates
        if !document_reset {
            let stale_ids: Vec<FyreNodeId> = self
                .nodes
                .keys()
                .copied()
                .filter(|id| store.node(*id).is_none())
                .collect();
            for stale_id in stale_ids {
                self.cleanup_removed_node_state(stale_id);
            }
        }

        // Iterative post-order reconciliation from `root_id` (2,000+ depth stack-safe!)
        self.paint_order.clear();
        let mut reachable: HashSet<FyreNodeId> = HashSet::new();
        let mut any_aria_relation_dirty = document_reset;

        if let Some(rid) = root_id {
            let root_widget = self.reconcile_subtree_iterative(
                store,
                rid,
                reduced_motion,
                reduced_motion_changed,
                lifecycle_ctx,
                lifecycle_changed,
                &mut reachable,
                &mut any_aria_relation_dirty,
            );
            if let Some(rw) = root_widget {
                if self.content_box.first_child().as_ref() != Some(&rw) {
                    while let Some(child) = self.content_box.first_child() {
                        self.content_box.remove(&child);
                    }
                    detach_from_parent(&rw);
                    self.content_box.append(&rw);
                }
            } else {
                while let Some(child) = self.content_box.first_child() {
                    self.content_box.remove(&child);
                }
            }
        } else {
            while let Some(child) = self.content_box.first_child() {
                self.content_box.remove(&child);
            }
        }

        // Prune unreachable nodes (e.g., switched AsyncImage slot children)
        let unreachable_ids: Vec<FyreNodeId> = self
            .nodes
            .keys()
            .copied()
            .filter(|id| !reachable.contains(id))
            .collect();
        for uid in unreachable_ids {
            self.cleanup_removed_node_state(uid);
        }

        // Second pass for ARIA `labelled_by` / `described_by` relations (relations only — NO announce spam!)
        if any_aria_relation_dirty {
            self.apply_aria_relations(store);
        }

        // Programmatic focus (`RenderOp::SetFocus`) only when focus target actually changed
        if focused_id != self.last_focused_node {
            if let Some(fid) = focused_id
                && let Some(mounted) = self.nodes.get(&fid)
            {
                mounted.widget.grab_focus();
            }
            self.last_focused_node = focused_id;
        }

        // Immediate scroll & geometry sync (using O(N) bottom-up text map computed at most once)
        if !scroll_commands.is_empty() {
            self.apply_scroll_commands(scroll_commands, reduced_motion);
        }
        let precomputed_texts = if geometry.is_some() || geometry_arc.is_some() {
            Some(store.compute_all_text_contents(&self.paint_order))
        } else {
            None
        };
        if let Some(geom) = geometry {
            self.sync_geometry_with_texts(
                precomputed_texts.as_ref().expect("computed above"),
                geom,
            );
            self.last_geometry_synced_version = store_ver;
            self.last_geometry_synced_gen = doc_gen;
        }

        // Schedule post-allocation scroll & geometry sync after GTK finishes layout allocation!
        self.schedule_post_layout_sync(
            precomputed_texts.as_ref(),
            scroll_commands,
            geometry_arc,
        );

        self.last_document_generation = doc_gen;
        self.last_store_version = store_ver;
        self.last_root_id = root_id;
        self.last_reduced_motion = reduced_motion;
        self.last_lifecycle_ctx = owned_lc;
        self.pending_async_images.clear();

        self.suppress_signals.set(false);
    }

    fn cleanup_removed_node_state(&mut self, id: FyreNodeId) {
        if let Some(mounted) = self.nodes.remove(&id) {
            detach_mounted_children(&mounted);
            detach_from_parent(&mounted.widget);
        }
        self.remove_node_css_provider(id);
        self.node_css.remove(&id);
        self.alert_dialogs.remove(&id);
        if let Some(dlg) = self.modal_dialogs.remove(&id)
            && dlg.parent().is_some()
        {
            dlg.close();
        }
        self.last_announced.remove(&id);
        self.emitter.edit_revisions.borrow_mut().remove(&id);
        self.emitter.text_drafts.borrow_mut().remove(&id);
    }

    fn remove_node_css_provider(&mut self, id: FyreNodeId) {
        if let Some(prov) = self.node_css_providers.remove(&id)
            && gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            gtk4::style_context_remove_provider_for_display(&display, &prov);
        }
    }

    fn update_node_css_provider(&mut self, id: FyreNodeId, css_rule: &str) {
        if css_rule.is_empty() {
            self.remove_node_css_provider(id);
            return;
        }
        if let Some(existing) = self.node_css_providers.get(&id) {
            existing.load_from_string(css_rule);
            return;
        }
        let prov = gtk4::CssProvider::new();
        let errs = Rc::clone(&self.css_parse_errors);
        prov.connect_parsing_error(move |_, section, err| {
            errs.borrow_mut().push(format!(
                "{}:{}: {}",
                section.start_location().lines() + 1,
                section.start_location().line_chars() + 1,
                err.message()
            ));
        });
        prov.load_from_string(css_rule);
        if let Some(display) = gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &prov,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
            );
        }
        self.node_css_providers.insert(id, prov);
    }

    fn teardown_all_iterative(&mut self) {
        while let Some(child) = self.content_box.first_child() {
            self.content_box.remove(&child);
        }
        // Iteratively detach all mounted children from deepest to shallowest via proper GTK
        // container removal APIs (never raw `unparent()` on internal GTK children) so 2,000-depth
        // teardown never overflows the C call stack and emits zero Gtk-CRITICAL warnings.
        let ordered: Vec<FyreNodeId> = self.paint_order.drain(..).rev().collect();
        for id in ordered {
            if let Some(mounted) = self.nodes.remove(&id) {
                detach_mounted_children(&mounted);
            }
        }
        for (_, mounted) in self.nodes.drain() {
            detach_mounted_children(&mounted);
        }
        if gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            for (_, prov) in self.node_css_providers.drain() {
                gtk4::style_context_remove_provider_for_display(&display, &prov);
            }
        } else {
            self.node_css_providers.clear();
        }
        self.node_css.clear();
        self.alert_dialogs.clear();
        for (_, dlg) in self.modal_dialogs.drain() {
            if dlg.parent().is_some() {
                dlg.close();
            }
        }
        self.last_announced.clear();
        self.emitter.edit_revisions.borrow_mut().clear();
        self.emitter.text_drafts.borrow_mut().clear();
        self.last_geometry_synced_version = u64::MAX;
        self.last_geometry_synced_gen = u64::MAX;
    }

    /// 100% iterative two-phase DFS subtree reconciler (zero recursion; safe at 2,000+ depth).
    #[allow(clippy::too_many_arguments)]
    fn reconcile_subtree_iterative(
        &mut self,
        store: &FyreNodeStore,
        root_id: FyreNodeId,
        reduced_motion: bool,
        reduced_motion_changed: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
        lifecycle_changed: bool,
        reachable: &mut HashSet<FyreNodeId>,
        any_aria_relation_dirty: &mut bool,
    ) -> Option<gtk4::Widget> {
        enum Work {
            Enter(FyreNodeId),
            Finish(FyreNodeId, Vec<FyreNodeId>, Option<AsyncImagePhase>),
        }

        let mut stack = vec![Work::Enter(root_id)];
        while let Some(task) = stack.pop() {
            match task {
                Work::Enter(nid) => {
                    let Some(node) = store.node(nid) else { continue };
                    if is_invisible_head_node(node) {
                        continue;
                    }
                    if node.kind == FyreNodeKind::Text && node.text.trim().is_empty() {
                        continue;
                    }

                    self.paint_order.push(nid);
                    reachable.insert(nid);

                    // Determine which children should be reconciled for this node
                    let (children_to_visit, async_phase) =
                        self.select_children_for_node(store, node);
                    stack.push(Work::Finish(nid, children_to_visit.clone(), async_phase));
                    for cid in children_to_visit.into_iter().rev() {
                        stack.push(Work::Enter(cid));
                    }
                }
                Work::Finish(nid, planned_children, async_phase) => {
                    let Some(node) = store.node(nid) else { continue };
                    // Keep only children that actually produced a mounted widget
                    let mounted_child_ids: Vec<FyreNodeId> = planned_children
                        .into_iter()
                        .filter(|cid| self.nodes.contains_key(cid))
                        .collect();

                    let async_forced = self.pending_async_images.contains(&nid);
                    let existing_matches = self
                        .nodes
                        .get(&nid)
                        .is_some_and(|m| m.kind == node.kind && m.tag == node.tag);

                    if existing_matches {
                        let needs_update = {
                            let m = &self.nodes[&nid];
                            let virtual_changed = match &m.dynamic {
                                NodeDynamicState::VirtualList {
                                    last_subtree_sig, ..
                                }
                                | NodeDynamicState::Table {
                                    last_subtree_sig, ..
                                } => compute_virtual_subtree_sig(store, node) != *last_subtree_sig,
                                _ => false,
                            };
                            m.last_version != node.version
                                || m.last_style_version != node.style_version
                                || m.mounted_children != mounted_child_ids
                                || virtual_changed
                                || (lifecycle_changed && node.attr("context").is_some())
                                || (reduced_motion_changed && node.tag == "Spinner")
                                || async_forced
                                || async_phase.as_ref().is_some_and(|p| {
                                    if let NodeDynamicState::AsyncImage { ref phase_sig } = m.dynamic
                                    {
                                        *phase_sig != async_phase_signature(p)
                                    } else {
                                        true
                                    }
                                })
                        };

                        if needs_update {
                            self.update_node_in_place(
                                store,
                                node,
                                &mounted_child_ids,
                                async_phase,
                                reduced_motion,
                                lifecycle_ctx,
                            );
                            *any_aria_relation_dirty = true;
                        }
                    } else {
                        // Old mismatched widget (if any) must be cleaned up first
                        if let Some(old) = self.nodes.remove(&nid) {
                            detach_mounted_children(&old);
                            detach_from_parent(&old.widget);
                        }
                        self.create_node_mounted(
                            store,
                            node,
                            &mounted_child_ids,
                            async_phase,
                            reduced_motion,
                            lifecycle_ctx,
                        );
                        *any_aria_relation_dirty = true;
                    }
                }
            }
        }

        self.nodes.get(&root_id).map(|m| m.widget.clone())
    }

    fn select_children_for_node(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
    ) -> (Vec<FyreNodeId>, Option<AsyncImagePhase>) {
        if node.kind == FyreNodeKind::Text {
            return (Vec::new(), None);
        }
        if node.kind == FyreNodeKind::Fragment || matches!(node.tag.as_str(), "vml" | "body") {
            return (node.child_ids.clone(), None);
        }
        if self.registry.has_custom_builder(&node.tag) {
            return (node.child_ids.clone(), None);
        }
        match node.tag.as_str() {
            // Leaf text / control widgets AND virtualized `gtk4::ListView` containers
            // (`List`, `LazyVStack`, `Table`) do NOT eagerly mount all child rows as GTK widgets!
            "Text" | "Label" | "Heading" | "Title" | "Badge" | "Button" | "Link"
            | "NavigationLink" | "Banner" | "Toast" | "Toggle" | "SwitchRow" | "Checkbox"
            | "Slider" | "Stepper" | "Picker" | "TextField" | "SecureField" | "TextEditor"
            | "SearchBar" | "ColorPicker" | "DatePicker" | "ProgressView" | "Gauge"
            | "Spinner" | "Spacer" | "Divider" | "Dialog" | "Canvas" | "Rectangle"
            | "RoundedRectangle" | "Circle" | "Capsule" | "Image"
            | "List" | "LazyVStack" | "Table" => (Vec::new(), None),
            "AsyncImage" => {
                let src = node.attr("src").unwrap_or("");
                let mut diags = Vec::new();
                let phase = if self.emitter.notify_cb.borrow().is_some() {
                    let rec_id = self.reconciler_id;
                    let nid = node.id;
                    self.image_loader.load_phase_async(
                        src,
                        Some(nid),
                        &mut diags,
                        Some(Box::new(move || {
                            MAIN_THREAD_EMITTERS.with(|map| {
                                if let Some(emitter) = map.borrow().get(&rec_id).cloned() {
                                    emitter.emit_unconditional(GtkReconcilerEvent::AsyncImageReady(nid));
                                }
                            });
                        })),
                    )
                } else {
                    self.image_loader.load_phase(src, Some(node.id), &mut diags)
                };
                self.diagnostics.extend(diags);
                let slot_name = match &phase {
                    AsyncImagePhase::Empty => "phase.empty",
                    AsyncImagePhase::Success(_) => "phase.success",
                    AsyncImagePhase::Failure(_) => "phase.failure",
                };
                let slot_children = find_slot_child(store, node, slot_name)
                    .into_iter()
                    .collect();
                (slot_children, Some(phase))
            }
            _ => (node.child_ids.clone(), None),
        }
    }

    fn create_node_mounted(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        child_ids: &[FyreNodeId],
        async_phase: Option<AsyncImagePhase>,
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) {
        let child_widgets: Vec<gtk4::Widget> = child_ids
            .iter()
            .filter_map(|cid| self.nodes.get(cid).map(|m| m.widget.clone()))
            .collect();

        // 1. Text node
        if node.kind == FyreNodeKind::Text {
            let lbl = gtk4::Label::new(Some(&node.text));
            lbl.set_wrap(true);
            lbl.set_xalign(0.0);
            let w: gtk4::Widget = lbl.upcast();
            self.nodes.insert(
                node.id,
                MountedNode::new(w, node, Vec::new(), NodeDynamicState::None),
            );
            return;
        }

        // 2. Fragment / <vml> / <body>
        if node.kind == FyreNodeKind::Fragment || matches!(node.tag.as_str(), "vml" | "body") {
            let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            vbox.set_hexpand(true);
            reconcile_box_children(&vbox, &[], &child_widgets);
            let w: gtk4::Widget = vbox.upcast();
            let mut mounted = MountedNode::new(w.clone(), node, child_ids.to_vec(), NodeDynamicState::None);
            if node.tag == "body" {
                let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
                    node.id,
                    &node.tag,
                    &node.attributes,
                    &node.resolved_styles,
                    node.inline_style(),
                );
                self.diagnostics.extend(mod_diags);
                self.apply_common_widget_props(store, node, &mut mounted, &resolved_style, None);
            }
            self.nodes.insert(node.id, mounted);
            return;
        }

        // 3. Resolve VSS + inline modifiers
        let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
            node.id,
            &node.tag,
            &node.attributes,
            &node.resolved_styles,
            node.inline_style(),
        );
        self.diagnostics.extend(mod_diags);

        // 4. Case-sensitive tag lookup (`FYRE-TAG-001` / `FYRE-TAG-002`)
        let lookup = self.registry.lookup(&node.tag);
        let default_aria_role = match &lookup {
            TagLookupResult::Registered(spec) => Some(spec.default_aria_role.clone()),
            TagLookupResult::CasingMismatch { .. } | TagLookupResult::Unknown => {
                self.diagnostics.push(self.registry.unknown_tag_diagnostic(node));
                // Transparent fallback: do NOT apply unknown parent's modifiers (`SPEC.md` §5.4)
                let neutral = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                reconcile_box_children(&neutral, &[], &child_widgets);
                let w: gtk4::Widget = neutral.upcast();
                self.nodes.insert(
                    node.id,
                    MountedNode::new(w, node, child_ids.to_vec(), NodeDynamicState::None),
                );
                return;
            }
        };

        // 5. Fault-isolated custom view builder (`FYRE-VIEW-001`)
        if self.registry.has_custom_builder(&node.tag)
            && let Some(res) = self.registry.invoke_custom_builder(node, &child_widgets)
        {
            let widget = match res {
                Ok(w) => w,
                Err(diag) => {
                    self.diagnostics.push(diag);
                    gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast()
                }
            };
            let mut mounted =
                MountedNode::new(widget, node, child_ids.to_vec(), NodeDynamicState::None);
            self.apply_common_widget_props(
                store,
                node,
                &mut mounted,
                &resolved_style,
                default_aria_role.as_deref(),
            );
            self.nodes.insert(node.id, mounted);
            return;
        }

        // 6. Built-in GTK 4 + Libadwaita widget creation
        let mut mounted = self.create_builtin_mounted(
            store,
            node,
            child_ids,
            &child_widgets,
            &resolved_style,
            async_phase,
            reduced_motion,
            lifecycle_ctx,
        );
        self.apply_common_widget_props(
            store,
            node,
            &mut mounted,
            &resolved_style,
            default_aria_role.as_deref(),
        );
        self.nodes.insert(node.id, mounted);
    }

    fn update_node_in_place(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        child_ids: &[FyreNodeId],
        async_phase: Option<AsyncImagePhase>,
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) {
        let child_widgets: Vec<gtk4::Widget> = child_ids
            .iter()
            .filter_map(|cid| self.nodes.get(cid).map(|m| m.widget.clone()))
            .collect();

        // Remove temporarily so we can borrow `&mut self` freely without aliasing `self.nodes`
        let Some(mut mounted) = self.nodes.remove(&node.id) else {
            return;
        };

        // 1. Text node
        if node.kind == FyreNodeKind::Text {
            if let Some(lbl) = mounted.widget.downcast_ref::<gtk4::Label>()
                && lbl.text().as_str() != node.text
            {
                lbl.set_text(&node.text);
            }
            mounted.last_version = node.version;
            mounted.last_style_version = node.style_version;
            self.nodes.insert(node.id, mounted);
            return;
        }

        // 2. Fragment / <vml> / <body>
        if node.kind == FyreNodeKind::Fragment || matches!(node.tag.as_str(), "vml" | "body") {
            if let Some(vbox) = mounted.widget.downcast_ref::<gtk4::Box>()
                && mounted.mounted_children != child_ids
            {
                reconcile_box_children(vbox, &[], &child_widgets);
                mounted.mounted_children = child_ids.to_vec();
            }
            if node.tag == "body" && mounted.last_style_version != node.style_version {
                let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
                    node.id,
                    &node.tag,
                    &node.attributes,
                    &node.resolved_styles,
                    node.inline_style(),
                );
                self.diagnostics.extend(mod_diags);
                self.apply_common_widget_props(store, node, &mut mounted, &resolved_style, None);
            }
            mounted.last_version = node.version;
            mounted.last_style_version = node.style_version;
            self.nodes.insert(node.id, mounted);
            return;
        }

        let style_dirty = mounted.last_style_version != node.style_version;
        let lookup = self.registry.lookup(&node.tag);
        let default_aria_role = match &lookup {
            TagLookupResult::Registered(spec) => Some(spec.default_aria_role.clone()),
            TagLookupResult::CasingMismatch { .. } | TagLookupResult::Unknown => {
                if let Some(neutral) = mounted.widget.downcast_ref::<gtk4::Box>()
                    && mounted.mounted_children != child_ids
                {
                    reconcile_box_children(neutral, &[], &child_widgets);
                    mounted.mounted_children = child_ids.to_vec();
                }
                mounted.last_version = node.version;
                mounted.last_style_version = node.style_version;
                self.nodes.insert(node.id, mounted);
                return;
            }
        };

        // Custom builders must be re-invoked if their own node or child list changed
        if self.registry.has_custom_builder(&node.tag) {
            let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
                node.id,
                &node.tag,
                &node.attributes,
                &node.resolved_styles,
                node.inline_style(),
            );
            self.diagnostics.extend(mod_diags);
            if let Some(res) = self.registry.invoke_custom_builder(node, &child_widgets) {
                let new_w = match res {
                    Ok(w) => w,
                    Err(diag) => {
                        self.diagnostics.push(diag);
                        gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast()
                    }
                };
                detach_from_parent(&mounted.widget);
                mounted.widget = new_w;
                mounted.applied_classes.clear();
                mounted.has_focus_ctrl = false;
                mounted.has_motion_ctrl = false;
                mounted.has_key_ctrl = false;
                mounted.has_click_ctrl = false;
            }
            mounted.mounted_children = child_ids.to_vec();
            self.apply_common_widget_props(
                store,
                node,
                &mut mounted,
                &resolved_style,
                default_aria_role.as_deref(),
            );
            mounted.last_version = node.version;
            mounted.last_style_version = node.style_version;
            self.nodes.insert(node.id, mounted);
            return;
        }

        // Resolve style (only needed when style_dirty or shape/image/box props need it)
        let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
            node.id,
            &node.tag,
            &node.attributes,
            &node.resolved_styles,
            node.inline_style(),
        );
        self.diagnostics.extend(mod_diags);

        self.update_builtin_in_place(
            store,
            node,
            &mut mounted,
            child_ids,
            &child_widgets,
            &resolved_style,
            async_phase,
            reduced_motion,
            lifecycle_ctx,
        );

        if style_dirty || mounted.last_version != node.version {
            self.apply_common_widget_props(
                store,
                node,
                &mut mounted,
                &resolved_style,
                default_aria_role.as_deref(),
            );
        }

        mounted.last_version = node.version;
        mounted.last_style_version = node.style_version;
        self.nodes.insert(node.id, mounted);
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn create_builtin_mounted(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        child_ids: &[FyreNodeId],
        child_widgets: &[gtk4::Widget],
        style: &ResolvedGtkStyle,
        async_phase: Option<AsyncImagePhase>,
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) -> MountedNode {
        let safe = SafeAttributes::new(&node.attributes, Some(node.id));
        let mut attr_diags = Vec::new();
        let mut header_labels: Vec<gtk4::Widget> = Vec::new();
        let mut inner_box: Option<gtk4::Box> = None;
        let mut dynamic = NodeDynamicState::None;
        let mut spinner_requested = false;

        let widget: gtk4::Widget = match node.tag.as_str() {
            "VStack" | "Form" | "Section" => {
                let spacing = style
                    .spacing
                    .unwrap_or_else(|| safe.non_negative_i32("spacing", 8, &mut attr_diags));
                let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, spacing);
                if safe.presence_bool("homogeneous") {
                    vbox.set_homogeneous(true);
                }
                if node.tag == "Section"
                    && let Some(hdr) = node.attr("header")
                {
                    let lbl = gtk4::Label::new(Some(hdr));
                    lbl.add_css_class("heading");
                    lbl.set_xalign(0.0);
                    header_labels.push(lbl.upcast());
                }
                reconcile_box_children(&vbox, &header_labels, child_widgets);
                vbox.upcast()
            }
            "HStack" => {
                let spacing = style
                    .spacing
                    .unwrap_or_else(|| safe.non_negative_i32("spacing", 8, &mut attr_diags));
                let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, spacing);
                if safe.presence_bool("homogeneous") {
                    hbox.set_homogeneous(true);
                }
                reconcile_box_children(&hbox, &[], child_widgets);
                hbox.upcast()
            }
            "ZStack" => {
                let overlay = gtk4::Overlay::new();
                reconcile_overlay_children(&overlay, child_widgets);
                overlay.upcast()
            }
            "Grid" => {
                let grid = gtk4::Grid::new();
                let cols = safe.non_negative_i32("columns", 2, &mut attr_diags).max(1);
                let row_sp = safe.non_negative_i32("rowSpacing", 8, &mut attr_diags);
                let col_sp = safe.non_negative_i32("columnSpacing", 8, &mut attr_diags);
                grid.set_row_spacing(row_sp.unsigned_abs());
                grid.set_column_spacing(col_sp.unsigned_abs());
                if safe.presence_bool("homogeneous") {
                    grid.set_column_homogeneous(true);
                }
                for (cell_idx, cw) in child_widgets.iter().enumerate() {
                    detach_from_parent(cw);
                    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                    let idx = cell_idx as i32;
                    grid.attach(cw, idx % cols, idx / cols, 1, 1);
                }
                dynamic = NodeDynamicState::Grid { columns: cols };
                grid.upcast()
            }
            "FlowBox" => {
                let flow = gtk4::FlowBox::new();
                flow.set_selection_mode(gtk4::SelectionMode::None);
                flow.set_row_spacing(
                    safe.non_negative_i32("rowSpacing", 8, &mut attr_diags).unsigned_abs(),
                );
                flow.set_column_spacing(
                    safe.non_negative_i32("columnSpacing", 8, &mut attr_diags).unsigned_abs(),
                );
                if node.attr("maxChildrenPerLine").is_some() {
                    let max_c = safe.non_negative_i32("maxChildrenPerLine", 4, &mut attr_diags).max(1);
                    flow.set_max_children_per_line(max_c.unsigned_abs());
                }
                let mut wrappers = Vec::with_capacity(child_widgets.len());
                for cw in child_widgets {
                    detach_from_parent(cw);
                    let fbc = gtk4::FlowBoxChild::new();
                    fbc.set_child(Some(cw));
                    flow.insert(&fbc, -1);
                    wrappers.push(fbc);
                }
                dynamic = NodeDynamicState::FlowBox { wrappers };
                flow.upcast()
            }
            "Clamp" => {
                let clamp = adw::Clamp::new();
                let max_sz = style
                    .max_width
                    .unwrap_or_else(|| safe.non_negative_i32("maximumSize", 680, &mut attr_diags))
                    .max(120);
                clamp.set_maximum_size(max_sz);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                reconcile_box_children(&inner, &[], child_widgets);
                clamp.set_child(Some(&inner));
                inner_box = Some(inner);
                clamp.upcast()
            }
            "Card" => {
                let card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                card.add_css_class("card");
                card.set_margin_top(4);
                card.set_margin_bottom(4);
                build_card_headers(node, &mut header_labels);
                reconcile_box_children(&card, &header_labels, child_widgets);
                card.upcast()
            }
            "PreferencesGroup" => {
                let group = adw::PreferencesGroup::new();
                if let Some(title) = node.attr("title") {
                    group.set_title(title);
                }
                if let Some(desc) = node.attr("description") {
                    group.set_description(Some(desc));
                }
                for cw in child_widgets {
                    detach_from_parent(cw);
                    group.add(cw);
                }
                group.upcast()
            }
            "ActionRow" => {
                let row = adw::ActionRow::new();
                if let Some(title) = node.attr("title") {
                    row.set_title(title);
                }
                if let Some(sub) = node.attr("subtitle") {
                    row.set_subtitle(sub);
                }
                let (prefix_icon, prefix_icon_name) = if let Some(icon) = node.attr("icon") {
                    let img = gtk4::Image::from_icon_name(icon);
                    row.add_prefix(&img);
                    (Some(img), Some(icon.to_owned()))
                } else {
                    (None, None)
                };
                let mut child_slots = Vec::with_capacity(child_ids.len());
                for (&cid, cw) in child_ids.iter().zip(child_widgets.iter()) {
                    let is_prefix = store
                        .node(cid)
                        .and_then(|c| c.attr("template"))
                        .is_some_and(|t| t == "prefix");
                    detach_from_parent(cw);
                    if is_prefix {
                        row.add_prefix(cw);
                    } else {
                        row.add_suffix(cw);
                    }
                    child_slots.push((cid, is_prefix));
                }
                row.set_activatable(safe.presence_bool("activatable"));
                let emitter = self.emitter.clone();
                let nid = node.id;
                row.connect_activated(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                        node_id: nid,
                    }));
                });
                dynamic = NodeDynamicState::ActionRow {
                    prefix_icon,
                    prefix_icon_name,
                    child_slots,
                };
                row.upcast()
            }
            "SwitchRow" => {
                let row = adw::SwitchRow::new();
                if let Some(title) = node.attr("title") {
                    row.set_title(title);
                }
                if let Some(sub) = node.attr("subtitle") {
                    row.set_subtitle(sub);
                }
                let active = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_bool)
                    .unwrap_or_else(|| {
                        safe.explicit_bool(
                            "isOn",
                            safe.explicit_bool("checked", safe.presence_bool("active")),
                        )
                    });
                row.set_active(active);
                let emitter = self.emitter.clone();
                let nid = node.id;
                row.connect_active_notify(move |sw| {
                    emitter.emit_edit_control(nid, FyreControlState::Checked(sw.is_active()));
                });
                row.upcast()
            }
            "ExpanderRow" => {
                let row = adw::ExpanderRow::new();
                if let Some(title) = node.attr("title") {
                    row.set_title(title);
                }
                if let Some(sub) = node.attr("subtitle") {
                    row.set_subtitle(sub);
                }
                for cw in child_widgets {
                    detach_from_parent(cw);
                    row.add_row(cw);
                }
                let attr_expanded = if node.attr("isExpanded").is_some() {
                    safe.explicit_bool("isExpanded", false)
                } else {
                    safe.presence_bool("expanded")
                };
                let expanded = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_bool)
                    .map_or(attr_expanded, |c| c || attr_expanded);
                row.set_expanded(expanded);
                let emitter = self.emitter.clone();
                let nid = node.id;
                row.connect_expanded_notify(move |r| {
                    emitter.emit_edit_control(nid, FyreControlState::Checked(r.is_expanded()));
                });
                row.upcast()
            }
            "StatusPage" | "ContentUnavailableView" => {
                let page = adw::StatusPage::new();
                if let Some(title) = node.attr("title") {
                    page.set_title(title);
                }
                if let Some(desc) = node.attr("description") {
                    page.set_description(Some(desc));
                }
                if let Some(icon) = node.attr("icon").or_else(|| node.attr("iconName")) {
                    page.set_icon_name(Some(icon));
                }
                if !child_widgets.is_empty() {
                    let child_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                    child_box.set_halign(gtk4::Align::Center);
                    reconcile_box_children(&child_box, &[], child_widgets);
                    page.set_child(Some(&child_box));
                    inner_box = Some(child_box);
                }
                page.upcast()
            }
            "Banner" => {
                let title = node
                    .attr("title")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let banner = adw::Banner::new(&title);
                if let Some(btn_lbl) = node.attr("buttonLabel") {
                    banner.set_button_label(Some(btn_lbl));
                }
                banner.set_revealed(safe.explicit_bool("revealed", true));
                let emitter = self.emitter.clone();
                let nid = node.id;
                banner.connect_button_clicked(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                        node_id: nid,
                    }));
                });
                banner.upcast()
            }
            "Toast" => {
                let title = node
                    .attr("title")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let revealed = safe.explicit_bool("revealed", true);
                if revealed && !title.is_empty() {
                    let toast = adw::Toast::new(&title);
                    if let Some(btn_lbl) = node.attr("buttonLabel") {
                        toast.set_button_label(Some(btn_lbl));
                    }
                    let timeout = safe.non_negative_i32("timeout", 4, &mut attr_diags).unsigned_abs();
                    toast.set_timeout(timeout);
                    let emitter = self.emitter.clone();
                    let nid = node.id;
                    toast.connect_button_clicked(move |_| {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                            node_id: nid,
                        }));
                    });
                    self.toast_overlay.add_toast(toast);
                }
                dynamic = NodeDynamicState::Toast { revealed, last_title: title };
                let anchor = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                anchor.set_visible(false);
                anchor.upcast()
            }
            "HeaderBar" => {
                let bar = adw::HeaderBar::new();
                let mut title_widget: Option<gtk4::Widget> = None;
                if let Some(title) = node.attr("title") {
                    let tw = adw::WindowTitle::new(title, node.attr("subtitle").unwrap_or(""));
                    bar.set_title_widget(Some(&tw));
                    title_widget = Some(tw.upcast());
                }
                let mut child_slots = Vec::with_capacity(child_ids.len());
                for (&cid, cw) in child_ids.iter().zip(child_widgets.iter()) {
                    let slot = store
                        .node(cid)
                        .and_then(|c| c.attr("template"))
                        .unwrap_or("end")
                        .to_owned();
                    detach_from_parent(cw);
                    match slot.as_str() {
                        "start" => bar.pack_start(cw),
                        "title" => {
                            bar.set_title_widget(Some(cw));
                            title_widget = Some(cw.clone());
                        }
                        _ => bar.pack_end(cw),
                    }
                    child_slots.push((cid, slot));
                }
                dynamic = NodeDynamicState::HeaderBar { title_widget, child_slots };
                bar.upcast()
            }
            "NavigationStack" => {
                let nav = adw::NavigationView::new();
                let content = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                reconcile_box_children(&content, &[], child_widgets);
                let page = adw::NavigationPage::new(&content, node.attr("title").unwrap_or("Fyre"));
                nav.push(&page);
                inner_box = Some(content);
                nav.upcast()
            }
            "NavigationSplitView" => {
                let split = adw::NavigationSplitView::new();
                let mut sidebar_id = None;
                let mut content_id = None;
                let mut sidebar_w = None;
                let mut content_w = None;
                for (idx, (&cid, cw)) in child_ids.iter().zip(child_widgets.iter()).enumerate() {
                    let slot = store.node(cid).and_then(|c| c.attr("template"));
                    if slot == Some("sidebar") || (slot.is_none() && idx == 0) {
                        sidebar_id = Some(cid);
                        sidebar_w = Some(cw.clone());
                    } else {
                        content_id = Some(cid);
                        content_w = Some(cw.clone());
                    }
                }
                if let Some(sw) = sidebar_w {
                    detach_from_parent(&sw);
                    split.set_sidebar(Some(&adw::NavigationPage::new(&sw, "Sidebar")));
                }
                if let Some(cw) = content_w {
                    detach_from_parent(&cw);
                    split.set_content(Some(&adw::NavigationPage::new(&cw, "Content")));
                }
                dynamic = NodeDynamicState::NavigationSplitView { sidebar_id, content_id };
                split.upcast()
            }
            "NavigationLink" => {
                let label_text = node
                    .attr("title")
                    .or_else(|| node.attr("label"))
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let btn = gtk4::Button::with_label(&label_text);
                btn.add_css_class("flat");
                let dest = Rc::new(RefCell::new(
                    safe.safe_url_for_context("destination", UrlContext::Navigation, &mut attr_diags)
                        .or_else(|| {
                            safe.safe_url_for_context("href", UrlContext::Navigation, &mut attr_diags)
                        }),
                ));
                let pres = Rc::new(RefCell::new(node.attr("presentation").map(str::to_owned)));
                let emitter = self.emitter.clone();
                let nid = node.id;
                let dest_c = Rc::clone(&dest);
                let pres_c = Rc::clone(&pres);
                btn.connect_clicked(move |_| {
                    if let Some(ref url) = *dest_c.borrow() {
                        emitter.emit(GtkReconcilerEvent::NavigateHref {
                            url: url.clone(),
                            presentation: pres_c.borrow().clone(),
                        });
                    } else {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                            node_id: nid,
                        }));
                    }
                });
                dynamic = NodeDynamicState::NavigationLink { dest, presentation: pres };
                btn.upcast()
            }
            "TabView" => {
                let notebook = gtk4::Notebook::new();
                let mut tab_keys = Vec::new();
                let mut tab_titles = Vec::new();
                for (&cid, cw) in child_ids.iter().zip(child_widgets.iter()) {
                    let title = store
                        .node(cid)
                        .and_then(|c| c.attr("title").or_else(|| c.attr("id")))
                        .unwrap_or("Tab")
                        .to_owned();
                    let tab_key = store
                        .node(cid)
                        .and_then(|c| c.attr("id"))
                        .unwrap_or(&title)
                        .to_owned();
                    detach_from_parent(cw);
                    let tab_lbl = gtk4::Label::new(Some(&title));
                    notebook.append_page(cw, Some(&tab_lbl));
                    tab_keys.push(tab_key);
                    tab_titles.push(title);
                }
                if let Some(sel) = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_selection)
                    .or_else(|| node.attr("selection"))
                    && let Some(pos) = tab_keys.iter().position(|id| id == sel)
                {
                    #[allow(clippy::cast_possible_truncation)]
                    notebook.set_current_page(Some(pos as u32));
                }
                let keys_rc = Rc::new(RefCell::new(tab_keys));
                let keys_c = Rc::clone(&keys_rc);
                let emitter = self.emitter.clone();
                let nid = node.id;
                notebook.connect_switch_page(move |_, _, page_num| {
                    if let Some(key) = keys_c.borrow().get(page_num as usize).cloned() {
                        emitter.emit_edit_control(nid, FyreControlState::single_selection(key));
                    }
                });
                dynamic = NodeDynamicState::TabView { tab_keys: keys_rc, tab_titles };
                notebook.upcast()
            }
            "Tab" => {
                let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                reconcile_box_children(&vbox, &[], child_widgets);
                vbox.upcast()
            }
            "ScrollView" => {
                let sw = gtk4::ScrolledWindow::new();
                sw.set_hexpand(true);
                sw.set_vexpand(true);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                reconcile_box_children(&inner, &[], child_widgets);
                sw.set_child(Some(&inner));
                inner_box = Some(inner);
                sw.upcast()
            }
            "List" | "LazyVStack" => {
                let rows = collect_virtual_list_rows(store, node);
                let subtree_sig = compute_virtual_subtree_sig(store, node);
                let parts = build_virtual_list_view(node, &rows, &self.emitter, false);
                if node.tag == "List" {
                    parts.list_view.add_css_class("boxed-list");
                }
                parts.list_view.add_css_class("fyre-virtual-list");
                dynamic = NodeDynamicState::VirtualList {
                    model: parts.model,
                    selection: parts.selection,
                    row_keys: parts.row_keys,
                    row_node_ids: parts.row_node_ids,
                    last_rows: rows,
                    last_subtree_sig: subtree_sig,
                };
                parts.list_view.upcast()
            }
            "Table" => {
                let container = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                container.add_css_class("fyre-table");
                let header_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
                header_box.add_css_class("fyre-table-header");
                let col_titles = self.populate_table_header_box(&header_box, store, node);
                let rows = collect_virtual_table_rows(store, node);
                let subtree_sig = compute_virtual_subtree_sig(store, node);
                let parts = build_virtual_list_view(node, &rows, &self.emitter, true);
                parts.list_view.add_css_class("fyre-virtual-table");
                container.append(&header_box);
                container.append(&parts.list_view);
                dynamic = NodeDynamicState::Table {
                    header_box,
                    model: parts.model,
                    selection: parts.selection,
                    row_keys: parts.row_keys,
                    row_node_ids: parts.row_node_ids,
                    col_titles,
                    last_rows: rows,
                    last_subtree_sig: subtree_sig,
                };
                container.upcast()
            }
            "TableColumn" | "TableRow" | "TableCell" => {
                let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                reconcile_box_children(&hbox, &[], child_widgets);
                hbox.upcast()
            }
            "GroupBox" => {
                let frame = gtk4::Frame::new(node.attr("label").or_else(|| node.attr("title")));
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                inner.set_margin_top(8);
                inner.set_margin_bottom(8);
                inner.set_margin_start(8);
                inner.set_margin_end(8);
                reconcile_box_children(&inner, &[], child_widgets);
                frame.set_child(Some(&inner));
                inner_box = Some(inner);
                frame.upcast()
            }
            "DisclosureGroup" => {
                let exp = gtk4::Expander::new(node.attr("label"));
                let attr_expanded = if node.attr("isExpanded").is_some() {
                    safe.explicit_bool("isExpanded", false)
                } else {
                    safe.presence_bool("expanded")
                };
                let expanded = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_bool)
                    .map_or(attr_expanded, |c| c || attr_expanded);
                exp.set_expanded(expanded);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                reconcile_box_children(&inner, &[], child_widgets);
                exp.set_child(Some(&inner));
                inner_box = Some(inner);
                let emitter = self.emitter.clone();
                let nid = node.id;
                exp.connect_expanded_notify(move |e| {
                    emitter.emit_edit_control(nid, FyreControlState::Checked(e.is_expanded()));
                });
                exp.upcast()
            }
            "Dialog" => {
                let heading = node.attr("heading").or_else(|| node.attr("title"));
                let body = node.attr("body");
                let alert = adw::AlertDialog::new(heading, body);
                alert.add_response("close", "OK");
                self.alert_dialogs.insert(node.id, alert);
                let placeholder = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                placeholder.set_visible(safe.explicit_bool("open", false));
                if let Some(h) = heading {
                    let lbl = gtk4::Label::new(Some(h));
                    lbl.add_css_class("title-3");
                    header_labels.push(lbl.upcast());
                }
                if let Some(b) = body {
                    header_labels.push(gtk4::Label::new(Some(b)).upcast());
                }
                reconcile_box_children(&placeholder, &header_labels, &[]);
                placeholder.upcast()
            }
            "Modal" => {
                let modal_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                modal_box.add_css_class("card");
                let is_open = if node.attr("is-presented").is_some() {
                    safe.explicit_bool("is-presented", false)
                } else {
                    safe.explicit_bool("open", true)
                };
                modal_box.set_visible(is_open);
                if let Some(title) = node.attr("title") {
                    let bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                    let lbl = gtk4::Label::new(Some(title));
                    lbl.add_css_class("title-3");
                    lbl.set_hexpand(true);
                    lbl.set_xalign(0.0);
                    let close_btn = gtk4::Button::from_icon_name("window-close-symbolic");
                    close_btn.add_css_class("flat");
                    let emitter = self.emitter.clone();
                    let nid = node.id;
                    close_btn.connect_clicked(move |_| {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                            node_id: nid,
                            name: "dismiss".to_owned(),
                            detail_json: None,
                        }));
                    });
                    bar.append(&lbl);
                    bar.append(&close_btn);
                    header_labels.push(bar.upcast());
                }
                reconcile_box_children(&modal_box, &header_labels, child_widgets);
                modal_box.upcast()
            }
            "Popover" | "Menu" => {
                let menu_btn = gtk4::MenuButton::new();
                apply_menu_button_chrome(&menu_btn, node);
                let pop = gtk4::Popover::new();
                let pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                reconcile_box_children(&pop_box, &[], child_widgets);
                pop.set_child(Some(&pop_box));
                menu_btn.set_popover(Some(&pop));
                inner_box = Some(pop_box);
                menu_btn.upcast()
            }
            "Spacer" => {
                let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                spacer.set_hexpand(true);
                spacer.set_vexpand(true);
                if node.attr("minLength").is_some() {
                    let min_l = safe.non_negative_i32("minLength", 0, &mut attr_diags);
                    spacer.set_size_request(min_l, min_l);
                }
                spacer.upcast()
            }
            "Divider" => {
                let orient = match node.attr("orientation").unwrap_or("horizontal") {
                    "vertical" => gtk4::Orientation::Vertical,
                    _ => gtk4::Orientation::Horizontal,
                };
                gtk4::Separator::new(orient).upcast()
            }
            "Text" | "Label" | "Heading" | "Title" | "Badge" => {
                let raw_text = node
                    .attr("text")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let display_text = substitute_lifecycle_context(node, &raw_text, lifecycle_ctx);
                let lbl = gtk4::Label::new(Some(&display_text));
                lbl.set_xalign(0.0);
                lbl.set_wrap(safe.explicit_bool("wrap", true));
                if safe.presence_bool("selectable") {
                    lbl.set_selectable(true);
                }
                apply_label_tag_classes(&lbl, node);
                lbl.upcast()
            }
            "Button" => {
                let btn = gtk4::Button::new();
                apply_button_chrome(&btn, store, node);
                let offline_action = Rc::new(RefCell::new(node.attr("action").map(str::to_owned)));
                let act_c = Rc::clone(&offline_action);
                let emitter = self.emitter.clone();
                let nid = node.id;
                btn.connect_clicked(move |_| {
                    if let Some(ref act) = *act_c.borrow() {
                        emitter.emit(GtkReconcilerEvent::OfflineAction(act.clone()));
                    } else {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                            node_id: nid,
                        }));
                    }
                });
                dynamic = NodeDynamicState::Button { offline_action };
                btn.upcast()
            }
            "Link" => {
                let valid_uri_opt = resolve_link_url(&safe, &mut attr_diags);
                let display_uri = valid_uri_opt.as_deref().unwrap_or("");
                let label_text = node
                    .attr("label")
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let txt = store.text_content(node.id);
                        if txt.is_empty() {
                            display_uri.to_owned()
                        } else {
                            txt
                        }
                    });
                let link = gtk4::LinkButton::with_label(display_uri, &label_text);
                let valid_uri = Rc::new(RefCell::new(valid_uri_opt));
                let presentation = Rc::new(RefCell::new(node.attr("presentation").map(str::to_owned)));
                let uri_c = Rc::clone(&valid_uri);
                let pres_c = Rc::clone(&presentation);
                let launch_enabled = Rc::clone(&self.external_uri_launcher_enabled);
                let emitter = self.emitter.clone();
                let nid = node.id;
                link.connect_activate_link(move |btn| {
                    let uri_opt = uri_c.borrow().clone();
                    let Some(uri) = uri_opt else {
                        // Unsafe URL (e.g. `javascript:`) blocked cleanly!
                        return glib::Propagation::Stop;
                    };
                    if let Some(internal_path) = extract_internal_route(&uri) {
                        emitter.emit(GtkReconcilerEvent::NavigateHref {
                            url: internal_path,
                            presentation: pres_c.borrow().clone(),
                        });
                    } else {
                        if launch_enabled.get() {
                            let win = btn
                                .root()
                                .and_then(|r| r.downcast::<gtk4::Window>().ok());
                            gtk4::UriLauncher::new(&uri).launch(
                                win.as_ref(),
                                gio::Cancellable::NONE,
                                |_| {},
                            );
                        }
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                            node_id: nid,
                        }));
                    }
                    glib::Propagation::Stop
                });
                dynamic = NodeDynamicState::Link { valid_uri, presentation };
                link.upcast()
            }
            "Toggle" => {
                let sw = gtk4::Switch::new();
                sw.set_valign(gtk4::Align::Center);
                let is_on = read_toggle_checked(node, &safe);
                sw.set_active(is_on);
                let emitter = self.emitter.clone();
                let nid = node.id;
                sw.connect_state_set(move |_, state| {
                    emitter.emit_edit_control(nid, FyreControlState::Checked(state));
                    glib::Propagation::Proceed
                });
                let label_text = node
                    .attr("label")
                    .map(str::to_owned)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        let t = store.text_content(node.id);
                        (!t.trim().is_empty()).then_some(t)
                    });
                if let Some(txt) = label_text {
                    let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
                    hbox.set_valign(gtk4::Align::Center);
                    let lbl = gtk4::Label::new(Some(&txt));
                    lbl.set_xalign(0.0);
                    lbl.set_valign(gtk4::Align::Center);
                    hbox.append(&lbl);
                    hbox.append(&sw);
                    dynamic = NodeDynamicState::Toggle { switch: sw, label: Some(lbl) };
                    hbox.upcast()
                } else {
                    dynamic = NodeDynamicState::Toggle { switch: sw.clone(), label: None };
                    sw.upcast()
                }
            }
            "Checkbox" => {
                let lbl = node
                    .attr("label")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let cb = gtk4::CheckButton::with_label(&lbl);
                let checked = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_bool)
                    .unwrap_or_else(|| safe.presence_bool("checked"));
                cb.set_active(checked);
                cb.set_inconsistent(safe.presence_bool("inconsistent"));
                let emitter = self.emitter.clone();
                let nid = node.id;
                cb.connect_toggled(move |c| {
                    emitter.emit_edit_control(nid, FyreControlState::Checked(c.is_active()));
                });
                cb.upcast()
            }
            "Slider" => {
                let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                let scale =
                    gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min_v, max_v, step);
                scale.set_hexpand(true);
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_number)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                scale.set_value(val);
                let bounds = Rc::new(Cell::new((min_v, max_v, step)));
                let bounds_c = Rc::clone(&bounds);
                let emitter = self.emitter.clone();
                let nid = node.id;
                scale.connect_value_changed(move |sc| {
                    let (lo, hi, st) = bounds_c.get();
                    emitter.emit_edit_control(
                        nid,
                        FyreControlState::number_with_bounds(
                            sc.value(),
                            Some(lo),
                            Some(hi),
                            Some(st),
                        ),
                    );
                });
                dynamic = NodeDynamicState::Slider { bounds };
                scale.upcast()
            }
            "Stepper" => {
                let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                let spin = gtk4::SpinButton::with_range(min_v, max_v, step);
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_number)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                spin.set_value(val);
                let bounds = Rc::new(Cell::new((min_v, max_v, step)));
                let bounds_c = Rc::clone(&bounds);
                let emitter = self.emitter.clone();
                let nid = node.id;
                spin.connect_value_changed(move |sp| {
                    let (lo, hi, st) = bounds_c.get();
                    emitter.emit_edit_control(
                        nid,
                        FyreControlState::number_with_bounds(
                            sp.value(),
                            Some(lo),
                            Some(hi),
                            Some(st),
                        ),
                    );
                });
                dynamic = NodeDynamicState::Stepper { bounds };
                spin.upcast()
            }
            "Picker" => {
                let options = parse_picker_options(node);
                let refs: Vec<&str> = options.iter().map(String::as_str).collect();
                let dd = gtk4::DropDown::from_strings(&refs);
                if let Some(sel) = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_selection)
                    .or_else(|| node.attr("selection"))
                    && let Some(idx) = options.iter().position(|o| o == sel)
                {
                    #[allow(clippy::cast_possible_truncation)]
                    dd.set_selected(idx as u32);
                }
                let opts_rc = Rc::new(RefCell::new(options));
                let opts_c = Rc::clone(&opts_rc);
                let emitter = self.emitter.clone();
                let nid = node.id;
                dd.connect_selected_notify(move |d| {
                    if let Some(opt) = opts_c.borrow().get(d.selected() as usize).cloned() {
                        emitter.emit_edit_control(nid, FyreControlState::single_selection(opt));
                    }
                });
                dynamic = NodeDynamicState::Picker { options: opts_rc };
                dd.upcast()
            }
            "TextField" => {
                let entry = gtk4::Entry::new();
                if let Some(ph) = node.attr("placeholder") {
                    entry.set_placeholder_text(Some(ph));
                }
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_text)
                    .or_else(|| node.attr("value"))
                    .unwrap_or("");
                entry.set_text(val);
                self.emitter
                    .text_drafts
                    .borrow_mut()
                    .insert(node.id, FyreTextDraftState::new(val));
                let emitter = self.emitter.clone();
                let nid = node.id;
                entry.connect_changed(move |e| {
                    let txt = e.text().to_string();
                    let pos = e.position().max(0) as usize;
                    let byte_off = char_offset_to_utf8_byte(&txt, pos);
                    let utf16_pos = utf8_byte_offset_to_utf16(&txt, byte_off);
                    emitter.emit_text_edit(nid, txt, Some(utf16_pos), Some(utf16_pos));
                });
                entry.upcast()
            }
            "SecureField" => {
                let pw = gtk4::PasswordEntry::new();
                pw.set_show_peek_icon(safe.explicit_bool("showPeekIcon", true));
                if let Some(ph) = node.attr("placeholder") {
                    pw.set_placeholder_text(Some(ph));
                }
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_text)
                    .or_else(|| node.attr("value"))
                    .unwrap_or("");
                pw.set_text(val);
                self.emitter
                    .text_drafts
                    .borrow_mut()
                    .insert(node.id, FyreTextDraftState::new(val));
                let emitter = self.emitter.clone();
                let nid = node.id;
                pw.connect_changed(move |e| {
                    let txt = e.text().to_string();
                    let utf16_end = utf8_byte_offset_to_utf16(&txt, txt.len());
                    emitter.emit_text_edit(nid, txt, Some(utf16_end), Some(utf16_end));
                });
                pw.upcast()
            }
            "TextEditor" => {
                let tv = gtk4::TextView::new();
                tv.set_wrap_mode(gtk4::WrapMode::WordChar);
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_text)
                    .or_else(|| node.attr("value"))
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let buf = tv.buffer();
                buf.set_text(&val);
                self.emitter
                    .text_drafts
                    .borrow_mut()
                    .insert(node.id, FyreTextDraftState::new(&val));
                let emitter = self.emitter.clone();
                let nid = node.id;
                buf.connect_changed(move |b| {
                    let txt = b.text(&b.start_iter(), &b.end_iter(), false).to_string();
                    let cur_char = b.cursor_position().max(0) as usize;
                    let byte_off = char_offset_to_utf8_byte(&txt, cur_char);
                    let utf16_pos = utf8_byte_offset_to_utf16(&txt, byte_off);
                    emitter.emit_text_edit(nid, txt, Some(utf16_pos), Some(utf16_pos));
                });
                tv.upcast()
            }
            "SearchBar" => {
                let se = gtk4::SearchEntry::new();
                if let Some(ph) = node.attr("placeholder") {
                    se.set_placeholder_text(Some(ph));
                }
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_text)
                    .or_else(|| node.attr("value"))
                    .unwrap_or("");
                se.set_text(val);
                self.emitter
                    .text_drafts
                    .borrow_mut()
                    .insert(node.id, FyreTextDraftState::new(val));
                let last_emitted = Rc::new(RefCell::new(val.to_owned()));
                // Wire immediate `connect_changed` so typed characters sync without 150ms loss
                {
                    let emitter = self.emitter.clone();
                    let last = Rc::clone(&last_emitted);
                    let nid = node.id;
                    se.connect_changed(move |e| {
                        let txt = e.text().to_string();
                        if *last.borrow() != txt {
                            *last.borrow_mut() = txt.clone();
                            let utf16_end = utf8_byte_offset_to_utf16(&txt, txt.len());
                            emitter.emit_text_edit(nid, txt, Some(utf16_end), Some(utf16_end));
                        }
                    });
                }
                // Also wire `connect_search_changed` for callers/tests firing that signal directly
                {
                    let emitter = self.emitter.clone();
                    let last = Rc::clone(&last_emitted);
                    let nid = node.id;
                    se.connect_search_changed(move |e| {
                        let txt = e.text().to_string();
                        if *last.borrow() != txt {
                            *last.borrow_mut() = txt.clone();
                            let utf16_end = utf8_byte_offset_to_utf16(&txt, txt.len());
                            emitter.emit_text_edit(nid, txt, Some(utf16_end), Some(utf16_end));
                        }
                    });
                }
                dynamic = NodeDynamicState::SearchBar { last_emitted };
                se.upcast()
            }
            "ColorPicker" => {
                let dlg = gtk4::ColorDialog::new();
                if let Some(title) = node.attr("title") {
                    dlg.set_title(title);
                }
                let btn = gtk4::ColorDialogButton::new(Some(dlg));
                let color_str = node
                    .control_state
                    .as_ref()
                    .and_then(control_state_as_color)
                    .or_else(|| node.attr("value"))
                    .unwrap_or("#3584e4");
                if let Ok(rgba) = gdk::RGBA::parse(color_str) {
                    btn.set_rgba(&rgba);
                }
                let emitter = self.emitter.clone();
                let nid = node.id;
                btn.connect_rgba_notify(move |b| {
                    let c = b.rgba().to_string();
                    emitter.emit_edit_control(nid, FyreControlState::Color(c));
                });
                btn.upcast()
            }
            "DatePicker" => {
                let cal = gtk4::Calendar::new();
                sync_calendar_date(&cal, node);
                let emitter = self.emitter.clone();
                let nid = node.id;
                cal.connect_day_selected(move |c| {
                    let dt = c.date();
                    let iso = format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day_of_month());
                    emitter.emit_edit_control(nid, FyreControlState::Date(iso));
                });
                cal.upcast()
            }
            "ProgressView" => {
                let pb = gtk4::ProgressBar::new();
                apply_progress_view(&pb, node, &safe, &mut attr_diags);
                pb.upcast()
            }
            "Gauge" => {
                let (min_v, max_v) = safe.closed_range(0.0, 1.0, &mut attr_diags);
                let lb = gtk4::LevelBar::for_interval(min_v, max_v.max(min_v + 0.001));
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_number)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                lb.set_value(val);
                lb.upcast()
            }
            "Spinner" => {
                let sp = gtk4::Spinner::new();
                spinner_requested = safe.explicit_bool("spinning", safe.explicit_bool("active", true));
                sp.set_spinning(spinner_requested && !reduced_motion);
                sp.upcast()
            }
            "Canvas" | "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" => {
                let area = gtk4::DrawingArea::new();
                let (w, h, spec) = compute_shape_spec(node, style, &safe, &mut attr_diags);
                area.set_content_width(w);
                area.set_content_height(h);
                let spec_rc = Rc::new(RefCell::new(spec));
                let spec_c = Rc::clone(&spec_rc);
                area.set_draw_func(move |_, cr, width, height| {
                    let s = spec_c.borrow();
                    draw_shape_cairo(cr, &s, f64::from(width), f64::from(height));
                });
                dynamic = NodeDynamicState::Shape { spec: spec_rc };
                area.upcast()
            }
            "Image" => {
                if let Some(icon) = node.attr("icon").or_else(|| node.attr("iconName")) {
                    let img = gtk4::Image::from_icon_name(icon);
                    if node.attr("pixelSize").is_some() {
                        let px = safe.non_negative_i32("pixelSize", 24, &mut attr_diags);
                        img.set_pixel_size(px);
                    }
                    img.upcast()
                } else {
                    let pic = gtk4::Picture::new();
                    apply_picture_style(&pic, style);
                    if let Some(src) = safe.safe_url("src", true, &mut attr_diags)
                        && !src.is_empty()
                    {
                        pic.set_filename(Some(src));
                    }
                    pic.upcast()
                }
            }
            "AsyncImage" => {
                let container = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                let phase = async_phase.unwrap_or(AsyncImagePhase::Empty);
                let phase_sig = async_phase_signature(&phase);
                self.populate_async_image_box(
                    &container,
                    node,
                    style,
                    &phase,
                    child_widgets.first(),
                    reduced_motion,
                );
                dynamic = NodeDynamicState::AsyncImage { phase_sig };
                container.upcast()
            }
            _ => {
                let fallback = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                reconcile_box_children(&fallback, &[], child_widgets);
                fallback.upcast()
            }
        };

        self.diagnostics.extend(attr_diags);
        let mut mounted = MountedNode::new(widget, node, child_ids.to_vec(), dynamic);
        mounted.header_labels = header_labels;
        mounted.inner_box = inner_box;
        mounted.spinner_requested = spinner_requested;
        mounted
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn update_builtin_in_place(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        mounted: &mut MountedNode,
        child_ids: &[FyreNodeId],
        child_widgets: &[gtk4::Widget],
        style: &ResolvedGtkStyle,
        async_phase: Option<AsyncImagePhase>,
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) {
        let safe = SafeAttributes::new(&node.attributes, Some(node.id));
        let mut attr_diags = Vec::new();
        let children_changed = mounted.mounted_children != child_ids;

        match node.tag.as_str() {
            "VStack" | "Form" | "Section" => {
                if let Some(vbox) = mounted.widget.downcast_ref::<gtk4::Box>() {
                    let spacing = style
                        .spacing
                        .unwrap_or_else(|| safe.non_negative_i32("spacing", 8, &mut attr_diags));
                    vbox.set_spacing(spacing);
                    vbox.set_homogeneous(safe.presence_bool("homogeneous"));
                    if node.tag == "Section" {
                        let desired_hdr = node.attr("header");
                        match (desired_hdr, mounted.header_labels.first()) {
                            (Some(hdr), Some(existing)) => {
                                if let Some(lbl) = existing.downcast_ref::<gtk4::Label>()
                                    && lbl.text().as_str() != hdr
                                {
                                    lbl.set_text(hdr);
                                }
                            }
                            (Some(hdr), None) => {
                                let lbl = gtk4::Label::new(Some(hdr));
                                lbl.add_css_class("heading");
                                lbl.set_xalign(0.0);
                                mounted.header_labels.push(lbl.upcast());
                            }
                            (None, Some(_)) => {
                                mounted.header_labels.clear();
                            }
                            (None, None) => {}
                        }
                    }
                    reconcile_box_children(vbox, &mounted.header_labels, child_widgets);
                }
            }
            "HStack" | "Tab" | "TableColumn" | "TableRow" | "TableCell" => {
                if let Some(bx) = mounted.widget.downcast_ref::<gtk4::Box>() {
                    if node.tag == "HStack" {
                        let spacing = style
                            .spacing
                            .unwrap_or_else(|| safe.non_negative_i32("spacing", 8, &mut attr_diags));
                        bx.set_spacing(spacing);
                        bx.set_homogeneous(safe.presence_bool("homogeneous"));
                    }
                    if children_changed {
                        reconcile_box_children(bx, &[], child_widgets);
                    }
                }
            }
            "ZStack" => {
                if let Some(ov) = mounted.widget.downcast_ref::<gtk4::Overlay>()
                    && children_changed
                {
                    reconcile_overlay_children(ov, child_widgets);
                }
            }
            "Grid" => {
                if let Some(grid) = mounted.widget.downcast_ref::<gtk4::Grid>() {
                    let cols = safe.non_negative_i32("columns", 2, &mut attr_diags).max(1);
                    let row_sp = safe.non_negative_i32("rowSpacing", 8, &mut attr_diags);
                    let col_sp = safe.non_negative_i32("columnSpacing", 8, &mut attr_diags);
                    grid.set_row_spacing(row_sp.unsigned_abs());
                    grid.set_column_spacing(col_sp.unsigned_abs());
                    grid.set_column_homogeneous(safe.presence_bool("homogeneous"));
                    let cols_changed = matches!(
                        mounted.dynamic,
                        NodeDynamicState::Grid { columns } if columns != cols
                    );
                    if children_changed || cols_changed {
                        while let Some(c) = grid.first_child() {
                            grid.remove(&c);
                        }
                        for (cell_idx, cw) in child_widgets.iter().enumerate() {
                            detach_from_parent(cw);
                            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                            let idx = cell_idx as i32;
                            grid.attach(cw, idx % cols, idx / cols, 1, 1);
                        }
                        mounted.dynamic = NodeDynamicState::Grid { columns: cols };
                    }
                }
            }
            "FlowBox" => {
                if let Some(flow) = mounted.widget.downcast_ref::<gtk4::FlowBox>() {
                    flow.set_row_spacing(
                        safe.non_negative_i32("rowSpacing", 8, &mut attr_diags).unsigned_abs(),
                    );
                    flow.set_column_spacing(
                        safe.non_negative_i32("columnSpacing", 8, &mut attr_diags).unsigned_abs(),
                    );
                    if node.attr("maxChildrenPerLine").is_some() {
                        let max_c =
                            safe.non_negative_i32("maxChildrenPerLine", 4, &mut attr_diags).max(1);
                        flow.set_max_children_per_line(max_c.unsigned_abs());
                    }
                    if children_changed
                        && let NodeDynamicState::FlowBox { ref mut wrappers } = mounted.dynamic
                    {
                        for fbc in wrappers.drain(..) {
                            fbc.set_child(None::<&gtk4::Widget>);
                            flow.remove(&fbc);
                        }
                        for cw in child_widgets {
                            detach_from_parent(cw);
                            let fbc = gtk4::FlowBoxChild::new();
                            fbc.set_child(Some(cw));
                            flow.insert(&fbc, -1);
                            wrappers.push(fbc);
                        }
                    }
                }
            }
            "Clamp" => {
                if let Some(clamp) = mounted.widget.downcast_ref::<adw::Clamp>() {
                    let max_sz = style
                        .max_width
                        .unwrap_or_else(|| safe.non_negative_i32("maximumSize", 680, &mut attr_diags))
                        .max(120);
                    clamp.set_maximum_size(max_sz);
                }
                if children_changed
                    && let Some(ref inner) = mounted.inner_box
                {
                    reconcile_box_children(inner, &[], child_widgets);
                }
            }
            "Card" => {
                if let Some(card) = mounted.widget.downcast_ref::<gtk4::Box>() {
                    update_card_headers(node, &mut mounted.header_labels);
                    reconcile_box_children(card, &mounted.header_labels, child_widgets);
                }
            }
            "PreferencesGroup" => {
                if let Some(group) = mounted.widget.downcast_ref::<adw::PreferencesGroup>() {
                    group.set_title(node.attr("title").unwrap_or(""));
                    group.set_description(node.attr("description"));
                    if children_changed {
                        let old_set: HashSet<FyreNodeId> =
                            mounted.mounted_children.iter().copied().collect();
                        let new_set: HashSet<FyreNodeId> = child_ids.iter().copied().collect();
                        // Remove deleted rows
                        for &old_id in &mounted.mounted_children {
                            if !new_set.contains(&old_id)
                                && let Some(om) = self.nodes.get(&old_id)
                            {
                                group.remove(&om.widget);
                            }
                        }
                        // Check if surviving prefix order matches; if only appending, add new ones cleanly
                        let surviving_old: Vec<FyreNodeId> = mounted
                            .mounted_children
                            .iter()
                            .copied()
                            .filter(|id| new_set.contains(id))
                            .collect();
                        let surviving_new: Vec<FyreNodeId> = child_ids
                            .iter()
                            .copied()
                            .filter(|id| old_set.contains(id))
                            .collect();
                        if surviving_old == surviving_new
                            && child_ids.starts_with(&surviving_old)
                        {
                            for (&cid, cw) in child_ids.iter().zip(child_widgets.iter()) {
                                if !old_set.contains(&cid) {
                                    detach_from_parent(cw);
                                    group.add(cw);
                                }
                            }
                        } else {
                            // Order changed mid-list: detach surviving widgets and re-add in exact order
                            for &old_id in &surviving_old {
                                if let Some(om) = self.nodes.get(&old_id) {
                                    group.remove(&om.widget);
                                }
                            }
                            for cw in child_widgets {
                                detach_from_parent(cw);
                                group.add(cw);
                            }
                        }
                    }
                }
            }
            "ActionRow" => {
                if let Some(row) = mounted.widget.downcast_ref::<adw::ActionRow>() {
                    let title = node.attr("title").unwrap_or("");
                    if row.title().as_str() != title {
                        row.set_title(title);
                    }
                    let sub = node.attr("subtitle").unwrap_or("");
                    if row.subtitle().as_deref().unwrap_or("") != sub {
                        row.set_subtitle(sub);
                    }
                    row.set_activatable(safe.presence_bool("activatable"));
                    if let NodeDynamicState::ActionRow {
                        ref mut prefix_icon,
                        ref mut prefix_icon_name,
                        ref mut child_slots,
                    } = mounted.dynamic
                    {
                        let desired_icon = node.attr("icon").map(str::to_owned);
                        if *prefix_icon_name != desired_icon {
                            if let Some(old_img) = prefix_icon.take() {
                                row.remove(&old_img);
                            }
                            if let Some(ref ic) = desired_icon {
                                let img = gtk4::Image::from_icon_name(ic);
                                row.add_prefix(&img);
                                *prefix_icon = Some(img);
                            }
                            *prefix_icon_name = desired_icon;
                        }
                        let desired_slots: Vec<(FyreNodeId, bool)> = child_ids
                            .iter()
                            .map(|&cid| {
                                let is_prefix = store
                                    .node(cid)
                                    .and_then(|c| c.attr("template"))
                                    .is_some_and(|t| t == "prefix");
                                (cid, is_prefix)
                            })
                            .collect();
                        if *child_slots != desired_slots {
                            for &(old_id, _) in child_slots.iter() {
                                if !desired_slots.iter().any(|(id, _)| *id == old_id)
                                    && let Some(om) = self.nodes.get(&old_id)
                                {
                                    row.remove(&om.widget);
                                }
                            }
                            for (&(cid, is_prefix), cw) in
                                desired_slots.iter().zip(child_widgets.iter())
                            {
                                if !child_slots.contains(&(cid, is_prefix)) {
                                    detach_from_parent(cw);
                                    if is_prefix {
                                        row.add_prefix(cw);
                                    } else {
                                        row.add_suffix(cw);
                                    }
                                }
                            }
                            *child_slots = desired_slots;
                        }
                    }
                }
            }
            "SwitchRow" => {
                if let Some(row) = mounted.widget.downcast_ref::<adw::SwitchRow>() {
                    row.set_title(node.attr("title").unwrap_or(""));
                    row.set_subtitle(node.attr("subtitle").unwrap_or(""));
                    let active = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_bool)
                        .unwrap_or_else(|| {
                            safe.explicit_bool(
                                "isOn",
                                safe.explicit_bool("checked", safe.presence_bool("active")),
                            )
                        });
                    if row.is_active() != active {
                        row.set_active(active);
                    }
                }
            }
            "ExpanderRow" => {
                if let Some(row) = mounted.widget.downcast_ref::<adw::ExpanderRow>() {
                    row.set_title(node.attr("title").unwrap_or(""));
                    row.set_subtitle(node.attr("subtitle").unwrap_or(""));
                    if children_changed {
                        for &old_id in &mounted.mounted_children {
                            if !child_ids.contains(&old_id)
                                && let Some(om) = self.nodes.get(&old_id)
                            {
                                row.remove(&om.widget);
                            }
                        }
                        for (&cid, cw) in child_ids.iter().zip(child_widgets.iter()) {
                            if !mounted.mounted_children.contains(&cid) {
                                detach_from_parent(cw);
                                row.add_row(cw);
                            }
                        }
                    }
                    let expanded = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_bool)
                        .unwrap_or_else(|| {
                            safe.explicit_bool("isExpanded", safe.presence_bool("expanded"))
                        });
                    if row.is_expanded() != expanded {
                        row.set_expanded(expanded);
                    }
                }
            }
            "StatusPage" | "ContentUnavailableView" => {
                if let Some(page) = mounted.widget.downcast_ref::<adw::StatusPage>() {
                    page.set_title(node.attr("title").unwrap_or(""));
                    page.set_description(node.attr("description"));
                    page.set_icon_name(node.attr("icon").or_else(|| node.attr("iconName")));
                    if children_changed {
                        if child_widgets.is_empty() {
                            page.set_child(None::<&gtk4::Widget>);
                            mounted.inner_box = None;
                        } else {
                            let bx = mounted.inner_box.get_or_insert_with(|| {
                                let b = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                                b.set_halign(gtk4::Align::Center);
                                page.set_child(Some(&b));
                                b
                            });
                            reconcile_box_children(bx, &[], child_widgets);
                        }
                    }
                }
            }
            "Banner" => {
                if let Some(banner) = mounted.widget.downcast_ref::<adw::Banner>() {
                    let title = node
                        .attr("title")
                        .map(str::to_owned)
                        .unwrap_or_else(|| store.text_content(node.id));
                    banner.set_title(&title);
                    banner.set_button_label(node.attr("buttonLabel"));
                    banner.set_revealed(safe.explicit_bool("revealed", true));
                }
            }
            "Toast" => {
                let title = node
                    .attr("title")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let revealed = safe.explicit_bool("revealed", true);
                if let NodeDynamicState::Toast { revealed: ref mut prev_rev, ref mut last_title } =
                    mounted.dynamic
                {
                    if revealed && (!*prev_rev || *last_title != title) && !title.is_empty() {
                        let toast = adw::Toast::new(&title);
                        if let Some(btn_lbl) = node.attr("buttonLabel") {
                            toast.set_button_label(Some(btn_lbl));
                        }
                        let timeout =
                            safe.non_negative_i32("timeout", 4, &mut attr_diags).unsigned_abs();
                        toast.set_timeout(timeout);
                        let emitter = self.emitter.clone();
                        let nid = node.id;
                        toast.connect_button_clicked(move |_| {
                            emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                                node_id: nid,
                            }));
                        });
                        self.toast_overlay.add_toast(toast);
                    }
                    *prev_rev = revealed;
                    *last_title = title;
                }
            }
            "HeaderBar" => {
                if let Some(bar) = mounted.widget.downcast_ref::<adw::HeaderBar>()
                    && let NodeDynamicState::HeaderBar { ref mut title_widget, ref mut child_slots } =
                        mounted.dynamic
                {
                    if let Some(title) = node.attr("title") {
                        let sub = node.attr("subtitle").unwrap_or("");
                        if let Some(tw) = title_widget
                            .as_ref()
                            .and_then(|w| w.downcast_ref::<adw::WindowTitle>())
                        {
                            tw.set_title(title);
                            tw.set_subtitle(sub);
                        } else {
                            let tw = adw::WindowTitle::new(title, sub);
                            bar.set_title_widget(Some(&tw));
                            *title_widget = Some(tw.upcast());
                        }
                    }
                    let desired: Vec<(FyreNodeId, String)> = child_ids
                        .iter()
                        .map(|&cid| {
                            let slot = store
                                .node(cid)
                                .and_then(|c| c.attr("template"))
                                .unwrap_or("end")
                                .to_owned();
                            (cid, slot)
                        })
                        .collect();
                    if *child_slots != desired {
                        for (old_id, _) in child_slots.iter() {
                            if !desired.iter().any(|(id, _)| id == old_id)
                                && let Some(om) = self.nodes.get(old_id)
                            {
                                bar.remove(&om.widget);
                            }
                        }
                        for ((cid, slot), cw) in desired.iter().zip(child_widgets.iter()) {
                            if !child_slots.iter().any(|(id, s)| id == cid && s == slot) {
                                detach_from_parent(cw);
                                match slot.as_str() {
                                    "start" => bar.pack_start(cw),
                                    "title" => {
                                        bar.set_title_widget(Some(cw));
                                        *title_widget = Some(cw.clone());
                                    }
                                    _ => bar.pack_end(cw),
                                }
                            }
                        }
                        *child_slots = desired;
                    }
                }
            }
            "NavigationStack" | "ScrollView" | "GroupBox" | "Popover" | "Menu" => {
                if node.tag == "GroupBox"
                    && let Some(frame) = mounted.widget.downcast_ref::<gtk4::Frame>()
                {
                    frame.set_label(node.attr("label").or_else(|| node.attr("title")));
                }
                if matches!(node.tag.as_str(), "Popover" | "Menu")
                    && let Some(mb) = mounted.widget.downcast_ref::<gtk4::MenuButton>()
                {
                    apply_menu_button_chrome(mb, node);
                }
                if children_changed
                    && let Some(ref inner) = mounted.inner_box
                {
                    reconcile_box_children(inner, &[], child_widgets);
                }
            }
            "NavigationSplitView" => {
                if let Some(split) = mounted.widget.downcast_ref::<adw::NavigationSplitView>()
                    && let NodeDynamicState::NavigationSplitView {
                        ref mut sidebar_id,
                        ref mut content_id,
                    } = mounted.dynamic
                {
                    let mut next_sidebar = None;
                    let mut next_content = None;
                    let mut next_sw = None;
                    let mut next_cw = None;
                    for (idx, (&cid, cw)) in child_ids.iter().zip(child_widgets.iter()).enumerate() {
                        let slot = store.node(cid).and_then(|c| c.attr("template"));
                        if slot == Some("sidebar") || (slot.is_none() && idx == 0) {
                            next_sidebar = Some(cid);
                            next_sw = Some(cw.clone());
                        } else {
                            next_content = Some(cid);
                            next_cw = Some(cw.clone());
                        }
                    }
                    if *sidebar_id != next_sidebar {
                        if let Some(sw) = next_sw {
                            detach_from_parent(&sw);
                            split.set_sidebar(Some(&adw::NavigationPage::new(&sw, "Sidebar")));
                        } else {
                            split.set_sidebar(None::<&adw::NavigationPage>);
                        }
                        *sidebar_id = next_sidebar;
                    }
                    if *content_id != next_content {
                        if let Some(cw) = next_cw {
                            detach_from_parent(&cw);
                            split.set_content(Some(&adw::NavigationPage::new(&cw, "Content")));
                        } else {
                            split.set_content(None::<&adw::NavigationPage>);
                        }
                        *content_id = next_content;
                    }
                }
            }
            "NavigationLink" => {
                if let Some(btn) = mounted.widget.downcast_ref::<gtk4::Button>() {
                    let label_text = node
                        .attr("title")
                        .or_else(|| node.attr("label"))
                        .map(str::to_owned)
                        .unwrap_or_else(|| store.text_content(node.id));
                    if btn.label().as_deref() != Some(label_text.as_str()) {
                        btn.set_label(&label_text);
                    }
                }
                if let NodeDynamicState::NavigationLink { ref dest, ref presentation } =
                    mounted.dynamic
                {
                    *dest.borrow_mut() = safe
                        .safe_url_for_context("destination", UrlContext::Navigation, &mut attr_diags)
                        .or_else(|| {
                            safe.safe_url_for_context("href", UrlContext::Navigation, &mut attr_diags)
                        });
                    *presentation.borrow_mut() = node.attr("presentation").map(str::to_owned);
                }
            }
            "TabView" => {
                if let Some(notebook) = mounted.widget.downcast_ref::<gtk4::Notebook>()
                    && let NodeDynamicState::TabView { ref tab_keys, ref mut tab_titles } =
                        mounted.dynamic
                {
                    let new_titles: Vec<String> = child_ids
                        .iter()
                        .map(|&cid| {
                            store
                                .node(cid)
                                .and_then(|c| c.attr("title").or_else(|| c.attr("id")))
                                .unwrap_or("Tab")
                                .to_owned()
                        })
                        .collect();
                    let new_keys: Vec<String> = child_ids
                        .iter()
                        .zip(new_titles.iter())
                        .map(|(&cid, title)| {
                            store
                                .node(cid)
                                .and_then(|c| c.attr("id"))
                                .unwrap_or(title)
                                .to_owned()
                        })
                        .collect();
                    if children_changed {
                        while notebook.n_pages() > 0 {
                            notebook.remove_page(Some(0));
                        }
                        for (cw, title) in child_widgets.iter().zip(new_titles.iter()) {
                            detach_from_parent(cw);
                            notebook.append_page(cw, Some(&gtk4::Label::new(Some(title))));
                        }
                    } else if *tab_titles != new_titles {
                        for (idx, (cw, title)) in
                            child_widgets.iter().zip(new_titles.iter()).enumerate()
                        {
                            if tab_titles.get(idx) != Some(title) {
                                notebook.set_tab_label_text(cw, title);
                            }
                        }
                    }
                    *tab_keys.borrow_mut() = new_keys.clone();
                    *tab_titles = new_titles;
                    if let Some(sel) = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_selection)
                        .or_else(|| node.attr("selection"))
                        && let Some(pos) = new_keys.iter().position(|id| id == sel)
                    {
                        #[allow(clippy::cast_possible_truncation)]
                        let target = pos as u32;
                        if notebook.current_page() != Some(target) {
                            notebook.set_current_page(Some(target));
                        }
                    }
                }
            }
            "List" | "LazyVStack" => {
                if let NodeDynamicState::VirtualList {
                    ref model,
                    ref selection,
                    ref row_keys,
                    ref row_node_ids,
                    ref mut last_rows,
                    ref mut last_subtree_sig,
                } = mounted.dynamic
                {
                    let new_sig = compute_virtual_subtree_sig(store, node);
                    if new_sig != *last_subtree_sig {
                        let new_rows = collect_virtual_list_rows(store, node);
                        sync_virtual_list_model(model, row_keys, row_node_ids, last_rows, new_rows);
                        *last_subtree_sig = new_sig;
                    }
                    sync_virtual_selection(node, selection, row_keys);
                }
            }
            "Table" => {
                if let NodeDynamicState::Table {
                    ref header_box,
                    ref model,
                    ref selection,
                    ref row_keys,
                    ref row_node_ids,
                    ref mut col_titles,
                    ref mut last_rows,
                    ref mut last_subtree_sig,
                } = mounted.dynamic
                {
                    let new_sig = compute_virtual_subtree_sig(store, node);
                    if new_sig != *last_subtree_sig {
                        let desired_cols = collect_table_column_titles(store, node);
                        if *col_titles != desired_cols {
                            while let Some(c) = header_box.first_child() {
                                header_box.remove(&c);
                            }
                            *col_titles =
                                self.populate_table_header_box(header_box, store, node);
                        }
                        let new_rows = collect_virtual_table_rows(store, node);
                        sync_virtual_list_model(model, row_keys, row_node_ids, last_rows, new_rows);
                        *last_subtree_sig = new_sig;
                    }
                    sync_virtual_selection(node, selection, row_keys);
                }
            }
            "DisclosureGroup" => {
                if let Some(exp) = mounted.widget.downcast_ref::<gtk4::Expander>() {
                    exp.set_label(node.attr("label"));
                    let expanded = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_bool)
                        .unwrap_or_else(|| {
                            safe.explicit_bool("isExpanded", safe.presence_bool("expanded"))
                        });
                    if exp.is_expanded() != expanded {
                        exp.set_expanded(expanded);
                    }
                }
                if children_changed
                    && let Some(ref inner) = mounted.inner_box
                {
                    reconcile_box_children(inner, &[], child_widgets);
                }
            }
            "Dialog" => {
                let heading = node.attr("heading").or_else(|| node.attr("title"));
                let body = node.attr("body");
                if let Some(alert) = self.alert_dialogs.get(&node.id) {
                    alert.set_heading(heading);
                    alert.set_body(body.unwrap_or(""));
                }
                mounted.widget.set_visible(safe.explicit_bool("open", false));
            }
            "Modal" => {
                if let Some(modal_box) = mounted.widget.downcast_ref::<gtk4::Box>() {
                    let is_open = if node.attr("is-presented").is_some() {
                        safe.explicit_bool("is-presented", false)
                    } else {
                        safe.explicit_bool("open", true)
                    };
                    modal_box.set_visible(is_open);
                    update_modal_header(node, &mut mounted.header_labels);
                    reconcile_box_children(modal_box, &mounted.header_labels, child_widgets);
                }
            }
            "Spacer" => {
                if node.attr("minLength").is_some() {
                    let min_l = safe.non_negative_i32("minLength", 0, &mut attr_diags);
                    mounted.widget.set_size_request(min_l, min_l);
                }
            }
            "Text" | "Label" | "Heading" | "Title" | "Badge" => {
                if let Some(lbl) = mounted.widget.downcast_ref::<gtk4::Label>() {
                    let raw_text = node
                        .attr("text")
                        .map(str::to_owned)
                        .unwrap_or_else(|| store.text_content(node.id));
                    let display_text = substitute_lifecycle_context(node, &raw_text, lifecycle_ctx);
                    if lbl.text().as_str() != display_text {
                        lbl.set_text(&display_text);
                    }
                    lbl.set_wrap(safe.explicit_bool("wrap", true));
                    lbl.set_selectable(safe.presence_bool("selectable"));
                }
            }
            "Button" => {
                if let Some(btn) = mounted.widget.downcast_ref::<gtk4::Button>() {
                    apply_button_chrome(btn, store, node);
                }
                if let NodeDynamicState::Button { ref offline_action } = mounted.dynamic {
                    *offline_action.borrow_mut() = node.attr("action").map(str::to_owned);
                }
            }
            "Link" => {
                let valid_uri_opt = resolve_link_url(&safe, &mut attr_diags);
                let display_uri = valid_uri_opt.as_deref().unwrap_or("");
                if let Some(link) = mounted.widget.downcast_ref::<gtk4::LinkButton>() {
                    if link.uri().as_str() != display_uri {
                        link.set_uri(display_uri);
                    }
                    let label_text = node
                        .attr("label")
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            let txt = store.text_content(node.id);
                            if txt.is_empty() {
                                display_uri.to_owned()
                            } else {
                                txt
                            }
                        });
                    if link.label().as_deref() != Some(label_text.as_str()) {
                        link.set_label(&label_text);
                    }
                }
                if let NodeDynamicState::Link { ref valid_uri, ref presentation } = mounted.dynamic
                {
                    *valid_uri.borrow_mut() = valid_uri_opt;
                    *presentation.borrow_mut() = node.attr("presentation").map(str::to_owned);
                }
            }
            "Toggle" => {
                let is_on = read_toggle_checked(node, &safe);
                if let NodeDynamicState::Toggle { ref switch, ref label } = mounted.dynamic {
                    if switch.is_active() != is_on {
                        switch.set_active(is_on);
                    }
                    if let Some(lbl) = label {
                        let txt = node
                            .attr("label")
                            .map(str::to_owned)
                            .unwrap_or_else(|| store.text_content(node.id));
                        if lbl.text().as_str() != txt {
                            lbl.set_text(&txt);
                        }
                    }
                }
            }
            "Checkbox" => {
                if let Some(cb) = mounted.widget.downcast_ref::<gtk4::CheckButton>() {
                    let lbl = node
                        .attr("label")
                        .map(str::to_owned)
                        .unwrap_or_else(|| store.text_content(node.id));
                    if cb.label().as_deref() != Some(lbl.as_str()) {
                        cb.set_label(Some(&lbl));
                    }
                    let checked = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_bool)
                        .unwrap_or_else(|| safe.presence_bool("checked"));
                    if cb.is_active() != checked {
                        cb.set_active(checked);
                    }
                    cb.set_inconsistent(safe.presence_bool("inconsistent"));
                }
            }
            "Slider" => {
                if let Some(scale) = mounted.widget.downcast_ref::<gtk4::Scale>() {
                    let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                    let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                    if let NodeDynamicState::Slider { ref bounds } = mounted.dynamic {
                        let prev = bounds.get();
                        if (prev.0 - min_v).abs() > 1e-6
                            || (prev.1 - max_v).abs() > 1e-6
                            || (prev.2 - step).abs() > 1e-6
                        {
                            let adj = scale.adjustment();
                            adj.set_lower(min_v);
                            adj.set_upper(max_v);
                            adj.set_step_increment(step);
                            bounds.set((min_v, max_v, step));
                        }
                    }
                    let val = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_number)
                        .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                        .clamp(min_v, max_v);
                    if (scale.value() - val).abs() > 1e-6 {
                        scale.set_value(val);
                    }
                }
            }
            "Stepper" => {
                if let Some(spin) = mounted.widget.downcast_ref::<gtk4::SpinButton>() {
                    let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                    let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                    if let NodeDynamicState::Stepper { ref bounds } = mounted.dynamic {
                        let prev = bounds.get();
                        if (prev.0 - min_v).abs() > 1e-6
                            || (prev.1 - max_v).abs() > 1e-6
                            || (prev.2 - step).abs() > 1e-6
                        {
                            spin.set_range(min_v, max_v);
                            spin.set_increments(step, step * 5.0);
                            bounds.set((min_v, max_v, step));
                        }
                    }
                    let val = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_number)
                        .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                        .clamp(min_v, max_v);
                    if (spin.value() - val).abs() > 1e-6 {
                        spin.set_value(val);
                    }
                }
            }
            "Picker" => {
                if let Some(dd) = mounted.widget.downcast_ref::<gtk4::DropDown>()
                    && let NodeDynamicState::Picker { ref options } = mounted.dynamic
                {
                    let new_opts = parse_picker_options(node);
                    if *options.borrow() != new_opts {
                        let refs: Vec<&str> = new_opts.iter().map(String::as_str).collect();
                        dd.set_model(Some(&gtk4::StringList::new(&refs)));
                        *options.borrow_mut() = new_opts.clone();
                    }
                    if let Some(sel) = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_selection)
                        .or_else(|| node.attr("selection"))
                        && let Some(idx) = new_opts.iter().position(|o| o == sel)
                    {
                        #[allow(clippy::cast_possible_truncation)]
                        let target = idx as u32;
                        if dd.selected() != target {
                            dd.set_selected(target);
                        }
                    }
                }
            }
            "TextField" => {
                if let Some(entry) = mounted.widget.downcast_ref::<gtk4::Entry>() {
                    entry.set_placeholder_text(node.attr("placeholder"));
                    let fallback = node.attr("value").unwrap_or("");
                    if let Some((val, sel_start_utf16)) = self.reconcile_text_draft(node, fallback)
                        && entry.text().as_str() != val
                    {
                        let pos = sel_start_utf16.map_or_else(
                            || entry.position(),
                            |u16_off| utf16_offset_to_char_pos(&val, u16_off),
                        );
                        entry.set_text(&val);
                        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                        let max_pos = val.chars().count() as i32;
                        entry.set_position(pos.clamp(0, max_pos));
                    }
                }
            }
            "SecureField" => {
                if let Some(pw) = mounted.widget.downcast_ref::<gtk4::PasswordEntry>() {
                    pw.set_show_peek_icon(safe.explicit_bool("showPeekIcon", true));
                    pw.set_placeholder_text(node.attr("placeholder"));
                    let fallback = node.attr("value").unwrap_or("");
                    if let Some((val, _)) = self.reconcile_text_draft(node, fallback)
                        && pw.text().as_str() != val
                    {
                        pw.set_text(&val);
                    }
                }
            }
            "TextEditor" => {
                if let Some(tv) = mounted.widget.downcast_ref::<gtk4::TextView>() {
                    let fallback = node
                        .attr("value")
                        .map(str::to_owned)
                        .unwrap_or_else(|| store.text_content(node.id));
                    if let Some((val, _)) = self.reconcile_text_draft(node, &fallback) {
                        let buf = tv.buffer();
                        let cur = buf.text(&buf.start_iter(), &buf.end_iter(), false);
                        if cur.as_str() != val {
                            buf.set_text(&val);
                        }
                    }
                }
            }
            "SearchBar" => {
                if let Some(se) = mounted.widget.downcast_ref::<gtk4::SearchEntry>() {
                    se.set_placeholder_text(node.attr("placeholder"));
                    let fallback = node.attr("value").unwrap_or("");
                    if let Some((val, _)) = self.reconcile_text_draft(node, fallback)
                        && se.text().as_str() != val
                    {
                        se.set_text(&val);
                        if let NodeDynamicState::SearchBar { ref last_emitted } = mounted.dynamic {
                            *last_emitted.borrow_mut() = val;
                        }
                    }
                }
            }
            "ColorPicker" => {
                if let Some(btn) = mounted.widget.downcast_ref::<gtk4::ColorDialogButton>() {
                    let color_str = node
                        .control_state
                        .as_ref()
                        .and_then(control_state_as_color)
                        .or_else(|| node.attr("value"))
                        .unwrap_or("#3584e4");
                    if let Ok(rgba) = gdk::RGBA::parse(color_str)
                        && btn.rgba() != rgba
                    {
                        btn.set_rgba(&rgba);
                    }
                }
            }
            "DatePicker" => {
                if let Some(cal) = mounted.widget.downcast_ref::<gtk4::Calendar>() {
                    sync_calendar_date(cal, node);
                }
            }
            "ProgressView" => {
                if let Some(pb) = mounted.widget.downcast_ref::<gtk4::ProgressBar>() {
                    apply_progress_view(pb, node, &safe, &mut attr_diags);
                }
            }
            "Gauge" => {
                if let Some(lb) = mounted.widget.downcast_ref::<gtk4::LevelBar>() {
                    let (min_v, max_v) = safe.closed_range(0.0, 1.0, &mut attr_diags);
                    lb.set_min_value(min_v);
                    lb.set_max_value(max_v.max(min_v + 0.001));
                    let val = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_number)
                        .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                        .clamp(min_v, max_v);
                    lb.set_value(val);
                }
            }
            "Spinner" => {
                if let Some(sp) = mounted.widget.downcast_ref::<gtk4::Spinner>() {
                    mounted.spinner_requested =
                        safe.explicit_bool("spinning", safe.explicit_bool("active", true));
                    sp.set_spinning(mounted.spinner_requested && !reduced_motion);
                }
            }
            "Canvas" | "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" => {
                if let Some(area) = mounted.widget.downcast_ref::<gtk4::DrawingArea>() {
                    let (w, h, next_spec) = compute_shape_spec(node, style, &safe, &mut attr_diags);
                    area.set_content_width(w);
                    area.set_content_height(h);
                    if let NodeDynamicState::Shape { ref spec } = mounted.dynamic {
                        *spec.borrow_mut() = next_spec;
                    }
                    area.queue_draw();
                }
            }
            "Image" => {
                if let Some(img) = mounted.widget.downcast_ref::<gtk4::Image>() {
                    if let Some(icon) = node.attr("icon").or_else(|| node.attr("iconName")) {
                        img.set_icon_name(Some(icon));
                    }
                    if node.attr("pixelSize").is_some() {
                        let px = safe.non_negative_i32("pixelSize", 24, &mut attr_diags);
                        img.set_pixel_size(px);
                    }
                } else if let Some(pic) = mounted.widget.downcast_ref::<gtk4::Picture>() {
                    apply_picture_style(pic, style);
                    if let Some(src) = safe.safe_url("src", true, &mut attr_diags)
                        && !src.is_empty()
                    {
                        pic.set_filename(Some(src));
                    }
                }
            }
            "AsyncImage" => {
                if let Some(container) = mounted.widget.downcast_ref::<gtk4::Box>() {
                    let phase = async_phase.unwrap_or(AsyncImagePhase::Empty);
                    let next_sig = async_phase_signature(&phase);
                    let sig_changed = match mounted.dynamic {
                        NodeDynamicState::AsyncImage { ref phase_sig } => *phase_sig != next_sig,
                        _ => true,
                    };
                    if sig_changed || children_changed {
                        self.populate_async_image_box(
                            container,
                            node,
                            style,
                            &phase,
                            child_widgets.first(),
                            reduced_motion,
                        );
                        mounted.dynamic = NodeDynamicState::AsyncImage { phase_sig: next_sig };
                    }
                }
            }
            _ => {
                if let Some(fallback) = mounted.widget.downcast_ref::<gtk4::Box>()
                    && children_changed
                {
                    reconcile_box_children(fallback, &[], child_widgets);
                }
            }
        }

        mounted.mounted_children = child_ids.to_vec();
        self.diagnostics.extend(attr_diags);
    }

    fn reconcile_text_draft(
        &self,
        node: &FyreNode,
        fallback_value: &str,
    ) -> Option<(String, Option<i32>)> {
        let mut drafts = self.emitter.text_drafts.borrow_mut();
        let draft = drafts
            .entry(node.id)
            .or_insert_with(|| FyreTextDraftState::new(fallback_value));
        if let Some(ref state) = node.control_state {
            match draft.reconcile_server_state(state, node.acknowledged_edit_revision) {
                DraftReconcileAction::ApplyAuthoritative => {
                    let val = state.as_text().unwrap_or(fallback_value).to_owned();
                    let sel_start = match state {
                        FyreControlState::Text { selection_start, .. } => *selection_start,
                        _ => None,
                    };
                    Some((val, sel_start))
                }
                DraftReconcileAction::IgnoreStaleEcho
                | DraftReconcileAction::PreserveCursorAndIme => None,
            }
        } else {
            draft.draft_text = fallback_value.to_owned();
            Some((fallback_value.to_owned(), None))
        }
    }

    fn populate_table_header_box(
        &mut self,
        header_box: &gtk4::Box,
        store: &FyreNodeStore,
        node: &FyreNode,
    ) -> Vec<String> {
        let mut col_titles = Vec::new();
        let mut col_count = 0usize;
        for &cid in &node.child_ids {
            let Some(child) = store.node(cid) else { continue };
            if child.tag == "TableColumn" {
                if col_count >= 16 {
                    self.diagnostics.push(
                        FyreDiagnostic::warning(
                            diag_codes::VIEW_CONSTRAINT,
                            "Table exceeded 16 column display cap; truncating extra columns.",
                        )
                        .with_node(node.id),
                    );
                    continue;
                }
                let title = child.attr("title").unwrap_or("").to_owned();
                let hdr = gtk4::Label::new(Some(&title));
                hdr.add_css_class("heading");
                hdr.set_xalign(0.0);
                hdr.set_hexpand(true);
                header_box.append(&hdr);
                col_titles.push(title);
                col_count += 1;
            }
        }
        col_titles
    }

    fn populate_async_image_box(
        &self,
        container: &gtk4::Box,
        node: &FyreNode,
        style: &ResolvedGtkStyle,
        phase: &AsyncImagePhase,
        slot_widget: Option<&gtk4::Widget>,
        reduced_motion: bool,
    ) {
        while let Some(c) = container.first_child() {
            container.remove(&c);
        }
        match phase {
            AsyncImagePhase::Empty => {
                if let Some(sw) = slot_widget {
                    detach_from_parent(sw);
                    container.append(sw);
                } else {
                    let sp = gtk4::Spinner::new();
                    sp.set_spinning(!reduced_motion);
                    container.append(&sp);
                }
            }
            AsyncImagePhase::Success(cached) => {
                let pic = gtk4::Picture::new();
                apply_picture_style(&pic, style);
                if let Some(tex) = self.image_loader.cached_gdk_texture(&cached.url, &cached.bytes) {
                    pic.set_paintable(Some(&tex));
                }
                #[allow(clippy::cast_possible_wrap)]
                let req_w = style.width_request.unwrap_or_else(|| cached.width.min(520) as i32);
                #[allow(clippy::cast_possible_wrap)]
                let req_h = style.height_request.unwrap_or_else(|| cached.height.min(200) as i32);
                pic.set_size_request(req_w.max(32), req_h.max(32));
                pic.set_halign(gtk4::Align::Start);
                container.append(&pic);
                if let Some(sw) = slot_widget {
                    detach_from_parent(sw);
                    container.append(sw);
                }
            }
            AsyncImagePhase::Failure(_) => {
                if let Some(sw) = slot_widget {
                    detach_from_parent(sw);
                    container.append(sw);
                } else {
                    let alt = node.attr("alt").unwrap_or("Image unavailable");
                    container.append(&gtk4::Label::new(Some(alt)));
                }
            }
        }
    }

    fn apply_common_widget_props(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        mounted: &mut MountedNode,
        style: &ResolvedGtkStyle,
        default_aria_role: Option<&str>,
    ) {
        let widget = &mounted.widget;

        // Diff CSS classes cleanly without clobbering widget-intrinsic classes
        let scoped_class = format!("fyre-n-{}", node.id.0);
        let mut desired_classes = vec![scoped_class];
        if let Some(raw_cls) = node.attr("class") {
            for c in raw_cls.split_whitespace() {
                if crate::modifiers::is_safe_css_class(c)
                    && !desired_classes.iter().any(|x| x == c)
                {
                    desired_classes.push(c.to_owned());
                }
            }
        }
        for c in &style.css_classes {
            if !desired_classes.iter().any(|x| x == c) {
                desired_classes.push(c.clone());
            }
        }
        for old_c in &mounted.applied_classes {
            if !desired_classes.iter().any(|x| x == old_c) {
                widget.remove_css_class(old_c);
            }
        }
        for new_c in &desired_classes {
            if !mounted.applied_classes.iter().any(|x| x == new_c) {
                widget.add_css_class(new_c);
            }
        }
        mounted.applied_classes = desired_classes;

        // Incremental per-node scoped GTK 4 CssProvider update (NEVER reloads entire app stylesheet!)
        let css_rule = style.compile_scoped_css(node.id);
        let prev_css = self.node_css.get(&node.id).map(String::as_str).unwrap_or("");
        if css_rule != prev_css {
            if css_rule.is_empty() {
                self.node_css.remove(&node.id);
                self.remove_node_css_provider(node.id);
            } else {
                self.update_node_css_provider(node.id, &css_rule);
                self.node_css.insert(node.id, css_rule);
            }
        }

        // One-way `sheet` / `full_screen_cover` modifier presentation (`SPEC.md` §11.1 — ZERO $binding!)
        self.reconcile_modal_modifier(store, node, style);

        // Direct layout properties
        if let Some(m) = style.margin_top {
            widget.set_margin_top(m);
        }
        if let Some(m) = style.margin_bottom {
            widget.set_margin_bottom(m);
        }
        if let Some(m) = style.margin_start {
            widget.set_margin_start(m);
        }
        if let Some(m) = style.margin_end {
            widget.set_margin_end(m);
        }
        if style.width_request.is_some() || style.height_request.is_some() {
            let mut w = style.width_request.unwrap_or(-1);
            let mut h = style.height_request.unwrap_or(-1);
            if let Some(mw) = style.max_width
                && w > mw
            {
                w = mw;
            }
            if let Some(mh) = style.max_height
                && h > mh
            {
                h = mh;
            }
            widget.set_size_request(w, h);
        }
        if let Some(h) = style.hexpand {
            widget.set_hexpand(h);
        }
        if let Some(v) = style.vexpand {
            widget.set_vexpand(v);
        }
        if let Some(ha) = style.halign {
            widget.set_halign(ha.to_gtk());
        }
        if let Some(va) = style.valign {
            widget.set_valign(va.to_gtk());
        }

        // Native text alignment mapping (no invalid GTK 4 CSS `text-align`)
        if let Some(ta) = style.text_align {
            apply_text_align(widget, ta);
        }
        // Native max_width mapping for Label & Clamp (no invalid GTK 4 CSS `max-width`)
        if let Some(mw) = style.max_width {
            if let Some(clamp) = widget.downcast_ref::<adw::Clamp>() {
                clamp.set_maximum_size(mw.max(64));
            } else if let Some(lbl) = widget.downcast_ref::<gtk4::Label>() {
                lbl.set_wrap(true);
                lbl.set_max_width_chars((mw / 8).max(1));
            }
        }

        // Single-application opacity (GTK 4 quantizes widget opacity to 8-bit alpha = 1/255)
        let target_opacity = style.opacity.unwrap_or(1.0);
        if (widget.opacity() - target_opacity).abs() > 0.005 {
            widget.set_opacity(target_opacity);
        }

        widget.set_tooltip_text(style.tooltip.as_deref());

        if let Some(vis) = style.visible {
            widget.set_visible(vis);
        }

        // Cursor modifier (`gdk::Cursor::from_name`)
        if let Some(ref cur_name) = style.cursor {
            let gtk_name = normalize_cursor_name(cur_name);
            let cursor = gdk::Cursor::from_name(gtk_name, None);
            widget.set_cursor(cursor.as_ref());
        } else {
            widget.set_cursor(None);
        }

        let disabled = node.interaction_states.contains(FyreInteractionStates::DISABLED)
            || style.sensitive == Some(false);
        widget.set_sensitive(!disabled);

        // WAI-ARIA mapping (`SPEC.md` §10.4) — properties & states ONLY (never spams announce)
        let aria = AriaMetadata::from_attributes(&node.attributes, default_aria_role);
        apply_aria_to_widget(widget, &aria, None, None);

        // Live-region announcement strictly gated on actual text change!
        if let Some(live) = aria.live {
            let text_fallback = store.text_content(node.id);
            let effective_msg = aria
                .label
                .as_deref()
                .or(aria.description.as_deref())
                .or((!text_fallback.trim().is_empty()).then_some(text_fallback.as_str()));
            if let Some(msg) = effective_msg {
                let changed = self
                    .last_announced
                    .get(&node.id)
                    .is_none_or(|prev| prev != msg);
                if changed {
                    self.last_announced.insert(node.id, msg.to_owned());
                    announce_aria_live(widget, live, msg);
                    self.announce_count += 1;
                }
            }
        }

        // Update dynamic modifier event names
        *mounted.on_click_event.borrow_mut() = style.on_click_event.clone();
        *mounted.on_hover_event.borrow_mut() = style.on_hover_event.clone();

        // Attach `GestureClick` ONLY when `on_click` modifier is present
        if style.on_click_event.is_some() && !mounted.has_click_ctrl {
            let click_ctrl = gtk4::GestureClick::new();
            let emitter = self.emitter.clone();
            let ev_name = Rc::clone(&mounted.on_click_event);
            let nid = node.id;
            click_ctrl.connect_released(move |_, _, _, _| {
                if let Some(ref name) = *ev_name.borrow() {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                        node_id: nid,
                        name: name.clone(),
                        detail_json: None,
                    }));
                }
            });
            widget.add_controller(click_ctrl);
            mounted.has_click_ctrl = true;
        }

        // Attach `EventControllerMotion` ONLY when `on_hover` modifier or hover attribute is present!
        let needs_hover = style.on_hover_event.is_some()
            || node.attributes.contains_key("onHover")
            || node.attributes.contains_key("onhover")
            || node.resolved_styles.iter().any(|s| s.contains("on_hover"));
        if needs_hover && !mounted.has_motion_ctrl {
            let motion_ctrl = gtk4::EventControllerMotion::new();
            {
                let emitter = self.emitter.clone();
                let ev_name = Rc::clone(&mounted.on_hover_event);
                let nid = node.id;
                motion_ctrl.connect_enter(move |_, _, _| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Hover {
                        node_id: nid,
                        is_hovering: true,
                    }));
                    if let Some(ref name) = *ev_name.borrow() {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                            node_id: nid,
                            name: name.clone(),
                            detail_json: Some("{\"hovering\":true}".to_owned()),
                        }));
                    }
                });
            }
            {
                let emitter = self.emitter.clone();
                let ev_name = Rc::clone(&mounted.on_hover_event);
                let nid = node.id;
                motion_ctrl.connect_leave(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Hover {
                        node_id: nid,
                        is_hovering: false,
                    }));
                    if let Some(ref name) = *ev_name.borrow() {
                        emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                            node_id: nid,
                            name: name.clone(),
                            detail_json: Some("{\"hovering\":false}".to_owned()),
                        }));
                    }
                });
            }
            widget.add_controller(motion_ctrl);
            mounted.has_motion_ctrl = true;
        }

        // Attach `EventControllerFocus` & `EventControllerKey` ONLY to focusable interactive widgets
        let is_interactive = is_interactive_tag(&node.tag) || node.attr("tabindex").is_some();
        if is_interactive && !mounted.has_focus_ctrl {
            let focus_ctrl = gtk4::EventControllerFocus::new();
            {
                let emitter = self.emitter.clone();
                let nid = node.id;
                focus_ctrl.connect_enter(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Focus {
                        node_id: Some(nid),
                    }));
                });
            }
            {
                let emitter = self.emitter.clone();
                focus_ctrl.connect_leave(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Focus {
                        node_id: None,
                    }));
                });
            }
            widget.add_controller(focus_ctrl);
            mounted.has_focus_ctrl = true;
        }
        if is_interactive && !mounted.has_key_ctrl {
            let key_ctrl = gtk4::EventControllerKey::new();
            let emitter = self.emitter.clone();
            let nid = node.id;
            key_ctrl.connect_key_pressed(move |_, keyval, keycode, state| {
                let key_name = keyval.name().map(|g| g.to_string()).unwrap_or_default();
                emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::Key {
                    node_id: Some(nid),
                    key: key_name,
                    code: format!("Key{keycode}"),
                    is_down: true,
                    modifiers: state.bits(),
                }));
                glib::Propagation::Proceed
            });
            widget.add_controller(key_ctrl);
            mounted.has_key_ctrl = true;
        }
    }

    fn apply_aria_relations(&self, store: &FyreNodeStore) {
        for (&nid, mounted) in &self.nodes {
            let Some(node) = store.node(nid) else { continue };
            let aria = AriaMetadata::from_attributes(&node.attributes, None);
            let labelled_target = aria
                .labelled_by
                .as_deref()
                .and_then(|xml_id| store.find_by_xml_id(xml_id))
                .and_then(|target_id| self.nodes.get(&target_id))
                .map(|m| &m.widget);
            let described_target = aria
                .described_by
                .as_deref()
                .and_then(|xml_id| store.find_by_xml_id(xml_id))
                .and_then(|target_id| self.nodes.get(&target_id))
                .map(|m| &m.widget);
            if labelled_target.is_some() || described_target.is_some() {
                apply_aria_relations_only(&mounted.widget, labelled_target, described_target);
            }
        }
    }

    /// Applies `RenderOp::ScrollTo` and `RenderOp::ScrollIntoView` commands to mounted widgets.
    pub fn apply_scroll_commands(&self, commands: &[PendingScrollCommand], _reduced_motion: bool) {
        for cmd in commands {
            match cmd {
                PendingScrollCommand::ScrollTo { node_id, x, y, .. } => {
                    if let Some(m) = self.nodes.get(node_id)
                        && let Some(sw) = m.widget.downcast_ref::<gtk4::ScrolledWindow>()
                    {
                        sw.hadjustment().set_value(*x);
                        sw.vadjustment().set_value(*y);
                    }
                }
                PendingScrollCommand::ScrollIntoView { node_id, .. } => {
                    if let Some(m) = self.nodes.get(node_id) {
                        let w = &m.widget;
                        let mut ancestor = w.parent();
                        while let Some(a) = ancestor {
                            if let Some(sw) = a.downcast_ref::<gtk4::ScrolledWindow>() {
                                if let Some(bounds) = w.compute_bounds(sw) {
                                    sw.vadjustment().set_value(f64::from(bounds.y()));
                                }
                                break;
                            }
                            ancestor = a.parent();
                        }
                    }
                }
            }
        }
    }

    fn reconcile_modal_modifier(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        style: &ResolvedGtkStyle,
    ) {
        let Some(ref spec) = style.modal_presentation else {
            if let Some(dlg) = self.modal_dialogs.remove(&node.id)
                && dlg.parent().is_some()
            {
                dlg.close();
            }
            return;
        };

        if spec.is_presented {
            if !self.modal_dialogs.contains_key(&node.id) {
                let dlg = adw::Dialog::builder()
                    .follows_content_size(!spec.full_screen)
                    .build();
                if spec.full_screen {
                    dlg.set_content_width(1280);
                    dlg.set_content_height(800);
                }
                let content = gtk4::Box::new(gtk4::Orientation::Vertical, 10);
                content.set_margin_top(16);
                content.set_margin_bottom(16);
                content.set_margin_start(16);
                content.set_margin_end(16);
                if let Some(title) = node.attr("title") {
                    dlg.set_title(title);
                }
                let body_text = spec
                    .slot
                    .as_deref()
                    .and_then(|slot_name| find_slot_child(store, node, slot_name))
                    .map(|sid| store.text_content(sid))
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| {
                        if spec.full_screen {
                            "Full Screen Cover".to_owned()
                        } else {
                            "Sheet".to_owned()
                        }
                    });
                let lbl = gtk4::Label::new(Some(&body_text));
                lbl.set_wrap(true);
                lbl.set_xalign(0.0);
                content.append(&lbl);
                dlg.set_child(Some(&content));

                let emitter = self.emitter.clone();
                let nid = node.id;
                dlg.connect_closed(move |_| {
                    emitter.emit(GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                        node_id: nid,
                        name: "dismiss".to_owned(),
                        detail_json: None,
                    }));
                });

                if let Some(win) = find_active_mapped_window() {
                    dlg.present(Some(&win));
                }
                self.modal_dialogs.insert(node.id, dlg);
            }
        } else if let Some(dlg) = self.modal_dialogs.remove(&node.id)
            && dlg.parent().is_some()
        {
            dlg.close();
        }
    }

    /// Publishes live bounding frames & scroll metrics from `widget.compute_bounds()` into
    /// `GeometrySnapshot` in deterministic pre-order (`SPEC.md` §3.6 & §10.4) using an O(N)
    /// bottom-up text content pass.
    pub fn sync_geometry(&self, store: &FyreNodeStore, geometry: &GeometrySnapshot) {
        let all_texts = store.compute_all_text_contents(&self.paint_order);
        self.sync_geometry_with_texts(&all_texts, geometry);
    }

    fn sync_geometry_with_texts(
        &self,
        all_texts: &HashMap<FyreNodeId, String>,
        geometry: &GeometrySnapshot,
    ) {
        geometry.reset();
        for (z_idx, &nid) in self.paint_order.iter().enumerate() {
            let Some(mounted) = self.nodes.get(&nid) else { continue };
            let txt = all_texts.get(&nid).map_or("", String::as_str);
            publish_widget_geometry(
                &self.root_container,
                nid,
                &mounted.widget,
                z_idx,
                txt,
                geometry,
            );
        }
    }

    fn schedule_post_layout_sync(
        &self,
        precomputed_texts: Option<&HashMap<FyreNodeId, String>>,
        scroll_commands: &[PendingScrollCommand],
        geometry_arc: Option<Arc<GeometrySnapshot>>,
    ) {
        if !scroll_commands.is_empty() {
            self.deferred_scroll_cmds
                .borrow_mut()
                .extend_from_slice(scroll_commands);
        }
        if let Some(arc) = geometry_arc {
            *self.deferred_geometry_target.borrow_mut() = Some(arc);
            let mut entries = self.deferred_geometry.borrow_mut();
            entries.clear();
            entries.reserve(self.paint_order.len());
            for &nid in &self.paint_order {
                if let Some(m) = self.nodes.get(&nid) {
                    let txt = precomputed_texts
                        .and_then(|map| map.get(&nid))
                        .cloned()
                        .unwrap_or_default();
                    entries.push(DeferredGeometryEntry {
                        node_id: nid,
                        widget: m.widget.clone(),
                        text: txt,
                    });
                }
            }
        }

        if self.deferred_geometry_target.borrow().is_none()
            && self.deferred_scroll_cmds.borrow().is_empty()
        {
            return;
        }
        self.post_layout_scheduled.set(true);
        self.root_container.queue_draw();

        // Fallback idle flush for cases where layout already settled with no pending paint.
        let root_weak = self.root_container.downgrade();
        let sched = Rc::clone(&self.post_layout_scheduled);
        let geom_entries = Rc::clone(&self.deferred_geometry);
        let geom_target = Rc::clone(&self.deferred_geometry_target);
        let scroll_cmds = Rc::clone(&self.deferred_scroll_cmds);
        glib::timeout_add_local_once(std::time::Duration::from_millis(25), move || {
            if !sched.get() {
                return;
            }
            if let Some(root_w) = root_weak.upgrade()
                && root_w.height() > 0
            {
                sched.set(false);
                flush_deferred_post_layout(&root_w, &geom_entries, &geom_target, &scroll_cmds);
            }
        });
    }
}

fn flush_deferred_post_layout(
    root_w: &gtk4::Box,
    geom_entries: &Rc<RefCell<Vec<DeferredGeometryEntry>>>,
    geom_target: &Rc<RefCell<Option<Arc<GeometrySnapshot>>>>,
    scroll_cmds: &Rc<RefCell<Vec<PendingScrollCommand>>>,
) {
    let cmds = std::mem::take(&mut *scroll_cmds.borrow_mut());
    let entries = geom_entries.borrow();
    if !cmds.is_empty() {
        for cmd in &cmds {
            match cmd {
                PendingScrollCommand::ScrollTo { node_id, x, y, .. } => {
                    if let Some(entry) = entries.iter().find(|e| e.node_id == *node_id)
                        && let Some(sw) = entry.widget.downcast_ref::<gtk4::ScrolledWindow>()
                    {
                        sw.hadjustment().set_value(*x);
                        sw.vadjustment().set_value(*y);
                    }
                }
                PendingScrollCommand::ScrollIntoView { node_id, .. } => {
                    if let Some(entry) = entries.iter().find(|e| e.node_id == *node_id) {
                        let mut ancestor = entry.widget.parent();
                        while let Some(a) = ancestor {
                            if let Some(sw) = a.downcast_ref::<gtk4::ScrolledWindow>() {
                                if let Some(bounds) = entry.widget.compute_bounds(sw) {
                                    sw.vadjustment().set_value(f64::from(bounds.y()));
                                }
                                break;
                            }
                            ancestor = a.parent();
                        }
                    }
                }
            }
        }
    }
    if let Some(ref geom) = *geom_target.borrow()
        && !entries.is_empty()
    {
        geom.reset();
        for (z_idx, entry) in entries.iter().enumerate() {
            publish_widget_geometry(
                root_w,
                entry.node_id,
                &entry.widget,
                z_idx,
                &entry.text,
                geom,
            );
        }
    }
}

impl Drop for FyreGtkReconciler {
    fn drop(&mut self) {
        MAIN_THREAD_EMITTERS.with(|map| {
            map.borrow_mut().remove(&self.reconciler_id);
        });
        self.teardown_all_iterative();
        if gtk4::is_initialized_main_thread()
            && let Some(display) = gdk::Display::default()
        {
            gtk4::style_context_remove_provider_for_display(&display, &self.base_css_provider);
        }
    }
}

impl MountedNode {
    fn new(
        widget: gtk4::Widget,
        node: &FyreNode,
        mounted_children: Vec<FyreNodeId>,
        dynamic: NodeDynamicState,
    ) -> Self {
        Self {
            widget,
            kind: node.kind,
            tag: node.tag.clone(),
            last_version: node.version,
            last_style_version: node.style_version,
            mounted_children,
            applied_classes: Vec::new(),
            has_focus_ctrl: false,
            has_motion_ctrl: false,
            has_key_ctrl: false,
            has_click_ctrl: false,
            on_click_event: Rc::new(RefCell::new(None)),
            on_hover_event: Rc::new(RefCell::new(None)),
            dynamic,
            header_labels: Vec::new(),
            inner_box: None,
            spinner_requested: false,
        }
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

fn detach_from_parent(child: &gtk4::Widget) {
    let Some(parent) = child.parent() else {
        return;
    };
    if let Some(bx) = parent.downcast_ref::<gtk4::Box>() {
        bx.remove(child);
    } else if let Some(grid) = parent.downcast_ref::<gtk4::Grid>() {
        grid.remove(child);
    } else if let Some(ov) = parent.downcast_ref::<gtk4::Overlay>() {
        if ov.child().as_ref() == Some(child) {
            ov.set_child(None::<&gtk4::Widget>);
        } else {
            ov.remove_overlay(child);
        }
    } else if let Some(lb) = parent.downcast_ref::<gtk4::ListBox>() {
        lb.remove(child);
    } else if let Some(lbr) = parent.downcast_ref::<gtk4::ListBoxRow>() {
        lbr.set_child(None::<&gtk4::Widget>);
    } else if let Some(fb) = parent.downcast_ref::<gtk4::FlowBox>() {
        fb.remove(child);
    } else if let Some(fbc) = parent.downcast_ref::<gtk4::FlowBoxChild>() {
        fbc.set_child(None::<&gtk4::Widget>);
    } else if let Some(frame) = parent.downcast_ref::<gtk4::Frame>() {
        frame.set_child(None::<&gtk4::Widget>);
    } else if let Some(exp) = parent.downcast_ref::<gtk4::Expander>() {
        exp.set_child(None::<&gtk4::Widget>);
    } else if let Some(sw) = parent.downcast_ref::<gtk4::ScrolledWindow>() {
        sw.set_child(None::<&gtk4::Widget>);
    } else if let Some(vp) = parent.downcast_ref::<gtk4::Viewport>() {
        vp.set_child(None::<&gtk4::Widget>);
    } else if let Some(pop) = parent.downcast_ref::<gtk4::Popover>() {
        pop.set_child(None::<&gtk4::Widget>);
    } else if let Some(clamp) = parent.downcast_ref::<adw::Clamp>() {
        clamp.set_child(None::<&gtk4::Widget>);
    } else if let Some(sp) = parent.downcast_ref::<adw::StatusPage>() {
        sp.set_child(None::<&gtk4::Widget>);
    } else if let Some(pg) = parent.downcast_ref::<adw::PreferencesGroup>() {
        pg.remove(child);
    } else if let Some(ar) = parent.downcast_ref::<adw::ActionRow>() {
        ar.remove(child);
    } else if let Some(er) = parent.downcast_ref::<adw::ExpanderRow>() {
        er.remove(child);
    } else if let Some(hb) = parent.downcast_ref::<adw::HeaderBar>() {
        hb.remove(child);
    } else if let Some(np) = parent.downcast_ref::<adw::NavigationPage>() {
        np.set_child(None::<&gtk4::Widget>);
    } else if let Some(stack) = parent.downcast_ref::<gtk4::Stack>()
        && let Some(nb) = stack.parent().and_then(|p| p.downcast::<gtk4::Notebook>().ok())
        && let Some(page_num) = nb.page_num(child)
    {
        nb.remove_page(Some(page_num));
    }
}

fn detach_mounted_children(mounted: &MountedNode) {
    if let Some(bx) = mounted.widget.downcast_ref::<gtk4::Box>() {
        while let Some(c) = bx.first_child() {
            bx.remove(&c);
        }
    } else if let Some(grid) = mounted.widget.downcast_ref::<gtk4::Grid>() {
        while let Some(c) = grid.first_child() {
            grid.remove(&c);
        }
    } else if let Some(ov) = mounted.widget.downcast_ref::<gtk4::Overlay>() {
        ov.set_child(None::<&gtk4::Widget>);
        let mut cur = ov.first_child();
        while let Some(c) = cur {
            let next = c.next_sibling();
            ov.remove_overlay(&c);
            cur = next;
        }
    } else if let Some(nb) = mounted.widget.downcast_ref::<gtk4::Notebook>() {
        while nb.n_pages() > 0 {
            nb.remove_page(Some(0));
        }
    } else if let Some(lb) = mounted.widget.downcast_ref::<gtk4::ListBox>() {
        while let Some(c) = lb.first_child() {
            lb.remove(&c);
        }
    } else if let Some(lv) = mounted.widget.downcast_ref::<gtk4::ListView>() {
        lv.set_model(None::<&gtk4::SelectionModel>);
    } else if let Some(fb) = mounted.widget.downcast_ref::<gtk4::FlowBox>() {
        while let Some(c) = fb.first_child() {
            fb.remove(&c);
        }
    } else if let Some(clamp) = mounted.widget.downcast_ref::<adw::Clamp>() {
        clamp.set_child(None::<&gtk4::Widget>);
    } else if let Some(sw) = mounted.widget.downcast_ref::<gtk4::ScrolledWindow>() {
        sw.set_child(None::<&gtk4::Widget>);
    } else if let Some(frame) = mounted.widget.downcast_ref::<gtk4::Frame>() {
        frame.set_child(None::<&gtk4::Widget>);
    } else if let Some(exp) = mounted.widget.downcast_ref::<gtk4::Expander>() {
        exp.set_child(None::<&gtk4::Widget>);
    } else if let Some(sp) = mounted.widget.downcast_ref::<adw::StatusPage>() {
        sp.set_child(None::<&gtk4::Widget>);
    }
    if let Some(ref inner) = mounted.inner_box {
        while let Some(c) = inner.first_child() {
            inner.remove(&c);
        }
    }
}

fn is_invisible_head_node(node: &FyreNode) -> bool {
    node.kind == FyreNodeKind::Element
        && matches!(
            node.tag.as_str(),
            "head" | "meta" | "link" | "style" | "script" | "FontFace" | "title"
        )
}

fn is_interactive_tag(tag: &str) -> bool {
    matches!(
        tag,
        "Button"
            | "Link"
            | "NavigationLink"
            | "Toggle"
            | "SwitchRow"
            | "ActionRow"
            | "ExpanderRow"
            | "DisclosureGroup"
            | "Checkbox"
            | "Slider"
            | "Stepper"
            | "Picker"
            | "TextField"
            | "SecureField"
            | "TextEditor"
            | "SearchBar"
            | "ColorPicker"
            | "DatePicker"
            | "Menu"
            | "Popover"
            | "List"
            | "LazyVStack"
            | "Table"
            | "TabView"
    )
}

/// Diffs & reorders children of a `gtk4::Box` in O(N) time without unparenting or touching
/// unchanged sibling widgets — preserving keyboard focus, cursor position, and open popovers.
fn reconcile_box_children(
    container: &gtk4::Box,
    header_labels: &[gtk4::Widget],
    desired_children: &[gtk4::Widget],
) {
    let desired: Vec<&gtk4::Widget> = header_labels
        .iter()
        .chain(desired_children.iter())
        .collect();
    let desired_set: HashSet<gtk4::Widget> = desired.iter().copied().cloned().collect();

    // 1. Remove any current child that is no longer in `desired` (O(1) lookup via HashSet)
    let mut cur = container.first_child();
    while let Some(child) = cur {
        let next = child.next_sibling();
        if !desired_set.contains(&child) {
            container.remove(&child);
        }
        cur = next;
    }

    // 2. Insert missing children and reorder ONLY out-of-position children
    let container_w = container.upcast_ref::<gtk4::Widget>();
    let mut prev: Option<&gtk4::Widget> = None;
    for &w in &desired {
        if w.parent().as_ref() != Some(container_w) {
            detach_from_parent(w);
            container.insert_child_after(w, prev);
        } else {
            let already_in_place = match prev {
                None => container.first_child().as_ref() == Some(w),
                Some(p) => p.next_sibling().as_ref() == Some(w),
            };
            if !already_in_place {
                container.reorder_child_after(w, prev);
            }
        }
        prev = Some(w);
    }
}

fn reconcile_overlay_children(overlay: &gtk4::Overlay, desired_children: &[gtk4::Widget]) {
    let base = desired_children.first();
    if overlay.child().as_ref() != base {
        if let Some(b) = base {
            detach_from_parent(b);
            overlay.set_child(Some(b));
        } else {
            overlay.set_child(None::<&gtk4::Widget>);
        }
    }
    let desired_overlays = if desired_children.len() > 1 {
        &desired_children[1..]
    } else {
        &[]
    };
    let desired_overlay_set: HashSet<gtk4::Widget> = desired_overlays.iter().cloned().collect();
    let mut cur = overlay.first_child();
    while let Some(child) = cur {
        let next = child.next_sibling();
        let is_base = base.is_some_and(|b| b == &child);
        if !is_base && !desired_overlay_set.contains(&child) {
            overlay.remove_overlay(&child);
        }
        cur = next;
    }
    for ow in desired_overlays {
        if ow.parent().as_ref() != Some(overlay.upcast_ref::<gtk4::Widget>()) {
            detach_from_parent(ow);
            overlay.add_overlay(ow);
        }
    }
}

fn build_card_headers(node: &FyreNode, headers: &mut Vec<gtk4::Widget>) {
    if let Some(title) = node.attr("title") {
        let lbl = gtk4::Label::new(Some(title));
        lbl.add_css_class("title-4");
        lbl.set_xalign(0.0);
        headers.push(lbl.upcast());
    }
    if let Some(sub) = node.attr("subtitle") {
        let lbl = gtk4::Label::new(Some(sub));
        lbl.add_css_class("dim-label");
        lbl.set_xalign(0.0);
        headers.push(lbl.upcast());
    }
}

fn update_card_headers(node: &FyreNode, headers: &mut Vec<gtk4::Widget>) {
    let title = node.attr("title");
    let sub = node.attr("subtitle");
    let expected_len = usize::from(title.is_some()) + usize::from(sub.is_some());
    if headers.len() != expected_len {
        headers.clear();
        build_card_headers(node, headers);
        return;
    }
    let mut idx = 0;
    if let Some(t) = title {
        if let Some(lbl) = headers.get(idx).and_then(|w| w.downcast_ref::<gtk4::Label>())
            && lbl.text().as_str() != t
        {
            lbl.set_text(t);
        }
        idx += 1;
    }
    if let Some(s) = sub
        && let Some(lbl) = headers.get(idx).and_then(|w| w.downcast_ref::<gtk4::Label>())
        && lbl.text().as_str() != s
    {
        lbl.set_text(s);
    }
}

fn update_modal_header(node: &FyreNode, headers: &mut Vec<gtk4::Widget>) {
    match (node.attr("title"), headers.first()) {
        (Some(title), Some(existing)) => {
            if let Some(lbl) = existing.downcast_ref::<gtk4::Label>()
                && lbl.text().as_str() != title
            {
                lbl.set_text(title);
            }
        }
        (Some(title), None) => {
            let lbl = gtk4::Label::new(Some(title));
            lbl.add_css_class("title-3");
            headers.push(lbl.upcast());
        }
        (None, Some(_)) => headers.clear(),
        (None, None) => {}
    }
}

fn apply_label_tag_classes(lbl: &gtk4::Label, node: &FyreNode) {
    match node.tag.as_str() {
        "Heading" | "Title" => {
            let lvl = node.attr("level").and_then(|s| s.parse::<u8>().ok()).unwrap_or(1);
            let cls = match lvl {
                1 => "title-1",
                2 => "title-2",
                3 => "title-3",
                _ => "title-4",
            };
            lbl.add_css_class(cls);
        }
        "Badge" => {
            lbl.add_css_class("fyre-badge");
            if let Some(v) = node.attr("variant") {
                lbl.add_css_class(v);
            }
        }
        _ => {}
    }
}

fn apply_button_chrome(btn: &gtk4::Button, store: &FyreNodeStore, node: &FyreNode) {
    let text = node
        .attr("label")
        .map(str::to_owned)
        .unwrap_or_else(|| store.text_content(node.id));
    if let Some(icon) = node.attr("icon") {
        if text.is_empty() {
            btn.set_icon_name(icon);
        } else {
            let content = adw::ButtonContent::builder()
                .icon_name(icon)
                .label(&text)
                .build();
            btn.set_child(Some(&content));
        }
    } else if btn.label().as_deref() != Some(text.as_str()) {
        btn.set_label(&text);
    }

    for cls in ["suggested-action", "destructive-action", "flat", "pill"] {
        btn.remove_css_class(cls);
    }
    match node.attr("variant").unwrap_or("") {
        "suggested" | "primary" => btn.add_css_class("suggested-action"),
        "destructive" | "danger" => btn.add_css_class("destructive-action"),
        "flat" => btn.add_css_class("flat"),
        "pill" => btn.add_css_class("pill"),
        _ => {}
    }
}

fn apply_menu_button_chrome(menu_btn: &gtk4::MenuButton, node: &FyreNode) {
    match (node.attr("icon"), node.attr("label")) {
        (Some(icon), Some(lbl)) if !lbl.is_empty() => {
            let content = adw::ButtonContent::builder()
                .icon_name(icon)
                .label(lbl)
                .build();
            menu_btn.set_child(Some(&content));
        }
        (Some(icon), _) => {
            menu_btn.set_icon_name(icon);
        }
        (None, Some(lbl)) => {
            menu_btn.set_label(lbl);
        }
        (None, None) => {}
    }
}

fn read_toggle_checked(node: &FyreNode, safe: &SafeAttributes<'_>) -> bool {
    node.control_state
        .as_ref()
        .and_then(FyreControlState::as_bool)
        .unwrap_or_else(|| {
            if node.attr("isOn").is_some() {
                safe.explicit_bool("isOn", false)
            } else if node.attr("checked").is_some() {
                safe.presence_bool("checked")
            } else {
                safe.presence_bool("active")
            }
        })
}

fn control_state_as_color(state: &FyreControlState) -> Option<&str> {
    match state {
        FyreControlState::Color(c) => Some(c.as_str()),
        _ => None,
    }
}

fn control_state_as_date(state: &FyreControlState) -> Option<&str> {
    match state {
        FyreControlState::Date(d) => Some(d.as_str()),
        _ => None,
    }
}

fn char_offset_to_utf8_byte(text: &str, char_offset: usize) -> usize {
    text.char_indices()
        .nth(char_offset)
        .map_or(text.len(), |(byte_idx, _)| byte_idx)
}

fn utf16_offset_to_char_pos(text: &str, utf16_offset: i32) -> i32 {
    let byte_off = utf16_offset_to_utf8_byte(text, utf16_offset);
    #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
    let chars = text[..byte_off].chars().count() as i32;
    chars
}

fn parse_picker_options(node: &FyreNode) -> Vec<String> {
    node.attr("options")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_link_url(safe: &SafeAttributes<'_>, diags: &mut Vec<FyreDiagnostic>) -> Option<String> {
    if safe.raw("destination").is_some() {
        return safe.safe_url_for_context("destination", UrlContext::Link, diags);
    }
    if safe.raw("href").is_some() {
        return safe.safe_url_for_context("href", UrlContext::Link, diags);
    }
    if safe.raw("uri").is_some() {
        return safe.safe_url_for_context("uri", UrlContext::Link, diags);
    }
    None
}

fn extract_internal_route(uri: &str) -> Option<String> {
    if uri.starts_with('/') {
        return Some(uri.to_owned());
    }
    if let Some(rest) = uri.strip_prefix("https://showcase.fyre.local") {
        return Some(if rest.is_empty() { "/".to_owned() } else { rest.to_owned() });
    }
    None
}

fn parse_iso_date(raw: &str) -> Option<(i32, i32, i32)> {
    let mut parts = raw.trim().split('-');
    let y = parts.next()?.parse::<i32>().ok()?;
    let m = parts.next()?.parse::<i32>().ok()?;
    let d = parts.next()?.split('T').next()?.parse::<i32>().ok()?;
    if (1..=9999).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d) {
        Some((y, m, d))
    } else {
        None
    }
}

fn sync_calendar_date(cal: &gtk4::Calendar, node: &FyreNode) {
    let raw = node
        .control_state
        .as_ref()
        .and_then(control_state_as_date)
        .or_else(|| node.attr("value"))
        .or_else(|| node.attr("date"));
    let Some(iso) = raw else { return };
    let Some((y, m, d)) = parse_iso_date(iso) else { return };
    let cur = cal.date();
    if cur.year() == y && cur.month() == m && cur.day_of_month() == d {
        return;
    }
    if let Ok(dt) = glib::DateTime::from_local(y, m, d, 0, 0, 0.0)
        .or_else(|_| glib::DateTime::from_utc(y, m, d, 0, 0, 0.0))
    {
        #[allow(deprecated)]
        cal.select_day(&dt);
    }
}

fn apply_progress_view(
    pb: &gtk4::ProgressBar,
    node: &FyreNode,
    safe: &SafeAttributes<'_>,
    diags: &mut Vec<FyreDiagnostic>,
) {
    if safe.presence_bool("indeterminate") {
        pb.pulse();
    } else {
        let total = safe.non_negative_f64("total", 1.0, diags).max(0.0001);
        let raw = node
            .control_state
            .as_ref()
            .and_then(FyreControlState::as_number)
            .unwrap_or_else(|| safe.non_negative_f64("value", 0.0, diags));
        pb.set_fraction((raw / total).clamp(0.0, 1.0));
    }
    if let Some(txt) = node.attr("text") {
        pb.set_text(Some(txt));
        pb.set_show_text(true);
    } else {
        pb.set_text(None);
        pb.set_show_text(false);
    }
}

fn apply_picture_style(pic: &gtk4::Picture, style: &ResolvedGtkStyle) {
    pic.set_can_shrink(style.image_resizable || style.image_aspect_ratio.is_some());
    if let Some(ref mode) = style.image_aspect_ratio {
        let fit = match mode.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
            "fill" | "cover" => gtk4::ContentFit::Cover,
            "scale-down" | "scaledown" => gtk4::ContentFit::ScaleDown,
            "stretch" => gtk4::ContentFit::Fill,
            _ => gtk4::ContentFit::Contain,
        };
        pic.set_content_fit(fit);
    } else {
        pic.set_content_fit(gtk4::ContentFit::Contain);
    }
}

fn apply_text_align(widget: &gtk4::Widget, ta: GtkTextAlign) {
    if let Some(lbl) = widget.downcast_ref::<gtk4::Label>() {
        lbl.set_xalign(ta.to_xalign());
        lbl.set_justify(ta.to_gtk_justification());
    } else if let Some(tv) = widget.downcast_ref::<gtk4::TextView>() {
        tv.set_justification(ta.to_gtk_justification());
    } else if let Some(entry) = widget.downcast_ref::<gtk4::Entry>() {
        gtk4::prelude::EditableExt::set_alignment(entry, ta.to_xalign());
    }
}

fn normalize_cursor_name(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pointer" | "hand" => "pointer",
        "text" | "ibeam" => "text",
        "crosshair" => "crosshair",
        "move" => "move",
        "grab" => "grab",
        "grabbing" => "grabbing",
        "wait" | "progress" => "wait",
        "not-allowed" | "forbidden" => "not-allowed",
        "ew-resize" | "col-resize" => "ew-resize",
        "ns-resize" | "row-resize" => "ns-resize",
        "default" | "arrow" => "default",
        _ => raw.trim(),
    }
}

fn find_active_mapped_window() -> Option<gtk4::Window> {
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

fn list_row_key(store: &FyreNodeStore, cid: FyreNodeId, idx: usize) -> String {
    store
        .node(cid)
        .and_then(|c| c.attr("id").or_else(|| c.attr("title")))
        .map(str::to_owned)
        .unwrap_or_else(|| idx.to_string())
}

/// Computes a fast O(children) version hash for virtualized `<List>`, `<LazyVStack>`, `<Table>`
/// containers so `gio::ListStore` only diffs when the container or its rows actually changed.
fn compute_virtual_subtree_sig(store: &FyreNodeStore, node: &FyreNode) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ node.version;
    for &cid in &node.child_ids {
        if let Some(child) = store.node(cid) {
            h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ child.id.0 ^ child.version;
            for &gcid in &child.child_ids {
                if let Some(gc) = store.node(gcid) {
                    h = h.wrapping_mul(0x0000_0100_0000_01b3) ^ gc.version;
                }
            }
        }
    }
    h
}

fn collect_virtual_list_rows(store: &FyreNodeStore, node: &FyreNode) -> Vec<VirtualRowData> {
    let mut out = Vec::with_capacity(node.child_ids.len());
    for (idx, &cid) in node.child_ids.iter().enumerate() {
        let Some(child) = store.node(cid) else { continue };
        if is_invisible_head_node(child) {
            continue;
        }
        if child.kind == FyreNodeKind::Text && child.text.trim().is_empty() {
            continue;
        }
        let key = list_row_key(store, cid, idx);
        let title = child
            .attr("title")
            .or_else(|| child.attr("label"))
            .or_else(|| child.attr("text"))
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let t = store.text_content(cid);
                let trimmed = t.trim();
                if trimmed.is_empty() {
                    format!("<{}#{}>", child.tag, cid.0)
                } else {
                    trimmed.to_owned()
                }
            });
        let subtitle = child
            .attr("subtitle")
            .or_else(|| child.attr("description"))
            .map(str::to_owned);
        let icon = child
            .attr("icon")
            .or_else(|| child.attr("iconName"))
            .map(str::to_owned);
        out.push(VirtualRowData {
            node_id: cid,
            key,
            title,
            subtitle,
            icon,
            cells: Vec::new(),
            is_table_row: false,
        });
    }
    out
}

fn collect_virtual_table_rows(store: &FyreNodeStore, node: &FyreNode) -> Vec<VirtualRowData> {
    let mut out = Vec::new();
    let mut row_idx = 0usize;
    for &cid in &node.child_ids {
        let Some(row) = store.node(cid) else { continue };
        if row.tag != "TableRow" {
            continue;
        }
        let key = row
            .attr("id")
            .map(str::to_owned)
            .unwrap_or_else(|| row_idx.to_string());
        let cells: Vec<String> = row
            .child_ids
            .iter()
            .take(16)
            .map(|&cell_id| {
                store
                    .node(cell_id)
                    .and_then(|c| c.attr("text").or_else(|| c.attr("title")).map(str::to_owned))
                    .unwrap_or_else(|| store.text_content(cell_id).trim().to_owned())
            })
            .collect();
        let title = cells.first().cloned().unwrap_or_default();
        out.push(VirtualRowData {
            node_id: cid,
            key,
            title,
            subtitle: None,
            icon: None,
            cells,
            is_table_row: true,
        });
        row_idx += 1;
    }
    out
}

struct VirtualListParts {
    list_view: gtk4::ListView,
    model: gio::ListStore,
    selection: gtk4::SingleSelection,
    row_keys: Rc<RefCell<Vec<String>>>,
    row_node_ids: Rc<RefCell<Vec<FyreNodeId>>>,
}

/// Builds a true virtualized `gtk4::ListView` backed by `gio::ListStore` + `gtk4::SingleSelection`
/// + `gtk4::SignalListItemFactory` so 10,000+ rows only instantiate visible row widgets!
fn build_virtual_list_view(
    node: &FyreNode,
    rows: &[VirtualRowData],
    emitter: &EventEmitter,
    is_table: bool,
) -> VirtualListParts {
    let model = gio::ListStore::new::<glib::BoxedAnyObject>();
    let boxed: Vec<glib::BoxedAnyObject> = rows
        .iter()
        .cloned()
        .map(glib::BoxedAnyObject::new)
        .collect();
    if !boxed.is_empty() {
        model.splice(0, 0, &boxed);
    }

    let selection = gtk4::SingleSelection::new(Some(model.clone()));
    selection.set_autoselect(false);
    selection.set_can_unselect(true);

    let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
    let node_ids: Vec<FyreNodeId> = rows.iter().map(|r| r.node_id).collect();
    let row_keys = Rc::new(RefCell::new(keys));
    let row_node_ids = Rc::new(RefCell::new(node_ids));

    sync_virtual_selection(node, &selection, &row_keys);

    // Wire selection changes strictly upward via `EditControl::Selection`
    if node.attr("selectionMode").unwrap_or("single") != "none" {
        let keys_c = Rc::clone(&row_keys);
        let emitter_c = emitter.clone();
        let nid = node.id;
        selection.connect_selected_notify(move |sel| {
            let pos = sel.selected();
            if pos != gtk4::INVALID_LIST_POSITION
                && let Some(key) = keys_c.borrow().get(pos as usize).cloned()
            {
                emitter_c.emit_edit_control(nid, FyreControlState::single_selection(key));
            }
        });
    }

    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(list_item) = item.downcast_ref::<gtk4::ListItem>() {
            let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            row_box.set_margin_top(6);
            row_box.set_margin_bottom(6);
            row_box.set_margin_start(10);
            row_box.set_margin_end(10);
            if !is_table {
                let icon = gtk4::Image::new();
                icon.set_visible(false);
                let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                text_col.set_hexpand(true);
                let title = gtk4::Label::new(None);
                title.set_xalign(0.0);
                title.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                let subtitle = gtk4::Label::new(None);
                subtitle.set_xalign(0.0);
                subtitle.add_css_class("dim-label");
                subtitle.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                subtitle.set_visible(false);
                text_col.append(&title);
                text_col.append(&subtitle);
                row_box.append(&icon);
                row_box.append(&text_col);
            }
            list_item.set_child(Some(&row_box));
        }
    });

    factory.connect_bind(move |_, item| {
        let Some(list_item) = item.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let Some(obj) = list_item
            .item()
            .and_then(|o| o.downcast::<glib::BoxedAnyObject>().ok())
        else {
            return;
        };
        let data: std::cell::Ref<'_, VirtualRowData> = obj.borrow();
        let Some(row_box) = list_item
            .child()
            .and_then(|w| w.downcast::<gtk4::Box>().ok())
        else {
            return;
        };

        if data.is_table_row {
            while let Some(c) = row_box.first_child() {
                row_box.remove(&c);
            }
            for cell_text in &data.cells {
                let lbl = gtk4::Label::new(Some(cell_text));
                lbl.set_xalign(0.0);
                lbl.set_hexpand(true);
                lbl.set_ellipsize(gtk4::pango::EllipsizeMode::End);
                row_box.append(&lbl);
            }
        } else if let Some(icon_w) = row_box
            .first_child()
            .and_then(|w| w.downcast::<gtk4::Image>().ok())
            && let Some(text_col) = icon_w
                .next_sibling()
                .and_then(|w| w.downcast::<gtk4::Box>().ok())
        {
            if let Some(ref ic) = data.icon {
                icon_w.set_icon_name(Some(ic));
                icon_w.set_visible(true);
            } else {
                icon_w.set_visible(false);
            }
            if let Some(title_lbl) = text_col
                .first_child()
                .and_then(|w| w.downcast::<gtk4::Label>().ok())
            {
                title_lbl.set_text(&data.title);
                if let Some(sub_lbl) = title_lbl
                    .next_sibling()
                    .and_then(|w| w.downcast::<gtk4::Label>().ok())
                {
                    if let Some(ref sub) = data.subtitle {
                        sub_lbl.set_text(sub);
                        sub_lbl.set_visible(true);
                    } else {
                        sub_lbl.set_visible(false);
                    }
                }
            }
        }
    });

    let list_view = gtk4::ListView::new(Some(selection.clone()), Some(factory));
    list_view.set_single_click_activate(false);
    {
        let ids_c = Rc::clone(&row_node_ids);
        let emitter_c = emitter.clone();
        list_view.connect_activate(move |_, pos| {
            if let Some(&row_nid) = ids_c.borrow().get(pos as usize) {
                emitter_c.emit(GtkReconcilerEvent::Input(FyreInputEvent::Activate {
                    node_id: row_nid,
                }));
            }
        });
    }

    VirtualListParts {
        list_view,
        model,
        selection,
        row_keys,
        row_node_ids,
    }
}

fn sync_virtual_list_model(
    model: &gio::ListStore,
    row_keys: &Rc<RefCell<Vec<String>>>,
    row_node_ids: &Rc<RefCell<Vec<FyreNodeId>>>,
    last_rows: &mut Vec<VirtualRowData>,
    new_rows: Vec<VirtualRowData>,
) {
    if *last_rows == new_rows {
        return;
    }
    *row_keys.borrow_mut() = new_rows.iter().map(|r| r.key.clone()).collect();
    *row_node_ids.borrow_mut() = new_rows.iter().map(|r| r.node_id).collect();
    let boxed: Vec<glib::BoxedAnyObject> = new_rows
        .iter()
        .cloned()
        .map(glib::BoxedAnyObject::new)
        .collect();
    let old_len = model.n_items();
    model.splice(0, old_len, &boxed);
    *last_rows = new_rows;
}

fn sync_virtual_selection(
    node: &FyreNode,
    selection: &gtk4::SingleSelection,
    row_keys: &Rc<RefCell<Vec<String>>>,
) {
    if let Some(sel) = node
        .control_state
        .as_ref()
        .and_then(FyreControlState::as_selection)
        .or_else(|| node.attr("selection"))
        && let Some(pos) = row_keys.borrow().iter().position(|k| k == sel)
    {
        #[allow(clippy::cast_possible_truncation)]
        let target = pos as u32;
        if selection.selected() != target {
            selection.set_selected(target);
        }
    }
}

fn collect_table_column_titles(store: &FyreNodeStore, node: &FyreNode) -> Vec<String> {
    node.child_ids
        .iter()
        .filter_map(|&cid| store.node(cid))
        .filter(|c| c.tag == "TableColumn")
        .take(16)
        .map(|c| c.attr("title").unwrap_or("").to_owned())
        .collect()
}

fn async_phase_signature(phase: &AsyncImagePhase) -> String {
    match phase {
        AsyncImagePhase::Empty => "empty".to_owned(),
        AsyncImagePhase::Success(c) => format!("ok:{}:{}x{}", c.url, c.width, c.height),
        AsyncImagePhase::Failure(e) => format!("err:{e}"),
    }
}

fn compute_shape_spec(
    node: &FyreNode,
    style: &ResolvedGtkStyle,
    safe: &SafeAttributes<'_>,
    diags: &mut Vec<FyreDiagnostic>,
) -> (i32, i32, ShapeDrawSpec) {
    let (w, h) = if node.tag == "Circle" {
        if node.attr("diameter").is_some() {
            let d = safe.non_negative_i32("diameter", 72, diags).max(16);
            (d, d)
        } else if node.attr("radius").is_some() {
            let r = safe.non_negative_i32("radius", 36, diags).max(8);
            (r.saturating_mul(2), r.saturating_mul(2))
        } else {
            let w = safe.non_negative_i32("width", 72, diags).max(16);
            let h = safe.non_negative_i32("height", w, diags).max(16);
            (w, h)
        }
    } else {
        let w = safe.non_negative_i32("width", 120, diags).max(16);
        let h = safe.non_negative_i32("height", 80, diags).max(16);
        (w, h)
    };

    let fill_hex = style
        .shape_fill
        .clone()
        .or_else(|| node.attr("fill").map(str::to_owned))
        .unwrap_or_else(|| "#3584e4".to_owned());
    let fill = gdk::RGBA::parse(&fill_hex)
        .unwrap_or_else(|_| gdk::RGBA::new(0.21, 0.52, 0.89, 1.0));

    let stroke = style
        .shape_stroke
        .as_ref()
        .and_then(|(c, sw)| gdk::RGBA::parse(c).ok().map(|rgba| (rgba, *sw)))
        .or_else(|| {
            node.attr("stroke").and_then(|c| {
                let sw = safe.non_negative_f64("strokeWidth", 2.0, diags);
                gdk::RGBA::parse(c).ok().map(|rgba| (rgba, sw))
            })
        });

    let corner_radius = safe.non_negative_f64("cornerRadius", 12.0, diags);
    (
        w,
        h,
        ShapeDrawSpec {
            kind: node.tag.clone(),
            fill,
            stroke,
            corner_radius,
        },
    )
}

fn draw_shape_cairo(cr: &gtk4::cairo::Context, spec: &ShapeDrawSpec, wf: f64, hf: f64) {
    if wf <= 0.0 || hf <= 0.0 {
        return;
    }
    let inset = spec.stroke.map_or(0.0, |(_, sw)| sw / 2.0);
    let iw = (wf - inset * 2.0).max(1.0);
    let ih = (hf - inset * 2.0).max(1.0);

    if spec.kind == "Canvas" {
        draw_canvas_primitives(cr, spec, wf, hf, inset, iw, ih);
        return;
    }

    match spec.kind.as_str() {
        "Circle" => {
            let r = (iw.min(ih) / 2.0).max(1.0);
            cr.new_sub_path();
            cr.arc(wf / 2.0, hf / 2.0, r, 0.0, std::f64::consts::TAU);
            cr.close_path();
        }
        "Capsule" => {
            let r = ih / 2.0;
            draw_rounded_rect(cr, inset, inset, iw, ih, r);
        }
        "RoundedRectangle" => {
            draw_rounded_rect(
                cr,
                inset,
                inset,
                iw,
                ih,
                spec.corner_radius.min(iw.min(ih) / 2.0),
            );
        }
        _ => {
            cr.rectangle(inset, inset, iw, ih);
        }
    }

    cr.set_source_rgba(
        f64::from(spec.fill.red()),
        f64::from(spec.fill.green()),
        f64::from(spec.fill.blue()),
        f64::from(spec.fill.alpha()),
    );
    if let Some((stroke_rgba, stroke_w)) = spec.stroke
        && stroke_w > 0.0
    {
        let _ = cr.fill_preserve();
        cr.set_source_rgba(
            f64::from(stroke_rgba.red()),
            f64::from(stroke_rgba.green()),
            f64::from(stroke_rgba.blue()),
            f64::from(stroke_rgba.alpha()),
        );
        cr.set_line_width(stroke_w);
        let _ = cr.stroke();
    } else {
        let _ = cr.fill();
    }
}

/// Draws rich multi-primitive vector graphics on `<Canvas>` using Cairo paths, grids,
/// cubic Bézier curves, and geometric primitives.
fn draw_canvas_primitives(
    cr: &gtk4::cairo::Context,
    spec: &ShapeDrawSpec,
    wf: f64,
    hf: f64,
    inset: f64,
    iw: f64,
    ih: f64,
) {
    // 1. Rounded canvas backing surface
    draw_rounded_rect(cr, inset, inset, iw, ih, 8.0);
    cr.set_source_rgba(0.11, 0.14, 0.20, 0.92);
    let _ = cr.fill_preserve();
    let (br, bg, bb, ba) = spec.stroke.map_or(
        (
            f64::from(spec.fill.red()),
            f64::from(spec.fill.green()),
            f64::from(spec.fill.blue()),
            0.55,
        ),
        |(c, _)| (f64::from(c.red()), f64::from(c.green()), f64::from(c.blue()), f64::from(c.alpha())),
    );
    cr.set_source_rgba(br, bg, bb, ba);
    cr.set_line_width(spec.stroke.map_or(1.5, |(_, w)| w.max(1.0)));
    let _ = cr.stroke();

    // 2. Subtle vector grid
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.10);
    cr.set_line_width(1.0);
    let cols = 4;
    let rows = 3;
    for i in 1..cols {
        let x = wf * (f64::from(i) / f64::from(cols));
        cr.move_to(x, 6.0);
        cr.line_to(x, hf - 6.0);
    }
    for j in 1..rows {
        let y = hf * (f64::from(j) / f64::from(rows));
        cr.move_to(6.0, y);
        cr.line_to(wf - 6.0, y);
    }
    let _ = cr.stroke();

    // 3. Geometric polygon accent (triangle)
    cr.move_to(wf * 0.16, hf * 0.78);
    cr.line_to(wf * 0.30, hf * 0.28);
    cr.line_to(wf * 0.44, hf * 0.78);
    cr.close_path();
    cr.set_source_rgba(
        f64::from(spec.fill.red()),
        f64::from(spec.fill.green()),
        f64::from(spec.fill.blue()),
        0.35,
    );
    let _ = cr.fill();

    // 4. Smooth cubic Bézier vector curve across the canvas
    cr.move_to(wf * 0.10, hf * 0.70);
    cr.curve_to(wf * 0.32, hf * 0.15, wf * 0.62, hf * 0.88, wf * 0.90, hf * 0.26);
    cr.set_source_rgba(
        f64::from(spec.fill.red()),
        f64::from(spec.fill.green()),
        f64::from(spec.fill.blue()),
        f64::from(spec.fill.alpha()),
    );
    cr.set_line_width(2.5);
    let _ = cr.stroke();

    // 5. Endpoint highlight circle
    cr.new_sub_path();
    cr.arc(wf * 0.90, hf * 0.26, 4.5, 0.0, std::f64::consts::TAU);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
    let _ = cr.fill();
}

fn publish_widget_geometry(
    root_container: &gtk4::Box,
    nid: FyreNodeId,
    widget: &gtk4::Widget,
    z_idx: usize,
    txt: &str,
    geometry: &GeometrySnapshot,
) {
    let rect = widget.compute_bounds(root_container).map_or_else(
        || {
            let (w, h) = (
                f64::from(widget.width().max(0)),
                f64::from(widget.height().max(0)),
            );
            FyreRect::new(0.0, 0.0, w, h)
        },
        |b| {
            FyreRect::new(
                f64::from(b.x()),
                f64::from(b.y()),
                f64::from(b.width()),
                f64::from(b.height()),
            )
        },
    );
    let scroll = widget.downcast_ref::<gtk4::ScrolledWindow>().map(|sw| {
        let hadj = sw.hadjustment();
        let vadj = sw.vadjustment();
        FyreScrollMetrics {
            offset_x: hadj.value(),
            offset_y: vadj.value(),
            content_width: hadj.upper(),
            content_height: vadj.upper(),
            viewport_width: hadj.page_size(),
            viewport_height: vadj.page_size(),
        }
    });
    let text_opt = (!txt.is_empty()).then_some(txt);
    #[allow(clippy::cast_possible_wrap)]
    geometry.update_node(nid, rect, widget.is_visible(), z_idx as i64, scroll, text_opt);
}

fn find_slot_child(store: &FyreNodeStore, parent: &FyreNode, slot_name: &str) -> Option<FyreNodeId> {
    parent.child_ids.iter().copied().find(|&cid| {
        store
            .node(cid)
            .and_then(|c| c.attr("template"))
            .is_some_and(|t| t == slot_name)
    })
}

fn substitute_lifecycle_context(
    node: &FyreNode,
    fallback: &str,
    ctx: Option<&OfflineLifecycleContext>,
) -> String {
    let Some(context_attr) = node.attr("context") else {
        return fallback.to_owned();
    };
    let Some(lc) = ctx else {
        return fallback.to_owned();
    };
    match context_attr.trim() {
        "errorMessage" => lc.error_message.clone().unwrap_or_else(|| fallback.to_owned()),
        "statusCode" => lc.status_code.clone().unwrap_or_else(|| fallback.to_owned()),
        "failedURL" => lc.failed_url.clone().unwrap_or_else(|| fallback.to_owned()),
        _ => fallback.to_owned(),
    }
}

fn draw_rounded_rect(cr: &gtk4::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let rad = r.max(0.0).min(w.min(h) / 2.0);
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - rad, y + rad, rad, -90.0 * deg, 0.0);
    cr.arc(x + w - rad, y + h - rad, rad, 0.0, 90.0 * deg);
    cr.arc(x + rad, y + h - rad, rad, 90.0 * deg, 180.0 * deg);
    cr.arc(x + rad, y + rad, rad, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

const BASE_FYRE_GTK_CSS: &str = r#"
.fyre-badge {
  border-radius: 999px;
  padding: 2px 10px;
  font-size: 11px;
  font-weight: 700;
  background-color: alpha(@accent_bg_color, 0.2);
  color: @accent_color;
}
.fyre-badge.success {
  background-color: alpha(@success_bg_color, 0.22);
  color: @success_color;
}
.fyre-badge.warning {
  background-color: alpha(@warning_bg_color, 0.22);
  color: @warning_color;
}
.fyre-badge.error {
  background-color: alpha(@error_bg_color, 0.22);
  color: @error_color;
}
.card {
  padding: 14px;
}
.fyre-node-highlight-overlay {
  border: 2px solid #3584e4;
  background-color: rgba(53, 132, 228, 0.14);
}
.fyre-lifecycle-scrim {
  background-color: rgba(0, 0, 0, 0.52);
  padding: 24px;
}
.fyre-lifecycle-card {
  background-color: @window_bg_color;
  color: @window_fg_color;
  border-radius: 16px;
  padding: 20px;
  box-shadow: 0 8px 28px rgba(0, 0, 0, 0.35);
}
.fyre-lifecycle-replace {
  background-color: @window_bg_color;
  color: @window_fg_color;
}
.fyre-fullscreen-cover {
  background-color: @window_bg_color;
  color: @window_fg_color;
}
"#;
