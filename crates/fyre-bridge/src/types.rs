//! Core Fyre bridge data types for VML 2.0 (`text/gpui+vml`) and VSS 1.0 (`text/gpui+vss`).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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

/// All 22 normative `FYRE-*` diagnostic codes (`SPEC.md` §11.1).
pub mod diag_codes {
    pub const TAG_UNKNOWN: &str = "FYRE-TAG-001";
    pub const TAG_CASING: &str = "FYRE-TAG-002";
    pub const TAG_CONTEXT: &str = "FYRE-TAG-003";
    pub const MOD_UNKNOWN: &str = "FYRE-MOD-001";
    pub const MOD_INVALID_ARG: &str = "FYRE-MOD-002";
    pub const MOD_CONTEXT_MISMATCH: &str = "FYRE-MOD-003";
    pub const MOD_LIMIT_EXCEEDED: &str = "FYRE-MOD-004";
    pub const ATTR_SANITIZED: &str = "FYRE-ATTR-001";
    pub const VIEW_FAULT: &str = "FYRE-VIEW-001";
    pub const VIEW_CONSTRAINT: &str = "FYRE-VIEW-002";
    pub const EVT_INVALID_JSON: &str = "FYRE-EVT-001";
    pub const EVT_SUPPRESSED: &str = "FYRE-EVT-002";
    pub const BRIDGE_SEQUENCE_GAP: &str = "FYRE-BRIDGE-001";
    pub const ENV_DETACHED: &str = "FYRE-ENV-001";
    pub const NAV_MOUNT_TIMEOUT: &str = "FYRE-NAV-001";
    pub const NAV_UNMOUNT_STALE: &str = "FYRE-NAV-002";
    pub const NAV_ERROR: &str = "FYRE-NAV-003";
    pub const LIFECYCLE_CACHE_ERROR: &str = "FYRE-LIFECYCLE-001";
    pub const FONT_LOAD_ERROR: &str = "FYRE-FONT-001";
    pub const FONT_UNSUPPORTED_CONTAINER: &str = "FYRE-FONT-002";
    pub const CONSOLE_MESSAGE: &str = "FYRE-CONSOLE-001";
    pub const DEVTOOLS_ERROR: &str = "FYRE-DEVTOOLS-001";

    /// Complete ordered list of all 22 normative `FYRE-*` codes.
    pub const ALL: [&str; 22] = [
        TAG_UNKNOWN,
        TAG_CASING,
        TAG_CONTEXT,
        MOD_UNKNOWN,
        MOD_INVALID_ARG,
        MOD_CONTEXT_MISMATCH,
        MOD_LIMIT_EXCEEDED,
        ATTR_SANITIZED,
        VIEW_FAULT,
        VIEW_CONSTRAINT,
        EVT_INVALID_JSON,
        EVT_SUPPRESSED,
        BRIDGE_SEQUENCE_GAP,
        ENV_DETACHED,
        NAV_MOUNT_TIMEOUT,
        NAV_UNMOUNT_STALE,
        NAV_ERROR,
        LIFECYCLE_CACHE_ERROR,
        FONT_LOAD_ERROR,
        FONT_UNSUPPORTED_CONTAINER,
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
    /// A case-sensitive VML element node (e.g., `Div`, `VStack`, `Button`).
    Element,
    /// A text content node.
    Text,
    /// A grouping fragment (e.g., document root wrapper or template fragment).
    Fragment,
}

/// Bitmask of interactive and pseudo-class states currently active on a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FyreInteractionStates(u8);

impl FyreInteractionStates {
    pub const NONE: Self = Self(0);
    pub const HOVER: Self = Self(1 << 0);
    pub const ACTIVE: Self = Self(1 << 1);
    pub const FOCUS: Self = Self(1 << 2);
    pub const FOCUS_VISIBLE: Self = Self(1 << 3);
    pub const DISABLED: Self = Self(1 << 4);
    pub const CHECKED: Self = Self(1 << 5);

    #[must_use]
    pub const fn bits(self) -> u8 {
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

/// All 8 normative `ControlState` schemas synchronized between Fyre hosts and native controls.
#[derive(Debug, Clone, PartialEq)]
pub enum FyreControlState {
    /// No interactive control state (schema 0).
    None,
    /// Text field / editor string value with optional selection range (schema 1).
    Text {
        value: String,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    },
    /// Boolean toggle / checkbox / switch / disclosure state (schema 2).
    Checked(bool),
    /// Single or multi-item selection values (schema 3).
    Selection(Vec<String>),
    /// Numeric slider / stepper / progress / gauge state (schema 4).
    Numeric {
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    },
    /// ISO-8601 date string (schema 5).
    Date(String),
    /// Multiple ISO-8601 date strings (schema 6).
    MultiDate(Vec<String>),
    /// CSS color string (schema 7).
    Color(String),
}

impl FyreControlState {
    /// Constructs a text control state without selection bounds.
    #[must_use]
    pub fn text(value: impl Into<String>) -> Self {
        Self::Text { value: value.into(), selection_start: None, selection_end: None }
    }

    /// Constructs a text control state with optional selection bounds.
    #[must_use]
    pub fn text_with_selection(
        value: impl Into<String>,
        selection_start: Option<i32>,
        selection_end: Option<i32>,
    ) -> Self {
        Self::Text { value: value.into(), selection_start, selection_end }
    }

    /// Constructs a numeric control state without bounds.
    #[must_use]
    pub const fn number(value: f64) -> Self {
        Self::Numeric { value, min: None, max: None, step: None }
    }

    /// Constructs a numeric control state with optional `min`/`max`/`step` bounds.
    #[must_use]
    pub const fn number_with_bounds(
        value: f64,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
    ) -> Self {
        Self::Numeric { value, min, max, step }
    }

    /// Constructs a single-item selection state.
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
    pub const fn selection_start(&self) -> Option<i32> {
        match self {
            Self::Text { selection_start, .. } => *selection_start,
            _ => None,
        }
    }

    #[must_use]
    pub const fn selection_end(&self) -> Option<i32> {
        match self {
            Self::Text { selection_end, .. } => *selection_end,
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Checked(b) => Some(*b),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_number(&self) -> Option<f64> {
        match self {
            Self::Numeric { value, .. } => Some(*value),
            _ => None,
        }
    }

    #[must_use]
    pub const fn min(&self) -> Option<f64> {
        match self {
            Self::Numeric { min, .. } => *min,
            _ => None,
        }
    }

    #[must_use]
    pub const fn max(&self) -> Option<f64> {
        match self {
            Self::Numeric { max, .. } => *max,
            _ => None,
        }
    }

    #[must_use]
    pub const fn step(&self) -> Option<f64> {
        match self {
            Self::Numeric { step, .. } => *step,
            _ => None,
        }
    }

    #[must_use]
    pub fn as_selection(&self) -> Option<&str> {
        match self {
            Self::Selection(items) => items.first().map(String::as_str),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_selections(&self) -> Option<&[String]> {
        match self {
            Self::Selection(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

/// Immutable snapshot of a VML node and its descendant subtree.
#[derive(Debug, Clone, PartialEq)]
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

    /// Finds a node in this subtree by its [`FyreNodeId`] iteratively.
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

    /// Finds a mutable node in this subtree by its [`FyreNodeId`] iteratively.
    pub fn find_by_id_mut(&mut self, id: FyreNodeId) -> Option<&mut Self> {
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id == id {
                return Some(node);
            }
            for child in node.children.iter_mut().rev() {
                stack.push(child);
            }
        }
        None
    }

    /// Finds the first element node in this subtree whose `id` XML attribute equals `attr_id`.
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

    /// Verifies there are no duplicate [`FyreNodeId`]s within this subtree iteratively (O(N)).
    #[must_use]
    pub fn find_duplicate_id(&self) -> Option<FyreNodeId> {
        let mut seen = HashSet::new();
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if !seen.insert(node.id) {
                return Some(node.id);
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        None
    }

    /// Returns the maximum [`FyreNodeId`] anywhere in this subtree iteratively.
    #[must_use]
    pub fn max_node_id(&self) -> FyreNodeId {
        let mut max_id = self.id.0;
        let mut stack = vec![self];
        while let Some(node) = stack.pop() {
            if node.id.0 > max_id {
                max_id = node.id.0;
            }
            for child in &node.children {
                stack.push(child);
            }
        }
        FyreNodeId(max_id)
    }

    /// Iteratively clones this subtree while reassigning fresh sequential [`FyreNodeId`]s (safe at 2,000+ depth).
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

    pub(crate) fn to_json_value(&self) -> JsonValue {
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
        let obj = val.as_object()?;
        let id = FyreNodeId(obj.get("id").and_then(JsonValue::as_u64).unwrap_or(1));
        let kind = match obj.get("kind").and_then(JsonValue::as_str).unwrap_or("element") {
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
            .map(|arr| arr.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let children = obj
            .get("children")
            .and_then(JsonValue::as_array)
            .map(|arr| arr.iter().filter_map(Self::from_json_value).collect())
            .unwrap_or_default();
        let control_state = (kind == FyreNodeKind::Element)
            .then(|| crate::vml_parser::infer_control_state(&tag, &attributes))
            .flatten();
        let interaction_states = if kind == FyreNodeKind::Element {
            crate::vml_parser::infer_interaction_states(&attributes, control_state.as_ref())
        } else {
            FyreInteractionStates::NONE
        };
        Some(Self {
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
        })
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

/// All 13 normative atomic mutation operations applied to a tab's rendered document tree.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderOp {
    /// Replaces the entire tab root with a new subtree (`ResetDocument`, tag 0).
    ReplaceRoot { root: FyreSubtreeNode },
    /// Inserts a subtree under `parent_id` after `previous_sibling_id` (`InsertSubtree`, tag 1).
    InsertSubtree {
        parent_id: FyreNodeId,
        previous_sibling_id: Option<FyreNodeId>,
        node: FyreSubtreeNode,
    },
    /// Stages or registers a detached node before [`Self::InsertChild`].
    CreateNode { node: FyreSubtreeNode },
    /// Inserts a previously staged node as a child of `parent_id` at `index`.
    InsertChild { parent_id: FyreNodeId, child_id: FyreNodeId, index: usize },
    /// Removes a node and its descendants from the tree (`RemoveNode`, tag 2).
    RemoveNode { node_id: FyreNodeId },
    /// Sets or updates an exact-case attribute on a node (`SetAttribute`, tag 3).
    SetAttribute { node_id: FyreNodeId, name: String, value: String },
    /// Removes an attribute from a node (`RemoveAttribute`, tag 4).
    RemoveAttribute { node_id: FyreNodeId, name: String },
    /// Replaces the text content of a text node (`SetText`, tag 5).
    SetText { node_id: FyreNodeId, text: String },
    /// Updates live interactive control state directly (`SetControlState`, tag 6).
    SetControlState { node_id: FyreNodeId, state: FyreControlState },
    /// Programmatically moves keyboard focus to `node_id` or clears focus (`SetFocus`, tag 7).
    SetFocus { node_id: Option<FyreNodeId> },
    /// Updates interactive pseudo-class state bitmask (`SetInteractionStates`, tag 8).
    SetInteractionStates { node_id: FyreNodeId, states: FyreInteractionStates },
    /// Scrolls a scrollable container to `(x, y)` (`ScrollTo`, tag 9).
    ScrollTo { node_id: FyreNodeId, x: f64, y: f64, animated: bool },
    /// Scrolls a node into view according to `anchor` (`ScrollIntoView`, tag 10).
    ScrollIntoView { node_id: FyreNodeId, anchor: FyreScrollAnchor, animated: bool },
    /// Replaces resolved VSS modifier statements directly (`SetResolvedStyles`, tag 11).
    SetResolvedStyles { node_id: FyreNodeId, statements: Option<Vec<String>> },
    /// Assigns resolved VSS modifier statements by indexing into [`RenderCommit::style_table`] (tag 12).
    SetInternedStyles { node_id: FyreNodeId, style_indices: Vec<usize> },
    /// Clears all resolved VSS modifier statements from a node.
    ClearStyles { node_id: FyreNodeId },
}

/// Severity level for structured `FYRE-*` diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FyreDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// Structured diagnostic record (`SPEC.md` §11.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreDiagnostic {
    pub severity: FyreDiagnosticSeverity,
    pub category: String,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub node_id: Option<FyreNodeId>,
}

impl FyreDiagnostic {
    #[must_use]
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code_str = code.into();
        let category = category_for_code(&code_str).to_owned();
        Self {
            severity: FyreDiagnosticSeverity::Info,
            category,
            code: code_str,
            message: message.into(),
            hint: None,
            node_id: None,
        }
    }

    #[must_use]
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code_str = code.into();
        let category = category_for_code(&code_str).to_owned();
        Self {
            severity: FyreDiagnosticSeverity::Warning,
            category,
            code: code_str,
            message: message.into(),
            hint: None,
            node_id: None,
        }
    }

    #[must_use]
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        let code_str = code.into();
        let category = category_for_code(&code_str).to_owned();
        Self {
            severity: FyreDiagnosticSeverity::Error,
            category,
            code: code_str,
            message: message.into(),
            hint: None,
            node_id: None,
        }
    }

    #[must_use]
    pub fn with_node(mut self, node_id: FyreNodeId) -> Self {
        self.node_id = Some(node_id);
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

fn category_for_code(code: &str) -> &'static str {
    if code.starts_with("FYRE-TAG-") {
        "tag"
    } else if code.starts_with("FYRE-MOD-") {
        "modifier"
    } else if code.starts_with("FYRE-ATTR-") {
        "attribute"
    } else if code.starts_with("FYRE-VIEW-") {
        "view"
    } else if code.starts_with("FYRE-EVT-") {
        "event"
    } else if code.starts_with("FYRE-BRIDGE-") {
        "bridge"
    } else if code.starts_with("FYRE-ENV-") {
        "environment"
    } else if code.starts_with("FYRE-NAV-") {
        "navigation"
    } else if code.starts_with("FYRE-LIFECYCLE-") {
        "network"
    } else if code.starts_with("FYRE-FONT-") {
        "media"
    } else if code.starts_with("FYRE-CONSOLE-") {
        "console"
    } else {
        "general"
    }
}

/// Diagnostic observer callback registered on [`FyreDiagnosticLog`].
pub type FyreDiagnosticObserver = Arc<dyn Fn(&FyreDiagnostic) + Send + Sync>;

/// Unified diagnostic collector with 1,024-key FIFO deduplication ring, observer hub, and stderr sink.
#[derive(Clone)]
pub struct FyreDiagnosticLog {
    entries: Vec<FyreDiagnostic>,
    ring_order: VecDeque<(String, Option<FyreNodeId>, String)>,
    ring_set: HashSet<(String, Option<FyreNodeId>, String)>,
    max_keys: usize,
    minimum_severity: FyreDiagnosticSeverity,
    stderr_sink: bool,
    observers: Vec<(u64, FyreDiagnosticObserver)>,
    next_observer_id: u64,
}

impl fmt::Debug for FyreDiagnosticLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FyreDiagnosticLog")
            .field("entries", &self.entries.len())
            .field("dedupe_ring_len", &self.ring_set.len())
            .field("stderr_sink", &self.stderr_sink)
            .finish()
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
        let minimum_severity = if cfg!(debug_assertions) {
            FyreDiagnosticSeverity::Warning
        } else {
            FyreDiagnosticSeverity::Error
        };
        Self {
            entries: Vec::new(),
            ring_order: VecDeque::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            ring_set: HashSet::with_capacity(MAX_DIAGNOSTIC_DEDUPE_KEYS),
            max_keys: MAX_DIAGNOSTIC_DEDUPE_KEYS,
            minimum_severity,
            stderr_sink,
            observers: Vec::new(),
            next_observer_id: 1,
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
            minimum_severity: FyreDiagnosticSeverity::Info,
            stderr_sink: false,
            observers: Vec::new(),
            next_observer_id: 1,
        }
    }

    pub fn set_stderr_sink(&mut self, enabled: bool) {
        self.stderr_sink = enabled;
    }

    #[must_use]
    pub const fn stderr_sink_enabled(&self) -> bool {
        self.stderr_sink
    }

    pub fn set_minimum_severity(&mut self, severity: FyreDiagnosticSeverity) {
        self.minimum_severity = severity;
    }

    /// Registers an observer notified whenever a new unique diagnostic is recorded.
    pub fn add_observer(&mut self, observer: FyreDiagnosticObserver) -> u64 {
        let id = self.next_observer_id;
        self.next_observer_id = self.next_observer_id.saturating_add(1);
        self.observers.push((id, observer));
        id
    }

    /// Unregisters a previously added observer by token.
    pub fn remove_observer(&mut self, token: u64) {
        self.observers.retain(|(id, _)| *id != token);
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
        if self.stderr_sink && diag.severity >= self.minimum_severity {
            let sev = match diag.severity {
                FyreDiagnosticSeverity::Info => "INFO",
                FyreDiagnosticSeverity::Warning => "WARNING",
                FyreDiagnosticSeverity::Error => "ERROR",
            };
            if let Some(nid) = diag.node_id {
                eprintln!("[Fyre {sev}][{}][{}][{nid}] {}", diag.code, diag.category, diag.message);
            } else {
                eprintln!("[Fyre {sev}][{}][{}] {}", diag.code, diag.category, diag.message);
            }
        }
        for (_, obs) in &self.observers {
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
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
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
    pub revision: u64,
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

/// All 8 normative interactive user input events (`SPEC.md` §4.2).
#[derive(Debug, Clone, PartialEq)]
pub enum FyreInputEvent {
    /// Primary activation (click / Enter / Space) on an interactive element (tag 0).
    Activate { node_id: FyreNodeId },
    /// Value change emitted by an interactive control (tag 1).
    EditControl { node_id: FyreNodeId, state: FyreControlState },
    /// Hardware/software keyboard key event (tag 2).
    Key {
        node_id: Option<FyreNodeId>,
        key: String,
        code: String,
        is_down: bool,
        modifiers: u32,
    },
    /// IME composition event (tag 3).
    Ime { node_id: FyreNodeId, phase: FyreImePhase, text: String },
    /// Focus moved to `node_id` or blurred when `None` (tag 4).
    Focus { node_id: Option<FyreNodeId> },
    /// Pointer hover state transition on `node_id` (tag 5).
    Hover { node_id: FyreNodeId, is_hovering: bool },
    /// Custom event carrying a validated JSON payload (tag 6).
    CustomEvent { node_id: FyreNodeId, name: String, detail_json: Option<String> },
    /// Two-way `$binding` attribute mutation event (tag 7).
    AttributeMutation {
        node_id: FyreNodeId,
        name: String,
        value: Option<String>,
        event_name: String,
        detail_json: Option<String>,
    },
}

/// Validates a `CustomEvent` / `AttributeMutation` JSON payload per RFC 8259,
/// returning a `FYRE-EVT-001` diagnostic on error.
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

/// Modal dialog request awaiting a [`FyreDialogResponse`] from the UI layer.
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

/// Font slant style (`CRANE_EVENT_FONT_FACE`, wire `0..=2`).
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
    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "italic" => Self::Italic,
            "oblique" => Self::Oblique,
            _ => Self::Normal,
        }
    }
}

/// Font display strategy (`CRANE_EVENT_FONT_FACE`, wire `0..=4`).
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
    pub fn from_name(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "block" => Self::Block,
            "swap" => Self::Swap,
            "fallback" => Self::Fallback,
            "optional" => Self::Optional,
            _ => Self::Auto,
        }
    }
}

/// Remote or embedded `@font-face` / `<FontFace>` payload (`CRANE_EVENT_FONT_FACE`, kind 7).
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
            category: "console".to_owned(),
            code: diag_codes::CONSOLE_MESSAGE.to_owned(),
            message: self.message.clone(),
            hint: None,
            node_id: None,
        }
    }
}

/// Presentation hint carried on navigation commits (`PresentationHint`, `0..=5`).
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

/// Kind of navigation transition (`NavigationKind`, `0..=3`).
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
    Failed {
        tab_id: FyreTabId,
        url: String,
        status_code: Option<u16>,
        message: String,
        is_offline: bool,
    },
}

/// Connection and reachability state for a tab.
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

/// Complete immutable boot-time dialect & Custom Element manifest (`FYRE_WIRE_V1` `0x46595201`).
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

/// Parsed lifecycle `<head>` template definition (VML 2.0 §5).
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

/// Resolution tier in the VML 2.0 §5 4-tier lifecycle template cascade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FyreLifecycleTemplateTier {
    LiveHead,
    PersistedHead,
    AppBundled,
    BuiltIn,
}

/// VML 2.0 §5 4-tier lifecycle template store with per-origin SHA-256 Tier-2 on-disk JSON
/// persistence (`schemaVersion = 1`, `<= 128 KiB/origin`, `<= 32` origins LRU, non-destructive merge,
/// corrupt recovery emitting `FYRE-LIFECYCLE-001`).
#[derive(Debug, Clone)]
pub struct FyreLifecycleTemplateStore {
    active_origin: String,
    live_head: BTreeMap<FyreLifecycleTemplateKind, FyreLifecycleTemplate>,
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
            return PathBuf::from(xdg).join("fyre").join("gpui-lifecycle");
        }
        if let Ok(home) = env::var("HOME")
            && !home.trim().is_empty()
        {
            return PathBuf::from(home).join(".cache").join("fyre").join("gpui-lifecycle");
        }
        env::temp_dir().join("fyre-gpui-lifecycle-cache")
    }

    #[must_use]
    pub fn new() -> Self {
        let mut built_in = BTreeMap::new();
        built_in.insert(
            FyreLifecycleTemplateKind::Launch,
            build_builtin_template(
                FyreLifecycleTemplateKind::Launch,
                FyreLifecyclePresentation::Replace,
                "Launching Fyre GPUI...",
                "Initializing GPU-accelerated text/gpui+vml runtime.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Connecting,
            build_builtin_template(
                FyreLifecycleTemplateKind::Connecting,
                FyreLifecyclePresentation::Overlay,
                "Connecting...",
                "Loading VML document over text/gpui+vml.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Disconnected,
            build_builtin_template(
                FyreLifecycleTemplateKind::Disconnected,
                FyreLifecyclePresentation::Automatic,
                "Offline",
                "Network connection unavailable. Retry or open an offline-cached route.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::Error,
            build_builtin_template(
                FyreLifecycleTemplateKind::Error,
                FyreLifecyclePresentation::Replace,
                "Unable to Load Page",
                "An error occurred while loading this route.",
            ),
        );
        built_in.insert(
            FyreLifecycleTemplateKind::NotFound,
            build_builtin_template(
                FyreLifecycleTemplateKind::NotFound,
                FyreLifecyclePresentation::Replace,
                "404 Not Found",
                "The requested VML route could not be found.",
            ),
        );

        Self {
            active_origin: "local".to_owned(),
            live_head: BTreeMap::new(),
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

    /// Returns the SHA-256 cache file path for `origin` inside `dir`.
    #[must_use]
    pub fn cache_path_for_origin(dir: &Path, origin: &str) -> PathBuf {
        let hash = sha256_hex(origin.as_bytes());
        dir.join(format!("{hash}.json"))
    }

    /// Drains any `FYRE-LIFECYCLE-001` diagnostics accumulated during disk cache I/O.
    pub fn take_diagnostics(&mut self) -> Vec<FyreDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    #[must_use]
    pub fn active_origin(&self) -> &str {
        &self.active_origin
    }

    #[must_use]
    pub fn origin_from_url(url: &str) -> String {
        let trimmed = url.trim();
        if let Some((scheme, rest)) = trimmed.split_once("://") {
            let authority = rest.split('/').next().unwrap_or("");
            if !scheme.is_empty() && !authority.is_empty() {
                return format!("{}://{}", scheme.to_ascii_lowercase(), authority.to_ascii_lowercase());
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

    /// Replaces Tier 1 live `<head>` templates for the active document.
    /// Per `SPEC.md` §9.3 Non-Destructive Merge Rule, an empty `templates` list NEVER wipes
    /// previously cached Tier-2 templates for the active origin.
    pub fn set_live_templates(&mut self, templates: Vec<FyreLifecycleTemplate>, persist: bool) {
        self.live_head.clear();
        let origin = self.active_origin.clone();
        let mut persisted_any = false;
        for template in templates {
            if persist {
                self.persisted_by_origin
                    .entry(origin.clone())
                    .or_default()
                    .insert(template.kind, template.clone());
                persisted_any = true;
            }
            self.live_head.insert(template.kind, template);
        }
        if persisted_any {
            self.touch_origin_lru(&origin);
            self.evict_excess_origins();
            self.save_origin_to_disk(&origin);
        }
    }

    pub fn clear_live_templates(&mut self) {
        self.live_head.clear();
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
                let _ = fs::remove_file(Self::cache_path_for_origin(dir, &origin));
            }
        }
    }

    pub fn flush_to_disk(&mut self) {
        if self.cache_dir.is_none() {
            return;
        }
        let origins: Vec<String> = self.persisted_by_origin.keys().cloned().collect();
        for origin in origins {
            self.save_origin_to_disk(&origin);
        }
    }

    /// Registers a Tier 3 application-bundled lifecycle template.
    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.app_bundled.insert(template.kind, template);
    }

    /// Parses a bundled VML document via `crane_vml_parse_ex` and registers all extracted
    /// Tier-3 lifecycle templates (`SPEC.md` §5.2 & §9.3).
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

    #[must_use]
    pub fn resolve(
        &self,
        kind: FyreLifecycleTemplateKind,
    ) -> Option<(&FyreLifecycleTemplate, FyreLifecycleTemplateTier)> {
        if let Some(t) = self.live_head.get(&kind) {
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
                    let _ = fs::remove_file(Self::cache_path_for_origin(dir, &evicted));
                }
            }
        }
    }

    fn save_origin_to_disk(&mut self, origin: &str) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        let Some(templates) = self.persisted_by_origin.get(origin) else {
            return;
        };
        let updated_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let mut root_obj = BTreeMap::new();
        root_obj.insert(
            "schemaVersion".to_owned(),
            JsonValue::Number(f64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)),
        );
        root_obj.insert("origin".to_owned(), JsonValue::String(origin.to_owned()));
        #[allow(clippy::cast_precision_loss)]
        root_obj.insert("updatedAt".to_owned(), JsonValue::Number(updated_at as f64));
        let arr: Vec<JsonValue> = templates.values().map(FyreLifecycleTemplate::to_json_value).collect();
        root_obj.insert("templates".to_owned(), JsonValue::Array(arr));

        let payload = JsonValue::Object(root_obj).to_json_string();
        if payload.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!(
                    "Tier-2 lifecycle cache for '{origin}' exceeded 128 KiB budget ({} bytes); skipped write.",
                    payload.len()
                ),
            ));
            return;
        }
        if let Err(err) = fs::create_dir_all(dir) {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!("Failed to create Tier-2 lifecycle cache dir: {err}"),
            ));
            return;
        }
        let target = Self::cache_path_for_origin(dir, origin);
        let tmp = target.with_extension("json.tmp");
        if let Err(err) = fs::write(&tmp, payload.as_bytes()).and_then(|()| fs::rename(&tmp, &target)) {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!("Failed to persist Tier-2 lifecycle cache for '{origin}': {err}"),
            ));
        }
    }

    fn load_origin_from_disk(&mut self, origin: &str) {
        let Some(ref dir) = self.cache_dir else {
            return;
        };
        let path = Self::cache_path_for_origin(dir, origin);
        if !path.exists() {
            return;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                self.diagnostics.push(FyreDiagnostic::warning(
                    diag_codes::LIFECYCLE_CACHE_ERROR,
                    format!("Failed to read Tier-2 lifecycle cache for '{origin}': {err}"),
                ));
                let _ = fs::remove_file(&path);
                return;
            }
        };
        if raw.len() > MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!(
                    "Discarding oversized Tier-2 lifecycle cache for '{origin}' ({} bytes > 128 KiB).",
                    raw.len()
                ),
            ));
            let _ = fs::remove_file(&path);
            return;
        }
        let json = match JsonValue::parse(&raw) {
            Ok(v) => v,
            Err(err) => {
                self.diagnostics.push(FyreDiagnostic::warning(
                    diag_codes::LIFECYCLE_CACHE_ERROR,
                    format!("Discarding corrupt Tier-2 lifecycle JSON for '{origin}': {err}"),
                ));
                let _ = fs::remove_file(&path);
                return;
            }
        };
        let version = json.get("schemaVersion").and_then(JsonValue::as_u64);
        if version != Some(u64::from(LIFECYCLE_CACHE_SCHEMA_VERSION)) {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!(
                    "Discarding Tier-2 lifecycle cache for '{origin}' with unsupported schemaVersion {version:?}."
                ),
            ));
            let _ = fs::remove_file(&path);
            return;
        }
        let Some(items) = json.get("templates").and_then(JsonValue::as_array) else {
            self.diagnostics.push(FyreDiagnostic::warning(
                diag_codes::LIFECYCLE_CACHE_ERROR,
                format!("Discarding Tier-2 lifecycle cache for '{origin}' missing 'templates' array."),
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

fn build_builtin_template(
    kind: FyreLifecycleTemplateKind,
    presentation: FyreLifecyclePresentation,
    title: &str,
    body: &str,
) -> FyreLifecycleTemplate {
    let title_node = FyreSubtreeNode::element(FyreNodeId(2), "Heading")
        .with_attr("level", "2")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(3), title)]);
    let body_node = FyreSubtreeNode::element(FyreNodeId(4), "Text")
        .with_attr("context", "errorMessage")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(5), body)]);
    let retry_btn = FyreSubtreeNode::element(FyreNodeId(6), "Button")
        .with_attr("action", "retry")
        .with_attr("variant", "primary")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(7), "Retry")]);
    let card = FyreSubtreeNode::element(FyreNodeId(1), "Card")
        .with_attr("data-lifecycle", kind.as_str())
        .with_children(vec![title_node, body_node, retry_btn]);

    FyreLifecycleTemplate { kind, presentation, root: card }
}
