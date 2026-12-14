//! GPU-accelerated desktop client capability profile and RFC 9110 `Accept` negotiation
//! for `text/gpui+vml`, delegating header parsing and formatting to `crane-mock`.

use std::collections::BTreeMap;
use std::env;

use crate::ffi;
use crate::wire::{WireClientProfile, WireReader, encode_client_profile};
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE};

/// Desktop operating system target negotiated in `Accept: text/gpui+vml; target=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreDesktopTarget {
    /// macOS desktop target (Apple Silicon / Intel, Metal GPU backend).
    #[default]
    Macos,
    /// Linux desktop target (Wayland / X11, Vulkan GPU backend).
    Linux,
    /// Windows desktop target (Win32, DirectX 12 GPU backend).
    Windows,
}

impl FyreDesktopTarget {
    /// Returns the canonical lowercase RFC 9110 wire token.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Windows => "windows",
        }
    }

    /// Parses a wire token into a [`FyreDesktopTarget`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "macos" | "darwin" | "osx" => Some(Self::Macos),
            "linux" | "wayland" | "x11" => Some(Self::Linux),
            "windows" | "win32" | "win" => Some(Self::Windows),
            _ => None,
        }
    }

    /// Detects the active desktop target from compile-time `std::env::consts::OS`.
    #[must_use]
    pub fn detect_host() -> Self {
        match env::consts::OS {
            "linux" => Self::Linux,
            "windows" => Self::Windows,
            _ => Self::Macos,
        }
    }

    /// Returns the native GPU backend normally paired with this OS target.
    #[must_use]
    pub const fn default_gpu(self) -> FyreGpuBackend {
        match self {
            Self::Macos => FyreGpuBackend::Metal,
            Self::Linux => FyreGpuBackend::Vulkan,
            Self::Windows => FyreGpuBackend::Dx12,
        }
    }
}

/// GPU rendering backend negotiated via `gpu=metal|vulkan|dx12`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreGpuBackend {
    /// Apple Metal (macOS native GPUI backend).
    #[default]
    Metal,
    /// Vulkan (Linux Blade/GPUI backend).
    Vulkan,
    /// DirectX 12 (Windows GPUI backend).
    Dx12,
}

impl FyreGpuBackend {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metal => "metal",
            Self::Vulkan => "vulkan",
            Self::Dx12 => "dx12",
        }
    }

    /// Parses a wire value into a [`FyreGpuBackend`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "metal" => Some(Self::Metal),
            "vulkan" | "vk" => Some(Self::Vulkan),
            "dx12" | "d3d12" | "directx12" => Some(Self::Dx12),
            _ => None,
        }
    }
}

/// Color scheme preference negotiated via `color-scheme=dark|light`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreColorScheme {
    /// Dark desktop appearance.
    #[default]
    Dark,
    /// Light desktop appearance.
    Light,
}

impl FyreColorScheme {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    /// Parses a wire value into a [`FyreColorScheme`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::Dark),
            "light" => Some(Self::Light),
            _ => None,
        }
    }
}

/// Contrast preference negotiated via `contrast=standard|increased`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreContrast {
    /// Standard system contrast.
    #[default]
    Standard,
    /// Increased / high accessibility contrast.
    Increased,
}

impl FyreContrast {
    /// Returns the canonical lowercase wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Increased => "increased",
        }
    }

    /// Parses a wire value into a [`FyreContrast`].
    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "normal" | "no-preference" => Some(Self::Standard),
            "increased" | "high" | "more" => Some(Self::Increased),
            _ => None,
        }
    }
}

/// Layout writing direction negotiated via `dir=ltr|rtl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreLayoutDirection {
    #[default]
    Ltr,
    Rtl,
}

impl FyreLayoutDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ltr" => Some(Self::Ltr),
            "rtl" => Some(Self::Rtl),
            _ => None,
        }
    }
}

/// GPU-Accelerated Composable Desktop GUI client capability profile serialized into RFC 9110
/// `Accept: text/gpui+vml; ...` and evaluated by VSS `@media (...)` queries.
#[derive(Debug, Clone, PartialEq)]
pub struct FyreClientProfile {
    /// Active VML/VSS dialect identifier (always `"gpui"`).
    pub dialect: String,
    /// Desktop OS target (`macos` | `linux` | `windows`).
    pub target: FyreDesktopTarget,
    /// Active GPU backend (`metal` | `vulkan` | `dx12`).
    pub gpu: FyreGpuBackend,
    /// Display backing scale factor / DPR (e.g., `2.0`, `1.0`).
    pub scale: f64,
    /// Display refresh rate in Hz (e.g., `120`, `60`).
    pub refresh_rate: u16,
    /// Logical viewport width in pixels.
    pub width: u32,
    /// Logical viewport height in pixels.
    pub height: u32,
    /// Color scheme polarity (`dark` | `light`).
    pub color_scheme: FyreColorScheme,
    /// Accessibility contrast preference (`standard` | `increased`).
    pub contrast: FyreContrast,
    /// Accessibility reduced motion preference.
    pub reduced_motion: bool,
    /// Primary input modality (`pointer`).
    pub input: String,
    /// BCP 47 locale tag (e.g., `"en-US"`).
    pub locale: String,
    /// Layout direction (`ltr` | `rtl`).
    pub dir: FyreLayoutDirection,
    /// OS version identifier (`<major>.<minor>`).
    pub os: String,
}

impl Default for FyreClientProfile {
    fn default() -> Self {
        let target = FyreDesktopTarget::detect_host();
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target,
            gpu: target.default_gpu(),
            scale: 2.0,
            refresh_rate: 120,
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: "pointer".to_owned(),
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: default_os_version(target).to_owned(),
        }
    }
}

impl FyreClientProfile {
    /// Preset for macOS Apple Silicon (Metal · 2.0x HiDPI · 120 Hz · 1280×800).
    #[must_use]
    pub fn gpui_macos_default() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target: FyreDesktopTarget::Macos,
            gpu: FyreGpuBackend::Metal,
            scale: 2.0,
            refresh_rate: 120,
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: "pointer".to_owned(),
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "15.0".to_owned(),
        }
    }

    /// Preset for Linux desktop (Vulkan · 1.5x · 144 Hz · 1440×900).
    #[must_use]
    pub fn gpui_linux_vulkan() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target: FyreDesktopTarget::Linux,
            gpu: FyreGpuBackend::Vulkan,
            scale: 1.5,
            refresh_rate: 144,
            width: 1440,
            height: 900,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: "pointer".to_owned(),
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "6.8".to_owned(),
        }
    }

    /// Preset for Windows desktop (DX12 · 1.25x · 60 Hz · 1280×800).
    #[must_use]
    pub fn gpui_windows_dx12() -> Self {
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target: FyreDesktopTarget::Windows,
            gpu: FyreGpuBackend::Dx12,
            scale: 1.25,
            refresh_rate: 60,
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: "pointer".to_owned(),
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "11.0".to_owned(),
        }
    }

    /// Detects a GPU desktop client profile from the host environment and window size.
    #[must_use]
    pub fn detect_from_env(width: u32, height: u32, scale: f64, refresh_rate: u16) -> Self {
        let target = FyreDesktopTarget::detect_host();
        let raw_locale = env::var("LC_ALL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| env::var("LANG").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "en_US.UTF-8".to_owned());
        let locale = normalize_locale(&raw_locale);
        let color_scheme = env::var("FYRE_COLOR_SCHEME")
            .ok()
            .and_then(|v| FyreColorScheme::from_wire(&v))
            .unwrap_or(FyreColorScheme::Dark);
        let contrast = env::var("FYRE_CONTRAST")
            .ok()
            .and_then(|v| FyreContrast::from_wire(&v))
            .unwrap_or(FyreContrast::Standard);
        let reduced_motion = env::var("REDUCED_MOTION")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let dir = if locale.starts_with("ar") || locale.starts_with("he") {
            FyreLayoutDirection::Rtl
        } else {
            FyreLayoutDirection::Ltr
        };
        let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };

        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target,
            gpu: target.default_gpu(),
            scale: safe_scale,
            refresh_rate: refresh_rate.max(30),
            width: width.max(320),
            height: height.max(240),
            color_scheme,
            contrast,
            reduced_motion,
            input: "pointer".to_owned(),
            locale,
            dir,
            os: default_os_version(target).to_owned(),
        }
    }

    /// Formats `scale` concisely for RFC 9110 `Accept` (`2` instead of `2.0`, `1.5` stays `1.5`).
    #[must_use]
    pub fn scale_token(&self) -> String {
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return "1".to_owned();
        }
        if (self.scale.fract()).abs() < 1e-6 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let whole = self.scale.round() as u32;
            whole.to_string()
        } else {
            format!("{:.2}", self.scale)
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        }
    }

    /// Emits an RFC 9110 `Accept` header value negotiating `text/gpui+vml` with all desktop GPU
    /// profile parameters via `crane_accept_format`.
    #[must_use]
    pub fn accept_header(&self) -> String {
        let wire = WireClientProfile::from_fyre(self);
        let bytes = encode_client_profile(&wire);
        ffi::accept_format(&bytes).unwrap_or_else(|_| VML_MEDIA_TYPE.to_owned())
    }

    /// Parses an RFC 9110 `Accept` header containing `text/gpui+vml` or legacy
    /// `application/gpui+vml` via `crane_accept_parse_detailed`.
    #[must_use]
    pub fn parse_accept_header(header: &str) -> Option<Self> {
        let (owned_wire, _quality) = ffi::accept_parse_detailed(header, FYRE_DIALECT)?;
        let mut reader = WireReader::new(owned_wire.as_slice());
        let wire = reader.read_client_profile().ok()?;
        Some(Self::from_wire_profile(&wire))
    }

    /// Parses an RFC 9110 `Accept` header and also returns the negotiated `q` quality factor.
    #[must_use]
    pub fn parse_accept_header_detailed(header: &str) -> Option<(Self, f64)> {
        let (owned_wire, quality) = ffi::accept_parse_detailed(header, FYRE_DIALECT)?;
        let mut reader = WireReader::new(owned_wire.as_slice());
        let wire = reader.read_client_profile().ok()?;
        Some((Self::from_wire_profile(&wire), quality))
    }

    /// Converts a decoded `crane-mock` [`WireClientProfile`] into a desktop GPU [`FyreClientProfile`].
    #[must_use]
    pub(crate) fn from_wire_profile(wire: &WireClientProfile) -> Self {
        let params: BTreeMap<&str, &str> = wire
            .params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let mut profile = Self::default();
        if let Some(target) = params.get("target").and_then(|v| FyreDesktopTarget::from_wire(v)) {
            profile.target = target;
            profile.gpu = target.default_gpu();
            profile.os = default_os_version(target).to_owned();
        }
        if let Some(gpu) = params.get("gpu").and_then(|v| FyreGpuBackend::from_wire(v)) {
            profile.gpu = gpu;
        }
        if let Some(scale) = params
            .get("scale")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            profile.scale = scale;
        }
        if let Some(rr) = params.get("refresh-rate").and_then(|v| v.trim().parse::<u16>().ok()) {
            profile.refresh_rate = rr;
        }
        if let Some(w) = params.get("width").and_then(|v| v.trim().parse::<u32>().ok()) {
            profile.width = w;
        }
        if let Some(h) = params.get("height").and_then(|v| v.trim().parse::<u32>().ok()) {
            profile.height = h;
        }
        if let Some(scheme) = params.get("color-scheme").and_then(|v| FyreColorScheme::from_wire(v)) {
            profile.color_scheme = scheme;
        }
        if let Some(contrast) = params.get("contrast").and_then(|v| FyreContrast::from_wire(v)) {
            profile.contrast = contrast;
        }
        if let Some(rm) = params.get("reduced-motion").and_then(|v| parse_bool_token(v)) {
            profile.reduced_motion = rm;
        }
        if let Some(input) = params.get("input").filter(|v| !v.trim().is_empty()) {
            profile.input = (*input).to_owned();
        }
        if let Some(locale) = params.get("locale").filter(|v| !v.trim().is_empty()) {
            profile.locale = (*locale).to_owned();
        }
        if let Some(dir) = params.get("dir").and_then(|v| FyreLayoutDirection::from_wire(v)) {
            profile.dir = dir;
        }
        if let Some(os) = params.get("os").filter(|v| !v.trim().is_empty()) {
            profile.os = (*os).to_owned();
        }
        profile
    }
}

/// Top-level convenience wrapper for [`FyreClientProfile::parse_accept_header`].
#[must_use]
pub fn parse_accept_header(header: &str) -> Option<FyreClientProfile> {
    FyreClientProfile::parse_accept_header(header)
}

const fn default_os_version(target: FyreDesktopTarget) -> &'static str {
    match target {
        FyreDesktopTarget::Macos => "15.0",
        FyreDesktopTarget::Linux => "6.12",
        FyreDesktopTarget::Windows => "11.0",
    }
}

fn parse_bool_token(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn normalize_locale(raw: &str) -> String {
    let base = raw
        .split('.')
        .next()
        .unwrap_or(raw)
        .split('@')
        .next()
        .unwrap_or(raw)
        .trim();
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        "en-US".to_owned()
    } else {
        base.replace('_', "-")
    }
}
