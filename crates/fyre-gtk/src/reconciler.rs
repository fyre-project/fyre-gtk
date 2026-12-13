//! Real GTK 4 + Libadwaita `FyreNodeID -> gtk4::Widget` Reconciler (`FyreGtkReconciler`).
//!
//! Translates live `FyreNodeStore` trees & atomic `RenderCommit` updates into native GTK 4 and
//! Libadwaita widgets (55+ exact PascalCase tags), compiles scoped native CSS via
//! `gtk4::CssProvider`, bridges all 13 WAI-ARIA attributes onto `gtk4::Accessible`,
//! wires bidirectional focus (`grab_focus` + `EventControllerFocus` echo guard), hover
//! (`EventControllerMotion`), key (`EventControllerKey`), scroll (`gtk4::Adjustment`),
//! and publishes live bounding frames via `widget.compute_bounds()` into `GeometrySnapshot`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInputEvent, FyreInteractionStates, FyreNodeId,
    FyreNodeKind, FyreRect, FyreScrollMetrics, GeometrySnapshot, diag_codes,
};
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::a11y::{AriaMetadata, apply_aria_to_widget};
use crate::attributes::SafeAttributes;
use crate::engine::OfflineLifecycleContext;
use crate::media::{AsyncImagePhase, FyreImageLoader};
use crate::modifiers::ResolvedGtkStyle;
use crate::registry::{FyreElementRegistry, TagLookupResult};
use crate::store::{FyreNode, FyreNodeStore, PendingScrollCommand};

/// Event emitted from live GTK 4 widget signal handlers back to the Fyre host/engine.
#[derive(Debug, Clone, PartialEq)]
pub enum GtkReconcilerEvent {
    Input(FyreInputEvent),
    OfflineAction(String),
    NavigateHref { url: String, presentation: Option<String> },
}

/// Live GTK 4 + Libadwaita reconciler maintaining a 1:1 `FyreNodeId -> gtk4::Widget` table,
/// scoped `gtk4::CssProvider`, echo-guarded focus state, and queued widget events.
pub struct FyreGtkReconciler {
    root_container: gtk4::Box,
    css_provider: gtk4::CssProvider,
    widgets: HashMap<FyreNodeId, gtk4::Widget>,
    applied_classes: HashMap<FyreNodeId, Vec<String>>,
    node_css: BTreeMap<FyreNodeId, String>,
    alert_dialogs: HashMap<FyreNodeId, adw::AlertDialog>,
    event_queue: Rc<RefCell<Vec<GtkReconcilerEvent>>>,
    suppress_signals: Rc<Cell<bool>>,
    is_frozen_snapshot: bool,
    registry: Arc<FyreElementRegistry>,
    image_loader: Arc<FyreImageLoader>,
    diagnostics: Vec<FyreDiagnostic>,
}

impl FyreGtkReconciler {
    /// Creates a new [`FyreGtkReconciler`] attached to a fresh GTK 4 container and `CssProvider`.
    /// Must be called on the GTK main thread after `gtk4::init()` / `adw::init()`.
    #[must_use]
    pub fn new(registry: Arc<FyreElementRegistry>, image_loader: Arc<FyreImageLoader>) -> Self {
        let root_container = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root_container.set_hexpand(true);
        root_container.set_vexpand(true);
        root_container.add_css_class("fyre-root-container");

        let css_provider = gtk4::CssProvider::new();
        if let Some(display) = gdk::Display::default() {
            gtk4::style_context_add_provider_for_display(
                &display,
                &css_provider,
                gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        Self {
            root_container,
            css_provider,
            widgets: HashMap::new(),
            applied_classes: HashMap::new(),
            node_css: BTreeMap::new(),
            alert_dialogs: HashMap::new(),
            event_queue: Rc::new(RefCell::new(Vec::new())),
            suppress_signals: Rc::new(Cell::new(false)),
            is_frozen_snapshot: false,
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
    pub fn widget(&self, node_id: FyreNodeId) -> Option<&gtk4::Widget> {
        self.widgets.get(&node_id)
    }

    #[must_use]
    pub fn widget_count(&self) -> usize {
        self.widgets.len()
    }

    #[must_use]
    pub fn alert_dialog(&self, node_id: FyreNodeId) -> Option<&adw::AlertDialog> {
        self.alert_dialogs.get(&node_id)
    }

    pub fn set_frozen_snapshot(&mut self, frozen: bool) {
        self.is_frozen_snapshot = frozen;
    }

    pub fn drain_events(&mut self) -> Vec<GtkReconcilerEvent> {
        let mut raw = self.event_queue.borrow_mut();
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

    /// Reconciles the entire [`FyreNodeStore`] onto live GTK 4 + Libadwaita widgets, updates
    /// the `gtk4::CssProvider`, applies programmatic focus & scroll commands, and synchronizes
    /// measured bounds into `geometry`.
    pub fn reconcile(
        &mut self,
        store: &FyreNodeStore,
        scroll_commands: &[PendingScrollCommand],
        reduced_motion: bool,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
        geometry: Option<&GeometrySnapshot>,
    ) {
        self.suppress_signals.set(true);

        while let Some(child) = self.root_container.first_child() {
            self.root_container.remove(&child);
        }
        self.widgets.clear();
        self.applied_classes.clear();
        self.node_css.clear();
        self.alert_dialogs.clear();

        if let Some(root_id) = store.root_id()
            && let Some(root_widget) = self.build_subtree(store, root_id, lifecycle_ctx)
        {
            self.root_container.append(&root_widget);
        }

        // Apply compiled scoped CSS to GTK 4 CssProvider
        let full_css = self.compiled_css();
        self.css_provider.load_from_string(&full_css);

        // Second pass for ARIA `labelled_by` / `described_by` relations across mounted widgets
        self.apply_aria_relations(store);

        // Programmatic focus (`RenderOp::SetFocus`) without triggering echo loop
        if let Some(fid) = store.focused_node_id()
            && let Some(w) = self.widgets.get(&fid)
        {
            w.grab_focus();
        }

        // Programmatic scroll ops (`RenderOp::ScrollTo`, `RenderOp::ScrollIntoView`)
        self.apply_scroll_commands(scroll_commands, reduced_motion);

        // Live geometry sync (`widget.compute_bounds()` -> `GeometrySnapshot`)
        if let Some(geom) = geometry {
            self.sync_geometry(store, geom);
        }

        self.suppress_signals.set(false);
    }

    fn build_subtree(
        &mut self,
        store: &FyreNodeStore,
        node_id: FyreNodeId,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) -> Option<gtk4::Widget> {
        let node = store.node(node_id)?;

        // Skip invisible head/template/FontFace nodes in the main layout box
        if node.kind == FyreNodeKind::Element
            && matches!(node.tag.as_str(), "head" | "meta" | "link" | "style" | "script" | "FontFace")
        {
            return None;
        }

        // Handle Text node directly
        if node.kind == FyreNodeKind::Text {
            let trimmed = node.text.trim();
            if trimmed.is_empty() {
                return None;
            }
            let lbl = gtk4::Label::new(Some(&node.text));
            lbl.set_wrap(true);
            lbl.set_xalign(0.0);
            let w: gtk4::Widget = lbl.upcast();
            self.widgets.insert(node.id, w.clone());
            return Some(w);
        }

        // Handle Fragment or `<body>` / `<vml>` container
        if node.kind == FyreNodeKind::Fragment || matches!(node.tag.as_str(), "vml" | "body") {
            let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            vbox.set_hexpand(true);
            for &cid in &node.child_ids {
                if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                    vbox.append(&cw);
                }
            }
            let w: gtk4::Widget = vbox.upcast();
            self.widgets.insert(node.id, w.clone());
            return Some(w);
        }

        // Resolve VSS + inline modifiers
        let (resolved_style, mod_diags) = self.registry.modifier_engine().resolve_node_style(
            node.id,
            &node.tag,
            &node.attributes,
            &node.resolved_styles,
            node.inline_style(),
        );
        self.diagnostics.extend(mod_diags);

        // Verify exact case-sensitive tag lookup (`FYRE-TAG-001` / `FYRE-TAG-002`)
        let lookup = self.registry.lookup(&node.tag);
        let default_aria_role = match &lookup {
            TagLookupResult::Registered(spec) => Some(spec.default_aria_role.clone()),
            TagLookupResult::CasingMismatch { .. } | TagLookupResult::Unknown => {
                self.diagnostics.push(self.registry.unknown_tag_diagnostic(node));
                // Transparent child fallback: do NOT apply unknown parent's modifiers to children (`SPEC.md` §5.4)
                let neutral = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        neutral.append(&cw);
                    }
                }
                let w: gtk4::Widget = neutral.upcast();
                self.widgets.insert(node.id, w.clone());
                return Some(w);
            }
        };

        // Check custom fault-isolated builder first (`FYRE-VIEW-001`)
        if self.registry.has_custom_builder(&node.tag) {
            let mut built_children = Vec::new();
            for &cid in &node.child_ids {
                if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                    built_children.push(cw);
                }
            }
            if let Some(res) = self.registry.invoke_custom_builder(node, &built_children) {
                let widget = match res {
                    Ok(w) => w,
                    Err(diag) => {
                        self.diagnostics.push(diag);
                        // Fault-isolated empty placeholder preserving sibling integrity
                        gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast()
                    }
                };
                self.apply_common_widget_props(node, &widget, &resolved_style, default_aria_role.as_deref());
                self.widgets.insert(node.id, widget.clone());
                return Some(widget);
            }
        }

        // Build built-in GTK 4 / Libadwaita widget
        let widget = self.build_builtin_widget(store, node, &resolved_style, lifecycle_ctx);
        self.apply_common_widget_props(node, &widget, &resolved_style, default_aria_role.as_deref());
        self.widgets.insert(node.id, widget.clone());
        Some(widget)
    }

    #[allow(clippy::too_many_lines)]
    fn build_builtin_widget(
        &mut self,
        store: &FyreNodeStore,
        node: &FyreNode,
        style: &ResolvedGtkStyle,
        lifecycle_ctx: Option<&OfflineLifecycleContext>,
    ) -> gtk4::Widget {
        let safe = SafeAttributes::new(&node.attributes, Some(node.id));
        let mut attr_diags = Vec::new();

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
                    vbox.append(&lbl);
                }
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        vbox.append(&cw);
                    }
                }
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
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        hbox.append(&cw);
                    }
                }
                hbox.upcast()
            }
            "ZStack" => {
                let overlay = gtk4::Overlay::new();
                for (idx, &cid) in node.child_ids.iter().enumerate() {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        if idx == 0 {
                            overlay.set_child(Some(&cw));
                        } else {
                            overlay.add_overlay(&cw);
                        }
                    }
                }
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
                let mut cell_idx = 0i32;
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        let col = cell_idx % cols;
                        let row = cell_idx / cols;
                        grid.attach(&cw, col, row, 1, 1);
                        cell_idx += 1;
                    }
                }
                grid.upcast()
            }
            "FlowBox" => {
                let flow = gtk4::FlowBox::new();
                flow.set_selection_mode(gtk4::SelectionMode::None);
                flow.set_row_spacing(safe.non_negative_i32("rowSpacing", 8, &mut attr_diags).unsigned_abs());
                flow.set_column_spacing(safe.non_negative_i32("columnSpacing", 8, &mut attr_diags).unsigned_abs());
                if node.attr("maxChildrenPerLine").is_some() {
                    let max_c = safe.non_negative_i32("maxChildrenPerLine", 4, &mut attr_diags).max(1);
                    flow.set_max_children_per_line(max_c.unsigned_abs());
                }
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        flow.insert(&cw, -1);
                    }
                }
                flow.upcast()
            }
            "Clamp" => {
                let clamp = adw::Clamp::new();
                let max_sz = safe.non_negative_i32("maximumSize", 680, &mut attr_diags).max(120);
                clamp.set_maximum_size(max_sz);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        inner.append(&cw);
                    }
                }
                clamp.set_child(Some(&inner));
                clamp.upcast()
            }
            "Card" => {
                let card = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                card.add_css_class("card");
                card.set_margin_top(4);
                card.set_margin_bottom(4);
                if let Some(title) = node.attr("title") {
                    let lbl = gtk4::Label::new(Some(title));
                    lbl.add_css_class("title-4");
                    lbl.set_xalign(0.0);
                    card.append(&lbl);
                }
                if let Some(sub) = node.attr("subtitle") {
                    let lbl = gtk4::Label::new(Some(sub));
                    lbl.add_css_class("dim-label");
                    lbl.set_xalign(0.0);
                    card.append(&lbl);
                }
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        card.append(&cw);
                    }
                }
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
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        group.add(&cw);
                    }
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
                if let Some(icon) = node.attr("icon") {
                    let img = gtk4::Image::from_icon_name(icon);
                    row.add_prefix(&img);
                }
                for &cid in &node.child_ids {
                    let is_prefix = store
                        .node(cid)
                        .and_then(|c| c.attr("template"))
                        .is_some_and(|t| t == "prefix");
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        if is_prefix {
                            row.add_prefix(&cw);
                        } else {
                            row.add_suffix(&cw);
                        }
                    }
                }
                if safe.presence_bool("activatable") {
                    row.set_activatable(true);
                    let q = Rc::clone(&self.event_queue);
                    let sup = Rc::clone(&self.suppress_signals);
                    let nid = node.id;
                    row.connect_activated(move |_| {
                        if !sup.get() {
                            q.borrow_mut().push(GtkReconcilerEvent::Input(
                                FyreInputEvent::Activate { node_id: nid },
                            ));
                        }
                    });
                }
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
                    .and_then(FyreControlState::as_checked)
                    .unwrap_or_else(|| safe.explicit_bool("isOn", safe.presence_bool("active")));
                row.set_active(active);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                row.connect_active_notify(move |sw| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::Checked(sw.is_active()),
                            },
                        ));
                    }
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
                let expanded = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_checked)
                    .unwrap_or_else(|| safe.explicit_bool("isExpanded", safe.presence_bool("expanded")));
                row.set_expanded(expanded);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        row.add_row(&cw);
                    }
                }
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
                if !node.child_ids.is_empty() {
                    let child_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                    child_box.set_halign(gtk4::Align::Center);
                    for &cid in &node.child_ids {
                        if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                            child_box.append(&cw);
                        }
                    }
                    page.set_child(Some(&child_box));
                }
                page.upcast()
            }
            "Banner" | "Toast" => {
                let title = node.attr("title").map(str::to_owned).unwrap_or_else(|| store.text_content(node.id));
                let banner = adw::Banner::new(&title);
                if let Some(btn_lbl) = node.attr("buttonLabel") {
                    banner.set_button_label(Some(btn_lbl));
                }
                banner.set_revealed(safe.explicit_bool("revealed", true));
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                banner.connect_button_clicked(move |_| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::Activate { node_id: nid },
                        ));
                    }
                });
                banner.upcast()
            }
            "HeaderBar" => {
                let bar = adw::HeaderBar::new();
                if let Some(title) = node.attr("title") {
                    let tw = adw::WindowTitle::new(title, node.attr("subtitle").unwrap_or(""));
                    bar.set_title_widget(Some(&tw));
                }
                for &cid in &node.child_ids {
                    let slot = store.node(cid).and_then(|c| c.attr("template")).unwrap_or("end");
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        match slot {
                            "start" => bar.pack_start(&cw),
                            "title" => bar.set_title_widget(Some(&cw)),
                            _ => bar.pack_end(&cw),
                        }
                    }
                }
                bar.upcast()
            }
            "NavigationStack" => {
                let nav = adw::NavigationView::new();
                let content = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        content.append(&cw);
                    }
                }
                let page = adw::NavigationPage::new(&content, node.attr("title").unwrap_or("Fyre"));
                nav.push(&page);
                nav.upcast()
            }
            "NavigationSplitView" => {
                let split = adw::NavigationSplitView::new();
                let mut sidebar_w = None;
                let mut content_w = None;
                for (idx, &cid) in node.child_ids.iter().enumerate() {
                    let slot = store.node(cid).and_then(|c| c.attr("template"));
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        if slot == Some("sidebar") || (slot.is_none() && idx == 0) {
                            sidebar_w = Some(cw);
                        } else {
                            content_w = Some(cw);
                        }
                    }
                }
                if let Some(sw) = sidebar_w {
                    split.set_sidebar(Some(&adw::NavigationPage::new(&sw, "Sidebar")));
                }
                if let Some(cw) = content_w {
                    split.set_content(Some(&adw::NavigationPage::new(&cw, "Content")));
                }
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
                let dest = safe.safe_url("destination", false, &mut attr_diags)
                    .or_else(|| safe.safe_url("href", false, &mut attr_diags));
                let pres = node.attr("presentation").map(str::to_owned);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                btn.connect_clicked(move |_| {
                    if !sup.get() {
                        if let Some(ref url) = dest {
                            q.borrow_mut().push(GtkReconcilerEvent::NavigateHref {
                                url: url.clone(),
                                presentation: pres.clone(),
                            });
                        } else {
                            q.borrow_mut().push(GtkReconcilerEvent::Input(
                                FyreInputEvent::Activate { node_id: nid },
                            ));
                        }
                    }
                });
                btn.upcast()
            }
            "TabView" => {
                let notebook = gtk4::Notebook::new();
                let mut tab_ids = Vec::new();
                for &cid in &node.child_ids {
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
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        let tab_lbl = gtk4::Label::new(Some(&title));
                        notebook.append_page(&cw, Some(&tab_lbl));
                        tab_ids.push(tab_key);
                    }
                }
                if let Some(sel) = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_first_selection)
                    .or_else(|| node.attr("selection"))
                    && let Some(pos) = tab_ids.iter().position(|id| id == sel)
                {
                    #[allow(clippy::cast_possible_truncation)]
                    notebook.set_current_page(Some(pos as u32));
                }
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                notebook.connect_switch_page(move |_, _, page_num| {
                    if !sup.get()
                        && let Some(key) = tab_ids.get(page_num as usize)
                    {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::single_selection(key.clone()),
                            },
                        ));
                    }
                });
                notebook.upcast()
            }
            "Tab" => {
                let vbox = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        vbox.append(&cw);
                    }
                }
                vbox.upcast()
            }
            "ScrollView" => {
                let sw = gtk4::ScrolledWindow::new();
                sw.set_hexpand(true);
                sw.set_vexpand(true);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        inner.append(&cw);
                    }
                }
                sw.set_child(Some(&inner));
                sw.upcast()
            }
            "List" => {
                let list = gtk4::ListBox::new();
                list.add_css_class("boxed-list");
                let mode = match node.attr("selectionMode").unwrap_or("single") {
                    "none" => gtk4::SelectionMode::None,
                    "multiple" => gtk4::SelectionMode::Multiple,
                    _ => gtk4::SelectionMode::Single,
                };
                list.set_selection_mode(mode);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        list.append(&cw);
                    }
                }
                list.upcast()
            }
            "Table" => {
                let grid = gtk4::Grid::new();
                grid.set_row_spacing(6);
                grid.set_column_spacing(12);
                grid.add_css_class("fyre-table");
                let mut col_idx = 0i32;
                let mut row_idx = 1i32;
                for &cid in &node.child_ids {
                    let Some(child) = store.node(cid) else { continue };
                    if child.tag == "TableColumn" {
                        if col_idx >= 16 {
                            self.diagnostics.push(
                                FyreDiagnostic::warning(
                                    diag_codes::VIEW_CONSTRAINT,
                                    "Table exceeded 16 column display cap; truncating extra columns.",
                                )
                                .with_node(node.id),
                            );
                            continue;
                        }
                        let hdr = gtk4::Label::new(Some(child.attr("title").unwrap_or("")));
                        hdr.add_css_class("heading");
                        hdr.set_xalign(0.0);
                        grid.attach(&hdr, col_idx, 0, 1, 1);
                        col_idx += 1;
                    } else if child.tag == "TableRow" {
                        for (c_i, &cell_id) in child.child_ids.iter().enumerate() {
                            if let Some(cw) = self.build_subtree(store, cell_id, lifecycle_ctx) {
                                #[allow(clippy::cast_possible_truncation)]
                                grid.attach(&cw, c_i as i32, row_idx, 1, 1);
                            }
                        }
                        row_idx += 1;
                    }
                }
                grid.upcast()
            }
            "TableColumn" | "TableRow" | "TableCell" => {
                let hbox = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        hbox.append(&cw);
                    }
                }
                hbox.upcast()
            }
            "GroupBox" => {
                let frame = gtk4::Frame::new(node.attr("label").or_else(|| node.attr("title")));
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                inner.set_margin_top(8);
                inner.set_margin_bottom(8);
                inner.set_margin_start(8);
                inner.set_margin_end(8);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        inner.append(&cw);
                    }
                }
                frame.set_child(Some(&inner));
                frame.upcast()
            }
            "DisclosureGroup" => {
                let exp = gtk4::Expander::new(node.attr("label"));
                let expanded = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_checked)
                    .unwrap_or_else(|| safe.explicit_bool("isExpanded", safe.presence_bool("expanded")));
                exp.set_expanded(expanded);
                let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        inner.append(&cw);
                    }
                }
                exp.set_child(Some(&inner));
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
                    placeholder.append(&lbl);
                }
                if let Some(b) = body {
                    placeholder.append(&gtk4::Label::new(Some(b)));
                }
                placeholder.upcast()
            }
            "Modal" => {
                let modal_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
                modal_box.add_css_class("card");
                modal_box.set_visible(safe.explicit_bool("open", true));
                if let Some(title) = node.attr("title") {
                    let lbl = gtk4::Label::new(Some(title));
                    lbl.add_css_class("title-3");
                    modal_box.append(&lbl);
                }
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        modal_box.append(&cw);
                    }
                }
                modal_box.upcast()
            }
            "Popover" | "Menu" => {
                let menu_btn = gtk4::MenuButton::new();
                if let Some(lbl) = node.attr("label") {
                    menu_btn.set_label(lbl);
                }
                if let Some(icon) = node.attr("icon") {
                    menu_btn.set_icon_name(icon);
                }
                let pop = gtk4::Popover::new();
                let pop_box = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        pop_box.append(&cw);
                    }
                }
                pop.set_child(Some(&pop_box));
                menu_btn.set_popover(Some(&pop));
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
                lbl.upcast()
            }
            "Button" => {
                let text = node
                    .attr("label")
                    .map(str::to_owned)
                    .unwrap_or_else(|| store.text_content(node.id));
                let btn = if let Some(icon) = node.attr("icon") {
                    if text.is_empty() {
                        gtk4::Button::from_icon_name(icon)
                    } else {
                        let b = gtk4::Button::new();
                        let hb = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                        hb.append(&gtk4::Image::from_icon_name(icon));
                        hb.append(&gtk4::Label::new(Some(&text)));
                        b.set_child(Some(&hb));
                        b
                    }
                } else {
                    gtk4::Button::with_label(&text)
                };
                match node.attr("variant").unwrap_or("") {
                    "suggested" | "primary" => btn.add_css_class("suggested-action"),
                    "destructive" | "danger" => btn.add_css_class("destructive-action"),
                    "flat" => btn.add_css_class("flat"),
                    "pill" => btn.add_css_class("pill"),
                    _ => {}
                }
                let offline_action = node.attr("action").map(str::to_owned);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                btn.connect_clicked(move |_| {
                    if !sup.get() {
                        if let Some(ref act) = offline_action {
                            q.borrow_mut().push(GtkReconcilerEvent::OfflineAction(act.clone()));
                        } else {
                            q.borrow_mut().push(GtkReconcilerEvent::Input(
                                FyreInputEvent::Activate { node_id: nid },
                            ));
                        }
                    }
                });
                btn.upcast()
            }
            "Link" => {
                let uri = safe
                    .safe_url("destination", false, &mut attr_diags)
                    .or_else(|| safe.safe_url("href", false, &mut attr_diags))
                    .or_else(|| safe.safe_url("uri", false, &mut attr_diags))
                    .unwrap_or_else(|| "https://fyre.dev".to_owned());
                let label_text = node
                    .attr("label")
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        let txt = store.text_content(node.id);
                        if txt.is_empty() { uri.clone() } else { txt }
                    });
                let link = gtk4::LinkButton::with_label(&uri, &label_text);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                link.connect_activate_link(move |_| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::Activate { node_id: nid },
                        ));
                    }
                    gtk4::glib::Propagation::Stop
                });
                link.upcast()
            }
            "Toggle" => {
                let sw = gtk4::Switch::new();
                let is_on = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_checked)
                    .unwrap_or_else(|| safe.explicit_bool("isOn", safe.presence_bool("active")));
                sw.set_active(is_on);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                sw.connect_state_set(move |_, state| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::Checked(state),
                            },
                        ));
                    }
                    gtk4::glib::Propagation::Proceed
                });
                sw.upcast()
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
                    .and_then(FyreControlState::as_checked)
                    .unwrap_or_else(|| safe.presence_bool("checked"));
                cb.set_active(checked);
                if safe.presence_bool("inconsistent") {
                    cb.set_inconsistent(true);
                }
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                cb.connect_toggled(move |c| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::Checked(c.is_active()),
                            },
                        ));
                    }
                });
                cb.upcast()
            }
            "Slider" => {
                let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min_v, max_v, step);
                scale.set_hexpand(true);
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_numeric)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                scale.set_value(val);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                scale.connect_value_changed(move |sc| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::numeric_with_bounds(
                                    sc.value(),
                                    Some(min_v),
                                    Some(max_v),
                                    Some(step),
                                ),
                            },
                        ));
                    }
                });
                scale.upcast()
            }
            "Stepper" => {
                let (min_v, max_v) = safe.closed_range(0.0, 100.0, &mut attr_diags);
                let step = safe.finite_f64("step", 1.0, &mut attr_diags).max(0.01);
                let spin = gtk4::SpinButton::with_range(min_v, max_v, step);
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_numeric)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                spin.set_value(val);
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                spin.connect_value_changed(move |sp| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::numeric_with_bounds(
                                    sp.value(),
                                    Some(min_v),
                                    Some(max_v),
                                    Some(step),
                                ),
                            },
                        ));
                    }
                });
                spin.upcast()
            }
            "Picker" => {
                let options: Vec<String> = node
                    .attr("options")
                    .map(|raw| raw.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect())
                    .unwrap_or_default();
                let refs: Vec<&str> = options.iter().map(String::as_str).collect();
                let dd = gtk4::DropDown::from_strings(&refs);
                if let Some(sel) = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_first_selection)
                    .or_else(|| node.attr("selection"))
                    && let Some(idx) = options.iter().position(|o| o == sel)
                {
                    #[allow(clippy::cast_possible_truncation)]
                    dd.set_selected(idx as u32);
                }
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                dd.connect_selected_notify(move |d| {
                    if !sup.get()
                        && let Some(opt) = options.get(d.selected() as usize)
                    {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::single_selection(opt.clone()),
                            },
                        ));
                    }
                });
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
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                entry.connect_changed(move |e| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::text(e.text().to_string()),
                            },
                        ));
                    }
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
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                pw.connect_changed(move |e| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::text(e.text().to_string()),
                            },
                        ));
                    }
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
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                buf.connect_changed(move |b| {
                    if !sup.get() {
                        let txt = b.text(&b.start_iter(), &b.end_iter(), false).to_string();
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::text(txt),
                            },
                        ));
                    }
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
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                se.connect_search_changed(move |e| {
                    if !sup.get() {
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::text(e.text().to_string()),
                            },
                        ));
                    }
                });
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
                    .and_then(FyreControlState::as_color)
                    .or_else(|| node.attr("value"))
                    .unwrap_or("#3584e4");
                if let Ok(rgba) = gdk::RGBA::parse(color_str) {
                    btn.set_rgba(&rgba);
                }
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                btn.connect_rgba_notify(move |b| {
                    if !sup.get() {
                        let c = b.rgba().to_string();
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::Color(c),
                            },
                        ));
                    }
                });
                btn.upcast()
            }
            "DatePicker" => {
                let cal = gtk4::Calendar::new();
                let q = Rc::clone(&self.event_queue);
                let sup = Rc::clone(&self.suppress_signals);
                let nid = node.id;
                cal.connect_day_selected(move |c| {
                    if !sup.get() {
                        let dt = c.date();
                        let iso = format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day_of_month());
                        q.borrow_mut().push(GtkReconcilerEvent::Input(
                            FyreInputEvent::EditControl {
                                node_id: nid,
                                state: FyreControlState::Date(iso),
                            },
                        ));
                    }
                });
                cal.upcast()
            }
            "ProgressView" => {
                let pb = gtk4::ProgressBar::new();
                if safe.presence_bool("indeterminate") {
                    pb.pulse();
                } else {
                    let total = safe.non_negative_f64("total", 1.0, &mut attr_diags).max(0.0001);
                    let raw = node
                        .control_state
                        .as_ref()
                        .and_then(FyreControlState::as_numeric)
                        .unwrap_or_else(|| safe.non_negative_f64("value", 0.0, &mut attr_diags));
                    pb.set_fraction((raw / total).clamp(0.0, 1.0));
                }
                if let Some(txt) = node.attr("text") {
                    pb.set_text(Some(txt));
                    pb.set_show_text(true);
                }
                pb.upcast()
            }
            "Gauge" => {
                let (min_v, max_v) = safe.closed_range(0.0, 1.0, &mut attr_diags);
                let lb = gtk4::LevelBar::for_interval(min_v, max_v.max(min_v + 0.001));
                let val = node
                    .control_state
                    .as_ref()
                    .and_then(FyreControlState::as_numeric)
                    .unwrap_or_else(|| safe.finite_f64("value", min_v, &mut attr_diags))
                    .clamp(min_v, max_v);
                lb.set_value(val);
                lb.upcast()
            }
            "Spinner" => {
                let sp = gtk4::Spinner::new();
                sp.set_spinning(safe.explicit_bool("spinning", safe.explicit_bool("active", true)));
                sp.upcast()
            }
            "Canvas" | "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" => {
                let area = gtk4::DrawingArea::new();
                let w = safe.non_negative_i32("width", 120, &mut attr_diags).max(16);
                let h = safe.non_negative_i32("height", 80, &mut attr_diags).max(16);
                area.set_content_width(w);
                area.set_content_height(h);
                let shape_kind = node.tag.clone();
                let fill_hex = style
                    .shape_fill
                    .clone()
                    .or_else(|| node.attr("fill").map(str::to_owned))
                    .unwrap_or_else(|| "#3584e4".to_owned());
                let corner_r = safe.non_negative_f64("cornerRadius", 12.0, &mut attr_diags);
                let fill_rgba = gdk::RGBA::parse(&fill_hex)
                    .unwrap_or_else(|_| gdk::RGBA::new(0.21, 0.52, 0.89, 1.0));
                area.set_draw_func(move |_, cr, width, height| {
                    let (wf, hf) = (f64::from(width), f64::from(height));
                    cr.set_source_rgba(
                        f64::from(fill_rgba.red()),
                        f64::from(fill_rgba.green()),
                        f64::from(fill_rgba.blue()),
                        f64::from(fill_rgba.alpha()),
                    );
                    match shape_kind.as_str() {
                        "Circle" => {
                            let r = wf.min(hf) / 2.0;
                            cr.arc(wf / 2.0, hf / 2.0, r, 0.0, std::f64::consts::TAU);
                        }
                        "Capsule" => {
                            let r = hf / 2.0;
                            draw_rounded_rect(cr, 0.0, 0.0, wf, hf, r);
                        }
                        "RoundedRectangle" => {
                            draw_rounded_rect(cr, 0.0, 0.0, wf, hf, corner_r.min(wf.min(hf) / 2.0));
                        }
                        _ => {
                            cr.rectangle(0.0, 0.0, wf, hf);
                        }
                    }
                    let _ = cr.fill();
                });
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
                    if let Some(src) = safe.safe_url("src", true, &mut attr_diags)
                        && !src.is_empty()
                    {
                        pic.set_filename(Some(src));
                    }
                    pic.upcast()
                }
            }
            "AsyncImage" => {
                let src = node.attr("src").unwrap_or("");
                let phase = self
                    .image_loader
                    .load_phase(src, Some(node.id), &mut attr_diags);
                match phase {
                    AsyncImagePhase::Empty => {
                        if let Some(slot_id) = find_slot_child(store, node, "phase.empty")
                            && let Some(sw) = self.build_subtree(store, slot_id, lifecycle_ctx)
                        {
                            sw
                        } else {
                            let sp = gtk4::Spinner::new();
                            sp.set_spinning(true);
                            sp.upcast()
                        }
                    }
                    AsyncImagePhase::Success(cached) => {
                        if let Some(slot_id) = find_slot_child(store, node, "phase.success")
                            && let Some(sw) = self.build_subtree(store, slot_id, lifecycle_ctx)
                        {
                            sw
                        } else {
                            let pic = gtk4::Picture::new();
                            if let Some(tex) = FyreImageLoader::decode_gdk_texture(&cached.bytes) {
                                pic.set_paintable(Some(&tex));
                            }
                            pic.upcast()
                        }
                    }
                    AsyncImagePhase::Failure(_) => {
                        if let Some(slot_id) = find_slot_child(store, node, "phase.failure")
                            && let Some(sw) = self.build_subtree(store, slot_id, lifecycle_ctx)
                        {
                            sw
                        } else {
                            let alt = node.attr("alt").unwrap_or("Image unavailable");
                            gtk4::Label::new(Some(alt)).upcast()
                        }
                    }
                }
            }
            _ => {
                let fallback = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                for &cid in &node.child_ids {
                    if let Some(cw) = self.build_subtree(store, cid, lifecycle_ctx) {
                        fallback.append(&cw);
                    }
                }
                fallback.upcast()
            }
        };

        self.diagnostics.extend(attr_diags);
        widget
    }

    fn apply_common_widget_props(
        &mut self,
        node: &FyreNode,
        widget: &gtk4::Widget,
        style: &ResolvedGtkStyle,
        default_aria_role: Option<&str>,
    ) {
        // Unique scoped CSS class for this node's VSS + inline declarations
        let scoped_class = format!("fyre-n-{}", node.id.0);
        widget.add_css_class(&scoped_class);
        let mut classes = vec![scoped_class];

        if let Some(raw_cls) = node.attr("class") {
            for c in raw_cls.split_whitespace() {
                widget.add_css_class(c);
                classes.push(c.to_owned());
            }
        }
        for c in &style.css_classes {
            widget.add_css_class(c);
            classes.push(c.clone());
        }
        self.applied_classes.insert(node.id, classes);

        let css_rule = style.compile_scoped_css(node.id);
        if !css_rule.is_empty() {
            self.node_css.insert(node.id, css_rule);
        }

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
            widget.set_size_request(
                style.width_request.unwrap_or(-1),
                style.height_request.unwrap_or(-1),
            );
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
        if let Some(op) = style.opacity {
            widget.set_opacity(op);
        }
        if let Some(ref tip) = style.tooltip {
            widget.set_tooltip_text(Some(tip));
        }
        if let Some(vis) = style.visible {
            widget.set_visible(vis);
        }
        let disabled = node.interaction_states.contains(FyreInteractionStates::DISABLED)
            || style.sensitive == Some(false);
        if disabled {
            widget.set_sensitive(false);
        }

        // WAI-ARIA mapping (`SPEC.md` §10.4)
        let aria = AriaMetadata::from_attributes(&node.attributes, default_aria_role);
        apply_aria_to_widget(widget, &aria, None, None);

        // Bidirectional focus controller (`EventControllerFocus`)
        let focus_ctrl = gtk4::EventControllerFocus::new();
        {
            let q = Rc::clone(&self.event_queue);
            let sup = Rc::clone(&self.suppress_signals);
            let nid = node.id;
            focus_ctrl.connect_enter(move |_| {
                if !sup.get() {
                    q.borrow_mut().push(GtkReconcilerEvent::Input(FyreInputEvent::Focus {
                        node_id: Some(nid),
                    }));
                }
            });
        }
        {
            let q = Rc::clone(&self.event_queue);
            let sup = Rc::clone(&self.suppress_signals);
            focus_ctrl.connect_leave(move |_| {
                if !sup.get() {
                    q.borrow_mut()
                        .push(GtkReconcilerEvent::Input(FyreInputEvent::Focus { node_id: None }));
                }
            });
        }
        widget.add_controller(focus_ctrl);

        // Hover controller (`EventControllerMotion`)
        let motion_ctrl = gtk4::EventControllerMotion::new();
        {
            let q = Rc::clone(&self.event_queue);
            let sup = Rc::clone(&self.suppress_signals);
            let nid = node.id;
            motion_ctrl.connect_enter(move |_, _, _| {
                if !sup.get() {
                    q.borrow_mut().push(GtkReconcilerEvent::Input(FyreInputEvent::Hover {
                        node_id: nid,
                        is_hovering: true,
                    }));
                }
            });
        }
        {
            let q = Rc::clone(&self.event_queue);
            let sup = Rc::clone(&self.suppress_signals);
            let nid = node.id;
            motion_ctrl.connect_leave(move |_| {
                if !sup.get() {
                    q.borrow_mut().push(GtkReconcilerEvent::Input(FyreInputEvent::Hover {
                        node_id: nid,
                        is_hovering: false,
                    }));
                }
            });
        }
        widget.add_controller(motion_ctrl);

        // Keyboard controller (`EventControllerKey`)
        let key_ctrl = gtk4::EventControllerKey::new();
        {
            let q = Rc::clone(&self.event_queue);
            let sup = Rc::clone(&self.suppress_signals);
            let nid = node.id;
            key_ctrl.connect_key_pressed(move |_, keyval, keycode, state| {
                if !sup.get() {
                    let key_name = keyval
                        .name()
                        .map(|g| g.to_string())
                        .unwrap_or_default();
                    q.borrow_mut().push(GtkReconcilerEvent::Input(FyreInputEvent::Key {
                        node_id: Some(nid),
                        key: key_name,
                        code: format!("Key{keycode}"),
                        is_down: true,
                        modifiers: state.bits(),
                    }));
                }
                gtk4::glib::Propagation::Proceed
            });
        }
        widget.add_controller(key_ctrl);
    }

    fn apply_aria_relations(&self, store: &FyreNodeStore) {
        for (&nid, widget) in &self.widgets {
            let Some(node) = store.node(nid) else { continue };
            let aria = AriaMetadata::from_attributes(&node.attributes, None);
            let labelled_target = aria
                .labelled_by
                .as_deref()
                .and_then(|xml_id| store.find_by_xml_id(xml_id))
                .and_then(|target_id| self.widgets.get(&target_id));
            let described_target = aria
                .described_by
                .as_deref()
                .and_then(|xml_id| store.find_by_xml_id(xml_id))
                .and_then(|target_id| self.widgets.get(&target_id));
            if labelled_target.is_some() || described_target.is_some() {
                apply_aria_to_widget(widget, &aria, labelled_target, described_target);
            }
        }
    }

    fn apply_scroll_commands(&self, commands: &[PendingScrollCommand], _reduced_motion: bool) {
        for cmd in commands {
            match cmd {
                PendingScrollCommand::ScrollTo { node_id, x, y, .. } => {
                    if let Some(w) = self.widgets.get(node_id)
                        && let Some(sw) = w.downcast_ref::<gtk4::ScrolledWindow>()
                    {
                        sw.hadjustment().set_value(*x);
                        sw.vadjustment().set_value(*y);
                    }
                }
                PendingScrollCommand::ScrollIntoView { node_id, .. } => {
                    if let Some(w) = self.widgets.get(node_id) {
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

    /// Publishes live bounding frames & scroll metrics from `widget.compute_bounds()` into
    /// `GeometrySnapshot` (`SPEC.md` §3.6 & §10.4).
    pub fn sync_geometry(&self, store: &FyreNodeStore, geometry: &GeometrySnapshot) {
        geometry.reset();
        for (z_idx, (&nid, widget)) in self.widgets.iter().enumerate() {
            let rect = widget.compute_bounds(&self.root_container).map_or_else(
                || {
                    let (w, h) = (f64::from(widget.width().max(0)), f64::from(widget.height().max(0)));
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
            let txt = store.text_content(nid);
            let text_opt = (!txt.is_empty()).then_some(txt.as_str());
            #[allow(clippy::cast_possible_wrap)]
            geometry.update_node(nid, rect, widget.is_visible(), z_idx as i64, scroll, text_opt);
        }
    }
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
"#;
