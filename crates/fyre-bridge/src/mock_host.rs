//! Synchronous, channel-based [`FyreHost`] trait, [`LocalVmlMockHost`] (mode 0),
//! and [`ProgrammaticMockHost`] (mode 1), backed by the shared Zig `crane-mock` (`v0.2.0`) engine.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::ffi::{
    self, CRANE_EVENT_CONNECTION_STATE, CRANE_EVENT_CONSOLE, CRANE_EVENT_DIALOG_REQUEST,
    CRANE_EVENT_FONT_FACE, CRANE_EVENT_NAVIGATION, CRANE_EVENT_NAVIGATION_FAILURE,
    CRANE_EVENT_RENDER_COMMIT, CRANE_HOST_MODE_LOCAL_VML, CRANE_HOST_MODE_PROGRAMMATIC,
    CRANE_MOCK_OK, CRANE_QUERY_CAPABILITY_IDS, CRANE_QUERY_DEVTOOLS_INFO,
    CRANE_QUERY_DIALECT_MANIFEST, CRANE_QUERY_LAST_ACCEPT_HEADER, CRANE_QUERY_TAB_HISTORY,
    CRANE_QUERY_TAB_TREE, CRANE_WIRE_KIND_DIALECT_MANIFEST, CraneBytes, CraneMockHost,
    CraneMockHostOptions, CraneOwnedBytes, OwnedBytes,
};
use crate::geometry::{FyreCssEnv, FyreViewportMetrics};
use crate::profile::{FyreClientProfile, FyreContrast};
use crate::types::{
    FyreConnectionState, FyreConsoleLevel, FyreConsoleMessage, FyreDevToolsInfo,
    FyreDevToolsOptions, FyreDiagnostic, FyreDialectManifest, FyreDialogKind, FyreDialogRequest,
    FyreDialogResponse, FyreFontFacePayload, FyreInputEvent, FyreInteractionStates,
    FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreMemoryPressureLevel,
    FyreNavigationEvent, FyreNavigationKind, FyreNodeId, FyreNodeKind, FyrePresentationHint,
    FyreReachabilityState, FyreScrollAnchor, FyreSubtreeNode, FyreTabId, FyreUserPreferences,
    RenderCommit, RenderOp, validate_custom_event_json,
};
use crate::vml_parser::{VmlHeadMetadata, extract_head_metadata};
use crate::vss::{
    FyreDialectCapabilities, LocalVssEngine, LocalVssParser, SignatureProbe,
    VssRuleStatement, normalize_gpui_vss,
};
use crate::wire::{
    WireClientProfile, WireControlState, WireDialogRequest, WireDialogResponse, WireInputEvent,
    WireNavigationEvent, WireNavigationFailure, WireNodeKind, WireReader, WireRenderCommit,
    WireRenderOp, WireSubtreeNode, WireTabHistory, WireWriter, encode_client_profile,
    encode_ops_list, fyre_states_to_zig_bits, prefs_from_profile, zig_bits_to_fyre_states,
};
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE, VSS_MEDIA_TYPE};

/// Callback signature invoked when JS/host invokes a registered native capability.
pub type CapabilityHookFn =
    Arc<dyn Fn(&str, &str, &str) -> Result<String, String> + Send + Sync>;

/// Callback signature invoked when JS/host invokes a registered native function on a node.
pub type NativeFunctionHookFn =
    Arc<dyn Fn(FyreTabId, FyreNodeId, &str, &str) -> Result<String, String> + Send + Sync>;

/// Unified host event delivered over [`FyreHost::subscribe_events`].
#[derive(Debug, Clone, PartialEq)]
pub enum FyreHostEvent {
    Commit(RenderCommit),
    Navigation(FyreNavigationEvent),
    DialogRequested(FyreDialogRequest),
    ConnectionChanged { tab_id: FyreTabId, state: FyreConnectionState },
    LifecycleTemplateChanged {
        tab_id: FyreTabId,
        active: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    },
    Console(FyreConsoleMessage),
    FontFace { tab_id: FyreTabId, font_face: FyreFontFacePayload },
    Diagnostic { tab_id: Option<FyreTabId>, diagnostic: FyreDiagnostic },
}

/// Response returned by a registered dynamic route handler in [`LocalVmlMockHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FyreRouteResponse {
    Ok { content_type: String, body: String },
    NotFound { message: String },
    ServiceUnavailable { message: String },
    HttpError { status_code: u16, message: String },
}

impl FyreRouteResponse {
    #[must_use]
    pub fn vml(body: impl Into<String>) -> Self {
        Self::Ok { content_type: VML_MEDIA_TYPE.to_owned(), body: body.into() }
    }

    #[must_use]
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound { message: message.into() }
    }

    #[must_use]
    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::ServiceUnavailable { message: message.into() }
    }
}

/// Synchronous Fyre engine host contract (`SPEC.md` §4.1).
pub trait FyreHost {
    fn start(&mut self) {}
    fn shutdown(&mut self) {}
    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId;
    fn close_tab(&mut self, tab_id: FyreTabId);
    fn navigate(&mut self, tab_id: FyreTabId, url: &str);
    fn go_back(&mut self, tab_id: FyreTabId) -> bool;
    fn go_forward(&mut self, tab_id: FyreTabId) -> bool;
    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        let clamped = delta.clamp(-1024, 1024);
        if clamped < 0 {
            let mut moved = false;
            for _ in 0..clamped.unsigned_abs() {
                if self.go_back(tab_id) {
                    moved = true;
                } else {
                    break;
                }
            }
            moved
        } else if clamped > 0 {
            let mut moved = false;
            for _ in 0..clamped.unsigned_abs() {
                if self.go_forward(tab_id) {
                    moved = true;
                } else {
                    break;
                }
            }
            moved
        } else {
            false
        }
    }
    fn reload(&mut self, tab_id: FyreTabId);
    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool;
    fn request_resync(&mut self, _tab_id: FyreTabId) {}
    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent);
    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool;
    fn sync_client_profile(&mut self, profile: FyreClientProfile);
    fn client_profile(&self) -> &FyreClientProfile;
    fn set_dialect_capabilities(&mut self, _capabilities: FyreDialectCapabilities) {}
    fn set_preferences(&mut self, _prefs: FyreUserPreferences) {}
    fn notify_layout_updated(&mut self, _tab_id: FyreTabId) {}
    fn notify_memory_pressure(&mut self, _level: FyreMemoryPressureLevel) {}
    fn flush_storage(&mut self) {}
    fn set_network_reachability(&mut self, _state: FyreReachabilityState) {}
    fn set_viewport(&mut self, _tab_id: FyreTabId, _metrics: FyreViewportMetrics) {}
    fn set_css_env(&mut self, _tab_id: FyreTabId, _env: FyreCssEnv) {}
    fn set_visibility(&mut self, _tab_id: FyreTabId, _visible: bool) {}
    fn register_capability_id(&mut self, _capability_id: &str) {}
    fn unregister_capability_id(&mut self, _capability_id: &str) {}
    fn set_capability_hook(&mut self, _hook: Option<CapabilityHookFn>) {}
    fn invoke_capability(
        &self,
        _capability_id: &str,
        _method: &str,
        _payload_json: &str,
    ) -> Result<String, String> {
        Err("capability invocation unsupported by host".to_owned())
    }
    fn set_native_function_hook(&mut self, _hook: Option<NativeFunctionHookFn>) {}
    fn invoke_native_function(
        &self,
        _tab_id: FyreTabId,
        _node_id: FyreNodeId,
        _fn_name: &str,
        _arg_json: &str,
    ) -> Result<String, String> {
        Err("native function invocation unsupported by host".to_owned())
    }
    fn register_dialect_manifest(&mut self, _manifest: &FyreDialectManifest) -> Result<(), i32> {
        Err(ffi::CRANE_MOCK_ERR_INTERNAL)
    }
    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest> {
        None
    }
    fn start_devtools(&mut self, _options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String> {
        Err("devtools unsupported by host".to_owned())
    }
    fn stop_devtools(&mut self) {}
    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo> {
        None
    }
    fn load_vml_with_hint(
        &mut self,
        _tab_id: FyreTabId,
        _url: &str,
        _vml: &str,
        _hint: FyrePresentationHint,
    ) -> bool {
        false
    }
    fn same_document_replace(&mut self, tab_id: FyreTabId, url: &str, vml: &str) -> bool {
        self.load_vml_with_hint(tab_id, url, vml, FyrePresentationHint::Replace)
    }
    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode>;
    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState>;
    fn pending_dialogs(&self) -> Vec<FyreDialogRequest>;
    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore;
    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore> {
        None
    }
    fn subscribe_commits(&mut self) -> Receiver<RenderCommit>;
    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent>;
}

type RouteHandler = Arc<dyn Fn(&FyreClientProfile) -> FyreRouteResponse + Send + Sync>;
type InputCallback = Box<dyn FnMut(&mut LocalVmlMockHost, FyreTabId, &FyreInputEvent) + Send>;
type DialogCallback = Box<dyn FnMut(&mut LocalVmlMockHost, u64, &FyreDialogResponse) + Send>;

#[derive(Debug, Clone)]
struct RegisteredStylesheet {
    content_type: String,
    normalized_body: String,
}

#[derive(Debug, Clone)]
enum DynamicRouteOutcome {
    Ok { url: String, preprocessed_vml: String },
    Error { status_code: u16, message: String },
}

struct RawZigEvent {
    kind: u32,
    tab_id: u64,
    payload: Vec<u8>,
}

struct EventSink {
    events: Mutex<VecDeque<RawZigEvent>>,
}

impl EventSink {
    fn new() -> Self {
        Self { events: Mutex::new(VecDeque::new()) }
    }

    fn drain(&self) -> Vec<RawZigEvent> {
        self.events.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }
}

struct DynamicRouteCtx {
    handler: RouteHandler,
    outcome_sink: Arc<Mutex<Option<DynamicRouteOutcome>>>,
}

struct ProbeCtx {
    probe: SignatureProbe,
}

struct CapabilityHookCtx {
    hook: CapabilityHookFn,
}

struct NativeFunctionHookCtx {
    hook: NativeFunctionHookFn,
}

struct CraneHostHandle(*mut CraneMockHost);

// SAFETY: `crane_mock_host_t` is internally mutex-synchronized in Zig (`crane-mock`).
unsafe impl Send for CraneHostHandle {}
unsafe impl Sync for CraneHostHandle {}

impl Drop for CraneHostHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Clear callbacks before destroying host so no callback fires during drop.
            unsafe {
                ffi::crane_mock_host_set_delegate(self.0, None, ptr::null_mut());
                ffi::crane_mock_host_set_capability_hook(self.0, None, ptr::null_mut(), None);
                ffi::crane_mock_host_set_native_function_hook(self.0, None, ptr::null_mut(), None);
                ffi::crane_mock_host_stop_devtools(self.0);
                ffi::crane_mock_host_destroy(self.0);
            }
            self.0 = ptr::null_mut();
        }
    }
}

unsafe extern "C" fn zig_event_trampoline(
    ctx: *mut c_void,
    kind: u32,
    tab_id: u64,
    payload: CraneBytes,
) {
    if ctx.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `ctx` points to `EventSink` which outlives `CraneHostHandle` via field order.
        let sink = unsafe { &*(ctx.cast::<EventSink>()) };
        let bytes = unsafe { payload.as_slice() };
        let mut queue = sink.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.push_back(RawZigEvent { kind, tab_id, payload: bytes.to_vec() });
    }));
}

unsafe extern "C" fn zig_dynamic_route_trampoline(
    ctx: *mut c_void,
    url: CraneBytes,
    _accept_header: CraneBytes,
    parsed_profile_wire: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let route_ctx = unsafe { &*(ctx.cast::<DynamicRouteCtx>()) };
        let url_str = String::from_utf8_lossy(unsafe { url.as_slice() }).into_owned();
        let profile = WireReader::new(unsafe { parsed_profile_wire.as_slice() })
            .read_client_profile()
            .map(|w| FyreClientProfile::from_wire_profile(&w))
            .unwrap_or_default();

        let (outcome, ret) = match (route_ctx.handler)(&profile) {
            FyreRouteResponse::Ok { body, .. } => {
                let preprocessed = preprocess_vml_for_zig(&body);
                let bytes = ffi::alloc_crane_bytes(preprocessed.as_bytes());
                (DynamicRouteOutcome::Ok { url: url_str, preprocessed_vml: preprocessed }, bytes)
            }
            FyreRouteResponse::NotFound { message } => {
                (DynamicRouteOutcome::Error { status_code: 404, message }, CraneOwnedBytes::empty())
            }
            FyreRouteResponse::ServiceUnavailable { message } => {
                (DynamicRouteOutcome::Error { status_code: 503, message }, CraneOwnedBytes::empty())
            }
            FyreRouteResponse::HttpError { status_code, message } => {
                (DynamicRouteOutcome::Error { status_code, message }, CraneOwnedBytes::empty())
            }
        };
        let mut guard =
            route_ctx.outcome_sink.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(outcome);
        ret
    }))
    .unwrap_or_else(|_| CraneOwnedBytes::empty())
}

unsafe extern "C" fn destroy_dynamic_route_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(ctx.cast::<DynamicRouteCtx>()));
        }));
    }
}

unsafe extern "C" fn zig_probe_trampoline(ctx: *mut c_void, stmt: CraneBytes) -> bool {
    if ctx.is_null() {
        return false;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let probe_ctx = unsafe { &*(ctx.cast::<ProbeCtx>()) };
        std::str::from_utf8(unsafe { stmt.as_slice() }).is_ok_and(|t| (probe_ctx.probe)(t))
    }))
    .unwrap_or(false)
}

unsafe extern "C" fn destroy_probe_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(ctx.cast::<ProbeCtx>()));
        }));
    }
}

unsafe extern "C" fn zig_capability_trampoline(
    ctx: *mut c_void,
    capability_id: CraneBytes,
    method: CraneBytes,
    payload_json: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let hook_ctx = unsafe { &*(ctx.cast::<CapabilityHookCtx>()) };
        let cap_id = String::from_utf8_lossy(unsafe { capability_id.as_slice() });
        let meth = String::from_utf8_lossy(unsafe { method.as_slice() });
        let payload = String::from_utf8_lossy(unsafe { payload_json.as_slice() });
        let json = match (hook_ctx.hook)(&cap_id, &meth, &payload) {
            Ok(res) => res,
            Err(err) => {
                let mut out = String::from("{\"error\":");
                crate::json::write_json_string(&mut out, &err);
                out.push('}');
                out
            }
        };
        ffi::alloc_crane_bytes(json.as_bytes())
    }))
    .unwrap_or_else(|_| ffi::alloc_crane_bytes(b"{\"error\":\"capability callback panicked\"}"))
}

unsafe extern "C" fn destroy_capability_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(ctx.cast::<CapabilityHookCtx>()));
        }));
    }
}

unsafe extern "C" fn zig_native_function_trampoline(
    ctx: *mut c_void,
    tab_id: u64,
    node_id: u64,
    fn_name: CraneBytes,
    arg_json: CraneBytes,
) -> CraneOwnedBytes {
    if ctx.is_null() {
        return CraneOwnedBytes::empty();
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let hook_ctx = unsafe { &*(ctx.cast::<NativeFunctionHookCtx>()) };
        let name = String::from_utf8_lossy(unsafe { fn_name.as_slice() });
        let arg = String::from_utf8_lossy(unsafe { arg_json.as_slice() });
        let json = match (hook_ctx.hook)(FyreTabId(tab_id), FyreNodeId(node_id), &name, &arg) {
            Ok(res) => res,
            Err(err) => {
                let mut out = String::from("{\"error\":");
                crate::json::write_json_string(&mut out, &err);
                out.push('}');
                out
            }
        };
        ffi::alloc_crane_bytes(json.as_bytes())
    }))
    .unwrap_or_else(|_| ffi::alloc_crane_bytes(b"{\"error\":\"native function callback panicked\"}"))
}

unsafe extern "C" fn destroy_native_fn_ctx(ctx: *mut c_void) {
    if !ctx.is_null() {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(ctx.cast::<NativeFunctionHookCtx>()));
        }));
    }
}

struct TabMeta {
    revision: u64,
    staged_nodes: BTreeMap<FyreNodeId, FyreSubtreeNode>,
    resolved_styles: BTreeMap<FyreNodeId, Vec<String>>,
    history: Vec<String>,
    history_index: Option<usize>,
    last_requested_url: Option<String>,
    connection_state: FyreConnectionState,
    active_lifecycle: Option<(FyreLifecycleTemplate, FyreLifecycleTemplateTier)>,
    lifecycle_override_root: Option<FyreSubtreeNode>,
    last_commit: Option<RenderCommit>,
}

impl TabMeta {
    fn new() -> Self {
        Self {
            revision: 0,
            staged_nodes: BTreeMap::new(),
            resolved_styles: BTreeMap::new(),
            history: Vec::new(),
            history_index: None,
            last_requested_url: None,
            connection_state: FyreConnectionState::Launch,
            active_lifecycle: None,
            lifecycle_override_root: None,
            last_commit: None,
        }
    }

    fn current_url(&self) -> Option<&str> {
        self.history_index
            .and_then(|idx| self.history.get(idx))
            .map(String::as_str)
            .or(self.last_requested_url.as_deref())
    }

    fn can_go_back(&self) -> bool {
        self.history_index.is_some_and(|idx| idx > 0)
    }

    fn can_go_forward(&self) -> bool {
        self.history_index.is_some_and(|idx| idx + 1 < self.history.len())
    }
}

/// Full local VML 2.0 + VSS 1.0 mock host backed by Zig `crane-mock` (`CRANE_HOST_MODE_LOCAL_VML`).
pub struct LocalVmlMockHost {
    /// Declared before `event_sink` so `CraneHostHandle::drop` runs before `event_sink` is freed.
    handle: CraneHostHandle,
    event_sink: Box<EventSink>,
    outcome_sink: Arc<Mutex<Option<DynamicRouteOutcome>>>,
    profile: FyreClientProfile,
    capabilities: FyreDialectCapabilities,
    lifecycle_store: FyreLifecycleTemplateStore,
    next_dialog_id: u64,
    tabs: BTreeMap<FyreTabId, TabMeta>,
    static_route_vml: BTreeMap<String, String>,
    dynamic_routes: BTreeMap<String, RouteHandler>,
    stylesheets: BTreeMap<String, RegisteredStylesheet>,
    cached_routes: HashSet<String>,
    simulated_route_status: BTreeMap<String, u16>,
    global_simulated_status: Option<u16>,
    pending_dialogs: BTreeMap<u64, FyreDialogRequest>,
    commit_subscribers: Vec<Sender<RenderCommit>>,
    event_subscribers: Vec<Sender<FyreHostEvent>>,
    input_callbacks: Vec<InputCallback>,
    dialog_callbacks: Vec<DialogCallback>,
}

impl Default for LocalVmlMockHost {
    fn default() -> Self {
        Self::new(FyreClientProfile::default())
    }
}

impl LocalVmlMockHost {
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        Self::new_with_mode(profile, CRANE_HOST_MODE_LOCAL_VML)
    }

    fn new_with_mode(profile: FyreClientProfile, mode: u32) -> Self {
        let event_sink = Box::new(EventSink::new());
        let sink_ptr: *mut c_void = (&*event_sink as *const EventSink).cast_mut().cast();
        let opts = CraneMockHostOptions {
            struct_size: u32::try_from(std::mem::size_of::<CraneMockHostOptions>())
                .expect("options struct fits in u32"),
            mode,
            dialect: CraneBytes::from_str(FYRE_DIALECT),
            on_event: Some(zig_event_trampoline),
            event_ctx: sink_ptr,
        };
        let raw_host = unsafe { ffi::crane_mock_host_create(&opts) };
        assert!(!raw_host.is_null(), "crane_mock_host_create returned NULL");
        unsafe {
            let _ = ffi::crane_mock_host_start(raw_host);
        }

        let capabilities = FyreDialectCapabilities::gpui_default();
        let host = Self {
            handle: CraneHostHandle(raw_host),
            event_sink,
            outcome_sink: Arc::new(Mutex::new(None)),
            profile: profile.clone(),
            capabilities: capabilities.clone(),
            lifecycle_store: FyreLifecycleTemplateStore::new(),
            next_dialog_id: 1,
            tabs: BTreeMap::new(),
            static_route_vml: BTreeMap::new(),
            dynamic_routes: BTreeMap::new(),
            stylesheets: BTreeMap::new(),
            cached_routes: HashSet::new(),
            simulated_route_status: BTreeMap::new(),
            global_simulated_status: None,
            pending_dialogs: BTreeMap::new(),
            commit_subscribers: Vec::new(),
            event_subscribers: Vec::new(),
            input_callbacks: Vec::new(),
            dialog_callbacks: Vec::new(),
        };
        host.push_profile_to_zig(&profile);
        host.push_capabilities_to_zig(&capabilities);
        let _ = host.event_sink.drain();
        host
    }

    pub fn register_route<F>(&mut self, path: impl Into<String>, handler: F)
    where
        F: Fn(&FyreClientProfile) -> FyreRouteResponse + Send + Sync + 'static,
    {
        let key = path.into();
        let arc_handler: RouteHandler = Arc::new(handler);
        self.static_route_vml.remove(&key);
        self.dynamic_routes.insert(key.clone(), Arc::clone(&arc_handler));
        let ctx = Box::into_raw(Box::new(DynamicRouteCtx {
            handler: arc_handler,
            outcome_sink: Arc::clone(&self.outcome_sink),
        }));
        let status = unsafe {
            ffi::crane_mock_host_register_dynamic_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                Some(zig_dynamic_route_trampoline),
                ctx.cast::<c_void>(),
                Some(destroy_dynamic_route_ctx),
                false,
            )
        };
        if status != CRANE_MOCK_OK {
            unsafe { destroy_dynamic_route_ctx(ctx.cast::<c_void>()) };
        }
    }

    pub fn register_static_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        let key = path.into();
        let preprocessed = preprocess_vml_for_zig(&vml.into());
        self.dynamic_routes.remove(&key);
        self.static_route_vml.insert(key.clone(), preprocessed.clone());
        unsafe {
            let _ = ffi::crane_mock_host_register_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                CraneBytes::from_str(&preprocessed),
                false,
            );
        }
    }

    pub fn register_failing_route(
        &mut self,
        path: impl Into<String>,
        status_code: Option<u16>,
        message: impl Into<String>,
        is_offline: bool,
    ) {
        let key = path.into();
        let msg = message.into();
        unsafe {
            let _ = ffi::crane_mock_host_register_failing_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                status_code.is_some(),
                status_code.map_or(0, i32::from),
                CraneBytes::from_str(&msg),
                is_offline,
            );
        }
    }

    pub fn register_stylesheet(
        &mut self,
        path: impl Into<String>,
        content_type: impl Into<String>,
        body: impl Into<String>,
    ) {
        let (key, ct, normalized) =
            (path.into(), content_type.into(), normalize_gpui_vss(&body.into()));
        self.stylesheets.insert(
            key.clone(),
            RegisteredStylesheet { content_type: ct.clone(), normalized_body: normalized.clone() },
        );
        unsafe {
            for cached in [false, true] {
                let _ = ffi::crane_mock_host_register_stylesheet(
                    self.handle.0,
                    CraneBytes::from_str(&key),
                    CraneBytes::from_str(&ct),
                    CraneBytes::from_str(&normalized),
                    cached,
                );
            }
        }
    }

    pub fn set_simulated_offline(&mut self, offline: bool) {
        unsafe { ffi::crane_mock_host_set_simulated_offline(self.handle.0, offline) };
    }

    #[must_use]
    pub fn is_simulated_offline(&self) -> bool {
        unsafe { ffi::crane_mock_host_is_simulated_offline(self.handle.0) }
    }

    pub fn set_simulated_status(&mut self, path: impl Into<String>, status_code: Option<u16>) {
        let key = path.into();
        if let Some(code) = status_code {
            self.simulated_route_status.insert(key, code);
        } else {
            self.simulated_route_status.remove(&key);
        }
    }

    pub fn set_global_simulated_status(&mut self, status_code: Option<u16>) {
        self.global_simulated_status = status_code;
    }

    pub fn mark_cached_route(&mut self, path: impl Into<String>, vml: impl Into<String>) {
        let key = path.into();
        let preprocessed = preprocess_vml_for_zig(&vml.into());
        self.cached_routes.insert(key.clone());
        unsafe {
            let _ = ffi::crane_mock_host_register_route(
                self.handle.0,
                CraneBytes::from_str(&key),
                CraneBytes::from_str(&preprocessed),
                true,
            );
        }
    }

    #[must_use]
    pub fn is_route_cached(&self, path: &str) -> bool {
        self.cached_routes.contains(path)
    }

    pub fn clear_cache(&mut self) {
        self.cached_routes.clear();
        for (path, sheet) in &self.stylesheets {
            unsafe {
                ffi::crane_mock_host_unregister_stylesheet(
                    self.handle.0,
                    CraneBytes::from_str(path),
                );
                let _ = ffi::crane_mock_host_register_stylesheet(
                    self.handle.0,
                    CraneBytes::from_str(path),
                    CraneBytes::from_str(&sheet.content_type),
                    CraneBytes::from_str(&sheet.normalized_body),
                    false,
                );
            }
        }
    }

    pub fn set_app_bundled_template(&mut self, template: FyreLifecycleTemplate) {
        self.lifecycle_store.set_app_bundled_template(template);
    }

    pub fn on_input<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, FyreTabId, &FyreInputEvent) + Send + 'static,
    {
        self.input_callbacks.push(Box::new(callback));
    }

    pub fn on_dialog_response<F>(&mut self, callback: F)
    where
        F: FnMut(&mut Self, u64, &FyreDialogResponse) + Send + 'static,
    {
        self.dialog_callbacks.push(Box::new(callback));
    }

    pub fn request_dialog(&mut self, tab_id: FyreTabId, kind: FyreDialogKind) -> FyreDialogRequest {
        let id = self.next_dialog_id;
        self.next_dialog_id = self.next_dialog_id.saturating_add(1);
        let req = FyreDialogRequest { id, tab_id, kind: kind.clone() };
        let (wire_kind, message, default_text) = match kind {
            FyreDialogKind::Alert(m) => (0u8, m, String::new()),
            FyreDialogKind::Confirm(m) => (1u8, m, String::new()),
            FyreDialogKind::Prompt { message, default_text } => (2u8, message, default_text),
        };
        let mut w = WireWriter::new();
        w.write_dialog_request(&WireDialogRequest {
            id,
            tab_id: tab_id.0,
            kind: wire_kind,
            message,
            default_text,
        });
        let bytes = w.into_bytes();
        unsafe { ffi::crane_mock_host_emit_dialog(self.handle.0, CraneBytes::from_slice(&bytes)) };
        self.drain_and_dispatch_zig_events(None);
        if let std::collections::btree_map::Entry::Vacant(entry) = self.pending_dialogs.entry(id) {
            entry.insert(req.clone());
            self.broadcast_event(FyreHostEvent::DialogRequested(req.clone()));
        }
        req
    }

    pub fn emit_console(&mut self, level: FyreConsoleLevel, message: &str) {
        unsafe {
            ffi::crane_mock_host_emit_console(
                self.handle.0,
                level as u8,
                CraneBytes::from_str(message),
            );
        }
        self.drain_and_dispatch_zig_events(None);
    }

    pub fn emit_font_face(&mut self, font_face: &FyreFontFacePayload) {
        let mut w = WireWriter::new();
        w.write_font_face(font_face);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_emit_font_face(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.drain_and_dispatch_zig_events(None);
    }

    pub fn simulate_connection_state(&mut self, tab_id: FyreTabId, state: FyreConnectionState) {
        let mut w = WireWriter::new();
        w.write_connection_state(tab_id.0, &state);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_simulate_connection_state(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);
    }

    #[must_use]
    pub fn dialect_manifest_to_json(manifest: &FyreDialectManifest) -> Option<String> {
        let mut w = WireWriter::new();
        w.write_dialect_manifest(manifest);
        let bytes = w.into_bytes();
        ffi::wire_to_json(CRANE_WIRE_KIND_DIALECT_MANIFEST, &bytes).ok()
    }

    #[must_use]
    pub fn query_last_accept_header_for_tab(&self, tab_id: FyreTabId) -> Option<String> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(
                self.handle.0,
                CRANE_QUERY_LAST_ACCEPT_HEADER,
                tab_id.0,
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK && !guard.as_slice().is_empty() {
            Some(guard.to_string_lossy())
        } else {
            None
        }
    }

    #[must_use]
    pub fn query_last_accept_header(&self) -> Option<String> {
        for &tid in self.tabs.keys().rev() {
            if let Some(hdr) = self.query_last_accept_header_for_tab(tid) {
                return Some(hdr);
            }
        }
        None
    }

    #[must_use]
    pub fn query_capability_ids(&self) -> Vec<String> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_CAPABILITY_IDS, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK && !guard.as_slice().is_empty() {
            WireReader::new(guard.as_slice()).read_str_list().unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    pub fn emit_ops_with_sequence(
        &mut self,
        tab_id: FyreTabId,
        ops: Vec<RenderOp>,
        explicit_sequence: u64,
    ) -> Option<RenderCommit> {
        let mut commit = self.emit_ops(tab_id, ops)?;
        commit.revision = explicit_sequence;
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.revision = explicit_sequence;
            tab.last_commit = Some(commit.clone());
        }
        Some(commit)
    }

    #[must_use]
    pub fn allocate_node_id(&mut self, tab_id: FyreTabId) -> Option<FyreNodeId> {
        if !self.tabs.contains_key(&tab_id) {
            return None;
        }
        let mut base_id = 0u64;
        let status = unsafe {
            ffi::crane_mock_host_allocate_node_ids(self.handle.0, tab_id.0, 1, &mut base_id)
        };
        (status == CRANE_MOCK_OK && base_id > 0).then_some(FyreNodeId(base_id))
    }

    pub fn emit_ops(&mut self, tab_id: FyreTabId, ops: Vec<RenderOp>) -> Option<RenderCommit> {
        if !self.tabs.contains_key(&tab_id) {
            return None;
        }
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.lifecycle_override_root = None;
        }

        let current_tree = self.query_tab_tree_raw(tab_id);
        let mut removed_styled_ids: Vec<FyreNodeId> = Vec::new();
        let mut wire_ops: Vec<WireRenderOp> = Vec::with_capacity(ops.len());
        let mut touched_inline_styles: Vec<(FyreNodeId, Option<String>)> = Vec::new();
        let mut has_replace_root = false;

        for op in &ops {
            match op {
                RenderOp::ReplaceRoot { root } => {
                    has_replace_root = true;
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.staged_nodes.clear();
                        tab.resolved_styles.clear();
                    }
                    let mut wire_node = WireSubtreeNode::from_fyre(root);
                    normalize_wire_node_inline_styles(&mut wire_node);
                    wire_ops.push(WireRenderOp::ResetDocument(wire_node));
                }
                RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
                    let mut wire_child = WireSubtreeNode::from_fyre(node);
                    normalize_wire_node_inline_styles(&mut wire_child);
                    wire_ops.push(WireRenderOp::InsertSubtree {
                        parent_id: parent_id.0,
                        previous_sibling_id: previous_sibling_id.map(|id| id.0),
                        node: wire_child,
                    });
                }
                RenderOp::CreateNode { node } => {
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.staged_nodes.insert(node.id, node.clone());
                    }
                }
                RenderOp::InsertChild { parent_id, child_id, index } => {
                    let child_node = self
                        .tabs
                        .get_mut(&tab_id)
                        .and_then(|t| t.staged_nodes.remove(child_id))
                        .or_else(|| {
                            current_tree
                                .as_ref()
                                .and_then(|t| find_wire_node(t, child_id.0))
                                .map(WireSubtreeNode::to_fyre)
                        });
                    if let Some(child) = child_node {
                        let prev_sibling_id = current_tree
                            .as_ref()
                            .and_then(|t| find_wire_node(t, parent_id.0))
                            .and_then(|p| {
                                (*index > 0)
                                    .then(|| (*index).min(p.children.len()).checked_sub(1))
                                    .flatten()
                                    .and_then(|idx| p.children.get(idx))
                                    .map(|c| c.id)
                            });
                        let mut wire_child = WireSubtreeNode::from_fyre(&child);
                        normalize_wire_node_inline_styles(&mut wire_child);
                        wire_ops.push(WireRenderOp::InsertSubtree {
                            parent_id: parent_id.0,
                            previous_sibling_id: prev_sibling_id,
                            node: wire_child,
                        });
                    }
                }
                RenderOp::RemoveNode { node_id } => {
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.staged_nodes.remove(node_id);
                    }
                    if let Some(ref tree) = current_tree
                        && let Some(target) = find_wire_node(tree, node_id.0)
                    {
                        collect_styled_ids_in_wire_subtree(target, &mut removed_styled_ids);
                    }
                    if self.tabs.get(&tab_id).is_some_and(|t| {
                        t.resolved_styles.get(node_id).is_some_and(|s| !s.is_empty())
                    }) && !removed_styled_ids.contains(node_id)
                    {
                        removed_styled_ids.push(*node_id);
                    }
                    wire_ops.push(WireRenderOp::RemoveNode(node_id.0));
                }
                RenderOp::SetAttribute { node_id, name, value } => {
                    if let Some(staged) =
                        self.tabs.get_mut(&tab_id).and_then(|t| t.staged_nodes.get_mut(node_id))
                    {
                        staged.attributes.insert(name.clone(), value.clone());
                        if name == "style" {
                            staged.inline_style = Some(value.clone());
                        }
                        continue;
                    }
                    let val = if name == "style" {
                        touched_inline_styles.push((*node_id, Some(value.clone())));
                        normalize_gpui_vss(value)
                    } else {
                        value.clone()
                    };
                    wire_ops.push(WireRenderOp::SetAttribute {
                        node_id: node_id.0,
                        name: name.clone(),
                        value: val,
                    });
                }
                RenderOp::RemoveAttribute { node_id, name } => {
                    if let Some(staged) =
                        self.tabs.get_mut(&tab_id).and_then(|t| t.staged_nodes.get_mut(node_id))
                    {
                        staged.attributes.remove(name);
                        if name == "style" {
                            staged.inline_style = None;
                        }
                        continue;
                    }
                    if name == "style" {
                        touched_inline_styles.push((*node_id, None));
                    }
                    wire_ops.push(WireRenderOp::RemoveAttribute {
                        node_id: node_id.0,
                        name: name.clone(),
                    });
                }
                RenderOp::SetText { node_id, text } => {
                    if let Some(staged) =
                        self.tabs.get_mut(&tab_id).and_then(|t| t.staged_nodes.get_mut(node_id))
                    {
                        staged.text.clone_from(text);
                        continue;
                    }
                    wire_ops.push(WireRenderOp::SetText { node_id: node_id.0, text: text.clone() });
                }
                RenderOp::SetControlState { node_id, state } => {
                    if let Some(staged) =
                        self.tabs.get_mut(&tab_id).and_then(|t| t.staged_nodes.get_mut(node_id))
                    {
                        staged.control_state = Some(state.clone());
                        continue;
                    }
                    wire_ops.push(WireRenderOp::SetControlState {
                        node_id: node_id.0,
                        state: WireControlState::from_fyre(Some(state)),
                    });
                }
                RenderOp::SetFocus { node_id } => {
                    wire_ops.push(WireRenderOp::SetFocus(node_id.map(|id| id.0)));
                }
                RenderOp::SetInteractionStates { node_id, states } => {
                    if let Some(staged) =
                        self.tabs.get_mut(&tab_id).and_then(|t| t.staged_nodes.get_mut(node_id))
                    {
                        staged.interaction_states = *states;
                        continue;
                    }
                    wire_ops.push(WireRenderOp::SetInteractionStates {
                        node_id: node_id.0,
                        states: fyre_states_to_zig_bits(*states),
                    });
                }
                RenderOp::ScrollTo { node_id, x, y, animated } => {
                    wire_ops.push(WireRenderOp::ScrollTo {
                        node_id: node_id.0,
                        x: *x,
                        y: *y,
                        animated: *animated,
                    });
                }
                RenderOp::ScrollIntoView { node_id, anchor, animated } => {
                    wire_ops.push(WireRenderOp::ScrollIntoView {
                        node_id: node_id.0,
                        anchor: *anchor as u8,
                        animated: *animated,
                    });
                }
                RenderOp::SetResolvedStyles { node_id, statements } => {
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        if let Some(stmts) = statements {
                            tab.resolved_styles.insert(*node_id, stmts.clone());
                        } else {
                            tab.resolved_styles.remove(node_id);
                        }
                    }
                    wire_ops.push(WireRenderOp::SetResolvedStyles {
                        node_id: node_id.0,
                        statements: statements.clone(),
                    });
                }
                RenderOp::SetInternedStyles { .. } => {}
                RenderOp::ClearStyles { node_id } => {
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.resolved_styles.remove(node_id);
                    }
                    wire_ops.push(WireRenderOp::SetResolvedStyles {
                        node_id: node_id.0,
                        statements: None,
                    });
                }
            }
        }

        let _ = self.event_sink.drain();
        if !wire_ops.is_empty() {
            let ops_bytes = encode_ops_list(&wire_ops);
            unsafe {
                let _ = ffi::crane_mock_host_emit_ops(
                    self.handle.0,
                    tab_id.0,
                    CraneBytes::from_slice(&ops_bytes),
                    false,
                    0,
                    ptr::null_mut(),
                );
            }
        }

        let mut style_table: Vec<String> = Vec::new();
        let mut style_ops: Vec<RenderOp> = Vec::new();
        let mut style_commit_seen = false;
        for ev in self.event_sink.drain() {
            if ev.kind == CRANE_EVENT_RENDER_COMMIT
                && ev.tab_id == tab_id.0
                && let Ok(wire_commit) = WireReader::new(&ev.payload).read_render_commit()
                && !wire_commit.ops.is_empty()
                && wire_commit.ops.iter().all(|o| {
                    matches!(
                        o,
                        WireRenderOp::SetInternedStyles { .. }
                            | WireRenderOp::SetResolvedStyles { .. }
                    )
                })
            {
                style_commit_seen = true;
                merge_wire_commit_ops(
                    &wire_commit,
                    false,
                    &mut style_table,
                    &mut style_ops,
                    self.tabs.get_mut(&tab_id),
                );
            }
        }

        if !style_commit_seen && !touched_inline_styles.is_empty() {
            let mut intern_map: HashMap<String, usize> =
                style_table.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();
            for (nid, raw_opt) in touched_inline_styles {
                let stmts: Vec<String> = raw_opt
                    .as_deref()
                    .map(|raw| {
                        LocalVssParser::parse_inline_style(raw)
                            .statements
                            .into_iter()
                            .filter_map(|st| match st {
                                VssRuleStatement::Modifier(m) => Some(m),
                                VssRuleStatement::Reset => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if stmts.is_empty() {
                    style_ops.push(RenderOp::ClearStyles { node_id: nid });
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.resolved_styles.remove(&nid);
                    }
                } else {
                    let indices = stmts
                        .iter()
                        .map(|s| intern_style(&mut style_table, &mut intern_map, s))
                        .collect();
                    style_ops.push(RenderOp::SetInternedStyles {
                        node_id: nid,
                        style_indices: indices,
                    });
                    if let Some(tab) = self.tabs.get_mut(&tab_id) {
                        tab.resolved_styles.insert(nid, stmts);
                    }
                }
            }
        }

        for nid in removed_styled_ids {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                tab.resolved_styles.remove(&nid);
            }
            if !style_ops
                .iter()
                .any(|o| matches!(o, RenderOp::ClearStyles { node_id } if *node_id == nid))
            {
                style_ops.push(RenderOp::ClearStyles { node_id: nid });
            }
        }

        let mut emitted_ops = ops;
        if has_replace_root && let Some(fresh_root) = self.node_snapshot(tab_id) {
            for op in &mut emitted_ops {
                if let RenderOp::ReplaceRoot { root } = op {
                    *root = fresh_root.clone();
                }
            }
        }
        emitted_ops.extend(style_ops);

        let commit = {
            let tab = self.tabs.get_mut(&tab_id)?;
            tab.revision = next_revision(tab.revision);
            let commit = RenderCommit {
                tab_id,
                revision: tab.revision,
                timestamp_ns: 0,
                ops: emitted_ops,
                style_table,
                diagnostics: Vec::new(),
            };
            tab.last_commit = Some(commit.clone());
            commit
        };
        self.broadcast_commit(commit.clone());
        Some(commit)
    }

    #[must_use]
    pub fn history(&self, tab_id: FyreTabId) -> Option<&[String]> {
        self.tabs.get(&tab_id).map(|t| t.history.as_slice())
    }

    #[must_use]
    pub fn current_url(&self, tab_id: FyreTabId) -> Option<&str> {
        self.tabs.get(&tab_id).and_then(TabMeta::current_url)
    }

    #[must_use]
    pub fn can_go_back(&self, tab_id: FyreTabId) -> bool {
        self.tabs.get(&tab_id).is_some_and(TabMeta::can_go_back)
    }

    #[must_use]
    pub fn can_go_forward(&self, tab_id: FyreTabId) -> bool {
        self.tabs.get(&tab_id).is_some_and(TabMeta::can_go_forward)
    }

    #[must_use]
    pub fn last_commit(&self, tab_id: FyreTabId) -> Option<&RenderCommit> {
        self.tabs.get(&tab_id).and_then(|t| t.last_commit.as_ref())
    }

    #[must_use]
    pub fn active_lifecycle_template(
        &self,
        tab_id: FyreTabId,
    ) -> Option<(&FyreLifecycleTemplate, FyreLifecycleTemplateTier)> {
        self.tabs
            .get(&tab_id)
            .and_then(|t| t.active_lifecycle.as_ref())
            .map(|(tpl, tier)| (tpl, *tier))
    }

    fn push_profile_to_zig(&self, profile: &FyreClientProfile) {
        let bytes = encode_client_profile(&WireClientProfile::from_fyre(profile));
        unsafe {
            ffi::crane_mock_host_set_client_profile(self.handle.0, CraneBytes::from_slice(&bytes));
        }
    }

    fn push_capabilities_to_zig(&self, capabilities: &FyreDialectCapabilities) {
        let mut w = WireWriter::new();
        w.write_dialect_capabilities(&capabilities.to_wire());
        let bytes = w.into_bytes();
        if let Some(probe) = capabilities.memoized_probe_arc() {
            let ctx = Box::into_raw(Box::new(ProbeCtx { probe }));
            unsafe {
                ffi::crane_mock_host_set_dialect_capabilities(
                    self.handle.0,
                    CraneBytes::from_slice(&bytes),
                    Some(zig_probe_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_probe_ctx),
                );
            }
        } else {
            unsafe {
                ffi::crane_mock_host_set_dialect_capabilities(
                    self.handle.0,
                    CraneBytes::from_slice(&bytes),
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn query_tab_tree_raw(&self, tab_id: FyreTabId) -> Option<WireSubtreeNode> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_TAB_TREE, tab_id.0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_subtree_node().ok())
            .flatten()
    }

    fn query_tab_history(&self, tab_id: FyreTabId) -> Option<WireTabHistory> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_TAB_HISTORY, tab_id.0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_tab_history().ok())
            .flatten()
    }

    fn refresh_tab_history(&mut self, tab_id: FyreTabId) {
        if let Some(hist) = self.query_tab_history(tab_id)
            && let Some(tab) = self.tabs.get_mut(&tab_id)
        {
            tab.history = hist.urls;
            tab.history_index =
                usize::try_from(hist.current_index).ok().filter(|&i| i < tab.history.len());
        }
    }

    fn emit_simulated_failure(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        status_code: Option<u16>,
        message: String,
        is_offline: bool,
    ) {
        let mut w = WireWriter::new();
        w.write_navigation_failure(&WireNavigationFailure {
            tab_id: tab_id.0,
            url: url.to_owned(),
            message,
            status_code: status_code.map(i32::from),
            is_offline,
        });
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_emit_navigation_failure(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(Some(url));
    }

    fn drain_and_dispatch_zig_events(&mut self, navigated_url: Option<&str>) {
        let raw_events = self.event_sink.drain();
        let dyn_outcome = self.outcome_sink.lock().ok().and_then(|mut g| g.take());
        let is_offline = self.is_simulated_offline();

        let mut pending_commits: BTreeMap<FyreTabId, RenderCommit> = BTreeMap::new();
        let mut commit_order: Vec<FyreTabId> = Vec::new();
        let mut nav_events: Vec<WireNavigationEvent> = Vec::new();
        let mut nav_failures: Vec<WireNavigationFailure> = Vec::new();
        let mut dialog_requests: Vec<FyreDialogRequest> = Vec::new();
        let mut console_events: Vec<FyreConsoleMessage> = Vec::new();
        let mut font_face_events: Vec<(FyreTabId, FyreFontFacePayload)> = Vec::new();
        let mut conn_changes: Vec<(FyreTabId, FyreConnectionState)> = Vec::new();
        let mut had_reset: HashSet<FyreTabId> = HashSet::new();

        if let Some(url) = navigated_url {
            self.lifecycle_store.set_origin_from_url(url);
        }

        for ev in raw_events {
            let tab_id = FyreTabId(ev.tab_id);
            match ev.kind {
                CRANE_EVENT_RENDER_COMMIT => {
                    let Ok(wire_commit) = WireReader::new(&ev.payload).read_render_commit() else {
                        continue;
                    };
                    if let Some(WireRenderOp::ResetDocument(wire_root)) = wire_commit.ops.first() {
                        had_reset.insert(tab_id);
                        let (mut root, head_meta, mut diagnostics) =
                            unwrap_zig_document_node(wire_root);
                        self.lifecycle_store
                            .set_live_templates(head_meta.lifecycle_templates.clone(), true);
                        for diag in self.lifecycle_store.take_diagnostics() {
                            diagnostics.push(diag);
                        }
                        for ff in &head_meta.font_faces {
                            font_face_events.push((tab_id, ff.clone()));
                        }
                        append_head_dialect_diagnostics(
                            &head_meta,
                            &self.profile.dialect,
                            &mut diagnostics,
                        );
                        ensure_inline_styles_populated(&mut root);

                        let (style_table, style_ops, resolved_map) =
                            build_interned_styles_from_tree(&root);
                        let mut ops = Vec::with_capacity(1 + style_ops.len());
                        ops.push(RenderOp::ReplaceRoot { root });
                        ops.extend(style_ops);

                        if let Some(tab) = self.tabs.get_mut(&tab_id) {
                            tab.staged_nodes.clear();
                            tab.lifecycle_override_root = None;
                            tab.resolved_styles = resolved_map;
                            tab.revision = next_revision(tab.revision);
                            let commit = RenderCommit {
                                tab_id,
                                revision: tab.revision,
                                timestamp_ns: wire_commit.timestamp_ns,
                                ops,
                                style_table,
                                diagnostics,
                            };
                            tab.last_commit = Some(commit.clone());
                            if !pending_commits.contains_key(&tab_id) {
                                commit_order.push(tab_id);
                            }
                            pending_commits.insert(tab_id, commit);
                        }
                    } else if let Some(existing) = pending_commits.get_mut(&tab_id) {
                        merge_wire_commit_ops(
                            &wire_commit,
                            true,
                            &mut existing.style_table,
                            &mut existing.ops,
                            self.tabs.get_mut(&tab_id),
                        );
                        if let Some(tab) = self.tabs.get_mut(&tab_id) {
                            tab.last_commit = Some(existing.clone());
                        }
                    } else {
                        let (mut style_table, mut ops) = (Vec::new(), Vec::new());
                        merge_wire_commit_ops(
                            &wire_commit,
                            true,
                            &mut style_table,
                            &mut ops,
                            self.tabs.get_mut(&tab_id),
                        );
                        if !ops.is_empty()
                            && let Some(tab) = self.tabs.get_mut(&tab_id)
                        {
                            tab.revision = next_revision(tab.revision);
                            let commit = RenderCommit {
                                tab_id,
                                revision: tab.revision,
                                timestamp_ns: wire_commit.timestamp_ns,
                                ops,
                                style_table,
                                diagnostics: Vec::new(),
                            };
                            tab.last_commit = Some(commit.clone());
                            commit_order.push(tab_id);
                            pending_commits.insert(tab_id, commit);
                        }
                    }
                }
                CRANE_EVENT_NAVIGATION => {
                    if let Ok(nav) = WireReader::new(&ev.payload).read_navigation_event() {
                        nav_events.push(nav);
                    }
                }
                CRANE_EVENT_NAVIGATION_FAILURE => {
                    if let Ok(fail) = WireReader::new(&ev.payload).read_navigation_failure() {
                        nav_failures.push(fail);
                    }
                }
                CRANE_EVENT_DIALOG_REQUEST => {
                    if let Ok(wire_req) = WireReader::new(&ev.payload).read_dialog_request() {
                        let kind = match wire_req.kind {
                            1 => FyreDialogKind::Confirm(wire_req.message),
                            2 => FyreDialogKind::Prompt {
                                message: wire_req.message,
                                default_text: wire_req.default_text,
                            },
                            _ => FyreDialogKind::Alert(wire_req.message),
                        };
                        dialog_requests.push(FyreDialogRequest {
                            id: wire_req.id,
                            tab_id: FyreTabId(wire_req.tab_id),
                            kind,
                        });
                    }
                }
                CRANE_EVENT_CONSOLE => {
                    if let Ok(msg) = WireReader::new(&ev.payload).read_console_event() {
                        console_events.push(msg);
                    }
                }
                CRANE_EVENT_CONNECTION_STATE => {
                    if let Ok(state) = WireReader::new(&ev.payload).read_connection_state() {
                        conn_changes.push((tab_id, state));
                    }
                }
                CRANE_EVENT_FONT_FACE => {
                    if let Ok(ff) = WireReader::new(&ev.payload).read_font_face() {
                        font_face_events.push((tab_id, ff));
                    }
                }
                _ => {}
            }
        }

        if !is_offline && !had_reset.is_empty() {
            let cache_entry = match dyn_outcome.as_ref() {
                Some(DynamicRouteOutcome::Ok { url, preprocessed_vml }) => {
                    Some((url.clone(), preprocessed_vml.clone()))
                }
                _ => navigated_url
                    .and_then(|u| self.static_route_vml.get(u).map(|v| (u.to_owned(), v.clone()))),
            };
            if let Some((url, vml)) = cache_entry {
                self.cached_routes.insert(url.clone());
                unsafe {
                    let _ = ffi::crane_mock_host_register_route(
                        self.handle.0,
                        CraneBytes::from_str(&url),
                        CraneBytes::from_str(&vml),
                        true,
                    );
                }
            }
        }

        for tab_id in commit_order {
            if let Some(commit) = pending_commits.remove(&tab_id) {
                if had_reset.contains(&tab_id)
                    && self.tabs.get_mut(&tab_id).and_then(|t| t.active_lifecycle.take()).is_some()
                {
                    self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
                        tab_id,
                        active: None,
                    });
                }
                self.broadcast_commit(commit);
            }
        }

        for nav in nav_events {
            let tab_id = FyreTabId(nav.tab_id);
            self.refresh_tab_history(tab_id);
            // Per SPEC.md §9.4: If a route loaded successfully from PWA cache while offline,
            // ConnectionState remains `Connected` so the offline page stays active!
            let conn_state = FyreConnectionState::Connected;
            let (entry_index, can_go_back, can_go_forward) =
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    tab.connection_state = conn_state.clone();
                    (tab.history_index.unwrap_or(0), tab.can_go_back(), tab.can_go_forward())
                } else {
                    (usize::try_from(nav.entry_index).unwrap_or(0), false, false)
                };
            self.broadcast_event(FyreHostEvent::ConnectionChanged { tab_id, state: conn_state });
            self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Committed {
                tab_id,
                url: nav.url,
                title: nav.title,
                entry_index,
                entry_key: nav.entry_key,
                can_go_back,
                can_go_forward,
                presentation_hint: nav.presentation_hint,
                navigation_kind: nav.kind,
            }));
        }

        for req in dialog_requests {
            self.next_dialog_id = self.next_dialog_id.max(req.id.saturating_add(1));
            self.pending_dialogs.insert(req.id, req.clone());
            self.broadcast_event(FyreHostEvent::DialogRequested(req));
        }

        for msg in console_events {
            let diag = msg.to_diagnostic();
            self.broadcast_event(FyreHostEvent::Console(msg));
            self.broadcast_event(FyreHostEvent::Diagnostic { tab_id: None, diagnostic: diag });
        }

        for (tab_id, font_face) in font_face_events {
            self.broadcast_event(FyreHostEvent::FontFace { tab_id, font_face });
        }

        for (tab_id, state) in conn_changes {
            if let Some(tab) = self.tabs.get_mut(&tab_id) {
                tab.connection_state = state.clone();
            }
            self.broadcast_event(FyreHostEvent::ConnectionChanged { tab_id, state });
        }

        for fail in nav_failures {
            let tab_id = FyreTabId(fail.tab_id);
            let (status_code, message, template_kind, conn_state, failed_offline) = if fail.is_offline {
                let state = FyreConnectionState::Disconnected { reason: Some(fail.message.clone()) };
                (None, fail.message, FyreLifecycleTemplateKind::Disconnected, state, true)
            } else if let Some(DynamicRouteOutcome::Error { status_code, message }) =
                dyn_outcome.as_ref()
            {
                let kind = if *status_code == 404 {
                    FyreLifecycleTemplateKind::NotFound
                } else {
                    FyreLifecycleTemplateKind::Error
                };
                let state = FyreConnectionState::Error {
                    status_code: Some(*status_code),
                    message: message.clone(),
                    failed_url: Some(fail.url.clone()),
                };
                (Some(*status_code), message.clone(), kind, state, false)
            } else {
                let code = fail.status_code.and_then(|c| u16::try_from(c).ok()).or_else(|| {
                    (fail.message.contains("No VML route registered")
                        || fail.message.contains("No route registered"))
                        .then_some(404)
                });
                let kind = if code == Some(404) {
                    FyreLifecycleTemplateKind::NotFound
                } else {
                    FyreLifecycleTemplateKind::Error
                };
                let state = FyreConnectionState::Error {
                    status_code: code,
                    message: fail.message.clone(),
                    failed_url: Some(fail.url.clone()),
                };
                (code, fail.message, kind, state, false)
            };
            self.handle_navigation_failure(
                tab_id,
                &fail.url,
                status_code,
                message,
                failed_offline,
                conn_state,
                template_kind,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_navigation_failure(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        status_code: Option<u16>,
        message: String,
        is_offline: bool,
        connection_state: FyreConnectionState,
        template_kind: FyreLifecycleTemplateKind,
    ) {
        let resolved_tpl =
            self.lifecycle_store.resolve(template_kind).map(|(tpl, tier)| (tpl.clone(), tier));
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.connection_state = connection_state.clone();
            tab.active_lifecycle.clone_from(&resolved_tpl);
        }
        self.broadcast_event(FyreHostEvent::ConnectionChanged {
            tab_id,
            state: connection_state,
        });
        self.broadcast_event(FyreHostEvent::LifecycleTemplateChanged {
            tab_id,
            active: resolved_tpl,
        });
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Failed {
            tab_id,
            url: url.to_owned(),
            status_code,
            message,
            is_offline,
        }));
    }

    fn broadcast_commit(&mut self, commit: RenderCommit) {
        self.commit_subscribers.retain(|tx| tx.send(commit.clone()).is_ok());
        self.broadcast_event(FyreHostEvent::Commit(commit));
    }

    fn broadcast_event(&mut self, event: FyreHostEvent) {
        self.event_subscribers.retain(|tx| tx.send(event.clone()).is_ok());
    }
}

impl FyreHost for LocalVmlMockHost {
    fn start(&mut self) {
        unsafe {
            let _ = ffi::crane_mock_host_start(self.handle.0);
        }
    }

    fn shutdown(&mut self) {
        unsafe {
            ffi::crane_mock_host_shutdown(self.handle.0);
        }
    }

    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        let mut raw_tab_id = 0u64;
        let status = unsafe {
            ffi::crane_mock_host_create_tab(self.handle.0, CraneBytes::empty(), &mut raw_tab_id)
        };
        assert_eq!(status, CRANE_MOCK_OK, "crane_mock_host_create_tab failed");
        let tab_id = FyreTabId(raw_tab_id);
        self.tabs.insert(tab_id, TabMeta::new());
        if let Some(url) = initial_url {
            self.navigate(tab_id, url);
        }
        tab_id
    }

    fn close_tab(&mut self, tab_id: FyreTabId) {
        unsafe { ffi::crane_mock_host_close_tab(self.handle.0, tab_id.0) };
        let _ = self.event_sink.drain();
        self.tabs.remove(&tab_id);
        self.pending_dialogs.retain(|_, req| req.tab_id != tab_id);
    }

    fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        if !self.tabs.contains_key(&tab_id) {
            return;
        }
        if let Some(tab) = self.tabs.get_mut(&tab_id) {
            tab.last_requested_url = Some(url.to_owned());
            tab.connection_state = FyreConnectionState::Connecting;
        }
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
            tab_id,
            url: url.to_owned(),
        }));
        self.broadcast_event(FyreHostEvent::ConnectionChanged {
            tab_id,
            state: FyreConnectionState::Connecting,
        });

        let offline = self.is_simulated_offline();
        if offline && !self.cached_routes.contains(url) {
            self.emit_simulated_failure(
                tab_id,
                url,
                None,
                "The Internet connection appears to be offline.".to_owned(),
                true,
            );
            return;
        }
        if !offline
            && let Some(status) =
                self.simulated_route_status.get(url).copied().or(self.global_simulated_status)
        {
            let msg = match status {
                404 => format!("Simulated HTTP 404 Not Found for '{url}'."),
                503 => format!("Simulated HTTP 503 Service Unavailable for '{url}'."),
                other => format!("Simulated HTTP {other} error for '{url}'."),
            };
            self.emit_simulated_failure(tab_id, url, Some(status), msg, false);
            return;
        }
        unsafe { ffi::crane_mock_host_navigate(self.handle.0, tab_id.0, CraneBytes::from_str(url)) };
        self.drain_and_dispatch_zig_events(Some(url));
    }

    fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        if !self.can_go_back(tab_id) {
            return false;
        }
        let target_url = self.tabs.get(&tab_id).and_then(|t| {
            t.history_index.and_then(|i| i.checked_sub(1)).and_then(|p| t.history.get(p).cloned())
        });
        if let Some(ref url) = target_url {
            self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
                tab_id,
                url: url.clone(),
            }));
        }
        unsafe { ffi::crane_mock_host_go_history(self.handle.0, tab_id.0, -1) };
        self.drain_and_dispatch_zig_events(target_url.as_deref());
        true
    }

    fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        if !self.can_go_forward(tab_id) {
            return false;
        }
        let target_url = self
            .tabs
            .get(&tab_id)
            .and_then(|t| t.history_index.and_then(|i| t.history.get(i + 1).cloned()));
        if let Some(ref url) = target_url {
            self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
                tab_id,
                url: url.clone(),
            }));
        }
        unsafe { ffi::crane_mock_host_go_history(self.handle.0, tab_id.0, 1) };
        self.drain_and_dispatch_zig_events(target_url.as_deref());
        true
    }

    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        let clamped = delta.clamp(-1024, 1024);
        if clamped == 0 {
            return false;
        }
        let target = self.tabs.get(&tab_id).and_then(|t| {
            let cur = isize::try_from(t.history_index?).ok()?;
            let next = usize::try_from(cur.checked_add(clamped)?).ok()?;
            t.history.get(next).cloned()
        });
        let Some(target_url) = target else {
            return false;
        };
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
            tab_id,
            url: target_url.clone(),
        }));
        unsafe { ffi::crane_mock_host_go_history(self.handle.0, tab_id.0, clamped as i64) };
        self.drain_and_dispatch_zig_events(Some(&target_url));
        true
    }

    fn reload(&mut self, tab_id: FyreTabId) {
        let Some(url) = self.current_url(tab_id).map(str::to_owned) else {
            return;
        };
        let offline = self.is_simulated_offline();
        if offline && !self.cached_routes.contains(&url) {
            self.emit_simulated_failure(
                tab_id,
                &url,
                None,
                "The Internet connection appears to be offline.".to_owned(),
                true,
            );
            return;
        }
        if !offline
            && let Some(status) =
                self.simulated_route_status.get(&url).copied().or(self.global_simulated_status)
        {
            self.emit_simulated_failure(
                tab_id,
                &url,
                Some(status),
                format!("Simulated HTTP {status} error for '{url}'."),
                false,
            );
            return;
        }
        unsafe { ffi::crane_mock_host_reload(self.handle.0, tab_id.0) };
        self.drain_and_dispatch_zig_events(Some(&url));
    }

    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        let idx = self.tabs.get(&tab_id).and_then(|t| t.history_index).unwrap_or(0);
        if idx == 0 {
            return false;
        }
        let delta = -isize::try_from(idx).unwrap_or(isize::MAX);
        self.go_history(tab_id, delta)
    }

    fn request_resync(&mut self, tab_id: FyreTabId) {
        unsafe { ffi::crane_mock_host_request_resync(self.handle.0, tab_id.0) };
        self.drain_and_dispatch_zig_events(None);
    }

    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        if !self.tabs.contains_key(&tab_id) {
            return;
        }
        let wire_ev = match &event {
            FyreInputEvent::Activate { node_id } => WireInputEvent::Activate(node_id.0),
            FyreInputEvent::EditControl { node_id, state } => WireInputEvent::EditControl {
                node_id: node_id.0,
                state: WireControlState::from_fyre(Some(state)),
            },
            FyreInputEvent::Key { node_id, key, code, is_down, modifiers } => WireInputEvent::Key {
                node_id: node_id.map(|id| id.0),
                key: key.clone(),
                code: code.clone(),
                is_down: *is_down,
                modifiers: *modifiers,
            },
            FyreInputEvent::Ime { node_id, phase, text } => {
                WireInputEvent::Ime { node_id: node_id.0, phase: *phase as u8, text: text.clone() }
            }
            FyreInputEvent::Focus { node_id } => WireInputEvent::Focus(node_id.map(|id| id.0)),
            FyreInputEvent::Hover { node_id, is_hovering } => {
                WireInputEvent::Hover { node_id: node_id.0, is_hovering: *is_hovering }
            }
            FyreInputEvent::CustomEvent { node_id, name, detail_json } => {
                if let Some(json) = detail_json
                    && let Err(diag) = validate_custom_event_json(*node_id, name, json)
                {
                    self.broadcast_event(FyreHostEvent::Diagnostic {
                        tab_id: Some(tab_id),
                        diagnostic: diag,
                    });
                    return;
                }
                WireInputEvent::CustomEvent {
                    node_id: node_id.0,
                    name: name.clone(),
                    detail_json: detail_json.clone(),
                }
            }
            FyreInputEvent::AttributeMutation {
                node_id,
                name,
                value,
                event_name,
                detail_json,
            } => {
                if let Some(json) = detail_json
                    && let Err(diag) = validate_custom_event_json(*node_id, event_name, json)
                {
                    self.broadcast_event(FyreHostEvent::Diagnostic {
                        tab_id: Some(tab_id),
                        diagnostic: diag,
                    });
                    return;
                }
                WireInputEvent::AttributeMutation {
                    node_id: node_id.0,
                    name: name.clone(),
                    value: value.clone(),
                    event_name: event_name.clone(),
                    detail_json: detail_json.clone(),
                }
            }
        };

        let mut w = WireWriter::new();
        w.write_input_event(&wire_ev);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_dispatch_input(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);

        let mut callbacks = std::mem::take(&mut self.input_callbacks);
        for cb in &mut callbacks {
            cb(self, tab_id, &event);
        }
        callbacks.append(&mut self.input_callbacks);
        self.input_callbacks = callbacks;
    }

    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        if self.pending_dialogs.remove(&request_id).is_none() {
            return false;
        }
        let wire_resp = match &response {
            FyreDialogResponse::Accepted(text) => {
                WireDialogResponse { accepted: true, text: text.clone() }
            }
            FyreDialogResponse::Dismissed => WireDialogResponse { accepted: false, text: None },
        };
        let mut w = WireWriter::new();
        w.write_dialog_response(&wire_resp);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_respond_dialog(
                self.handle.0,
                request_id,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.drain_and_dispatch_zig_events(None);

        let mut callbacks = std::mem::take(&mut self.dialog_callbacks);
        for cb in &mut callbacks {
            cb(self, request_id, &response);
        }
        callbacks.append(&mut self.dialog_callbacks);
        self.dialog_callbacks = callbacks;
        true
    }

    fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        self.profile = profile.clone();
        self.push_profile_to_zig(&profile);
        let prefs = prefs_from_profile(&profile);
        let mut pw = WireWriter::new();
        pw.write_user_preferences(&prefs);
        let pbytes = pw.into_bytes();
        unsafe {
            ffi::crane_mock_host_set_preferences(self.handle.0, CraneBytes::from_slice(&pbytes));
        }
        let vp = FyreViewportMetrics {
            width: f64::from(profile.width),
            height: f64::from(profile.height),
            scale_factor: profile.scale,
            refresh_rate_hz: f64::from(profile.refresh_rate),
        };
        for &tid in self.tabs.keys() {
            unsafe { ffi::crane_mock_host_set_viewport(self.handle.0, tid.0, vp.to_ffi()) };
        }
        self.drain_and_dispatch_zig_events(None);
    }

    fn client_profile(&self) -> &FyreClientProfile {
        &self.profile
    }

    fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities) {
        self.capabilities = capabilities.clone();
        self.push_capabilities_to_zig(&capabilities);
        self.drain_and_dispatch_zig_events(None);
    }

    fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        self.profile.color_scheme = prefs.color_scheme;
        self.profile.reduced_motion = prefs.reduced_motion;
        self.profile.contrast = if prefs.high_contrast {
            FyreContrast::Increased
        } else {
            FyreContrast::Standard
        };
        let mut w = WireWriter::new();
        w.write_user_preferences(&prefs);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_set_preferences(self.handle.0, CraneBytes::from_slice(&bytes));
        }
        self.push_profile_to_zig(&self.profile);
        self.drain_and_dispatch_zig_events(None);
    }

    fn notify_layout_updated(&mut self, tab_id: FyreTabId) {
        unsafe { ffi::crane_mock_host_notify_layout_updated(self.handle.0, tab_id.0) };
    }

    fn notify_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        unsafe { ffi::crane_mock_host_notify_memory_pressure(self.handle.0, level as u8) };
    }

    fn flush_storage(&mut self) {
        unsafe { ffi::crane_mock_host_flush_storage(self.handle.0) };
        self.lifecycle_store.flush_to_disk();
    }

    fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        let mut w = WireWriter::new();
        w.write_reachability(&state);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_set_network_reachability(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            );
        }
    }

    fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        unsafe { ffi::crane_mock_host_set_viewport(self.handle.0, tab_id.0, metrics.to_ffi()) };
        self.drain_and_dispatch_zig_events(None);
    }

    fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        let mut w = WireWriter::new();
        w.write_css_env(&env);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_set_css_env(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_slice(&bytes),
            );
        }
    }

    fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        unsafe { ffi::crane_mock_host_set_visibility(self.handle.0, tab_id.0, visible) };
    }

    fn register_capability_id(&mut self, capability_id: &str) {
        unsafe {
            ffi::crane_mock_host_register_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn unregister_capability_id(&mut self, capability_id: &str) {
        unsafe {
            ffi::crane_mock_host_unregister_capability_id(
                self.handle.0,
                CraneBytes::from_str(capability_id),
            );
        }
    }

    fn set_capability_hook(&mut self, hook: Option<CapabilityHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(CapabilityHookCtx { hook: h }));
            unsafe {
                ffi::crane_mock_host_set_capability_hook(
                    self.handle.0,
                    Some(zig_capability_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_capability_ctx),
                );
            }
        } else {
            unsafe {
                ffi::crane_mock_host_set_capability_hook(self.handle.0, None, ptr::null_mut(), None);
            }
        }
    }

    fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_invoke_capability(
                self.handle.0,
                CraneBytes::from_str(capability_id),
                CraneBytes::from_str(method),
                CraneBytes::from_str(payload_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_capability failed with status {status}"))
        }
    }

    fn set_native_function_hook(&mut self, hook: Option<NativeFunctionHookFn>) {
        if let Some(h) = hook {
            let ctx = Box::into_raw(Box::new(NativeFunctionHookCtx { hook: h }));
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    Some(zig_native_function_trampoline),
                    ctx.cast::<c_void>(),
                    Some(destroy_native_fn_ctx),
                );
            }
        } else {
            unsafe {
                ffi::crane_mock_host_set_native_function_hook(
                    self.handle.0,
                    None,
                    ptr::null_mut(),
                    None,
                );
            }
        }
    }

    fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_invoke_native_function(
                self.handle.0,
                tab_id.0,
                node_id.0,
                CraneBytes::from_str(fn_name),
                CraneBytes::from_str(arg_json),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status == CRANE_MOCK_OK {
            Ok(guard.to_string_lossy())
        } else {
            Err(format!("crane_mock_host_invoke_native_function failed with status {status}"))
        }
    }

    fn register_dialect_manifest(&mut self, manifest: &FyreDialectManifest) -> Result<(), i32> {
        let mut w = WireWriter::new();
        w.write_dialect_manifest(manifest);
        let bytes = w.into_bytes();
        let status = unsafe {
            ffi::crane_mock_host_register_dialect_manifest(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
            )
        };
        if status == CRANE_MOCK_OK { Ok(()) } else { Err(status) }
    }

    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DIALECT_MANIFEST, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_dialect_manifest().ok())
            .flatten()
    }

    fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String> {
        let mut w = WireWriter::new();
        w.write_devtools_options(options);
        let bytes = w.into_bytes();
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_start_devtools(
                self.handle.0,
                CraneBytes::from_slice(&bytes),
                &mut out,
            )
        };
        let guard = OwnedBytes::from_raw(out);
        if status != CRANE_MOCK_OK {
            return Err(format!("crane_mock_host_start_devtools failed with status {status}"));
        }
        WireReader::new(guard.as_slice())
            .read_devtools_info()
            .map_err(|e| format!("failed to decode DevToolsInfo wire payload: {e:?}"))
    }

    fn stop_devtools(&mut self) {
        unsafe { ffi::crane_mock_host_stop_devtools(self.handle.0) };
    }

    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo> {
        let mut out = CraneOwnedBytes::empty();
        let status = unsafe {
            ffi::crane_mock_host_query(self.handle.0, CRANE_QUERY_DEVTOOLS_INFO, 0, &mut out)
        };
        let guard = OwnedBytes::from_raw(out);
        (status == CRANE_MOCK_OK && !guard.as_slice().is_empty())
            .then(|| WireReader::new(guard.as_slice()).read_devtools_info().ok())
            .flatten()
    }

    fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        if !self.tabs.contains_key(&tab_id) {
            return false;
        }
        let preprocessed = preprocess_vml_for_zig(vml);
        self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Started {
            tab_id,
            url: url.to_owned(),
        }));
        let status = unsafe {
            ffi::crane_mock_host_load_vml_ex(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_str(url),
                CraneBytes::from_str(&preprocessed),
                hint as u8,
                ptr::null_mut(),
            )
        };
        self.drain_and_dispatch_zig_events(Some(url));
        status == CRANE_MOCK_OK
    }

    fn same_document_replace(&mut self, tab_id: FyreTabId, url: &str, vml: &str) -> bool {
        if !self.tabs.contains_key(&tab_id) {
            return false;
        }
        let preprocessed = preprocess_vml_for_zig(vml);
        let status = unsafe {
            ffi::crane_mock_host_load_vml_ex(
                self.handle.0,
                tab_id.0,
                CraneBytes::from_str(url),
                CraneBytes::from_str(&preprocessed),
                FyrePresentationHint::Replace as u8,
                ptr::null_mut(),
            )
        };
        let raw_events = self.event_sink.drain();
        let mut re_queued = VecDeque::new();
        let mut replaced_nav: Option<WireNavigationEvent> = None;
        for ev in raw_events {
            if ev.kind == CRANE_EVENT_NAVIGATION
                && let Ok(mut nav) = WireReader::new(&ev.payload).read_navigation_event()
            {
                nav.kind = FyreNavigationKind::SameDocumentReplace;
                nav.presentation_hint = FyrePresentationHint::Replace;
                replaced_nav = Some(nav);
            } else {
                re_queued.push_back(ev);
            }
        }
        if let Ok(mut q) = self.event_sink.events.lock() {
            q.extend(re_queued);
        }
        self.drain_and_dispatch_zig_events(Some(url));
        if let Some(nav) = replaced_nav {
            self.refresh_tab_history(tab_id);
            let (entry_index, can_go_back, can_go_forward) =
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    tab.connection_state = FyreConnectionState::Connected;
                    (tab.history_index.unwrap_or(0), tab.can_go_back(), tab.can_go_forward())
                } else {
                    (usize::try_from(nav.entry_index).unwrap_or(0), false, false)
                };
            self.broadcast_event(FyreHostEvent::Navigation(FyreNavigationEvent::Committed {
                tab_id,
                url: nav.url,
                title: nav.title,
                entry_index,
                entry_key: nav.entry_key,
                can_go_back,
                can_go_forward,
                presentation_hint: FyrePresentationHint::Replace,
                navigation_kind: FyreNavigationKind::SameDocumentReplace,
            }));
        }
        status == CRANE_MOCK_OK
    }

    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode> {
        let tab = self.tabs.get(&tab_id)?;
        if let Some(ref override_root) = tab.lifecycle_override_root {
            return Some(override_root.clone());
        }
        let wire_tree = self.query_tab_tree_raw(tab_id)?;
        let (mut root, _, _) = unwrap_zig_document_node(&wire_tree);
        ensure_inline_styles_populated(&mut root);
        overlay_resolved_styles_if_missing(&mut root, &tab.resolved_styles);
        Some(root)
    }

    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState> {
        self.tabs.get(&tab_id).map(|t| t.connection_state.clone())
    }

    fn pending_dialogs(&self) -> Vec<FyreDialogRequest> {
        self.pending_dialogs.values().cloned().collect()
    }

    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore {
        &self.lifecycle_store
    }

    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore> {
        Some(&mut self.lifecycle_store)
    }

    fn subscribe_commits(&mut self) -> Receiver<RenderCommit> {
        let (tx, rx) = mpsc::channel();
        self.commit_subscribers.push(tx);
        rx
    }

    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent> {
        let (tx, rx) = mpsc::channel();
        self.event_subscribers.push(tx);
        rx
    }
}

/// Programmatic mock host (`CRANE_HOST_MODE_PROGRAMMATIC`, mode 1) for deterministic unit testing
/// of raw `RenderCommit` batches, navigation events, dialogs, font faces, and sequence gaps.
pub struct ProgrammaticMockHost {
    inner: LocalVmlMockHost,
}

impl Default for ProgrammaticMockHost {
    fn default() -> Self {
        Self::new(FyreClientProfile::default())
    }
}

impl ProgrammaticMockHost {
    #[must_use]
    pub fn new(profile: FyreClientProfile) -> Self {
        Self { inner: LocalVmlMockHost::new_with_mode(profile, CRANE_HOST_MODE_PROGRAMMATIC) }
    }

    /// Emits a raw `RenderCommit` directly through `crane_mock_host_emit_commit`.
    pub fn emit_raw_commit(&mut self, commit: &RenderCommit) {
        let mut wire_ops = Vec::with_capacity(commit.ops.len());
        for op in &commit.ops {
            if let Some(wop) = render_op_to_wire(op) {
                wire_ops.push(wop);
            }
        }
        let wire_commit = WireRenderCommit {
            tab_id: commit.tab_id.0,
            sequence: commit.revision,
            timestamp_ns: commit.timestamp_ns,
            style_table: commit.style_table.clone(),
            ops: wire_ops,
        };
        let mut w = WireWriter::new();
        w.write_render_commit(&wire_commit);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_emit_commit(self.inner.handle.0, CraneBytes::from_slice(&bytes));
        }
        let _ = self.inner.event_sink.drain();
        self.inner.broadcast_commit(commit.clone());
    }

    /// Emits a raw `NavigationEvent` directly through `crane_mock_host_emit_navigation`.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_navigation(
        &mut self,
        tab_id: FyreTabId,
        kind: FyreNavigationKind,
        url: impl Into<String>,
        title: Option<String>,
        entry_index: i32,
        entry_key: impl Into<String>,
        presentation_hint: FyrePresentationHint,
    ) {
        let wire = WireNavigationEvent {
            tab_id: tab_id.0,
            kind,
            url: url.into(),
            title,
            entry_index,
            entry_key: entry_key.into(),
            presentation_hint,
        };
        let mut w = WireWriter::new();
        w.write_navigation_event(&wire);
        let bytes = w.into_bytes();
        unsafe {
            ffi::crane_mock_host_emit_navigation(
                self.inner.handle.0,
                CraneBytes::from_slice(&bytes),
            );
        }
        self.inner.drain_and_dispatch_zig_events(Some(&wire.url));
    }

    pub fn emit_dialog(&mut self, tab_id: FyreTabId, kind: FyreDialogKind) -> FyreDialogRequest {
        self.inner.request_dialog(tab_id, kind)
    }

    pub fn emit_console(&mut self, level: FyreConsoleLevel, message: &str) {
        self.inner.emit_console(level, message);
    }

    pub fn emit_font_face(&mut self, font_face: &FyreFontFacePayload) {
        self.inner.emit_font_face(font_face);
    }

    pub fn simulate_connection_state(&mut self, tab_id: FyreTabId, state: FyreConnectionState) {
        self.inner.simulate_connection_state(tab_id, state);
    }

    pub fn emit_ops(&mut self, tab_id: FyreTabId, ops: Vec<RenderOp>) -> Option<RenderCommit> {
        self.inner.emit_ops(tab_id, ops)
    }

    pub fn emit_ops_with_sequence(
        &mut self,
        tab_id: FyreTabId,
        ops: Vec<RenderOp>,
        explicit_sequence: u64,
    ) -> Option<RenderCommit> {
        self.inner.emit_ops_with_sequence(tab_id, ops, explicit_sequence)
    }
}

impl FyreHost for ProgrammaticMockHost {
    fn start(&mut self) {
        self.inner.start();
    }
    fn shutdown(&mut self) {
        self.inner.shutdown();
    }
    fn create_tab(&mut self, initial_url: Option<&str>) -> FyreTabId {
        self.inner.create_tab(initial_url)
    }
    fn close_tab(&mut self, tab_id: FyreTabId) {
        self.inner.close_tab(tab_id);
    }
    fn navigate(&mut self, tab_id: FyreTabId, url: &str) {
        self.inner.navigate(tab_id, url);
    }
    fn go_back(&mut self, tab_id: FyreTabId) -> bool {
        self.inner.go_back(tab_id)
    }
    fn go_forward(&mut self, tab_id: FyreTabId) -> bool {
        self.inner.go_forward(tab_id)
    }
    fn go_history(&mut self, tab_id: FyreTabId, delta: isize) -> bool {
        self.inner.go_history(tab_id, delta)
    }
    fn reload(&mut self, tab_id: FyreTabId) {
        self.inner.reload(tab_id);
    }
    fn pop_to_root(&mut self, tab_id: FyreTabId) -> bool {
        self.inner.pop_to_root(tab_id)
    }
    fn request_resync(&mut self, tab_id: FyreTabId) {
        self.inner.request_resync(tab_id);
    }
    fn dispatch_input(&mut self, tab_id: FyreTabId, event: FyreInputEvent) {
        self.inner.dispatch_input(tab_id, event);
    }
    fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) -> bool {
        self.inner.respond_dialog(request_id, response)
    }
    fn sync_client_profile(&mut self, profile: FyreClientProfile) {
        self.inner.sync_client_profile(profile);
    }
    fn client_profile(&self) -> &FyreClientProfile {
        self.inner.client_profile()
    }
    fn set_dialect_capabilities(&mut self, capabilities: FyreDialectCapabilities) {
        self.inner.set_dialect_capabilities(capabilities);
    }
    fn set_preferences(&mut self, prefs: FyreUserPreferences) {
        self.inner.set_preferences(prefs);
    }
    fn notify_layout_updated(&mut self, tab_id: FyreTabId) {
        self.inner.notify_layout_updated(tab_id);
    }
    fn notify_memory_pressure(&mut self, level: FyreMemoryPressureLevel) {
        self.inner.notify_memory_pressure(level);
    }
    fn flush_storage(&mut self) {
        self.inner.flush_storage();
    }
    fn set_network_reachability(&mut self, state: FyreReachabilityState) {
        self.inner.set_network_reachability(state);
    }
    fn set_viewport(&mut self, tab_id: FyreTabId, metrics: FyreViewportMetrics) {
        self.inner.set_viewport(tab_id, metrics);
    }
    fn set_css_env(&mut self, tab_id: FyreTabId, env: FyreCssEnv) {
        self.inner.set_css_env(tab_id, env);
    }
    fn set_visibility(&mut self, tab_id: FyreTabId, visible: bool) {
        self.inner.set_visibility(tab_id, visible);
    }
    fn register_capability_id(&mut self, capability_id: &str) {
        self.inner.register_capability_id(capability_id);
    }
    fn unregister_capability_id(&mut self, capability_id: &str) {
        self.inner.unregister_capability_id(capability_id);
    }
    fn set_capability_hook(&mut self, hook: Option<CapabilityHookFn>) {
        self.inner.set_capability_hook(hook);
    }
    fn invoke_capability(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        self.inner.invoke_capability(capability_id, method, payload_json)
    }
    fn set_native_function_hook(&mut self, hook: Option<NativeFunctionHookFn>) {
        self.inner.set_native_function_hook(hook);
    }
    fn invoke_native_function(
        &self,
        tab_id: FyreTabId,
        node_id: FyreNodeId,
        fn_name: &str,
        arg_json: &str,
    ) -> Result<String, String> {
        self.inner.invoke_native_function(tab_id, node_id, fn_name, arg_json)
    }
    fn register_dialect_manifest(&mut self, manifest: &FyreDialectManifest) -> Result<(), i32> {
        self.inner.register_dialect_manifest(manifest)
    }
    fn query_dialect_manifest(&self) -> Option<FyreDialectManifest> {
        self.inner.query_dialect_manifest()
    }
    fn start_devtools(&mut self, options: &FyreDevToolsOptions) -> Result<FyreDevToolsInfo, String> {
        self.inner.start_devtools(options)
    }
    fn stop_devtools(&mut self) {
        self.inner.stop_devtools();
    }
    fn query_devtools_info(&self) -> Option<FyreDevToolsInfo> {
        self.inner.query_devtools_info()
    }
    fn load_vml_with_hint(
        &mut self,
        tab_id: FyreTabId,
        url: &str,
        vml: &str,
        hint: FyrePresentationHint,
    ) -> bool {
        self.inner.load_vml_with_hint(tab_id, url, vml, hint)
    }
    fn node_snapshot(&self, tab_id: FyreTabId) -> Option<FyreSubtreeNode> {
        self.inner.node_snapshot(tab_id)
    }
    fn connection_state(&self, tab_id: FyreTabId) -> Option<FyreConnectionState> {
        self.inner.connection_state(tab_id)
    }
    fn pending_dialogs(&self) -> Vec<FyreDialogRequest> {
        self.inner.pending_dialogs()
    }
    fn lifecycle_templates(&self) -> &FyreLifecycleTemplateStore {
        self.inner.lifecycle_templates()
    }
    fn lifecycle_templates_mut(&mut self) -> Option<&mut FyreLifecycleTemplateStore> {
        self.inner.lifecycle_templates_mut()
    }
    fn subscribe_commits(&mut self) -> Receiver<RenderCommit> {
        self.inner.subscribe_commits()
    }
    fn subscribe_events(&mut self) -> Receiver<FyreHostEvent> {
        self.inner.subscribe_events()
    }
}

// ============================================================================
// Wire / VML Bridge Helpers
// ============================================================================

const fn next_revision(cur: u64) -> u64 {
    if cur == u64::MAX { 1 } else { cur + 1 }
}

fn render_op_to_wire(op: &RenderOp) -> Option<WireRenderOp> {
    Some(match op {
        RenderOp::ReplaceRoot { root } => WireRenderOp::ResetDocument(WireSubtreeNode::from_fyre(root)),
        RenderOp::InsertSubtree { parent_id, previous_sibling_id, node } => {
            WireRenderOp::InsertSubtree {
                parent_id: parent_id.0,
                previous_sibling_id: previous_sibling_id.map(|id| id.0),
                node: WireSubtreeNode::from_fyre(node),
            }
        }
        RenderOp::RemoveNode { node_id } => WireRenderOp::RemoveNode(node_id.0),
        RenderOp::SetAttribute { node_id, name, value } => WireRenderOp::SetAttribute {
            node_id: node_id.0,
            name: name.clone(),
            value: value.clone(),
        },
        RenderOp::RemoveAttribute { node_id, name } => {
            WireRenderOp::RemoveAttribute { node_id: node_id.0, name: name.clone() }
        }
        RenderOp::SetText { node_id, text } => {
            WireRenderOp::SetText { node_id: node_id.0, text: text.clone() }
        }
        RenderOp::SetControlState { node_id, state } => WireRenderOp::SetControlState {
            node_id: node_id.0,
            state: WireControlState::from_fyre(Some(state)),
        },
        RenderOp::SetFocus { node_id } => WireRenderOp::SetFocus(node_id.map(|id| id.0)),
        RenderOp::SetInteractionStates { node_id, states } => WireRenderOp::SetInteractionStates {
            node_id: node_id.0,
            states: fyre_states_to_zig_bits(*states),
        },
        RenderOp::ScrollTo { node_id, x, y, animated } => {
            WireRenderOp::ScrollTo { node_id: node_id.0, x: *x, y: *y, animated: *animated }
        }
        RenderOp::ScrollIntoView { node_id, anchor, animated } => WireRenderOp::ScrollIntoView {
            node_id: node_id.0,
            anchor: *anchor as u8,
            animated: *animated,
        },
        RenderOp::SetResolvedStyles { node_id, statements } => WireRenderOp::SetResolvedStyles {
            node_id: node_id.0,
            statements: statements.clone(),
        },
        RenderOp::SetInternedStyles { node_id, style_indices } => WireRenderOp::SetInternedStyles {
            node_id: node_id.0,
            indices: style_indices.iter().filter_map(|&i| u32::try_from(i).ok()).collect(),
        },
        RenderOp::ClearStyles { node_id } => {
            WireRenderOp::SetResolvedStyles { node_id: node_id.0, statements: None }
        }
        RenderOp::CreateNode { .. } | RenderOp::InsertChild { .. } => return None,
    })
}

fn preprocess_vml_for_zig(vml: &str) -> String {
    let mut out = String::with_capacity(vml.len() + 64);
    let bytes = vml.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'<' {
            if vml[i..].starts_with("<!--")
                && let Some(end) = vml[i + 4..].find("-->")
            {
                let next = i + 4 + end + 3;
                out.push_str(&vml[i..next]);
                i = next;
                continue;
            }
            if vml[i..].starts_with("<![CDATA[")
                && let Some(end) = vml[i + 9..].find("]]>")
            {
                let next = i + 9 + end + 3;
                out.push_str(&vml[i..next]);
                i = next;
                continue;
            }
            if bytes.get(i..i + 5).is_some_and(|s| s.eq_ignore_ascii_case(b"<link"))
                && bytes.get(i + 5).is_some_and(u8::is_ascii_whitespace)
                && let Some(tag_end) = find_tag_close(bytes, i)
            {
                let tag_src = &vml[i..=tag_end];
                out.push_str(try_rewrite_link_with_media(tag_src).as_deref().unwrap_or(tag_src));
                i = tag_end + 1;
                continue;
            }
            if bytes.get(i..i + 6).is_some_and(|s| s.eq_ignore_ascii_case(b"<style"))
                && bytes
                    .get(i + 6)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
                && let Some(open_end) = find_tag_close(bytes, i)
            {
                let open_tag = &vml[i..=open_end];
                if !open_tag.ends_with("/>")
                    && let Some(close_rel) =
                        vml[open_end + 1..].to_ascii_lowercase().find("</style>")
                {
                    let css_end = open_end + 1 + close_rel;
                    let norm_css = normalize_gpui_vss(&vml[open_end + 1..css_end]);
                    let final_css = match extract_xml_attr(open_tag, "media")
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                    {
                        Some(m) => format!("@media {m} {{\n{norm_css}\n}}"),
                        None => norm_css,
                    };
                    out.push_str(open_tag);
                    out.push_str(&final_css);
                    i = css_end;
                    continue;
                }
            }
        }
        let ch_len = vml[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&vml[i..i + ch_len]);
        i += ch_len;
    }
    out
}

fn try_rewrite_link_with_media(tag_src: &str) -> Option<String> {
    let media = extract_xml_attr(tag_src, "media")?;
    let media = media.trim();
    if media.is_empty()
        || !extract_xml_attr(tag_src, "rel")?
            .split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
    {
        return None;
    }
    let href = extract_xml_attr(tag_src, "href")?;
    let ct = extract_xml_attr(tag_src, "type").unwrap_or_else(|| VSS_MEDIA_TYPE.to_owned());
    Some(format!("<style type=\"{ct}\">@import url(\"{href}\") {media};</style>"))
}

fn find_tag_close(bytes: &[u8], start: usize) -> Option<usize> {
    let (mut i, mut quote) = (start, None);
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn extract_xml_attr(tag: &str, attr_name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut i = 1usize;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'=') {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if let Some(&q @ (b'"' | b'\'')) = bytes.get(i) {
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                let val = &tag[val_start..i];
                if i < bytes.len() {
                    i += 1;
                }
                if name.eq_ignore_ascii_case(attr_name) {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

fn unwrap_zig_document_node(
    wire_root: &WireSubtreeNode,
) -> (FyreSubtreeNode, VmlHeadMetadata, Vec<FyreDiagnostic>) {
    let (mut head, mut diagnostics, mut synthetic_id) =
        (VmlHeadMetadata::default(), Vec::new(), 1_000_000u64);
    let top_elem = if wire_root.kind == WireNodeKind::Document {
        wire_root.children.iter().find(|c| c.kind == WireNodeKind::Element)
    } else {
        Some(wire_root)
    };
    let Some(elem) = top_elem else {
        return (wire_root.to_fyre(), head, diagnostics);
    };
    if elem.tag_name == "vml" || elem.tag_name == "html" {
        let (mut body_node, mut fallback) = (None, Vec::new());
        for child in &elem.children {
            if child.kind != WireNodeKind::Element {
                continue;
            }
            if child.tag_name == "head" {
                extract_head_metadata(
                    &child.to_fyre(),
                    &mut head,
                    &mut diagnostics,
                    &mut synthetic_id,
                );
            } else if child.tag_name == "body" {
                body_node = Some(child.to_fyre());
            } else {
                fallback.push(child.to_fyre());
            }
        }
        let root = body_node.unwrap_or_else(|| {
            if fallback.len() == 1 {
                fallback.pop().expect("len == 1")
            } else {
                FyreSubtreeNode::fragment(FyreNodeId(elem.id), fallback)
            }
        });
        (root, head, diagnostics)
    } else {
        (elem.to_fyre(), head, diagnostics)
    }
}

fn append_head_dialect_diagnostics(
    head: &VmlHeadMetadata,
    active_dialect: &str,
    diagnostics: &mut Vec<FyreDiagnostic>,
) {
    for link in &head.stylesheet_links {
        if !LocalVssEngine::is_content_type_compatible(link.content_type.as_deref(), active_dialect)
        {
            diagnostics.push(FyreDiagnostic::info(
                "vss.dialect-mismatch",
                format!(
                    "Skipping stylesheet '{}' with foreign dialect Content-Type '{}'.",
                    link.href,
                    link.content_type.as_deref().unwrap_or("")
                ),
            ));
        }
    }
    for style in &head.inline_styles {
        if !LocalVssEngine::is_content_type_compatible(
            style.content_type.as_deref(),
            active_dialect,
        ) {
            diagnostics.push(FyreDiagnostic::info(
                "vss.dialect-mismatch",
                format!(
                    "Skipping inline <style> with foreign dialect Content-Type '{}'.",
                    style.content_type.as_deref().unwrap_or("")
                ),
            ));
        }
    }
}

fn ensure_inline_styles_populated(root: &mut FyreSubtreeNode) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind == FyreNodeKind::Element
            && node.resolved_styles.is_empty()
            && let Some(ref raw) = node.inline_style
        {
            let mut stmts = Vec::new();
            for st in LocalVssParser::parse_inline_style(raw).statements {
                match st {
                    VssRuleStatement::Reset => stmts.clear(),
                    VssRuleStatement::Modifier(m) => stmts.push(m),
                }
            }
            node.resolved_styles = stmts;
        }
        for child in &mut node.children {
            stack.push(child);
        }
    }
}

fn overlay_resolved_styles_if_missing(
    root: &mut FyreSubtreeNode,
    resolved: &BTreeMap<FyreNodeId, Vec<String>>,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.resolved_styles.is_empty()
            && let Some(stmts) = resolved.get(&node.id)
            && !stmts.is_empty()
        {
            node.resolved_styles.clone_from(stmts);
        }
        for child in &mut node.children {
            stack.push(child);
        }
    }
}

fn build_interned_styles_from_tree(
    root: &FyreSubtreeNode,
) -> (Vec<String>, Vec<RenderOp>, BTreeMap<FyreNodeId, Vec<String>>) {
    let (mut style_table, mut intern_map, mut ops, mut resolved_map) =
        (Vec::new(), HashMap::new(), Vec::new(), BTreeMap::new());
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind == FyreNodeKind::Element {
            resolved_map.insert(node.id, node.resolved_styles.clone());
            if !node.resolved_styles.is_empty() {
                let style_indices = node
                    .resolved_styles
                    .iter()
                    .map(|s| intern_style(&mut style_table, &mut intern_map, s))
                    .collect();
                ops.push(RenderOp::SetInternedStyles { node_id: node.id, style_indices });
            }
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    (style_table, ops, resolved_map)
}

fn intern_style(
    style_table: &mut Vec<String>,
    intern_map: &mut HashMap<String, usize>,
    stmt: &str,
) -> usize {
    if let Some(&idx) = intern_map.get(stmt) {
        idx
    } else {
        let idx = style_table.len();
        style_table.push(stmt.to_owned());
        intern_map.insert(stmt.to_owned(), idx);
        idx
    }
}

fn merge_wire_commit_ops(
    wire_commit: &WireRenderCommit,
    include_dom_ops: bool,
    style_table: &mut Vec<String>,
    out_ops: &mut Vec<RenderOp>,
    mut tab: Option<&mut TabMeta>,
) {
    let mut intern_map: HashMap<String, usize> =
        style_table.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();

    for op in &wire_commit.ops {
        match op {
            WireRenderOp::SetInternedStyles { node_id, indices } => {
                let nid = FyreNodeId(*node_id);
                let stmts: Vec<String> = indices
                    .iter()
                    .filter_map(|&idx| wire_commit.style_table.get(idx as usize).cloned())
                    .collect();
                push_resolved_style_op(
                    nid,
                    stmts,
                    style_table,
                    &mut intern_map,
                    out_ops,
                    tab.as_deref_mut(),
                );
            }
            WireRenderOp::SetResolvedStyles { node_id, statements } => {
                let nid = FyreNodeId(*node_id);
                push_resolved_style_op(
                    nid,
                    statements.clone().unwrap_or_default(),
                    style_table,
                    &mut intern_map,
                    out_ops,
                    tab.as_deref_mut(),
                );
            }
            WireRenderOp::InsertSubtree { parent_id, previous_sibling_id, node }
                if include_dom_ops =>
            {
                out_ops.push(RenderOp::InsertSubtree {
                    parent_id: FyreNodeId(*parent_id),
                    previous_sibling_id: previous_sibling_id.map(FyreNodeId),
                    node: node.to_fyre(),
                });
            }
            WireRenderOp::SetControlState { node_id, state } if include_dom_ops => {
                let nid = FyreNodeId(*node_id);
                if let Some(fyre_state) = state.to_fyre() {
                    out_ops.push(RenderOp::SetControlState { node_id: nid, state: fyre_state });
                }
                let attr = match state {
                    WireControlState::Text { value, .. } => Some(("value", value.clone())),
                    WireControlState::Checked(c) => {
                        Some(("checked", if *c { "true" } else { "false" }.to_owned()))
                    }
                    WireControlState::Numeric { value, .. } => Some(("value", value.to_string())),
                    WireControlState::Selection(items) => {
                        Some(("selected", items.first().cloned().unwrap_or_default()))
                    }
                    WireControlState::Date(s) | WireControlState::Color(s) => {
                        Some(("value", s.clone()))
                    }
                    WireControlState::MultiDate(items) => Some(("value", items.join(","))),
                    WireControlState::None => None,
                };
                if let Some((name, value)) = attr {
                    out_ops.push(RenderOp::SetAttribute {
                        node_id: nid,
                        name: name.to_owned(),
                        value,
                    });
                }
            }
            WireRenderOp::SetFocus(target) if include_dom_ops => {
                out_ops.push(RenderOp::SetFocus { node_id: target.map(FyreNodeId) });
            }
            WireRenderOp::SetInteractionStates { node_id, states } if include_dom_ops => {
                out_ops.push(RenderOp::SetInteractionStates {
                    node_id: FyreNodeId(*node_id),
                    states: zig_bits_to_fyre_states(*states),
                });
            }
            WireRenderOp::ScrollTo { node_id, x, y, animated } if include_dom_ops => {
                out_ops.push(RenderOp::ScrollTo {
                    node_id: FyreNodeId(*node_id),
                    x: *x,
                    y: *y,
                    animated: *animated,
                });
            }
            WireRenderOp::ScrollIntoView { node_id, anchor, animated } if include_dom_ops => {
                out_ops.push(RenderOp::ScrollIntoView {
                    node_id: FyreNodeId(*node_id),
                    anchor: FyreScrollAnchor::from_u8(*anchor).unwrap_or(FyreScrollAnchor::Nearest),
                    animated: *animated,
                });
            }
            WireRenderOp::SetAttribute { node_id, name, value } if include_dom_ops => {
                out_ops.push(RenderOp::SetAttribute {
                    node_id: FyreNodeId(*node_id),
                    name: name.clone(),
                    value: value.clone(),
                });
            }
            WireRenderOp::RemoveAttribute { node_id, name } if include_dom_ops => {
                out_ops.push(RenderOp::RemoveAttribute {
                    node_id: FyreNodeId(*node_id),
                    name: name.clone(),
                });
            }
            WireRenderOp::SetText { node_id, text } if include_dom_ops => {
                out_ops.push(RenderOp::SetText { node_id: FyreNodeId(*node_id), text: text.clone() });
            }
            WireRenderOp::RemoveNode(node_id) if include_dom_ops => {
                out_ops.push(RenderOp::RemoveNode { node_id: FyreNodeId(*node_id) });
            }
            _ => {}
        }
    }
}

fn push_resolved_style_op(
    nid: FyreNodeId,
    stmts: Vec<String>,
    style_table: &mut Vec<String>,
    intern_map: &mut HashMap<String, usize>,
    out_ops: &mut Vec<RenderOp>,
    tab: Option<&mut TabMeta>,
) {
    if stmts.is_empty() {
        if let Some(t) = tab {
            t.resolved_styles.insert(nid, Vec::new());
        }
        out_ops.push(RenderOp::ClearStyles { node_id: nid });
    } else {
        let style_indices =
            stmts.iter().map(|s| intern_style(style_table, intern_map, s)).collect();
        if let Some(t) = tab {
            t.resolved_styles.insert(nid, stmts);
        }
        out_ops.push(RenderOp::SetInternedStyles { node_id: nid, style_indices });
    }
}

fn find_wire_node(root: &WireSubtreeNode, target_id: u64) -> Option<&WireSubtreeNode> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.id == target_id {
            return Some(node);
        }
        stack.extend(node.children.iter());
    }
    None
}

fn collect_styled_ids_in_wire_subtree(node: &WireSubtreeNode, out: &mut Vec<FyreNodeId>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        if cur.resolved_style_statements.as_ref().is_some_and(|s| !s.is_empty()) {
            let nid = FyreNodeId(cur.id);
            if !out.contains(&nid) {
                out.push(nid);
            }
        }
        stack.extend(cur.children.iter());
    }
}

fn normalize_wire_node_inline_styles(root: &mut WireSubtreeNode) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut states = FyreInteractionStates::NONE;
        for (k, v) in &mut node.attributes {
            if k == "style" && v.to_ascii_lowercase().contains("attr(") {
                *v = normalize_gpui_vss(v);
            } else if k == "disabled" && crate::vml_parser::parse_bool_attr(v) {
                states.insert(FyreInteractionStates::DISABLED);
            } else if k == "focused" && crate::vml_parser::parse_bool_attr(v) {
                states.insert(FyreInteractionStates::FOCUS);
            } else if k == "checked" && crate::vml_parser::parse_bool_attr(v) {
                states.insert(FyreInteractionStates::CHECKED);
            }
        }
        node.interaction_states |= fyre_states_to_zig_bits(states);
        stack.extend(node.children.iter_mut());
    }
}
