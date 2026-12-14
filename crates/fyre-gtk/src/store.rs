//! Reactive O(1) document store (`FyreNodeStore`), fine-grained node records (`FyreNode`),
//! and immutable back-stack snapshots (`FyreNodeSnapshot`) (`SPEC.md` §4).
//!
//! Guarantees:
//! - Atomic `RenderCommit` application (all 13 `RenderOp`s)
//! - Strict sequence validation (`sequence == 0` rejected, `u64::MAX -> 1` wraparound,
//!   sequence gap -> `FYRE-BRIDGE-001` + `resync_required`)
//! - Iterative DFS insertion, teardown, and snapshot cloning safe at 2,000+ depth
//! - O(N) intra-subtree duplicate-ID and DAG cycle rejection (`FYRE-BRIDGE-001`)
//! - `shrink_if_needed()` for memory pressure handling

use std::collections::{BTreeMap, HashMap, HashSet};

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId, FyreNodeKind,
    FyreScrollAnchor, FyreSubtreeNode, RenderCommit, RenderOp, diag_codes,
};

/// Pending scroll command produced by `RenderOp::ScrollTo` or `RenderOp::ScrollIntoView`.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingScrollCommand {
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
}

/// Result of attempting to apply a [`RenderCommit`] to [`FyreNodeStore`].
#[derive(Debug, Clone, Default)]
pub struct CommitApplyReport {
    pub applied: bool,
    pub resync_required: bool,
    pub dirty_nodes: Vec<FyreNodeId>,
    pub removed_nodes: Vec<FyreNodeId>,
    pub focus_changed: bool,
    pub scroll_commands: Vec<PendingScrollCommand>,
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// Fine-grained reactive DOM/VML node inside [`FyreNodeStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct FyreNode {
    pub id: FyreNodeId,
    pub kind: FyreNodeKind,
    pub tag: String,
    pub text: String,
    pub attributes: BTreeMap<String, String>,
    pub control_state: Option<FyreControlState>,
    pub interaction_states: FyreInteractionStates,
    pub resolved_styles: Vec<String>,
    pub parent_id: Option<FyreNodeId>,
    pub child_ids: Vec<FyreNodeId>,
    /// Monotonic revision bumped only when this node changes (enables fine-grained widget diffing).
    pub version: u64,
    /// Style cache invalidation revision bumped when `resolved_styles`, `style`, or attributes change.
    pub style_version: u64,
}

impl FyreNode {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    #[must_use]
    pub fn inline_style(&self) -> Option<&str> {
        self.attr("style")
    }

    #[must_use]
    pub fn node_summary(&self) -> String {
        match self.kind {
            FyreNodeKind::Element => format!("<{}#{}>", self.tag, self.id.0),
            FyreNodeKind::Text => format!("#text#{}", self.id.0),
            FyreNodeKind::Fragment => format!("#fragment#{}", self.id.0),
        }
    }
}

/// Immutable frozen snapshot of a document tree used for back-stack transitions (`SPEC.md` §4.1 & §9.1).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreNodeSnapshot {
    pub url: String,
    pub title: Option<String>,
    pub root: FyreSubtreeNode,
}

/// O(1) reactive document store mirroring atomic [`RenderCommit`] mutations.
#[derive(Debug, Clone, Default)]
pub struct FyreNodeStore {
    root_id: Option<FyreNodeId>,
    nodes: HashMap<FyreNodeId, FyreNode>,
    focused_node_id: Option<FyreNodeId>,
    last_applied_sequence: u64,
    next_version: u64,
    document_generation: u64,
}

impl FyreNodeStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn root_id(&self) -> Option<FyreNodeId> {
        self.root_id
    }

    #[must_use]
    pub fn node(&self, id: FyreNodeId) -> Option<&FyreNode> {
        self.nodes.get(&id)
    }

    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root_id.is_none() || self.nodes.is_empty()
    }

    #[must_use]
    pub const fn focused_node_id(&self) -> Option<FyreNodeId> {
        self.focused_node_id
    }

    #[must_use]
    pub const fn last_applied_sequence(&self) -> u64 {
        self.last_applied_sequence
    }

    /// Monotonic counter incremented on every `RenderOp::ResetDocument`.
    #[must_use]
    pub const fn document_generation(&self) -> u64 {
        self.document_generation
    }

    /// Monotonic counter incremented on every node mutation inside the store.
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.next_version
    }

    /// Resets sequence tracking so the next fresh `ResetDocument` resync commit is accepted.
    pub fn reset_sequence_for_resync(&mut self) {
        self.last_applied_sequence = 0;
    }

    /// Collects concatenated descendant text content iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn text_content(&self, node_id: FyreNodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![node_id];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.get(&id) {
                if node.kind == FyreNodeKind::Text {
                    out.push_str(&node.text);
                }
                for &child in node.child_ids.iter().rev() {
                    stack.push(child);
                }
            }
        }
        out
    }

    /// Finds the first element node whose XML `id` attribute matches `xml_id`.
    #[must_use]
    pub fn find_by_xml_id(&self, xml_id: &str) -> Option<FyreNodeId> {
        let root = self.root_id?;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.get(&id) {
                if node.kind == FyreNodeKind::Element && node.attr("id") == Some(xml_id) {
                    return Some(id);
                }
                for &child in node.child_ids.iter().rev() {
                    stack.push(child);
                }
            }
        }
        None
    }

    /// Captures an immutable [`FyreNodeSnapshot`] iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn capture_snapshot(&self, url: impl Into<String>, title: Option<String>) -> Option<FyreNodeSnapshot> {
        let root = self.export_subtree(self.root_id?)?;
        Some(FyreNodeSnapshot { url: url.into(), title, root })
    }

    /// Exports any node and its descendants as a [`FyreSubtreeNode`] iteratively (zero recursion).
    #[must_use]
    pub fn export_subtree(&self, start_id: FyreNodeId) -> Option<FyreSubtreeNode> {
        if !self.nodes.contains_key(&start_id) {
            return None;
        }
        enum Task {
            Visit(FyreNodeId),
            Build(FyreNodeId, usize),
        }
        let mut stack = vec![Task::Visit(start_id)];
        let mut built: Vec<FyreSubtreeNode> = Vec::new();
        while let Some(task) = stack.pop() {
            match task {
                Task::Visit(id) => {
                    let Some(node) = self.nodes.get(&id) else { continue };
                    let valid_children: Vec<FyreNodeId> = node
                        .child_ids
                        .iter()
                        .copied()
                        .filter(|cid| self.nodes.contains_key(cid))
                        .collect();
                    stack.push(Task::Build(id, valid_children.len()));
                    for cid in valid_children.into_iter().rev() {
                        stack.push(Task::Visit(cid));
                    }
                }
                Task::Build(id, count) => {
                    let children = built.split_off(built.len() - count);
                    if let Some(node) = self.nodes.get(&id) {
                        built.push(FyreSubtreeNode {
                            id: node.id,
                            kind: node.kind,
                            tag: node.tag.clone(),
                            text: node.text.clone(),
                            attributes: node.attributes.clone(),
                            children,
                            inline_style: node.attributes.get("style").cloned(),
                            resolved_styles: node.resolved_styles.clone(),
                            control_state: node.control_state.clone(),
                            interaction_states: node.interaction_states,
                        });
                    }
                }
            }
        }
        built.pop()
    }

    /// Shrinks backing hash map capacity after major tree teardown or memory pressure (`SPEC.md` §4.4).
    pub fn shrink_if_needed(&mut self) {
        if self.nodes.capacity() > self.nodes.len().saturating_mul(2).max(64) {
            self.nodes.shrink_to_fit();
        }
    }

    /// Optimistically updates an attribute locally (e.g. `$binding` before host round-trip).
    pub fn set_local_attribute(&mut self, node_id: FyreNodeId, name: String, value: Option<String>) {
        self.next_version = self.next_version.saturating_add(1);
        let ver = self.next_version;
        if let Some(node) = self.nodes.get_mut(&node_id) {
            if let Some(v) = value {
                node.attributes.insert(name, v);
            } else {
                node.attributes.remove(&name);
            }
            node.version = ver;
            node.style_version = ver;
        }
    }

    /// Optimistically updates a control's local state before the host round-trip.
    pub fn set_local_control_state(&mut self, node_id: FyreNodeId, state: FyreControlState) {
        self.next_version = self.next_version.saturating_add(1);
        let ver = self.next_version;
        if let Some(node) = self.nodes.get_mut(&node_id) {
            node.control_state = Some(state);
            node.version = ver;
        }
    }

    /// Applies an atomic [`RenderCommit`] enforcing strict sequencing, iterative 2,000+ depth
    /// operations, and O(N) duplicate-ID / DAG rejection (`SPEC.md` §4.4).
    pub fn apply_commit(&mut self, commit: &RenderCommit) -> CommitApplyReport {
        let mut report = CommitApplyReport::default();

        // 1. Validate sequence number (0 rejected; u64::MAX -> 1 wraparound; gaps trigger resync)
        if commit.sequence == 0 {
            report.resync_required = true;
            report.diagnostics.push(FyreDiagnostic::error(
                diag_codes::BRIDGE_PROTOCOL,
                "Rejected RenderCommit with invalid sequence == 0; requesting resync.",
            ));
            return report;
        }
        let is_reset_only_or_resync = commit
            .ops
            .first()
            .is_some_and(|op| matches!(op, RenderOp::ResetDocument { .. }));
        if self.last_applied_sequence != 0 {
            let expected = if self.last_applied_sequence == u64::MAX {
                1
            } else {
                self.last_applied_sequence + 1
            };
            if commit.sequence != expected {
                // Sequence gap or out-of-order commit -> reject & demand resync unless explicitly reset
                if !(is_reset_only_or_resync && commit.sequence == 1) {
                    report.resync_required = true;
                    report.diagnostics.push(FyreDiagnostic::error(
                        diag_codes::BRIDGE_PROTOCOL,
                        format!(
                            "RenderCommit sequence gap: expected {}, got {}; requesting resync.",
                            expected, commit.sequence
                        ),
                    ));
                    return report;
                }
            }
        }

        // 2. Pre-validate subtrees for duplicate IDs / zero IDs / DAG cycles before mutating
        for op in &commit.ops {
            match op {
                RenderOp::ResetDocument { root } => {
                    if let Some(dup) = root.find_duplicate_or_zero_id() {
                        report.resync_required = true;
                        report.diagnostics.push(FyreDiagnostic::error(
                            diag_codes::BRIDGE_PROTOCOL,
                            format!("Rejected ResetDocument with duplicate or zero NodeID ({dup}); requesting resync."),
                        ));
                        return report;
                    }
                }
                RenderOp::InsertSubtree { parent_id, node, .. } => {
                    if let Some(dup) = node.find_duplicate_or_zero_id() {
                        report.resync_required = true;
                        report.diagnostics.push(FyreDiagnostic::error(
                            diag_codes::BRIDGE_PROTOCOL,
                            format!("Rejected InsertSubtree with duplicate or zero NodeID ({dup}); requesting resync."),
                        ));
                        return report;
                    }
                    // Reject if any node in the inserted subtree already exists in store
                    if self.subtree_conflicts_with_store(node) && !commit.ops.iter().any(|o| matches!(o, RenderOp::ResetDocument { .. } | RenderOp::RemoveNode { .. })) {
                        report.resync_required = true;
                        report.diagnostics.push(FyreDiagnostic::error(
                            diag_codes::BRIDGE_PROTOCOL,
                            format!("Rejected InsertSubtree under {parent_id}: NodeID already exists in store (DAG/duplicate); requesting resync."),
                        ));
                        return report;
                    }
                }
                _ => {}
            }
        }

        // 3. Apply all operations atomically
        for op in &commit.ops {
            self.apply_op(op, &commit.style_table, &mut report);
        }

        self.last_applied_sequence = commit.sequence;
        report.applied = true;
        report
    }

    fn subtree_conflicts_with_store(&self, root: &FyreSubtreeNode) -> bool {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if self.nodes.contains_key(&node.id) {
                return true;
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        false
    }

    fn bump_version(&mut self) -> u64 {
        self.next_version = self.next_version.saturating_add(1);
        self.next_version
    }

    fn apply_op(
        &mut self,
        op: &RenderOp,
        style_table: &[String],
        report: &mut CommitApplyReport,
    ) {
        match op {
            RenderOp::ResetDocument { root } => {
                // Iterative teardown of prior tree
                let old_ids: Vec<FyreNodeId> = self.nodes.keys().copied().collect();
                self.nodes.clear();
                report.removed_nodes.extend(old_ids);
                self.document_generation = self.document_generation.saturating_add(1);
                self.root_id = Some(root.id);
                self.insert_subtree_iterative(root, None, report);
                if let Some(fid) = self.focused_node_id
                    && !self.nodes.contains_key(&fid)
                {
                    self.focused_node_id = None;
                    report.focus_changed = true;
                }
                self.shrink_if_needed();
            }
            RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                if !self.nodes.contains_key(parent_id) {
                    report.diagnostics.push(FyreDiagnostic::error(
                        diag_codes::BRIDGE_PROTOCOL,
                        format!("InsertSubtree referenced missing parent {parent_id}."),
                    ));
                    return;
                }
                self.insert_subtree_iterative(node, Some(*parent_id), report);
                let ver = self.bump_version();
                if let Some(parent) = self.nodes.get_mut(parent_id) {
                    parent.child_ids.retain(|&cid| cid != node.id);
                    let insert_idx = match previous_sibling_id {
                        None => 0,
                        Some(prev) => parent
                            .child_ids
                            .iter()
                            .position(|&cid| cid == *prev)
                            .map_or(parent.child_ids.len(), |pos| pos + 1),
                    };
                    parent.child_ids.insert(insert_idx, node.id);
                    parent.version = ver;
                    report.dirty_nodes.push(*parent_id);
                }
            }
            RenderOp::RemoveNode { node_id } => {
                let parent_id = self.nodes.get(node_id).and_then(|n| n.parent_id);
                if let Some(pid) = parent_id {
                    let ver = self.bump_version();
                    if let Some(parent) = self.nodes.get_mut(&pid) {
                        parent.child_ids.retain(|&cid| cid != *node_id);
                        parent.version = ver;
                        report.dirty_nodes.push(pid);
                    }
                } else if self.root_id == Some(*node_id) {
                    self.root_id = None;
                }
                // Iterative DFS teardown of entire descendant subtree
                let mut stack = vec![*node_id];
                let mut visited = HashSet::new();
                while let Some(curr) = stack.pop() {
                    if !visited.insert(curr) {
                        continue;
                    }
                    if let Some(removed) = self.nodes.remove(&curr) {
                        report.removed_nodes.push(curr);
                        if self.focused_node_id == Some(curr) {
                            self.focused_node_id = None;
                            report.focus_changed = true;
                        }
                        for child in removed.child_ids {
                            stack.push(child);
                        }
                    }
                }
            }
            RenderOp::SetAttribute { node_id, name, value } => {
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.attributes.insert(name.clone(), value.clone());
                    node.version = ver;
                    node.style_version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
            RenderOp::RemoveAttribute { node_id, name } => {
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.attributes.remove(name);
                    node.version = ver;
                    node.style_version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
            RenderOp::SetText { node_id, text } => {
                let ver = self.bump_version();
                let mut parent_to_dirty = None;
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.text.clone_from(text);
                    node.version = ver;
                    parent_to_dirty = node.parent_id;
                    report.dirty_nodes.push(*node_id);
                }
                if let Some(pid) = parent_to_dirty
                    && let Some(parent) = self.nodes.get_mut(&pid)
                {
                    parent.version = ver;
                    report.dirty_nodes.push(pid);
                }
            }
            RenderOp::SetControlState { node_id, state } => {
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.control_state = match state {
                        FyreControlState::None => None,
                        other => Some(other.clone()),
                    };
                    node.version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
            RenderOp::SetFocus { node_id } => {
                let target = node_id.filter(|id| self.nodes.contains_key(id));
                if self.focused_node_id != target {
                    self.focused_node_id = target;
                    report.focus_changed = true;
                }
            }
            RenderOp::SetInteractionStates { node_id, states } => {
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.interaction_states = *states;
                    node.version = ver;
                    node.style_version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
            RenderOp::ScrollTo { node_id, x, y, animated } => {
                let safe_x = if x.is_finite() { *x } else { 0.0 };
                let safe_y = if y.is_finite() { *y } else { 0.0 };
                report.scroll_commands.push(PendingScrollCommand::ScrollTo {
                    node_id: *node_id,
                    x: safe_x,
                    y: safe_y,
                    animated: *animated,
                });
            }
            RenderOp::ScrollIntoView { node_id, anchor, animated } => {
                report.scroll_commands.push(PendingScrollCommand::ScrollIntoView {
                    node_id: *node_id,
                    anchor: *anchor,
                    animated: *animated,
                });
            }
            RenderOp::SetResolvedStyles { node_id, statements } => {
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.resolved_styles = statements.clone().unwrap_or_default();
                    node.version = ver;
                    node.style_version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
            RenderOp::SetInternedStyles { node_id, style_indices } => {
                let mut resolved = Vec::with_capacity(style_indices.len());
                for &idx in style_indices {
                    if let Some(stmt) = style_table.get(idx) {
                        resolved.push(stmt.clone());
                    } else {
                        report.diagnostics.push(
                            FyreDiagnostic::error(
                                diag_codes::BRIDGE_PROTOCOL,
                                format!(
                                    "Out-of-bounds style_table index {idx} (table len {}) on {node_id}.",
                                    style_table.len()
                                ),
                            )
                            .with_node(*node_id),
                        );
                    }
                }
                let ver = self.bump_version();
                if let Some(node) = self.nodes.get_mut(node_id) {
                    node.resolved_styles = resolved;
                    node.version = ver;
                    node.style_version = ver;
                    report.dirty_nodes.push(*node_id);
                }
            }
        }
    }

    fn insert_subtree_iterative(
        &mut self,
        root: &FyreSubtreeNode,
        parent: Option<FyreNodeId>,
        report: &mut CommitApplyReport,
    ) {
        let mut stack: Vec<(&FyreSubtreeNode, Option<FyreNodeId>)> = vec![(root, parent)];
        while let Some((sub, parent_id)) = stack.pop() {
            let ver = self.bump_version();
            let child_ids: Vec<FyreNodeId> = sub.children.iter().map(|c| c.id).collect();
            self.nodes.insert(
                sub.id,
                FyreNode {
                    id: sub.id,
                    kind: sub.kind,
                    tag: sub.tag.clone(),
                    text: sub.text.clone(),
                    attributes: sub.attributes.clone(),
                    control_state: sub.control_state.clone(),
                    interaction_states: sub.interaction_states,
                    resolved_styles: sub.resolved_styles.clone(),
                    parent_id,
                    child_ids,
                    version: ver,
                    style_version: ver,
                },
            );
            report.dirty_nodes.push(sub.id);
            for child in sub.children.iter().rev() {
                stack.push((child, Some(sub.id)));
            }
        }
    }
}
