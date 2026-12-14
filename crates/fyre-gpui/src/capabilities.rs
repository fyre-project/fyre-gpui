//! Built-in privacy-safe Layer-2 capability registry and desktop GPUI providers
//! (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`).
//!
//! Per `SPEC.md` §1.3 & §8.2:
//! - Desktop `fyre.haptics` is skipped cleanly (no desktop haptic actuator).
//! - Privacy-sensitive capabilities (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`)
//!   live exclusively in separate Layer-3 opt-in crates (`fyre-location`, `fyre-motion`,
//!   `fyre-notifications`) and are NEVER linked here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreCapabilityProvider, JsonValue, UrlContext, capability_ids, sanitize_url, write_json_string,
};
use gpui::{App, ClipboardItem, PathPromptOptions};

/// Canonical capability ID for clipboard access (`fyre.clipboard`).
pub const CAP_CLIPBOARD: &str = capability_ids::CLIPBOARD;
/// Canonical capability ID for user-initiated document/file picker (`fyre.filePicker`).
pub const CAP_FILE_PICKER: &str = capability_ids::FILE_PICKER;
/// Canonical capability ID for desktop share / URL dispatch (`fyre.share`).
pub const CAP_SHARE: &str = capability_ids::SHARE;

/// Shared interior state of [`InjectableFilePickerBackend`] populated directly by
/// `cx.prompt_for_paths` (never dropped into a throwaway `Arc`).
#[derive(Debug, Default, Clone)]
pub struct FilePickerState {
    pub paths: Vec<PathBuf>,
    pub cancelled: bool,
}

/// Canonical file entry returned by `fyre.filePicker` (`pick`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePickerEntry {
    pub name: String,
    pub uri: String,
    pub mime_type: Option<String>,
    pub size: Option<u64>,
}

/// Canonical outcome returned by [`FilePickerBackend::pick_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePickerOutcome {
    pub files: Vec<FilePickerEntry>,
    pub cancelled: bool,
}

/// Queued native GPUI `App` side-effect produced by a Layer-2 capability invocation.
/// Drained while holding the engine lock and flushed AFTER releasing the lock
/// (`flush_gpui_actions_list`) so re-entrant callbacks can never deadlock.
pub enum GpuiCapabilityAction {
    WriteClipboard(String),
    OpenUrl(String),
    PromptForPaths {
        multiple: bool,
        target: Arc<Mutex<FilePickerState>>,
    },
}

/// Flushes a previously drained list of [`GpuiCapabilityAction`]s on the GPUI main thread.
///
/// MUST be invoked without holding the [`crate::FyreEngine`] mutex so GPUI callbacks cannot deadlock.
pub fn flush_gpui_actions_list(actions: Vec<GpuiCapabilityAction>, cx: &mut App) {
    for action in actions {
        match action {
            GpuiCapabilityAction::WriteClipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            GpuiCapabilityAction::OpenUrl(url) => {
                let _ = RecordingShareBackend::open_url_in_gpui(&url, cx);
            }
            GpuiCapabilityAction::PromptForPaths { multiple, target } => {
                let fut = InjectableFilePickerBackend::prompt_gpui_paths(multiple, cx);
                cx.spawn(async move |_cx| {
                    let result = fut.await;
                    let mut state = target
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match result {
                        Some(paths) if !paths.is_empty() => {
                            state.paths = paths;
                            state.cancelled = false;
                        }
                        _ => {
                            state.paths.clear();
                            state.cancelled = true;
                        }
                    }
                })
                .detach();
            }
        }
    }
}

/// Registry of active [`FyreCapabilityProvider`] instances wired to `crane_mock_host_set_capability_hook`.
#[derive(Default)]
pub struct FyreCapabilityRegistry {
    providers: BTreeMap<String, Arc<dyn FyreCapabilityProvider>>,
    pending_actions: Arc<Mutex<Vec<GpuiCapabilityAction>>>,
    clipboard_backend: Option<Arc<InMemoryClipboardBackend>>,
    file_picker_backend: Option<Arc<InjectableFilePickerBackend>>,
}

impl FyreCapabilityRegistry {
    /// Creates a registry pre-populated with Layer-2 built-in privacy-safe GPUI desktop capabilities.
    #[must_use]
    pub fn with_gpui_builtins() -> Self {
        let pending_actions = Arc::new(Mutex::new(Vec::new()));
        let clipboard = Arc::new(InMemoryClipboardBackend::with_action_queue(Arc::clone(
            &pending_actions,
        )));
        let file_picker = Arc::new(InjectableFilePickerBackend::with_action_queue(Arc::clone(
            &pending_actions,
        )));
        let share =
            Arc::new(RecordingShareBackend::with_action_queue(Arc::clone(&pending_actions)));

        let mut reg = Self {
            providers: BTreeMap::new(),
            pending_actions,
            clipboard_backend: Some(Arc::clone(&clipboard)),
            file_picker_backend: Some(Arc::clone(&file_picker)),
        };
        reg.register(Arc::new(GpuiClipboardCapability::new(clipboard)));
        reg.register(Arc::new(GpuiFilePickerCapability::new(file_picker)));
        reg.register(Arc::new(GpuiShareCapability::new(share)));
        reg
    }

    /// Returns a handle to the built-in file picker backend (useful for inspecting or injecting paths).
    #[must_use]
    pub fn file_picker_backend(&self) -> Option<Arc<InjectableFilePickerBackend>> {
        self.file_picker_backend.clone()
    }

    /// Atomically drains all queued [`GpuiCapabilityAction`]s so the caller can release any
    /// engine lock BEFORE invoking [`flush_gpui_actions_list`].
    #[must_use]
    pub fn take_pending_gpui_actions(&self) -> Vec<GpuiCapabilityAction> {
        let mut guard = self
            .pending_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }

    /// Drains and flushes all queued GPUI `App` side-effects (`write_to_clipboard`, `open_url`,
    /// `prompt_for_paths`). Callers holding an engine mutex should prefer
    /// [`Self::take_pending_gpui_actions`] followed by [`flush_gpui_actions_list`] after unlocking.
    pub fn flush_gpui_actions(&self, cx: &mut App) {
        let actions = self.take_pending_gpui_actions();
        flush_gpui_actions_list(actions, cx);
    }

    /// Pulls the latest OS clipboard text from GPUI into the built-in clipboard capability backend.
    pub fn sync_clipboard_from_gpui(&self, cx: &App) {
        if let Some(ref cb) = self.clipboard_backend {
            let _ = cb.sync_from_gpui_local_only(cx);
        }
    }

    pub fn register(&mut self, provider: Arc<dyn FyreCapabilityProvider>) {
        self.providers.insert(provider.capability_id().to_owned(), provider);
    }

    pub fn unregister(&mut self, capability_id: &str) -> bool {
        self.providers.remove(capability_id).is_some()
    }

    #[must_use]
    pub fn get(&self, capability_id: &str) -> Option<Arc<dyn FyreCapabilityProvider>> {
        self.providers.get(capability_id).cloned()
    }

    #[must_use]
    pub fn capability_ids(&self) -> Vec<String> {
        self.providers.keys().cloned().collect()
    }

    /// Invokes a registered capability provider and returns JSON, or a structured error if unregistered.
    pub fn invoke(
        &self,
        capability_id: &str,
        method: &str,
        payload_json: &str,
    ) -> Result<String, String> {
        let Some(provider) = self.providers.get(capability_id) else {
            return Err(format!("Capability '{capability_id}' is not registered"));
        };
        provider.invoke(method, payload_json)
    }
}

// ============================================================================
// 1. fyre.clipboard (`GpuiClipboardCapability`)
// ============================================================================

/// Injectable clipboard backend enabling both live GPUI `App` sync and deterministic unit tests.
pub trait ClipboardBackend: Send + Sync {
    fn read_string(&self) -> Result<Option<String>, String>;
    fn write_string(&self, text: &str) -> Result<(), String>;
}

/// Thread-safe in-memory clipboard backend synchronized with GPUI's `cx.write_to_clipboard` / `read_from_clipboard`.
#[derive(Default)]
pub struct InMemoryClipboardBackend {
    text: Mutex<Option<String>>,
    pending_actions: Option<Arc<Mutex<Vec<GpuiCapabilityAction>>>>,
}

impl std::fmt::Debug for InMemoryClipboardBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemoryClipboardBackend").field("text", &self.text).finish()
    }
}

impl InMemoryClipboardBackend {
    #[must_use]
    pub fn new(initial: Option<String>) -> Self {
        Self { text: Mutex::new(initial), pending_actions: None }
    }

    #[must_use]
    fn with_action_queue(queue: Arc<Mutex<Vec<GpuiCapabilityAction>>>) -> Self {
        Self { text: Mutex::new(None), pending_actions: Some(queue) }
    }

    /// Writes `text` both to this backend and to GPUI's native OS clipboard (`cx.write_to_clipboard`).
    pub fn write_with_gpui(&self, text: &str, cx: &mut App) {
        let mut guard = self.text.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(text.to_owned());
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }

    /// Synchronizes from GPUI's native OS clipboard (`cx.read_from_clipboard`) into this backend.
    pub fn sync_from_gpui(&self, cx: &App) -> Option<String> {
        self.sync_from_gpui_local_only(cx)
    }

    fn sync_from_gpui_local_only(&self, cx: &App) -> Option<String> {
        let value = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(ref text) = value {
            let mut guard = self.text.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(text.clone());
        }
        value
    }
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_string(&self) -> Result<Option<String>, String> {
        let g = self.text.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(g.clone())
    }

    fn write_string(&self, text: &str) -> Result<(), String> {
        let mut g = self.text.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *g = Some(text.to_owned());
        if let Some(ref queue) = self.pending_actions {
            let mut q = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push(GpuiCapabilityAction::WriteClipboard(text.to_owned()));
        }
        Ok(())
    }
}

/// Built-in `fyre.clipboard` capability provider (`SPEC.md` §8.2).
pub struct GpuiClipboardCapability {
    backend: Arc<dyn ClipboardBackend>,
}

impl Default for GpuiClipboardCapability {
    fn default() -> Self {
        Self::new(Arc::new(InMemoryClipboardBackend::default()))
    }
}

impl GpuiClipboardCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn ClipboardBackend>) -> Self {
        Self { backend }
    }

    #[must_use]
    pub fn with_shared_memory() -> (Self, Arc<InMemoryClipboardBackend>) {
        let mem = Arc::new(InMemoryClipboardBackend::default());
        (Self::new(Arc::clone(&mem) as Arc<dyn ClipboardBackend>), mem)
    }
}

impl FyreCapabilityProvider for GpuiClipboardCapability {
    fn capability_id(&self) -> &str {
        CAP_CLIPBOARD
    }

    fn supported_methods(&self) -> &[&str] {
        &["read", "write"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "read" | "readString" | "readText" => {
                let val = self.backend.read_string()?;
                match val {
                    Some(text) => {
                        let mut out = String::from("{\"text\":");
                        write_json_string(&mut out, &text);
                        out.push('}');
                        Ok(out)
                    }
                    None => Ok("{\"text\":null}".to_owned()),
                }
            }
            "write" | "writeString" | "writeText" => {
                let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
                let text = parsed
                    .get("text")
                    .or_else(|| parsed.get("value"))
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "clipboard.write requires string 'text'".to_owned())?;
                self.backend.write_string(text)?;
                Ok("{\"ok\":true}".to_owned())
            }
            other => Err(format!("Unsupported method '{other}' for {CAP_CLIPBOARD}")),
        }
    }
}

// ============================================================================
// 2. fyre.filePicker (`GpuiFilePickerCapability`)
// ============================================================================

/// Injectable file-picker backend (`cx.prompt_for_paths` adapter or deterministic test double).
pub trait FilePickerBackend: Send + Sync {
    fn pick_files(&self, accept: &[String], multiple: bool) -> Result<FilePickerOutcome, String>;
}

/// Deterministic injectable file-picker backend backed by shared `Arc<Mutex<FilePickerState>>`
/// so results returned by GPUI's `cx.prompt_for_paths` persist into the real backend instance.
#[derive(Default)]
pub struct InjectableFilePickerBackend {
    state: Arc<Mutex<FilePickerState>>,
    pending_actions: Option<Arc<Mutex<Vec<GpuiCapabilityAction>>>>,
}

impl std::fmt::Debug for InjectableFilePickerBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InjectableFilePickerBackend")
            .field("state", &self.state)
            .finish()
    }
}

impl InjectableFilePickerBackend {
    #[must_use]
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let cancelled = paths.is_empty();
        Self {
            state: Arc::new(Mutex::new(FilePickerState { paths, cancelled })),
            pending_actions: None,
        }
    }

    #[must_use]
    fn with_action_queue(queue: Arc<Mutex<Vec<GpuiCapabilityAction>>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(FilePickerState::default())),
            pending_actions: Some(queue),
        }
    }

    /// Returns a clone of the shared interior [`FilePickerState`] handle.
    #[must_use]
    pub fn shared_state(&self) -> Arc<Mutex<FilePickerState>> {
        Arc::clone(&self.state)
    }

    pub fn set_paths(&self, paths: Vec<PathBuf>) {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.cancelled = paths.is_empty();
        guard.paths = paths;
    }

    pub fn set_cancelled(&self, cancelled: bool) {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.cancelled = cancelled;
        if cancelled {
            guard.paths.clear();
        }
    }

    #[must_use]
    pub fn current_paths(&self) -> Vec<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .paths
            .clone()
    }

    /// Triggers GPUI's native OS open-file dialog (`cx.prompt_for_paths`) for interactive desktop use.
    pub fn prompt_gpui_paths(
        multiple: bool,
        cx: &App,
    ) -> impl std::future::Future<Output = Option<Vec<PathBuf>>> + use<> {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            prompt: Some("Select file(s)".into()),
        });
        async move { rx.await.ok().and_then(Result::ok).flatten() }
    }
}

impl FilePickerBackend for InjectableFilePickerBackend {
    fn pick_files(&self, _accept: &[String], multiple: bool) -> Result<FilePickerOutcome, String> {
        let (paths, cancelled) = {
            let guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (guard.paths.clone(), guard.cancelled)
        };
        if paths.is_empty()
            && let Some(ref queue) = self.pending_actions
        {
            let mut q = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            // Share `self.state` directly so `cx.prompt_for_paths` writes selected files back here!
            q.push(GpuiCapabilityAction::PromptForPaths {
                multiple,
                target: Arc::clone(&self.state),
            });
            return Ok(FilePickerOutcome { files: Vec::new(), cancelled: true });
        }
        let selected: Vec<PathBuf> =
            if multiple { paths } else { paths.into_iter().take(1).collect() };
        let is_cancelled = selected.is_empty() || cancelled;
        let files = selected.iter().map(|p| path_to_file_picker_entry(p)).collect();
        Ok(FilePickerOutcome { files, cancelled: is_cancelled })
    }
}

fn path_to_file_picker_entry(path: &Path) -> FilePickerEntry {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let raw = path.to_string_lossy();
    let uri = if raw.starts_with("file://") {
        raw.into_owned()
    } else if raw.starts_with('/') {
        format!("file://{}", percent_encode_file_path(&raw))
    } else {
        format!("file:///{}", percent_encode_file_path(&raw))
    };
    let mime_type = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .and_then(|ext| match ext.as_str() {
            "txt" => Some("text/plain"),
            "md" => Some("text/markdown"),
            "json" => Some("application/json"),
            "pdf" => Some("application/pdf"),
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "webp" => Some("image/webp"),
            "gif" => Some("image/gif"),
            "svg" => Some("image/svg+xml"),
            "csv" => Some("text/csv"),
            _ => None,
        })
        .map(str::to_owned);
    let size = std::fs::metadata(path).ok().map(|m| m.len());
    FilePickerEntry { name, uri, mime_type, size }
}

fn percent_encode_file_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Built-in `fyre.filePicker` capability provider (`SPEC.md` §8.2).
///
/// Enforces user-initiated file picking ONLY; rejects directory enumeration methods
/// (`list`, `listDirectory`, `readdir`, `scan`) with a structured error.
pub struct GpuiFilePickerCapability {
    backend: Arc<dyn FilePickerBackend>,
}

impl Default for GpuiFilePickerCapability {
    fn default() -> Self {
        Self::new(Arc::new(InjectableFilePickerBackend::default()))
    }
}

impl GpuiFilePickerCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn FilePickerBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for GpuiFilePickerCapability {
    fn capability_id(&self) -> &str {
        CAP_FILE_PICKER
    }

    fn supported_methods(&self) -> &[&str] {
        &["pick"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "pick" | "pickFiles" => {
                let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
                let multiple =
                    parsed.get("multiple").and_then(JsonValue::as_bool).unwrap_or(false);
                let accept: Vec<String> = parsed
                    .get("accept")
                    .and_then(JsonValue::as_array)
                    .map(|arr| arr.iter().filter_map(JsonValue::as_str).map(str::to_owned).collect())
                    .unwrap_or_default();
                let outcome = self.backend.pick_files(&accept, multiple)?;
                let mut out = String::from("{\"files\":[");
                for (i, entry) in outcome.files.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"name\":");
                    write_json_string(&mut out, &entry.name);
                    out.push_str(",\"uri\":");
                    write_json_string(&mut out, &entry.uri);
                    if let Some(ref mime) = entry.mime_type {
                        out.push_str(",\"mimeType\":");
                        write_json_string(&mut out, mime);
                    }
                    if let Some(size) = entry.size {
                        use std::fmt::Write as _;
                        let _ = write!(&mut out, ",\"size\":{size}");
                    }
                    out.push('}');
                }
                out.push_str("],\"cancelled\":");
                out.push_str(if outcome.cancelled { "true" } else { "false" });
                out.push('}');
                Ok(out)
            }
            "list" | "listDirectory" | "readdir" | "scan" => Err(format!(
                "Directory listing method '{method}' is forbidden on {CAP_FILE_PICKER}; user-initiated 'pick' only"
            )),
            other => Err(format!("Unsupported method '{other}' for {CAP_FILE_PICKER}")),
        }
    }
}

// ============================================================================
// 3. fyre.share (`GpuiShareCapability`)
// ============================================================================

/// Recorded share payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharePayload {
    pub title: Option<String>,
    pub text: Option<String>,
    pub url: Option<String>,
}

/// Injectable desktop share backend (`cx.open_url` / OS share sheet adapter).
pub trait ShareBackend: Send + Sync {
    fn share(&self, payload: &SharePayload) -> Result<(), String>;
}

/// Recording desktop share backend (with automatic GPUI `cx.open_url` dispatch).
#[derive(Default)]
pub struct RecordingShareBackend {
    shared: Mutex<Vec<SharePayload>>,
    pending_actions: Option<Arc<Mutex<Vec<GpuiCapabilityAction>>>>,
}

impl std::fmt::Debug for RecordingShareBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingShareBackend").field("shared", &self.shared).finish()
    }
}

impl RecordingShareBackend {
    #[must_use]
    fn with_action_queue(queue: Arc<Mutex<Vec<GpuiCapabilityAction>>>) -> Self {
        Self { shared: Mutex::new(Vec::new()), pending_actions: Some(queue) }
    }

    #[must_use]
    pub fn shared_items(&self) -> Vec<SharePayload> {
        self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Opens a strictly validated `http`/`https` share URL via GPUI's native `cx.open_url`.
    pub fn open_url_in_gpui(url: &str, cx: &App) -> bool {
        if let Ok(clean) = sanitize_url(url, UrlContext::Share) {
            cx.open_url(&clean);
            true
        } else {
            false
        }
    }
}

impl ShareBackend for RecordingShareBackend {
    fn share(&self, payload: &SharePayload) -> Result<(), String> {
        let mut guard = self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.push(payload.clone());
        if let Some(ref url) = payload.url
            && let Some(ref queue) = self.pending_actions
        {
            let mut q = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push(GpuiCapabilityAction::OpenUrl(url.clone()));
        }
        Ok(())
    }
}

/// Built-in `fyre.share` capability provider (`SPEC.md` §8.2).
///
/// Strictly validates `url` via [`fyre_bridge::sanitize_url`] with [`UrlContext::Share`]
/// (`http`/`https` ONLY; rejects `file://`, `javascript:`, `vbscript:`, `intent:`, `content:`,
/// `data:`, CRLF, backslashes, userinfo, and dot-segment traversal).
pub struct GpuiShareCapability {
    backend: Arc<dyn ShareBackend>,
}

impl Default for GpuiShareCapability {
    fn default() -> Self {
        Self::new(Arc::new(RecordingShareBackend::default()))
    }
}

impl GpuiShareCapability {
    #[must_use]
    pub fn new(backend: Arc<dyn ShareBackend>) -> Self {
        Self { backend }
    }
}

impl FyreCapabilityProvider for GpuiShareCapability {
    fn capability_id(&self) -> &str {
        CAP_SHARE
    }

    fn supported_methods(&self) -> &[&str] {
        &["share"]
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "share" => {
                let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
                let sanitized_url = match parsed.get("url").and_then(JsonValue::as_str) {
                    Some(raw_url) => Some(
                        sanitize_url(raw_url, UrlContext::Share)
                            .map_err(|err| format!("Unsafe share URL rejected: {err}"))?,
                    ),
                    None => None,
                };
                let payload = SharePayload {
                    title: parsed.get("title").and_then(JsonValue::as_str).map(str::to_owned),
                    text: parsed.get("text").and_then(JsonValue::as_str).map(str::to_owned),
                    url: sanitized_url,
                };
                self.backend.share(&payload)?;
                Ok("{\"shared\":true,\"cancelled\":false}".to_owned())
            }
            other => Err(format!("Unsupported method '{other}' for {CAP_SHARE}")),
        }
    }
}
