//! Core [`FyreEngine`] (shared runtime services, boot-time immutable `DialectManifest`,
//! capability & native-function hooks) and [`FyreTabSession`] (per-tab reactive store,
//! navigation coordinator, live `GeometrySnapshot`, 4-tier lifecycle overlays, and bidirectional
//! focus/scroll state) (`SPEC.md` §3, §4, §7, §8, §9, §10).

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};

use fyre_bridge::{
    FyreCapabilityProvider, FyreClientProfile, FyreColorScheme, FyreConnectionState, FyreContrast,
    FyreControlState, FyreCssEnv, FyreDiagnostic, FyreDiagnosticLog, FyreDialectCapabilities,
    FyreDialectManifest, FyreDialogRequest, FyreDialogResponse, FyreElementDefinitionSpec,
    FyreHost, FyreHostEvent, FyreInputEvent, FyreLifecyclePresentation, FyreLifecycleTemplate,
    FyreLifecycleTemplateKind, FyreLifecycleTemplateTier, FyreMemoryPressureLevel, FyreNodeId,
    FyrePresentationHint, FyreReachabilityState, FyreTabId, FyreUserPreferences,
    FyreViewportMetrics, GeometrySnapshot, LocalVmlMockHost, RenderCommit, diag_codes,
    validate_custom_event_json,
};

use crate::FYRE_DIALECT;
use crate::capabilities::{
    FyreCapabilityRegistry, GpuiCapabilityAction, flush_gpui_actions_list,
};
use crate::media::{
    FontLoadOutcome, FyreFontRegistry, FyreFontResourceFetcher, FyreImageLoader,
    FyreImageResourceFetcher,
};
use crate::modifiers::{
    CustomModifierHandler, GpuiModifierParser, GpuiResolvedStyle, supports_probe_statement,
};
use crate::navigation::{
    FyreDeepLinkConfiguration, FyreDeepLinkRouter, FyreReachabilityMonitor,
    FyreRestorableSessionState, FyreWindowCoordinator, NavigationCoordinator,
};
use crate::registry::{
    CustomViewBuilder, FyreElementRegistry, NativeFunctionHandler, ThrowingViewBuilder,
};
use crate::safe_attributes::FyreAccessibilityTree;
use crate::store::{FyreNodeSnapshot, FyreNodeStore};

/// Queued GPUI main-thread side-effects drained while holding [`FyreEngine`] and flushed
/// strictly AFTER releasing the engine mutex (`SPEC.md` deadlock safety).
#[derive(Default)]
pub struct PendingGpuiSideEffects {
    pub capability_actions: Vec<GpuiCapabilityAction>,
    pub pending_fonts: Vec<Cow<'static, [u8]>>,
}

impl PendingGpuiSideEffects {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.capability_actions.is_empty() && self.pending_fonts.is_empty()
    }

    /// Flushes pending font registrations and capability actions onto GPUI's `App`
    /// without holding any [`FyreEngine`] lock.
    pub fn flush(self, cx: &mut gpui::App) {
        if !self.pending_fonts.is_empty() {
            let _ = cx.text_system().add_fonts(self.pending_fonts);
        }
        if !self.capability_actions.is_empty() {
            flush_gpui_actions_list(self.capability_actions, cx);
        }
    }
}

/// Split-borrowed runtime services & tab session passed into the zero-copy GPUI renderer
/// so `render_tab_tree` borrows `&FyreNodeStore` directly without per-frame DOM deep-cloning.
pub struct EngineRenderParts<'a> {
    pub session: &'a mut FyreTabSession,
    pub registry: &'a Arc<RwLock<FyreElementRegistry>>,
    pub capabilities: &'a Arc<RwLock<FyreCapabilityRegistry>>,
    pub modifier_parser: &'a Arc<GpuiModifierParser>,
    pub font_registry: &'a Arc<Mutex<FyreFontRegistry>>,
    pub image_loader: &'a Arc<FyreImageLoader>,
    pub diagnostics: &'a mut FyreDiagnosticLog,
    pub color_scheme: FyreColorScheme,
    pub reduced_motion: bool,
}

/// Per-tab runtime state owned by [`FyreEngine`] (`SPEC.md` §4.1).
pub struct FyreTabSession {
    pub tab_id: FyreTabId,
    pub store: FyreNodeStore,
    pub navigation: NavigationCoordinator,
    pub geometry: Arc<GeometrySnapshot>,
    /// Live resolved 14-attribute WAI-ARIA accessibility tree updated on every GPUI render pass.
    pub accessibility: FyreAccessibilityTree,
    pub connection_state: FyreConnectionState,
    pub active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    /// Snapshot of the outgoing document captured right before `ReplaceRoot` overwrites `store`.
    pending_outgoing_snapshot: Option<FyreNodeSnapshot>,
    /// Frozen underlying page DOM preserved while a `Sheet` or `FullScreenCover` modal is open
    /// (cached `Arc<FyreNodeStore>` — zero per-frame deep copy!).
    pub modal_background_store: Option<Arc<FyreNodeStore>>,
    pub last_failed_url: Option<String>,
    pub last_error_message: Option<String>,
    pub last_status_code: Option<u16>,
    pub visible: bool,
    pub reduced_motion: bool,
    /// Guard against focus echo feedback loops (`SPEC.md` §10.4).
    suppressing_focus_echo: bool,
}

impl FyreTabSession {
    #[must_use]
    pub fn new(tab_id: FyreTabId, reduced_motion: bool) -> Self {
        Self {
            tab_id,
            store: FyreNodeStore::new(),
            navigation: NavigationCoordinator::new(),
            geometry: Arc::new(GeometrySnapshot::new()),
            accessibility: FyreAccessibilityTree::new(),
            connection_state: FyreConnectionState::Launch,
            active_lifecycle: None,
            pending_outgoing_snapshot: None,
            modal_background_store: None,
            last_failed_url: None,
            last_error_message: None,
            last_status_code: None,
            visible: true,
            reduced_motion,
            suppressing_focus_echo: false,
        }
    }

    #[must_use]
    pub fn has_rendered_body(&self) -> bool {
        self.store.root_id().is_some()
    }

    /// Resolves `<Text context="errorMessage|statusCode|failedURL">` inside lifecycle templates (`SPEC.md` §9.4).
    #[must_use]
    pub fn resolve_lifecycle_context(&self, context_attr: &str, fallback: &str) -> String {
        match context_attr.trim() {
            "errorMessage" => self
                .last_error_message
                .clone()
                .or_else(|| match &self.connection_state {
                    FyreConnectionState::Error { message, .. } => Some(message.clone()),
                    FyreConnectionState::Disconnected { reason } => reason.clone(),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback.to_owned()),
            "statusCode" => self
                .last_status_code
                .or(match &self.connection_state {
                    FyreConnectionState::Error { status_code, .. } => *status_code,
                    _ => None,
                })
                .map_or_else(|| fallback.to_owned(), |c| c.to_string()),
            "failedURL" => self
                .last_failed_url
                .clone()
                .or_else(|| match &self.connection_state {
                    FyreConnectionState::Error { failed_url, .. } => failed_url.clone(),
                    _ => None,
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| fallback.to_owned()),
            _ => fallback.to_owned(),
        }
    }

    /// Computes effective lifecycle presentation mode (`SPEC.md` §9.4):
    /// Cold start (`!has_rendered_body`) always renders full-screen (`Replace`);
    /// Live session honors `Overlay` / `Automatic` -> overlay and `Replace` -> opaque cover keeping `store` alive!
    #[must_use]
    pub fn effective_lifecycle_presentation(&self) -> Option<FyreLifecyclePresentation> {
        let (tpl, _) = self.active_lifecycle.as_ref()?;
        if !self.has_rendered_body() {
            return Some(FyreLifecyclePresentation::Replace);
        }
        Some(match tpl.presentation {
            FyreLifecyclePresentation::Automatic | FyreLifecyclePresentation::Overlay => {
                FyreLifecyclePresentation::Overlay
            }
            FyreLifecyclePresentation::Replace => FyreLifecyclePresentation::Replace,
        })
    }

    /// Captures bounded [`FyreRestorableSessionState`] (<= 64 KiB) for OS state restoration (`SPEC.md` §4.4).
    #[must_use]
    pub fn restorable_state(&self) -> Option<FyreRestorableSessionState> {
        let url = self.navigation.current_url()?;
        let mut st =
            FyreRestorableSessionState::new(url, self.navigation.current_title().map(str::to_owned));
        if let Some(root) = self.store.root_id()
            && let Some(scroll) = self.geometry.scroll_metrics(root)
        {
            st.scroll_offsets.insert("root".to_owned(), (scroll.offset_x, scroll.offset_y));
        }
        Some(st)
    }

    #[must_use]
    pub fn active_dialog(&self) -> Option<&FyreDialogRequest> {
        self.navigation.active_dialog()
    }
}

/// Top-level Fyre GPUI runtime engine (`SPEC.md` §3.1, §3.5, §4.1).
pub struct FyreEngine<H: FyreHost = LocalVmlMockHost> {
    host: H,
    events_rx: Receiver<FyreHostEvent>,
    registry: Arc<RwLock<FyreElementRegistry>>,
    capabilities: Arc<RwLock<FyreCapabilityRegistry>>,
    modifier_parser: Arc<GpuiModifierParser>,
    font_registry: Arc<Mutex<FyreFontRegistry>>,
    image_loader: Arc<FyreImageLoader>,
    reachability: FyreReachabilityMonitor,
    deep_link_router: FyreDeepLinkRouter,
    windows: FyreWindowCoordinator,
    diagnostics: FyreDiagnosticLog,
    tabs: BTreeMap<FyreTabId, FyreTabSession>,
    boot_manifest: Option<FyreDialectManifest>,
    started: bool,
    reduced_motion: bool,
}

impl<H: FyreHost> FyreEngine<H> {
    /// Creates a new [`FyreEngine`] wrapping `host` with all 57 built-in GPUI elements and
    /// Layer-2 privacy-safe capabilities (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`).
    ///
    /// Register custom views, modifiers, functions, and opt-in capabilities BEFORE calling
    /// [`Self::start`] (`SPEC.md` §3.5).
    #[must_use]
    pub fn new(mut host: H) -> Self {
        let events_rx = host.subscribe_events();
        let reduced_motion = host.client_profile().reduced_motion;
        Self {
            host,
            events_rx,
            registry: Arc::new(RwLock::new(FyreElementRegistry::with_gpui_builtins())),
            capabilities: Arc::new(RwLock::new(FyreCapabilityRegistry::with_gpui_builtins())),
            modifier_parser: Arc::new(GpuiModifierParser::new()),
            font_registry: Arc::new(Mutex::new(FyreFontRegistry::new())),
            image_loader: Arc::new(FyreImageLoader::default()),
            reachability: FyreReachabilityMonitor::default(),
            deep_link_router: FyreDeepLinkRouter::default(),
            windows: FyreWindowCoordinator::new(),
            diagnostics: FyreDiagnosticLog::new(),
            tabs: BTreeMap::new(),
            boot_manifest: None,
            started: false,
            reduced_motion,
        }
    }

    #[must_use]
    pub const fn is_started(&self) -> bool {
        self.started
    }

    #[must_use]
    pub fn host(&self) -> &H {
        &self.host
    }

    pub fn host_mut(&mut self) -> &mut H {
        &mut self.host
    }

    #[must_use]
    pub fn registry(&self) -> Arc<RwLock<FyreElementRegistry>> {
        Arc::clone(&self.registry)
    }

    #[must_use]
    pub fn modifier_parser(&self) -> Arc<GpuiModifierParser> {
        Arc::clone(&self.modifier_parser)
    }

    #[must_use]
    pub fn font_registry(&self) -> Arc<Mutex<FyreFontRegistry>> {
        Arc::clone(&self.font_registry)
    }

    #[must_use]
    pub fn image_loader(&self) -> Arc<FyreImageLoader> {
        Arc::clone(&self.image_loader)
    }

    #[must_use]
    pub fn diagnostics(&self) -> &FyreDiagnosticLog {
        &self.diagnostics
    }

    pub fn diagnostics_mut(&mut self) -> &mut FyreDiagnosticLog {
        &mut self.diagnostics
    }

    #[must_use]
    pub fn windows(&self) -> &FyreWindowCoordinator {
        &self.windows
    }

    pub fn windows_mut(&mut self) -> &mut FyreWindowCoordinator {
        &mut self.windows
    }

    #[must_use]
    pub fn deep_link_router(&self) -> &FyreDeepLinkRouter {
        &self.deep_link_router
    }

    pub fn set_deep_link_config(&mut self, config: FyreDeepLinkConfiguration) {
        self.deep_link_router = FyreDeepLinkRouter::new(config);
    }

    /// Configures a custom authenticated font fetcher (`SPEC.md` §8.2).
    pub fn set_font_fetcher(&mut self, fetcher: Arc<dyn FyreFontResourceFetcher>) {
        if let Ok(mut reg) = self.font_registry.lock() {
            reg.set_fetcher(fetcher);
        }
    }

    /// Configures a custom authenticated image fetcher (`SPEC.md` §8.2).
    pub fn set_image_fetcher(&mut self, fetcher: Arc<dyn FyreImageResourceFetcher>) {
        self.image_loader.set_fetcher(fetcher);
    }

    // ---- Pre-Boot Extensibility Registration (`SPEC.md` §3.5 & §7) ----

    pub fn register_view(
        &mut self,
        tag_name: impl Into<String>,
        descriptor: Option<FyreElementDefinitionSpec>,
        builder: CustomViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        let res = self
            .registry
            .write()
            .map_err(|_| FyreDiagnostic::error(diag_codes::TAG_CONTEXT, "registry lock poisoned"))?
            .register_view(tag_name, descriptor, builder);
        if let Err(ref d) = res {
            self.diagnostics.record(d.clone());
        }
        res
    }

    pub fn register_throwing_view(
        &mut self,
        tag_name: impl Into<String>,
        descriptor: Option<FyreElementDefinitionSpec>,
        builder: ThrowingViewBuilder,
    ) -> Result<(), FyreDiagnostic> {
        let res = self
            .registry
            .write()
            .map_err(|_| FyreDiagnostic::error(diag_codes::TAG_CONTEXT, "registry lock poisoned"))?
            .register_throwing_view(tag_name, descriptor, builder);
        if let Err(ref d) = res {
            self.diagnostics.record(d.clone());
        }
        res
    }

    pub fn register_modifier(
        &mut self,
        name: impl Into<String>,
        allowed_tags: Option<Vec<String>>,
        handler: CustomModifierHandler,
    ) -> Result<(), FyreDiagnostic> {
        let res = self
            .registry
            .write()
            .map_err(|_| FyreDiagnostic::error(diag_codes::MOD_CONTEXT_MISMATCH, "registry lock poisoned"))?
            .register_modifier(name, allowed_tags, handler);
        if let Err(ref d) = res {
            self.diagnostics.record(d.clone());
        }
        res
    }

    pub fn register_function(
        &mut self,
        name: impl Into<String>,
        handler: NativeFunctionHandler,
    ) -> Result<(), FyreDiagnostic> {
        let res = self
            .registry
            .write()
            .map_err(|_| FyreDiagnostic::error(diag_codes::TAG_CONTEXT, "registry lock poisoned"))?
            .register_function(name, handler);
        if let Err(ref d) = res {
            self.diagnostics.record(d.clone());
        }
        res
    }

    /// Registers a Layer-2 or opt-in Layer-3 capability provider (`SPEC.md` §3.5 & §8.1).
    ///
    /// Unlike elements, modifiers, and native functions (which freeze immutably at `engine.start()`),
    /// runtime capability availability remains dynamically observable cleanly per `SPEC.md` §3.5.
    pub fn register_capability(&mut self, provider: Arc<dyn FyreCapabilityProvider>) {
        let id = provider.capability_id().trim().to_owned();
        if id.is_empty() {
            return;
        }
        if let Ok(mut caps) = self.capabilities.write() {
            caps.register(provider);
        }
        self.host.register_capability_id(&id);
    }

    /// Unregisters a runtime capability provider and updates dynamic host capability availability.
    pub fn unregister_capability(&mut self, capability_id: &str) {
        if let Ok(mut caps) = self.capabilities.write() {
            caps.unregister(capability_id);
        }
        self.host.unregister_capability_id(capability_id);
    }

    /// Returns the live sorted list of currently active capability IDs (`SPEC.md` §3.5).
    #[must_use]
    pub fn capability_ids(&self) -> Vec<String> {
        self.capabilities
            .read()
            .map(|c| c.capability_ids())
            .unwrap_or_default()
    }

    /// Freezes the boot-time [`FyreDialectManifest`], publishes it + `@supports` probe +
    /// capability & native-function hooks to `host`, and marks the engine started (`SPEC.md` §3.1 & §3.5).
    pub fn start(&mut self) -> Result<&FyreDialectManifest, i32> {
        if self.started
            && let Some(ref m) = self.boot_manifest
        {
            return Ok(m);
        }
        self.host.start();

        let cap_ids = self
            .capabilities
            .read()
            .map(|c| c.capability_ids())
            .unwrap_or_default();
        for id in &cap_ids {
            self.host.register_capability_id(id);
        }

        let (manifest, custom_mod_names) = {
            let reg =
                self.registry.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            (reg.freeze_boot_manifest(cap_ids), reg.custom_modifier_names())
        };

        // Publish DialectManifest to Crane / crane-mock BEFORE creating/navigating any tab.
        self.host.register_dialect_manifest(&manifest)?;

        // Publish DialectCapabilities + lock-free `@supports` signature probe callback.
        let mut dialect_caps = FyreDialectCapabilities::empty(FYRE_DIALECT);
        for el in &manifest.elements {
            dialect_caps = dialect_caps.with_element(el.tag_name.clone());
        }
        for m in &manifest.modifiers {
            dialect_caps = dialect_caps.with_modifier(m.clone());
        }
        for feat in ["gpui", "metal", "vulkan", "dx12", "gpu", "flexbox", "grid", "svg", "canvas"] {
            dialect_caps = dialect_caps.with_feature(feat);
        }
        let custom_names_for_probe = Arc::new(custom_mod_names);
        dialect_caps = dialect_caps.with_signature_probe(move |stmt: &str| {
            supports_probe_statement(stmt, &custom_names_for_probe)
        });
        self.host.set_dialect_capabilities(dialect_caps);

        // Wire JS->Native capability invocation hook.
        let caps_arc = Arc::clone(&self.capabilities);
        self.host.set_capability_hook(Some(Arc::new(move |cap_id, method, payload_json| {
            let guard = caps_arc.read().map_err(|_| "capability registry lock poisoned".to_owned())?;
            guard.invoke(cap_id, method, payload_json)
        })));

        // Wire JS->Native function invocation hook.
        let reg_arc = Arc::clone(&self.registry);
        self.host.set_native_function_hook(Some(Arc::new(move |tab_id, node_id, fn_name, arg_json| {
            let guard = reg_arc.read().map_err(|_| "element registry lock poisoned".to_owned())?;
            guard.invoke_function(tab_id, node_id, fn_name, arg_json)
        })));

        // Sync initial client profile & preferences.
        let profile = self.host.client_profile().clone();
        self.host.sync_client_profile(profile);

        self.boot_manifest = Some(manifest);
        self.started = true;
        Ok(self.boot_manifest.as_ref().unwrap_or_else(|| unreachable!("boot_manifest set above")))
    }

    /// Returns disjoint borrows of the active [`FyreTabSession`] and shared runtime services for
    /// zero-copy GPUI rendering without cloning [`FyreNodeStore`] every frame.
    pub fn render_parts_mut(&mut self, tab_id: FyreTabId) -> Option<EngineRenderParts<'_>> {
        let color_scheme = self.host.client_profile().color_scheme;
        let reduced_motion = self.reduced_motion;
        let session = self.tabs.get_mut(&tab_id)?;
        Some(EngineRenderParts {
            session,
            registry: &self.registry,
            capabilities: &self.capabilities,
            modifier_parser: &self.modifier_parser,
            font_registry: &self.font_registry,
            image_loader: &self.image_loader,
            diagnostics: &mut self.diagnostics,
            color_scheme,
            reduced_motion,
        })
    }

    /// Drains all queued GPUI main-thread capability actions and pending font byte buffers so
    /// the caller can release any [`FyreEngine`] mutex BEFORE flushing them onto GPUI's `App`.
    #[must_use]
    pub fn take_pending_gpui_side_effects(&self) -> PendingGpuiSideEffects {
        let capability_actions = self
            .capabilities
            .read()
            .map(|c| c.take_pending_gpui_actions())
            .unwrap_or_default();
        let pending_fonts = self
            .font_registry
            .lock()
            .map(|mut f| f.take_pending_gpui_fonts())
            .unwrap_or_default();
        PendingGpuiSideEffects { capability_actions, pending_fonts }
    }

    /// Flushes queued GPUI capability side-effects (`write_to_clipboard`, `open_url`, `prompt_for_paths`).
    pub fn flush_gpui_capabilities(&self, cx: &mut gpui::App) {
        let actions = self
            .capabilities
            .read()
            .map(|c| c.take_pending_gpui_actions())
            .unwrap_or_default();
        flush_gpui_actions_list(actions, cx);
    }

    /// Syncs GPUI OS clipboard contents into the built-in `fyre.clipboard` backend.
    pub fn sync_clipboard_from_gpui(&self, cx: &gpui::App) {
        let caps = self.capabilities.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        caps.sync_clipboard_from_gpui(cx);
    }

    #[must_use]
    pub fn boot_manifest(&self) -> Option<&FyreDialectManifest> {
        self.boot_manifest.as_ref()
    }

    /// Opens a new tab (auto-starting the engine if not yet started) and pumps initial events.
    pub fn open_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        if !self.started {
            let _ = self.start();
        }
        let tab_id = self.host.create_tab(initial_url);
        let session = FyreTabSession::new(tab_id, self.reduced_motion);
        self.tabs.insert(tab_id, session);
        self.pump_events();
        tab_id
    }

    /// Closes `tab_id` and auto-cancels any pending dialogs belonging to it so JS never deadlocks (`SPEC.md` §9.2).
    pub fn close_tab(&mut self, tab_id: FyreTabId) {
        if let Some(mut session) = self.tabs.remove(&tab_id) {
            let pending = session.navigation.drain_dialogs_for_tab(tab_id);
            for d in pending {
                self.host.respond_dialog(d.id, FyreDialogResponse::Dismissed);
            }
        }
        self.host.close_tab(tab_id);
        self.pump_events();
    }

    #[must_use]
    pub fn session(&self, tab_id: FyreTabId) -> Option<&FyreTabSession> {
        self.tabs.get(&tab_id)
    }

    pub fn session_mut(&mut self, tab_id: FyreTabId) -> Option<&mut FyreTabSession> {
        self.tabs.get_mut(&tab_id)
    }

    pub fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        self.host.navigate(tab_id, url);
        self.pump_events();
    }

    /// Sanitizes an external deep link via [`FyreDeepLinkRouter`] before navigating (`FYRE-NAV-003`).
    pub fn open_deep_link(&mut self, tab_id: FyreTabId, raw_url: &str) -> Result<String, FyreDiagnostic> {
        match self.deep_link_router.route(raw_url) {
            Ok(resolved) => {
                self.navigate(tab_id, &resolved);
                Ok(resolved)
            }
            Err(diag) => {
                self.diagnostics.record(diag.clone());
                Err(diag)
            }
        }
    }

    pub fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        let ok = self.host.load_vml_with_hint(tab_id, url, vml, hint);
        self.pump_events();
        ok
    }

    pub fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.go_back(tab_id);
        self.pump_events();
        moved
    }

    pub fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.go_forward(tab_id);
        self.pump_events();
        moved
    }

    pub fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        let clamped = NavigationCoordinator::clamp_history_delta(delta);
        if clamped == 0 {
            return false;
        }
        let moved = self.host.go_history(tab_id, clamped);
        self.pump_events();
        moved
    }

    pub fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let moved = self.host.pop_to_root(tab_id);
        self.pump_events();
        moved
    }

    pub fn reload(&mut self, tab_id: FyreTabId) {
        self.host.reload(tab_id);
        self.pump_events();
    }

    /// Executes a zero-JS declarative offline lifecycle button action (`retry` | `reload` | `back`, `SPEC.md` §9.4).
    pub fn trigger_lifecycle_action(&mut self, tab_id: FyreTabId, action: &str) -> bool {
        match action.trim().to_ascii_lowercase().as_str() {
            "retry" => {
                let target = self
                    .tabs
                    .get(&tab_id)
                    .and_then(|s| s.last_failed_url.clone())
                    .or_else(|| {
                        self.tabs
                            .get(&tab_id)
                            .and_then(|s| s.navigation.current_url().map(str::to_owned))
                    });
                if let Some(url) = target {
                    self.navigate(tab_id, &url);
                    true
                } else {
                    self.reload(tab_id);
                    true
                }
            }
            "reload" => {
                self.reload(tab_id);
                true
            }
            "back" => {
                let has_body = self.tabs.get(&tab_id).is_some_and(FyreTabSession::has_rendered_body);
                let has_overlay = self.tabs.get(&tab_id).is_some_and(|s| {
                    s.active_lifecycle.is_some() || s.navigation.error_banner().is_some()
                });
                if has_body && has_overlay {
                    if let Some(s) = self.tabs.get_mut(&tab_id) {
                        s.active_lifecycle = None;
                        s.navigation.dismiss_error_banner();
                        s.connection_state = FyreConnectionState::Connected;
                    }
                    true
                } else {
                    self.go_back(tab_id)
                }
            }
            _ => false,
        }
    }

    /// Dismisses an active modal sheet or fullScreenCover and syncs `history.back()` to host (`SPEC.md` §9.2).
    pub fn dismiss_modal(&mut self, tab_id: FyreTabId) -> bool {
        let had_modal = if let Some(s) = self.tabs.get_mut(&tab_id) {
            s.modal_background_store = None;
            s.navigation.dismiss_modal().is_some()
        } else {
            false
        };
        if had_modal {
            let _ = self.go_back(tab_id);
        }
        had_modal
    }

    /// Responds to a FIFO queued dialog matched by `request_id` (`SPEC.md` §9.2).
    pub fn respond_dialog(
        &mut self,
        tab_id: FyreTabId,
        request_id: u64,
        response: FyreDialogResponse,
    ) -> bool {
        let removed = self
            .tabs
            .get_mut(&tab_id)
            .and_then(|s| s.navigation.resolve_dialog(request_id))
            .is_some();
        let host_ok = self.host.respond_dialog(request_id, response);
        self.pump_events();
        removed || host_ok
    }

    /// Dispatches a strictly unidirectional user interaction event (`tags 0..=6`) from GPUI
    /// to the host, enforcing:
    /// - Frozen snapshot event suppression (`FYRE-EVT-002`)
    /// - Disabled/unmounted node suppression (`FYRE-EVT-002`)
    /// - Strict RFC 8259 JSON validation for `CustomEvent` (`FYRE-EVT-001`)
    /// - Focus echo prevention (`SPEC.md` §10.4)
    /// - Monotonic `edit_revision` tracking on `EditControl` WITHOUT mutating DOM attributes locally!
    pub fn dispatch_input(&mut self, tab_id: FyreTabId, mut event: FyreInputEvent) -> bool {
        let Some(session) = self.tabs.get_mut(&tab_id) else {
            self.diagnostics.record(FyreDiagnostic::warning(
                diag_codes::ENV_DETACHED,
                format!("Attempted to dispatch input to unknown/detached {tab_id}."),
            ));
            return false;
        };

        // 1. Suppress interactive input while rendering a frozen back-stack snapshot (`FYRE-EVT-002`).
        if session.navigation.is_rendering_frozen_snapshot() {
            self.diagnostics.record(FyreDiagnostic::warning(
                diag_codes::EVT_SUPPRESSED,
                "Suppressed interactive input event originating from a frozen navigation snapshot.",
            ));
            return false;
        }

        // 2. Check node mounted & enabled state + focus echo guard.
        match &event {
            FyreInputEvent::Activate { node_id }
            | FyreInputEvent::EditControl { node_id, .. }
            | FyreInputEvent::CustomEvent { node_id, .. } => match session.store.get(*node_id) {
                None => {
                    self.diagnostics.record(
                        FyreDiagnostic::warning(
                            diag_codes::EVT_SUPPRESSED,
                            format!("Suppressed input for unmounted/stale {node_id}."),
                        )
                        .with_node(*node_id),
                    );
                    return false;
                }
                Some(node) if node.is_disabled() => {
                    self.diagnostics.record(
                        FyreDiagnostic::info(
                            diag_codes::EVT_SUPPRESSED,
                            format!("Suppressed input for disabled <{}#{}>.", node.tag, node_id.0),
                        )
                        .with_node(*node_id),
                    );
                    return false;
                }
                _ => {}
            },
            FyreInputEvent::Focus { node_id } => {
                if session.suppressing_focus_echo || session.store.focused_node_id() == *node_id {
                    return false;
                }
                session.store.set_focused_node_id(*node_id);
            }
            _ => {}
        }

        // 3. Validate JSON on `CustomEvent` (`FYRE-EVT-001`).
        if let FyreInputEvent::CustomEvent { node_id, name, detail_json: Some(json) } = &event
            && let Err(diag) = validate_custom_event_json(*node_id, name, json)
        {
            self.diagnostics.record(diag);
            return false;
        }

        // 4. Ensure `EditControl` carries a strictly monotonic non-zero `edit_revision` and syncs
        //    local draft state for reconciliation WITHOUT mutating DOM attributes!
        if let FyreInputEvent::EditControl { node_id, state, edit_revision } = &mut event {
            if let FyreControlState::Text { value, selection_start, selection_end } = state {
                let assigned = session.store.record_local_text_edit(
                    *node_id,
                    value.clone(),
                    *selection_start,
                    *selection_end,
                );
                if *edit_revision == 0 {
                    *edit_revision = assigned;
                }
            } else if *edit_revision == 0 {
                *edit_revision = session.store.next_edit_revision(*node_id);
            }
        }

        self.host.dispatch_input(tab_id, event);
        self.pump_events();
        true
    }

    /// Convenience helper for sending a strictly unidirectional `EditControl` event with a
    /// monotonic `edit_revision` to the host (NEVER mutates DOM attributes locally).
    pub fn edit_control(
        &mut self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        state: FyreControlState,
    ) -> bool {
        self.dispatch_input(
            tab_id,
            FyreInputEvent::EditControl { node_id, state, edit_revision: 0 },
        )
    }

    // ---- Live Runtime Environment Synchronization (`SPEC.md` §2.3 & §4.4) ----

    pub fn set_client_profile(&mut self, profile: FyreClientProfile) {
        self.reduced_motion = profile.reduced_motion;
        for session in self.tabs.values_mut() {
            session.reduced_motion = self.reduced_motion;
        }
        self.host.sync_client_profile(profile);
        self.pump_events();
    }

    pub fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        self.reduced_motion = prefs.reduced_motion;
        for session in self.tabs.values_mut() {
            session.reduced_motion = self.reduced_motion;
        }
        self.host.set_preferences(prefs);
        self.pump_events();
    }

    pub fn set_reduced_motion(&mut self, reduced_motion: bool) {
        let p = self.host.client_profile().clone();
        self.set_preferences(FyreUserPreferences {
            color_scheme: p.color_scheme,
            reduced_motion,
            high_contrast: p.contrast == FyreContrast::Increased,
        });
    }

    pub fn set_color_scheme(&mut self, scheme: FyreColorScheme) {
        let mut p = self.host.client_profile().clone();
        p.color_scheme = scheme;
        self.set_client_profile(p);
    }

    pub fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        if let Some(session) = self.tabs.get(&tab_id) {
            session.geometry.update_viewport(metrics);
        }
        self.host.set_viewport(tab_id, metrics);
        self.pump_events();
    }

    pub fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        self.host.set_css_env(tab_id, env);
    }

    pub fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        if let Some(session) = self.tabs.get_mut(&tab_id) {
            session.visible = visible;
        }
        self.host.set_visibility(tab_id, visible);
    }

    pub fn notify_layout_updated(&mut self, tab_id: FyreTabId) {
        self.host.notify_layout_updated(tab_id);
    }

    /// Updates OS reachability and enforces PWA `auto_reload_on_reconnect` policy (`SPEC.md` §9.4).
    pub fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        let reconnected = self.reachability.update(state.clone());
        self.host.set_network_reachability(state);
        if reconnected && self.reachability.auto_reload_on_reconnect {
            let tabs_to_retry: Vec<FyreTabId> = self
                .tabs
                .iter()
                .filter(|(_, s)| {
                    matches!(
                        s.connection_state,
                        FyreConnectionState::Disconnected { .. } | FyreConnectionState::Error { .. }
                    )
                })
                .map(|(&id, _)| id)
                .collect();
            for tab_id in tabs_to_retry {
                let _ = self.trigger_lifecycle_action(tab_id, "retry");
            }
        }
    }

    /// Handles OS memory pressure (`SPEC.md` §4.4): forwards to host & trims client caches.
    pub fn handle_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        self.host.notify_memory_pressure(level);
        self.modifier_parser.clear_cache();
        self.image_loader.clear_cache();
        for session in self.tabs.values_mut() {
            session.navigation.trim_frozen_snapshots();
            session.store.shrink_if_needed();
        }
    }

    /// Flushes host storage & Tier-2 per-origin `<head>` lifecycle cache to disk (`SPEC.md` §4.4).
    pub fn flush_storage(&mut self) {
        self.host.flush_storage();
    }

    /// Invokes a registered capability via the host C ABI hook (`crane_mock_host_invoke_capability`).
    pub fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        self.host.invoke_capability(capability_id, method, payload_json)
    }

    /// Invokes a registered native RPC function via the host C ABI hook (`crane_mock_host_invoke_native_function`).
    pub fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        self.host.invoke_native_function(tab_id, node_id, fn_name, arg_json)
    }

    /// Drains all pending [`FyreHostEvent`]s from the host channel in strict FIFO order.
    pub fn pump_events(&mut self) -> usize {
        let mut processed = 0usize;
        let mut resync_tabs: Vec<FyreTabId> = Vec::new();
        let mut font_events: Vec<(FyreTabId, FyreInputEvent)> = Vec::new();

        while let Ok(ev) = self.events_rx.try_recv() {
            processed += 1;
            match ev {
                FyreHostEvent::Commit(commit) => {
                    let tab_id = commit.tab_id;
                    for d in &commit.diagnostics {
                        self.diagnostics.record(d.clone());
                    }
                    let session = self
                        .tabs
                        .entry(tab_id)
                        .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
                    // Capture the outgoing document snapshot BEFORE ReplaceRoot overwrites `store`.
                    let has_replace = commit
                        .ops
                        .iter()
                        .any(|op| matches!(op, fyre_bridge::RenderOp::ReplaceRoot { .. }));
                    if has_replace && session.store.root_id().is_some() {
                        let url = session.navigation.current_url().unwrap_or("").to_owned();
                        let title = session.navigation.current_title().map(str::to_owned);
                        session.pending_outgoing_snapshot =
                            session.store.capture_snapshot(url, title);
                    }
                    session.suppressing_focus_echo = true;
                    let geo = Arc::clone(&session.geometry);
                    let result = session.store.apply_commit(&commit, Some(&geo));
                    session.suppressing_focus_echo = false;

                    for d in result.diagnostics {
                        self.diagnostics.record(d);
                    }
                    if result.needs_resync {
                        session.store.reset_sequence();
                        resync_tabs.push(tab_id);
                    }
                }
                FyreHostEvent::Navigation(nav) => {
                    let tab_id = match &nav {
                        fyre_bridge::FyreNavigationEvent::Started { tab_id, .. }
                        | fyre_bridge::FyreNavigationEvent::Committed { tab_id, .. }
                        | fyre_bridge::FyreNavigationEvent::Failed { tab_id, .. } => *tab_id,
                    };
                    let session = self
                        .tabs
                        .entry(tab_id)
                        .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
                    let outgoing: Option<FyreNodeSnapshot> = match &nav {
                        fyre_bridge::FyreNavigationEvent::Committed { .. } => {
                            session.pending_outgoing_snapshot.take().or_else(|| {
                                let url =
                                    session.navigation.current_url().unwrap_or("").to_owned();
                                let title = session.navigation.current_title().map(str::to_owned);
                                session.store.capture_snapshot(url, title)
                            })
                        }
                        _ => None,
                    };
                    if let fyre_bridge::FyreNavigationEvent::Failed {
                        url, status_code, message, ..
                    } = &nav
                    {
                        session.last_failed_url = Some(url.clone());
                        session.last_status_code = *status_code;
                        session.last_error_message = Some(message.clone());
                    } else if let fyre_bridge::FyreNavigationEvent::Committed {
                        presentation_hint,
                        ..
                    } = &nav
                    {
                        session.last_failed_url = None;
                        session.last_status_code = None;
                        session.last_error_message = None;
                        session.active_lifecycle = None;
                        if matches!(
                            presentation_hint,
                            FyrePresentationHint::Sheet | FyrePresentationHint::FullScreenCover
                        ) {
                            if let Some(ref bg_snap) = outgoing {
                                // O(1) cached frozen store (zero deep-copy rebuild!)
                                session.modal_background_store = Some(bg_snap.cached_store_arc());
                            }
                        } else {
                            session.modal_background_store = None;
                        }
                    }
                    let has_body = session.has_rendered_body();
                    if let Some(diag) =
                        session.navigation.handle_navigation_event(&nav, outgoing, has_body)
                    {
                        self.diagnostics.record(diag);
                    }
                }
                FyreHostEvent::DialogRequested(req) => {
                    let tab_id = req.tab_id;
                    let session = self
                        .tabs
                        .entry(tab_id)
                        .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
                    session.navigation.enqueue_dialog(req);
                }
                FyreHostEvent::ConnectionChanged { tab_id, state } => {
                    let session = self
                        .tabs
                        .entry(tab_id)
                        .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
                    session.connection_state = state.clone();
                    let active_url = session.navigation.current_url().map(str::to_owned);
                    let resolve_tpl = |kind: FyreLifecycleTemplateKind| {
                        let store = self.host.lifecycle_templates();
                        if let Some(ref url) = active_url {
                            store
                                .resolve_for_origin(url, kind)
                                .or_else(|| store.resolve(kind))
                        } else {
                            store.resolve(kind)
                        }
                    };
                    match state {
                        FyreConnectionState::Connected => {
                            session.active_lifecycle = None;
                        }
                        FyreConnectionState::Launch => {
                            if let Some((tpl, tier)) = resolve_tpl(FyreLifecycleTemplateKind::Launch)
                            {
                                session.active_lifecycle = Some((tpl.clone(), tier));
                            }
                        }
                        FyreConnectionState::Connecting => {
                            if let Some((tpl, tier)) =
                                resolve_tpl(FyreLifecycleTemplateKind::Connecting)
                            {
                                session.active_lifecycle = Some((tpl.clone(), tier));
                            }
                        }
                        FyreConnectionState::Disconnected { ref reason } => {
                            if let Some(r) = reason {
                                session.last_error_message = Some(r.clone());
                            }
                            if let Some((tpl, tier)) =
                                resolve_tpl(FyreLifecycleTemplateKind::Disconnected)
                            {
                                session.active_lifecycle = Some((tpl.clone(), tier));
                            }
                        }
                        FyreConnectionState::Error { status_code, ref message, ref failed_url } => {
                            session.last_status_code = status_code;
                            session.last_error_message = Some(message.clone());
                            session.last_failed_url.clone_from(failed_url);
                            let kind = if status_code == Some(404) {
                                FyreLifecycleTemplateKind::NotFound
                            } else {
                                FyreLifecycleTemplateKind::Error
                            };
                            if let Some((tpl, tier)) = resolve_tpl(kind) {
                                session.active_lifecycle = Some((tpl.clone(), tier));
                            }
                        }
                    }
                }
                FyreHostEvent::LifecycleTemplateChanged { tab_id, active } => {
                    let session = self
                        .tabs
                        .entry(tab_id)
                        .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
                    session.active_lifecycle = active;
                }
                FyreHostEvent::Console(msg) => {
                    self.diagnostics.record(msg.to_diagnostic());
                }
                FyreHostEvent::FontFace { tab_id, font } => {
                    let target_node = (font.node_id.0 != 0).then_some(font.node_id);
                    // Snapshot fetch config and perform disk/network I/O OUTSIDE `font_registry.lock()`.
                    let (fetcher, disk_cache_dir) = self
                        .font_registry
                        .lock()
                        .map(|reg| reg.snapshot_fetch_config())
                        .unwrap_or((None, None));
                    let resolved = FyreFontRegistry::resolve_payload_bytes(
                        target_node,
                        &font,
                        fetcher.as_ref(),
                        disk_cache_dir.as_deref(),
                    );
                    let outcome = match resolved {
                        Ok(raw_bytes) => self.font_registry.lock().ok().map(|mut reg| {
                            reg.register_raw_bytes(
                                target_node,
                                &font.family,
                                font.weight,
                                font.style,
                                font.display,
                                raw_bytes,
                            )
                        }),
                        Err(diag) => Some(FontLoadOutcome::Failed(diag)),
                    };
                    if let Some(outcome) = outcome {
                        match outcome {
                            FontLoadOutcome::Loaded { family, .. } => {
                                if let Some(node_id) = target_node {
                                    let mut json = String::from("{\"family\":");
                                    fyre_bridge::write_json_string(&mut json, &family);
                                    json.push('}');
                                    font_events.push((
                                        tab_id,
                                        FyreInputEvent::CustomEvent {
                                            node_id,
                                            name: "load".to_owned(),
                                            detail_json: Some(json),
                                        },
                                    ));
                                }
                            }
                            FontLoadOutcome::Failed(diag) => {
                                let msg = diag.message.clone();
                                self.diagnostics.record(diag);
                                if let Some(node_id) = target_node {
                                    let mut json = String::from("{\"error\":");
                                    fyre_bridge::write_json_string(&mut json, &msg);
                                    json.push('}');
                                    font_events.push((
                                        tab_id,
                                        FyreInputEvent::CustomEvent {
                                            node_id,
                                            name: "error".to_owned(),
                                            detail_json: Some(json),
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
                FyreHostEvent::Diagnostic { diagnostic, .. } => {
                    self.diagnostics.record(diagnostic);
                }
            }
        }

        for tab_id in resync_tabs {
            self.host.request_resync(tab_id);
        }
        for (tab_id, ev) in font_events {
            self.host.dispatch_input(tab_id, ev);
        }
        processed
    }

    /// Directly applies a [`RenderCommit`] (useful for unit tests verifying sequence gaps / resync).
    pub fn apply_commit_direct(&mut self, commit: &RenderCommit) -> bool {
        let tab_id = commit.tab_id;
        let session = self
            .tabs
            .entry(tab_id)
            .or_insert_with(|| FyreTabSession::new(tab_id, self.reduced_motion));
        let geo = Arc::clone(&session.geometry);
        let result = session.store.apply_commit(commit, Some(&geo));
        for d in result.diagnostics {
            self.diagnostics.record(d);
        }
        if result.needs_resync {
            session.store.reset_sequence();
            self.host.request_resync(tab_id);
            self.pump_events();
        }
        result.applied
    }

    /// Resolves a node's VSS + inline style statements into a [`GpuiResolvedStyle`] and records any diagnostics.
    pub fn resolve_node_style(
        &mut self,
        node_id: FyreNodeId,
        tag_name: &str,
        resolved_styles: &[String],
        inline_style: Option<&str>,
        attrs: &BTreeMap<String, String>,
    ) -> GpuiResolvedStyle {
        let mut stmts: Vec<String> = resolved_styles.to_vec();
        if stmts.is_empty()
            && let Some(raw) = inline_style
            && !raw.trim().is_empty()
        {
            stmts.push(raw.to_owned());
        }
        if stmts.is_empty() {
            return GpuiResolvedStyle::default();
        }
        let (style, diags) = {
            let reg =
                self.registry.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            let modifier_gen = reg.modifier_generation();
            self.modifier_parser.resolve_statements(
                node_id,
                tag_name,
                &stmts,
                attrs,
                reg.custom_modifiers(),
                modifier_gen,
            )
        };
        for d in diags {
            self.diagnostics.record(d);
        }
        style
    }
}
