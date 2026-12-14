//! Reactive document node store (`FyreNodeStore`), fine-grained node record (`FyreNode`),
//! and immutable frozen snapshot (`FyreNodeSnapshot`) with iterative 2,000+ depth stack safety,
//! O(N) DAG / duplicate-ID rejection, and strict commit sequencing (`SPEC.md` §4.1 & §4.4).

use std::collections::{BTreeMap, HashMap, HashSet};

use fyre_bridge::{
    FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId, FyreNodeKind,
    FyreScrollAnchor, FyreSubtreeNode, GeometrySnapshot, RenderCommit, RenderOp, diag_codes,
};

use crate::safe_attributes::WaiAriaMetadata;

/// Programmatic scroll request queued by `RenderOp::ScrollTo` / `ScrollIntoView`.
#[derive(Debug, Clone, PartialEq)]
pub enum PendingScrollRequest {
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
}

/// Fine-grained node stored inside [`FyreNodeStore`].
#[derive(Debug, Clone, PartialEq)]
pub struct FyreNode {
    pub id: FyreNodeId,
    pub kind: FyreNodeKind,
    pub tag: String,
    pub text: String,
    pub attributes: BTreeMap<String, String>,
    pub inline_style: Option<String>,
    pub resolved_styles: Vec<String>,
    pub control_state: Option<FyreControlState>,
    pub interaction_states: FyreInteractionStates,
    pub parent_id: Option<FyreNodeId>,
    pub child_ids: Vec<FyreNodeId>,
    pub style_revision: u64,
    pub aria: WaiAriaMetadata,
}

impl FyreNode {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }

    #[must_use]
    pub fn id_attr(&self) -> Option<&str> {
        self.attr("id")
    }

    #[must_use]
    pub fn is_disabled(&self) -> bool {
        self.interaction_states.contains(FyreInteractionStates::DISABLED)
            || self.aria.disabled == Some(true)
    }
}

/// Deep immutable snapshot of a document tree captured before navigation transitions (`SPEC.md` §4.1 & §9.1).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreNodeSnapshot {
    pub root: FyreSubtreeNode,
    pub captured_sequence: u64,
    pub url: String,
    pub title: Option<String>,
}

/// Outcome of applying a [`RenderCommit`] to [`FyreNodeStore`].
#[derive(Debug, Clone, Default)]
pub struct CommitApplyResult {
    pub applied: bool,
    pub needs_resync: bool,
    pub diagnostics: Vec<FyreDiagnostic>,
}

/// O(1) reactive document store mirroring Crane / `crane-mock` `RenderCommit` batches atomically.
#[derive(Debug, Default)]
pub struct FyreNodeStore {
    root_id: Option<FyreNodeId>,
    nodes: HashMap<FyreNodeId, FyreNode>,
    staged: HashMap<FyreNodeId, FyreSubtreeNode>,
    focused_node_id: Option<FyreNodeId>,
    last_applied_sequence: u64,
    pending_scrolls: Vec<PendingScrollRequest>,
    /// Tracks nodes updated since the last frame for fine-grained invalidation telemetry.
    dirty_nodes: HashSet<FyreNodeId>,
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
    pub fn get(&self, id: FyreNodeId) -> Option<&FyreNode> {
        self.nodes.get(&id)
    }

    pub fn get_mut(&mut self, id: FyreNodeId) -> Option<&mut FyreNode> {
        self.nodes.get_mut(&id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn nodes(&self) -> &HashMap<FyreNodeId, FyreNode> {
        &self.nodes
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[must_use]
    pub const fn focused_node_id(&self) -> Option<FyreNodeId> {
        self.focused_node_id
    }

    pub fn set_focused_node_id(&mut self, node_id: Option<FyreNodeId>) {
        if let Some(prev) = self.focused_node_id
            && let Some(n) = self.nodes.get_mut(&prev)
        {
            n.interaction_states.remove(FyreInteractionStates::FOCUS);
        }
        self.focused_node_id = node_id;
        if let Some(next) = node_id
            && let Some(n) = self.nodes.get_mut(&next)
        {
            n.interaction_states.insert(FyreInteractionStates::FOCUS);
        }
    }

    #[must_use]
    pub const fn last_applied_sequence(&self) -> u64 {
        self.last_applied_sequence
    }

    /// Resets sequence tracking (e.g., before receiving a resync snapshot).
    pub fn reset_sequence(&mut self) {
        self.last_applied_sequence = 0;
    }

    pub fn drain_scroll_requests(&mut self) -> Vec<PendingScrollRequest> {
        std::mem::take(&mut self.pending_scrolls)
    }

    pub fn take_dirty_nodes(&mut self) -> HashSet<FyreNodeId> {
        std::mem::take(&mut self.dirty_nodes)
    }

    /// Shrinks internal hash tables on memory pressure (`SPEC.md` §4.4).
    pub fn shrink_if_needed(&mut self) {
        self.nodes.shrink_to_fit();
        self.staged.shrink_to_fit();
        self.dirty_nodes.shrink_to_fit();
        self.pending_scrolls.shrink_to_fit();
    }

    /// Clears all nodes iteratively without call-stack recursion.
    pub fn clear(&mut self, geometry: Option<&GeometrySnapshot>) {
        self.root_id = None;
        self.focused_node_id = None;
        self.nodes.clear();
        self.staged.clear();
        self.dirty_nodes.clear();
        self.pending_scrolls.clear();
        if let Some(geo) = geometry {
            geo.reset();
        }
    }

    /// Finds the first element node whose XML `id` attribute matches `attr_id`.
    #[must_use]
    pub fn find_by_attr_id(&self, attr_id: &str) -> Option<FyreNodeId> {
        let root = self.root_id?;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            if node.kind == FyreNodeKind::Element && node.id_attr() == Some(attr_id) {
                return Some(id);
            }
            for &cid in node.child_ids.iter().rev() {
                stack.push(cid);
            }
        }
        None
    }

    /// Collects flattened visible text content under `node_id` iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn text_content(&self, node_id: FyreNodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![node_id];
        while let Some(id) = stack.pop() {
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            let has_inline_fallback = node.kind == FyreNodeKind::Element
                && !node.text.is_empty()
                && !node.child_ids.iter().any(|cid| {
                    self.nodes.get(cid).is_some_and(|c| c.kind == FyreNodeKind::Text)
                });
            if node.kind == FyreNodeKind::Text || has_inline_fallback {
                out.push_str(&node.text);
            }
            for &cid in node.child_ids.iter().rev() {
                stack.push(cid);
            }
        }
        out
    }

    /// Captures a deep, immutable [`FyreNodeSnapshot`] iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn capture_snapshot(&self, url: impl Into<String>, title: Option<String>) -> Option<FyreNodeSnapshot> {
        let root_id = self.root_id?;
        let root = self.export_subtree(root_id)?;
        Some(FyreNodeSnapshot {
            root,
            captured_sequence: self.last_applied_sequence,
            url: url.into(),
            title,
        })
    }

    /// Exports a [`FyreSubtreeNode`] rooted at `root_id` iteratively (zero recursion).
    #[must_use]
    pub fn export_subtree(&self, root_id: FyreNodeId) -> Option<FyreSubtreeNode> {
        enum Task {
            Visit(FyreNodeId),
            Build(FyreNodeId, usize),
        }
        if !self.nodes.contains_key(&root_id) {
            return None;
        }
        let mut stack = vec![Task::Visit(root_id)];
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
                    let node = self.nodes.get(&id)?;
                    let start = built.len().saturating_sub(count);
                    let children = built.split_off(start);
                    built.push(FyreSubtreeNode {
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
        built.pop()
    }

    /// Applies an atomic [`RenderCommit`] enforcing strict sequencing (`sequence == 0` rejected,
    /// `u64::MAX -> 1` wraparound, sequence gap -> `FYRE-BRIDGE-001` + `needs_resync`),
    /// intra-subtree duplicate ID / DAG rejection, and iterative DFS insertion/teardown.
    pub fn apply_commit(
        &mut self,
        commit: &RenderCommit,
        geometry: Option<&GeometrySnapshot>,
    ) -> CommitApplyResult {
        let mut res = CommitApplyResult::default();

        // 1. Validate commit sequence (`SPEC.md` §4.4).
        if commit.revision == 0 {
            res.needs_resync = true;
            res.diagnostics.push(FyreDiagnostic::error(
                diag_codes::BRIDGE_SEQUENCE_GAP,
                "Rejected RenderCommit with invalid sequence == 0; requesting resync.",
            ));
            return res;
        }

        let has_reset = commit.ops.iter().any(|op| matches!(op, RenderOp::ReplaceRoot { .. }));
        if self.last_applied_sequence != 0 {
            let expected = if self.last_applied_sequence == u64::MAX {
                1
            } else {
                self.last_applied_sequence + 1
            };
            if commit.revision != expected {
                // Allow a fresh ReplaceRoot ONLY if it's the expected resync? Per SPEC §4.4:
                // Any sequence gap or out-of-order commit MUST be rejected with FYRE-BRIDGE-001
                // and trigger automatic requestResync (after which last_applied_sequence is reset
                // or matches expected).
                res.needs_resync = true;
                res.diagnostics.push(FyreDiagnostic::error(
                    diag_codes::BRIDGE_SEQUENCE_GAP,
                    format!(
                        "RenderCommit sequence gap: expected {expected}, received {} (last={}); requesting resync.",
                        commit.revision, self.last_applied_sequence
                    ),
                ));
                if !has_reset {
                    return res;
                }
                return res;
            }
        }

        // 2. Pre-validate all subtrees in this commit for duplicate IDs / DAG cycles (O(N))
        //    BEFORE mutating the store so application is atomic.
        for op in &commit.ops {
            match op {
                RenderOp::ReplaceRoot { root } => {
                    if let Some(dup) = root.find_duplicate_id() {
                        res.needs_resync = true;
                        res.diagnostics.push(
                            FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected ResetDocument containing duplicate NodeID {dup} (DAG cycle)."),
                            )
                            .with_node(dup),
                        );
                        return res;
                    }
                }
                RenderOp::InsertSubtree { node, .. } => {
                    if let Some(dup) = node.find_duplicate_id() {
                        res.needs_resync = true;
                        res.diagnostics.push(
                            FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected InsertSubtree containing duplicate NodeID {dup}."),
                            )
                            .with_node(dup),
                        );
                        return res;
                    }
                    if !has_reset && let Some(existing) = self.find_colliding_id(node) {
                        res.needs_resync = true;
                        res.diagnostics.push(
                            FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected InsertSubtree colliding with live NodeID {existing}."),
                            )
                            .with_node(existing),
                        );
                        return res;
                    }
                }
                _ => {}
            }
        }

        // 3. Apply all operations atomically.
        for op in &commit.ops {
            match op {
                RenderOp::ReplaceRoot { root } => {
                    self.clear(geometry);
                    self.insert_subtree_iterative(root, None);
                    self.root_id = Some(root.id);
                }
                RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                    if !self.nodes.contains_key(parent_id) {
                        res.diagnostics.push(
                            FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("InsertSubtree parent {parent_id} not found."),
                            )
                            .with_node(*parent_id),
                        );
                        continue;
                    }
                    self.insert_subtree_iterative(node, Some(*parent_id));
                    if let Some(parent) = self.nodes.get_mut(parent_id) {
                        let insert_idx = match previous_sibling_id {
                            None => 0,
                            Some(prev_id) => parent
                                .child_ids
                                .iter()
                                .position(|&cid| cid == *prev_id)
                                .map_or(parent.child_ids.len(), |i| i + 1),
                        };
                        parent.child_ids.insert(insert_idx, node.id);
                    }
                    self.dirty_nodes.insert(*parent_id);
                    self.dirty_nodes.insert(node.id);
                }
                RenderOp::CreateNode { node } => {
                    self.staged.insert(node.id, node.clone());
                }
                RenderOp::InsertChild { parent_id, child_id, index } => {
                    if let Some(staged_node) = self.staged.remove(child_id)
                        && self.nodes.contains_key(parent_id)
                    {
                        self.insert_subtree_iterative(&staged_node, Some(*parent_id));
                        if let Some(parent) = self.nodes.get_mut(parent_id) {
                            let idx = (*index).min(parent.child_ids.len());
                            parent.child_ids.insert(idx, *child_id);
                        }
                        self.dirty_nodes.insert(*parent_id);
                        self.dirty_nodes.insert(*child_id);
                    }
                }
                RenderOp::RemoveNode { node_id } => {
                    self.remove_subtree_iterative(*node_id, geometry);
                }
                RenderOp::SetAttribute { node_id, name, value } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.attributes.insert(name.clone(), value.clone());
                        if name == "style" {
                            node.inline_style = Some(value.clone());
                        }
                        node.style_revision = node.style_revision.saturating_add(1);
                        node.aria = WaiAriaMetadata::from_attributes(&node.attributes, None);
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::RemoveAttribute { node_id, name } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.attributes.remove(name);
                        if name == "style" {
                            node.inline_style = None;
                        }
                        node.style_revision = node.style_revision.saturating_add(1);
                        node.aria = WaiAriaMetadata::from_attributes(&node.attributes, None);
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::SetText { node_id, text } => {
                    let mut child_ids = Vec::new();
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.text.clone_from(text);
                        if node.kind == FyreNodeKind::Element {
                            child_ids = node.child_ids.clone();
                        }
                        self.dirty_nodes.insert(*node_id);
                        if let Some(pid) = node.parent_id {
                            self.dirty_nodes.insert(pid);
                        }
                    }
                    if !child_ids.is_empty() {
                        let mut updated_first = false;
                        for cid in child_ids {
                            if let Some(child) = self.nodes.get_mut(&cid)
                                && child.kind == FyreNodeKind::Text
                            {
                                if !updated_first {
                                    child.text.clone_from(text);
                                    updated_first = true;
                                } else {
                                    child.text.clear();
                                }
                                self.dirty_nodes.insert(cid);
                            }
                        }
                    }
                }
                RenderOp::SetControlState { node_id, state } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.control_state = Some(state.clone());
                        match state {
                            FyreControlState::Checked(b) => {
                                node.interaction_states.set(FyreInteractionStates::CHECKED, *b);
                            }
                            FyreControlState::Text { value, .. } => {
                                node.attributes.insert("value".to_owned(), value.clone());
                            }
                            FyreControlState::Numeric { value, .. } => {
                                node.attributes.insert("value".to_owned(), value.to_string());
                            }
                            FyreControlState::Selection(items) => {
                                if let Some(first) = items.first() {
                                    node.attributes.insert("selection".to_owned(), first.clone());
                                }
                            }
                            FyreControlState::Date(s) | FyreControlState::Color(s) => {
                                node.attributes.insert("value".to_owned(), s.clone());
                            }
                            FyreControlState::MultiDate(items) => {
                                node.attributes.insert("value".to_owned(), items.join(","));
                            }
                            FyreControlState::None => {}
                        }
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::SetFocus { node_id } => {
                    self.set_focused_node_id(*node_id);
                }
                RenderOp::SetInteractionStates { node_id, states } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.interaction_states = *states;
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::ScrollTo { node_id, x, y, animated } => {
                    let sx = if x.is_finite() { *x } else { 0.0 };
                    let sy = if y.is_finite() { *y } else { 0.0 };
                    self.pending_scrolls.push(PendingScrollRequest::ScrollTo {
                        node_id: *node_id,
                        x: sx,
                        y: sy,
                        animated: *animated,
                    });
                }
                RenderOp::ScrollIntoView { node_id, anchor, animated } => {
                    self.pending_scrolls.push(PendingScrollRequest::ScrollIntoView {
                        node_id: *node_id,
                        anchor: *anchor,
                        animated: *animated,
                    });
                }
                RenderOp::SetResolvedStyles { node_id, statements } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.resolved_styles = statements.clone().unwrap_or_default();
                        node.style_revision = node.style_revision.saturating_add(1);
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::SetInternedStyles { node_id, style_indices } => {
                    let mut resolved = Vec::with_capacity(style_indices.len());
                    for &idx in style_indices {
                        if let Some(stmt) = commit.style_table.get(idx) {
                            resolved.push(stmt.clone());
                        } else {
                            res.diagnostics.push(
                                FyreDiagnostic::error(
                                    diag_codes::BRIDGE_SEQUENCE_GAP,
                                    format!(
                                        "Out-of-bounds style_table index {idx} (len={}) on {node_id}.",
                                        commit.style_table.len()
                                    ),
                                )
                                .with_node(*node_id),
                            );
                        }
                    }
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.resolved_styles = resolved;
                        node.style_revision = node.style_revision.saturating_add(1);
                        self.dirty_nodes.insert(*node_id);
                    }
                }
                RenderOp::ClearStyles { node_id } => {
                    if let Some(node) = self.nodes.get_mut(node_id) {
                        node.resolved_styles.clear();
                        node.style_revision = node.style_revision.saturating_add(1);
                        self.dirty_nodes.insert(*node_id);
                    }
                }
            }
        }

        self.last_applied_sequence = commit.revision;
        res.applied = true;
        res
    }

    fn find_colliding_id(&self, root: &FyreSubtreeNode) -> Option<FyreNodeId> {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if self.nodes.contains_key(&node.id) {
                return Some(node.id);
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        None
    }

    /// Iterative DFS insertion safe at 2,000+ depth (`SPEC.md` §4.4).
    fn insert_subtree_iterative(&mut self, root: &FyreSubtreeNode, parent_id: Option<FyreNodeId>) {
        let mut stack = vec![(root, parent_id)];
        while let Some((sub, pid)) = stack.pop() {
            let child_ids: Vec<FyreNodeId> = sub.children.iter().map(|c| c.id).collect();
            let aria = WaiAriaMetadata::from_attributes(&sub.attributes, None);
            let node = FyreNode {
                id: sub.id,
                kind: sub.kind,
                tag: sub.tag.clone(),
                text: sub.text.clone(),
                attributes: sub.attributes.clone(),
                inline_style: sub.inline_style.clone(),
                resolved_styles: sub.resolved_styles.clone(),
                control_state: sub.control_state.clone(),
                interaction_states: sub.interaction_states,
                parent_id: pid,
                child_ids,
                style_revision: 1,
                aria,
            };
            self.nodes.insert(sub.id, node);
            self.dirty_nodes.insert(sub.id);
            for child in sub.children.iter().rev() {
                stack.push((child, Some(sub.id)));
            }
        }
    }

    /// Iterative DFS removal safe at 2,000+ depth (`SPEC.md` §4.4).
    fn remove_subtree_iterative(
        &mut self,
        target_id: FyreNodeId,
        geometry: Option<&GeometrySnapshot>,
    ) {
        if let Some(parent_id) = self.nodes.get(&target_id).and_then(|n| n.parent_id)
            && let Some(parent) = self.nodes.get_mut(&parent_id)
        {
            parent.child_ids.retain(|&cid| cid != target_id);
            self.dirty_nodes.insert(parent_id);
        }
        if self.root_id == Some(target_id) {
            self.root_id = None;
        }
        let mut stack = vec![target_id];
        while let Some(id) = stack.pop() {
            if self.focused_node_id == Some(id) {
                self.focused_node_id = None;
            }
            if let Some(geo) = geometry {
                geo.remove_node(id);
            }
            if let Some(removed) = self.nodes.remove(&id) {
                for cid in removed.child_ids {
                    stack.push(cid);
                }
            }
        }
    }
}
