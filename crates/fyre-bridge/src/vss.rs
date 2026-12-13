//! Framework-agnostic VSS 1.0 Core (`text/gtk+vss` & `text/vss`) parser, cascade engine,
//! and interned style differ delegating comment stripping, URL sanitization, parsing, and
//! cascade evaluation to `crane-mock`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, RwLock};

use crate::ffi;
use crate::profile::{FyreClientProfile, FyreContrast};
use crate::types::{
    FyreDiagnostic, FyreFontFacePayload, FyreNodeId, FyreNodeKind, FyreSubtreeNode, RenderOp,
};
use crate::wire::{
    WireClientProfile, WireDialectCapabilities, WireReader, WireSubtreeNode, WireVssDiagnostic,
    WireVssResolveRequest, WireVssStatement, WireVssStylesheetSource, WireWriter,
};
use crate::{FYRE_DIALECT, VSS_GENERIC_MEDIA_TYPE};

pub const MAX_STYLESHEET_BYTES: usize = 512_000;
pub const MAX_NESTING_DEPTH: usize = 64;
pub const MAX_IMPORT_DEPTH: usize = 8;
pub const MAX_VAR_EXPANSION_DEPTH: usize = 32;
pub const MAX_VAR_EXPANDED_BYTES: usize = 4_096;

pub(crate) type SignatureProbe = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Callback loader type used by [`LocalVssEngine::compile`] to resolve `@import` URLs.
pub type VssImportLoader<'a> = dyn Fn(&str) -> Option<VssLoadedStylesheet> + 'a;

/// Capability manifest describing the GTK 4 + Libadwaita VML elements, modifiers, and
/// signature probe used by `crane-mock` for `@supports (...)` queries.
#[derive(Clone)]
pub struct FyreDialectCapabilities {
    pub dialect: String,
    pub supported_elements: HashSet<String>,
    pub supported_modifiers: HashSet<String>,
    pub supported_features: HashSet<String>,
    signature_probe: Option<SignatureProbe>,
    supports_cache: Arc<RwLock<HashMap<String, bool>>>,
}

impl std::fmt::Debug for FyreDialectCapabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreDialectCapabilities")
            .field("dialect", &self.dialect)
            .field("supported_elements", &self.supported_elements.len())
            .field("supported_modifiers", &self.supported_modifiers.len())
            .field("supported_features", &self.supported_features.len())
            .finish()
    }
}

impl Default for FyreDialectCapabilities {
    fn default() -> Self {
        Self::gtk_default()
    }
}

impl FyreDialectCapabilities {
    #[must_use]
    pub fn empty(dialect: impl Into<String>) -> Self {
        Self {
            dialect: dialect.into(),
            supported_elements: HashSet::new(),
            supported_modifiers: HashSet::new(),
            supported_features: HashSet::new(),
            signature_probe: None,
            supports_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Default built-in GTK 4 + Libadwaita capability set (55+ PascalCase elements & GTK modifiers).
    #[must_use]
    pub fn gtk_default() -> Self {
        const ELEMENTS: &[&str] = &[
            "VStack", "HStack", "ZStack", "Grid", "FlowBox", "Clamp", "Card", "PreferencesGroup",
            "ActionRow", "SwitchRow", "ExpanderRow", "StatusPage", "Banner", "HeaderBar",
            "NavigationStack", "NavigationSplitView", "NavigationLink", "TabView", "Tab",
            "ScrollView", "List", "Section", "GroupBox", "Form", "DisclosureGroup", "Dialog",
            "Modal", "Popover", "Menu", "Spacer", "Divider", "Label", "Text", "Heading", "Badge",
            "Button", "Link", "Toggle", "Checkbox", "Slider", "Stepper", "Picker", "TextField",
            "SecureField", "TextEditor", "SearchBar", "ColorPicker", "DatePicker", "ProgressView",
            "Gauge", "Spinner", "Canvas", "Rectangle", "RoundedRectangle", "Circle", "Capsule",
            "Image", "AsyncImage", "FontFace", "ContentUnavailableView", "Table", "TableColumn",
            "TableRow", "TableCell", "Toast",
        ];
        const MODIFIERS: &[&str] = &[
            "css_class", "background", "color", "foreground_color", "padding", "margin",
            "spacing", "border_radius", "border", "shadow", "font_size", "font_weight",
            "font_family", "font_style", "line_height", "letter_spacing", "text_align",
            "text_decoration", "width", "height", "min_width", "min_height", "max_width",
            "max_height", "hexpand", "vexpand", "halign", "valign", "opacity", "tooltip",
            "sensitive", "visible", "cursor", "transition", "scale", "rotate", "fill", "stroke",
            "resizable", "aspect_ratio", "bold", "italic", "underline", "on_click", "on_hover",
            "sheet", "full_screen_cover",
        ];
        const FEATURES: &[&str] = &[
            "gtk", "gtk4", "libadwaita", "wayland", "css-provider", "accessibility",
            "remote-fonts", "async-image", "navigation-split-view", "alert-dialog",
        ];
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            supported_elements: ELEMENTS.iter().copied().map(str::to_owned).collect(),
            supported_modifiers: MODIFIERS.iter().copied().map(str::to_owned).collect(),
            supported_features: FEATURES.iter().copied().map(str::to_owned).collect(),
            signature_probe: None,
            supports_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    #[must_use]
    pub fn with_element(mut self, tag: impl Into<String>) -> Self {
        self.supported_elements.insert(tag.into());
        self.clear_cache();
        self
    }

    #[must_use]
    pub fn with_modifier(mut self, modifier: impl Into<String>) -> Self {
        self.supported_modifiers.insert(modifier.into());
        self.clear_cache();
        self
    }

    #[must_use]
    pub fn with_feature(mut self, feature: impl Into<String>) -> Self {
        self.supported_features.insert(feature.into());
        self.clear_cache();
        self
    }

    #[must_use]
    pub fn with_signature_probe(
        mut self,
        probe: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.signature_probe = Some(Arc::new(probe));
        self.clear_cache();
        self
    }

    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.supports_cache.write() {
            guard.clear();
        }
    }

    #[must_use]
    pub fn cached_probe_count(&self) -> usize {
        self.supports_cache.read().map(|g| g.len()).unwrap_or(0)
    }

    pub(crate) fn probe_signature_memoized(&self, stmt: &str) -> bool {
        let key = format!("sig:{stmt}");
        if let Ok(guard) = self.supports_cache.read()
            && let Some(&cached) = guard.get(&key)
        {
            return cached;
        }
        let value = if let Some(ref probe) = self.signature_probe {
            probe(stmt)
        } else {
            let base = stmt.trim().trim_start_matches('.').split('(').next().unwrap_or(stmt).trim();
            self.supported_modifiers.contains(base) || self.supported_features.contains(base)
        };
        if let Ok(mut guard) = self.supports_cache.write() {
            guard.insert(key, value);
        }
        value
    }

    pub(crate) fn has_signature_probe(&self) -> bool {
        self.signature_probe.is_some()
    }

    pub(crate) fn to_wire(&self) -> WireDialectCapabilities {
        let mut supported_elements: Vec<String> = self.supported_elements.iter().cloned().collect();
        supported_elements.sort();
        let mut supported_modifiers: Vec<String> = self
            .supported_modifiers
            .iter()
            .chain(self.supported_features.iter())
            .cloned()
            .collect();
        supported_modifiers.sort();
        supported_modifiers.dedup();
        WireDialectCapabilities {
            dialect: self.dialect.clone(),
            supported_elements,
            supported_modifiers,
            has_signature_probe: self.signature_probe.is_some(),
        }
    }

    pub(crate) fn memoized_probe_arc(&self) -> Option<SignatureProbe> {
        let probe = self.signature_probe.as_ref()?.clone();
        let cache = Arc::clone(&self.supports_cache);
        Some(Arc::new(move |stmt: &str| {
            let key = format!("sig:{stmt}");
            if let Ok(guard) = cache.read()
                && let Some(&cached) = guard.get(&key)
            {
                return cached;
            }
            let val = probe(stmt);
            if let Ok(mut guard) = cache.write() {
                guard.insert(key, val);
            }
            val
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssCustomProperty {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VssRuleStatement {
    Reset,
    Modifier(String),
}

#[derive(Debug, Clone, Default)]
pub struct VssParsedStylesheet {
    pub total_rules: u32,
    pub font_faces: Vec<FyreFontFacePayload>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VssInlineStyle {
    pub custom_properties: Vec<VssCustomProperty>,
    pub statements: Vec<VssRuleStatement>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssStylesheetSource {
    pub css: String,
    pub url: Option<String>,
    pub content_type: Option<String>,
}

impl VssStylesheetSource {
    #[must_use]
    pub fn new(css: impl Into<String>) -> Self {
        Self { css: css.into(), url: None, content_type: None }
    }

    #[must_use]
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    #[must_use]
    pub fn with_content_type(mut self, content_type: impl Into<String>) -> Self {
        self.content_type = Some(content_type.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VssLoadedStylesheet {
    pub css: String,
    pub content_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct VssCompiledStylesheetSet {
    pub active_dialect: String,
    pub total_rules: usize,
    pub font_faces: Vec<FyreFontFacePayload>,
    pub diagnostics: Vec<FyreDiagnostic>,
    wire_sources: Vec<WireVssStylesheetSource>,
    wire_registry: BTreeMap<String, WireVssStylesheetSource>,
}

#[derive(Debug, Clone, Default)]
pub struct VssResolutionResult {
    pub style_table: Vec<String>,
    pub resolved_by_node: BTreeMap<FyreNodeId, Vec<String>>,
    pub font_faces: Vec<FyreFontFacePayload>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VssInternedDiff {
    pub style_table: Vec<String>,
    pub ops: Vec<RenderOp>,
}

impl VssInternedDiff {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// VSS 1.0 Core stylesheet & inline style parser backed by `crane-mock`.
pub struct LocalVssParser;

impl LocalVssParser {
    #[must_use]
    pub fn strip_comments(src: &str) -> String {
        ffi::vss_strip_comments(src).unwrap_or_else(|_| src.to_owned())
    }

    #[must_use]
    pub fn resolve_url(raw_url: &str, base_url: &str, allow_data: bool) -> Option<String> {
        ffi::vss_resolve_url_ex(raw_url, base_url, allow_data)
    }

    #[must_use]
    pub fn parse_stylesheet(src: &str) -> VssParsedStylesheet {
        let Ok(bytes) = ffi::vss_parse(src, "") else {
            return VssParsedStylesheet::default();
        };
        let Ok(summary) = WireReader::new(bytes.as_slice()).read_vss_parsed_summary() else {
            return VssParsedStylesheet::default();
        };
        VssParsedStylesheet {
            total_rules: summary.total_rules,
            font_faces: summary.font_faces,
            diagnostics: summary.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }

    #[must_use]
    pub fn parse_inline_style(raw: &str) -> VssInlineStyle {
        let Ok(bytes) = ffi::vss_parse_inline_style(raw) else {
            return VssInlineStyle::default();
        };
        let Ok(wire) = WireReader::new(bytes.as_slice()).read_vss_inline_style() else {
            return VssInlineStyle::default();
        };
        VssInlineStyle {
            custom_properties: wire
                .custom_properties
                .into_iter()
                .map(|(name, value)| VssCustomProperty { name, value })
                .collect(),
            statements: wire
                .statements
                .into_iter()
                .map(|st| match st {
                    WireVssStatement::Reset => VssRuleStatement::Reset,
                    WireVssStatement::Modifier(m) => VssRuleStatement::Modifier(m),
                })
                .collect(),
            diagnostics: wire.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }
}

/// Framework-agnostic VSS 1.0 Core compiler, cascade evaluator, and style differ backed by `crane-mock`.
pub struct LocalVssEngine;

impl LocalVssEngine {
    #[must_use]
    pub fn is_content_type_compatible(content_type: Option<&str>, active_dialect: &str) -> bool {
        let Some(raw) = content_type else { return true };
        let media = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if media.is_empty() || media == VSS_GENERIC_MEDIA_TYPE || media == "text/css" {
            return true;
        }
        let d = active_dialect.trim().to_ascii_lowercase();
        media == format!("text/{d}+vss") || media == format!("application/{d}+vss")
    }

    #[must_use]
    pub fn compile(
        sources: &[VssStylesheetSource],
        active_dialect: &str,
        loader: Option<&VssImportLoader<'_>>,
    ) -> VssCompiledStylesheetSet {
        let dialect = active_dialect.trim().to_ascii_lowercase();
        let mut diagnostics = Vec::new();
        let mut wire_sources = Vec::new();
        let mut wire_registry: BTreeMap<String, WireVssStylesheetSource> = BTreeMap::new();
        let mut font_faces = Vec::new();
        let mut total_rules = 0usize;

        for source in sources {
            if !Self::is_content_type_compatible(source.content_type.as_deref(), &dialect) {
                diagnostics.push(FyreDiagnostic::info(
                    "vss.dialect-mismatch",
                    format!(
                        "Skipping stylesheet '{}' with foreign dialect Content-Type '{}'.",
                        source.url.as_deref().unwrap_or("<inline>"),
                        source.content_type.as_deref().unwrap_or("")
                    ),
                ));
                continue;
            }
            let base_url = source.url.as_deref().unwrap_or("");
            let mut active_imports = HashSet::new();
            if !base_url.is_empty() {
                let key = ffi::vss_resolve_url_ex(base_url, "", false)
                    .unwrap_or_else(|| base_url.to_owned());
                active_imports.insert(key);
            }
            inspect_and_collect_imports(
                &source.css,
                base_url,
                &dialect,
                loader,
                0,
                &mut active_imports,
                &mut wire_registry,
                &mut total_rules,
                &mut font_faces,
                &mut diagnostics,
            );
            wire_sources.push(WireVssStylesheetSource {
                url: base_url.to_owned(),
                content_type: source.content_type.clone(),
                body: source.css.clone(),
            });
        }

        VssCompiledStylesheetSet {
            active_dialect: dialect,
            total_rules,
            font_faces,
            diagnostics,
            wire_sources,
            wire_registry,
        }
    }

    #[must_use]
    pub fn resolve(
        tree: &FyreSubtreeNode,
        stylesheets: &VssCompiledStylesheetSet,
        profile: &FyreClientProfile,
        capabilities: &FyreDialectCapabilities,
    ) -> VssResolutionResult {
        let wire_root = WireSubtreeNode::from_fyre(tree);
        let mut wire_caps = capabilities.to_wire();
        if !stylesheets.active_dialect.is_empty() {
            wire_caps.dialect.clone_from(&stylesheets.active_dialect);
        }

        let req = WireVssResolveRequest {
            root: wire_root,
            stylesheets: stylesheets.wire_sources.clone(),
            registry: stylesheets.wire_registry.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            inline_blocks: Vec::new(),
            viewport_width: f64::from(profile.width),
            viewport_height: f64::from(profile.height),
            scale_factor: profile.scale,
            color_scheme: profile.color_scheme,
            reduced_motion: profile.reduced_motion,
            high_contrast: profile.contrast == FyreContrast::Increased,
            profile: Some(WireClientProfile::from_fyre(profile)),
            capabilities: wire_caps,
        };
        let mut writer = WireWriter::new();
        writer.write_vss_resolve_request(&req);
        let req_bytes = writer.into_bytes();

        let probe_closure = |stmt: &str| capabilities.probe_signature_memoized(stmt);
        let probe_opt: Option<&dyn Fn(&str) -> bool> =
            capabilities.has_signature_probe().then_some(&probe_closure);

        let mut resolved_by_node = BTreeMap::new();
        populate_renderable_element_keys(tree, &mut resolved_by_node);

        let Ok(out_bytes) = ffi::vss_resolve(&req_bytes, probe_opt) else {
            return VssResolutionResult { resolved_by_node, ..VssResolutionResult::default() };
        };
        let Ok(wire_res) = WireReader::new(out_bytes.as_slice()).read_vss_resolve_result() else {
            return VssResolutionResult { resolved_by_node, ..VssResolutionResult::default() };
        };
        for (raw_id, indices) in &wire_res.node_style_indices {
            let stmts = indices
                .iter()
                .filter_map(|&idx| wire_res.style_table.get(idx as usize).cloned())
                .collect();
            resolved_by_node.insert(FyreNodeId(*raw_id), stmts);
        }
        VssResolutionResult {
            style_table: wire_res.style_table,
            resolved_by_node,
            font_faces: wire_res.font_faces,
            diagnostics: wire_res.diagnostics.iter().map(map_wire_diagnostic).collect(),
        }
    }

    #[must_use]
    pub fn apply_and_diff(
        root: &mut FyreSubtreeNode,
        previous_styles: &BTreeMap<FyreNodeId, Vec<String>>,
        resolution: &VssResolutionResult,
    ) -> VssInternedDiff {
        apply_resolved_to_tree(root, &resolution.resolved_by_node);
        let mut style_table: Vec<String> = Vec::new();
        let mut intern_map: HashMap<String, usize> = HashMap::new();
        let mut ops: Vec<RenderOp> = Vec::new();

        for (&node_id, new_styles) in &resolution.resolved_by_node {
            let prev = previous_styles.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
            if prev == new_styles.as_slice() {
                continue;
            }
            if new_styles.is_empty() {
                ops.push(RenderOp::SetResolvedStyles { node_id, statements: None });
            } else {
                let mut indices = Vec::with_capacity(new_styles.len());
                for stmt in new_styles {
                    let idx = if let Some(&existing) = intern_map.get(stmt) {
                        existing
                    } else {
                        let next = style_table.len();
                        style_table.push(stmt.clone());
                        intern_map.insert(stmt.clone(), next);
                        next
                    };
                    indices.push(idx);
                }
                ops.push(RenderOp::SetInternedStyles { node_id, style_indices: indices });
            }
        }
        VssInternedDiff { style_table, ops }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_and_collect_imports(
    css: &str,
    base_url: &str,
    dialect: &str,
    loader: Option<&VssImportLoader<'_>>,
    depth: usize,
    active_imports: &mut HashSet<String>,
    wire_registry: &mut BTreeMap<String, WireVssStylesheetSource>,
    total_rules: &mut usize,
    font_faces: &mut Vec<FyreFontFacePayload>,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    if css.len() > MAX_STYLESHEET_BYTES {
        diagnostics.push(FyreDiagnostic::warning(
            "vss.size-limit",
            format!("Stylesheet exceeds {} byte cap.", MAX_STYLESHEET_BYTES),
        ));
        return;
    }
    if let Ok(bytes) = ffi::vss_parse(css, base_url)
        && let Ok(summary) = WireReader::new(bytes.as_slice()).read_vss_parsed_summary()
    {
        *total_rules += summary.total_rules as usize;
        font_faces.extend(summary.font_faces);
        diagnostics.extend(summary.diagnostics.iter().map(map_wire_diagnostic));
    }
    let Some(load_fn) = loader else {
        return;
    };
    let clean = LocalVssParser::strip_comments(css);
    for raw_url in extract_import_urls(&clean) {
        let Some(resolved) = ffi::vss_resolve_url_ex(&raw_url, base_url, false) else {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.unsafe-import-url",
                format!("Rejected unsafe @import URL '{raw_url}'."),
            ));
            continue;
        };
        if depth >= MAX_IMPORT_DEPTH {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.import-depth",
                format!("@import chain exceeded maximum depth ({MAX_IMPORT_DEPTH})."),
            ));
            continue;
        }
        if !active_imports.insert(resolved.clone()) {
            diagnostics.push(FyreDiagnostic::warning(
                "vss.import-cycle",
                format!("Detected cyclic @import for '{resolved}'."),
            ));
            continue;
        }
        if let Some(loaded) = load_fn(&resolved)
            && LocalVssEngine::is_content_type_compatible(loaded.content_type.as_deref(), dialect)
        {
            wire_registry.insert(
                resolved.clone(),
                WireVssStylesheetSource {
                    url: resolved.clone(),
                    content_type: loaded.content_type.clone(),
                    body: loaded.css.clone(),
                },
            );
            inspect_and_collect_imports(
                &loaded.css,
                &resolved,
                dialect,
                loader,
                depth + 1,
                active_imports,
                wire_registry,
                total_rules,
                font_faces,
                diagnostics,
            );
        }
        active_imports.remove(&resolved);
    }
}

fn extract_import_urls(clean_css: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut rest = clean_css;
    while let Some(idx) = rest.find("@import") {
        let after = rest[idx + 7..].trim_start();
        let end_stmt = after.find(';').unwrap_or(after.len());
        let stmt = &after[..end_stmt];
        if let Some(u) = parse_import_url_token(stmt) {
            urls.push(u);
        }
        rest = &after[end_stmt..];
    }
    urls
}

fn parse_import_url_token(stmt: &str) -> Option<String> {
    let s = stmt.trim();
    if let Some(inner) = s.strip_prefix("url(") {
        let close = inner.find(')')?;
        return Some(inner[..close].trim().trim_matches(['"', '\'']).to_owned());
    }
    if let Some(q) = s.chars().next()
        && (q == '"' || q == '\'')
    {
        let rest = &s[1..];
        let close = rest.find(q)?;
        return Some(rest[..close].to_owned());
    }
    None
}

fn populate_renderable_element_keys(
    root: &FyreSubtreeNode,
    out: &mut BTreeMap<FyreNodeId, Vec<String>>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind == FyreNodeKind::Element {
            out.entry(node.id).or_default();
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
}

fn apply_resolved_to_tree(
    root: &mut FyreSubtreeNode,
    resolved: &BTreeMap<FyreNodeId, Vec<String>>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Some(stmts) = resolved.get(&node.id) {
            node.resolved_styles.clone_from(stmts);
        }
        for child in &mut node.children {
            stack.push(child);
        }
    }
}

fn map_wire_diagnostic(d: &WireVssDiagnostic) -> FyreDiagnostic {
    match d.severity {
        0 => FyreDiagnostic::info("vss.info", d.message.clone()),
        2 => FyreDiagnostic::error("vss.error", d.message.clone()),
        _ => FyreDiagnostic::warning("vss.warning", d.message.clone()),
    }
}
