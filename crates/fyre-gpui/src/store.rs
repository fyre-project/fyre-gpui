//! Reactive document node store (`FyreNodeStore`), fine-grained node record (`FyreNode`),
//! and cached immutable frozen snapshot (`FyreNodeSnapshot`) with iterative 2,000+ depth stack
//! safety, strict all-or-nothing transactional rollback, `u64::MAX -> 1` sequence wraparound,
//! duplicate-sequence idempotency, and unidirectional `edit_revision` reconciliation (`SPEC.md` §4.1 & §4.4).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use fyre_bridge::{
    DraftReconcileAction, FyreControlState, FyreDiagnostic, FyreInteractionStates, FyreNodeId,
    FyreNodeKind, FyreScrollAnchor, FyreSubtreeNode, FyreTextDraftState, GeometrySnapshot,
    MAX_TREE_NODES, RenderCommit, RenderOp, SequenceCheck, classify_commit_sequence, diag_codes,
    next_commit_sequence,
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
    pub acknowledged_edit_revision: u64,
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
///
/// Retains a pre-built [`Arc<FyreNodeStore>`] captured once at snapshot time so rendering a frozen
/// back-stack snapshot is O(1) without cloning or rebuilding the tree every paint frame.
#[derive(Debug, Clone)]
pub struct FyreNodeSnapshot {
    pub root: FyreSubtreeNode,
    pub captured_sequence: u64,
    pub url: String,
    pub title: Option<String>,
    cached_store: Arc<FyreNodeStore>,
}

impl PartialEq for FyreNodeSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root
            && self.captured_sequence == other.captured_sequence
            && self.url == other.url
            && self.title == other.title
    }
}

impl FyreNodeSnapshot {
    /// Returns the pre-built frozen [`FyreNodeStore`] without re-allocating on paint frames.
    #[must_use]
    pub fn cached_store(&self) -> &FyreNodeStore {
        &self.cached_store
    }

    /// Returns a cheap O(1) `Arc` clone of the cached frozen [`FyreNodeStore`].
    #[must_use]
    pub fn cached_store_arc(&self) -> Arc<FyreNodeStore> {
        Arc::clone(&self.cached_store)
    }
}

/// Outcome of applying a [`RenderCommit`] to [`FyreNodeStore`].
#[derive(Debug, Clone, Default)]
pub struct CommitApplyResult {
    pub applied: bool,
    pub duplicate_ignored: bool,
    pub needs_resync: bool,
    pub diagnostics: Vec<FyreDiagnostic>,
}

enum UndoEntry {
    ReplaceAll {
        old_root: Option<FyreNodeId>,
        old_nodes: Arc<HashMap<FyreNodeId, FyreNode>>,
        old_focus: Option<FyreNodeId>,
        old_drafts: HashMap<FyreNodeId, FyreTextDraftState>,
    },
    InsertSubtree {
        parent_id: FyreNodeId,
        inserted_root_id: FyreNodeId,
        inserted_ids: Vec<FyreNodeId>,
    },
    RemoveSubtree {
        parent_id: Option<FyreNodeId>,
        index_in_parent: Option<usize>,
        removed_root_id: FyreNodeId,
        removed_nodes: Vec<FyreNode>,
        old_root: Option<FyreNodeId>,
        old_focus: Option<FyreNodeId>,
    },
    NodeSnapshot {
        node_id: FyreNodeId,
        previous: Box<FyreNode>,
    },
    SetFocus {
        old_focus: Option<FyreNodeId>,
    },
    DraftSnapshot {
        node_id: FyreNodeId,
        previous: Option<FyreTextDraftState>,
    },
}

/// O(1) reactive document store mirroring Crane / `crane-mock` `RenderCommit` batches atomically.
///
/// Internal node map is `Arc`-wrapped (copy-on-write via `Arc::make_mut`), enabling O(1) frozen
/// snapshot capture and O(1) lazy `<UniformList>` row virtualization without cloning 10k rows per frame.
#[derive(Debug, Clone, Default)]
pub struct FyreNodeStore {
    root_id: Option<FyreNodeId>,
    nodes: Arc<HashMap<FyreNodeId, FyreNode>>,
    focused_node_id: Option<FyreNodeId>,
    last_applied_sequence: u64,
    pending_scrolls: Vec<PendingScrollRequest>,
    /// Tracks nodes updated since the last frame for fine-grained invalidation telemetry.
    dirty_nodes: HashSet<FyreNodeId>,
    /// Per-node unidirectional text draft & monotonic `edit_revision` reconciliation (`SPEC.md` §4.4.5).
    text_drafts: HashMap<FyreNodeId, FyreTextDraftState>,
    /// Per-node monotonic edit revision counter for non-text controls as well.
    control_edit_revisions: HashMap<FyreNodeId, u64>,
}

impl FyreNodeStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Constructs a lightweight read-only view [`FyreNodeStore`] sharing an existing `Arc` node
    /// map in O(1) (used by lazy `<UniformList>` row virtualization without cloning nodes).
    #[must_use]
    pub fn from_shared_nodes(
        root_id: Option<FyreNodeId>,
        nodes: Arc<HashMap<FyreNodeId, FyreNode>>,
    ) -> Self {
        Self {
            root_id,
            nodes,
            focused_node_id: None,
            last_applied_sequence: 0,
            pending_scrolls: Vec::new(),
            dirty_nodes: HashSet::new(),
            text_drafts: HashMap::new(),
            control_edit_revisions: HashMap::new(),
        }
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
        Arc::make_mut(&mut self.nodes).get_mut(&id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn nodes(&self) -> &HashMap<FyreNodeId, FyreNode> {
        &self.nodes
    }

    /// Cheap O(1) shared reference to the current node map (used by `<UniformList>` lazy virtualization).
    #[must_use]
    pub fn nodes_arc(&self) -> Arc<HashMap<FyreNodeId, FyreNode>> {
        Arc::clone(&self.nodes)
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
            && let Some(n) = Arc::make_mut(&mut self.nodes).get_mut(&prev)
        {
            n.interaction_states.remove(FyreInteractionStates::FOCUS);
        }
        self.focused_node_id = node_id;
        if let Some(next) = node_id
            && let Some(n) = Arc::make_mut(&mut self.nodes).get_mut(&next)
        {
            n.interaction_states.insert(FyreInteractionStates::FOCUS);
        }
    }

    #[must_use]
    pub const fn last_applied_sequence(&self) -> u64 {
        self.last_applied_sequence
    }

    /// Sets sequence tracking explicitly (used for resync recovery or wraparound conformance tests).
    pub fn set_last_applied_sequence(&mut self, sequence: u64) {
        self.last_applied_sequence = sequence;
    }

    /// Resets sequence tracking (e.g., before receiving a resync snapshot).
    pub fn reset_sequence(&mut self) {
        self.last_applied_sequence = 0;
    }

    /// Allocates the next strictly monotonic non-zero `edit_revision` (`u64::MAX -> 1`) for `node_id`
    /// without mutating any DOM attributes locally (`SPEC.md` §4.4.5).
    pub fn next_edit_revision(&mut self, node_id: FyreNodeId) -> u64 {
        let entry = self.control_edit_revisions.entry(node_id).or_insert(0);
        *entry = next_commit_sequence(*entry);
        *entry
    }

    /// Records a local unidirectional text control edit (draft text + UTF-16 selection) and returns
    /// the new monotonic `edit_revision` to attach to `FyreInputEvent::EditControl`.
    ///
    /// Strictly NEVER mutates `node.attributes`!
    pub fn record_local_text_edit(
        &mut self,
        node_id: FyreNodeId,
        new_text: impl Into<String>,
        selection_start_utf16: Option<i32>,
        selection_end_utf16: Option<i32>,
    ) -> u64 {
        let text = new_text.into();
        let rev = self
            .text_drafts
            .entry(node_id)
            .or_default()
            .record_local_edit(text, selection_start_utf16, selection_end_utf16);
        self.control_edit_revisions.insert(node_id, rev);
        rev
    }

    /// Returns the active unidirectional [`FyreTextDraftState`] for `node_id`, if any.
    #[must_use]
    pub fn text_draft(&self, node_id: FyreNodeId) -> Option<&FyreTextDraftState> {
        self.text_drafts.get(&node_id)
    }

    /// Updates IME composition status for `node_id` without emitting an edit event.
    pub fn set_ime_active(&mut self, node_id: FyreNodeId, active: bool) {
        self.text_drafts.entry(node_id).or_default().ime_active = active;
    }

    pub fn drain_scroll_requests(&mut self) -> Vec<PendingScrollRequest> {
        std::mem::take(&mut self.pending_scrolls)
    }

    pub fn take_dirty_nodes(&mut self) -> HashSet<FyreNodeId> {
        std::mem::take(&mut self.dirty_nodes)
    }

    /// Shrinks internal hash tables on memory pressure (`SPEC.md` §4.4).
    pub fn shrink_if_needed(&mut self) {
        if let Some(map) = Arc::get_mut(&mut self.nodes) {
            map.shrink_to_fit();
        }
        self.dirty_nodes.shrink_to_fit();
        self.pending_scrolls.shrink_to_fit();
        self.text_drafts.shrink_to_fit();
        self.control_edit_revisions.shrink_to_fit();
    }

    /// Clears all nodes iteratively without call-stack recursion.
    pub fn clear(&mut self, geometry: Option<&GeometrySnapshot>) {
        self.root_id = None;
        self.focused_node_id = None;
        self.nodes = Arc::new(HashMap::new());
        self.dirty_nodes.clear();
        self.pending_scrolls.clear();
        self.text_drafts.clear();
        self.control_edit_revisions.clear();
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
        text_content_in_map(&self.nodes, node_id)
    }

    /// Captures a deep, immutable [`FyreNodeSnapshot`] with an O(1) cached [`Arc<FyreNodeStore>`]
    /// iteratively (safe at 2,000+ depth).
    #[must_use]
    pub fn capture_snapshot(
        &self,
        url: impl Into<String>,
        title: Option<String>,
    ) -> Option<FyreNodeSnapshot> {
        let root_id = self.root_id?;
        let root = self.export_subtree(root_id)?;
        let cached_store = Arc::new(FyreNodeStore {
            root_id: self.root_id,
            nodes: Arc::clone(&self.nodes),
            focused_node_id: self.focused_node_id,
            last_applied_sequence: self.last_applied_sequence,
            pending_scrolls: Vec::new(),
            dirty_nodes: HashSet::new(),
            text_drafts: self.text_drafts.clone(),
            control_edit_revisions: self.control_edit_revisions.clone(),
        });
        Some(FyreNodeSnapshot {
            root,
            captured_sequence: self.last_applied_sequence,
            url: url.into(),
            title,
            cached_store,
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

    /// Applies an atomic [`RenderCommit`] enforcing:
    /// - Strict commit sequencing (`0` rejected, `u64::MAX -> 1` wraparound, duplicate sequence
    ///   ignored idempotently, sequence gap -> `FYRE-BRIDGE-001` + `needs_resync` with zero mutation).
    /// - True all-or-nothing transactional rollback on ANY failing op (duplicate ID, live collision /
    ///   cycle, missing parent, missing previous sibling, out-of-bounds style index, `MAX_TREE_NODES`).
    /// - Strictly unidirectional `SetControlState` with `acknowledged_edit_revision` reconciliation
    ///   (NEVER mutating DOM attributes locally).
    /// - Iterative DFS insertion/teardown safe at 2,000+ depth.
    pub fn apply_commit(
        &mut self,
        commit: &RenderCommit,
        geometry: Option<&GeometrySnapshot>,
    ) -> CommitApplyResult {
        let mut res = CommitApplyResult::default();

        // 1. Validate commit sequence (`SPEC.md` §4.4).
        match classify_commit_sequence(self.last_applied_sequence, commit.sequence) {
            SequenceCheck::ZeroInvalid => {
                res.needs_resync = true;
                res.diagnostics.push(FyreDiagnostic::error(
                    diag_codes::BRIDGE_SEQUENCE_GAP,
                    "Rejected RenderCommit with invalid sequence == 0; requesting resync.",
                ));
                return res;
            }
            SequenceCheck::Duplicate => {
                res.duplicate_ignored = true;
                return res;
            }
            SequenceCheck::Gap { expected, got } => {
                res.needs_resync = true;
                res.diagnostics.push(FyreDiagnostic::error(
                    diag_codes::BRIDGE_SEQUENCE_GAP,
                    format!(
                        "RenderCommit sequence gap: expected {expected}, received {got} (last={}); requesting resync.",
                        self.last_applied_sequence
                    ),
                ));
                return res;
            }
            SequenceCheck::Valid => {}
        }

        // 2. Apply operations inside a transactional undo log; roll back completely on ANY error.
        let mut undo_log: Vec<UndoEntry> = Vec::with_capacity(commit.ops.len());
        let mut pending_scrolls_batch: Vec<PendingScrollRequest> = Vec::new();
        let mut dirty_batch: HashSet<FyreNodeId> = HashSet::new();
        let mut removed_for_geo: Vec<FyreNodeId> = Vec::new();
        let mut reset_geo = false;

        let apply_result: Result<(), FyreDiagnostic> = (|| {
            for op in &commit.ops {
                match op {
                    RenderOp::ReplaceRoot { root } => {
                        if let Some(dup) = root.find_duplicate_id() {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected ResetDocument containing duplicate NodeID {dup} (DAG cycle)."),
                            )
                            .with_node(dup));
                        }
                        let sub_count = count_subtree_nodes(root);
                        if sub_count > MAX_TREE_NODES {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("ResetDocument exceeds MAX_TREE_NODES ({MAX_TREE_NODES})."),
                            ));
                        }
                        let old_nodes =
                            std::mem::replace(&mut self.nodes, Arc::new(HashMap::new()));
                        let old_drafts = std::mem::take(&mut self.text_drafts);
                        undo_log.push(UndoEntry::ReplaceAll {
                            old_root: self.root_id,
                            old_nodes,
                            old_focus: self.focused_node_id,
                            old_drafts,
                        });
                        self.focused_node_id = None;
                        self.insert_subtree_iterative(root, None, &mut dirty_batch);
                        self.root_id = Some(root.id);
                        reset_geo = true;
                        removed_for_geo.clear();
                    }
                    RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                        if let Some(dup) = node.find_duplicate_id() {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected InsertSubtree containing intra-subtree duplicate NodeID {dup}."),
                            )
                            .with_node(dup));
                        }
                        if let Some(existing) = self.find_colliding_id(node) {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("Rejected InsertSubtree colliding with live NodeID {existing}."),
                            )
                            .with_node(existing));
                        }
                        let sub_count = count_subtree_nodes(node);
                        if self.nodes.len().saturating_add(sub_count) > MAX_TREE_NODES {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("InsertSubtree exceeds MAX_TREE_NODES ({MAX_TREE_NODES})."),
                            ));
                        }
                        let Some(parent) = self.nodes.get(parent_id) else {
                            return Err(FyreDiagnostic::error(
                                diag_codes::BRIDGE_SEQUENCE_GAP,
                                format!("InsertSubtree parent {parent_id} not found."),
                            )
                            .with_node(*parent_id));
                        };
                        let insert_idx = match previous_sibling_id {
                            None => 0,
                            Some(prev_id) => {
                                let Some(pos) =
                                    parent.child_ids.iter().position(|&cid| cid == *prev_id)
                                else {
                                    return Err(FyreDiagnostic::error(
                                        diag_codes::BRIDGE_SEQUENCE_GAP,
                                        format!(
                                            "InsertSubtree previous_sibling {prev_id} is not a child of {parent_id}."
                                        ),
                                    )
                                    .with_node(*prev_id));
                                };
                                pos + 1
                            }
                        };

                        let inserted_ids =
                            self.insert_subtree_iterative(node, Some(*parent_id), &mut dirty_batch);
                        if let Some(parent_mut) = Arc::make_mut(&mut self.nodes).get_mut(parent_id)
                        {
                            parent_mut.child_ids.insert(insert_idx, node.id);
                        }
                        undo_log.push(UndoEntry::InsertSubtree {
                            parent_id: *parent_id,
                            inserted_root_id: node.id,
                            inserted_ids,
                        });
                        dirty_batch.insert(*parent_id);
                        dirty_batch.insert(node.id);
                    }
                    RenderOp::RemoveNode { node_id } => {
                        if let Some(undo) = self.remove_subtree_iterative(
                            *node_id,
                            &mut dirty_batch,
                            &mut removed_for_geo,
                        ) {
                            undo_log.push(undo);
                        }
                    }
                    RenderOp::SetAttribute { node_id, name, value } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.attributes.insert(name.clone(), value.clone());
                                if name == "style" {
                                    node.inline_style = Some(value.clone());
                                }
                                node.style_revision = node.style_revision.saturating_add(1);
                                node.aria =
                                    WaiAriaMetadata::from_attributes(&node.attributes, None);
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::RemoveAttribute { node_id, name } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.attributes.remove(name);
                                if name == "style" {
                                    node.inline_style = None;
                                }
                                node.style_revision = node.style_revision.saturating_add(1);
                                node.aria =
                                    WaiAriaMetadata::from_attributes(&node.attributes, None);
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::SetText { node_id, text } => {
                        let mut child_ids = Vec::new();
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.text.clone_from(text);
                                if node.kind == FyreNodeKind::Element {
                                    child_ids = node.child_ids.clone();
                                }
                                dirty_batch.insert(*node_id);
                                if let Some(pid) = node.parent_id {
                                    dirty_batch.insert(pid);
                                }
                            }
                        }
                        if !child_ids.is_empty() {
                            let mut updated_first = false;
                            for cid in child_ids {
                                if let Some(prev_child) = self.nodes.get(&cid).cloned()
                                    && prev_child.kind == FyreNodeKind::Text
                                {
                                    undo_log.push(UndoEntry::NodeSnapshot {
                                        node_id: cid,
                                        previous: Box::new(prev_child),
                                    });
                                    if let Some(child) =
                                        Arc::make_mut(&mut self.nodes).get_mut(&cid)
                                    {
                                        if !updated_first {
                                            child.text.clone_from(text);
                                            updated_first = true;
                                        } else {
                                            child.text.clear();
                                        }
                                        dirty_batch.insert(cid);
                                    }
                                }
                            }
                        }
                    }
                    RenderOp::SetControlState { node_id, state, acknowledged_edit_revision } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            let prev_draft = self.text_drafts.get(node_id).cloned();
                            let effective_state = if matches!(state, FyreControlState::Text { .. })
                            {
                                undo_log.push(UndoEntry::DraftSnapshot {
                                    node_id: *node_id,
                                    previous: prev_draft,
                                });
                                let draft = self.text_drafts.entry(*node_id).or_default();
                                match draft
                                    .reconcile_server_state(state, *acknowledged_edit_revision)
                                {
                                    DraftReconcileAction::ApplyAuthoritative => state.clone(),
                                    DraftReconcileAction::IgnoreStaleEcho
                                    | DraftReconcileAction::PreserveCursorAndIme => {
                                        FyreControlState::Text {
                                            value: draft.draft_text.clone(),
                                            selection_start: draft.selection_start_utf16,
                                            selection_end: draft.selection_end_utf16,
                                        }
                                    }
                                }
                            } else {
                                state.clone()
                            };

                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                // Strictly unidirectional: NEVER write back into `node.attributes`!
                                node.control_state = Some(effective_state.clone());
                                node.acknowledged_edit_revision = *acknowledged_edit_revision;
                                if let FyreControlState::Checked(b) = effective_state {
                                    node.interaction_states
                                        .set(FyreInteractionStates::CHECKED, b);
                                }
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::SetFocus { node_id } => {
                        let old_focus = self.focused_node_id;
                        if let Some(prev_id) = old_focus
                            && let Some(prev_node) = self.nodes.get(&prev_id).cloned()
                        {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: prev_id,
                                previous: Box::new(prev_node),
                            });
                        }
                        if let Some(next_id) = *node_id
                            && let Some(next_node) = self.nodes.get(&next_id).cloned()
                        {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: next_id,
                                previous: Box::new(next_node),
                            });
                        }
                        undo_log.push(UndoEntry::SetFocus { old_focus });
                        self.set_focused_node_id(*node_id);
                    }
                    RenderOp::SetInteractionStates { node_id, states } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.interaction_states = *states;
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::ScrollTo { node_id, x, y, animated } => {
                        let sx = if x.is_finite() { *x } else { 0.0 };
                        let sy = if y.is_finite() { *y } else { 0.0 };
                        pending_scrolls_batch.push(PendingScrollRequest::ScrollTo {
                            node_id: *node_id,
                            x: sx,
                            y: sy,
                            animated: *animated,
                        });
                    }
                    RenderOp::ScrollIntoView { node_id, anchor, animated } => {
                        pending_scrolls_batch.push(PendingScrollRequest::ScrollIntoView {
                            node_id: *node_id,
                            anchor: *anchor,
                            animated: *animated,
                        });
                    }
                    RenderOp::SetResolvedStyles { node_id, statements } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.resolved_styles = statements.clone().unwrap_or_default();
                                node.style_revision = node.style_revision.saturating_add(1);
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::SetInternedStyles { node_id, style_indices } => {
                        let mut resolved = Vec::with_capacity(style_indices.len());
                        for &idx in style_indices {
                            if let Some(stmt) = commit.style_table.get(idx) {
                                resolved.push(stmt.clone());
                            } else {
                                return Err(FyreDiagnostic::error(
                                    diag_codes::BRIDGE_SEQUENCE_GAP,
                                    format!(
                                        "Out-of-bounds style_table index {idx} (len={}) on {node_id}.",
                                        commit.style_table.len()
                                    ),
                                )
                                .with_node(*node_id));
                            }
                        }
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.resolved_styles = resolved;
                                node.style_revision = node.style_revision.saturating_add(1);
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                    RenderOp::ClearStyles { node_id } => {
                        if let Some(prev) = self.nodes.get(node_id).cloned() {
                            undo_log.push(UndoEntry::NodeSnapshot {
                                node_id: *node_id,
                                previous: Box::new(prev),
                            });
                            if let Some(node) = Arc::make_mut(&mut self.nodes).get_mut(node_id) {
                                node.resolved_styles.clear();
                                node.style_revision = node.style_revision.saturating_add(1);
                                dirty_batch.insert(*node_id);
                            }
                        }
                    }
                }
            }
            Ok(())
        })();

        if let Err(diag) = apply_result {
            self.rollback(undo_log);
            res.needs_resync = true;
            res.diagnostics.push(diag);
            return res;
        }

        // Commit succeeded: publish dirty nodes, scroll commands, and geometry updates atomically.
        self.dirty_nodes.extend(dirty_batch);
        self.pending_scrolls.extend(pending_scrolls_batch);
        if let Some(geo) = geometry {
            if reset_geo {
                geo.reset();
            } else {
                for id in removed_for_geo {
                    geo.remove_node(id);
                }
            }
        }
        self.last_applied_sequence = commit.sequence;
        res.applied = true;
        res
    }

    fn rollback(&mut self, undo_log: Vec<UndoEntry>) {
        for entry in undo_log.into_iter().rev() {
            match entry {
                UndoEntry::ReplaceAll { old_root, old_nodes, old_focus, old_drafts } => {
                    self.root_id = old_root;
                    self.nodes = old_nodes;
                    self.focused_node_id = old_focus;
                    self.text_drafts = old_drafts;
                }
                UndoEntry::InsertSubtree { parent_id, inserted_root_id, inserted_ids } => {
                    let map = Arc::make_mut(&mut self.nodes);
                    if let Some(parent) = map.get_mut(&parent_id) {
                        parent.child_ids.retain(|&c| c != inserted_root_id);
                    }
                    for id in inserted_ids {
                        map.remove(&id);
                    }
                }
                UndoEntry::RemoveSubtree {
                    parent_id,
                    index_in_parent,
                    removed_root_id,
                    removed_nodes,
                    old_root,
                    old_focus,
                } => {
                    let map = Arc::make_mut(&mut self.nodes);
                    for n in removed_nodes {
                        map.insert(n.id, n);
                    }
                    if let (Some(pid), Some(idx)) = (parent_id, index_in_parent)
                        && let Some(parent) = map.get_mut(&pid)
                    {
                        let safe_idx = idx.min(parent.child_ids.len());
                        parent.child_ids.insert(safe_idx, removed_root_id);
                    }
                    self.root_id = old_root;
                    self.focused_node_id = old_focus;
                }
                UndoEntry::NodeSnapshot { node_id, previous } => {
                    Arc::make_mut(&mut self.nodes).insert(node_id, *previous);
                }
                UndoEntry::SetFocus { old_focus } => {
                    self.focused_node_id = old_focus;
                }
                UndoEntry::DraftSnapshot { node_id, previous } => {
                    if let Some(draft) = previous {
                        self.text_drafts.insert(node_id, draft);
                    } else {
                        self.text_drafts.remove(&node_id);
                    }
                }
            }
        }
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
    fn insert_subtree_iterative(
        &mut self,
        root: &FyreSubtreeNode,
        parent_id: Option<FyreNodeId>,
        dirty_batch: &mut HashSet<FyreNodeId>,
    ) -> Vec<FyreNodeId> {
        let map = Arc::make_mut(&mut self.nodes);
        let mut inserted_ids = Vec::new();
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
                acknowledged_edit_revision: 0,
                aria,
            };
            map.insert(sub.id, node);
            inserted_ids.push(sub.id);
            dirty_batch.insert(sub.id);
            for child in sub.children.iter().rev() {
                stack.push((child, Some(sub.id)));
            }
        }
        inserted_ids
    }

    /// Iterative DFS removal safe at 2,000+ depth (`SPEC.md` §4.4), returning an [`UndoEntry`]
    /// for transactional rollback if a later op in the same commit fails.
    fn remove_subtree_iterative(
        &mut self,
        target_id: FyreNodeId,
        dirty_batch: &mut HashSet<FyreNodeId>,
        removed_for_geo: &mut Vec<FyreNodeId>,
    ) -> Option<UndoEntry> {
        if !self.nodes.contains_key(&target_id) {
            return None;
        }
        let old_root = self.root_id;
        let old_focus = self.focused_node_id;
        let parent_id = self.nodes.get(&target_id).and_then(|n| n.parent_id);
        let mut index_in_parent = None;
        let map = Arc::make_mut(&mut self.nodes);
        if let Some(pid) = parent_id
            && let Some(parent) = map.get_mut(&pid)
        {
            index_in_parent = parent.child_ids.iter().position(|&cid| cid == target_id);
            if let Some(idx) = index_in_parent {
                parent.child_ids.remove(idx);
            }
            dirty_batch.insert(pid);
        }
        if self.root_id == Some(target_id) {
            self.root_id = None;
        }
        let mut removed_nodes = Vec::new();
        let mut stack = vec![target_id];
        while let Some(id) = stack.pop() {
            if self.focused_node_id == Some(id) {
                self.focused_node_id = None;
            }
            removed_for_geo.push(id);
            if let Some(removed) = map.remove(&id) {
                for &cid in &removed.child_ids {
                    stack.push(cid);
                }
                removed_nodes.push(removed);
            }
        }
        Some(UndoEntry::RemoveSubtree {
            parent_id,
            index_in_parent,
            removed_root_id: target_id,
            removed_nodes,
            old_root,
            old_focus,
        })
    }
}

/// Iterative flattened text collector operating on any borrowed node map (shared by `FyreNodeStore`
/// and lazy `<UniformList>` virtualized row renderers).
#[must_use]
pub fn text_content_in_map(nodes: &HashMap<FyreNodeId, FyreNode>, node_id: FyreNodeId) -> String {
    let mut out = String::new();
    let mut stack = vec![node_id];
    while let Some(id) = stack.pop() {
        let Some(node) = nodes.get(&id) else {
            continue;
        };
        let has_inline_fallback = node.kind == FyreNodeKind::Element
            && !node.text.is_empty()
            && !node.child_ids.iter().any(|cid| {
                nodes.get(cid).is_some_and(|c| c.kind == FyreNodeKind::Text)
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

fn count_subtree_nodes(root: &FyreSubtreeNode) -> usize {
    let mut count = 0usize;
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        count = count.saturating_add(1);
        for c in &n.children {
            stack.push(c);
        }
    }
    count
}
