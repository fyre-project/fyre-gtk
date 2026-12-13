//! Zero-dependency `FYRE_WIRE_V1` (`0x46595201`) deterministic little-endian binary codec
//! matching `crane-mock/src/wire.zig` byte-for-byte.
//!
//! Features iterative 2,000+ depth `SubtreeNode` encoding/decoding and O(N) intra-subtree
//! duplicate-ID / DAG validation.

use std::collections::{BTreeMap, HashSet};

use crate::VML_MEDIA_TYPE;
use crate::profile::{FyreClientProfile, FyreColorScheme};
use crate::types::{
    FyreConnectionState, FyreConsoleLevel, FyreConsoleMessage, FyreControlState,
    FyreControlStateSchema, FyreCssEnv, FyreDevToolsInfo, FyreDevToolsOptions,
    FyreDialectManifest, FyreElementDefinitionSpec, FyreFontDisplay, FyreFontFacePayload,
    FyreFontStyle, FyreImePhase, FyreInputEvent, FyreInteractionStates, FyreNavigationFailure,
    FyreNavigationKind, FyreNodeId, FyreNodeKind, FyrePresentationHint, FyreReachabilityState,
    FyreScrollAnchor, FyreSubtreeNode, FyreTabId, FyreUserPreferences, RenderCommit, RenderOp,
};

pub const WIRE_MAGIC: u32 = 0x4659_5201;
const MAX_TREE_NODES: usize = 500_000;
const MAX_LIST_ITEMS: usize = 500_000;
const MAX_STRING_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    UnexpectedEof,
    InvalidMagic,
    InvalidTag,
    LimitExceeded,
    InvalidUtf8,
    DuplicateNodeId(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WireNodeKind {
    Document = 0,
    Element = 1,
    Text = 2,
    Comment = 3,
    DocumentType = 4,
    DocumentFragment = 5,
    Template = 6,
}

impl WireNodeKind {
    fn from_u8(v: u8) -> Result<Self, WireError> {
        match v {
            0 => Ok(Self::Document),
            1 => Ok(Self::Element),
            2 => Ok(Self::Text),
            3 => Ok(Self::Comment),
            4 => Ok(Self::DocumentType),
            5 => Ok(Self::DocumentFragment),
            6 => Ok(Self::Template),
            _ => Err(WireError::InvalidTag),
        }
    }
}

#[derive(Debug)]
pub struct WireSubtreeNode {
    pub id: u64,
    pub kind: WireNodeKind,
    pub tag_name: String,
    pub text_value: String,
    pub attributes: Vec<(String, String)>,
    pub control_state: FyreControlState,
    pub interaction_states: u32,
    pub resolved_style_statements: Option<Vec<String>>,
    pub children: Vec<WireSubtreeNode>,
}

impl WireSubtreeNode {
    #[must_use]
    pub fn from_fyre(root: &FyreSubtreeNode) -> Self {
        enum Task<'a> {
            Visit(&'a FyreSubtreeNode),
            Build(&'a FyreSubtreeNode, usize),
        }
        let mut stack = vec![Task::Visit(root)];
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
                    let kind = match node.kind {
                        FyreNodeKind::Element if node.tag == "template" => WireNodeKind::Template,
                        FyreNodeKind::Element => WireNodeKind::Element,
                        FyreNodeKind::Text => WireNodeKind::Text,
                        FyreNodeKind::Fragment => WireNodeKind::DocumentFragment,
                    };
                    let mut attributes: Vec<(String, String)> =
                        node.attributes.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    if let Some(ref inline) = node.inline_style
                        && !node.attributes.contains_key("style")
                    {
                        attributes.push(("style".to_owned(), inline.clone()));
                    }
                    built.push(Self {
                        id: node.id.0,
                        kind,
                        tag_name: node.tag.clone(),
                        text_value: node.text.clone(),
                        attributes,
                        control_state: node.control_state.clone().unwrap_or(FyreControlState::None),
                        interaction_states: node.interaction_states.bits(),
                        resolved_style_statements: (!node.resolved_styles.is_empty())
                            .then(|| node.resolved_styles.clone()),
                        children,
                    });
                }
            }
        }
        built.pop().expect("root always yields one node")
    }

    #[must_use]
    pub fn to_fyre(&self) -> FyreSubtreeNode {
        enum Task<'a> {
            Visit(&'a WireSubtreeNode),
            Build(&'a WireSubtreeNode, usize),
        }
        let mut stack = vec![Task::Visit(self)];
        let mut built: Vec<FyreSubtreeNode> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(node) => {
                    let kept: Vec<&WireSubtreeNode> = node
                        .children
                        .iter()
                        .filter(|c| !matches!(c.kind, WireNodeKind::Comment | WireNodeKind::DocumentType))
                        .collect();
                    stack.push(Task::Build(node, kept.len()));
                    for child in kept.into_iter().rev() {
                        stack.push(Task::Visit(child));
                    }
                }
                Task::Build(node, count) => {
                    let children = built.split_off(built.len() - count);
                    let kind = match node.kind {
                        WireNodeKind::Element | WireNodeKind::Template => FyreNodeKind::Element,
                        WireNodeKind::Text => FyreNodeKind::Text,
                        _ => FyreNodeKind::Fragment,
                    };
                    let attributes: BTreeMap<String, String> =
                        node.attributes.iter().cloned().collect();
                    let inline_style = attributes.get("style").cloned();
                    let mut control_state = match &node.control_state {
                        FyreControlState::None => None,
                        other => Some(other.clone()),
                    };
                    if kind == FyreNodeKind::Element && control_state.is_none() {
                        control_state =
                            crate::vml_parser::infer_control_state(&node.tag_name, &attributes);
                    }
                    let mut interaction_states =
                        FyreInteractionStates::from_bits(node.interaction_states);
                    if kind == FyreNodeKind::Element {
                        interaction_states = interaction_states.union(
                            crate::vml_parser::infer_interaction_states(
                                &attributes,
                                control_state.as_ref(),
                            ),
                        );
                        if matches!(node.control_state, FyreControlState::Checked(false))
                            && !FyreInteractionStates::from_bits(node.interaction_states)
                                .contains(FyreInteractionStates::CHECKED)
                        {
                            interaction_states.remove(FyreInteractionStates::CHECKED);
                        }
                    }
                    built.push(FyreSubtreeNode {
                        id: FyreNodeId(node.id),
                        kind,
                        tag: node.tag_name.clone(),
                        text: node.text_value.clone(),
                        attributes,
                        children,
                        inline_style,
                        resolved_styles: node.resolved_style_statements.clone().unwrap_or_default(),
                        control_state,
                        interaction_states,
                    });
                }
            }
        }
        built.pop().expect("root always yields one node")
    }
}

impl Drop for WireSubtreeNode {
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

impl Clone for WireSubtreeNode {
    fn clone(&self) -> Self {
        enum Task<'a> {
            Visit(&'a WireSubtreeNode),
            Build(&'a WireSubtreeNode, usize),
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
                        tag_name: node.tag_name.clone(),
                        text_value: node.text_value.clone(),
                        attributes: node.attributes.clone(),
                        control_state: node.control_state.clone(),
                        interaction_states: node.interaction_states,
                        resolved_style_statements: node.resolved_style_statements.clone(),
                        children,
                    });
                }
            }
        }
        built.pop().expect("root always yields one node")
    }
}

impl PartialEq for WireSubtreeNode {
    fn eq(&self, other: &Self) -> bool {
        let mut stack = vec![(self, other)];
        while let Some((a, b)) = stack.pop() {
            if a.id != b.id
                || a.kind != b.kind
                || a.tag_name != b.tag_name
                || a.text_value != b.text_value
                || a.attributes != b.attributes
                || a.control_state != b.control_state
                || a.interaction_states != b.interaction_states
                || a.resolved_style_statements != b.resolved_style_statements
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

#[derive(Debug, Clone, PartialEq)]
pub enum WireRenderOp {
    ResetDocument(WireSubtreeNode),
    InsertSubtree { parent_id: u64, previous_sibling_id: Option<u64>, node: WireSubtreeNode },
    RemoveNode(u64),
    SetAttribute { node_id: u64, name: String, value: String },
    RemoveAttribute { node_id: u64, name: String },
    SetText { node_id: u64, text: String },
    SetControlState { node_id: u64, state: FyreControlState },
    SetFocus(Option<u64>),
    SetInteractionStates { node_id: u64, states: u32 },
    ScrollTo { node_id: u64, x: f64, y: f64, animated: bool },
    ScrollIntoView { node_id: u64, anchor: u8, animated: bool },
    SetResolvedStyles { node_id: u64, statements: Option<Vec<String>> },
    SetInternedStyles { node_id: u64, indices: Vec<u32> },
}

impl WireRenderOp {
    #[must_use]
    pub fn from_fyre(op: &RenderOp) -> Self {
        match op {
            RenderOp::ResetDocument { root } => Self::ResetDocument(WireSubtreeNode::from_fyre(root)),
            RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                Self::InsertSubtree {
                    parent_id: parent_id.0,
                    previous_sibling_id: previous_sibling_id.map(|id| id.0),
                    node: WireSubtreeNode::from_fyre(node),
                }
            }
            RenderOp::RemoveNode { node_id } => Self::RemoveNode(node_id.0),
            RenderOp::SetAttribute { node_id, name, value } => {
                Self::SetAttribute { node_id: node_id.0, name: name.clone(), value: value.clone() }
            }
            RenderOp::RemoveAttribute { node_id, name } => {
                Self::RemoveAttribute { node_id: node_id.0, name: name.clone() }
            }
            RenderOp::SetText { node_id, text } => {
                Self::SetText { node_id: node_id.0, text: text.clone() }
            }
            RenderOp::SetControlState { node_id, state } => {
                Self::SetControlState { node_id: node_id.0, state: state.clone() }
            }
            RenderOp::SetFocus { node_id } => Self::SetFocus(node_id.map(|id| id.0)),
            RenderOp::SetInteractionStates { node_id, states } => {
                Self::SetInteractionStates { node_id: node_id.0, states: states.bits() }
            }
            RenderOp::ScrollTo { node_id, x, y, animated } => {
                Self::ScrollTo { node_id: node_id.0, x: *x, y: *y, animated: *animated }
            }
            RenderOp::ScrollIntoView { node_id, anchor, animated } => Self::ScrollIntoView {
                node_id: node_id.0,
                anchor: *anchor as u8,
                animated: *animated,
            },
            RenderOp::SetResolvedStyles { node_id, statements } => {
                Self::SetResolvedStyles { node_id: node_id.0, statements: statements.clone() }
            }
            RenderOp::SetInternedStyles { node_id, style_indices } => Self::SetInternedStyles {
                node_id: node_id.0,
                indices: style_indices
                    .iter()
                    .filter_map(|&idx| u32::try_from(idx).ok())
                    .collect(),
            },
        }
    }

    #[must_use]
    pub fn to_fyre(&self) -> RenderOp {
        match self {
            Self::ResetDocument(root) => RenderOp::ResetDocument { root: root.to_fyre() },
            Self::InsertSubtree { parent_id, previous_sibling_id, node } => {
                RenderOp::InsertSubtree {
                    parent_id: FyreNodeId(*parent_id),
                    previous_sibling_id: previous_sibling_id.map(FyreNodeId),
                    node: node.to_fyre(),
                }
            }
            Self::RemoveNode(id) => RenderOp::RemoveNode { node_id: FyreNodeId(*id) },
            Self::SetAttribute { node_id, name, value } => RenderOp::SetAttribute {
                node_id: FyreNodeId(*node_id),
                name: name.clone(),
                value: value.clone(),
            },
            Self::RemoveAttribute { node_id, name } => {
                RenderOp::RemoveAttribute { node_id: FyreNodeId(*node_id), name: name.clone() }
            }
            Self::SetText { node_id, text } => {
                RenderOp::SetText { node_id: FyreNodeId(*node_id), text: text.clone() }
            }
            Self::SetControlState { node_id, state } => {
                RenderOp::SetControlState { node_id: FyreNodeId(*node_id), state: state.clone() }
            }
            Self::SetFocus(id) => RenderOp::SetFocus { node_id: id.map(FyreNodeId) },
            Self::SetInteractionStates { node_id, states } => RenderOp::SetInteractionStates {
                node_id: FyreNodeId(*node_id),
                states: FyreInteractionStates::from_bits(*states),
            },
            Self::ScrollTo { node_id, x, y, animated } => {
                RenderOp::ScrollTo { node_id: FyreNodeId(*node_id), x: *x, y: *y, animated: *animated }
            }
            Self::ScrollIntoView { node_id, anchor, animated } => RenderOp::ScrollIntoView {
                node_id: FyreNodeId(*node_id),
                anchor: FyreScrollAnchor::from_u8(*anchor).unwrap_or_default(),
                animated: *animated,
            },
            Self::SetResolvedStyles { node_id, statements } => RenderOp::SetResolvedStyles {
                node_id: FyreNodeId(*node_id),
                statements: statements.clone(),
            },
            Self::SetInternedStyles { node_id, indices } => RenderOp::SetInternedStyles {
                node_id: FyreNodeId(*node_id),
                style_indices: indices.iter().map(|&idx| idx as usize).collect(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WireRenderCommit {
    pub tab_id: u64,
    pub sequence: u64,
    pub timestamp_ns: u64,
    pub style_table: Vec<String>,
    pub ops: Vec<WireRenderOp>,
}

impl WireRenderCommit {
    #[must_use]
    pub fn from_fyre(commit: &RenderCommit) -> Self {
        Self {
            tab_id: commit.tab_id.0,
            sequence: commit.sequence,
            timestamp_ns: commit.timestamp_ns,
            style_table: commit.style_table.clone(),
            ops: commit.ops.iter().map(WireRenderOp::from_fyre).collect(),
        }
    }

    #[must_use]
    pub fn to_fyre(&self) -> RenderCommit {
        RenderCommit {
            tab_id: FyreTabId(self.tab_id),
            sequence: self.sequence,
            timestamp_ns: self.timestamp_ns,
            style_table: self.style_table.clone(),
            ops: self.ops.iter().map(WireRenderOp::to_fyre).collect(),
            diagnostics: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireNavigationEvent {
    pub tab_id: u64,
    pub kind: FyreNavigationKind,
    pub url: String,
    pub title: Option<String>,
    pub entry_index: i32,
    pub entry_key: String,
    pub presentation_hint: FyrePresentationHint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireDialogRequest {
    pub id: u64,
    pub tab_id: u64,
    pub kind: u8,
    pub message: String,
    pub default_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireDialogResponse {
    pub accepted: bool,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireClientProfile {
    pub dialect: String,
    pub media_type: String,
    pub params: Vec<(String, String)>,
}

impl WireClientProfile {
    #[must_use]
    pub fn from_fyre(p: &FyreClientProfile) -> Self {
        let scale_str = if (p.scale - p.scale.round()).abs() < 1e-9 {
            #[allow(clippy::cast_possible_truncation)]
            let i = p.scale.round() as i64;
            i.to_string()
        } else {
            format!("{:.2}", p.scale)
        };
        Self {
            dialect: p.dialect.clone(),
            media_type: VML_MEDIA_TYPE.to_owned(),
            params: vec![
                ("target".into(), p.target.as_str().into()),
                ("compositor".into(), p.compositor.as_str().into()),
                ("theme".into(), p.theme.clone()),
                ("accent-color".into(), p.accent_color.clone()),
                ("scale".into(), scale_str),
                ("width".into(), p.width.to_string()),
                ("height".into(), p.height.to_string()),
                ("color-scheme".into(), p.color_scheme.as_str().into()),
                ("contrast".into(), p.contrast.as_str().into()),
                ("reduced-motion".into(), p.reduced_motion.to_string()),
                ("input".into(), p.input.as_str().into()),
                ("locale".into(), p.locale.clone()),
                ("dir".into(), p.dir.as_str().into()),
                ("os".into(), p.os.clone()),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireDialectCapabilities {
    pub dialect: String,
    pub supported_elements: Vec<String>,
    pub supported_modifiers: Vec<String>,
    pub has_signature_probe: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireVssDiagnostic {
    pub severity: u8,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireVssParsedSummary {
    pub total_rules: u32,
    pub font_faces: Vec<FyreFontFacePayload>,
    pub diagnostics: Vec<WireVssDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireVssStatement {
    Reset,
    Modifier(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireVssInlineStyle {
    pub custom_properties: Vec<(String, String)>,
    pub statements: Vec<WireVssStatement>,
    pub diagnostics: Vec<WireVssDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireVssStylesheetSource {
    pub url: String,
    pub content_type: Option<String>,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct WireVssResolveRequest {
    pub root: WireSubtreeNode,
    pub stylesheets: Vec<WireVssStylesheetSource>,
    pub registry: Vec<(String, WireVssStylesheetSource)>,
    pub inline_blocks: Vec<(Option<String>, String)>,
    pub viewport_width: f64,
    pub viewport_height: f64,
    pub scale_factor: f64,
    pub color_scheme: FyreColorScheme,
    pub reduced_motion: bool,
    pub high_contrast: bool,
    pub profile: Option<WireClientProfile>,
    pub capabilities: WireDialectCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireVssResolveResult {
    pub style_table: Vec<String>,
    pub node_style_indices: BTreeMap<u64, Vec<u32>>,
    pub font_faces: Vec<FyreFontFacePayload>,
    pub diagnostics: Vec<WireVssDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireTabHistory {
    pub current_index: i32,
    pub urls: Vec<String>,
}

// ============================================================================
// Little-Endian Binary Writer
// ============================================================================

#[derive(Default)]
pub struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    #[must_use]
    pub fn new() -> Self {
        Self { buf: Vec::with_capacity(256) }
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.write_u64(v.to_bits());
    }

    fn write_len(&mut self, len: usize) {
        self.write_u32(u32::try_from(len).expect("wire length exceeds u32::MAX"));
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_len(s.len());
        self.buf.extend_from_slice(s.as_bytes());
    }

    pub fn write_opt_str(&mut self, s: Option<&str>) {
        if let Some(v) = s {
            self.write_u8(1);
            self.write_str(v);
        } else {
            self.write_u8(0);
        }
    }

    pub fn write_opt_u64(&mut self, v: Option<u64>) {
        if let Some(x) = v {
            self.write_u8(1);
            self.write_u64(x);
        } else {
            self.write_u8(0);
        }
    }

    pub fn write_opt_i32(&mut self, v: Option<i32>) {
        if let Some(x) = v {
            self.write_u8(1);
            self.write_i32(x);
        } else {
            self.write_u8(0);
        }
    }

    pub fn write_opt_f64(&mut self, v: Option<f64>) {
        if let Some(x) = v {
            self.write_u8(1);
            self.write_f64(x);
        } else {
            self.write_u8(0);
        }
    }

    pub fn write_str_list(&mut self, items: &[String]) {
        self.write_len(items.len());
        for s in items {
            self.write_str(s);
        }
    }

    pub fn write_opt_str_list(&mut self, items: Option<&[String]>) {
        if let Some(list) = items {
            self.write_u8(1);
            self.write_str_list(list);
        } else {
            self.write_u8(0);
        }
    }

    pub fn write_kv_list(&mut self, items: &[(String, String)]) {
        self.write_len(items.len());
        for (k, v) in items {
            self.write_str(k);
            self.write_str(v);
        }
    }

    pub fn write_control_state(&mut self, cs: &FyreControlState) {
        match cs {
            FyreControlState::None => self.write_u8(0),
            FyreControlState::Text { value, selection_start, selection_end } => {
                self.write_u8(1);
                self.write_str(value);
                self.write_opt_i32(*selection_start);
                self.write_opt_i32(*selection_end);
            }
            FyreControlState::Checked(b) => {
                self.write_u8(2);
                self.write_bool(*b);
            }
            FyreControlState::Selection(items) => {
                self.write_u8(3);
                self.write_str_list(items);
            }
            FyreControlState::Numeric { value, min, max, step } => {
                self.write_u8(4);
                self.write_f64(*value);
                self.write_opt_f64(*min);
                self.write_opt_f64(*max);
                self.write_opt_f64(*step);
            }
            FyreControlState::Date(s) => {
                self.write_u8(5);
                self.write_str(s);
            }
            FyreControlState::MultiDate(items) => {
                self.write_u8(6);
                self.write_str_list(items);
            }
            FyreControlState::Color(s) => {
                self.write_u8(7);
                self.write_str(s);
            }
        }
    }

    /// Iterative pre-order subtree encoding (zero recursion, safe to 2,000+ depth).
    pub fn write_subtree_node(&mut self, root: &WireSubtreeNode) {
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            self.write_u64(n.id);
            self.write_u8(n.kind as u8);
            self.write_str(&n.tag_name);
            self.write_str(&n.text_value);
            self.write_kv_list(&n.attributes);
            self.write_control_state(&n.control_state);
            self.write_u32(n.interaction_states);
            self.write_opt_str_list(n.resolved_style_statements.as_deref());
            self.write_len(n.children.len());
            for child in n.children.iter().rev() {
                stack.push(child);
            }
        }
    }

    pub fn write_render_op(&mut self, op: &WireRenderOp) {
        match op {
            WireRenderOp::ResetDocument(r) => {
                self.write_u8(0);
                self.write_subtree_node(r);
            }
            WireRenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                self.write_u8(1);
                self.write_u64(*parent_id);
                self.write_opt_u64(*previous_sibling_id);
                self.write_subtree_node(node);
            }
            WireRenderOp::RemoveNode(id) => {
                self.write_u8(2);
                self.write_u64(*id);
            }
            WireRenderOp::SetAttribute { node_id, name, value } => {
                self.write_u8(3);
                self.write_u64(*node_id);
                self.write_str(name);
                self.write_str(value);
            }
            WireRenderOp::RemoveAttribute { node_id, name } => {
                self.write_u8(4);
                self.write_u64(*node_id);
                self.write_str(name);
            }
            WireRenderOp::SetText { node_id, text } => {
                self.write_u8(5);
                self.write_u64(*node_id);
                self.write_str(text);
            }
            WireRenderOp::SetControlState { node_id, state } => {
                self.write_u8(6);
                self.write_u64(*node_id);
                self.write_control_state(state);
            }
            WireRenderOp::SetFocus(id) => {
                self.write_u8(7);
                self.write_opt_u64(*id);
            }
            WireRenderOp::SetInteractionStates { node_id, states } => {
                self.write_u8(8);
                self.write_u64(*node_id);
                self.write_u32(*states);
            }
            WireRenderOp::ScrollTo { node_id, x, y, animated } => {
                self.write_u8(9);
                self.write_u64(*node_id);
                self.write_f64(*x);
                self.write_f64(*y);
                self.write_bool(*animated);
            }
            WireRenderOp::ScrollIntoView { node_id, anchor, animated } => {
                self.write_u8(10);
                self.write_u64(*node_id);
                self.write_u8(*anchor);
                self.write_bool(*animated);
            }
            WireRenderOp::SetResolvedStyles { node_id, statements } => {
                self.write_u8(11);
                self.write_u64(*node_id);
                self.write_opt_str_list(statements.as_deref());
            }
            WireRenderOp::SetInternedStyles { node_id, indices } => {
                self.write_u8(12);
                self.write_u64(*node_id);
                self.write_len(indices.len());
                for &idx in indices {
                    self.write_u32(idx);
                }
            }
        }
    }

    pub fn write_render_commit(&mut self, commit: &WireRenderCommit) {
        self.write_u32(WIRE_MAGIC);
        self.write_u64(commit.tab_id);
        self.write_u64(commit.sequence);
        self.write_u64(commit.timestamp_ns);
        self.write_str_list(&commit.style_table);
        self.write_len(commit.ops.len());
        for op in &commit.ops {
            self.write_render_op(op);
        }
    }

    pub fn write_navigation_event(&mut self, ev: &WireNavigationEvent) {
        self.write_u64(ev.tab_id);
        self.write_u8(ev.kind as u8);
        self.write_str(&ev.url);
        self.write_opt_str(ev.title.as_deref());
        self.write_i32(ev.entry_index);
        self.write_str(&ev.entry_key);
        self.write_u8(ev.presentation_hint as u8);
    }

    pub fn write_client_profile(&mut self, p: &WireClientProfile) {
        self.write_str(&p.dialect);
        self.write_str(&p.media_type);
        self.write_kv_list(&p.params);
    }

    pub fn write_dialect_capabilities(&mut self, c: &WireDialectCapabilities) {
        self.write_str(&c.dialect);
        self.write_str_list(&c.supported_elements);
        self.write_str_list(&c.supported_modifiers);
        self.write_bool(c.has_signature_probe);
    }

    pub fn write_input_event(&mut self, ev: &FyreInputEvent) {
        match ev {
            FyreInputEvent::Activate { node_id } => {
                self.write_u8(0);
                self.write_u64(node_id.0);
            }
            FyreInputEvent::EditControl { node_id, state } => {
                self.write_u8(1);
                self.write_u64(node_id.0);
                self.write_control_state(state);
            }
            FyreInputEvent::Key { node_id, key, code, is_down, modifiers } => {
                self.write_u8(2);
                self.write_opt_u64(node_id.map(|id| id.0));
                self.write_str(key);
                self.write_str(code);
                self.write_bool(*is_down);
                self.write_u32(*modifiers);
            }
            FyreInputEvent::Ime { node_id, phase, text } => {
                self.write_u8(3);
                self.write_u64(node_id.0);
                self.write_u8(*phase as u8);
                self.write_str(text);
            }
            FyreInputEvent::Focus { node_id } => {
                self.write_u8(4);
                self.write_opt_u64(node_id.map(|id| id.0));
            }
            FyreInputEvent::Hover { node_id, is_hovering } => {
                self.write_u8(5);
                self.write_u64(node_id.0);
                self.write_bool(*is_hovering);
            }
            FyreInputEvent::CustomEvent { node_id, name, detail_json } => {
                self.write_u8(6);
                self.write_u64(node_id.0);
                self.write_str(name);
                self.write_opt_str(detail_json.as_deref());
            }
            FyreInputEvent::AttributeMutation {
                node_id,
                name,
                value,
                event_name,
                detail_json,
            } => {
                self.write_u8(7);
                self.write_u64(node_id.0);
                self.write_str(name);
                self.write_opt_str(value.as_deref());
                self.write_str(event_name);
                self.write_opt_str(detail_json.as_deref());
            }
        }
    }

    pub fn write_dialog_request(&mut self, req: &WireDialogRequest) {
        self.write_u64(req.id);
        self.write_u64(req.tab_id);
        self.write_u8(req.kind);
        self.write_str(&req.message);
        self.write_str(&req.default_text);
    }

    pub fn write_dialog_response(&mut self, resp: &WireDialogResponse) {
        self.write_bool(resp.accepted);
        self.write_opt_str(resp.text.as_deref());
    }

    pub fn write_navigation_failure(&mut self, fail: &FyreNavigationFailure) {
        self.write_u64(fail.tab_id.0);
        self.write_str(&fail.url);
        self.write_str(&fail.message);
        self.write_opt_i32(fail.status_code);
        self.write_bool(fail.is_offline);
    }

    pub fn write_connection_state(&mut self, tab_id: u64, state: &FyreConnectionState) {
        match state {
            FyreConnectionState::Launch => self.write_u8(0),
            FyreConnectionState::Connecting => self.write_u8(1),
            FyreConnectionState::Connected => self.write_u8(2),
            FyreConnectionState::Disconnected { reason } => {
                self.write_u8(3);
                self.write_opt_str(reason.as_deref());
            }
            FyreConnectionState::Error { status_code, message, failed_url } => {
                self.write_u8(4);
                self.write_navigation_failure(&FyreNavigationFailure {
                    tab_id: FyreTabId(tab_id),
                    url: failed_url.clone().unwrap_or_default(),
                    message: message.clone(),
                    status_code: status_code.map(i32::from),
                    is_offline: false,
                });
            }
        }
    }

    pub fn write_font_face(&mut self, ff: &FyreFontFacePayload) {
        self.write_str(&ff.family);
        self.write_opt_str(ff.source_url.as_deref());
        self.write_u16(ff.weight);
        self.write_u8(ff.style as u8);
        self.write_u8(ff.display as u8);
        self.write_opt_str(ff.data.as_deref());
        self.write_opt_str(ff.file_extension.as_deref());
    }

    pub fn write_css_env(&mut self, env: &FyreCssEnv) {
        self.write_f64(env.safe_area_top);
        self.write_f64(env.safe_area_bottom);
        self.write_f64(env.safe_area_leading);
        self.write_f64(env.safe_area_trailing);
        self.write_f64(env.keyboard_inset_bottom);
        self.write_f64(env.preferred_text_scale);
    }

    pub fn write_user_preferences(&mut self, prefs: &FyreUserPreferences) {
        self.write_u8(prefs.color_scheme.wire_u8());
        self.write_bool(prefs.reduced_motion);
        self.write_bool(prefs.high_contrast);
    }

    pub fn write_reachability(&mut self, r: &FyreReachabilityState) {
        self.write_bool(r.is_connected);
        self.write_bool(r.is_expensive);
        self.write_bool(r.is_constrained);
        self.write_str(&r.interface_kind);
    }

    pub fn write_element_definition_spec(&mut self, spec: &FyreElementDefinitionSpec) {
        self.write_str(&spec.tag_name);
        self.write_str_list(&spec.observed_attributes);
        self.write_bool(spec.form_associated);
        self.write_u8(spec.control_state_schema as u8);
        self.write_str(&spec.default_aria_role);
        self.write_str_list(&spec.template_slots);
        self.write_bool(spec.context_specific_modifiers);
        self.write_str_list(&spec.js_properties);
        self.write_str_list(&spec.js_methods);
        self.write_str_list(&spec.dispatched_events);
    }

    pub fn write_dialect_manifest(&mut self, m: &FyreDialectManifest) {
        self.write_u32(WIRE_MAGIC);
        self.write_str(&m.dialect);
        self.write_str(&m.content_type);
        self.write_str(&m.vss_media_type);
        self.write_len(m.elements.len());
        for el in &m.elements {
            self.write_element_definition_spec(el);
        }
        self.write_str_list(&m.modifiers);
        self.write_str_list(&m.native_functions);
        self.write_str_list(&m.capability_ids);
    }

    pub fn write_devtools_options(&mut self, opts: &FyreDevToolsOptions) {
        self.write_bool(opts.enabled);
        self.write_str(&opts.host);
        self.write_u16(opts.port);
        self.write_bool(opts.enable_mcp);
        self.write_u16(opts.mcp_port);
    }

    pub fn write_vss_resolve_request(&mut self, req: &WireVssResolveRequest) {
        self.write_u32(WIRE_MAGIC);
        self.write_subtree_node(&req.root);
        self.write_len(req.stylesheets.len());
        for s in &req.stylesheets {
            self.write_str(&s.url);
            self.write_opt_str(s.content_type.as_deref());
            self.write_str(&s.body);
        }
        self.write_len(req.registry.len());
        for (k, s) in &req.registry {
            self.write_str(k);
            self.write_str(&s.url);
            self.write_opt_str(s.content_type.as_deref());
            self.write_str(&s.body);
        }
        self.write_len(req.inline_blocks.len());
        for (mt, body) in &req.inline_blocks {
            self.write_opt_str(mt.as_deref());
            self.write_str(body);
        }
        self.write_f64(req.viewport_width);
        self.write_f64(req.viewport_height);
        self.write_f64(req.scale_factor);
        self.write_u8(req.color_scheme.wire_u8());
        self.write_bool(req.reduced_motion);
        self.write_bool(req.high_contrast);
        if let Some(ref prof) = req.profile {
            self.write_u8(1);
            self.write_client_profile(prof);
        } else {
            self.write_u8(0);
        }
        self.write_dialect_capabilities(&req.capabilities);
    }
}

// ============================================================================
// Little-Endian Binary Reader
// ============================================================================

pub struct WireReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self.pos.checked_add(n).ok_or(WireError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(WireError::UnexpectedEof);
        }
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn read_u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_bool(&mut self) -> Result<bool, WireError> {
        Ok(self.read_u8()? != 0)
    }

    pub fn read_u16(&mut self) -> Result<u16, WireError> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    pub fn read_u32(&mut self) -> Result<u32, WireError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_i32(&mut self) -> Result<i32, WireError> {
        let b = self.take(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    pub fn read_u64(&mut self) -> Result<u64, WireError> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    pub fn read_f64(&mut self) -> Result<f64, WireError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    fn read_count(&mut self) -> Result<usize, WireError> {
        let n = usize::try_from(self.read_u32()?).map_err(|_| WireError::LimitExceeded)?;
        if n > MAX_LIST_ITEMS { Err(WireError::LimitExceeded) } else { Ok(n) }
    }

    pub fn read_str(&mut self) -> Result<String, WireError> {
        let len = usize::try_from(self.read_u32()?).map_err(|_| WireError::LimitExceeded)?;
        if len > MAX_STRING_BYTES {
            return Err(WireError::LimitExceeded);
        }
        Ok(std::str::from_utf8(self.take(len)?).map_err(|_| WireError::InvalidUtf8)?.to_owned())
    }

    pub fn read_opt_str(&mut self) -> Result<Option<String>, WireError> {
        if self.read_u8()? == 0 { Ok(None) } else { Ok(Some(self.read_str()?)) }
    }

    pub fn read_opt_u64(&mut self) -> Result<Option<u64>, WireError> {
        if self.read_u8()? == 0 { Ok(None) } else { Ok(Some(self.read_u64()?)) }
    }

    pub fn read_opt_i32(&mut self) -> Result<Option<i32>, WireError> {
        if self.read_u8()? == 0 { Ok(None) } else { Ok(Some(self.read_i32()?)) }
    }

    pub fn read_opt_f64(&mut self) -> Result<Option<f64>, WireError> {
        if self.read_u8()? == 0 { Ok(None) } else { Ok(Some(self.read_f64()?)) }
    }

    pub fn read_str_list(&mut self) -> Result<Vec<String>, WireError> {
        let n = self.read_count()?;
        let mut out = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            out.push(self.read_str()?);
        }
        Ok(out)
    }

    pub fn read_opt_str_list(&mut self) -> Result<Option<Vec<String>>, WireError> {
        if self.read_u8()? == 0 { Ok(None) } else { Ok(Some(self.read_str_list()?)) }
    }

    pub fn read_kv_list(&mut self) -> Result<Vec<(String, String)>, WireError> {
        let n = self.read_count()?;
        let mut out = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            let k = self.read_str()?;
            let v = self.read_str()?;
            out.push((k, v));
        }
        Ok(out)
    }

    pub fn read_control_state(&mut self) -> Result<FyreControlState, WireError> {
        match self.read_u8()? {
            0 => Ok(FyreControlState::None),
            1 => Ok(FyreControlState::Text {
                value: self.read_str()?,
                selection_start: self.read_opt_i32()?,
                selection_end: self.read_opt_i32()?,
            }),
            2 => Ok(FyreControlState::Checked(self.read_bool()?)),
            3 => Ok(FyreControlState::Selection(self.read_str_list()?)),
            4 => Ok(FyreControlState::Numeric {
                value: self.read_f64()?,
                min: self.read_opt_f64()?,
                max: self.read_opt_f64()?,
                step: self.read_opt_f64()?,
            }),
            5 => Ok(FyreControlState::Date(self.read_str()?)),
            6 => Ok(FyreControlState::MultiDate(self.read_str_list()?)),
            7 => Ok(FyreControlState::Color(self.read_str()?)),
            _ => Err(WireError::InvalidTag),
        }
    }

    /// Iterative pre-order subtree decoder (zero recursion, safe at 2,000+ depth)
    /// enforcing intra-subtree duplicate-ID / DAG rejection (`SPEC.md` §4.4).
    pub fn read_subtree_node(&mut self) -> Result<WireSubtreeNode, WireError> {
        struct Frame {
            node: WireSubtreeNode,
            expected: usize,
        }
        let mut stack: Vec<Frame> = Vec::new();
        let mut seen_ids: HashSet<u64> = HashSet::new();
        let mut read_count = 0usize;
        loop {
            read_count += 1;
            if read_count > MAX_TREE_NODES {
                return Err(WireError::LimitExceeded);
            }
            let id = self.read_u64()?;
            if id != 0 && !seen_ids.insert(id) {
                return Err(WireError::DuplicateNodeId(id));
            }
            let kind = WireNodeKind::from_u8(self.read_u8()?)?;
            let tag_name = self.read_str()?;
            let text_value = self.read_str()?;
            let attributes = self.read_kv_list()?;
            let control_state = self.read_control_state()?;
            let interaction_states = self.read_u32()?;
            let resolved_style_statements = self.read_opt_str_list()?;
            let child_count = self.read_count()?;
            let node = WireSubtreeNode {
                id,
                kind,
                tag_name,
                text_value,
                attributes,
                control_state,
                interaction_states,
                resolved_style_statements,
                children: Vec::with_capacity(child_count.min(4096)),
            };
            if child_count > 0 {
                stack.push(Frame { node, expected: child_count });
                continue;
            }
            let mut completed = node;
            loop {
                let Some(top) = stack.last_mut() else {
                    return Ok(completed);
                };
                top.node.children.push(completed);
                if top.node.children.len() < top.expected {
                    break;
                }
                completed = stack.pop().expect("checked non-empty").node;
            }
        }
    }

    pub fn read_render_op(&mut self) -> Result<WireRenderOp, WireError> {
        match self.read_u8()? {
            0 => Ok(WireRenderOp::ResetDocument(self.read_subtree_node()?)),
            1 => Ok(WireRenderOp::InsertSubtree {
                parent_id: self.read_u64()?,
                previous_sibling_id: self.read_opt_u64()?,
                node: self.read_subtree_node()?,
            }),
            2 => Ok(WireRenderOp::RemoveNode(self.read_u64()?)),
            3 => Ok(WireRenderOp::SetAttribute {
                node_id: self.read_u64()?,
                name: self.read_str()?,
                value: self.read_str()?,
            }),
            4 => Ok(WireRenderOp::RemoveAttribute {
                node_id: self.read_u64()?,
                name: self.read_str()?,
            }),
            5 => Ok(WireRenderOp::SetText { node_id: self.read_u64()?, text: self.read_str()? }),
            6 => Ok(WireRenderOp::SetControlState {
                node_id: self.read_u64()?,
                state: self.read_control_state()?,
            }),
            7 => Ok(WireRenderOp::SetFocus(self.read_opt_u64()?)),
            8 => Ok(WireRenderOp::SetInteractionStates {
                node_id: self.read_u64()?,
                states: self.read_u32()?,
            }),
            9 => Ok(WireRenderOp::ScrollTo {
                node_id: self.read_u64()?,
                x: self.read_f64()?,
                y: self.read_f64()?,
                animated: self.read_bool()?,
            }),
            10 => Ok(WireRenderOp::ScrollIntoView {
                node_id: self.read_u64()?,
                anchor: self.read_u8()?,
                animated: self.read_bool()?,
            }),
            11 => Ok(WireRenderOp::SetResolvedStyles {
                node_id: self.read_u64()?,
                statements: self.read_opt_str_list()?,
            }),
            12 => {
                let node_id = self.read_u64()?;
                let n = self.read_count()?;
                let mut indices = Vec::with_capacity(n.min(4096));
                for _ in 0..n {
                    indices.push(self.read_u32()?);
                }
                Ok(WireRenderOp::SetInternedStyles { node_id, indices })
            }
            _ => Err(WireError::InvalidTag),
        }
    }

    pub fn read_render_commit(&mut self) -> Result<WireRenderCommit, WireError> {
        if self.read_u32()? != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let tab_id = self.read_u64()?;
        let sequence = self.read_u64()?;
        let timestamp_ns = self.read_u64()?;
        let style_table = self.read_str_list()?;
        let n = self.read_count()?;
        let mut ops = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            ops.push(self.read_render_op()?);
        }
        Ok(WireRenderCommit { tab_id, sequence, timestamp_ns, style_table, ops })
    }

    pub fn read_input_event(&mut self) -> Result<FyreInputEvent, WireError> {
        match self.read_u8()? {
            0 => Ok(FyreInputEvent::Activate { node_id: FyreNodeId(self.read_u64()?) }),
            1 => Ok(FyreInputEvent::EditControl {
                node_id: FyreNodeId(self.read_u64()?),
                state: self.read_control_state()?,
            }),
            2 => Ok(FyreInputEvent::Key {
                node_id: self.read_opt_u64()?.map(FyreNodeId),
                key: self.read_str()?,
                code: self.read_str()?,
                is_down: self.read_bool()?,
                modifiers: self.read_u32()?,
            }),
            3 => Ok(FyreInputEvent::Ime {
                node_id: FyreNodeId(self.read_u64()?),
                phase: FyreImePhase::from_u8(self.read_u8()?).ok_or(WireError::InvalidTag)?,
                text: self.read_str()?,
            }),
            4 => Ok(FyreInputEvent::Focus { node_id: self.read_opt_u64()?.map(FyreNodeId) }),
            5 => Ok(FyreInputEvent::Hover {
                node_id: FyreNodeId(self.read_u64()?),
                is_hovering: self.read_bool()?,
            }),
            6 => Ok(FyreInputEvent::CustomEvent {
                node_id: FyreNodeId(self.read_u64()?),
                name: self.read_str()?,
                detail_json: self.read_opt_str()?,
            }),
            7 => Ok(FyreInputEvent::AttributeMutation {
                node_id: FyreNodeId(self.read_u64()?),
                name: self.read_str()?,
                value: self.read_opt_str()?,
                event_name: self.read_str()?,
                detail_json: self.read_opt_str()?,
            }),
            _ => Err(WireError::InvalidTag),
        }
    }

    pub fn read_navigation_event(&mut self) -> Result<WireNavigationEvent, WireError> {
        let tab_id = self.read_u64()?;
        let kind = FyreNavigationKind::from_u8(self.read_u8()?);
        let url = self.read_str()?;
        let title = self.read_opt_str()?;
        let entry_index = self.read_i32()?;
        let entry_key = self.read_str()?;
        let presentation_hint = FyrePresentationHint::from_u8(self.read_u8()?);
        Ok(WireNavigationEvent { tab_id, kind, url, title, entry_index, entry_key, presentation_hint })
    }

    pub fn read_navigation_failure(&mut self) -> Result<FyreNavigationFailure, WireError> {
        Ok(FyreNavigationFailure {
            tab_id: FyreTabId(self.read_u64()?),
            url: self.read_str()?,
            message: self.read_str()?,
            status_code: self.read_opt_i32()?,
            is_offline: self.read_bool()?,
        })
    }

    pub fn read_dialog_request(&mut self) -> Result<WireDialogRequest, WireError> {
        Ok(WireDialogRequest {
            id: self.read_u64()?,
            tab_id: self.read_u64()?,
            kind: self.read_u8()?,
            message: self.read_str()?,
            default_text: self.read_str()?,
        })
    }

    pub fn read_connection_state(&mut self) -> Result<FyreConnectionState, WireError> {
        match self.read_u8()? {
            0 => Ok(FyreConnectionState::Launch),
            1 => Ok(FyreConnectionState::Connecting),
            2 => Ok(FyreConnectionState::Connected),
            3 => Ok(FyreConnectionState::Disconnected { reason: self.read_opt_str()? }),
            4 => {
                let fail = self.read_navigation_failure()?;
                Ok(FyreConnectionState::Error {
                    status_code: fail.status_code.and_then(|c| u16::try_from(c).ok()),
                    message: fail.message,
                    failed_url: (!fail.url.is_empty()).then_some(fail.url),
                })
            }
            _ => Err(WireError::InvalidTag),
        }
    }

    pub fn read_console_event(&mut self) -> Result<FyreConsoleMessage, WireError> {
        let level = FyreConsoleLevel::from_u8(self.read_u8()?);
        let message = self.read_str()?;
        Ok(FyreConsoleMessage { level, message })
    }

    pub fn read_font_face(&mut self) -> Result<FyreFontFacePayload, WireError> {
        Ok(FyreFontFacePayload {
            family: self.read_str()?,
            source_url: self.read_opt_str()?,
            weight: self.read_u16()?,
            style: FyreFontStyle::from_u8(self.read_u8()?),
            display: FyreFontDisplay::from_u8(self.read_u8()?),
            data: self.read_opt_str()?,
            file_extension: self.read_opt_str()?,
        })
    }

    pub fn read_element_definition_spec(&mut self) -> Result<FyreElementDefinitionSpec, WireError> {
        let tag_name = self.read_str()?;
        let observed_attributes = self.read_str_list()?;
        let form_associated = self.read_bool()?;
        let control_state_schema =
            FyreControlStateSchema::from_u8(self.read_u8()?).ok_or(WireError::InvalidTag)?;
        let default_aria_role = self.read_str()?;
        let template_slots = self.read_str_list()?;
        let context_specific_modifiers = self.read_bool()?;
        let js_properties = self.read_str_list()?;
        let js_methods = self.read_str_list()?;
        let dispatched_events = self.read_str_list()?;
        Ok(FyreElementDefinitionSpec {
            tag_name,
            observed_attributes,
            form_associated,
            control_state_schema,
            default_aria_role,
            template_slots,
            context_specific_modifiers,
            js_properties,
            js_methods,
            dispatched_events,
        })
    }

    pub fn read_dialect_manifest(&mut self) -> Result<FyreDialectManifest, WireError> {
        if self.read_u32()? != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let dialect = self.read_str()?;
        let content_type = self.read_str()?;
        let vss_media_type = self.read_str()?;
        let elem_count = self.read_count()?;
        let mut elements = Vec::with_capacity(elem_count.min(4096));
        for _ in 0..elem_count {
            elements.push(self.read_element_definition_spec()?);
        }
        let modifiers = self.read_str_list()?;
        let native_functions = self.read_str_list()?;
        let capability_ids = self.read_str_list()?;
        Ok(FyreDialectManifest {
            dialect,
            content_type,
            vss_media_type,
            elements,
            modifiers,
            native_functions,
            capability_ids,
        })
    }

    pub fn read_devtools_info(&mut self) -> Result<FyreDevToolsInfo, WireError> {
        Ok(FyreDevToolsInfo {
            active: self.read_bool()?,
            inspector_url: self.read_str()?,
            frontend_url: self.read_str()?,
            mcp_url: self.read_str()?,
            port: self.read_u16()?,
        })
    }

    pub fn read_client_profile(&mut self) -> Result<WireClientProfile, WireError> {
        Ok(WireClientProfile {
            dialect: self.read_str()?,
            media_type: self.read_str()?,
            params: self.read_kv_list()?,
        })
    }

    pub fn read_envelope_root(&mut self) -> Result<WireSubtreeNode, WireError> {
        self.read_subtree_node()
    }

    fn read_font_faces(&mut self) -> Result<Vec<FyreFontFacePayload>, WireError> {
        let n = self.read_count()?;
        let mut out = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            out.push(self.read_font_face()?);
        }
        Ok(out)
    }

    fn read_vss_diagnostics(&mut self) -> Result<Vec<WireVssDiagnostic>, WireError> {
        let n = self.read_count()?;
        let mut out = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            out.push(WireVssDiagnostic { severity: self.read_u8()?, message: self.read_str()? });
        }
        Ok(out)
    }

    pub fn read_vss_parsed_summary(&mut self) -> Result<WireVssParsedSummary, WireError> {
        if self.read_u32()? != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let _item_count = self.read_u32()?;
        let total_rules = self.read_u32()?;
        let font_faces = self.read_font_faces()?;
        let diagnostics = self.read_vss_diagnostics()?;
        Ok(WireVssParsedSummary { total_rules, font_faces, diagnostics })
    }

    pub fn read_vss_inline_style(&mut self) -> Result<WireVssInlineStyle, WireError> {
        if self.read_u32()? != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let custom_properties = self.read_kv_list()?;
        let n = self.read_count()?;
        let mut statements = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            match self.read_u8()? {
                0 => statements.push(WireVssStatement::Reset),
                1 => statements.push(WireVssStatement::Modifier(self.read_str()?)),
                _ => return Err(WireError::InvalidTag),
            }
        }
        let diagnostics = self.read_vss_diagnostics()?;
        Ok(WireVssInlineStyle { custom_properties, statements, diagnostics })
    }

    pub fn read_vss_resolve_result(&mut self) -> Result<WireVssResolveResult, WireError> {
        if self.read_u32()? != WIRE_MAGIC {
            return Err(WireError::InvalidMagic);
        }
        let style_table = self.read_str_list()?;
        let map_n = self.read_count()?;
        let mut node_style_indices = BTreeMap::new();
        for _ in 0..map_n {
            let nid = self.read_u64()?;
            let idx_n = self.read_count()?;
            let mut indices = Vec::with_capacity(idx_n.min(4096));
            for _ in 0..idx_n {
                indices.push(self.read_u32()?);
            }
            node_style_indices.insert(nid, indices);
        }
        let font_faces = self.read_font_faces()?;
        let diagnostics = self.read_vss_diagnostics()?;
        Ok(WireVssResolveResult { style_table, node_style_indices, font_faces, diagnostics })
    }

    pub fn read_tab_history(&mut self) -> Result<WireTabHistory, WireError> {
        let current_index = self.read_i32()?;
        let _base_index = self.read_i32()?;
        let urls = self.read_str_list()?;
        Ok(WireTabHistory { current_index, urls })
    }
}

#[must_use]
pub fn encode_client_profile(profile: &WireClientProfile) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_client_profile(profile);
    w.into_bytes()
}

#[must_use]
pub fn encode_subtree_node(node: &WireSubtreeNode) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_subtree_node(node);
    w.into_bytes()
}

#[must_use]
pub fn encode_render_commit(commit: &RenderCommit) -> Vec<u8> {
    let mut w = WireWriter::new();
    let wire = WireRenderCommit::from_fyre(commit);
    w.write_render_commit(&wire);
    w.into_bytes()
}

pub fn decode_render_commit(bytes: &[u8]) -> Result<RenderCommit, WireError> {
    let mut r = WireReader::new(bytes);
    Ok(r.read_render_commit()?.to_fyre())
}

#[must_use]
pub fn encode_input_event(ev: &FyreInputEvent) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_input_event(ev);
    w.into_bytes()
}

pub fn decode_input_event(bytes: &[u8]) -> Result<FyreInputEvent, WireError> {
    let mut r = WireReader::new(bytes);
    r.read_input_event()
}

#[must_use]
pub fn encode_dialect_manifest(m: &FyreDialectManifest) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_dialect_manifest(m);
    w.into_bytes()
}

pub fn decode_dialect_manifest(bytes: &[u8]) -> Result<FyreDialectManifest, WireError> {
    let mut r = WireReader::new(bytes);
    r.read_dialect_manifest()
}

#[must_use]
pub fn encode_ops_list(ops: &[WireRenderOp]) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_len(ops.len());
    for op in ops {
        w.write_render_op(op);
    }
    w.into_bytes()
}
