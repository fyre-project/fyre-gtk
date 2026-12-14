//! Zero-dependency native GTK 4 + Libadwaita VSS `ModifierParser`, bounded 512-entry LRU cache,
//! DoS budgets (`FYRE-MOD-004`), VSS §11 context partitioning (`FYRE-MOD-003`), lock-free
//! `@supports` signature probe, and scoped GTK 4 CSS compiler (`SPEC.md` §6).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use fyre_bridge::{FyreDiagnostic, FyreNodeId, diag_codes};

/// Hard security & DoS caps (`SPEC.md` §6.2 -> `FYRE-MOD-004`).
pub const MAX_STYLE_BYTES: usize = 32_768;
pub const MAX_MODIFIERS_PER_STYLE: usize = 128;
pub const MAX_EXPR_DEPTH: usize = 64;
pub const MAX_AST_NODES: usize = 1_024;
pub const MAX_PARSE_ISSUES: usize = 32;
pub const DEFAULT_LRU_CAPACITY: usize = 512;

/// Host-language declaration keywords rejected inside modifier expressions (`FYRE-MOD-004`).
const DISALLOWED_HOST_KEYWORDS: [&str; 12] = [
    "struct", "fn", "func", "let", "var", "if", "else", "for", "while", "switch", "match", "impl",
];

/// VSS §11 element context categories for typed modifier partitioning (`SPEC.md` §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModifierContext {
    /// Generic widget modifier applicable to any GTK widget.
    Generic,
    /// Context-specific typography modifiers (`bold`, `italic`, `underline`) for text elements.
    Text,
    /// Context-specific image modifiers (`resizable`, `aspect_ratio`) for `Image`/`AsyncImage`.
    Image,
    /// Context-specific drawing/shape modifiers (`fill`, `stroke`) for shapes & `Canvas`.
    Shape,
}

impl ModifierContext {
    #[must_use]
    pub fn matches_tag(self, tag: &str) -> bool {
        match self {
            Self::Generic => true,
            Self::Text => matches!(tag, "Text" | "Label" | "Heading" | "Badge" | "Link"),
            Self::Image => matches!(tag, "Image" | "AsyncImage"),
            Self::Shape => {
                matches!(tag, "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" | "Canvas")
            }
        }
    }
}

/// Typed argument AST node parsed from a modifier call.
#[derive(Debug, Clone, PartialEq)]
pub enum ModifierArg {
    Number(f64),
    Dimension(f64, String),
    String(String),
    Color(String),
    Bool(bool),
    Ident(String),
    /// Two-way `$binding` reference (`SPEC.md` §7.4).
    Binding(String),
    /// Template `:slotName` reference (`SPEC.md` §5.4).
    Slot(String),
    /// Named argument (`key: value`).
    Named(String, Box<ModifierArg>),
    /// Nested function call (e.g., `rgb(255, 0, 128)`, `attr(color, #fff)`).
    Call(String, Vec<ModifierArg>),
}

impl ModifierArg {
    #[must_use]
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) | Self::Dimension(n, _) if n.is_finite() => Some(*n),
            Self::Named(_, inner) => inner.as_number(),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            Self::Ident(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            Self::Named(_, inner) => inner.as_bool(),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::Color(s) | Self::Ident(s) => Some(s.as_str()),
            Self::Named(_, inner) => inner.as_str(),
            _ => None,
        }
    }

    #[must_use]
    pub fn to_css_value(&self) -> Option<String> {
        match self {
            Self::Number(n) if n.is_finite() => Some(format_css_num(*n)),
            Self::Dimension(n, unit) if n.is_finite() => Some(format!("{}{unit}", format_css_num(*n))),
            Self::String(s) => Some(s.clone()),
            Self::Color(c) => Some(c.clone()),
            Self::Ident(id) => Some(id.clone()),
            Self::Bool(b) => Some(b.to_string()),
            Self::Named(_, inner) => inner.to_css_value(),
            Self::Call(name, args) => {
                let parts: Option<Vec<String>> = args.iter().map(Self::to_css_value).collect();
                Some(format!("{name}({})", parts?.join(", ")))
            }
            Self::Binding(_) | Self::Slot(_) | Self::Number(_) | Self::Dimension(_, _) => None,
        }
    }
}

/// Parsed single modifier invocation (e.g., `padding(16)` or `border(1, #3584e4)`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModifierCall {
    pub name: String,
    pub args: Vec<ModifierArg>,
}

/// Output of parsing a single modifier chain string.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedModifierChain {
    pub calls: Vec<ModifierCall>,
    pub issues: Vec<FyreDiagnostic>,
    pub bypassed_cache: bool,
}

/// Horizontal/vertical GTK widget alignment token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtkAlignToken {
    Fill,
    Start,
    End,
    Center,
    Baseline,
}

impl GtkAlignToken {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
            "fill" => Some(Self::Fill),
            "start" | "leading" | "left" | "top" => Some(Self::Start),
            "end" | "trailing" | "right" | "bottom" => Some(Self::End),
            "center" => Some(Self::Center),
            "baseline" => Some(Self::Baseline),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_gtk(self) -> gtk4::Align {
        match self {
            Self::Fill => gtk4::Align::Fill,
            Self::Start => gtk4::Align::Start,
            Self::End => gtk4::Align::End,
            Self::Center => gtk4::Align::Center,
            Self::Baseline => gtk4::Align::Baseline,
        }
    }
}

/// Text alignment token mapped natively to `gtk4::Label` / `gtk4::TextView` / `gtk4::Entry`
/// (GTK 4 CSS does not support the web `text-align` property).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GtkTextAlign {
    Start,
    Center,
    End,
    Justify,
}

impl GtkTextAlign {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
            "left" | "start" | "leading" => Some(Self::Start),
            "center" | "middle" => Some(Self::Center),
            "right" | "end" | "trailing" => Some(Self::End),
            "justify" | "fill" => Some(Self::Justify),
            _ => None,
        }
    }

    #[must_use]
    pub const fn to_xalign(self) -> f32 {
        match self {
            Self::Start | Self::Justify => 0.0,
            Self::Center => 0.5,
            Self::End => 1.0,
        }
    }

    #[must_use]
    pub const fn to_gtk_justification(self) -> gtk4::Justification {
        match self {
            Self::Start => gtk4::Justification::Left,
            Self::Center => gtk4::Justification::Center,
            Self::End => gtk4::Justification::Right,
            Self::Justify => gtk4::Justification::Fill,
        }
    }
}

/// Resolved native GTK 4 + Libadwaita styling & widget properties produced from VSS + inline modifiers.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedGtkStyle {
    /// Additional CSS classes to attach via `widget.add_css_class(...)`.
    pub css_classes: Vec<String>,
    /// Scoped GTK CSS declarations (`property: value;`) rendered into `.fyre-n-<id> { ... }`.
    pub css_declarations: BTreeMap<String, String>,
    /// Direct GTK widget layout properties.
    pub margin_top: Option<i32>,
    pub margin_bottom: Option<i32>,
    pub margin_start: Option<i32>,
    pub margin_end: Option<i32>,
    pub spacing: Option<i32>,
    pub width_request: Option<i32>,
    pub height_request: Option<i32>,
    pub max_width: Option<i32>,
    pub max_height: Option<i32>,
    pub hexpand: Option<bool>,
    pub vexpand: Option<bool>,
    pub halign: Option<GtkAlignToken>,
    pub valign: Option<GtkAlignToken>,
    pub text_align: Option<GtkTextAlign>,
    pub opacity: Option<f64>,
    pub transform_scale: Option<f64>,
    pub transform_rotate_deg: Option<f64>,
    pub tooltip: Option<String>,
    pub sensitive: Option<bool>,
    pub visible: Option<bool>,
    pub cursor: Option<String>,
    /// Context-specific shape/image properties.
    pub shape_fill: Option<String>,
    pub shape_stroke: Option<(String, f64)>,
    pub image_resizable: bool,
    pub image_aspect_ratio: Option<String>,
    /// Declarative event/binding hints.
    pub on_click_event: Option<String>,
    pub on_hover_event: Option<String>,
    /// Active `$binding` references (`modifier_name -> (attr_name, optional_slot)`).
    pub bindings: BTreeMap<String, (String, Option<String>)>,
}

impl ResolvedGtkStyle {
    /// Compiles scoped GTK 4 CSS rule for `.fyre-n-<node_id>` (empty string if no CSS declarations).
    #[must_use]
    pub fn compile_scoped_css(&self, node_id: FyreNodeId) -> String {
        let has_transform = self.transform_scale.is_some() || self.transform_rotate_deg.is_some();
        if self.css_declarations.is_empty() && !has_transform {
            return String::new();
        }
        let mut out = format!(".fyre-n-{} {{\n", node_id.0);
        for (prop, val) in &self.css_declarations {
            let _ = writeln!(out, "  {prop}: {val};");
        }
        if has_transform {
            let mut parts = Vec::with_capacity(2);
            if let Some(s) = self.transform_scale {
                parts.push(format!("scale({})", format_css_num(s)));
            }
            if let Some(deg) = self.transform_rotate_deg {
                parts.push(format!("rotate({}deg)", format_css_num(deg)));
            }
            let _ = writeln!(out, "  transform: {};", parts.join(" "));
        }
        out.push_str("}\n");
        out
    }
}

/// Custom modifier closure registered via `FyreElementRegistry::register_modifier` (`SPEC.md` §7.2).
/// Returns `Ok(())` if applied, or `Err(reason)` to trigger LIFO fallback to earlier handlers.
pub type CustomModifierHandler =
    Arc<dyn Fn(&ModifierCall, &mut ResolvedGtkStyle) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct CustomModifierEntry {
    pub allowed_tags: Option<Vec<String>>,
    pub handler: CustomModifierHandler,
}

/// Bounded 512-entry LRU cache + LIFO custom modifier registry with atomic `modifier_generation`
/// invalidation (`SPEC.md` §6.2 & §7.2).
pub struct GtkModifierEngine {
    generation: AtomicU64,
    cache_capacity: usize,
    lru_order: RwLock<VecDeque<(String, u64)>>,
    lru_map: RwLock<HashMap<(String, u64), ParsedModifierChain>>,
    custom_modifiers: RwLock<HashMap<String, Vec<CustomModifierEntry>>>,
}

impl std::fmt::Debug for GtkModifierEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GtkModifierEngine")
            .field("generation", &self.generation())
            .field("cache_len", &self.cache_len())
            .finish()
    }
}

impl Default for GtkModifierEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl GtkModifierEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_LRU_CAPACITY)
    }

    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            generation: AtomicU64::new(1),
            cache_capacity: cap,
            lru_order: RwLock::new(VecDeque::with_capacity(cap)),
            lru_map: RwLock::new(HashMap::with_capacity(cap)),
            custom_modifiers: RwLock::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.lru_map.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Clears the parsed modifier LRU cache (called on `handle_memory_pressure`).
    pub fn clear_cache(&self) {
        if let Ok(mut q) = self.lru_order.write() {
            q.clear();
        }
        if let Ok(mut m) = self.lru_map.write() {
            m.clear();
        }
    }

    /// Registers a custom modifier handler (pushed onto LIFO stack) and bumps `modifier_generation`.
    pub fn register_modifier(
        &self,
        name: impl Into<String>,
        allowed_tags: Option<Vec<String>>,
        handler: CustomModifierHandler,
    ) {
        let key = name.into();
        if let Ok(mut guard) = self.custom_modifiers.write() {
            guard
                .entry(key)
                .or_default()
                .push(CustomModifierEntry { allowed_tags, handler });
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Returns all supported modifier names (built-ins + custom registered modifiers).
    #[must_use]
    pub fn all_modifier_names(&self) -> Vec<String> {
        let mut names: Vec<String> = BUILTIN_MODIFIER_NAMES.iter().copied().map(str::to_owned).collect();
        if let Ok(guard) = self.custom_modifiers.read() {
            for k in guard.keys() {
                if !names.iter().any(|n| n == k) {
                    names.push(k.clone());
                }
            }
        }
        names.sort();
        names
    }

    /// Parses a modifier chain with 512-entry LRU caching and hard DoS budgets (`FYRE-MOD-004`).
    #[must_use]
    pub fn parse_cached(&self, raw: &str) -> ParsedModifierChain {
        if raw.len() > MAX_STYLE_BYTES {
            return ParsedModifierChain {
                calls: Vec::new(),
                issues: vec![FyreDiagnostic::warning(
                    diag_codes::MOD_LIMIT_EXCEEDED,
                    format!(
                        "Modifier input exceeds 32 KiB security cap ({} > {MAX_STYLE_BYTES} bytes).",
                        raw.len()
                    ),
                )],
                bypassed_cache: true,
            };
        }

        // Statements containing dynamic `attr(...)` bypass the static LRU cache (`SPEC.md` §6.2 & §7.4).
        let has_dynamic_attr = raw.contains("attr(");
        let gen_id = self.generation();
        if !has_dynamic_attr {
            let key = (raw.to_owned(), gen_id);
            if let Ok(guard) = self.lru_map.read()
                && let Some(hit) = guard.get(&key)
            {
                return hit.clone();
            }
        }

        let mut parsed = parse_modifier_chain_uncached(raw);
        parsed.bypassed_cache = has_dynamic_attr;

        if !has_dynamic_attr {
            let key = (raw.to_owned(), gen_id);
            if let (Ok(mut map), Ok(mut order)) = (self.lru_map.write(), self.lru_order.write())
                && !map.contains_key(&key)
            {
                while order.len() >= self.cache_capacity {
                    if let Some(evicted) = order.pop_front() {
                        map.remove(&evicted);
                    }
                }
                order.push_back(key.clone());
                map.insert(key, parsed.clone());
            }
        }
        parsed
    }

    /// Evaluates a node's resolved VSS statements + optional inline `style="..."` into a
    /// [`ResolvedGtkStyle`], enforcing VSS §11 context partitioning (`FYRE-MOD-003`), LIFO custom
    /// modifiers, native `attr()` same-node resolution, and `FYRE-MOD-001..004` diagnostics.
    #[must_use]
    pub fn resolve_node_style(
        &self,
        node_id: FyreNodeId,
        tag: &str,
        attributes: &BTreeMap<String, String>,
        resolved_statements: &[String],
        inline_style: Option<&str>,
    ) -> (ResolvedGtkStyle, Vec<FyreDiagnostic>) {
        let mut style = ResolvedGtkStyle::default();
        let mut diags = Vec::new();

        // Collect parsed statements: separate VSS statements allow VSS §11 cross-statement partitioning.
        let mut context_bucket: Vec<ModifierCall> = Vec::new();
        let mut generic_bucket: Vec<ModifierCall> = Vec::new();
        let mut total_mods = 0usize;

        let push_statement = |stmt: &str,
                              allow_cross_partition: bool,
                              context_bucket: &mut Vec<ModifierCall>,
                              generic_bucket: &mut Vec<ModifierCall>,
                              total_mods: &mut usize,
                              diags: &mut Vec<FyreDiagnostic>| {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                return;
            }
            let parsed = self.parse_cached(trimmed);
            for mut issue in parsed.issues {
                issue.node_id = Some(node_id);
                diags.push(issue);
            }
            let mut seen_generic_in_stmt = false;
            let mut stmt_calls = Vec::new();
            for mut call in parsed.calls {
                if *total_mods >= MAX_MODIFIERS_PER_STYLE {
                    diags.push(
                        FyreDiagnostic::warning(
                            diag_codes::MOD_LIMIT_EXCEEDED,
                            format!("Exceeded max {MAX_MODIFIERS_PER_STYLE} modifiers on node."),
                        )
                        .with_node(node_id),
                    );
                    break;
                }
                *total_mods += 1;

                // Resolve native `attr(...)` args strictly from same-node attributes (`SPEC.md` §7.4).
                for arg in &mut call.args {
                    resolve_native_attr_arg(arg, attributes, node_id, diags);
                }

                let ctx = builtin_modifier_context(&call.name);
                if ctx != ModifierContext::Generic {
                    if !ctx.matches_tag(tag) {
                        diags.push(
                            FyreDiagnostic::warning(
                                diag_codes::MOD_CONTEXT_MISMATCH,
                                format!(
                                    "Context-specific modifier '{}()' is incompatible with <{tag}>.",
                                    call.name
                                ),
                            )
                            .with_node(node_id),
                        );
                        continue;
                    }
                    if seen_generic_in_stmt {
                        // Intra-statement barrier violation (`SPEC.md` §6.3 -> FYRE-MOD-003)
                        diags.push(
                            FyreDiagnostic::warning(
                                diag_codes::MOD_CONTEXT_MISMATCH,
                                format!(
                                    "Context-specific modifier '{}()' cannot follow a generic modifier in the same statement.",
                                    call.name
                                ),
                            )
                            .with_node(node_id),
                        );
                        continue;
                    }
                } else {
                    seen_generic_in_stmt = true;
                }
                stmt_calls.push((ctx, call));
            }

            if allow_cross_partition
                && !stmt_calls.is_empty()
                && stmt_calls.iter().all(|(c, _)| *c != ModifierContext::Generic)
            {
                for (_, call) in stmt_calls {
                    context_bucket.push(call);
                }
            } else {
                for (_, call) in stmt_calls {
                    generic_bucket.push(call);
                }
            }
        };

        if !resolved_statements.is_empty() {
            for stmt in resolved_statements {
                push_statement(
                    stmt,
                    true,
                    &mut context_bucket,
                    &mut generic_bucket,
                    &mut total_mods,
                    &mut diags,
                );
            }
        } else if let Some(inline) = inline_style {
            for part in split_top_level_statements(inline) {
                push_statement(
                    part,
                    false,
                    &mut context_bucket,
                    &mut generic_bucket,
                    &mut total_mods,
                    &mut diags,
                );
            }
        }

        for call in context_bucket.into_iter().chain(generic_bucket) {
            self.apply_call(node_id, tag, &call, &mut style, &mut diags);
        }

        (style, diags)
    }

    fn apply_call(
        &self,
        node_id: FyreNodeId,
        tag: &str,
        call: &ModifierCall,
        style: &mut ResolvedGtkStyle,
        diags: &mut Vec<FyreDiagnostic>,
    ) {
        // 1. LIFO custom modifier override check (`SPEC.md` §7.2)
        if let Ok(guard) = self.custom_modifiers.read()
            && let Some(stack) = guard.get(&call.name)
            && !stack.is_empty()
        {
            let mut last_err = None;
            let mut context_mismatch = false;
            for entry in stack.iter().rev() {
                if let Some(ref allowed) = entry.allowed_tags
                    && !allowed.iter().any(|t| t == tag)
                {
                    context_mismatch = true;
                    continue;
                }
                match (entry.handler)(call, style) {
                    Ok(()) => return,
                    Err(e) => last_err = Some(e),
                }
            }
            if context_mismatch && last_err.is_none() {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_CONTEXT_MISMATCH,
                        format!("Custom modifier '{}' is not allowed on <{tag}>.", call.name),
                    )
                    .with_node(node_id),
                );
                return;
            }
            if !is_builtin_modifier(&call.name) {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_INVALID_ARG,
                        format!(
                            "Custom modifier '{}' failed: {}",
                            call.name,
                            last_err.unwrap_or_else(|| "invalid arguments".to_owned())
                        ),
                    )
                    .with_node(node_id),
                );
                return;
            }
        }

        // 2. Built-in GTK 4 + Libadwaita modifier dispatch
        match apply_builtin_modifier(call, style) {
            Ok(()) => {}
            Err(BuiltinModError::Unknown) => {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_UNKNOWN,
                        format!("Unknown GTK modifier '{}'.", call.name),
                    )
                    .with_node(node_id),
                );
            }
            Err(BuiltinModError::InvalidArgs(msg)) => {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_INVALID_ARG,
                        format!("Invalid arguments for modifier '{}': {msg}", call.name),
                    )
                    .with_node(node_id),
                );
            }
        }
    }

    /// Pure, lock-free-compatible signature-level `@supports (...)` probe (`SPEC.md` §6.4).
    /// Returns `true` iff every modifier in `statement` is recognized AND validates cleanly
    /// without emitting any user-facing warnings.
    #[must_use]
    pub fn probe_supports_signature(&self, statement: &str) -> bool {
        let trimmed = statement.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_STYLE_BYTES {
            return false;
        }
        let parsed = parse_modifier_chain_uncached(trimmed);
        if !parsed.issues.is_empty() || parsed.calls.is_empty() {
            return false;
        }
        let custom_snapshot: HashMap<String, Vec<CustomModifierEntry>> = self
            .custom_modifiers
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut dummy = ResolvedGtkStyle::default();
        for call in &parsed.calls {
            if let Some(entries) = custom_snapshot.get(&call.name)
                && entries.iter().rev().any(|e| (e.handler)(call, &mut dummy).is_ok())
            {
                continue;
            }
            if apply_builtin_modifier(call, &mut dummy).is_err() {
                return false;
            }
        }
        true
    }
}

/// All built-in GTK 4 + Libadwaita modifier names.
pub const BUILTIN_MODIFIER_NAMES: &[&str] = &[
    "css_class", "background", "color", "foreground_color", "padding", "margin", "spacing",
    "border_radius", "border", "shadow", "font_size", "font_weight", "font_family", "font_style",
    "line_height", "letter_spacing", "text_align", "text_decoration", "width", "height",
    "min_width", "min_height", "max_width", "max_height", "hexpand", "vexpand", "halign",
    "valign", "opacity", "tooltip", "sensitive", "visible", "cursor", "transition", "scale",
    "rotate", "fill", "stroke", "resizable", "aspect_ratio", "bold", "italic", "underline",
    "on_click", "on_hover", "sheet", "full_screen_cover",
];

#[must_use]
pub fn is_builtin_modifier(name: &str) -> bool {
    BUILTIN_MODIFIER_NAMES.contains(&name)
}

#[must_use]
pub fn builtin_modifier_context(name: &str) -> ModifierContext {
    match name {
        "bold" | "italic" | "underline" => ModifierContext::Text,
        "resizable" | "aspect_ratio" => ModifierContext::Image,
        "fill" | "stroke" => ModifierContext::Shape,
        _ => ModifierContext::Generic,
    }
}

enum BuiltinModError {
    Unknown,
    InvalidArgs(String),
}

fn apply_builtin_modifier(
    call: &ModifierCall,
    style: &mut ResolvedGtkStyle,
) -> Result<(), BuiltinModError> {
    let args = &call.args;
    match call.name.as_str() {
        "css_class" => {
            if args.is_empty() {
                return Err(BuiltinModError::InvalidArgs("expected at least 1 class name".into()));
            }
            for arg in args {
                let Some(cls) = arg.as_str().filter(|s| !s.trim().is_empty()) else {
                    return Err(BuiltinModError::InvalidArgs("expected class name string".into()));
                };
                for token in cls.split_whitespace() {
                    if !style.css_classes.iter().any(|c| c == token) {
                        style.css_classes.push(token.to_owned());
                    }
                }
            }
            Ok(())
        }
        "background" => {
            let val = single_css_arg(args, "color or gradient")?;
            if val.contains("gradient(") {
                style.css_declarations.insert("background-image".into(), val);
            } else {
                style.css_declarations.insert("background-color".into(), val);
            }
            Ok(())
        }
        "color" | "foreground_color" => {
            let val = single_css_arg(args, "color")?;
            style.css_declarations.insert("color".into(), val);
            Ok(())
        }
        "padding" => {
            let css = format_box_edges(args)?;
            style.css_declarations.insert("padding".into(), css);
            Ok(())
        }
        "margin" => {
            let (t, r, b, l) = parse_four_edges_i32(args)?;
            style.margin_top = Some(t);
            style.margin_end = Some(r);
            style.margin_bottom = Some(b);
            style.margin_start = Some(l);
            Ok(())
        }
        "spacing" => {
            let px = single_non_neg_i32(args)?;
            style.spacing = Some(px);
            Ok(())
        }
        "border_radius" => {
            let px = single_non_neg_px(args)?;
            style.css_declarations.insert("border-radius".into(), px);
            Ok(())
        }
        "border" => {
            if args.len() == 1 {
                let raw = single_css_arg(args, "border shorthand")?;
                style.css_declarations.insert("border".into(), raw);
                Ok(())
            } else if args.len() == 2 {
                let w = arg_to_px(&args[0])?;
                let color = args[1]
                    .to_css_value()
                    .ok_or_else(|| BuiltinModError::InvalidArgs("invalid border color".into()))?;
                style.css_declarations.insert("border".into(), format!("{w} solid {color}"));
                Ok(())
            } else if args.len() == 3 {
                let w = arg_to_px(&args[0])?;
                let kind = args[1]
                    .as_str()
                    .ok_or_else(|| BuiltinModError::InvalidArgs("invalid border style".into()))?;
                let color = args[2]
                    .to_css_value()
                    .ok_or_else(|| BuiltinModError::InvalidArgs("invalid border color".into()))?;
                style.css_declarations.insert("border".into(), format!("{w} {kind} {color}"));
                Ok(())
            } else {
                Err(BuiltinModError::InvalidArgs("expected 1..=3 border arguments".into()))
            }
        }
        "shadow" => {
            if args.len() == 1 {
                let s = single_css_arg(args, "box-shadow value")?;
                style.css_declarations.insert("box-shadow".into(), s);
                Ok(())
            } else if args.len() >= 3 {
                let x = arg_to_px(&args[0])?;
                let y = arg_to_px(&args[1])?;
                let blur = arg_to_px(&args[2])?;
                let color = args
                    .get(3)
                    .and_then(ModifierArg::to_css_value)
                    .unwrap_or_else(|| "rgba(0, 0, 0, 0.25)".into());
                style
                    .css_declarations
                    .insert("box-shadow".into(), format!("{x} {y} {blur} {color}"));
                Ok(())
            } else {
                Err(BuiltinModError::InvalidArgs("expected shadow(css) or shadow(x, y, blur[, color])".into()))
            }
        }
        "font_size" => {
            let px = single_non_neg_px(args)?;
            style.css_declarations.insert("font-size".into(), px);
            Ok(())
        }
        "font_weight" => {
            let w = single_css_arg(args, "font weight")?;
            style.css_declarations.insert("font-weight".into(), w);
            Ok(())
        }
        "font_family" => {
            let fam = single_css_arg(args, "font family")?;
            style.css_declarations.insert("font-family".into(), fam);
            Ok(())
        }
        "font_style" => {
            let st = single_css_arg(args, "font style")?;
            style.css_declarations.insert("font-style".into(), st);
            Ok(())
        }
        "line_height" => {
            let lh = single_css_arg(args, "line height")?;
            style.css_declarations.insert("line-height".into(), lh);
            Ok(())
        }
        "letter_spacing" => {
            let ls = single_non_neg_px(args)?;
            style.css_declarations.insert("letter-spacing".into(), ls);
            Ok(())
        }
        "text_align" => {
            let align = single_str_arg(args)?;
            let parsed = GtkTextAlign::parse(align)
                .ok_or_else(|| BuiltinModError::InvalidArgs(format!("unknown text_align '{align}'")))?;
            style.text_align = Some(parsed);
            Ok(())
        }
        "text_decoration" => {
            let dec = single_css_arg(args, "text decoration")?;
            style.css_declarations.insert("text-decoration".into(), dec);
            Ok(())
        }
        "bold" => {
            let on = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            style
                .css_declarations
                .insert("font-weight".into(), if on { "700".into() } else { "400".into() });
            Ok(())
        }
        "italic" => {
            let on = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            style
                .css_declarations
                .insert("font-style".into(), if on { "italic".into() } else { "normal".into() });
            Ok(())
        }
        "underline" => {
            let on = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            style.css_declarations.insert(
                "text-decoration".into(),
                if on { "underline".into() } else { "none".into() },
            );
            Ok(())
        }
        "width" => {
            let px = single_non_neg_i32(args)?;
            style.width_request = Some(px);
            Ok(())
        }
        "height" => {
            let px = single_non_neg_i32(args)?;
            style.height_request = Some(px);
            Ok(())
        }
        "min_width" => {
            let px = single_non_neg_px(args)?;
            style.css_declarations.insert("min-width".into(), px);
            Ok(())
        }
        "min_height" => {
            let px = single_non_neg_px(args)?;
            style.css_declarations.insert("min-height".into(), px);
            Ok(())
        }
        "max_width" => {
            let px = single_non_neg_i32(args)?;
            style.max_width = Some(px);
            Ok(())
        }
        "max_height" => {
            let px = single_non_neg_i32(args)?;
            style.max_height = Some(px);
            Ok(())
        }
        "hexpand" => {
            let b = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            style.hexpand = Some(b);
            Ok(())
        }
        "vexpand" => {
            let b = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            style.vexpand = Some(b);
            Ok(())
        }
        "halign" => {
            let raw = single_str_arg(args)?;
            let tok = GtkAlignToken::parse(raw)
                .ok_or_else(|| BuiltinModError::InvalidArgs(format!("unknown alignment '{raw}'")))?;
            style.halign = Some(tok);
            Ok(())
        }
        "valign" => {
            let raw = single_str_arg(args)?;
            let tok = GtkAlignToken::parse(raw)
                .ok_or_else(|| BuiltinModError::InvalidArgs(format!("unknown alignment '{raw}'")))?;
            style.valign = Some(tok);
            Ok(())
        }
        "opacity" => {
            let n = single_finite_f64(args)?;
            if !(0.0..=1.0).contains(&n) {
                return Err(BuiltinModError::InvalidArgs("opacity must be in 0.0..=1.0".into()));
            }
            style.opacity = Some(n);
            Ok(())
        }
        "tooltip" => {
            let s = single_str_arg(args)?;
            style.tooltip = Some(s.to_owned());
            Ok(())
        }
        "sensitive" => {
            let b = single_bool_arg(args)?;
            style.sensitive = Some(b);
            Ok(())
        }
        "visible" => {
            let b = single_bool_arg(args)?;
            style.visible = Some(b);
            Ok(())
        }
        "cursor" => {
            let s = single_str_arg(args)?;
            style.cursor = Some(s.to_owned());
            Ok(())
        }
        "transition" => {
            let t = single_css_arg(args, "transition")?;
            style.css_declarations.insert("transition".into(), t);
            Ok(())
        }
        "scale" => {
            let n = single_finite_f64(args)?;
            style.transform_scale = Some(n);
            Ok(())
        }
        "rotate" => {
            let deg = single_finite_f64(args)?;
            style.transform_rotate_deg = Some(deg);
            Ok(())
        }
        "fill" => {
            let color = single_css_arg(args, "fill color")?;
            style.shape_fill = Some(color);
            Ok(())
        }
        "stroke" => {
            let color = args
                .first()
                .and_then(ModifierArg::to_css_value)
                .ok_or_else(|| BuiltinModError::InvalidArgs("expected stroke color".into()))?;
            let width = args.get(1).and_then(ModifierArg::as_number).unwrap_or(1.0);
            if !width.is_finite() || width < 0.0 {
                return Err(BuiltinModError::InvalidArgs("stroke width must be non-negative".into()));
            }
            style.shape_stroke = Some((color, width));
            Ok(())
        }
        "resizable" => {
            style.image_resizable = args.first().and_then(ModifierArg::as_bool).unwrap_or(true);
            Ok(())
        }
        "aspect_ratio" => {
            let mode = single_str_arg(args)?;
            style.image_aspect_ratio = Some(mode.to_owned());
            Ok(())
        }
        "on_click" => {
            let ev = args.first().and_then(ModifierArg::as_str).unwrap_or("click");
            style.on_click_event = Some(ev.to_owned());
            Ok(())
        }
        "on_hover" => {
            let ev = args.first().and_then(ModifierArg::as_str).unwrap_or("hover");
            style.on_hover_event = Some(ev.to_owned());
            Ok(())
        }
        "sheet" | "full_screen_cover" => {
            let mut binding = None;
            let mut slot = None;
            for arg in args {
                match arg {
                    ModifierArg::Binding(b) => binding = Some(b.clone()),
                    ModifierArg::Slot(s) => slot = Some(s.clone()),
                    ModifierArg::Named(_, inner) => match inner.as_ref() {
                        ModifierArg::Binding(b) => binding = Some(b.clone()),
                        ModifierArg::Slot(s) => slot = Some(s.clone()),
                        _ => {}
                    },
                    _ => {}
                }
            }
            if let Some(b) = binding {
                style.bindings.insert(call.name.clone(), (b, slot));
                Ok(())
            } else {
                Err(BuiltinModError::InvalidArgs("expected $binding argument".into()))
            }
        }
        _ => Err(BuiltinModError::Unknown),
    }
}

fn resolve_native_attr_arg(
    arg: &mut ModifierArg,
    attributes: &BTreeMap<String, String>,
    node_id: FyreNodeId,
    diags: &mut Vec<FyreDiagnostic>,
) {
    if let ModifierArg::Named(_, inner) = arg {
        resolve_native_attr_arg(inner, attributes, node_id, diags);
        return;
    }
    if let ModifierArg::Call(name, sub_args) = arg {
        if name == "attr" {
            let Some(attr_name) = sub_args.first().and_then(ModifierArg::as_str) else {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::MOD_INVALID_ARG,
                        "attr() requires an attribute name argument.",
                    )
                    .with_node(node_id),
                );
                return;
            };
            if let Some(val) = attributes.get(attr_name) {
                if let Ok(num) = val.trim().parse::<f64>()
                    && num.is_finite()
                {
                    *arg = ModifierArg::Number(num);
                } else {
                    *arg = ModifierArg::String(val.clone());
                }
            } else if let Some(fallback) = sub_args.get(1) {
                *arg = fallback.clone();
            } else {
                *arg = ModifierArg::String(String::new());
            }
        } else {
            for sub in sub_args {
                resolve_native_attr_arg(sub, attributes, node_id, diags);
            }
        }
    }
}

fn single_css_arg(args: &[ModifierArg], what: &str) -> Result<String, BuiltinModError> {
    if args.len() != 1 {
        return Err(BuiltinModError::InvalidArgs(format!("expected 1 {what} argument")));
    }
    args[0]
        .to_css_value()
        .ok_or_else(|| BuiltinModError::InvalidArgs(format!("invalid {what} value")))
}

fn single_str_arg(args: &[ModifierArg]) -> Result<&str, BuiltinModError> {
    if args.len() != 1 {
        return Err(BuiltinModError::InvalidArgs("expected 1 string argument".into()));
    }
    args[0]
        .as_str()
        .ok_or_else(|| BuiltinModError::InvalidArgs("expected string or identifier".into()))
}

fn single_bool_arg(args: &[ModifierArg]) -> Result<bool, BuiltinModError> {
    if args.len() != 1 {
        return Err(BuiltinModError::InvalidArgs("expected 1 boolean argument".into()));
    }
    args[0]
        .as_bool()
        .ok_or_else(|| BuiltinModError::InvalidArgs("expected boolean".into()))
}

fn single_finite_f64(args: &[ModifierArg]) -> Result<f64, BuiltinModError> {
    if args.len() != 1 {
        return Err(BuiltinModError::InvalidArgs("expected 1 numeric argument".into()));
    }
    args[0]
        .as_number()
        .filter(|n| n.is_finite())
        .ok_or_else(|| BuiltinModError::InvalidArgs("expected finite number".into()))
}

fn single_non_neg_i32(args: &[ModifierArg]) -> Result<i32, BuiltinModError> {
    let n = single_finite_f64(args)?;
    if n < 0.0 || n > f64::from(i32::MAX) {
        return Err(BuiltinModError::InvalidArgs("expected non-negative extent".into()));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(n.round() as i32)
}

fn arg_to_px(arg: &ModifierArg) -> Result<String, BuiltinModError> {
    match arg {
        ModifierArg::Number(n) if n.is_finite() && *n >= 0.0 => {
            Ok(format!("{}px", format_css_num(*n)))
        }
        ModifierArg::Dimension(n, unit) if n.is_finite() && *n >= 0.0 => {
            Ok(format!("{}{unit}", format_css_num(*n)))
        }
        ModifierArg::Named(_, inner) => arg_to_px(inner),
        _ => Err(BuiltinModError::InvalidArgs("expected non-negative length".into())),
    }
}

fn single_non_neg_px(args: &[ModifierArg]) -> Result<String, BuiltinModError> {
    if args.len() != 1 {
        return Err(BuiltinModError::InvalidArgs("expected 1 length argument".into()));
    }
    arg_to_px(&args[0])
}

fn format_box_edges(args: &[ModifierArg]) -> Result<String, BuiltinModError> {
    if args.is_empty() || args.len() > 4 {
        return Err(BuiltinModError::InvalidArgs("expected 1..=4 padding arguments".into()));
    }
    let parts: Result<Vec<String>, _> = args.iter().map(arg_to_px).collect();
    Ok(parts?.join(" "))
}

fn parse_four_edges_i32(args: &[ModifierArg]) -> Result<(i32, i32, i32, i32), BuiltinModError> {
    let nums: Result<Vec<i32>, _> = args
        .iter()
        .map(|a| {
            let n = a
                .as_number()
                .ok_or_else(|| BuiltinModError::InvalidArgs("expected numeric margin".into()))?;
            if n < 0.0 || n > f64::from(i32::MAX) {
                return Err(BuiltinModError::InvalidArgs("margin must be non-negative".into()));
            }
            #[allow(clippy::cast_possible_truncation)]
            Ok(n.round() as i32)
        })
        .collect();
    let vals = nums?;
    match vals.as_slice() {
        [a] => Ok((*a, *a, *a, *a)),
        [v, h] => Ok((*v, *h, *v, *h)),
        [t, h, b] => Ok((*t, *h, *b, *h)),
        [t, r, b, l] => Ok((*t, *r, *b, *l)),
        _ => Err(BuiltinModError::InvalidArgs("expected 1..=4 margin arguments".into())),
    }
}

fn format_css_num(n: f64) -> String {
    if (n - n.round()).abs() < 1e-9 {
        #[allow(clippy::cast_possible_truncation)]
        let i = n.round() as i64;
        i.to_string()
    } else {
        format!("{n:.3}").trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

// ============================================================================
// Zero-Dependency Lexer & Recursive-Bounded Parser
// ============================================================================

fn split_top_level_statements(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth += 1,
            b')' => depth = depth.saturating_sub(1),
            b';' | b'\n' if depth == 0 => {
                let seg = input[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Parses a single modifier chain string directly without touching the LRU cache.
#[must_use]
pub fn parse_modifier_chain_uncached(input: &str) -> ParsedModifierChain {
    if input.len() > MAX_STYLE_BYTES {
        return ParsedModifierChain {
            calls: Vec::new(),
            issues: vec![FyreDiagnostic::warning(
                diag_codes::MOD_LIMIT_EXCEEDED,
                format!("Style input exceeds 32 KiB cap ({} bytes).", input.len()),
            )],
            bypassed_cache: true,
        };
    }

    let mut parser = ModParser {
        src: input,
        bytes: input.as_bytes(),
        pos: 0,
        ast_nodes: 0,
        issues: Vec::new(),
    };
    let calls = parser.parse_chain();
    ParsedModifierChain { calls, issues: parser.issues, bypassed_cache: false }
}

struct ModParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    ast_nodes: usize,
    issues: Vec<FyreDiagnostic>,
}

impl<'a> ModParser<'a> {
    fn push_issue(&mut self, msg: impl Into<String>) {
        if self.issues.len() < MAX_PARSE_ISSUES {
            self.issues.push(FyreDiagnostic::warning(diag_codes::MOD_LIMIT_EXCEEDED, msg));
        }
    }

    fn count_ast(&mut self) -> bool {
        self.ast_nodes += 1;
        if self.ast_nodes > MAX_AST_NODES {
            self.push_issue(format!("Modifier AST node budget ({MAX_AST_NODES}) exceeded."));
            false
        } else {
            true
        }
    }

    fn skip_ws_and_seps(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n' | b';')
        {
            self.pos += 1;
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_chain(&mut self) -> Vec<ModifierCall> {
        let mut calls = Vec::new();
        loop {
            self.skip_ws_and_seps();
            if self.pos >= self.bytes.len() {
                break;
            }
            if calls.len() >= MAX_MODIFIERS_PER_STYLE {
                self.push_issue(format!(
                    "Modifier call count cap ({MAX_MODIFIERS_PER_STYLE}) exceeded."
                ));
                break;
            }
            if self.peek() == Some(b'.') {
                self.pos += 1;
                self.skip_ws();
            }
            if self.peek() == Some(b'{') {
                self.push_issue("Disallowed trailing closure '{ ... }' in modifier expression.");
                break;
            }
            let Some(ident) = self.read_ident() else {
                self.push_issue(format!("Unexpected token at byte {} in modifier chain.", self.pos));
                self.pos += 1;
                continue;
            };
            if DISALLOWED_HOST_KEYWORDS.contains(&ident.as_str()) {
                self.push_issue(format!(
                    "Disallowed host-language construct '{ident}' in modifier expression."
                ));
                break;
            }
            if !self.count_ast() {
                break;
            }
            self.skip_ws();
            let mut args = Vec::new();
            if self.peek() == Some(b'(') {
                self.pos += 1;
                if !self.parse_arg_list(&mut args, 1) {
                    break;
                }
            }
            self.skip_ws();
            if self.peek() == Some(b'{') {
                self.push_issue("Disallowed trailing closure '{ ... }' after modifier call.");
                break;
            }
            calls.push(ModifierCall { name: ident, args });
        }
        calls
    }

    fn parse_arg_list(&mut self, out: &mut Vec<ModifierArg>, depth: usize) -> bool {
        if depth > MAX_EXPR_DEPTH {
            self.push_issue(format!("Modifier nesting depth cap ({MAX_EXPR_DEPTH}) exceeded."));
            return false;
        }
        loop {
            self.skip_ws();
            match self.peek() {
                None => {
                    self.push_issue("Unterminated '(' in modifier argument list.");
                    return false;
                }
                Some(b')') => {
                    self.pos += 1;
                    return true;
                }
                _ => {}
            }
            let Some(arg) = self.parse_arg(depth) else {
                return false;
            };
            out.push(arg);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b')') => {
                    self.pos += 1;
                    return true;
                }
                _ => {
                    self.push_issue(format!("Expected ',' or ')' at byte {}.", self.pos));
                    return false;
                }
            }
        }
    }

    fn parse_arg(&mut self, depth: usize) -> Option<ModifierArg> {
        if depth > MAX_EXPR_DEPTH {
            self.push_issue(format!("Modifier nesting depth cap ({MAX_EXPR_DEPTH}) exceeded."));
            return None;
        }
        if !self.count_ast() {
            return None;
        }
        self.skip_ws();
        let b = self.peek()?;
        match b {
            b'"' | b'\'' => self.parse_quoted_string().map(ModifierArg::String),
            b'#' => self.parse_hex_color().map(ModifierArg::Color),
            b'$' => {
                self.pos += 1;
                let ident = self.read_ident()?;
                Some(ModifierArg::Binding(ident))
            }
            b':' => {
                self.pos += 1;
                let ident = self.read_ident()?;
                Some(ModifierArg::Slot(ident))
            }
            b'-' | b'+' | b'0'..=b'9' => self.parse_number_or_dimension(),
            b'.' => {
                self.pos += 1;
                let ident = self.read_ident()?;
                Some(ModifierArg::Ident(format!(".{ident}")))
            }
            b'{' => {
                self.push_issue("Disallowed '{' block inside modifier arguments.");
                None
            }
            b'(' => {
                self.pos += 1;
                let inner = self.parse_arg(depth + 1)?;
                self.skip_ws();
                if self.peek() == Some(b')') {
                    self.pos += 1;
                    Some(inner)
                } else {
                    self.push_issue("Missing closing ')' in nested expression.");
                    None
                }
            }
            _ => {
                let ident = self.read_ident()?;
                if DISALLOWED_HOST_KEYWORDS.contains(&ident.as_str()) {
                    self.push_issue(format!("Disallowed host keyword '{ident}' in modifier argument."));
                    return None;
                }
                self.skip_ws();
                if self.peek() == Some(b':') {
                    self.pos += 1;
                    let val = self.parse_arg(depth + 1)?;
                    return Some(ModifierArg::Named(ident, Box::new(val)));
                }
                if self.peek() == Some(b'(') {
                    self.pos += 1;
                    let mut nested = Vec::new();
                    if !self.parse_arg_list(&mut nested, depth + 1) {
                        return None;
                    }
                    return Some(ModifierArg::Call(ident, nested));
                }
                match ident.as_str() {
                    "true" => Some(ModifierArg::Bool(true)),
                    "false" => Some(ModifierArg::Bool(false)),
                    _ => Some(ModifierArg::Ident(ident)),
                }
            }
        }
    }

    fn parse_quoted_string(&mut self) -> Option<String> {
        let q = self.peek()?;
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'\\' && self.pos + 1 < self.bytes.len() {
                self.pos += 1;
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'n' => out.push('\n'),
                    b't' => out.push('\t'),
                    b'r' => out.push('\r'),
                    other => out.push(other as char),
                }
                continue;
            }
            if b == q {
                self.pos += 1;
                return Some(out);
            }
            let ch = self.src[self.pos..].chars().next()?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        self.push_issue("Unterminated quoted string in modifier expression.");
        None
    }

    fn parse_hex_color(&mut self) -> Option<String> {
        let start = self.pos;
        self.pos += 1; // '#'
        while self.peek().is_some_and(|b| b.is_ascii_hexdigit()) {
            self.pos += 1;
        }
        let hex = &self.src[start..self.pos];
        let digits = hex.len() - 1;
        if matches!(digits, 3 | 4 | 6 | 8) {
            Some(hex.to_owned())
        } else {
            self.push_issue(format!("Invalid hex color literal '{hex}'."));
            None
        }
    }

    fn parse_number_or_dimension(&mut self) -> Option<ModifierArg> {
        let start = self.pos;
        if matches!(self.peek(), Some(b'-' | b'+')) {
            self.pos += 1;
        }
        let mut has_digits = false;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            has_digits = true;
            self.pos += 1;
        }
        if self.peek() == Some(b'.')
            && self.bytes.get(self.pos + 1).is_some_and(|b| b.is_ascii_digit())
        {
            self.pos += 1;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                has_digits = true;
                self.pos += 1;
            }
        }
        if !has_digits {
            self.push_issue(format!("Expected numeric literal at byte {start}."));
            return None;
        }
        let num_str = &self.src[start..self.pos];
        let Ok(num) = num_str.parse::<f64>() else {
            self.push_issue(format!("Invalid number literal '{num_str}'."));
            return None;
        };
        let unit_start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_alphabetic() || b == b'%') {
            self.pos += 1;
        }
        let unit = &self.src[unit_start..self.pos];
        if unit.is_empty() {
            Some(ModifierArg::Number(num))
        } else {
            Some(ModifierArg::Dimension(num, unit.to_owned()))
        }
    }

    fn read_ident(&mut self) -> Option<String> {
        let start = self.pos;
        let first = self.peek()?;
        if !(first.is_ascii_alphabetic() || first == b'_' || first == b'-') {
            return None;
        }
        self.pos += 1;
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            self.pos += 1;
        }
        Some(self.src[start..self.pos].to_owned())
    }
}
