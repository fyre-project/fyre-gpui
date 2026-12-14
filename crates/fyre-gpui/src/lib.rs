//! Fyre Layer-2 native GPUI runtime (`text/gpui+vml` · `text/gpui+vss` · `text/vss`).
//!
//! Renders VML 2.0 documents, atomic `RenderCommit` diffs, and VSS 1.0 stylesheets into
//! composable GPU-accelerated GPUI element trees (`gpui::div`, `gpui::img`, `gpui::svg`,
//! `gpui::canvas`, `gpui::uniform_list`, `FocusHandle`, `ScrollHandle`).

pub mod assets;
pub mod capabilities;
pub mod controls;
#[cfg(debug_assertions)]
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

pub use assets::FyreAssetSource;
pub use capabilities::{
    CAP_CLIPBOARD, CAP_FILE_PICKER, CAP_SHARE, ClipboardBackend, FilePickerBackend,
    FyreCapabilityRegistry, GpuiCapabilityAction, GpuiClipboardCapability,
    GpuiFilePickerCapability, GpuiShareCapability, InMemoryClipboardBackend,
    InjectableFilePickerBackend, RecordingShareBackend, ShareBackend, SharePayload,
};
pub use controls::{
    FyreCopy, FyreCut, FyrePaste, FyreSelectAll, SliderDragState, TextInputState, edit_actions,
    slider_value_from_x,
};
#[cfg(debug_assertions)]
pub use devtools::{DevToolsServer, FyreDiagnosticsOverlay, FyreNodeHighlightOverlay};
pub use engine::{EngineRenderParts, FyreEngine, FyreTabSession};
pub use media::{
    AsyncImagePhase, DEFAULT_IMAGE_CACHE_CAPACITY, FetchedFontResource, FetchedImageResource,
    FontLoadOutcome, FyreFontRegistry, FyreFontResourceFetcher, FyreImageLoader,
    FyreImageResourceFetcher, LoadedImageEntry, MAX_FONT_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_EDGE_PX,
    RegisteredFontFace, clamp_dimensions, decode_data_image_uri, probe_image_dimensions,
};
pub use modifiers::{
    AlignItemsVal, CustomModifierEntry, CustomModifierHandler, GpuiLength, GpuiModifierParser,
    GpuiResolvedStyle, JustifyVal, MAX_AST_NODES, MAX_EXPR_DEPTH, MAX_MODIFIERS_PER_NODE,
    MAX_PARSE_ISSUES, MAX_STYLE_BYTES, MODIFIER_LRU_CAPACITY, ModifierArg, ModifierCall,
    ModifierContextKind, ObjectFitVal, OverflowVal, ParsedModifierChain, ShadowPreset,
    TextAlignVal, builtin_modifier_context, builtin_modifier_names, is_builtin_modifier_name,
    parse_color_arg, parse_color_str, parse_length_arg, resolve_platform_font_family,
    supports_probe_statement,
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
    FyreRenderCallbacks, FyreRootView, GpuiHandleCache, GpuiThemePalette, MAX_TABLE_COLUMNS,
    render_tab_tree, window_appearance_to_color_scheme,
};
pub use safe_attributes::{AriaChecked, AriaLive, SafeAttributes, WaiAriaMetadata};
pub use store::{
    CommitApplyResult, FyreNode, FyreNodeSnapshot, FyreNodeStore, PendingScrollRequest,
};

pub use fyre_bridge;
