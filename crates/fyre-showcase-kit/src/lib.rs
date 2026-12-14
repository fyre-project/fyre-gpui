//! Layer-4 interactive 16-route Fyre GPUI Showcase Kit (`SPEC.md` §12).

pub mod controller;
pub mod fixtures;
pub mod routes;
pub mod view;
pub mod vss_fixtures;

pub use controller::{
    FYRE_MARK_SVG_BYTES, FYRE_PREVIEW_PNG_BYTES, HighlightSpan, HighlightTokenKind, InspectorTab,
    RouteCheckResult, ShowcaseController, ShowcaseVerificationReport, highlight_source_line,
    showcase_asset_source, showcase_dialect,
};
pub use fixtures::ShowcaseState;
pub use routes::{SHOWCASE_ROUTES, ShowcaseRoute, find_route};
pub use view::{
    CloseWindow, GoBack, GoForward, Quit, ReloadRoute, ShowcaseView, ToggleColorScheme,
    ToggleInspector, showcase_actions,
};
pub use vss_fixtures::{GPUI_VSS, TOKENS_VSS};
