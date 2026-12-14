//! Core Fyre Layer-1 bridge crate implementing VML 2.0 (`text/gpui+vml`) and VSS 1.0
//! (`text/gpui+vss` & `text/vss`) for GPUI (`gpui 0.2.2`), backed by `crane-mock` (`v0.2.0`).
//!
//! Strictly maintains **0 external crate dependencies** (`std` + `libcrane_mock.a` FFI only).

/// Canonical Fyre dialect identifier for GPUI.
pub const FYRE_DIALECT: &str = "gpui";
/// Primary VML 2.0 MIME media type for GPUI.
pub const VML_MEDIA_TYPE: &str = "text/gpui+vml";
/// Legacy VML 2.0 MIME media type alias accepted on parse.
pub const VML_LEGACY_MEDIA_TYPE: &str = "application/gpui+vml";
/// Primary VSS 1.0 MIME media type for GPUI.
pub const VSS_MEDIA_TYPE: &str = "text/gpui+vss";
/// Legacy VSS 1.0 MIME media type alias.
pub const VSS_LEGACY_MEDIA_TYPE: &str = "application/gpui+vss";
/// Shared dialect-agnostic VSS MIME media type.
pub const VSS_GENERIC_MEDIA_TYPE: &str = "text/vss";

pub mod capability;
pub(crate) mod ffi;
pub mod geometry;
pub mod json;
pub mod mock_host;
pub mod profile;
pub mod sha256;
pub mod types;
pub mod vml_parser;
pub mod vss;
pub mod wire;

/// Returns the version string reported by the linked shared Zig `crane-mock` static library.
#[must_use]
pub fn crane_mock_version() -> &'static str {
    ffi::mock_version()
}

/// Exposes `crane_mock_status` constants for tests & manifest registration validation.
pub mod status {
    pub use crate::ffi::{
        CRANE_MOCK_ERR_INTERNAL, CRANE_MOCK_ERR_INVALID_ARGUMENT,
        CRANE_MOCK_ERR_NAVIGATION_FAILED, CRANE_MOCK_ERR_NO_SUCH_TAB,
        CRANE_MOCK_ERR_OUT_OF_MEMORY, CRANE_MOCK_ERR_PARSE_FAILED, CRANE_MOCK_ERR_SHUTDOWN,
        CRANE_MOCK_OK,
    };
}

pub use capability::FyreCapabilityProvider;
pub use geometry::{
    FyreCssEnv, FyreRect, FyreScrollMetrics, FyreViewportMetrics, GeometrySnapshot,
};
pub use json::{JsonValue, map_to_json, write_json_string};
pub use mock_host::{
    CapabilityHookFn, FyreHost, FyreHostEvent, FyreRouteResponse, LocalVmlMockHost,
    NativeFunctionHookFn, ProgrammaticMockHost,
};
pub use profile::{
    FyreClientProfile, FyreColorScheme, FyreContrast, FyreDesktopTarget, FyreGpuBackend,
    FyreLayoutDirection, parse_accept_header,
};
pub use sha256::{sha256_bytes, sha256_hex};
pub use types::{
    FyreConnectionState, FyreConsoleLevel, FyreConsoleMessage, FyreControlState,
    FyreControlStateSchema, FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic,
    FyreDiagnosticLog, FyreDiagnosticObserver, FyreDiagnosticSeverity, FyreDialectManifest,
    FyreDialogKind, FyreDialogRequest, FyreDialogResponse, FyreElementDefinitionSpec,
    FyreFontDisplay, FyreFontFacePayload, FyreFontStyle, FyreImePhase, FyreInputEvent,
    FyreInteractionStates, FyreLifecyclePresentation, FyreLifecycleTemplate,
    FyreLifecycleTemplateKind, FyreLifecycleTemplateStore, FyreLifecycleTemplateTier,
    FyreMemoryPressureLevel, FyreNavigationEvent, FyreNavigationKind, FyreNodeId, FyreNodeKind,
    FyrePresentationHint, FyreReachabilityState, FyreScrollAnchor, FyreSubtreeNode, FyreTabId,
    FyreUserPreferences, LIFECYCLE_CACHE_SCHEMA_VERSION, MAX_DIAGNOSTIC_DEDUPE_KEYS,
    MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN, MAX_LIFECYCLE_CACHED_ORIGINS, RenderCommit, RenderOp,
    diag_codes, validate_custom_event_json,
};
pub use vml_parser::{
    LocalVmlParser, MAX_VML_NESTING_DEPTH, ParsedVmlDocument, VmlHeadMetadata,
    VmlInlineStyleSheet, VmlMetaTag, VmlParseError, VmlStylesheetLink,
};
pub use vss::{
    FyreDialectCapabilities, GPUI_BUILTIN_MODIFIERS, LocalVssEngine, LocalVssParser,
    MAX_IMPORT_DEPTH, MAX_NESTING_DEPTH, MAX_STYLESHEET_BYTES, MAX_VAR_EXPANDED_BYTES,
    MAX_VAR_EXPANSION_DEPTH, VssCompiledStylesheetSet, VssCustomProperty, VssInlineStyle,
    VssInternedDiff, VssLoadedStylesheet, VssParsedStylesheet, VssResolutionResult,
    VssRuleStatement, VssStylesheetSource,
};
