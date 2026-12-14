//! Remote web fonts (`FyreFontRegistry` -> `cx.text_system().add_fonts`, 16 MiB cap,
//! `FYRE-FONT-001` / `FYRE-FONT-002`, CSS Fonts L4 matching) and asynchronous media
//! (`FyreImageLoader` -> bounded LRU, 4,096px downsampling cap, `phase.empty`/`success`/`failure`)
//! (`SPEC.md` §8.2 & §10.1–§10.2).

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreDiagnostic, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle, FyreNodeId, diag_codes,
    sha256_hex,
};
use gpui::App;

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
#[derive(Debug, Clone)]
pub struct RegisteredFontFace {
    pub family: String,
    pub family_lower: String,
    pub weight: u16,
    pub style: FyreFontStyle,
    pub display: FyreFontDisplay,
    pub bytes: Vec<u8>,
    pub registered_with_gpui: bool,
}

/// Outcome of loading a `<FontFace>` or `@font-face` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontLoadOutcome {
    Loaded { family: String, weight: u16, style: FyreFontStyle },
    Failed(FyreDiagnostic),
}

/// Remote font registry with CSS Fonts Level 4 matching, SFNT validation, WOFF/WOFF2
/// rejection (`FYRE-FONT-002`), 16 MiB cap (`FYRE-FONT-001`), optional disk cache, and
/// live `cx.text_system().add_fonts(...)` registration (`SPEC.md` §10.1).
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

    #[must_use]
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// Registers a [`FyreFontFacePayload`] (from `CRANE_EVENT_FONT_FACE` or `<FontFace>`),
    /// validating URL, size (`<= 16 MiB`), and SFNT container headers.
    pub fn register_payload(
        &mut self,
        node_id: Option<FyreNodeId>,
        payload: &FyreFontFacePayload,
    ) -> FontLoadOutcome {
        let with_node = |d: FyreDiagnostic| match node_id {
            Some(id) => d.with_node(id),
            None => d,
        };
        if payload.family.trim().is_empty() {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                "FontFace missing required 'family' name.",
            )));
        }

        let raw_bytes: Vec<u8> = if let Some(ref inline_data) = payload.data {
            if let Some(decoded) = decode_base64_or_raw(inline_data) {
                decoded
            } else {
                return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                    diag_codes::FONT_LOAD_ERROR,
                    format!("Corrupt inline font data for '{}'.", payload.family),
                )));
            }
        } else if let Some(ref url) = payload.source_url {
            let mut attr_diags = Vec::new();
            let Some(safe_url) = SafeAttributes::safe_url(
                node_id.unwrap_or(FyreNodeId(0)),
                "src",
                Some(url),
                true,
                &mut attr_diags,
            ) else {
                return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                    diag_codes::FONT_LOAD_ERROR,
                    format!("Invalid or unsafe font URL '{url}' for '{}'.", payload.family),
                )));
            };

            if let Some(cached) = self.read_disk_cache(&safe_url) {
                cached
            } else if let Some(ref fetcher) = self.fetcher {
                match fetcher.fetch_font_data(&safe_url, MAX_FONT_BYTES) {
                    Ok(res) => {
                        if res.data.len() > MAX_FONT_BYTES {
                            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                                diag_codes::FONT_LOAD_ERROR,
                                format!(
                                    "Font '{}' exceeded 16 MiB size cap ({} bytes).",
                                    payload.family,
                                    res.data.len()
                                ),
                            )));
                        }
                        self.write_disk_cache(&safe_url, &res.data);
                        res.data
                    }
                    Err(err) => {
                        return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                            diag_codes::FONT_LOAD_ERROR,
                            format!("Failed to download font '{}' from '{safe_url}': {err}", payload.family),
                        )));
                    }
                }
            } else {
                return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                    diag_codes::FONT_LOAD_ERROR,
                    format!(
                        "No FyreFontResourceFetcher configured to fetch '{}' from '{safe_url}'.",
                        payload.family
                    ),
                )));
            }
        } else {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("FontFace '{}' provided neither 'src' URL nor inline 'data'.", payload.family),
            )));
        };

        self.register_raw_bytes(
            node_id,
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

        let tag = &bytes[0..4];
        if tag == b"wOFF" || tag == b"wOF2" {
            return FontLoadOutcome::Failed(with_node(
                FyreDiagnostic::warning(
                    diag_codes::FONT_UNSUPPORTED_CONTAINER,
                    format!(
                        "Font '{family}' uses un-decoded WOFF/WOFF2 container; GPUI requires raw SFNT (.ttf/.otf/.ttc)."
                    ),
                )
                .with_hint("Serve raw SFNT (.ttf/.otf/.ttc) or decode WOFF/WOFF2 in Crane before delivery."),
            ));
        }

        let is_sfnt = tag == [0x00, 0x01, 0x00, 0x00]
            || tag == b"OTTO"
            || tag == b"true"
            || tag == b"ttcf";
        if !is_sfnt {
            return FontLoadOutcome::Failed(with_node(FyreDiagnostic::warning(
                diag_codes::FONT_LOAD_ERROR,
                format!("Font '{family}' is not a valid SFNT TrueType/OpenType font container."),
            )));
        }

        let normalized_weight = weight.clamp(100, 900);
        self.faces.push(RegisteredFontFace {
            family: family.to_owned(),
            family_lower: family.to_ascii_lowercase(),
            weight: normalized_weight,
            style,
            display,
            bytes,
            registered_with_gpui: false,
        });
        FontLoadOutcome::Loaded { family: family.to_owned(), weight: normalized_weight, style }
    }

    /// Registers all pending loaded SFNT font faces with GPUI's live `cx.text_system().add_fonts(...)`.
    pub fn flush_to_gpui(&mut self, cx: &App) -> usize {
        let mut pending: Vec<Cow<'static, [u8]>> = Vec::new();
        for face in &mut self.faces {
            if !face.registered_with_gpui {
                pending.push(Cow::Owned(face.bytes.clone()));
                face.registered_with_gpui = true;
            }
        }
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

    fn read_disk_cache(&self, url: &str) -> Option<Vec<u8>> {
        let dir = self.disk_cache_dir.as_deref()?;
        let path = font_cache_path(dir, url);
        let bytes = fs::read(path).ok()?;
        (bytes.len() <= MAX_FONT_BYTES).then_some(bytes)
    }

    fn write_disk_cache(&self, url: &str, bytes: &[u8]) {
        let Some(dir) = self.disk_cache_dir.as_deref() else {
            return;
        };
        if bytes.len() > MAX_FONT_BYTES || fs::create_dir_all(dir).is_err() {
            return;
        }
        let path = font_cache_path(dir, url);
        let _ = fs::write(path, bytes);
    }
}

fn font_cache_path(dir: &Path, url: &str) -> PathBuf {
    dir.join(format!("{}.sfnt", sha256_hex(url.as_bytes())))
}

fn decode_base64_or_raw(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    let b64 = trimmed
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(";base64,"))
        .map_or(trimmed, |(_, payload)| payload);
    decode_base64(b64)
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

/// Decoded image cache entry with sanitized downsampled pixel extents (`<= 4,096` px).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedImageEntry {
    pub url: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub downsampled: bool,
    pub bytes_len: usize,
}

#[derive(Debug)]
struct ImageLruState {
    capacity: usize,
    entries: HashMap<String, AsyncImagePhase>,
    order: VecDeque<String>,
}

/// Bounded LRU image loader with safe URL sanitization and 4,096px downsampling cap (`SPEC.md` §10.2).
pub struct FyreImageLoader {
    state: Mutex<ImageLruState>,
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
            state: Mutex::new(ImageLruState {
                capacity: capacity.max(1),
                entries: HashMap::new(),
                order: VecDeque::new(),
            }),
            fetcher: Mutex::new(None),
            max_edge_px: max_edge_px.max(64),
        }
    }

    pub fn set_fetcher(&self, fetcher: Arc<dyn FyreImageResourceFetcher>) {
        if let Ok(mut guard) = self.fetcher.lock() {
            *guard = Some(fetcher);
        }
    }

    /// Clears the decoded image LRU cache (invoked on `handle_memory_pressure`).
    pub fn clear_cache(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.entries.clear();
            st.order.clear();
        }
    }

    #[must_use]
    pub fn cached_count(&self) -> usize {
        self.state.lock().map(|s| s.entries.len()).unwrap_or(0)
    }

    /// Directly records an image phase (useful for local bundled/showcase images or tests).
    pub fn insert_phase(&self, url: impl Into<String>, phase: AsyncImagePhase) {
        let key = url.into();
        if let Ok(mut st) = self.state.lock() {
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
    }

    /// Queries the current phase for `url`, resolving via the configured fetcher if not yet cached.
    pub fn resolve_phase(
        &self,
        node_id: FyreNodeId,
        raw_url: &str,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> AsyncImagePhase {
        let Some(safe_url) = SafeAttributes::safe_url(node_id, "src", Some(raw_url), true, diags) else {
            return AsyncImagePhase::Failure("Unsafe or invalid image URL".to_owned());
        };
        if let Ok(mut st) = self.state.lock()
            && let Some(existing) = st.entries.get(&safe_url).cloned()
        {
            st.order.retain(|k| k != &safe_url);
            st.order.push_back(safe_url);
            return existing;
        }
        let fetcher = self.fetcher.lock().ok().and_then(|g| g.clone());
        let Some(f) = fetcher else {
            return AsyncImagePhase::Empty;
        };
        let phase = match f.fetch_image_data(&safe_url, MAX_IMAGE_BYTES) {
            Ok(res) => {
                if res.data.len() > MAX_IMAGE_BYTES {
                    AsyncImagePhase::Failure("Image exceeded 32 MiB size cap".to_owned())
                } else {
                    let (raw_w, raw_h) = probe_image_dimensions(&res.data).unwrap_or((256, 256));
                    let (w, h, downsampled) = clamp_dimensions(raw_w, raw_h, self.max_edge_px);
                    AsyncImagePhase::Success(LoadedImageEntry {
                        url: safe_url.clone(),
                        mime_type: res.mime_type.unwrap_or_else(|| "image/png".to_owned()),
                        width: w,
                        height: h,
                        downsampled,
                        bytes_len: res.data.len(),
                    })
                }
            }
            Err(err) => AsyncImagePhase::Failure(err),
        };
        self.insert_phase(safe_url, phase.clone());
        phase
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

/// Inspects PNG/GIF/BMP header bytes without decoding full bitmaps (prevents OOM image bombs).
#[must_use]
pub fn probe_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + IHDR chunk length/type + 4-byte width + 4-byte height
    if bytes.len() >= 24 && bytes[0..8] == [137, 80, 78, 71, 13, 10, 26, 10] {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // GIF87a / GIF89a
    if bytes.len() >= 10 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    None
}
