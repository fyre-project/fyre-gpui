//! Navigation coordinator, history stack (`±1024`), distinct `sheet` vs `fullScreenCover`,
//! 16-entry LRU frozen back-stack snapshots (`FYRE-EVT-002`), FIFO `pending_dialogs`,
//! deep-link sanitization (`FYRE-NAV-003`), 64 KiB `FyreRestorableSessionState`,
//! `FyreReachabilityMonitor`, and multi-window `FyreWindowCoordinator` (`SPEC.md` §4.4 & §9).

use std::collections::{BTreeMap, HashMap, VecDeque};

use fyre_bridge::{
    FyreDiagnostic, FyreDialogRequest, FyreNavigationEvent, FyreNavigationKind,
    FyrePresentationHint, FyreReachabilityState, FyreTabId, JsonValue, diag_codes,
};

use crate::store::FyreNodeSnapshot;

/// Maximum `go_history` delta (`SPEC.md` §9.1).
pub const MAX_HISTORY_DELTA: isize = 1024;
/// Maximum frozen back-stack snapshots retained per tab (`SPEC.md` §9.1: 16-entry LRU).
pub const MAX_FROZEN_SNAPSHOTS: usize = 16;
/// Maximum serialized byte size of [`FyreRestorableSessionState`] (`SPEC.md` §4.4: 64 KiB).
pub const MAX_RESTORABLE_STATE_BYTES: usize = 65_536;
/// Schema version for [`FyreRestorableSessionState`].
pub const RESTORABLE_STATE_SCHEMA_VERSION: u32 = 1;

/// Single entry in the navigation stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEntry {
    pub url: String,
    pub title: Option<String>,
    pub entry_key: String,
    pub entry_index: usize,
    pub presentation: FyrePresentationHint,
}

/// Active modal presentation (`sheet` distinct from `fullScreenCover`, `SPEC.md` §9.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModalPresentation {
    Sheet { url: String, title: Option<String>, entry_key: String },
    FullScreenCover { url: String, title: Option<String>, entry_key: String },
}

/// Non-blocking error banner shown when navigation fails while a healthy `<body>` is visible (`SPEC.md` §9.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationErrorBanner {
    pub failed_url: String,
    pub status_code: Option<u16>,
    pub message: String,
    pub is_offline: bool,
}

/// Per-tab navigation coordinator synchronized with Crane / `crane-mock` history (`SPEC.md` §9.1–§9.2).
#[derive(Debug, Default)]
pub struct NavigationCoordinator {
    entries: Vec<NavigationEntry>,
    current_index: Option<usize>,
    active_modal: Option<ActiveModalPresentation>,
    frozen_snapshots: HashMap<String, FyreNodeSnapshot>,
    frozen_lru: VecDeque<String>,
    /// Active frozen snapshot currently being rendered (suppresses interactive events -> `FYRE-EVT-002`).
    active_frozen_key: Option<String>,
    /// Strict FIFO pending dialog queue (`SPEC.md` §9.2).
    pending_dialogs: VecDeque<FyreDialogRequest>,
    /// Non-blocking error banner when navigation fails over an existing healthy `<body>`.
    error_banner: Option<NavigationErrorBanner>,
    /// Watchdog flag for detecting unmounted pushes (`FYRE-NAV-001`) or lingering pops (`FYRE-NAV-002`).
    pending_mount_key: Option<String>,
    pending_unmount_key: Option<String>,
}

impl NavigationCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clamps a history delta into `[-1024, +1024]`.
    #[must_use]
    pub fn clamp_history_delta(delta: isize) -> isize {
        delta.clamp(-MAX_HISTORY_DELTA, MAX_HISTORY_DELTA)
    }

    #[must_use]
    pub fn entries(&self) -> &[NavigationEntry] {
        &self.entries
    }

    #[must_use]
    pub fn current_entry(&self) -> Option<&NavigationEntry> {
        self.current_index.and_then(|i| self.entries.get(i))
    }

    #[must_use]
    pub fn current_url(&self) -> Option<&str> {
        self.current_entry().map(|e| e.url.as_str())
    }

    #[must_use]
    pub fn current_title(&self) -> Option<&str> {
        self.current_entry().and_then(|e| e.title.as_deref())
    }

    #[must_use]
    pub fn can_go_back(&self) -> bool {
        self.current_index.is_some_and(|i| i > 0)
    }

    #[must_use]
    pub fn can_go_forward(&self) -> bool {
        self.current_index.is_some_and(|i| i + 1 < self.entries.len())
    }

    #[must_use]
    pub const fn active_modal(&self) -> Option<&ActiveModalPresentation> {
        self.active_modal.as_ref()
    }

    pub fn dismiss_modal(&mut self) -> Option<ActiveModalPresentation> {
        let dismissed = self.active_modal.take();
        if let Some(ref m) = dismissed {
            let key = match m {
                ActiveModalPresentation::Sheet { entry_key, .. }
                | ActiveModalPresentation::FullScreenCover { entry_key, .. } => entry_key.clone(),
            };
            self.pending_unmount_key = Some(key);
        }
        dismissed
    }

    #[must_use]
    pub const fn error_banner(&self) -> Option<&NavigationErrorBanner> {
        self.error_banner.as_ref()
    }

    pub fn dismiss_error_banner(&mut self) {
        self.error_banner = None;
    }

    /// Stores a frozen back-stack snapshot in the 16-entry LRU cache (`SPEC.md` §9.1).
    pub fn cache_frozen_snapshot(&mut self, entry_key: impl Into<String>, snapshot: FyreNodeSnapshot) {
        let key = entry_key.into();
        if self.frozen_snapshots.contains_key(&key) {
            self.frozen_lru.retain(|k| k != &key);
        } else if self.frozen_snapshots.len() >= MAX_FROZEN_SNAPSHOTS
            && let Some(evicted) = self.frozen_lru.pop_front()
        {
            self.frozen_snapshots.remove(&evicted);
            if self.active_frozen_key.as_deref() == Some(evicted.as_str()) {
                self.active_frozen_key = None;
            }
        }
        self.frozen_lru.push_back(key.clone());
        self.frozen_snapshots.insert(key, snapshot);
    }

    #[must_use]
    pub fn frozen_snapshot(&self, entry_key: &str) -> Option<&FyreNodeSnapshot> {
        self.frozen_snapshots.get(entry_key)
    }

    #[must_use]
    pub fn frozen_snapshot_count(&self) -> usize {
        self.frozen_snapshots.len()
    }

    /// Activates frozen-snapshot rendering mode (used during back-stack transitions).
    pub fn set_active_frozen_snapshot(&mut self, entry_key: Option<String>) {
        self.active_frozen_key = entry_key;
    }

    #[must_use]
    pub fn is_rendering_frozen_snapshot(&self) -> bool {
        self.active_frozen_key
            .as_deref()
            .is_some_and(|k| self.frozen_snapshots.contains_key(k))
    }

    #[must_use]
    pub fn active_frozen_snapshot(&self) -> Option<&FyreNodeSnapshot> {
        self.active_frozen_key.as_deref().and_then(|k| self.frozen_snapshots.get(k))
    }

    /// Trims cached frozen snapshots on memory pressure (`SPEC.md` §4.4).
    pub fn trim_frozen_snapshots(&mut self) {
        self.frozen_snapshots.clear();
        self.frozen_lru.clear();
        self.active_frozen_key = None;
    }

    /// Enqueues an incoming dialog request in strict FIFO order (`SPEC.md` §9.2).
    pub fn enqueue_dialog(&mut self, req: FyreDialogRequest) {
        if !self.pending_dialogs.iter().any(|d| d.id == req.id) {
            self.pending_dialogs.push_back(req);
        }
    }

    /// Returns the currently active head dialog (only one presented at a time).
    #[must_use]
    pub fn active_dialog(&self) -> Option<&FyreDialogRequest> {
        self.pending_dialogs.front()
    }

    /// Returns all pending dialogs in FIFO order.
    #[must_use]
    pub fn pending_dialogs(&self) -> &VecDeque<FyreDialogRequest> {
        &self.pending_dialogs
    }

    /// Removes the exact matching `request_id` upon user response and advances the FIFO queue.
    pub fn resolve_dialog(&mut self, request_id: u64) -> Option<FyreDialogRequest> {
        let pos = self.pending_dialogs.iter().position(|d| d.id == request_id)?;
        self.pending_dialogs.remove(pos)
    }

    /// Cancels and returns all pending dialogs belonging to `tab_id` when closing a tab.
    pub fn drain_dialogs_for_tab(&mut self, tab_id: FyreTabId) -> Vec<FyreDialogRequest> {
        let mut drained = Vec::new();
        let mut kept = VecDeque::new();
        while let Some(d) = self.pending_dialogs.pop_front() {
            if d.tab_id == tab_id {
                drained.push(d);
            } else {
                kept.push_back(d);
            }
        }
        self.pending_dialogs = kept;
        drained
    }

    /// Checks navigation mount/unmount watchdogs (`FYRE-NAV-001` / `FYRE-NAV-002`).
    pub fn check_watchdogs(&mut self, mounted_keys: &[String]) -> Vec<FyreDiagnostic> {
        let mut out = Vec::new();
        if let Some(ref pending) = self.pending_mount_key
            && !mounted_keys.iter().any(|k| k == pending)
        {
            out.push(FyreDiagnostic::warning(
                diag_codes::NAV_MOUNT_TIMEOUT,
                format!("Navigation destination '{pending}' did not mount within watchdog window."),
            ));
        }
        if let Some(ref stale) = self.pending_unmount_key
            && mounted_keys.iter().any(|k| k == stale)
        {
            out.push(FyreDiagnostic::warning(
                diag_codes::NAV_UNMOUNT_STALE,
                format!("Popped navigation destination '{stale}' remained mounted after pop."),
            ));
        }
        self.pending_mount_key = None;
        self.pending_unmount_key = None;
        out
    }

    /// Applies an incoming [`FyreNavigationEvent`] and updates stack, modal presentation, and error banner.
    pub fn handle_navigation_event(
        &mut self,
        event: &FyreNavigationEvent,
        outgoing_snapshot: Option<FyreNodeSnapshot>,
        has_rendered_body: bool,
    ) -> Option<FyreDiagnostic> {
        match event {
            FyreNavigationEvent::Started { .. } => None,
            FyreNavigationEvent::Committed {
                url,
                title,
                entry_index,
                entry_key,
                presentation_hint,
                navigation_kind,
                ..
            } => {
                self.error_banner = None;
                self.active_frozen_key = None;
                let key = if entry_key.is_empty() {
                    format!("entry-{entry_index}-{url}")
                } else {
                    entry_key.clone()
                };

                if let Some(snap) = outgoing_snapshot
                    && let Some(prev) = self.current_entry()
                {
                    let prev_key = prev.entry_key.clone();
                    self.cache_frozen_snapshot(prev_key, snap);
                }

                match presentation_hint {
                    FyrePresentationHint::Sheet => {
                        self.active_modal = Some(ActiveModalPresentation::Sheet {
                            url: url.clone(),
                            title: title.clone(),
                            entry_key: key.clone(),
                        });
                        self.pending_mount_key = Some(key.clone());
                    }
                    FyrePresentationHint::FullScreenCover => {
                        self.active_modal = Some(ActiveModalPresentation::FullScreenCover {
                            url: url.clone(),
                            title: title.clone(),
                            entry_key: key.clone(),
                        });
                        self.pending_mount_key = Some(key.clone());
                    }
                    FyrePresentationHint::PopToRoot => {
                        self.active_modal = None;
                        if let Some(prev) = self.current_entry() {
                            self.pending_unmount_key = Some(prev.entry_key.clone());
                        }
                        self.entries.truncate(1);
                        self.current_index = (!self.entries.is_empty()).then_some(0);
                    }
                    _ => {
                        self.active_modal = None;
                    }
                }

                let new_entry = NavigationEntry {
                    url: url.clone(),
                    title: title.clone(),
                    entry_key: key,
                    entry_index: *entry_index,
                    presentation: *presentation_hint,
                };

                match navigation_kind {
                    FyreNavigationKind::SameDocumentReplace => {
                        if let Some(idx) = self.current_index
                            && let Some(slot) = self.entries.get_mut(idx)
                        {
                            *slot = new_entry;
                            return None;
                        }
                        self.entries.push(new_entry);
                        self.current_index = Some(self.entries.len() - 1);
                    }
                    FyreNavigationKind::SameDocumentTraverse => {
                        if *entry_index < self.entries.len() {
                            self.entries[*entry_index] = new_entry;
                            self.current_index = Some(*entry_index);
                        } else {
                            self.entries.push(new_entry);
                            self.current_index = Some(self.entries.len() - 1);
                        }
                    }
                    FyreNavigationKind::Committed | FyreNavigationKind::SameDocumentPush => {
                        if *presentation_hint == FyrePresentationHint::Replace
                            && let Some(idx) = self.current_index
                            && idx < self.entries.len()
                        {
                            self.entries[idx] = new_entry;
                        } else if *entry_index < self.entries.len()
                            && self.entries[*entry_index].url == new_entry.url
                        {
                            self.entries[*entry_index] = new_entry;
                            self.current_index = Some(*entry_index);
                        } else {
                            if let Some(cur) = self.current_index {
                                self.entries.truncate(cur + 1);
                            }
                            self.entries.push(new_entry);
                            self.current_index = Some(self.entries.len() - 1);
                        }
                    }
                }
                None
            }
            FyreNavigationEvent::Failed { url, status_code, message, is_offline, .. } => {
                if has_rendered_body {
                    self.error_banner = Some(NavigationErrorBanner {
                        failed_url: url.clone(),
                        status_code: *status_code,
                        message: message.clone(),
                        is_offline: *is_offline,
                    });
                }
                Some(FyreDiagnostic::warning(
                    diag_codes::NAV_ERROR,
                    format!("Navigation to '{url}' failed: {message}"),
                ))
            }
        }
    }
}

// ============================================================================
// Deep-Link Sanitization (`SPEC.md` §4.4)
// ============================================================================

/// Deep-link allowlist & custom-scheme rewrite policy (`SPEC.md` §4.4).
#[derive(Debug, Clone)]
pub struct FyreDeepLinkConfiguration {
    pub allowed_schemes: Vec<String>,
    pub allowed_hosts: Option<Vec<String>>,
    /// Optional mapping from custom scheme (e.g., `"fyre"`) -> canonical origin (e.g., `"https://app.fyre.dev"`).
    pub custom_scheme_to_origin: BTreeMap<String, String>,
}

impl Default for FyreDeepLinkConfiguration {
    fn default() -> Self {
        Self {
            allowed_schemes: vec!["https".to_owned(), "http".to_owned()],
            allowed_hosts: None,
            custom_scheme_to_origin: BTreeMap::new(),
        }
    }
}

impl FyreDeepLinkConfiguration {
    /// Validates and resolves an incoming deep link, rejecting forbidden schemes, control bytes,
    /// backslashes, dot-segment path traversal, and userinfo/port overrides (`FYRE-NAV-003`).
    pub fn resolve(&self, raw_url: &str) -> Result<String, FyreDiagnostic> {
        let trimmed = raw_url.trim();
        let reject = |reason: &str| {
            Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Rejected deep link '{trimmed}': {reason}"),
            ))
        };

        if trimmed.is_empty() {
            return reject("empty URL");
        }
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F || b == b'\\')
            || lower.contains("%00")
            || lower.contains("%5c")
        {
            return reject("contains control characters, null bytes, or backslashes");
        }
        if lower.starts_with("javascript:")
            || lower.starts_with("vbscript:")
            || lower.starts_with("data:")
            || lower.starts_with("file:")
        {
            return reject("disallowed URL scheme");
        }

        let Some((scheme_raw, after_colon)) = trimmed.split_once(':') else {
            return reject("missing URL scheme");
        };
        let scheme = scheme_raw.to_ascii_lowercase();

        // Check custom-scheme rewrite first.
        if let Some(origin) = self.custom_scheme_to_origin.get(&scheme) {
            let rest = after_colon.trim_start_matches('/');
            // Reject userinfo (`user:pass@`) or explicit port override in authority.
            let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let authority = &rest[..authority_end];
            if authority.contains('@') || authority.contains(':') {
                return reject("userinfo or port override forbidden on custom-scheme rewrite");
            }
            let path_and_rest = if rest.is_empty() {
                "/".to_owned()
            } else {
                format!("/{rest}")
            };
            if has_dot_segments(&path_and_rest) {
                return reject("dot-segment path traversal forbidden");
            }
            let origin_clean = origin.trim_end_matches('/');
            return Ok(format!("{origin_clean}{path_and_rest}"));
        }

        if !self.allowed_schemes.iter().any(|s| s.eq_ignore_ascii_case(&scheme)) {
            return reject(&format!("scheme '{scheme}' not in allowlist"));
        }

        let Some(rest) = after_colon.strip_prefix("//") else {
            return reject("expected '://' authority separator");
        };
        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty() {
            return reject("missing host authority");
        }
        if authority.contains('@') {
            return reject("userinfo forbidden in deep link");
        }
        let host = authority.split(':').next().unwrap_or(authority).to_ascii_lowercase();
        if let Some(ref allowed) = self.allowed_hosts
            && !allowed.iter().any(|h| h.eq_ignore_ascii_case(&host))
        {
            return reject(&format!("host '{host}' not in allowlist"));
        }
        let path_part = &rest[authority_end..];
        if has_dot_segments(path_part) {
            return reject("dot-segment path traversal forbidden");
        }

        Ok(trimmed.to_owned())
    }
}

/// Deep-link router wrapping [`FyreDeepLinkConfiguration`].
#[derive(Debug, Clone, Default)]
pub struct FyreDeepLinkRouter {
    pub config: FyreDeepLinkConfiguration,
}

impl FyreDeepLinkRouter {
    #[must_use]
    pub const fn new(config: FyreDeepLinkConfiguration) -> Self {
        Self { config }
    }

    pub fn route(&self, raw_url: &str) -> Result<String, FyreDiagnostic> {
        self.config.resolve(raw_url)
    }
}

fn has_dot_segments(path_part: &str) -> bool {
    let path_only = path_part.split(['?', '#']).next().unwrap_or(path_part);
    path_only.split('/').any(|seg| {
        seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case("%2e")
            || seg.eq_ignore_ascii_case("%2e%2e")
            || seg.eq_ignore_ascii_case(".%2e")
            || seg.eq_ignore_ascii_case("%2e.")
    })
}

// ============================================================================
// Bounded 64 KiB Restorable Session State (`SPEC.md` §4.4)
// ============================================================================

/// Bounded OS restorable session state (`<= 64 KiB`, `schemaVersion = 1`, `http`/`https` allowlist).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreRestorableSessionState {
    pub schema_version: u32,
    pub url: String,
    pub title: Option<String>,
    pub scroll_offsets: BTreeMap<String, (f64, f64)>,
}

impl FyreRestorableSessionState {
    #[must_use]
    pub fn new(url: impl Into<String>, title: Option<String>) -> Self {
        Self {
            schema_version: RESTORABLE_STATE_SCHEMA_VERSION,
            url: url.into(),
            title,
            scroll_offsets: BTreeMap::new(),
        }
    }

    /// Serializes to JSON enforcing the hard 64 KiB cap (`FYRE-NAV-003`).
    pub fn to_json_bounded(&self) -> Result<String, FyreDiagnostic> {
        let mut obj = BTreeMap::new();
        obj.insert(
            "schemaVersion".to_owned(),
            JsonValue::Number(f64::from(self.schema_version)),
        );
        obj.insert("url".to_owned(), JsonValue::String(self.url.clone()));
        if let Some(ref t) = self.title {
            obj.insert("title".to_owned(), JsonValue::String(t.clone()));
        }
        let mut offsets = BTreeMap::new();
        for (k, (x, y)) in &self.scroll_offsets {
            if x.is_finite() && y.is_finite() {
                offsets.insert(
                    k.clone(),
                    JsonValue::Array(vec![JsonValue::Number(*x), JsonValue::Number(*y)]),
                );
            }
        }
        obj.insert("scrollOffsets".to_owned(), JsonValue::Object(offsets));
        let encoded = JsonValue::Object(obj).to_json_string();
        if encoded.len() > MAX_RESTORABLE_STATE_BYTES {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!(
                    "FyreRestorableSessionState exceeded 64 KiB cap ({} bytes).",
                    encoded.len()
                ),
            ));
        }
        Ok(encoded)
    }

    /// Deserializes from JSON enforcing 64 KiB cap, `schemaVersion == 1`, and `http`/`https` allowlist.
    pub fn from_json_bounded(raw: &str) -> Result<Self, FyreDiagnostic> {
        if raw.len() > MAX_RESTORABLE_STATE_BYTES {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!(
                    "Dropped oversized FyreRestorableSessionState payload ({} bytes > 64 KiB).",
                    raw.len()
                ),
            ));
        }
        let val = JsonValue::parse(raw).map_err(|err| {
            FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Dropped corrupt FyreRestorableSessionState JSON: {err}"),
            )
        })?;
        let ver = val.get("schemaVersion").and_then(JsonValue::as_u64);
        if ver != Some(u64::from(RESTORABLE_STATE_SCHEMA_VERSION)) {
            return Err(FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                format!("Dropped FyreRestorableSessionState with invalid schemaVersion {ver:?}."),
            ));
        }
        let url = val.get("url").and_then(JsonValue::as_str).ok_or_else(|| {
            FyreDiagnostic::warning(
                diag_codes::NAV_ERROR,
                "Dropped FyreRestorableSessionState missing 'url'.",
            )
        })?;
        let validated_url = FyreDeepLinkConfiguration::default().resolve(url)?;
        let title = val.get("title").and_then(JsonValue::as_str).map(str::to_owned);
        let mut scroll_offsets = BTreeMap::new();
        if let Some(map) = val.get("scrollOffsets").and_then(JsonValue::as_object) {
            for (k, v) in map {
                if let Some(arr) = v.as_array()
                    && arr.len() == 2
                    && let (Some(x), Some(y)) = (arr[0].as_f64(), arr[1].as_f64())
                    && x.is_finite()
                    && y.is_finite()
                {
                    scroll_offsets.insert(k.clone(), (x, y));
                }
            }
        }
        Ok(Self {
            schema_version: RESTORABLE_STATE_SCHEMA_VERSION,
            url: validated_url,
            title,
            scroll_offsets,
        })
    }
}

// ============================================================================
// Reachability Monitor & Desktop Multi-Window Coordinator (`SPEC.md` §4.4 & §9.4)
// ============================================================================

/// Tracks OS network reachability and enforces PWA `auto_reload_on_reconnect` policy (`SPEC.md` §9.4).
#[derive(Debug, Clone)]
pub struct FyreReachabilityMonitor {
    state: FyreReachabilityState,
    pub auto_reload_on_reconnect: bool,
}

impl Default for FyreReachabilityMonitor {
    fn default() -> Self {
        Self { state: FyreReachabilityState::default(), auto_reload_on_reconnect: true }
    }
}

impl FyreReachabilityMonitor {
    #[must_use]
    pub fn state(&self) -> &FyreReachabilityState {
        &self.state
    }

    /// Updates reachability and returns `true` iff connectivity transitioned from offline -> online.
    pub fn update(&mut self, next: FyreReachabilityState) -> bool {
        let reconnected = !self.state.is_connected && next.is_connected;
        self.state = next;
        reconnected
    }
}

/// Multi-window scene tracker for desktop GPUI targets (`SPEC.md` §4.4).
#[derive(Debug, Default)]
pub struct FyreWindowCoordinator {
    secondary_windows: BTreeMap<u64, (FyreTabId, String)>,
    next_window_id: u64,
}

impl FyreWindowCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self { secondary_windows: BTreeMap::new(), next_window_id: 1 }
    }

    pub fn open_window(&mut self, tab_id: FyreTabId, url: impl Into<String>) -> u64 {
        let id = self.next_window_id;
        self.next_window_id = self.next_window_id.saturating_add(1);
        self.secondary_windows.insert(id, (tab_id, url.into()));
        id
    }

    pub fn close_window(&mut self, window_id: u64) -> Option<(FyreTabId, String)> {
        self.secondary_windows.remove(&window_id)
    }

    #[must_use]
    pub fn open_window_count(&self) -> usize {
        self.secondary_windows.len()
    }
}
