//! Built-in privacy-safe Layer-2 capability registry and desktop GPUI providers
//! (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`).
//!
//! Per `SPEC.md` §1.3 & §8.2:
//! - Desktop `fyre.haptics` is skipped cleanly (no desktop haptic actuator).
//! - Privacy-sensitive capabilities (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`)
//!   live exclusively in separate Layer-3 opt-in crates (`fyre-location`, `fyre-motion`,
//!   `fyre-notifications`) and are NEVER linked here.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreCapabilityProvider, JsonValue, write_json_string};
use gpui::{App, ClipboardItem, PathPromptOptions};

/// Canonical capability ID for clipboard access.
pub const CAP_CLIPBOARD: &str = "fyre.clipboard";
/// Canonical capability ID for user-initiated document/file picker.
pub const CAP_FILE_PICKER: &str = "fyre.filePicker";
/// Canonical capability ID for desktop share / URL dispatch.
pub const CAP_SHARE: &str = "fyre.share";

/// Registry of active [`FyreCapabilityProvider`] instances wired to `crane_mock_host_set_capability_hook`.
#[derive(Default)]
pub struct FyreCapabilityRegistry {
    providers: BTreeMap<String, Arc<dyn FyreCapabilityProvider>>,
}

impl FyreCapabilityRegistry {
    /// Creates a registry pre-populated with Layer-2 built-in privacy-safe GPUI desktop capabilities.
    #[must_use]
    pub fn with_gpui_builtins() -> Self {
        let mut reg = Self::default();
        reg.register(Arc::new(GpuiClipboardCapability::default()));
        reg.register(Arc::new(GpuiFilePickerCapability::default()));
        reg.register(Arc::new(GpuiShareCapability::default()));
        reg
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
#[derive(Debug, Default)]
pub struct InMemoryClipboardBackend {
    text: Mutex<Option<String>>,
}

impl InMemoryClipboardBackend {
    #[must_use]
    pub fn new(initial: Option<String>) -> Self {
        Self { text: Mutex::new(initial) }
    }

    /// Writes `text` both to this backend and to GPUI's native OS clipboard (`cx.write_to_clipboard`).
    pub fn write_with_gpui(&self, text: &str, cx: &mut App) {
        let _ = self.write_string(text);
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    }

    /// Synchronizes from GPUI's native OS clipboard (`cx.read_from_clipboard`) into this backend.
    pub fn sync_from_gpui(&self, cx: &App) -> Option<String> {
        let value = cx.read_from_clipboard().and_then(|item| item.text());
        if let Some(ref text) = value {
            let _ = self.write_string(text);
        }
        value
    }
}

impl ClipboardBackend for InMemoryClipboardBackend {
    fn read_string(&self) -> Result<Option<String>, String> {
        self.text
            .lock()
            .map(|g| g.clone())
            .map_err(|_| "clipboard mutex poisoned".to_owned())
    }

    fn write_string(&self, text: &str) -> Result<(), String> {
        let mut g = self.text.lock().map_err(|_| "clipboard mutex poisoned".to_owned())?;
        *g = Some(text.to_owned());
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
    fn capability_id(&self) -> &'static str {
        CAP_CLIPBOARD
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
    fn pick_files(&self, accept: &[String], multiple: bool) -> Result<Vec<PathBuf>, String>;
}

/// Deterministic injectable file-picker backend (can be fed results from `cx.prompt_for_paths`).
#[derive(Debug, Default)]
pub struct InjectableFilePickerBackend {
    queued_paths: Mutex<Vec<PathBuf>>,
}

impl InjectableFilePickerBackend {
    #[must_use]
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { queued_paths: Mutex::new(paths) }
    }

    pub fn set_paths(&self, paths: Vec<PathBuf>) {
        if let Ok(mut guard) = self.queued_paths.lock() {
            *guard = paths;
        }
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
    fn pick_files(&self, _accept: &[String], multiple: bool) -> Result<Vec<PathBuf>, String> {
        let paths = self
            .queued_paths
            .lock()
            .map_err(|_| "file picker mutex poisoned".to_owned())?
            .clone();
        if multiple { Ok(paths) } else { Ok(paths.into_iter().take(1).collect()) }
    }
}

/// Built-in `fyre.filePicker` capability provider (`SPEC.md` §8.2).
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
    fn capability_id(&self) -> &'static str {
        CAP_FILE_PICKER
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
                let paths = self.backend.pick_files(&accept, multiple)?;
                let mut out = String::from("{\"files\":[");
                for (i, p) in paths.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_string(&mut out, &p.to_string_lossy());
                }
                out.push_str("]}");
                Ok(out)
            }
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

/// Recording desktop share backend (with optional GPUI `cx.open_url` helper).
#[derive(Debug, Default)]
pub struct RecordingShareBackend {
    shared: Mutex<Vec<SharePayload>>,
}

impl RecordingShareBackend {
    #[must_use]
    pub fn shared_items(&self) -> Vec<SharePayload> {
        self.shared.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Opens a validated `http`/`https` share URL via GPUI's native `cx.open_url`.
    pub fn open_url_in_gpui(url: &str, cx: &App) -> bool {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("https://") || lower.starts_with("http://") {
            cx.open_url(url.trim());
            true
        } else {
            false
        }
    }
}

impl ShareBackend for RecordingShareBackend {
    fn share(&self, payload: &SharePayload) -> Result<(), String> {
        let mut guard = self.shared.lock().map_err(|_| "share mutex poisoned".to_owned())?;
        guard.push(payload.clone());
        Ok(())
    }
}

/// Built-in `fyre.share` capability provider (`SPEC.md` §8.2).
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
    fn capability_id(&self) -> &'static str {
        CAP_SHARE
    }

    fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
        match method {
            "share" => {
                let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
                let payload = SharePayload {
                    title: parsed.get("title").and_then(JsonValue::as_str).map(str::to_owned),
                    text: parsed.get("text").and_then(JsonValue::as_str).map(str::to_owned),
                    url: parsed.get("url").and_then(JsonValue::as_str).map(str::to_owned),
                };
                if let Some(ref url) = payload.url {
                    let lower = url.trim().to_ascii_lowercase();
                    if !lower.starts_with("https://") && !lower.starts_with("http://") {
                        return Err(format!("Unsafe share URL scheme rejected: '{url}'"));
                    }
                }
                self.backend.share(&payload)?;
                Ok("{\"shared\":true}".to_owned())
            }
            other => Err(format!("Unsupported method '{other}' for {CAP_SHARE}")),
        }
    }
}
