//! Core Fyre bridge data types for VML 2.0 (`text/gtk+vml`) and VSS 1.0 (`text/gtk+vss`).
//!
//! Includes all 13 `RenderOp`s, all 8 `ControlState` schemas, all 8 `InputEvent`s,
//! all 7 Host Event types, all 22 normative `FYRE-*` diagnostic codes + 1,024-key dedup ring,
//! `DialectManifest`, `DevToolsOptions`/`DevToolsInfo`, `FyreCapability` protocol + registry,
//! and the 4-tier `<head>` lifecycle template store with SHA-256 per-origin disk caching.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::JsonValue;
use crate::profile::FyreColorScheme;
use crate::sha256::sha256_hex;
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE, VSS_MEDIA_TYPE};

/// Maximum UTF-8 JSON bytes persisted per origin for Tier 2 lifecycle templates (128 KiB).
pub const MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN: usize = 128 * 1024;
/// Maximum number of origins retained in the Tier 2 lifecycle LRU cache.
pub const MAX_LIFECYCLE_CACHED_ORIGINS: usize = 32;
/// On-disk JSON schema version for Tier 2 lifecycle caches.
pub const LIFECYCLE_CACHE_SCHEMA_VERSION: u32 = 1;
/// Maximum deduplicated diagnostic keys retained in [`FyreDiagnosticLog`].
pub const MAX_DIAGNOSTIC_DEDUPE_KEYS: usize = 1024;

/// All 22 normative Fyre diagnostic code constants (`SPEC.md` §11.1).
pub mod diag_codes {
    pub const TAG_UNKNOWN: &str = "FYRE-TAG-001";
    pub const TAG_CASING: &str = "FYRE-TAG-002";
    pub const TAG_SLOT_OR_RESERVED: &str = "FYRE-TAG-003";
    pub const MOD_UNKNOWN: &str = "FYRE-MOD-001";
    pub const MOD_INVALID_ARG: &str = "FYRE-MOD-002";
    pub const MOD_CONTEXT_MISMATCH: &str = "FYRE-MOD-003";
    pub const MOD_LIMIT_EXCEEDED: &str = "FYRE-MOD-004";
    pub const ATTR_SANITIZED: &str = "FYRE-ATTR-001";
    pub const VIEW_FAULT: &str = "FYRE-VIEW-001";
    pub const VIEW_CONSTRAINT: &str = "FYRE-VIEW-002";
    pub const EVT_INVALID_JSON: &str = "FYRE-EVT-001";
    pub const EVT_SUPPRESSED: &str = "FYRE-EVT-002";
    pub const BRIDGE_PROTOCOL: &str = "FYRE-BRIDGE-001";
    pub const ENV_MISSING: &str = "FYRE-ENV-001";
    pub const NAV_MOUNT_TIMEOUT: &str = "FYRE-NAV-001";
    pub const NAV_POP_STALE: &str = "FYRE-NAV-002";
    pub const NAV_ERROR: &str = "FYRE-NAV-003";
    pub const LIFECYCLE_CACHE: &str = "FYRE-LIFECYCLE-001";
    pub const FONT_LOAD: &str = "FYRE-FONT-001";
    pub const FONT_WOFF_UNSUPPORTED: &str = "FYRE-FONT-002";
    pub const CONSOLE_MESSAGE: &str = "FYRE-CONSOLE-001";
    pub const DEVTOOLS_ERROR: &str = "FYRE-DEVTOOLS-001";

    /// Complete catalog of all 22 normative `FYRE-*` diagnostic codes.
    pub const ALL_22_CODES: [&str; 22] = [
        TAG_UNKNOWN,
        TAG_CASING,
        TAG_SLOT_OR_RESERVED,
        MOD_UNKNOWN,
        MOD_INVALID_ARG,
        MOD_CONTEXT_MISMATCH,
        MOD_LIMIT_EXCEEDED,
        ATTR_SANITIZED,
        VIEW_FAULT,
        VIEW_CONSTRAINT,
        EVT_INVALID_JSON,
        EVT_SUPPRESSED,
        BRIDGE_PROTOCOL,
        ENV_MISSING,
        NAV_MOUNT_TIMEOUT,
        NAV_POP_STALE,
        NAV_ERROR,
        LIFECYCLE_CACHE,
        FONT_LOAD,
        FONT_WOFF_UNSUPPORTED,
        CONSOLE_MESSAGE,
        DEVTOOLS_ERROR,
    ];
}

/// Unique identifier for a DOM/VML node within a tab's document tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FyreNodeId(pub u64);

impl fmt::Display for FyreNodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "node#{}", self.0)
    }
}

/// Unique identifier for a tab managed by a Fyre host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FyreTabId(pub u64);

impl fmt::Display for FyreTabId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "tab#{}", self.0)
    }
}

/// Structural kind of a node in a [`FyreSubtreeNode`] tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreNodeKind {
    Element,
    Text,
    Fragment,
}

/// Bitmask of interactive and pseudo-class states currently active on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FyreInteractionStates(u32);

impl FyreInteractionStates {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    pub const DISABLED: Self = Self(1 << 4);
    pub const CHECKED: Self = Self(1 << 5);

    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits & 0x3F)
    }

    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub fn insert(&mut self, flag: Self) {
        self.0 |= flag.0;
    }

    pub fn remove(&mut self, flag: Self) {
        self.0 &= !flag.0;
    }

    pub fn set(&mut self, flag: Self, enabled: bool) {
        if enabled {
            self.insert(flag);
        } else {
            self.remove(flag);
        }
    }
}

/// All 8 normative `ControlState` schemas (`SPEC.md` §4.2, tags `0..=7`).
#[derive(Debug, Clone, PartialEq)]
pub enum FyreControlState {
    /// Tag `0`: Non-input control state.
    None,
    /// Tag `1`: Text value with optional selection range (`selection_start`, `selection_end`).
    Text {
        value: String,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    },
    /// Tag `2`: Boolean checked / toggled state.
    Checked(bool),
    /// Tag `3`: Selected item identifier list (`Picker`, `List`, `TabView`).
    Selection(Vec<String>),
    /// Tag `4`: Numeric range value (`Slider`, `Stepper`, `Gauge`).
    Numeric {
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    },
    /// Tag `5`: ISO-8601 date value (`DatePicker`).
    Date(String),
    /// Tag `6`: List of ISO-8601 dates (`MultiDatePicker`).
    MultiDate(Vec<String>),
    /// Tag `7`: CSS color value (`ColorPicker`).
    Color(String),
}

impl FyreControlState {
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text { value: value.into(), selection_start: None, selection_end: None }
    }

    #[must_use]
    pub fn text_with_selection(
        value: impl Into<String>,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    ) -> Self {
        Self::Text { value: value.into(), selection_start, selection_end }
    }

    #[must_use]
    pub const fn numeric(value: f64) -> Self {
        Self::Numeric { value, min: None, max: None, step: None }
    }

    #[must_use]
    pub const fn numeric_with_bounds(
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    ) -> Self {
        Self::Numeric { value, min, max, step }
    }

    #[must_use]
    pub fn single_selection(value: impl Into<String>) -> Self {
        let s = value.into();
        if s.is_empty() {
            Self::Selection(Vec::new())
        } else {
            Self::Selection(vec![s])
        }
    }

    #[must_use]
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { value, .. } => Some(value.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_checked(&self) -> Option<bool> {
        match self {
            Self::Checked(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_numeric(&self) -> Option<f64> {
        match self {
            Self::Numeric { value, .. } => Some(*value),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_selection(&self) -> Option<&[String]> {
        match self {
            Self::Selection(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_first_selection(&self) -> Option<&str> {
        match self {
            Self::Selection(items) => items.first().map(String::as_str),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_date(&self) -> Option<&str> {
        match self {
            Self::Date(s) => Some(s.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_color(&self) -> Option<&str> {
        match self {
            Self::Color(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

/// Immutable snapshot of a VML node and its descendant subtree.
///
/// Implements iterative [`Drop`], [`Clone`], and [`PartialEq`] so 2,000+ depth trees
/// never overflow the thread stack in debug or release builds (`SPEC.md` §4.4).
#[derive(Debug)]
pub struct FyreSubtreeNode {
    pub id: FyreNodeId,
    pub kind: FyreNodeKind,
    pub tag: String,
    pub text: String,
    pub attributes: BTreeMap<String, String>,
    pub children: Vec<FyreSubtreeNode>,
    pub inline_style: Option<String>,
    pub resolved_styles: Vec<String>,
    pub control_state: Option<FyreControlState>,
    pub interaction_states: FyreInteractionStates,
}

impl FyreSubtreeNode {
    #[must_use]
    pub fn element(id: FyreNodeId, tag: impl Into<String>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Element,
            tag: tag.into(),
            text: String::new(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    #[must_use]
    pub fn text(id: FyreNodeId, text: impl Into<String>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Text,
            tag: String::new(),
            text: text.into(),
            attributes: BTreeMap::new(),
            children: Vec::new(),
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    #[must_use]
    pub fn fragment(id: FyreNodeId, children: Vec<FyreSubtreeNode>) -> Self {
        Self {
            id,
            kind: FyreNodeKind::Fragment,
            tag: String::new(),
            text: String::new(),
            attributes: BTreeMap::new(),
            children,
            inline_style: None,
            resolved_styles: Vec::new(),
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
        }
    }

    #[must_use]
    pub fn with_attr(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let key = name.into();
        let val = value.into();
        if key == "style" {
            self.inline_style = Some(val.clone());
        }
        self.attributes.insert(key, val);
        self
    }

    #[must_use]
    pub fn with_children(mut self, children: Vec<FyreSubtreeNode>) -> Self {
        self.children = children;
        self
    }

    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    #[must_use]
    pub fn id_attr(&self) -> Option<&str> {
        self.attr("id")
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").into_iter().flat_map(str::split_whitespace)
    }

    #[must_use]
    pub fn has_class(&self, class_name: &str) -> bool {
        self.classes().any(|c| c == class_name)
    }

    /// Collects concatenated descendant text content iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn text_content(&self) -> String {
        let mut out = String::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.kind == FyreNodeKind::Text {
                out.push_str(&node.text);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        out
    }

    /// Finds a node in this subtree by [`FyreNodeId`] iteratively.
    #[must_use]
    pub fn find_by_id(&self, id: FyreNodeId) -> Option<&Self> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id == id {
                return Some(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    /// Finds the first element node in this subtree whose XML `id` attribute equals `attr_id`.
    #[must_use]
    pub fn find_by_attr_id(&self, attr_id: &str) -> Option<&Self> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.kind == FyreNodeKind::Element && node.id_attr() == Some(attr_id) {
                return Some(node);
            }
            for child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    /// Counts all nodes in this subtree iteratively.
    #[must_use]
    pub fn node_count(&self) -> usize {
        let mut count = 0usize;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            count += 1;
            for child in &node.children {
                stack.push(child);
            }
        }
        count
    }

    /// Checks iteratively that every `FyreNodeId` within this subtree is non-zero and unique.
    /// Returns the first duplicate (or zero) ID if invalid.
    #[must_use]
    pub fn find_duplicate_or_zero_id(&self) -> Option<FyreNodeId> {
        let mut seen = HashSet::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id.0 == 0 || !seen.insert(node.id) {
                return Some(node.id);
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        None
    }

    /// Clones this subtree iteratively while reassigning fresh sequential IDs from `next_id`.
    #[must_use]
    pub fn clone_with_fresh_ids(&self, next_id: &mut u64) -> Self {
        enum Task<'a> {
            Visit(&'a FyreSubtreeNode),
            Build(&'a FyreSubtreeNode, u64, usize),
        }
        let mut stack = vec![Task::Visit(self)];
        let mut built: Vec<Self> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(node) => {
                    let assigned = *next_id;
                    *next_id = next_id.saturating_add(1);
                    stack.push(Task::Build(node, assigned, node.children.len()));
                    for child in node.children.iter().rev() {
                        stack.push(Task::Visit(child));
                    }
                }
                Task::Build(node, assigned, count) => {
                    let children = built.split_off(built.len() - count);
                    built.push(Self {
                        id: FyreNodeId(assigned),
                        kind: node.kind,
                        tag: node.tag.clone(),
                        text: node.text.clone(),
                        attributes: node.attributes.clone(),
                        children,
                        inline_style: node.inline_style.clone(),
                        resolved_styles: node.resolved_styles.clone(),
                        control_state: node.control_state.clone(),
                        interaction_states: node.interaction_states,
                    });
                }
            }
        }
        built.pop().expect("root always yields one node")
    }

    /// Iterative JSON serialization safe to 2,000+ nesting depth.
    #[must_use]
    pub fn to_json_value(&self) -> JsonValue {
        enum Task<'a> {
            Visit(&'a FyreSubtreeNode),
            Build(&'a FyreSubtreeNode, usize),
        }
        let mut stack = vec![Task::Visit(self)];
        let mut built: Vec<JsonValue> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(node) => {
                    stack.push(Task::Build(node, node.children.len()));
                    for child in node.children.iter().rev() {
                        stack.push(Task::Visit(child));
                    }
                }
                Task::Build(node, count) => {
                    let kids = built.split_off(built.len() - count);
                    let mut map = BTreeMap::new();
                    #[allow(clippy::cast_precision_loss)]
                    map.insert("id".to_owned(), JsonValue::Number(node.id.0 as f64));
                    let kind_str = match node.kind {
                        FyreNodeKind::Element => "element",
                        FyreNodeKind::Text => "text",
                        FyreNodeKind::Fragment => "fragment",
                    };
                    map.insert("kind".to_owned(), JsonValue::String(kind_str.to_owned()));
                    if !node.tag.is_empty() {
                        map.insert("tag".to_owned(), JsonValue::String(node.tag.clone()));
                    }
                    if !node.text.is_empty() {
                        map.insert("text".to_owned(), JsonValue::String(node.text.clone()));
                    }
                    if !node.attributes.is_empty() {
                        let attrs: BTreeMap<String, JsonValue> = node
                            .attributes
                            .iter()
                            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                            .collect();
                        map.insert("attributes".to_owned(), JsonValue::Object(attrs));
                    }
                    if !node.resolved_styles.is_empty() {
                        let styles =
                            node.resolved_styles.iter().cloned().map(JsonValue::String).collect();
                        map.insert("resolvedStyles".to_owned(), JsonValue::Array(styles));
                    }
                    if !kids.is_empty() {
                        map.insert("children".to_owned(), JsonValue::Array(kids));
                    }
                    built.push(JsonValue::Object(map));
                }
            }
        }
        built.pop().unwrap_or(JsonValue::Null)
    }

    pub(crate) fn from_json_value(val: &JsonValue) -> Option<Self> {
        enum Task<'a> {
            Visit(&'a JsonValue),
            Build(&'a BTreeMap<String, JsonValue>, usize),
        }
        let mut stack = vec![Task::Visit(val)];
        let mut built: Vec<Self> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(v) => {
                    let obj = v.as_object()?;
                    let child_vals: Vec<&JsonValue> = obj
                        .get("children")
                        .and_then(JsonValue::as_array)
                        .map(|arr| arr.iter().filter(|c| c.as_object().is_some()).collect())
                        .unwrap_or_default();
                    stack.push(Task::Build(obj, child_vals.len()));
                    for c in child_vals.into_iter().rev() {
                        stack.push(Task::Visit(c));
                    }
                }
                Task::Build(obj, count) => {
                    let children = built.split_off(built.len() - count);
                    let id = FyreNodeId(obj.get("id").and_then(JsonValue::as_u64).unwrap_or(1));
                    let kind = match obj.get("kind").and_then(JsonValue::as_str).unwrap_or("element")
                    {
                        "text" => FyreNodeKind::Text,
                        "fragment" => FyreNodeKind::Fragment,
                        _ => FyreNodeKind::Element,
                    };
                    let tag = obj.get("tag").and_then(JsonValue::as_str).unwrap_or("").to_owned();
                    let text = obj.get("text").and_then(JsonValue::as_str).unwrap_or("").to_owned();
                    let mut attributes = BTreeMap::new();
                    if let Some(attr_obj) = obj.get("attributes").and_then(JsonValue::as_object) {
                        for (k, v) in attr_obj {
                            if let Some(s) = v.as_str() {
                                attributes.insert(k.clone(), s.to_owned());
                            }
                        }
                    }
                    let inline_style = attributes.get("style").cloned();
                    let resolved_styles = obj
                        .get("resolvedStyles")
                        .and_then(JsonValue::as_array)
                        .map(|arr| {
                            arr.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect()
                        })
                        .unwrap_or_default();
                    let control_state = (kind == FyreNodeKind::Element)
                        .then(|| crate::vml_parser::infer_control_state(&tag, &attributes))
                        .flatten();
                    let interaction_states = if kind == FyreNodeKind::Element {
                        crate::vml_parser::infer_interaction_states(
                            &attributes,
                            control_state.as_ref(),
                        )
                    } else {
                        FyreInteractionStates::NONE
                    };
                    built.push(Self {
                        id,
                        kind,
                        tag,
                        text,
                        attributes,
                        children,
                        inline_style,
                        resolved_styles,
                        control_state,
                        interaction_states,
                    });
                }
            }
        }
        built.pop()
    }
}

impl Drop for FyreSubtreeNode {
    fn drop(&mut self) {
        if self.children.is_empty() {
            return;
        }
        let mut stack = std::mem::take(&mut self.children);
        while let Some(mut node) = stack.pop() {
            stack.append(&mut node.children);
        }
    }
}

impl Clone for FyreSubtreeNode {
    fn clone(&self) -> Self {
        enum Task<'a> {
            Visit(&'a FyreSubtreeNode),
            Build(&'a FyreSubtreeNode, usize),
        }
        let mut stack = vec![Task::Visit(self)];
        let mut built: Vec<Self> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(node) => {
                    stack.push(Task::Build(node, node.children.len()));
                    for child in node.children.iter().rev() {
                        stack.push(Task::Visit(child));
                    }
                }
                Task::Build(node, count) => {
                    let children = built.split_off(built.len() - count);
                    built.push(Self {
                        id: node.id,
                        kind: node.kind,
                        tag: node.tag.clone(),
                        text: node.text.clone(),
                        attributes: node.attributes.clone(),
                        children,
                        inline_style: node.inline_style.clone(),
                        resolved_styles: node.resolved_styles.clone(),
                        control_state: node.control_state.clone(),
                        interaction_states: node.interaction_states,
                    });
                }
            }
        }
        built.pop().expect("root always yields one node")
    }
}

impl PartialEq for FyreSubtreeNode {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            if a.id != b.id
                || a.kind != b.kind
                || a.tag != b.tag
                || a.text != b.text
                || a.attributes != b.attributes
                || a.inline_style != b.inline_style
                || a.resolved_styles != b.resolved_styles
                || a.control_state != b.control_state
                || a.interaction_states != b.interaction_states
                || a.children.len() != b.children.len()
            {
                return false;
            }
            for (ca, cb) in a.children.iter().zip(b.children.iter()) {
                stack.push((ca, cb));
            }
        }
        true
    }
}

/// Alignment anchor for [`RenderOp::ScrollIntoView`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreScrollAnchor {
    #[default]
    Top = 0,
    Center = 1,
    Bottom = 2,
    Leading = 3,
    Trailing = 4,
    Nearest = 5,
}

impl FyreScrollAnchor {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Top),
            1 => Some(Self::Center),
            2 => Some(Self::Bottom),
            3 => Some(Self::Leading),
            4 => Some(Self::Trailing),
            5 => Some(Self::Nearest),
            _ => None,
        }
    }
}

/// All 13 normative `RenderOp` mutations (`SPEC.md` §4.2, tags `0..=12`).
#[derive(Debug, Clone, PartialEq)]
pub enum RenderOp {
    /// Tag `0`: Replace entire document tree with `root`.
    ResetDocument { root: FyreSubtreeNode },
    /// Tag `1`: Insert `node` under `parent_id` immediately after `previous_sibling_id` (or at 0 if `None`).
    InsertSubtree {
        parent_id: FyreNodeId,
        previous_sibling_id: Option<FyreNodeId>,
        node: FyreSubtreeNode,
    },
    /// Tag `2`: Remove `node_id` and its entire descendant subtree.
    RemoveNode { node_id: FyreNodeId },
    /// Tag `3`: Insert or update exact-case attribute `name`.
    SetAttribute { node_id: FyreNodeId, name: String, value: String },
    /// Tag `4`: Remove exact-case attribute `name`.
    RemoveAttribute { node_id: FyreNodeId, name: String },
    /// Tag `5`: Replace text content of `node_id`.
    SetText { node_id: FyreNodeId, text: String },
    /// Tag `6`: Reconcile authoritative control state.
    SetControlState { node_id: FyreNodeId, state: FyreControlState },
    /// Tag `7`: Programmatically move focus to `node_id` (or blur if `None`).
    SetFocus { node_id: Option<FyreNodeId> },
    /// Tag `8`: Replace `InteractionStates` bitmask.
    SetInteractionStates { node_id: FyreNodeId, states: FyreInteractionStates },
    /// Tag `9`: Scroll container `node_id` to `(x, y)`.
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    /// Tag `10`: Scroll `node_id` into view aligned to `anchor`.
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
    /// Tag `11`: Set (or clear when `None`) resolved VSS modifier statements directly.
    SetResolvedStyles { node_id: FyreNodeId, statements: Option<Vec<String>> },
    /// Tag `12`: Assign resolved VSS statements by indexing into `RenderCommit::style_table`.
    SetInternedStyles { node_id: FyreNodeId, style_indices: Vec<usize> },
}

/// Severity level for structured `FYRE-*` diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FyreDiagnosticSeverity {
    Info = 0,
    Warning = 1,
    Error = 2,
}

/// Diagnostic category per `SPEC.md` §11.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreDiagnosticCategory {
    Tag,
    Modifier,
    Attribute,
    View,
    Event,
    Bridge,
    Environment,
    Navigation,
    Network,
    Media,
    Console,
    General,
}

impl FyreDiagnosticCategory {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tag => "tag",
            Self::Modifier => "modifier",
            Self::Attribute => "attribute",
            Self::View => "view",
            Self::Event => "event",
            Self::Bridge => "bridge",
            Self::Environment => "environment",
            Self::Navigation => "navigation",
            Self::Network => "network",
            Self::Media => "media",
            Self::Console => "console",
            Self::General => "general",
        }
    }

    #[must_use]
    pub fn from_code(code: &str) -> Self {
        if code.starts_with("FYRE-TAG") {
            Self::Tag
        } else if code.starts_with("FYRE-MOD") {
            Self::Modifier
        } else if code.starts_with("FYRE-ATTR") {
            Self::Attribute
        } else if code.starts_with("FYRE-VIEW") {
            Self::View
        } else if code.starts_with("FYRE-EVT") {
            Self::Event
        } else if code.starts_with("FYRE-BRIDGE") {
            Self::Bridge
        } else if code.starts_with("FYRE-ENV") {
            Self::Environment
        } else if code.starts_with("FYRE-NAV") {
            Self::Navigation
        } else if code.starts_with("FYRE-LIFECYCLE") {
            Self::Network
        } else if code.starts_with("FYRE-FONT") {
            Self::Media
        } else if code.starts_with("FYRE-CONSOLE") {
            Self::Console
        } else {
            Self::General
        }
    }
}

/// Structured diagnostic event (`SPEC.md` §11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDiagnostic {
    pub severity: FyreDiagnosticSeverity,
    pub category: FyreDiagnosticCategory,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub node_id: Option<FyreNodeId>,
    pub node_summary: Option<String>,
}

impl FyreDiagnostic {
    #[must_use]
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let category = FyreDiagnosticCategory::from_code(&code);
        Self {
            severity: FyreDiagnosticSeverity::Info,
            category,
            code,
            message: message.into(),
            hint: None,
            node_id: None,
            node_summary: None,
        }
    }

    #[must_use]
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let category = FyreDiagnosticCategory::from_code(&code);
        Self {
            severity: FyreDiagnosticSeverity::Warning,
            category,
            code,
            message: message.into(),
            hint: None,
            node_id: None,
            node_summary: None,
        }
    }

    #[must_use]
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code = code.into();
        let category = FyreDiagnosticCategory::from_code(&code);
        Self {
            severity: FyreDiagnosticSeverity::Error,
            category,
            code,
            message: message.into(),
            hint: None,
            node_id: None,
            node_summary: None,
        }
    }

    #[must_use]
    pub fn with_node(mut self, node_id: FyreNodeId) -> Self {
        self.node_id = Some(node_id);
        self
    }

    #[must_use]
    pub fn with_node_summary(mut self, summary: impl Into<String>) -> Self {
        self.node_summary = Some(summary.into());
        self
    }

    #[must_use]
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    #[must_use]
    pub fn dedupe_key(&self) -> (String, Option<FyreNodeId>, String) {
        (self.code.clone(), self.node_id, self.message.clone())
    }
}

/// Callback invoked whenever a new deduplicated [`FyreDiagnostic`] is recorded.
pub type DiagnosticObserver = Arc<dyn Fn(&FyreDiagnostic) + Send + Sync>;

/// Unified diagnostic collector featuring a 1,024-key FIFO deduplication ring,
/// debug/release default thresholds, `stderr` mirroring, and an observer hub (`SPEC.md` §11.2).
pub struct FyreDiagnosticLog {
    entries: Vec<FyreDiagnostic>,
    ring_order: VecDeque<(String, Option<FyreNodeId>, String)>,
    ring_set: HashSet<(String, Option<FyreNodeId>, String)>,
    max_keys: usize,
    min_severity: FyreDiagnosticSeverity,
    stderr_sink: bool,
    next_observer_id: u64,
    observers: BTreeMap<u64, DiagnosticObserver>,
}

impl fmt::Debug for FyreDiagnosticLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FyreDiagnosticLog")
            .field("entries", &self.entries.len())
            .field("dedupe_ring", &self.ring_set.len())
            .field("min_severity", &self.min_severity)
            .field("stderr_sink", &self.stderr_sink)
            .finish()
    }
}

impl Clone for FyreDiagnosticLog {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
            ring_order: self.ring_order.clone(),
            ring_set: self.ring_set.clone(),
            max_keys: self.max_keys,
            min_severity: self.min_severity,
            stderr_sink: self.stderr_sink,
            next_observer_id: self.next_observer_id,
            observers: self.observers.clone(),
        }
    }
}

impl Default for FyreDiagnosticLog {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreDiagnosticLog {
    #[must_use]
    pub fn new() -> Self {
        let default_stderr = cfg!(debug_assertions);
        let stderr_sink = env::var("FYRE_DIAGNOSTICS_STDERR").map_or(default_stderr, |v| {
            matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
        });
        let min_severity = if cfg!(debug_assertions) {
            FyreDiagnosticSeverity::Warning
        } else {
            FyreDiagnosticSeverity::Error
        };
        Self {
            entries: Vec::new(),
            ring_order: VecDeque::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            ring_set: HashSet::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            max_keys: MAX_DIAGNOSTIC_DEDUPE_KEYS,
            min_severity,
            stderr_sink,
            next_observer_id: 1,
            observers: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_capacity(max_keys: usize) -> Self {
        let cap = max_keys.max(1);
        Self {
            entries: Vec::new(),
            ring_order: VecDeque::with_capacity(cap),
            ring_set: HashSet::with_capacity(cap),
            max_keys: cap,
            min_severity: FyreDiagnosticSeverity::Info,
            stderr_sink: false,
            next_observer_id: 1,
            observers: BTreeMap::new(),
        }
    }

    pub fn set_stderr_sink(&mut self, enabled: bool) {
        self.stderr_sink = enabled;
    }

    #[must_use]
    pub const fn stderr_sink_enabled(&self) -> bool {
        self.stderr_sink
    }

    pub fn set_min_severity(&mut self, sev: FyreDiagnosticSeverity) {
        self.min_severity = sev;
    }

    pub fn add_observer(&mut self, observer: DiagnosticObserver) -> u64 {
        let id = self.next_observer_id;
        self.next_observer_id = self.next_observer_id.saturating_add(1);
        self.observers.insert(id, observer);
        id
    }

    pub fn remove_observer(&mut self, token: u64) -> bool {
        self.observers.remove(&token).is_some()
    }

    /// Records `diag` if its dedupe key is not currently in the 1,024-key ring.
    pub fn record(&mut self, diag: FyreDiagnostic) -> bool {
        let key = diag.dedupe_key();
        if self.ring_set.contains(&key) {
            return false;
        }
        if self.ring_order.len() >= self.max_keys
            && let Some(evicted) = self.ring_order.pop_front()
        {
            self.ring_set.remove(&evicted);
        }
        self.ring_order.push_back(key.clone());
        self.ring_set.insert(key);

        if self.stderr_sink && diag.severity >= self.min_severity {
            let sev = match diag.severity {
                FyreDiagnosticSeverity::Info => "INFO",
                FyreDiagnosticSeverity::Warning => "WARNING",
                FyreDiagnosticSeverity::Error => "ERROR",
            };
            let cat = diag.category.as_str();
            let node_part = diag
                .node_summary
                .as_deref()
                .map(str::to_owned)
                .or_else(|| diag.node_id.map(|id| id.to_string()));
            if let Some(node_txt) = node_part {
                eprintln!("[Fyre {sev}][{}][{cat}] {node_txt}: {}", diag.code, diag.message);
            } else {
                eprintln!("[Fyre {sev}][{}][{cat}] {}", diag.code, diag.message);
            }
        }
        for obs in self.observers.values() {
            obs(&diag);
        }
        self.entries.push(diag);
        true
    }

    pub fn record_all(&mut self, diags: impl IntoIterator<Item = FyreDiagnostic>) -> usize {
        let mut added = 0usize;
        for d in diags {
            if self.record(d) {
                added += 1;
            }
        }
        added
    }

    #[must_use]
    pub fn entries(&self) -> &[FyreDiagnostic] {
        &self.entries
    }

    #[must_use]
    pub fn dedupe_ring_len(&self) -> usize {
        self.ring_set.len()
    }

    pub fn reset_deduplication(&mut self) {
        self.ring_order.clear();
        self.ring_set.clear();
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.ring_order.clear();
        self.ring_set.clear();
    }
}

/// Ordered, atomic batch of [`RenderOp`] mutations emitted for a tab.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderCommit {
    pub tab_id: FyreTabId,
    pub sequence: u64,
    pub timestamp_ns: u64,
    pub ops: Vec<RenderOp>,
    pub style_table: Vec<String>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

impl RenderCommit {
    #[must_use]
    pub fn resolve_styles<'a>(&'a self, indices: &[usize]) -> Vec<&'a str> {
        indices
            .iter()
            .filter_map(|&idx| self.style_table.get(idx).map(String::as_str))
            .collect()
    }
}

/// Composition phase for [`FyreInputEvent::Ime`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreImePhase {
    Start = 0,
    Update = 1,
    End = 2,
}

impl FyreImePhase {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Start),
            1 => Some(Self::Update),
            2 => Some(Self::End),
            _ => None,
        }
    }
}

/// All 8 normative `FyreInputEvent` variants (`SPEC.md` §4.2, tags `0..=7`).
#[derive(Debug, Clone, PartialEq)]
pub enum FyreInputEvent {
    /// Tag `0`: Primary activation (button click, link click, Enter/Space).
    Activate { node_id: FyreNodeId },
    /// Tag `1`: Authoritative control value change.
    EditControl { node_id: FyreNodeId, state: FyreControlState },
    /// Tag `2`: Hardware/software keyboard key event.
    Key {
        node_id: Option<FyreNodeId>,
        key: String,
        code: String,
        is_down: bool,
        modifiers: u32,
    },
    /// Tag `3`: IME text composition lifecycle event.
    Ime { node_id: FyreNodeId, phase: FyreImePhase, text: String },
    /// Tag `4`: Native focus transition to `node_id` (or blur if `None`).
    Focus { node_id: Option<FyreNodeId> },
    /// Tag `5`: Pointer enter/leave hover state transition.
    Hover { node_id: FyreNodeId, is_hovering: bool },
    /// Tag `6`: Custom event with optional RFC 8259 JSON detail (`FYRE-EVT-001` validated).
    CustomEvent { node_id: FyreNodeId, name: String, detail_json: Option<String> },
    /// Tag `7`: Two-way `$binding` attribute mutation event (`SPEC.md` §7.4).
    AttributeMutation {
        node_id: FyreNodeId,
        name: String,
        value: Option<String>,
        event_name: String,
        detail_json: Option<String>,
    },
}

/// Validates a `CustomEvent` or `AttributeMutation` JSON payload per RFC 8259,
/// returning a `FYRE-EVT-001` diagnostic on malformed JSON or non-finite numbers.
pub fn validate_custom_event_json(
    node_id: FyreNodeId,
    event_name: &str,
    json: &str,
) -> Result<(), FyreDiagnostic> {
    JsonValue::validate(json).map_err(|err| {
        FyreDiagnostic::warning(
            diag_codes::EVT_INVALID_JSON,
            format!("Invalid JSON payload for CustomEvent '{event_name}': {err}"),
        )
        .with_node(node_id)
    })
}

/// Kind of modal dialog requested by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogKind {
    Alert(String),
    Confirm(String),
    Prompt { message: String, default_text: String },
}

/// Modal dialog request awaiting a [`FyreDialogResponse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDialogRequest {
    pub id: u64,
    pub tab_id: FyreTabId,
    pub kind: FyreDialogKind,
}

/// User response resolving a [`FyreDialogRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreDialogResponse {
    Accepted(Option<String>),
    Dismissed,
}

/// Console log severity forwarded from `CRANE_EVENT_CONSOLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreConsoleLevel {
    Debug = 0,
    Log = 1,
    Info = 2,
    Warning = 3,
    Error = 4,
}

impl FyreConsoleLevel {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Debug,
            1 => Self::Log,
            2 => Self::Info,
            3 => Self::Warning,
            4 => Self::Error,
            _ => Self::Log,
        }
    }

    #[must_use]
    pub const fn to_diagnostic_severity(self) -> FyreDiagnosticSeverity {
        match self {
            Self::Debug | Self::Log | Self::Info => FyreDiagnosticSeverity::Info,
            Self::Warning => FyreDiagnosticSeverity::Warning,
            Self::Error => FyreDiagnosticSeverity::Error,
        }
    }
}

/// Console event surfaced from `crane-mock` (`FYRE-CONSOLE-001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreConsoleMessage {
    pub level: FyreConsoleLevel,
    pub message: String,
}

impl FyreConsoleMessage {
    #[must_use]
    pub fn to_diagnostic(&self) -> FyreDiagnostic {
        FyreDiagnostic {
            severity: self.level.to_diagnostic_severity(),
            category: FyreDiagnosticCategory::Console,
            code: diag_codes::CONSOLE_MESSAGE.to_owned(),
            message: self.message.clone(),
            hint: None,
            node_id: None,
            node_summary: None,
        }
    }
}

/// Font slant style (`0 = normal`, `1 = italic`, `2 = oblique`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreFontStyle {
    #[default]
    Normal = 0,
    Italic = 1,
    Oblique = 2,
}

impl FyreFontStyle {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Italic,
            2 => Self::Oblique,
            _ => Self::Normal,
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "italic" => Self::Italic,
            "oblique" => Self::Oblique,
            _ => Self::Normal,
        }
    }
}

/// CSS `font-display` strategy (`0..=4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreFontDisplay {
    #[default]
    Auto = 0,
    Block = 1,
    Swap = 2,
    Fallback = 3,
    Optional = 4,
}

impl FyreFontDisplay {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Block,
            2 => Self::Swap,
            3 => Self::Fallback,
            4 => Self::Optional,
            _ => Self::Auto,
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "block" => Self::Block,
            "swap" => Self::Swap,
            "fallback" => Self::Fallback,
            "optional" => Self::Optional,
            _ => Self::Auto,
        }
    }
}

/// Remote `@font-face` / `<FontFace>` payload emitted via `CRANE_EVENT_FONT_FACE (7)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreFontFacePayload {
    pub family: String,
    pub source_url: Option<String>,
    pub weight: u16,
    pub style: FyreFontStyle,
    pub display: FyreFontDisplay,
    pub data: Option<String>,
    pub file_extension: Option<String>,
}

/// CSS environment variables pushed to `crane_mock_host_set_css_env`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FyreCssEnv {
    pub safe_area_top: f64,
    pub safe_area_bottom: f64,
    pub safe_area_leading: f64,
    pub safe_area_trailing: f64,
    pub keyboard_inset_bottom: f64,
    pub preferred_text_scale: f64,
}

impl Default for FyreCssEnv {
    fn default() -> Self {
        Self {
            safe_area_top: 0.0,
            safe_area_bottom: 0.0,
            safe_area_leading: 0.0,
            safe_area_trailing: 0.0,
            keyboard_inset_bottom: 0.0,
            preferred_text_scale: 1.0,
        }
    }
}

/// Presentation hint carried on navigation commits (`0..=5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyrePresentationHint {
    #[default]
    None = 0,
    Push = 1,
    Replace = 2,
    Sheet = 3,
    FullScreenCover = 4,
    PopToRoot = 5,
}

impl FyrePresentationHint {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Push,
            2 => Self::Replace,
            3 => Self::Sheet,
            4 => Self::FullScreenCover,
            5 => Self::PopToRoot,
            _ => Self::None,
        }
    }
}

/// Kind of navigation transition (`0..=3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreNavigationKind {
    #[default]
    Committed = 0,
    SameDocumentPush = 1,
    SameDocumentReplace = 2,
    SameDocumentTraverse = 3,
}

impl FyreNavigationKind {
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SameDocumentPush,
            2 => Self::SameDocumentReplace,
            3 => Self::SameDocumentTraverse,
            _ => Self::Committed,
        }
    }
}

/// Navigation failure payload (`CRANE_EVENT_NAVIGATION_FAILURE = 5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreNavigationFailure {
    pub tab_id: FyreTabId,
    pub url: String,
    pub message: String,
    pub status_code: Option<i32>,
    pub is_offline: bool,
}

/// Navigation lifecycle event emitted by a Fyre host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreNavigationEvent {
    Started {
        tab_id: FyreTabId,
        url: String,
    },
    Committed {
        tab_id: FyreTabId,
        url: String,
        title: Option<String>,
        entry_index: usize,
        entry_key: String,
        can_go_back: bool,
        can_go_forward: bool,
        presentation_hint: FyrePresentationHint,
        navigation_kind: FyreNavigationKind,
    },
    Failed(FyreNavigationFailure),
}

/// Connection and reachability state for a tab (`CRANE_EVENT_CONNECTION_STATE = 6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreConnectionState {
    Launch,
    Connecting,
    Connected,
    Disconnected { reason: Option<String> },
    Error { status_code: Option<u16>, message: String, failed_url: Option<String> },
}

/// User appearance and accessibility preferences pushed to `crane_mock_host_set_preferences`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FyreUserPreferences {
    pub color_scheme: FyreColorScheme,
    pub reduced_motion: bool,
    pub high_contrast: bool,
}

/// Network reachability snapshot pushed to `crane_mock_host_set_network_reachability`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreReachabilityState {
    pub is_connected: bool,
    pub is_expensive: bool,
    pub is_constrained: bool,
    pub interface_kind: String,
}

impl Default for FyreReachabilityState {
    fn default() -> Self {
        Self {
            is_connected: true,
            is_expensive: false,
            is_constrained: false,
            interface_kind: "wifi".to_owned(),
        }
    }
}

/// Memory pressure severity forwarded to `crane_mock_host_notify_memory_pressure`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FyreMemoryPressureLevel {
    Warning = 0,
    Critical = 1,
}

/// Control state schema identifier for [`FyreElementDefinitionSpec`] (wire `0..=7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum FyreControlStateSchema {
    #[default]
    None = 0,
    Text = 1,
    Checked = 2,
    Selection = 3,
    Numeric = 4,
    Date = 5,
    MultiDate = 6,
    Color = 7,
}

impl FyreControlStateSchema {
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::Text),
            2 => Some(Self::Checked),
            3 => Some(Self::Selection),
            4 => Some(Self::Numeric),
            5 => Some(Self::Date),
            6 => Some(Self::MultiDate),
            7 => Some(Self::Color),
            _ => None,
        }
    }
}

/// Custom or built-in VML element metadata exported in [`FyreDialectManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreElementDefinitionSpec {
    pub tag_name: String,
    pub observed_attributes: Vec<String>,
    pub form_associated: bool,
    pub control_state_schema: FyreControlStateSchema,
    pub default_aria_role: String,
    pub template_slots: Vec<String>,
    pub context_specific_modifiers: bool,
    pub js_properties: Vec<String>,
    pub js_methods: Vec<String>,
    pub dispatched_events: Vec<String>,
}

/// Complete dialect capability & custom-element manifest (`FYRE_WIRE_V1` magic `0x46595201`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDialectManifest {
    pub dialect: String,
    pub content_type: String,
    pub vss_media_type: String,
    pub elements: Vec<FyreElementDefinitionSpec>,
    pub modifiers: Vec<String>,
    pub native_functions: Vec<String>,
    pub capability_ids: Vec<String>,
}

impl Default for FyreDialectManifest {
    fn default() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements: Vec::new(),
            modifiers: Vec::new(),
            native_functions: Vec::new(),
            capability_ids: Vec::new(),
        }
    }
}

/// DevTools & MCP startup options (`crane_mock_host_start_devtools`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDevToolsOptions {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub enable_mcp: bool,
    pub mcp_port: u16,
}

impl Default for FyreDevToolsOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            host: "127.0.0.1".to_owned(),
            port: 9222,
            enable_mcp: true,
            mcp_port: 9223,
        }
    }
}

/// Active DevTools & MCP endpoint info returned by `crane_mock_host_start_devtools` / query 15.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FyreDevToolsInfo {
    pub active: bool,
    pub inspector_url: String,
    pub frontend_url: String,
    pub mcp_url: String,
    pub port: u16,
}

// ============================================================================
// Layer 1 Capability Protocol & Thread-Safe Registry (Shared with Layer 2 & Layer 3)
// ============================================================================

/// Native OS capability contract implemented by both built-in Layer-2 providers
/// (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`) and opt-in Layer-3 privacy crates
/// (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`).
pub trait FyreCapability: Send + Sync {
    /// Canonical capability ID (e.g., `"fyre.clipboard"`, `"fyre.geolocation"`).
    fn id(&self) -> &str;

    /// Supported method names for introspection.
    fn supported_methods(&self) -> &[&str] {
        &[]
    }

    /// Executes `method` with a UTF-8 JSON payload, returning a UTF-8 JSON result string.
    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String>;
}

/// Thread-safe registry of active [`FyreCapability`] providers.
#[derive(Default, Clone)]
pub struct FyreCapabilityRegistry {
    providers: Arc<RwLock<BTreeMap<String, Arc<dyn FyreCapability>>>>,
}

impl fmt::Debug for FyreCapabilityRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FyreCapabilityRegistry")
            .field("ids", &self.capability_ids())
            .finish()
    }
}

impl FyreCapabilityRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, capability: Arc<dyn FyreCapability>) -> String {
        let id = capability.id().to_owned();
        if let Ok(mut guard) = self.providers.write() {
            guard.insert(id.clone(), capability);
        }
        id
    }

    pub fn unregister(&self, capability_id: &str) -> bool {
        self.providers
            .write()
            .map(|mut g| g.remove(capability_id).is_some())
            .unwrap_or(false)
    }

    #[must_use]
    pub fn get(&self, capability_id: &str) -> Option<Arc<dyn FyreCapability>> {
        self.providers.read().ok().and_then(|g| g.get(capability_id).cloned())
    }

    #[must_use]
    pub fn capability_ids(&self) -> Vec<String> {
        self.providers.read().map(|g| g.keys().cloned().collect()).unwrap_or_default()
    }

    pub fn invoke(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let provider = self
            .get(capability_id)
            .ok_or_else(|| format!("Capability '{capability_id}' is not registered"))?;
        provider.invoke(method, payload_json)
    }
}

// ============================================================================
// 4-Tier `<head>` Lifecycle Template Cascade & SHA-256 Per-Origin Disk Cache
// ============================================================================

/// VML 2.0 §5 lifecycle template kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FyreLifecycleTemplateKind {
    Launch,
    Connecting,
    Disconnected,
    Error,
    NotFound,
}

impl FyreLifecycleTemplateKind {
    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "launch" | "splash" => Some(Self::Launch),
            "connecting" => Some(Self::Connecting),
            "disconnected" | "offline" => Some(Self::Disconnected),
            "error" => Some(Self::Error),
            "not-found" | "not_found" | "notfound" | "404" => Some(Self::NotFound),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Launch => "launch",
            Self::Connecting => "connecting",
            Self::Disconnected => "disconnected",
            Self::Error => "error",
            Self::NotFound => "not-found",
        }
    }
}

/// Presentation strategy for rendering a lifecycle template (`SPEC.md` §9.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreLifecyclePresentation {
    #[default]
    Automatic,
    Overlay,
    Replace,
}

impl FyreLifecyclePresentation {
    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "automatic" | "auto" => Some(Self::Automatic),
            "overlay" => Some(Self::Overlay),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Overlay => "overlay",
            Self::Replace => "replace",
        }
    }
}

/// Parsed lifecycle `<template>` (or direct `<head>` child carrying `template="..."`).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreLifecycleTemplate {
    pub kind: FyreLifecycleTemplateKind,
    pub presentation: FyreLifecyclePresentation,
    pub root: FyreSubtreeNode,
}

impl FyreLifecycleTemplate {
    fn to_json_value(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("kind".to_owned(), JsonValue::String(self.kind.as_str().to_owned()));
        map.insert(
            "presentation".to_owned(),
            JsonValue::String(self.presentation.as_str().to_owned()),
        );
        map.insert("root".to_owned(), self.root.to_json_value());
        JsonValue::Object(map)
    }

    fn from_json_value(val: &JsonValue) -> Option<Self> {
        let obj = val.as_object()?;
        let kind = FyreLifecycleTemplateKind::from_name(obj.get("kind")?.as_str()?)?;
        let presentation = obj
            .get("presentation")
            .and_then(JsonValue::as_str)
            .and_then(FyreLifecyclePresentation::from_name)
            .unwrap_or(FyreLifecyclePresentation::Automatic);
        let root = FyreSubtreeNode::from_json_value(obj.get("root")?)?;
        Some(Self { kind, presentation, root })
    }
}

/// Resolution tier in the VML 2.0 §5.4 4-tier lifecycle template cascade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreLifecycleTemplateTier {
    /// Tier 1 (highest): Active remote `<head>` for the current origin.
    LiveHead,
    /// Tier 2: SHA-256 per-origin persisted disk JSON cache (`schemaVersion = 1`).
    PersistedHead,
    /// Tier 3: Application-bundled VML override.
    AppBundled,
    /// Tier 4 (lowest): Built-in GTK 4 / Libadwaita fallback template.
    BuiltIn,
}

/// VML 2.0 §5.4 / `SPEC.md` §9.3 4-tier lifecycle template store with SHA-256 per-origin
/// disk JSON persistence (`schemaVersion = 1`, `<= 128 KiB/origin`, `<= 32` origins LRU,
/// non-destructive merge, and `FYRE-LIFECYCLE-001` diagnostics on corrupt cache entries).
#[derive(Debug, Clone)]
pub struct FyreLifecycleTemplateStore {
    active_origin: String,
    live_head_by_origin: BTreeMap<String, BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>>,
    persisted_by_origin: BTreeMap<String, BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>>,
    origin_lru: VecDeque<String>,
    app_bundled: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    built_in: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
    cache_dir: Option<PathBuf>,
    diagnostics: Vec<FyreDiagnostic>,
}

impl Default for FyreLifecycleTemplateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreLifecycleTemplateStore {
    /// Default Tier 2 lifecycle disk cache directory (`~/.cache/fyre-gtk/lifecycle`).
    #[must_use]
    pub fn default_cache_dir() -> PathBuf {
        if let Ok(explicit) = env::var("FYRE_LIFECYCLE_CACHE_DIR")
            && !explicit.trim().is_empty()
        {
            return PathBuf::from(explicit);
        }
        if let Ok(xdg) = env::var("XDG_CACHE_HOME")
            && !xdg.trim().is_empty()
        {
            return PathBuf::from(xdg).join("fyre-gtk").join("lifecycle");
        }
        if let Ok(home) = env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".cache").join("fyre-gtk").join("lifecycle");
        }
        env::temp_dir().join("fyre-gtk-lifecycle-cache")
    }

    #[must_use]
    pub fn new() -> Self {
        let mut built_in = BTreeMap::new();
        built_in.insert(
            FyreLifecycleTemplateKind::Launch,
            build_builtin_template(
                FyreLifecycleTemplateKind::Launch,
                FyreLifecyclePresentation::Replace,
                "Launching Fyre",
                "Initializing GTK 4 + Libadwaita text/gtk+vml runtime…",
                false,
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Connecting,
            build_builtin_template(
                FyreLifecycleTemplateKind::Connecting,
                FyreLifecyclePresentation::Overlay,
                "Connecting…",
                "Loading VML 2.0 document over text/gtk+vml.",
                false,
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Disconnected,
            build_builtin_template(
                FyreLifecycleTemplateKind::Disconnected,
                FyreLifecyclePresentation::Automatic,
                "Offline",
                "The network connection appears to be offline.",
                true,
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Error,
            build_builtin_template(
                FyreLifecycleTemplateKind::Error,
                FyreLifecyclePresentation::Replace,
                "Unable to Load Page",
                "An error occurred while loading the requested route.",
                true,
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::NotFound,
            build_builtin_template(
                FyreLifecycleTemplateKind::NotFound,
                FyreLifecyclePresentation::Replace,
                "404 Not Found",
                "The requested VML route could not be found.",
                true,
            ),
        );

        Self {
            active_origin: "local".to_owned(),
            live_head_by_origin: BTreeMap::new(),
            persisted_by_origin: BTreeMap::new(),
            origin_lru: VecDeque::new(),
            app_bundled: BTreeMap::new(),
            built_in,
            cache_dir: None,
            diagnostics: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_default_disk_cache() -> Self {
        Self::with_cache_dir(Self::default_cache_dir())
    }

    #[must_use]
    pub fn with_cache_dir(dir: impl Into<PathBuf>) -> Self {
        let mut store = Self::new();
        store.set_cache_dir(Some(dir.into()));
        store
    }

    pub fn set_cache_dir(&mut self, dir: Option<PathBuf>) {
        self.cache_dir = dir;
        if self.cache_dir.is_some() {
            let origin = self.active_origin.clone();
            self.load_origin_from_disk(&origin);
        }
    }

    #[must_use]
    pub fn cache_dir(&self) -> Option<&Path> {
        self.cache_dir.as_deref()
    }

    /// Computes the deterministic SHA-256 cache file path for `origin` inside `dir`.
    #[must_use]
    pub fn cache_file_path(dir: &Path, origin: &str) -> PathBuf {
        origin_cache_path(dir, origin)
    }

    #[must_use]
    pub fn active_origin(&self) -> &str {
        &self.active_origin
    }

    /// Extracts canonical normalized origin (`scheme://host[:port]` or `"local"`).
    #[must_use]
    pub fn origin_from_url(url: &str) -> String {
        let trimmed = url.trim();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let authority = rest.split('/').next().unwrap_or("");
            if !scheme.is_empty() && !authority.is_empty() {
                return format!(
                    "{}://{}",
                    scheme.to_ascii_lowercase(),
                    authority.to_ascii_lowercase()
                );
            }
        }
        "local".to_owned()
    }

    pub fn set_active_origin(&mut self, origin: impl Into<String>) {
        let norm = origin.into();
        let key = if norm.trim().is_empty() { "local".to_owned() } else { norm };
        self.active_origin.clone_from(&key);
        if !self.persisted_by_origin.contains_key(&key) {
            self.load_origin_from_disk(&key);
        } else {
            self.touch_origin_lru(&key);
        }
    }

    pub fn set_origin_from_url(&mut self, url: &str) {
        self.set_active_origin(Self::origin_from_url(url));
    }

    #[must_use]
    pub fn cached_origin_count(&self) -> usize {
        self.persisted_by_origin.len()
    }

    /// Drains any `FYRE-LIFECYCLE-001` diagnostics recorded during disk cache reads/writes.
    pub fn drain_diagnostics(&mut self) -> Vec<FyreDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// Updates Tier 1 live `<head>` templates for the active origin.
    /// Per `SPEC.md` §9.3 Non-Destructive Merge Rule: if `templates` is empty, previously
    /// cached Tier-2 templates for that origin are NEVER wiped!
    pub fn set_live_templates(&mut self, templates: Vec<FyreLifecycleTemplate>, persist: bool) {
        let origin = self.active_origin.clone();
        let live_map = self.live_head_by_origin.entry(origin.clone()).or_default();
        live_map.clear();
        let mut persisted_any = false;
        for template in templates {
            if persist {
                self.persisted_by_origin
                    .entry(origin.clone())
                    .or_default()
                    .insert(template.kind, template.clone());
                persisted_any = true;
            }
            live_map.insert(template.kind, template);
        }
        if persisted_any {
            self.touch_origin_lru(&origin);
            self.evict_excess_origins();
            self.save_origin_to_disk(&origin);
        }
    }

    pub fn clear_live_templates(&mut self) {
        self.live_head_by_origin.remove(&self.active_origin);
    }

    pub fn set_persisted_template(&mut self, template: FyreLifecycleTemplate) {
        let origin = self.active_origin.clone();
        self.set_persisted_template_for_origin(&origin, template);
    }

    pub fn set_persisted_template_for_origin(
        &mut self,
        origin: &str,
        template: FyreLifecycleTemplate,
    ) {
        let key = if origin.trim().is_empty() { "local" } else { origin };
        self.persisted_by_origin
            .entry(key.to_owned())
            .or_default()
            .insert(template.kind, template);
        self.touch_origin_lru(key);
        self.evict_excess_origins();
        self.save_origin_to_disk(key);
    }

    pub fn clear_persisted_templates(&mut self) {
        let origins: Vec<String> = self.persisted_by_origin.keys().cloned().collect();
        self.persisted_by_origin.clear();
        self.origin_lru.clear();
        if let Some(ref dir) = self.cache_dir {
            for origin in origins {
                let _ = fs::remove_file(origin_cache_path(dir, &origin));
            }
        }
    }

    pub fn flush_to_disk(&self) {
        if self.cache_dir.is_none() {
            return;
        }
        for origin in self.persisted_by_origin.keys() {
            let _ = write_origin_file(
                self.cache_dir.as_deref(),
                origin,
                self.persisted_by_origin.get(origin),
            );
        }
    }

    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.app_bundled.insert(template.kind, template);
    }

    /// Parses an app-bundled VML document via `crane_vml_parse_ex` and registers all
    /// `<head>` lifecycle templates into Tier 3 (`AppBundled`).
    pub fn register_bundled_vml(&mut self, vml: &str) -> Result<usize, crate::vml_parser::VmlParseError> {
        let parsed = crate::vml_parser::LocalVmlParser::parse(vml)?;
        let count = parsed.head.lifecycle_templates.len();
        for tpl in parsed.head.lifecycle_templates {
            self.set_app_bundled_template(tpl);
        }
        Ok(count)
    }

    pub fn remove_app_bundled_template(&mut self, kind: FyreLifecycleTemplateKind) {
        self.app_bundled.remove(&kind);
    }

    /// Resolves the highest-precedence template for `kind` along with the winning tier.
    #[must_use]
    pub fn resolve(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<(&FyreLifecycleTemplate, FyreLifecycleTemplateTier)> {
        if let Some(live_map) = self.live_head_by_origin.get(&self.active_origin)
            && let Some(t) = live_map.get(&kind)
        {
            return Some((t, FyreLifecycleTemplateTier::LiveHead));
        }
        if let Some(origin_map) = self.persisted_by_origin.get(&self.active_origin)
            && let Some(t) = origin_map.get(&kind)
        {
            return Some((t, FyreLifecycleTemplateTier::PersistedHead));
        }
        if let Some(t) = self.app_bundled.get(&kind) {
            return Some((t, FyreLifecycleTemplateTier::AppBundled));
        }
        self.built_in.get(&kind).map(|t| (t, FyreLifecycleTemplateTier::BuiltIn))
    }

    #[must_use]
    pub fn resolve_template(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<&FyreLifecycleTemplate> {
        self.resolve(kind).map(|(t, _)| t)
    }

    fn touch_origin_lru(&mut self, origin: &str) {
        self.origin_lru.retain(|o| o != origin);
        self.origin_lru.push_back(origin.to_owned());
    }

    fn evict_excess_origins(&mut self) {
        while self.origin_lru.len() > MAX_LIFECYCLE_CACHED_ORIGINS {
            if let Some(evicted) = self.origin_lru.pop_front() {
                self.persisted_by_origin.remove(&evicted);
                if let Some(ref dir) = self.cache_dir {
                    let _ = fs::remove_file(origin_cache_path(dir, &evicted));
                }
            }
        }
    }

    fn save_origin_to_disk(&mut self, origin: &str) {
        if let Err(err) = write_origin_file(
            self.cache_dir.as_deref(),
            origin,
            self.persisted_by_origin.get(origin),
        ) {
            self.diagnostics.push(FyreDiagnostic::warning(diag_codes::LIFECYCLE_CACHE, err));
        }
    }

    fn load_origin_from_disk(&mut self, origin: &str) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        let path = origin_cache_path(dir, origin);
        if !path.exists() {
            return;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE,
                format!("Failed reading Tier-2 lifecycle cache for '{origin}'; discarding"),
            ));
            let _ = fs::remove_file(&path);
            return;
        };
        if raw.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE,
                format!(
                    "Tier-2 lifecycle cache for '{origin}' exceeds {} KiB limit ({} bytes); discarding",
                    MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN / 1024,
                    raw.len()
                ),
            ));
            let _ = fs::remove_file(&path);
            return;
        }
        let Ok(json) = JsonValue::parse(&raw) else {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE,
                format!("Corrupt JSON in Tier-2 lifecycle cache for '{origin}'; discarding"),
            ));
            let _ = fs::remove_file(&path);
            return;
        };
        let version = json.get("schemaVersion").and_then(JsonValue::as_u64);
        if version != Some(u64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)) {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE,
                format!(
                    "Tier-2 lifecycle cache schemaVersion mismatch for '{origin}' (got {version:?}); discarding"
                ),
            ));
            let _ = fs::remove_file(&path);
            return;
        }
        let Some(items) = json.get("templates").and_then(JsonValue::as_array) else {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE,
                format!("Missing templates array in Tier-2 lifecycle cache for '{origin}'; discarding"),
            ));
            let _ = fs::remove_file(&path);
            return;
        };
        let mut loaded = BTreeMap::new();
        for item in items {
            if let Some(tpl) = FyreLifecycleTemplate::from_json_value(item) {
                loaded.insert(tpl.kind, tpl);
            }
        }
        if !loaded.is_empty() {
            self.persisted_by_origin.insert(origin.to_owned(), loaded);
            self.touch_origin_lru(origin);
            self.evict_excess_origins();
        }
    }
}

fn write_origin_file(
    cache_dir: Option<&Path>,
    origin: &str,
    templates: Option<&BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>>,
) -> Result<(), String> {
    let (Some(dir), Some(templates)) = (cache_dir, templates) else {
        return Ok(());
    };
    let mut root_obj = BTreeMap::new();
    root_obj.insert(
        "schemaVersion".to_owned(),
        JsonValue::Number(f64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)),
    );
    root_obj.insert("origin".to_owned(), JsonValue::String(origin.to_owned()));
    let updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    #[allow(clippy::cast_precision_loss)]
    root_obj.insert("updatedAt".to_owned(), JsonValue::Number(updated_at as f64));
    let arr: Vec<JsonValue> = templates.values().map(FyreLifecycleTemplate::to_json_value).collect();
    root_obj.insert("templates".to_owned(), JsonValue::Array(arr));

    let payload = JsonValue::Object(root_obj).to_json_string();
    if payload.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
        return Err(format!(
            "Tier-2 lifecycle cache for '{origin}' exceeded 128 KiB budget ({} bytes); skipped write",
            payload.len()
        ));
    }
    fs::create_dir_all(dir).map_err(|e| format!("Failed creating lifecycle cache dir: {e}"))?;
    let target = origin_cache_path(dir, origin);
    let tmp = target.with_extension("json.tmp");
    fs::write(&tmp, payload.as_bytes())
        .map_err(|e| format!("Failed writing Tier-2 lifecycle cache temp file: {e}"))?;
    fs::rename(&tmp, &target)
        .map_err(|e| format!("Failed renaming Tier-2 lifecycle cache file: {e}"))?;
    Ok(())
}

/// Deterministic SHA-256 hex filename per `SPEC.md` §9.3 (`<sha256-hex>.json`).
fn origin_cache_path(dir: &Path, origin: &str) -> PathBuf {
    let hash = sha256_hex(origin.as_bytes());
    dir.join(format!("{hash}.json"))
}

fn build_builtin_template(
    kind: FyreLifecycleTemplateKind,
    presentation: FyreLifecyclePresentation,
    title: &str,
    description: &str,
    include_actions: bool,
) -> FyreLifecycleTemplate {
    let mut children = Vec::new();
    if include_actions {
        let retry = FyreSubtreeNode::element(FyreNodeId(2), "Button")
            .with_attr("action", "retry")
            .with_attr("class", "suggested-action")
            .with_children(vec![FyreSubtreeNode::text(FyreNodeId(3), "Retry")]);
        let back = FyreSubtreeNode::element(FyreNodeId(4), "Button")
            .with_attr("action", "back")
            .with_children(vec![FyreSubtreeNode::text(FyreNodeId(5), "Back")]);
        let row = FyreSubtreeNode::element(FyreNodeId(6), "HStack")
            .with_attr("spacing", "8")
            .with_children(vec![retry, back]);
        children.push(row);
    }
    let root = FyreSubtreeNode::element(FyreNodeId(1), "StatusPage")
        .with_attr("title", title)
        .with_attr("description", description)
        .with_attr("data-lifecycle", kind.as_str())
        .with_children(children);

    FyreLifecycleTemplate { kind, presentation, root }
}
