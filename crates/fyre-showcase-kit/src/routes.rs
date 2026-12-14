//! Canonical 16-route showcase catalog (`SPEC.md` §12.2).

/// Descriptor for one of the 16 canonical Fyre GPUI showcase routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShowcaseRoute {
    pub index: usize,
    pub path: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub intentional_diagnostics: bool,
}

/// All 16 normative showcase routes (`SPEC.md` §12.2).
pub const SHOWCASE_ROUTES: [ShowcaseRoute; 16] = [
    ShowcaseRoute {
        index: 1,
        path: "/counter",
        title: "Counter & Overview",
        subtitle: "Incremental RenderOp diffs & architecture",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 2,
        path: "/desktop-native",
        title: "Desktop Native (Accept)",
        subtitle: "Live RFC 9110 Metal / Vulkan / DX12 presets",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 3,
        path: "/vss",
        title: "View Style Sheets",
        subtitle: "gpui.vss + @import tokens.vss + inline <style>",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 4,
        path: "/typography",
        title: "Typography & Fonts",
        subtitle: "Hierarchy, weights, truncation & <FontFace>",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 5,
        path: "/buttons",
        title: "Buttons & Actions",
        subtitle: "Variants, links, hover, focus & disabled states",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 6,
        path: "/forms",
        title: "Forms & Controls",
        subtitle: "Unidirectional TextField, Toggle, Slider, Stepper, Picker",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 7,
        path: "/indicators",
        title: "Indicators & Feedback",
        subtitle: "ProgressView, Gauge, Spinner, Badge & ARIA live",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 8,
        path: "/layout",
        title: "Layout & Grids",
        subtitle: "VStack, HStack, ZStack, Grid, Card, ScrollView",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 9,
        path: "/collections",
        title: "Lists & Tables",
        subtitle: "UniformList, List, Table, Tabs & DisclosureGroup",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 10,
        path: "/graphics",
        title: "Graphics & Canvas",
        subtitle: "GPUI Canvas, Shapes, Svg & VSS §11 fill/stroke",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 11,
        path: "/animations",
        title: "Motion & Animations",
        subtitle: "Transitions & system reducedMotion awareness",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 12,
        path: "/media",
        title: "Images & Symbols",
        subtitle: "Svg mark, Image & AsyncImage phase slots",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 13,
        path: "/navigation",
        title: "Navigation & Dialogs",
        subtitle: "History stack, sheet vs cover & FIFO dialogs",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 14,
        path: "/lifecycle",
        title: "Lifecycle & Offline",
        subtitle: "4-tier <head> templates, overlay/replace & PWA",
        intentional_diagnostics: false,
    },
    ShowcaseRoute {
        index: 15,
        path: "/resiliency",
        title: "Resiliency & Lab",
        subtitle: "Fault isolation, FYRE-* diagnostics & WAI-ARIA",
        intentional_diagnostics: true,
    },
    ShowcaseRoute {
        index: 16,
        path: "/benchmark",
        title: "Benchmark Stress",
        subtitle: "200-op incremental RenderOp diff latency burst",
        intentional_diagnostics: false,
    },
];

/// Resolves a CLI or navigation route path (accepting `/device-native` alias for `/desktop-native`).
#[must_use]
pub fn find_route(raw_path: &str) -> Option<&'static ShowcaseRoute> {
    let trimmed = raw_path.trim();
    let normalized = if trimmed == "/device-native" { "/desktop-native" } else { trimmed };
    SHOWCASE_ROUTES.iter().find(|r| r.path == normalized)
}
