//! Remote web fonts (`FyreFontRegistry` -> `cx.text_system().add_fonts`, 16 MiB cap,
//! `FYRE-FONT-001` / `FYRE-FONT-002`, CSS Fonts L4 matching, immediate raw byte release after
//! GPUI registration) and asynchronous media (`FyreImageLoader` -> bounded LRU, pre-decode
//! 4,096px decompression-bomb cap, `phase.empty`/`success`/`failure`) (`SPEC.md` §8.2 & §10.1–§10.2).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FontContainerKind, FyreDiagnostic, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle,
    FyreNodeId, UrlContext, detect_font_container, diag_codes, is_allowed_font_extension,
    sanitize_font_extension, sanitize_url, sha256_hex,
};
use gpui::{App, Image as GpuiImage, ImageFormat as GpuiImageFormat};

use crate::safe_attributes::SafeAttributes;

/// Hard per-font payload size budget (`SPEC.md` §10.1: 16 MiB).
pub const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
/// Recommended max image dimension longest edge on desktop (`SPEC.md` §10.2: 4,096 px).
pub const MAX_IMAGE_EDGE_PX: u32 = 4_096;
/// Hard per-image fetch payload budget (32 MiB).
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Default bounded decoded image LRU capacity.
pub const DEFAULT_IMAGE_CACHE_CAPACITY: usize = 64;

/// Result returned by [`FyreFontResourceFetcher`].
#[derive(Debug, Clone)]
pub struct FetchedFontResource {
    pub data: Vec<u8>,
    pub mime_type: Option<String>,
    pub status_code: Option<u16>,
    pub etag: Option<String>,
}

/// Pluggable authenticated font fetcher (`SPEC.md` §8.2).
pub trait FyreFontResourceFetcher: Send + Sync {
    fn fetch_font_data(&self, url: &str, max_bytes: usize) -> Result<FetchedFontResource, String>;
}

/// Result returned by [`FyreImageResourceFetcher`].
#[derive(Debug, Clone)]
pub struct FetchedImageResource {
    pub data: Vec<u8>,
    pub mime_type: Option<String>,
    pub status_code: Option<u16>,
}

/// Pluggable authenticated image fetcher (`SPEC.md` §8.2).
pub trait FyreImageResourceFetcher: Send + Sync {
    fn fetch_image_data(&self, url: &str, max_bytes: usize) -> Result<FetchedImageResource, String>;
}

/// Registered SFNT font face held in [`FyreFontRegistry`].
///
/// Once registered with GPUI via [`FyreFontRegistry::take_pending_gpui_fonts`] or
/// [`FyreFontRegistry::flush_to_gpui`], `bytes` is drained and shrunk to 0 bytes so up to
/// 16 MiB per font face is never retained indefinitely in RAM!
#[derive(Debug, Clone)]
pub struct RegisteredFontFace {
    pub family: String,
    pub family_lower: String,
    pub weight: u16,
    pub style: FyreFontStyle,
    pub display: FyreFontDisplay,
    pub bytes: Vec<u8>,
    pub byte_len: usize,
    pub registered_with_gpui: bool,
}

/// Outcome of loading a `<FontFace>` or `@font-face` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontLoadOutcome {
    Loaded { family: String, weight: u16, style: FyreFontStyle },
    Failed(FyreDiagnostic),
}

/// Remote font registry with CSS Fonts Level 4 matching, SFNT validation, WOFF/WOFF2
/// rejection (`FYRE-FONT-002`), 16 MiB cap (`FYRE-FONT-001`), strict extension allowlisting
/// (`ttf`/`otf`/`woff2`/`ttc`), optional disk cache, immediate raw byte release after GPUI upload,
/// and live `cx.text_system().add_fonts(...)` registration (`SPEC.md` §10.1).
pub struct FyreFontRegistry {
    faces: Vec<RegisteredFontFace>,
    fetcher: Option<Arc<dyn FyreFontResourceFetcher>>,
    disk_cache_dir: Option<PathBuf>,
}

impl Default for FyreFontRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl FyreFontRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self { faces: Vec::new(), fetcher: None, disk_cache_dir: None }
    }

    pub fn set_fetcher(&mut self, fetcher: Arc<dyn FyreFontResourceFetcher>) {
        self.fetcher = Some(fetcher);
    }

    pub fn set_disk_cache_dir(&mut self, dir: Option<PathBuf>) {
        self.disk_cache_dir = dir;
    }

    /// Snapshots fetch configuration so callers can perform network/disk I/O without holding locks.
    #[must_use]
    pub fn snapshot_fetch_config(
        &self,
    ) -> (Option<Arc<dyn FyreFontResourceFetcher>>, Option<PathBuf>) {
        (self.fetcher.clone(), self.disk_cache_dir.clone())
    }

    #[must_use]
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// Total raw font payload bytes currently retained in memory awaiting GPUI upload.
    /// Drops to `0` immediately after [`Self::take_pending_gpui_fonts`] / [`Self::flush_to_gpui`].
    #[must_use]
    pub fn retained_font_bytes(&self) -> usize {
        self.faces.iter().map(|f| f.bytes.len()).sum()
    }

    /// Resolves raw font bytes for a [`FyreFontFacePayload`] without requiring mutable registry access
    /// (allowing callers to perform disk/network fetches outside mutex locks).
    pub fn resolve_payload_bytes(
        node_id: Option<FyreNodeId>,
        payload: &FyreFontFacePayload,
        fetcher: Option<&Arc<dyn FyreFontResourceFetcher>>,
        disk_cache_dir: Option<&Path>,
    ) -> Result<Vec<u8>, FyreDiagnostic> {
        let eff_node = node_id.or_else(|| (payload.node_id.0 != 0).then_some(payload.node_id));
        let with_node = |d: FyreDiagnostic| match eff_node {
            Some(id) => d.with_node(id),
            None => d,
        };
        if payload.family.trim().is_empty() {
            return Err(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                "FontFace missing required 'family' name.",
            )));
        }

        if let Some(ref inline_bytes) = payload.font_bytes {
            return Ok(inline_bytes.clone());
        }

        let Some(ref url) = payload.src_url else {
            return Err(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!(
                    "FontFace '{}' provided neither 'src_url' nor binary 'font_bytes'.",
                    payload.family
                ),
            )));
        };

        let safe_url = sanitize_url(url, UrlContext::Font).map_err(|err| {
            with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("Invalid or unsafe font URL '{url}' for '{}': {err}", payload.family),
            ))
        })?;

        if safe_url.to_ascii_lowercase().starts_with("data:") {
            return decode_data_font_uri(&safe_url).ok_or_else(|| {
                with_node(FyreDiagnostic::warning(
                    diag_codes::FONT_LOAD_ERROR,
                    format!("Corrupt inline data:font payload for '{}'.", payload.family),
                ))
            });
        }

        // Enforce strict font extension allowlist when URL path carries a file extension.
        if let Some(ext) = extract_url_path_extension(&safe_url)
            && !is_allowed_font_extension(&ext)
        {
            return Err(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!(
                    "Rejected disallowed font file extension '.{ext}' in URL '{safe_url}' for '{}'.",
                    payload.family
                ),
            )));
        }

        if let Some(dir) = disk_cache_dir
            && let Some(cached) = read_disk_cache_from(dir, &safe_url)
        {
            return Ok(cached);
        }

        let Some(fetcher) = fetcher else {
            return Err(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!(
                    "No FyreFontResourceFetcher configured to fetch '{}' from '{safe_url}'.",
                    payload.family
                ),
            )));
        };

        let res = fetcher.fetch_font_data(&safe_url, MAX_FONT_BYTES).map_err(|err| {
            with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("Failed to download font '{}' from '{safe_url}': {err}", payload.family),
            ))
        })?;
        if res.data.len() > MAX_FONT_BYTES {
            return Err(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!(
                    "Font '{}' exceeded 16 MiB size cap ({} bytes).",
                    payload.family,
                    res.data.len()
                ),
            )));
        }
        if let Some(dir) = disk_cache_dir
            && let Some(container) = detect_font_container(&res.data)
            && container.is_raw_sfnt()
        {
            write_disk_cache_to(dir, &safe_url, container.extension(), &res.data);
        }
        Ok(res.data)
    }

    /// Registers a [`FyreFontFacePayload`] (from `CRANE_EVENT_FONT_FACE` or `<FontFace>`),
    /// validating URL, extension allowlist, size (`<= 16 MiB`), and SFNT container headers.
    pub fn register_payload(
        &mut self,
        node_id: Option<FyreNodeId>,
        payload: &FyreFontFacePayload,
    ) -> FontLoadOutcome {
        let eff_node = node_id.or_else(|| (payload.node_id.0 != 0).then_some(payload.node_id));
        let raw_bytes = match Self::resolve_payload_bytes(
            eff_node,
            payload,
            self.fetcher.as_ref(),
            self.disk_cache_dir.as_deref(),
        ) {
            Ok(bytes) => bytes,
            Err(diag) => return FontLoadOutcome::Failed(diag),
        };
        self.register_raw_bytes(
            eff_node,
            &payload.family,
            payload.weight,
            payload.style,
            payload.display,
            raw_bytes,
        )
    }

    /// Validates raw font bytes (16 MiB cap, WOFF/WOFF2 -> `FYRE-FONT-002`, SFNT magic -> `FYRE-FONT-001`)
    /// and stores the face ready for `cx.text_system().add_fonts(...)`.
    pub fn register_raw_bytes(
        &mut self,
        node_id: Option<FyreNodeId>,
        family: &str,
        weight: u16,
        style: FyreFontStyle,
        display: FyreFontDisplay,
        bytes: Vec<u8>,
    ) -> FontLoadOutcome {
        let with_node = |d: FyreDiagnostic| match node_id {
            Some(id) => d.with_node(id),
            None => d,
        };
        if family.trim().is_empty() {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                "FontFace missing required 'family' name.",
            )));
        }
        if bytes.len() > MAX_FONT_BYTES {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("Font '{family}' exceeds 16 MiB cap ({} bytes).", bytes.len()),
            )));
        }
        if bytes.len() < 4 {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("Font '{family}' payload is truncated ({} bytes).", bytes.len()),
            )));
        }

        match detect_font_container(&bytes) {
            Some(FontContainerKind::Woff | FontContainerKind::Woff2) => {
                return FontLoadOutcome::Failed(with_node(
                    FyreDiagnostic::warning(
                        diag_codes::FONT_UNSUPPORTED_CONTAINER,
                        format!(
                            "Font '{family}' uses un-decoded WOFF/WOFF2 container; GPUI requires raw SFNT (.ttf/.otf/.ttc)."
                        ),
                    )
                    .with_hint(
                        "Serve raw SFNT (.ttf/.otf/.ttc) or decode WOFF/WOFF2 in Crane before delivery.",
                    ),
                ));
            }
            Some(FontContainerKind::Ttf | FontContainerKind::Otf | FontContainerKind::Ttc) => {}
            None => {
                return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                    diag_codes::FONT_LOAD_ERROR,
                    format!("Font '{family}' is not a valid SFNT TrueType/OpenType font container."),
                )));
            }
        }

        let normalized_weight = weight.clamp(100, 900);
        let byte_len = bytes.len();
        self.faces.push(RegisteredFontFace {
            family: family.to_owned(),
            family_lower: family.to_ascii_lowercase(),
            weight: normalized_weight,
            style,
            display,
            bytes,
            byte_len,
            registered_with_gpui: false,
        });
        FontLoadOutcome::Loaded { family: family.to_owned(), weight: normalized_weight, style }
    }

    /// Moves all pending raw font byte buffers out of the registry so they can be registered into
    /// GPUI's `TextSystem` AFTER releasing any engine lock, immediately releasing up to 16 MiB per
    /// face from `FyreFontRegistry` while retaining lightweight font-matching metadata.
    #[must_use]
    pub fn take_pending_gpui_fonts(&mut self) -> Vec<Cow<'static, [u8]>> {
        let mut pending: Vec<Cow<'static, [u8]>> = Vec::new();
        for face in &mut self.faces {
            if !face.registered_with_gpui {
                let raw = std::mem::take(&mut face.bytes);
                face.bytes.shrink_to_fit();
                face.registered_with_gpui = true;
                if !raw.is_empty() {
                    pending.push(Cow::Owned(raw));
                }
            }
        }
        pending
    }

    /// Registers all pending loaded SFNT font faces with GPUI's live `cx.text_system().add_fonts(...)`
    /// and immediately drops the raw `Vec<u8>` buffers from the registry.
    pub fn flush_to_gpui(&mut self, cx: &App) -> usize {
        let pending = self.take_pending_gpui_fonts();
        let count = pending.len();
        if count > 0 {
            let _ = cx.text_system().add_fonts(pending);
        }
        count
    }

    /// CSS Fonts Level 4 font-matching (`family` case-insensitive, slant preference, weight distance).
    #[must_use]
    pub fn match_face(
        &self,
        family: &str,
        requested_weight: u16,
        requested_style: FyreFontStyle,
    ) -> Option<&RegisteredFontFace> {
        let target_family = family.trim().to_ascii_lowercase();
        let candidates: Vec<&RegisteredFontFace> =
            self.faces.iter().filter(|f| f.family_lower == target_family).collect();
        if candidates.is_empty() {
            return None;
        }
        let target_w = requested_weight.clamp(100, 900);
        candidates.into_iter().min_by_key(|f| {
            let slant_penalty: u32 = if f.style == requested_style {
                0
            } else if matches!(
                (requested_style, f.style),
                (FyreFontStyle::Italic, FyreFontStyle::Oblique)
                    | (FyreFontStyle::Oblique, FyreFontStyle::Italic)
            ) {
                1
            } else {
                2
            };
            let weight_dist = u32::from(f.weight.abs_diff(target_w));
            (slant_penalty, weight_dist)
        })
    }
}

fn extract_url_path_extension(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path_part = without_query
        .split_once("://")
        .map_or(without_query, |(_, rest)| rest.find('/').map_or("", |i| &rest[i..]));
    let last_seg = path_part.rsplit('/').next()?;
    let (_, ext) = last_seg.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_owned())
}

fn font_cache_path(dir: &Path, url: &str, ext: &str) -> PathBuf {
    let safe_ext = sanitize_font_extension(ext).unwrap_or("ttf");
    dir.join(format!("{}.{safe_ext}", sha256_hex(url.as_bytes())))
}

fn read_disk_cache_from(dir: &Path, url: &str) -> Option<Vec<u8>> {
    for ext in ["ttf", "otf", "ttc"] {
        let path = font_cache_path(dir, url, ext);
        if let Ok(bytes) = fs::read(path)
            && bytes.len() <= MAX_FONT_BYTES
        {
            return Some(bytes);
        }
    }
    None
}

fn write_disk_cache_to(dir: &Path, url: &str, ext: &str, bytes: &[u8]) {
    if bytes.len() > MAX_FONT_BYTES || fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = font_cache_path(dir, url, ext);
    let _ = fs::write(path, bytes);
}

fn decode_data_font_uri(input: &str) -> Option<Vec<u8>> {
    let rest = input.trim().strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(";base64,")?;
    let mime = meta.trim().to_ascii_lowercase();
    if !mime.starts_with("font/") {
        return None;
    }
    decode_base64(payload)
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let v2 = if pad2 { 0 } else { b64_val(chunk[2])? };
        let v3 = if pad3 { 0 } else { b64_val(chunk[3])? };
        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }
    Some(out)
}

const fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

// ============================================================================
// Asynchronous Image Loader (`FyreImageLoader`, `SPEC.md` §10.2)
// ============================================================================

/// Phase state for `<AsyncImage>` (`phase.empty`, `phase.success`, `phase.failure`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncImagePhase {
    Empty,
    Success(LoadedImageEntry),
    Failure(String),
}

/// Decoded image cache entry with pre-decode dimension bounds (`<= 4,096 × 4,096`)
/// and optional raw [`gpui::Image`] handle for GPU texture upload.
#[derive(Clone)]
pub struct LoadedImageEntry {
    pub url: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub downsampled: bool,
    pub bytes_len: usize,
    pub gpui_image: Option<Arc<GpuiImage>>,
}

impl std::fmt::Debug for LoadedImageEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedImageEntry")
            .field("url", &self.url)
            .field("mime_type", &self.mime_type)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("downsampled", &self.downsampled)
            .field("bytes_len", &self.bytes_len)
            .field("has_gpui_image", &self.gpui_image.is_some())
            .finish()
    }
}

impl PartialEq for LoadedImageEntry {
    fn eq(&self, other: &Self) -> bool {
        self.url == other.url
            && self.mime_type == other.mime_type
            && self.width == other.width
            && self.height == other.height
            && self.downsampled == other.downsampled
            && self.bytes_len == other.bytes_len
    }
}

impl Eq for LoadedImageEntry {}

#[derive(Debug)]
struct ImageLruState {
    capacity: usize,
    entries: HashMap<String, AsyncImagePhase>,
    order: VecDeque<String>,
    in_flight: HashSet<String>,
}

/// Bounded LRU image loader with strict [`UrlContext::Image`] sanitization, background off-UI-thread
/// fetching, `data:image/*` decoding (excluding `image/svg+xml`), and pre-decode 4,096px
/// decompression-bomb cap (`SPEC.md` §10.2).
pub struct FyreImageLoader {
    state: Arc<Mutex<ImageLruState>>,
    fetcher: Mutex<Option<Arc<dyn FyreImageResourceFetcher>>>,
    max_edge_px: u32,
}

impl Default for FyreImageLoader {
    fn default() -> Self {
        Self::new(DEFAULT_IMAGE_CACHE_CAPACITY, MAX_IMAGE_EDGE_PX)
    }
}

impl FyreImageLoader {
    #[must_use]
    pub fn new(capacity: usize, max_edge_px: u32) -> Self {
        Self {
            state: Arc::new(Mutex::new(ImageLruState {
                capacity: capacity.max(1),
                entries: HashMap::new(),
                order: VecDeque::new(),
                in_flight: HashSet::new(),
            })),
            fetcher: Mutex::new(None),
            max_edge_px: max_edge_px.max(64),
        }
    }

    pub fn set_fetcher(&self, fetcher: Arc<dyn FyreImageResourceFetcher>) {
        let mut guard = self.fetcher.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(fetcher);
    }

    /// Clears the decoded image LRU cache (invoked on `handle_memory_pressure`).
    pub fn clear_cache(&self) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.entries.clear();
        st.order.clear();
        st.in_flight.clear();
    }

    #[must_use]
    pub fn cached_count(&self) -> usize {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entries.len()
    }

    /// Directly records an image phase (useful for local bundled/showcase images or tests).
    pub fn insert_phase(&self, url: impl Into<String>, phase: AsyncImagePhase) {
        let key = url.into();
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.in_flight.remove(&key);
        insert_phase_locked(&mut st, key, phase);
    }

    /// Non-blocking UI-thread phase query: returns cached entries immediately, decodes inline
    /// raster `data:image/*;base64,...` URIs, and dispatches any remote `fetcher` work onto a
    /// background OS thread so rendering NEVER stalls on I/O (`SPEC.md` §10.2).
    pub fn resolve_phase_nonblocking(
        &self,
        node_id: FyreNodeId,
        raw_url: &str,
        diags: &mut Vec<FyreDiagnostic>,
        on_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> AsyncImagePhase {
        let Some(safe_url) = SafeAttributes::safe_url_for_context(
            node_id,
            "src",
            Some(raw_url),
            UrlContext::Image,
            diags,
        ) else {
            return AsyncImagePhase::Failure("Unsafe or invalid image URL".to_owned());
        };
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = st.entries.get(&safe_url).cloned() {
                st.order.retain(|k| k != &safe_url);
                st.order.push_back(safe_url);
                return existing;
            }
            if st.in_flight.contains(&safe_url) {
                return AsyncImagePhase::Empty;
            }
        }

        if safe_url.to_ascii_lowercase().starts_with("data:") {
            let phase = match decode_data_image_uri(&safe_url, self.max_edge_px) {
                Some(entry) => AsyncImagePhase::Success(entry),
                None => AsyncImagePhase::Failure(
                    "Invalid, disallowed, or oversized data:image payload".to_owned(),
                ),
            };
            self.insert_phase(safe_url, phase.clone());
            return phase;
        }

        let fetcher = self
            .fetcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(f) = fetcher else {
            return AsyncImagePhase::Empty;
        };

        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !st.in_flight.insert(safe_url.clone()) {
                return AsyncImagePhase::Empty;
            }
        }

        let state_arc = Arc::clone(&self.state);
        let max_edge = self.max_edge_px;
        let url_bg = safe_url;
        std::thread::spawn(move || {
            let phase = fetch_and_build_phase(f.as_ref(), &url_bg, max_edge);
            {
                let mut st =
                    state_arc.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                st.in_flight.remove(&url_bg);
                insert_phase_locked(&mut st, url_bg, phase);
            }
            if let Some(cb) = on_ready {
                cb();
            }
        });

        AsyncImagePhase::Empty
    }

    /// Queries the current phase for `url`, resolving via inline `data:` URI or the configured
    /// fetcher if not yet cached.
    pub fn resolve_phase(
        &self,
        node_id: FyreNodeId,
        raw_url: &str,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> AsyncImagePhase {
        let Some(safe_url) = SafeAttributes::safe_url_for_context(
            node_id,
            "src",
            Some(raw_url),
            UrlContext::Image,
            diags,
        ) else {
            return AsyncImagePhase::Failure("Unsafe or invalid image URL".to_owned());
        };
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = st.entries.get(&safe_url).cloned() {
                st.order.retain(|k| k != &safe_url);
                st.order.push_back(safe_url);
                return existing;
            }
        }
        if safe_url.to_ascii_lowercase().starts_with("data:") {
            let phase = match decode_data_image_uri(&safe_url, self.max_edge_px) {
                Some(entry) => AsyncImagePhase::Success(entry),
                None => AsyncImagePhase::Failure(
                    "Invalid, disallowed, or oversized data:image payload".to_owned(),
                ),
            };
            self.insert_phase(safe_url, phase.clone());
            return phase;
        }
        let fetcher = self
            .fetcher
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(f) = fetcher else {
            return AsyncImagePhase::Empty;
        };
        let phase = fetch_and_build_phase(f.as_ref(), &safe_url, self.max_edge_px);
        self.insert_phase(safe_url, phase.clone());
        phase
    }
}

fn insert_phase_locked(st: &mut ImageLruState, key: String, phase: AsyncImagePhase) {
    if st.entries.contains_key(&key) {
        st.order.retain(|k| k != &key);
    } else if st.entries.len() >= st.capacity
        && let Some(evicted) = st.order.pop_front()
    {
        st.entries.remove(&evicted);
    }
    st.order.push_back(key.clone());
    st.entries.insert(key, phase);
}

fn validate_predecode_dimensions(raw_w: u32, raw_h: u32, max_edge_px: u32) -> Result<(), String> {
    if raw_w == 0 || raw_h == 0 {
        return Err("Image has zero width or height".to_owned());
    }
    if raw_w > max_edge_px || raw_h > max_edge_px {
        return Err(format!(
            "Image dimensions {raw_w}x{raw_h} exceed pre-decode cap ({max_edge_px}x{max_edge_px})"
        ));
    }
    let max_pixels = u64::from(max_edge_px).saturating_mul(u64::from(max_edge_px));
    if u64::from(raw_w).saturating_mul(u64::from(raw_h)) > max_pixels {
        return Err(format!(
            "Image pixel area ({raw_w}x{raw_h}) exceeds pre-decode cap"
        ));
    }
    Ok(())
}

fn fetch_and_build_phase(
    fetcher: &dyn FyreImageResourceFetcher,
    safe_url: &str,
    max_edge_px: u32,
) -> AsyncImagePhase {
    match fetcher.fetch_image_data(safe_url, MAX_IMAGE_BYTES) {
        Ok(res) => {
            if res.data.len() > MAX_IMAGE_BYTES {
                return AsyncImagePhase::Failure("Image exceeded 32 MiB size cap".to_owned());
            }
            let mime = res.mime_type.unwrap_or_else(|| sniff_image_mime(&res.data).to_owned());
            if mime.eq_ignore_ascii_case("image/svg+xml") {
                return AsyncImagePhase::Failure(
                    "Rejected untrusted image/svg+xml in AsyncImage".to_owned(),
                );
            }
            let (raw_w, raw_h) = probe_image_dimensions(&res.data).unwrap_or((256, 256));
            if let Err(err) = validate_predecode_dimensions(raw_w, raw_h, max_edge_px) {
                return AsyncImagePhase::Failure(err);
            }
            let (w, h, downsampled) = clamp_dimensions(raw_w, raw_h, max_edge_px);
            let bytes_len = res.data.len();
            let gpui_image = detect_gpui_image_format(&mime, &res.data)
                .map(|fmt| Arc::new(GpuiImage::from_bytes(fmt, res.data)));
            AsyncImagePhase::Success(LoadedImageEntry {
                url: safe_url.to_owned(),
                mime_type: mime,
                width: w,
                height: h,
                downsampled,
                bytes_len,
                gpui_image,
            })
        }
        Err(err) => AsyncImagePhase::Failure(err),
    }
}

/// Decodes a safe raster `data:image/<subtype>;base64,<payload>` URI into a ready [`LoadedImageEntry`],
/// rejecting `image/svg+xml` and oversized (> `max_edge_px`) decompression bombs before decode.
#[must_use]
pub fn decode_data_image_uri(uri: &str, max_edge_px: u32) -> Option<LoadedImageEntry> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(";base64,")?;
    let mime = meta.trim().to_ascii_lowercase();
    if !matches!(
        mime.as_str(),
        "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp" | "image/bmp"
    ) {
        return None;
    }
    let bytes = decode_base64(payload)?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let (raw_w, raw_h) = probe_image_dimensions(&bytes).unwrap_or((128, 128));
    if validate_predecode_dimensions(raw_w, raw_h, max_edge_px).is_err() {
        return None;
    }
    let (w, h, downsampled) = clamp_dimensions(raw_w, raw_h, max_edge_px);
    let bytes_len = bytes.len();
    let gpui_image = detect_gpui_image_format(&mime, &bytes)
        .map(|fmt| Arc::new(GpuiImage::from_bytes(fmt, bytes)));
    Some(LoadedImageEntry {
        url: uri.to_owned(),
        mime_type: mime,
        width: w,
        height: h,
        downsampled,
        bytes_len,
        gpui_image,
    })
}

fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.len() >= 8 && bytes[0..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        "image/png"
    } else if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        "image/jpeg"
    } else if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        "image/bmp"
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

fn detect_gpui_image_format(mime: &str, bytes: &[u8]) -> Option<GpuiImageFormat> {
    if bytes.len() >= 8 && bytes[0..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        return Some(GpuiImageFormat::Png);
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some(GpuiImageFormat::Jpeg);
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return Some(GpuiImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(GpuiImageFormat::Webp);
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return Some(GpuiImageFormat::Bmp);
    }
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some(GpuiImageFormat::Png),
        "image/jpeg" | "image/jpg" => Some(GpuiImageFormat::Jpeg),
        "image/webp" => Some(GpuiImageFormat::Webp),
        "image/gif" => Some(GpuiImageFormat::Gif),
        "image/bmp" => Some(GpuiImageFormat::Bmp),
        _ => None,
    }
}

/// Clamps image dimensions proportionally so the longest edge never exceeds `max_edge` (`SPEC.md` §10.2).
#[must_use]
pub fn clamp_dimensions(w: u32, h: u32, max_edge: u32) -> (u32, u32, bool) {
    let longest = w.max(h);
    if longest <= max_edge || longest == 0 {
        (w, h, false)
    } else {
        let scale = f64::from(max_edge) / f64::from(longest);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let nw = (f64::from(w) * scale).round().max(1.0) as u32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let nh = (f64::from(h) * scale).round().max(1.0) as u32;
        (nw, nh, true)
    }
}

/// Inspects PNG, GIF, JPEG, WebP, and BMP header bytes without decoding full bitmaps
/// (prevents OOM decompression bombs before handing bytes to GPUI).
#[must_use]
pub fn probe_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // 1. PNG: 8-byte signature + IHDR chunk length/type + 4-byte width + 4-byte height
    if bytes.len() >= 24 && bytes[0..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // 2. GIF87a / GIF89a
    if bytes.len() >= 10 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    // 3. BMP (BITMAPINFOHEADER / BITMAPCOREHEADER)
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        let header_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
        if header_size >= 40 {
            let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
            let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
            return Some((w, h));
        } else if header_size == 12 {
            let w = u32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
            let h = u32::from(u16::from_le_bytes([bytes[20], bytes[21]]));
            return Some((w, h));
        }
    }
    // 4. WebP (VP8X / VP8 / VP8L)
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8X" {
            let w = 1 + (u32::from(bytes[24])
                | (u32::from(bytes[25]) << 8)
                | (u32::from(bytes[26]) << 16));
            let h = 1 + (u32::from(bytes[27])
                | (u32::from(bytes[28]) << 8)
                | (u32::from(bytes[29]) << 16));
            return Some((w, h));
        } else if chunk == b"VP8 " && bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] {
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            return Some((w, h));
        } else if chunk == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return Some((w, h));
        }
    }
    // 5. JPEG SOF0/SOF1/SOF2/SOF3 markers
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 4 <= bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if matches!(marker, 0x01 | 0xD0..=0xD8) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(
                marker,
                0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
            ) && seg_len >= 7
            {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                return Some((w, h));
            }
            i += seg_len;
        }
    }
    None
}
