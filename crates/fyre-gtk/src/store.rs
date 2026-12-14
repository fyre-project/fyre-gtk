//! Reactive O(1) document store (`FyreNodeStore`), fine-grained node records (`FyreNode`),
//! and immutable back-stack snapshots (`FyreNodeSnapshot`) (`SPEC.md` §4).
//!
//! Backed directly by the hardened transactional `fyre_bridge::NodeStore` guaranteeing:
//! - Strict unidirectional data flow (ZERO local DOM attribute or optimistic state writebacks)
//! - Atomic `RenderCommit` application with full undo-log rollback on any failing op
//! - Strict sequence validation (`sequence == 0` rejected, `u64::MAX -> 1` wraparound,
//!   duplicate ignored, sequence gap -> `FYRE-BRIDGE-001` + `resync_required`, NEVER bypassed on `ReplaceRoot`)
//! - Iterative DFS insertion, teardown, and snapshot cloning safe at 2,000+ depth
//! - O(N) intra-subtree duplicate-ID, zero-ID, live-ID collision, and DAG cycle rejection
//! - O(N) bottom-up `compute_all_text_contents()` eliminating O(N^2) geometry text walks
//! - `shrink_if_needed()` for memory pressure handling

use std::collections::{BTreeMap, HashMap};

use fyre_bridge::{
    CommitDelta, CommitOutcome, FyreControlState, FyreDiagnostic, FyreInteractionStates,
    FyreNodeId, FyreNodeKind, FyreScrollAnchor, FyreSubtreeNode, NodeStore, RenderCommit,
    RenderOp, ScrollCommand, diag_codes,
};

/// Pending scroll command produced by `RenderOp::ScrollTo` or `RenderOp::ScrollIntoView`.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingScrollCommand {
    ScrollTo {
        node_id: FyreNodeId,
        x: f64,
        y: f64,
        animated: bool,
    },
    ScrollIntoView {
        node_id: FyreNodeId,
        anchor: FyreScrollAnchor,
        animated: bool,
    },
}

/// Result of attempting to apply a [`RenderCommit`] to [`FyreNodeStore`].
#[derive(Debug, Clone, Default)]
pub struct CommitApplyReport {
    pub applied: bool,
    pub ignored_duplicate: bool,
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
    /// Last host-acknowledged `edit_revision` from `RenderOp::SetControlState` (`SPEC.md` §4.4.5).
    pub acknowledged_edit_revision: u64,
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

    fn from_bridge(src: &fyre_bridge::FyreNode, ver: u64, style_ver: u64) -> Self {
        Self {
            id: src.id,
            kind: src.kind,
            tag: src.tag.clone(),
            text: src.text.clone(),
            attributes: src.attributes.clone(),
            control_state: src.control_state.clone(),
            interaction_states: src.interaction_states,
            resolved_styles: src.resolved_styles.clone(),
            parent_id: src.parent_id,
            child_ids: src.child_ids.clone(),
            acknowledged_edit_revision: src.acknowledged_edit_revision,
            version: ver,
            style_version: style_ver,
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

/// Transactional O(1) reactive document store mirroring atomic [`RenderCommit`] mutations.
#[derive(Debug, Clone, Default)]
pub struct FyreNodeStore {
    inner: NodeStore,
    nodes: HashMap<FyreNodeId, FyreNode>,
    awaiting_resync: bool,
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
        self.inner.root_id()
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
        self.inner.root_id().is_none() || self.nodes.is_empty()
    }

    #[must_use]
    pub const fn focused_node_id(&self) -> Option<FyreNodeId> {
        self.inner.focused_node_id()
    }

    #[must_use]
    pub const fn last_applied_sequence(&self) -> u64 {
        self.inner.last_applied_sequence()
    }

    /// Explicitly seeds `last_applied_sequence` (e.g., for `u64::MAX -> 1` wraparound tests).
    pub fn set_last_applied_sequence(&mut self, seq: u64) {
        self.inner.set_last_applied_sequence(seq);
    }

    /// Monotonic counter incremented on every `RenderOp::ReplaceRoot`.
    #[must_use]
    pub const fn document_generation(&self) -> u64 {
        self.document_generation
    }

    /// Monotonic counter incremented on every node mutation inside the store.
    #[must_use]
    pub const fn version(&self) -> u64 {
        self.next_version
    }

    /// Marks the store as awaiting an authoritative host resync commit (`request_resync`).
    pub fn reset_sequence_for_resync(&mut self) {
        self.awaiting_resync = true;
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

    /// Computes concatenated descendant text content for EVERY node in the live tree in a single
    /// **O(N)** bottom-up pass (visiting all `#text` leaves as well as elements, eliminating O(N^2)
    /// geometry text walks on deep or wide trees).
    #[must_use]
    pub fn compute_all_text_contents(
        &self,
        _paint_order: &[FyreNodeId],
    ) -> HashMap<FyreNodeId, String> {
        let Some(root_id) = self.root_id() else {
            return HashMap::new();
        };
        let mut dfs_order = Vec::with_capacity(self.nodes.len());
        let mut stack = vec![root_id];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.get(&id) {
                dfs_order.push(id);
                for &cid in node.child_ids.iter().rev() {
                    stack.push(cid);
                }
            }
        }

        let mut map: HashMap<FyreNodeId, String> = HashMap::with_capacity(dfs_order.len());
        for &id in dfs_order.iter().rev() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            if node.kind == FyreNodeKind::Text {
                map.insert(id, node.text.clone());
                continue;
            }
            if node.child_ids.is_empty() {
                map.insert(id, String::new());
                continue;
            }
            let total_len: usize = node
                .child_ids
                .iter()
                .filter_map(|cid| map.get(cid))
                .map(String::len)
                .sum();
            if total_len == 0 {
                map.insert(id, String::new());
                continue;
            }
            let mut combined = String::with_capacity(total_len);
            for cid in &node.child_ids {
                if let Some(child_text) = map.get(cid) {
                    combined.push_str(child_text);
                }
            }
            map.insert(id, combined);
        }
        map
    }

    /// Finds the first element node whose XML `id` attribute matches `xml_id`.
    #[must_use]
    pub fn find_by_xml_id(&self, xml_id: &str) -> Option<FyreNodeId> {
        let root = self.root_id()?;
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
    pub fn capture_snapshot(
        &self,
        url: impl Into<String>,
        title: Option<String>,
    ) -> Option<FyreNodeSnapshot> {
        let root = self.inner.snapshot()?;
        Some(FyreNodeSnapshot {
            url: url.into(),
            title,
            root,
        })
    }

    /// Exports any node and its descendants as a [`FyreSubtreeNode`] iteratively (zero recursion).
    #[must_use]
    pub fn export_subtree(&self, start_id: FyreNodeId) -> Option<FyreSubtreeNode> {
        if self.root_id() == Some(start_id) {
            return self.inner.snapshot();
        }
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
                    let Some(node) = self.nodes.get(&id) else {
                        continue;
                    };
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
        self.inner.shrink_if_needed();
        if self.nodes.capacity() > self.nodes.len().saturating_mul(2).max(64) {
            self.nodes.shrink_to_fit();
        }
    }

    /// Applies an atomic [`RenderCommit`] enforcing strict sequencing, undo-log rollback on any
    /// failing op, iterative 2,000+ depth operations, and O(N) duplicate/zero/cycle rejection.
    pub fn apply_commit(&mut self, commit: &RenderCommit) -> CommitApplyReport {
        let mut report = CommitApplyReport::default();

        // Pre-validate zero NodeIDs iteratively before touching the transactional inner store.
        for op in &commit.ops {
            match op {
                RenderOp::ReplaceRoot { root } | RenderOp::InsertSubtree { node: root, .. } => {
                    if contains_zero_node_id(root) {
                        report.resync_required = true;
                        report.diagnostics.push(FyreDiagnostic::error(
                            diag_codes::BRIDGE_PROTOCOL,
                            "Rejected RenderCommit containing reserved zero NodeID (0); requesting resync.",
                        ));
                        return report;
                    }
                }
                _ => {}
            }
        }

        let outcome = if self.awaiting_resync {
            self.awaiting_resync = false;
            self.inner.apply_resync_commit(commit)
        } else {
            self.inner.apply_commit(commit)
        };

        match outcome {
            CommitOutcome::IgnoredDuplicate { .. } => {
                report.ignored_duplicate = true;
                report
            }
            CommitOutcome::Rejected {
                needs_resync,
                diagnostic,
                ..
            } => {
                report.resync_required = needs_resync;
                report.diagnostics.push(diagnostic);
                report
            }
            CommitOutcome::Applied(delta) => {
                self.sync_from_delta(commit, delta, &mut report);
                report.applied = true;
                report
            }
        }
    }

    fn bump_version(&mut self) -> u64 {
        self.next_version = self.next_version.saturating_add(1);
        self.next_version
    }

    fn sync_from_delta(
        &mut self,
        commit: &RenderCommit,
        delta: CommitDelta,
        report: &mut CommitApplyReport,
    ) {
        report.diagnostics.extend(delta.diagnostics);
        report.focus_changed = delta.focus_changed.is_some();
        for cmd in delta.scroll_commands {
            match cmd {
                ScrollCommand::ScrollTo {
                    node_id,
                    x,
                    y,
                    animated,
                } => report.scroll_commands.push(PendingScrollCommand::ScrollTo {
                    node_id,
                    x,
                    y,
                    animated,
                }),
                ScrollCommand::ScrollIntoView {
                    node_id,
                    anchor,
                    animated,
                } => report
                    .scroll_commands
                    .push(PendingScrollCommand::ScrollIntoView {
                        node_id,
                        anchor,
                        animated,
                    }),
            }
        }

        if delta.document_reset {
            let old_ids: Vec<FyreNodeId> = self.nodes.keys().copied().collect();
            self.nodes.clear();
            report.removed_nodes.extend(old_ids);
            self.document_generation = self.document_generation.saturating_add(1);
            let ver = self.bump_version();
            for id in &delta.inserted_ids {
                if let Some(src) = self.inner.get(*id) {
                    self.nodes
                        .insert(*id, FyreNode::from_bridge(src, ver, ver));
                    report.dirty_nodes.push(*id);
                }
            }
            // Refresh any nodes mutated by subsequent ops in the same commit after ReplaceRoot
            for id in &delta.mutated_ids {
                if let Some(src) = self.inner.get(*id) {
                    self.nodes
                        .insert(*id, FyreNode::from_bridge(src, ver, ver));
                    report.dirty_nodes.push(*id);
                }
            }
            self.shrink_if_needed();
            return;
        }

        let mut structural_parents: Vec<FyreNodeId> = Vec::new();
        for id in &delta.removed_ids {
            if let Some(old_node) = self.nodes.remove(id)
                && let Some(pid) = old_node.parent_id
            {
                structural_parents.push(pid);
            }
            report.removed_nodes.push(*id);
        }

        let ver = self.bump_version();
        for id in &delta.inserted_ids {
            if let Some(src) = self.inner.get(*id) {
                if let Some(pid) = src.parent_id {
                    structural_parents.push(pid);
                }
                self.nodes
                    .insert(*id, FyreNode::from_bridge(src, ver, ver));
                report.dirty_nodes.push(*id);
            }
        }

        // Track which nodes had style/attribute/interaction mutations so style_version bumps accurately.
        let mut style_dirty: Vec<FyreNodeId> = Vec::new();
        for op in &commit.ops {
            match op {
                RenderOp::SetAttribute { node_id, .. }
                | RenderOp::RemoveAttribute { node_id, .. }
                | RenderOp::SetInteractionStates { node_id, .. }
                | RenderOp::SetResolvedStyles { node_id, .. }
                | RenderOp::SetInternedStyles { node_id, .. }
                | RenderOp::ClearStyles { node_id } => {
                    style_dirty.push(*node_id);
                }
                RenderOp::InsertSubtree { parent_id, .. } => {
                    structural_parents.push(*parent_id);
                }
                RenderOp::SetText { node_id, .. } => {
                    if let Some(pid) = self.inner.get(*node_id).and_then(|n| n.parent_id) {
                        structural_parents.push(pid);
                    }
                }
                _ => {}
            }
        }

        for id in delta.mutated_ids.into_iter().chain(structural_parents) {
            if let Some(src) = self.inner.get(id) {
                let prev_style_ver = self
                    .nodes
                    .get(&id)
                    .map_or(ver, |existing| existing.style_version);
                let style_ver = if style_dirty.contains(&id) {
                    ver
                } else {
                    prev_style_ver
                };
                self.nodes
                    .insert(id, FyreNode::from_bridge(src, ver, style_ver));
                report.dirty_nodes.push(id);
            }
        }
    }
}

fn contains_zero_node_id(root: &FyreSubtreeNode) -> bool {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.id.0 == 0 {
            return true;
        }
        for child in &node.children {
            stack.push(child);
        }
    }
    false
}
