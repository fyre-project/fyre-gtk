//! Case-sensitive GTK 4 + Libadwaita Element Registry (`FyreElementRegistry`) with:
//! - 60+ built-in exact PascalCase elements (`SPEC.md` §3, §5, §7)
//! - Rejection of the 8 exact lowercase reserved envelope tags (`FYRE-TAG-003`),
//!   while accepting PascalCase `<Link>` and `<Title>`
//! - O(1) exact lookup (`FYRE-TAG-001`) + O(1) ASCII case-insensitive typo hint (`FYRE-TAG-002`)
//! - Fault-isolated custom view builders (`register_view` & `register_throwing_view` with
//!   `std::panic::catch_unwind` + `Result` -> `FYRE-VIEW-001`)
//! - Custom modifier registration (LIFO + `modifier_generation`) and `NativeFunction` RPC registry
//! - Immutable boot-time freeze (`freeze_at_boot()` -> `FyreDialectManifest`) (`SPEC.md` §3.5)

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};

use fyre_bridge::{
    FYRE_DIALECT, FyreCapability, FyreCapabilityRegistry, FyreControlStateSchema, FyreDiagnostic,
    FyreDialectCapabilities, FyreDialectManifest, FyreElementDefinitionSpec, FyreNodeId, FyreTabId,
    RESERVED_ENVELOPE_TAGS, VML_MEDIA_TYPE, VSS_MEDIA_TYPE, diag_codes,
};

use crate::modifiers::{CustomModifierHandler, GtkModifierEngine};
use crate::store::FyreNode;

/// Custom native GTK widget builder closure (infallible).
pub type GtkViewBuilder =
    Arc<dyn Fn(&FyreNode, &[gtk4::Widget]) -> gtk4::Widget + Send + Sync>;

/// Custom native GTK widget builder closure capable of returning an error (also panic-isolated).
pub type GtkThrowingViewBuilder =
    Arc<dyn Fn(&FyreNode, &[gtk4::Widget]) -> Result<gtk4::Widget, String> + Send + Sync>;

/// Custom JS->Native RPC function handler (`SPEC.md` §7.4).
pub type NativeFunctionHandler =
    Arc<dyn Fn(FyreTabId, FyreNodeId, &str) -> Result<String, String> + Send + Sync>;

/// Result of looking up a tag name in [`FyreElementRegistry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagLookupResult {
    /// Registered exact case match (built-in or custom).
    Registered(FyreElementDefinitionSpec),
    /// Unregistered tag that matches a registered tag ASCII case-insensitively (`FYRE-TAG-002`).
    CasingMismatch { suggestion: String },
    /// Completely unregistered tag (`FYRE-TAG-001`).
    Unknown,
}

#[derive(Clone)]
struct RegisteredView {
    spec: FyreElementDefinitionSpec,
    custom_builder: Option<GtkThrowingViewBuilder>,
}

/// Complete GTK 4 + Libadwaita element, modifier, function, and capability registry.
pub struct FyreElementRegistry {
    frozen: RwLock<bool>,
    views: RwLock<HashMap<String, RegisteredView>>,
    /// O(1) ASCII case-insensitive index (`lowercase -> canonical first-registered tag`).
    lower_index: RwLock<HashMap<String, String>>,
    modifier_engine: Arc<GtkModifierEngine>,
    native_functions: RwLock<HashMap<String, NativeFunctionHandler>>,
    capabilities: FyreCapabilityRegistry,
}

impl std::fmt::Debug for FyreElementRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreElementRegistry")
            .field("frozen", &self.is_frozen())
            .field("element_count", &self.element_count())
            .field("modifier_generation", &self.modifier_generation())
            .finish()
    }
}

impl Default for FyreElementRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreElementRegistry {
    /// Creates a new registry pre-populated with all 60+ built-in GTK 4 + Libadwaita elements.
    #[must_use]
    pub fn new() -> Self {
        let reg = Self {
            frozen: RwLock::new(false),
            views: RwLock::new(HashMap::new()),
            lower_index: RwLock::new(HashMap::new()),
            modifier_engine: Arc::new(GtkModifierEngine::new()),
            native_functions: RwLock::new(HashMap::new()),
            capabilities: FyreCapabilityRegistry::new(),
        };
        for spec in builtin_gtk_element_specs() {
            let _ = reg.insert_view_internal(spec, None);
        }
        reg
    }

    #[must_use]
    pub fn is_frozen(&self) -> bool {
        self.frozen.read().map(|g| *g).unwrap_or(false)
    }

    #[must_use]
    pub fn element_count(&self) -> usize {
        self.views.read().map(|g| g.len()).unwrap_or(0)
    }

    #[must_use]
    pub fn modifier_generation(&self) -> u64 {
        self.modifier_engine.generation()
    }

    #[must_use]
    pub fn modifier_engine(&self) -> &Arc<GtkModifierEngine> {
        &self.modifier_engine
    }

    #[must_use]
    pub fn capability_registry(&self) -> &FyreCapabilityRegistry {
        &self.capabilities
    }

    /// Validates that `tag_name` is a legal dialect Custom Element tag per `SPEC.md` §3.2–§3.4.
    /// Rejects the 8 exact lowercase reserved envelope tags (`vml`, `head`, `body`, `script`,
    /// `style`, `link`, `title`, `meta`) while accepting PascalCase `<Link>` & `<Title>`.
    pub fn validate_tag_name(tag_name: &str) -> Result<(), FyreDiagnostic> {
        if tag_name.is_empty()
            || tag_name.as_bytes()[0].is_ascii_digit()
            || tag_name.bytes().any(|b| b <= 0x20 || b == 0x7F)
        {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_SLOT_OR_RESERVED,
                format!("Invalid VML element tag name '{tag_name}'."),
            ));
        }
        if RESERVED_ENVELOPE_TAGS.contains(&tag_name) {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_SLOT_OR_RESERVED,
                format!(
                    "Cannot register reserved lowercase VML envelope tag '<{tag_name}>' (PascalCase tags like <Link> and <Title> are permitted)."
                ),
            ));
        }
        Ok(())
    }

    /// Registers a custom view builder before `FyreEngine::start()` (`SPEC.md` §3.5 & §7.1).
    pub fn register_view(
        &self,
        tag_name: impl Into<String>,
        spec: Option<FyreElementDefinitionSpec>,
        builder: GtkViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        let throwing: GtkThrowingViewBuilder =
            Arc::new(move |node, kids| Ok(builder(node, kids)));
        self.register_throwing_view(tag_name, spec, throwing)
    }

    /// Registers a fault-isolated throwing custom view builder before `FyreEngine::start()`.
    /// Both `Err(...)` returns and Rust panics are caught at the node boundary -> `FYRE-VIEW-001`.
    pub fn register_throwing_view(
        &self,
        tag_name: impl Into<String>,
        spec: Option<FyreElementDefinitionSpec>,
        builder: GtkThrowingViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_SLOT_OR_RESERVED,
                "Cannot register custom view after FyreEngine::start() has frozen the boot-time DialectManifest.",
            ));
        }
        let tag = tag_name.into();
        Self::validate_tag_name(&tag)?;
        let mut def = spec.unwrap_or_default();
        def.tag_name = tag;
        self.insert_view_internal(def, Some(builder))
    }

    /// Registers an element descriptor without replacing its native widget builder.
    pub fn register_descriptor(
        &self,
        spec: FyreElementDefinitionSpec,
    ) -> Result<(), FyreDiagnostic> {
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::TAG_SLOT_OR_RESERVED,
                "Cannot register element descriptor after FyreEngine::start().",
            ));
        }
        Self::validate_tag_name(&spec.tag_name)?;
        self.insert_view_internal(spec, None)
    }

    fn insert_view_internal(
        &self,
        spec: FyreElementDefinitionSpec,
        custom_builder: Option<GtkThrowingViewBuilder>,
    ) -> Result<(), FyreDiagnostic> {
        let tag = spec.tag_name.clone();
        let lower = tag.to_ascii_lowercase();
        if let Ok(mut views) = self.views.write() {
            views.insert(tag.clone(), RegisteredView { spec, custom_builder });
        }
        // First canonical casing wins in O(1) typo suggestion index (`SPEC.md` §3.4).
        if let Ok(mut idx) = self.lower_index.write() {
            idx.entry(lower).or_insert(tag);
        }
        Ok(())
    }

    /// Registers a custom modifier in LIFO order and atomically increments `modifier_generation`.
    pub fn register_modifier(
        &self,
        name: impl Into<String>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        self.register_context_modifier(name, None, handler)
    }

    /// Registers a context-targeted custom modifier (LIFO + `modifier_generation` bump).
    pub fn register_context_modifier(
        &self,
        name: impl Into<String>,
        allowed_tags: Option<Vec<String>>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::MOD_LIMIT_EXCEEDED,
                "Cannot register custom modifier after FyreEngine::start().",
            ));
        }
        self.modifier_engine.register_modifier(name, allowed_tags, handler);
        Ok(())
    }

    /// Registers a named JS->Native RPC function (`SPEC.md` §7.4).
    pub fn register_function(
        &self,
        name: impl Into<String>,
        handler: NativeFunctionHandler,
    ) -> Result<(), FyreDiagnostic> {
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::BRIDGE_PROTOCOL,
                "Cannot register native function after FyreEngine::start().",
            ));
        }
        if let Ok(mut guard) = self.native_functions.write() {
            guard.insert(name.into(), handler);
        }
        Ok(())
    }

    /// Invokes a registered native function, returning a structured error when unknown.
    pub fn invoke_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let handler = self
            .native_functions
            .read()
            .ok()
            .and_then(|g| g.get(fn_name).cloned())
            .ok_or_else(|| format!("Native function '{fn_name}' is not registered"))?;
        handler(tab_id, node_id, arg_json)
    }

    /// Registers a capability provider (`fyre.clipboard`, `fyre.geolocation`, etc.) before boot.
    pub fn register_capability(&self, cap: Arc<dyn FyreCapability>) -> Result<String, FyreDiagnostic> {
        if self.is_frozen() {
            return Err(FyreDiagnostic::warning(
                diag_codes::BRIDGE_PROTOCOL,
                "Cannot register capability after FyreEngine::start().",
            ));
        }
        Ok(self.capabilities.register(cap))
    }

    /// Exact O(1) case-sensitive tag lookup with O(1) case-insensitive typo hint (`SPEC.md` §5.4).
    #[must_use]
    pub fn lookup(&self, tag_name: &str) -> TagLookupResult {
        if let Ok(views) = self.views.read()
            && let Some(entry) = views.get(tag_name)
        {
            return TagLookupResult::Registered(entry.spec.clone());
        }
        let lower = tag_name.to_ascii_lowercase();
        if let Ok(idx) = self.lower_index.read()
            && let Some(canonical) = idx.get(&lower)
        {
            return TagLookupResult::CasingMismatch { suggestion: canonical.clone() };
        }
        TagLookupResult::Unknown
    }

    /// O(1) case-insensitive suggestion helper (`suggest("vstack") -> Some("VStack")`).
    #[must_use]
    pub fn suggest(&self, tag_name: &str) -> Option<String> {
        let lower = tag_name.to_ascii_lowercase();
        self.lower_index.read().ok().and_then(|idx| idx.get(&lower).cloned())
    }

    /// Returns whether a custom builder is registered for `tag_name`.
    #[must_use]
    pub fn has_custom_builder(&self, tag_name: &str) -> bool {
        self.views
            .read()
            .ok()
            .and_then(|g| g.get(tag_name).map(|v| v.custom_builder.is_some()))
            .unwrap_or(false)
    }

    /// Invokes a custom view builder with full panic + `Result` fault isolation (`FYRE-VIEW-001`).
    pub fn invoke_custom_builder(
        &self,
        node: &FyreNode,
        children: &[gtk4::Widget],
    ) -> Option<Result<gtk4::Widget, FyreDiagnostic>> {
        let builder = self
            .views
            .read()
            .ok()
            .and_then(|g| g.get(&node.tag).and_then(|v| v.custom_builder.clone()))?;

        let outcome = catch_unwind(AssertUnwindSafe(|| builder(node, children)));
        match outcome {
            Ok(Ok(widget)) => Some(Ok(widget)),
            Ok(Err(err)) => Some(Err(FyreDiagnostic::error(
                diag_codes::VIEW_FAULT,
                format!("Custom view <{}> returned error: {err}", node.tag),
            )
            .with_node(node.id)
            .with_node_summary(node.node_summary()))),
            Err(panic_payload) => {
                let reason = panic_payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                Some(Err(FyreDiagnostic::error(
                    diag_codes::VIEW_FAULT,
                    format!("Custom view <{}> panicked (isolated): {reason}", node.tag),
                )
                .with_node(node.id)
                .with_node_summary(node.node_summary())))
            }
        }
    }

    /// Emits a structured `FYRE-TAG-001` or `FYRE-TAG-002` diagnostic for an unknown tag.
    #[must_use]
    pub fn unknown_tag_diagnostic(&self, node: &FyreNode) -> FyreDiagnostic {
        match self.lookup(&node.tag) {
            TagLookupResult::CasingMismatch { suggestion } => FyreDiagnostic::warning(
                diag_codes::TAG_CASING,
                format!(
                    "Unregistered tag <{}> matches registered element <{suggestion}> with different casing.",
                    node.tag
                ),
            )
            .with_hint(format!("Did you mean <{suggestion}>?"))
            .with_node(node.id)
            .with_node_summary(node.node_summary()),
            _ => FyreDiagnostic::warning(
                diag_codes::TAG_UNKNOWN,
                format!("Unregistered VML element <{}>; rendering children transparently.", node.tag),
            )
            .with_node(node.id)
            .with_node_summary(node.node_summary()),
        }
    }

    /// Builds the complete `FyreDialectManifest` (`SPEC.md` §3.4).
    #[must_use]
    pub fn build_dialect_manifest(&self) -> FyreDialectManifest {
        let mut elements: Vec<FyreElementDefinitionSpec> = self
            .views
            .read()
            .map(|g| g.values().map(|v| v.spec.clone()).collect())
            .unwrap_or_default();
        elements.sort_by(|a, b| a.tag_name.cmp(&b.tag_name));

        let modifiers = self.modifier_engine.all_modifier_names();
        let mut native_functions: Vec<String> = self
            .native_functions
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default();
        native_functions.sort();

        let capability_ids = self.capabilities.capability_ids();

        FyreDialectManifest {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements,
            modifiers,
            native_functions,
            capability_ids,
        }
    }

    /// Builds `FyreDialectCapabilities` with a lock-free signature `@supports` probe (`SPEC.md` §6.4).
    #[must_use]
    pub fn build_dialect_capabilities(&self) -> FyreDialectCapabilities {
        let mut caps = FyreDialectCapabilities::gtk_default();
        if let Ok(views) = self.views.read() {
            for tag in views.keys() {
                caps = caps.with_element(tag.clone());
            }
        }
        for m in self.modifier_engine.all_modifier_names() {
            caps = caps.with_modifier(m);
        }
        let mod_engine = Arc::clone(&self.modifier_engine);
        caps.with_signature_probe(move |stmt| mod_engine.probe_supports_signature(stmt))
    }

    /// Freezes the registry at boot time (`SPEC.md` §3.5) and returns the immutable
    /// `(FyreDialectManifest, FyreDialectCapabilities)`.
    pub fn freeze_at_boot(&self) -> (FyreDialectManifest, FyreDialectCapabilities) {
        if let Ok(mut guard) = self.frozen.write() {
            *guard = true;
        }
        (self.build_dialect_manifest(), self.build_dialect_capabilities())
    }
}

#[allow(clippy::too_many_arguments)]
fn spec(
    tag: &str,
    attrs: &[&str],
    form_associated: bool,
    schema: FyreControlStateSchema,
    aria_role: &str,
    slots: &[&str],
    context_mods: bool,
    events: &[&str],
) -> FyreElementDefinitionSpec {
    FyreElementDefinitionSpec {
        tag_name: tag.to_owned(),
        observed_attributes: attrs.iter().copied().map(str::to_owned).collect(),
        form_associated,
        control_state_schema: schema,
        default_aria_role: aria_role.to_owned(),
        template_slots: slots.iter().copied().map(str::to_owned).collect(),
        context_specific_modifiers: context_mods,
        js_properties: Vec::new(),
        js_methods: Vec::new(),
        dispatched_events: events.iter().copied().map(str::to_owned).collect(),
    }
}

/// Complete built-in GTK 4 + Libadwaita element catalog (60+ exact PascalCase tags).
#[must_use]
pub fn builtin_gtk_element_specs() -> Vec<FyreElementDefinitionSpec> {
    use FyreControlStateSchema as S;
    vec![
        // Layout containers
        spec("VStack", &["spacing", "alignment", "homogeneous"], false, S::None, "group", &[], false, &[]),
        spec("HStack", &["spacing", "alignment", "homogeneous"], false, S::None, "group", &[], false, &[]),
        spec("ZStack", &["alignment"], false, S::None, "group", &["overlay"], false, &[]),
        spec("Grid", &["columns", "rowSpacing", "columnSpacing", "homogeneous"], false, S::None, "grid", &[], false, &[]),
        spec("FlowBox", &["rowSpacing", "columnSpacing", "maxChildrenPerLine", "selectionMode"], false, S::None, "group", &[], false, &[]),
        spec("Clamp", &["maximumSize", "tighteningThreshold"], false, S::None, "region", &[], false, &[]),
        spec("Card", &["title", "subtitle"], false, S::None, "region", &["header", "footer"], false, &[]),
        spec("Section", &["header", "footer"], false, S::None, "region", &["header", "footer"], false, &[]),
        spec("GroupBox", &["label", "title"], false, S::None, "group", &["label"], false, &[]),
        spec("Form", &["action", "method"], false, S::None, "form", &[], false, &["submit"]),
        spec("ScrollView", &["axes", "hscrollbar", "vscrollbar"], false, S::None, "region", &[], false, &["scroll"]),
        spec("Spacer", &["minLength"], false, S::None, "presentation", &[], false, &[]),
        spec("Divider", &["orientation"], false, S::None, "separator", &[], false, &[]),
        // Libadwaita rows, preferences, banners & headers
        spec("PreferencesGroup", &["title", "description"], false, S::None, "group", &["headerSuffix"], false, &[]),
        spec("ActionRow", &["title", "subtitle", "icon", "activatable"], false, S::None, "listitem", &["prefix", "suffix"], false, &["activate"]),
        spec("SwitchRow", &["title", "subtitle", "isOn", "active"], true, S::Checked, "switch", &[], false, &["change"]),
        spec("ExpanderRow", &["title", "subtitle", "expanded", "isExpanded"], true, S::Checked, "group", &["prefix", "suffix"], false, &["toggle"]),
        spec("StatusPage", &["title", "description", "icon", "iconName"], false, S::None, "region", &["child"], false, &[]),
        spec("Banner", &["title", "buttonLabel", "revealed"], false, S::None, "status", &[], false, &["buttonClicked"]),
        spec("HeaderBar", &["title", "subtitle", "showBackButton"], false, S::None, "banner", &["start", "title", "end"], false, &[]),
        spec("ContentUnavailableView", &["title", "description", "icon"], false, S::None, "region", &["actions"], false, &[]),
        spec("Toast", &["title", "timeout", "buttonLabel"], false, S::None, "status", &[], false, &["dismiss"]),
        // Navigation & Tabs
        spec("NavigationStack", &["title"], false, S::None, "navigation", &["toolbar"], false, &["navigate"]),
        spec("NavigationSplitView", &["sidebarWidth", "collapsed"], false, S::None, "navigation", &["sidebar", "content"], false, &[]),
        spec("NavigationLink", &["destination", "href", "title", "presentation"], false, S::None, "link", &[], false, &["activate"]),
        spec("TabView", &["selection", "selected"], true, S::Selection, "tablist", &[], false, &["change"]),
        spec("Tab", &["id", "title", "icon", "badge"], false, S::None, "tab", &[], false, &["select"]),
        // Collections & Tables
        spec("List", &["selection", "selectionMode"], true, S::Selection, "list", &[], false, &["select"]),
        spec("Table", &["selection", "striped"], true, S::Selection, "table", &[], false, &["select"]),
        spec("TableColumn", &["title", "width"], false, S::None, "columnheader", &[], false, &[]),
        spec("TableRow", &["id", "selected"], false, S::None, "row", &[], false, &["activate"]),
        spec("TableCell", &["align"], false, S::None, "cell", &[], false, &[]),
        // Disclosure, Modals, Dialogs, Popovers & Menus
        spec("DisclosureGroup", &["label", "isExpanded", "expanded"], true, S::Checked, "group", &["label"], false, &["toggle"]),
        spec("Dialog", &["title", "body", "heading", "open"], false, S::None, "dialog", &["actions"], false, &["response"]),
        spec("Modal", &["title", "open", "presentation"], false, S::None, "dialog", &["content"], false, &["dismiss"]),
        spec("Popover", &["open", "position"], false, S::None, "dialog", &["content"], false, &["closed"]),
        spec("Menu", &["label", "icon"], false, S::None, "menu", &["items"], false, &["select"]),
        // Typography (Notice: PascalCase <Title> and <Link> are explicitly accepted per SPEC.md §3.2!)
        spec("Label", &["text", "wrap", "ellipsize", "selectable"], false, S::None, "none", &[], true, &[]),
        spec("Text", &["text", "context", "wrap", "selectable"], false, S::None, "none", &[], true, &[]),
        spec("Heading", &["level", "text"], false, S::None, "heading", &[], true, &[]),
        spec("Title", &["text", "subtitle"], false, S::None, "heading", &[], true, &[]),
        spec("Badge", &["text", "variant"], false, S::None, "status", &[], true, &[]),
        // Actions & Interactive Form Controls
        spec("Button", &["label", "icon", "variant", "action", "disabled"], false, S::None, "button", &[], false, &["click"]),
        spec("Link", &["destination", "href", "uri", "label"], false, S::None, "link", &[], true, &["activate"]),
        spec("Toggle", &["isOn", "active", "checked", "label", "disabled"], true, S::Checked, "switch", &[], false, &["change"]),
        spec("Checkbox", &["checked", "label", "inconsistent", "disabled"], true, S::Checked, "checkbox", &[], false, &["change"]),
        spec("Slider", &["value", "min", "max", "step", "in", "disabled"], true, S::Numeric, "slider", &[], false, &["change"]),
        spec("Stepper", &["value", "min", "max", "step", "in", "disabled"], true, S::Numeric, "spinbutton", &[], false, &["change"]),
        spec("Picker", &["selection", "selected", "options", "disabled"], true, S::Selection, "combobox", &[], false, &["change"]),
        spec("TextField", &["value", "placeholder", "maxLength", "disabled"], true, S::Text, "textbox", &[], false, &["input", "activate"]),
        spec("SecureField", &["value", "placeholder", "showPeekIcon", "disabled"], true, S::Text, "textbox", &[], false, &["input", "activate"]),
        spec("TextEditor", &["value", "editable", "wrap", "disabled"], true, S::Text, "textbox", &[], false, &["input"]),
        spec("SearchBar", &["value", "placeholder", "disabled"], true, S::Text, "search", &[], false, &["search", "input"]),
        spec("ColorPicker", &["value", "color", "title", "withAlpha"], true, S::Color, "button", &[], false, &["change"]),
        spec("DatePicker", &["value", "date", "showHeading"], true, S::Date, "grid", &[], false, &["change"]),
        // Indicators & Feedback
        spec("ProgressView", &["value", "fraction", "total", "text", "indeterminate"], false, S::Numeric, "progressbar", &[], false, &[]),
        spec("Gauge", &["value", "min", "max", "mode"], false, S::Numeric, "meter", &[], false, &[]),
        spec("Spinner", &["spinning", "active", "size"], false, S::None, "status", &[], false, &[]),
        // Graphics & Shapes
        spec("Canvas", &["width", "height", "draw"], false, S::None, "img", &[], true, &[]),
        spec("Rectangle", &["width", "height", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("RoundedRectangle", &["width", "height", "cornerRadius", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("Circle", &["diameter", "radius", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        spec("Capsule", &["width", "height", "fill", "stroke"], false, S::None, "img", &[], true, &[]),
        // Media & Fonts
        spec("Image", &["src", "icon", "iconName", "alt", "pixelSize"], false, S::None, "img", &[], true, &[]),
        spec("AsyncImage", &["src", "alt", "width", "height"], false, S::None, "img", &["phase.empty", "phase.success", "phase.failure"], true, &["load", "error"]),
        spec("FontFace", &["family", "src", "weight", "fontStyle", "display"], false, S::None, "none", &[], false, &["load", "error"]),
    ]
}
