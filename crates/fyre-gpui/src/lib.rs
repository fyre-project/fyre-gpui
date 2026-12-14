//! Fyre Layer-2 native GPUI runtime (`text/gpui+vml` · `text/gpui+vss` · `text/vss`).
//!
//! Renders VML 2.1.0 documents, atomic `RenderCommit` diffs, and VSS 1.1.0 stylesheets into
//! composable GPU-accelerated GPUI element trees (`gpui::div`, `gpui::img`, `gpui::svg`,
//! `gpui::canvas`, `gpui::uniform_list`, `FocusHandle`, `ScrollHandle`) with strict
//! unidirectional data flow (`SPEC.md` v1.2.0).

use fyre_bridge::{FyreClientProfile, FyreGpuBackend, FyreTarget};

pub mod assets;
pub mod capabilities;
pub mod controls;
#[cfg(all(debug_assertions, not(doctest)))]
pub mod devtools;
pub mod engine;
pub mod media;
pub mod media_shapes;
pub mod modifiers;
pub mod navigation;
pub mod registry;
pub mod renderer;
pub mod safe_attributes;
pub mod store;

/// Canonical Fyre dialect identifier for GPUI (`SPEC.md` §1.2).
pub const FYRE_DIALECT: &str = "gpui";
/// Canonical VML 2.1.0 media type for the GPUI dialect (`SPEC.md` §1.2).
pub const VML_MEDIA_TYPE: &str = "text/gpui+vml";
/// Legacy VML media type accepted during content negotiation (`SPEC.md` §1.2).
pub const VML_LEGACY_MEDIA_TYPE: &str = "text/vml+gpui";
/// Canonical dialect-specific VSS 1.1.0 media type for GPUI (`SPEC.md` §1.2).
pub const VSS_MEDIA_TYPE: &str = "text/gpui+vss";
/// Legacy VSS media type accepted during content negotiation (`SPEC.md` §1.2).
pub const VSS_LEGACY_MEDIA_TYPE: &str = "text/vss+gpui";
/// Generic dialect-agnostic VSS 1.1.0 media type (`SPEC.md` §1.2).
pub const VSS_GENERIC_MEDIA_TYPE: &str = fyre_bridge::VSS_GENERIC_MEDIA_TYPE;

/// Constructs the default macOS Metal GPUI [`FyreClientProfile`].
#[must_use]
pub fn gpui_macos_profile() -> FyreClientProfile {
    let mut profile = FyreClientProfile::new(FYRE_DIALECT);
    profile.target = FyreTarget::Macos;
    profile.scale = 2.0;
    profile.gpu = Some(FyreGpuBackend::Metal);
    profile.refresh_rate = Some(120);
    profile
}

/// Constructs a Linux Vulkan GPUI [`FyreClientProfile`].
#[must_use]
pub fn gpui_linux_vulkan_profile() -> FyreClientProfile {
    let mut profile = FyreClientProfile::new(FYRE_DIALECT);
    profile.target = FyreTarget::Linux;
    profile.scale = 1.0;
    profile.gpu = Some(FyreGpuBackend::Vulkan);
    profile.refresh_rate = Some(60);
    profile
}

/// Constructs a Windows DirectX 12 GPUI [`FyreClientProfile`].
#[must_use]
pub fn gpui_windows_dx12_profile() -> FyreClientProfile {
    let mut profile = FyreClientProfile::new(FYRE_DIALECT);
    profile.target = FyreTarget::Windows;
    profile.scale = 1.0;
    profile.gpu = Some(FyreGpuBackend::Dx12);
    profile.refresh_rate = Some(60);
    profile
}

pub use assets::FyreAssetSource;
pub use capabilities::{
    CAP_CLIPBOARD, CAP_FILE_PICKER, CAP_SHARE, ClipboardBackend, FilePickerBackend,
    FilePickerEntry, FilePickerOutcome, FilePickerState, FyreCapabilityRegistry,
    GpuiCapabilityAction, GpuiClipboardCapability, GpuiFilePickerCapability, GpuiShareCapability,
    InMemoryClipboardBackend, InjectableFilePickerBackend, RecordingShareBackend, ShareBackend,
    SharePayload, flush_gpui_actions_list,
};
pub use controls::{
    FyreCopy, FyreCut, FyrePaste, FyreSelectAll, SliderDragState, TextInputState, edit_actions,
    slider_value_from_x,
};
#[cfg(all(debug_assertions, not(doctest)))]
pub use devtools::{DevToolsServer, FyreDiagnosticsOverlay, FyreNodeHighlightOverlay};
pub use engine::{EngineRenderParts, FyreEngine, FyreTabSession, PendingGpuiSideEffects};
pub use media::{
    AsyncImagePhase, DEFAULT_IMAGE_CACHE_CAPACITY, FetchedFontResource, FetchedImageResource,
    FontLoadOutcome, FyreFontRegistry, FyreFontResourceFetcher, FyreImageLoader,
    FyreImageResourceFetcher, LoadedImageEntry, MAX_FONT_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_EDGE_PX,
    RegisteredFontFace, clamp_dimensions, decode_data_image_uri, probe_image_dimensions,
};
pub use modifiers::{
    AlignItemsVal, CustomModifierEntry, CustomModifierHandler, GPUI_BUILTIN_MODIFIERS, GpuiLength,
    GpuiModifierParser, GpuiResolvedStyle, JustifyVal, MAX_AST_NODES, MAX_EXPR_DEPTH,
    MAX_MODIFIERS_PER_NODE, MAX_PARSE_ISSUES, MAX_STYLE_BYTES, MODIFIER_LRU_CAPACITY, ModifierArg,
    ModifierCall, ModifierContextKind, ObjectFitVal, OverflowVal, ParsedModifierChain,
    ShadowPreset, TextAlignVal, builtin_modifier_context, builtin_modifier_names,
    is_builtin_modifier_name, parse_color_arg, parse_color_str, parse_length_arg,
    resolve_platform_font_family, supports_probe_statement,
};
pub use navigation::{
    ActiveModalPresentation, FyreDeepLinkConfiguration, FyreDeepLinkRouter,
    FyreReachabilityMonitor, FyreRestorableSessionState, FyreWindowCoordinator,
    MAX_FROZEN_SNAPSHOTS, MAX_HISTORY_DELTA, MAX_RESTORABLE_STATE_BYTES, NavigationCoordinator,
    NavigationEntry, NavigationErrorBanner, RESTORABLE_STATE_SCHEMA_VERSION,
};
pub use registry::{
    CustomViewBuilder, CustomViewContext, FyreElementRegistry, NativeFunctionHandler,
    RESERVED_ENVELOPE_TAGS, TagLookupResult, ThrowingViewBuilder, builtin_gpui_element_specs,
};
pub use renderer::{
    FyreRenderCallbacks, FyreRootView, GpuiHandleCache, GpuiThemePalette, MAX_GPUI_RENDER_DEPTH,
    MAX_TABLE_COLUMNS, UniformListVirtualizationStats, render_tab_tree,
    window_appearance_to_color_scheme,
};
pub use safe_attributes::{
    AriaChecked, AriaLive, FyreAccessibilityNode, FyreAccessibilityTree, FyreLiveAnnouncement,
    SafeAttributes, WaiAriaMetadata,
};
pub use store::{
    CommitApplyResult, FyreNode, FyreNodeSnapshot, FyreNodeStore, PendingScrollRequest,
};

pub use fyre_bridge;
