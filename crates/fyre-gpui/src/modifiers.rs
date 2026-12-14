//! Native zero-dependency GPUI `ModifierParser`, 512-entry generation-invalidated LRU cache,
//! hard DoS budgets (`32 KiB / 128 mods / 64 depth / 1,024 AST / 32 issues -> FYRE-MOD-004`),
//! VSS 1.0 §11 context partitioning (`FYRE-MOD-003`), lock-free `@supports` signature probe,
//! and direct [`GpuiResolvedStyle::apply_to_div`] translation onto `gpui::Div` (`SPEC.md` §6).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use fyre_bridge::{FyreDiagnostic, FyreNodeId, diag_codes};
use gpui::{
    DefiniteLength, Div, FontWeight, Hsla, InteractiveElement, Length, ObjectFit, Overflow, Rgba,
    SharedString, Styled, px, relative, rems,
};

/// Canonical built-in GPUI fluent modifier catalog (`SPEC.md` §6.3, VSS 1.1.0).
pub const GPUI_BUILTIN_MODIFIERS: &[&str] = &[
    "flex",
    "flex_col",
    "flex_row",
    "flex_col_reverse",
    "flex_row_reverse",
    "flex_1",
    "flex_auto",
    "flex_none",
    "flex_grow",
    "flex_shrink",
    "flex_shrink_0",
    "flex_wrap",
    "flex_nowrap",
    "grid",
    "grid_cols",
    "gap",
    "gap_x",
    "gap_y",
    "p",
    "padding",
    "px",
    "py",
    "pt",
    "pb",
    "pl",
    "pr",
    "m",
    "margin",
    "mx",
    "my",
    "mt",
    "mb",
    "ml",
    "mr",
    "w",
    "w_full",
    "h",
    "h_full",
    "size",
    "size_full",
    "min_w",
    "max_w",
    "min_h",
    "max_h",
    "bg",
    "background",
    "text_color",
    "text_size",
    "font_weight",
    "font_family",
    "italic",
    "underline",
    "line_through",
    "truncate",
    "text_left",
    "text_center",
    "text_right",
    "line_height",
    "rounded",
    "rounded_sm",
    "rounded_md",
    "rounded_lg",
    "rounded_xl",
    "rounded_full",
    "border",
    "border_1",
    "border_2",
    "border_4",
    "border_t_1",
    "border_b_1",
    "border_l_1",
    "border_r_1",
    "border_color",
    "border_dashed",
    "shadow_sm",
    "shadow_md",
    "shadow_lg",
    "shadow_xl",
    "opacity",
    "items_start",
    "items_center",
    "items_end",
    "items_baseline",
    "justify_start",
    "justify_center",
    "justify_end",
    "justify_between",
    "justify_around",
    "overflow_hidden",
    "overflow_scroll",
    "overflow_y_scroll",
    "overflow_x_scroll",
    "cursor_pointer",
    "cursor_default",
    "relative",
    "absolute",
    "inset_0",
    "top",
    "left",
    "right",
    "bottom",
    "hover",
    "on_click",
    "sheet",
    "fullScreenCover",
    "searchable",
    "overlay",
    "fill",
    "stroke",
    "stroke_width",
    "object_fit",
];

/// Maximum input byte length permitted for a style string (`SPEC.md` §6.2: 32 KiB).
pub const MAX_STYLE_BYTES: usize = 32_768;
/// Maximum modifier calls executed per node/style (`SPEC.md` §6.2: 128).
pub const MAX_MODIFIERS_PER_NODE: usize = 128;
/// Maximum expression nesting depth (`SPEC.md` §6.2: 64).
pub const MAX_EXPR_DEPTH: usize = 64;
/// Maximum AST nodes allocated per style parse (`SPEC.md` §6.2: 1,024).
pub const MAX_AST_NODES: usize = 1_024;
/// Maximum parse diagnostics recorded per style pass (`SPEC.md` §6.2: 32).
pub const MAX_PARSE_ISSUES: usize = 32;
/// Bounded LRU cache capacity (`SPEC.md` §6.2: 512 entries).
pub const MODIFIER_LRU_CAPACITY: usize = 512;

/// Disallowed host-language keywords rejected with `FYRE-MOD-004` (`SPEC.md` §6.2).
const DISALLOWED_KEYWORDS: &[&str] = &[
    "struct", "func", "fn", "let", "var", "if", "else", "for", "while", "loop", "match", "switch",
    "class", "impl", "trait", "enum", "return", "pub", "use", "mod",
];

/// Parsed modifier argument AST value (`SPEC.md` §6.3).
#[derive(Debug, Clone, PartialEq)]
pub enum ModifierArg {
    /// Numeric literal (with optional unit suffix such as `"px"`, `"rem"`, `"%"`).
    Number(f64, Option<String>),
    /// Quoted string literal.
    String(String),
    /// Boolean literal (`true` / `false`).
    Bool(bool),
    /// Identifier or enum token (e.g., `semibold`, `center`, `#38bdf8`, `.primary`).
    Ident(String),
    /// Named template slot reference (e.g., `:badge`, `:header`).
    SlotRef(String),
    /// Nested function/modifier call (e.g., `rgb(30, 41, 59)`, `px(16)`, `attr(data-bg type(<color>), #111)`).
    Call { name: String, args: Vec<ModifierArg> },
    /// Named argument (`label: expr`).
    Named { label: String, value: Box<ModifierArg> },
}

/// A parsed modifier call (e.g., `.p(16)`, `.bg(#1e293b)`, `.hover(.bg(#334155))`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModifierCall {
    pub name: String,
    pub args: Vec<ModifierArg>,
}

/// Output of parsing a modifier chain string into structured [`ModifierCall`]s.
#[derive(Debug, Clone, Default)]
pub struct ParsedModifierChain {
    pub calls: Vec<ModifierCall>,
    pub diagnostics: Vec<FyreDiagnostic>,
    pub has_dynamic_attr: bool,
    pub budget_exceeded: bool,
}

/// Length representation translated directly to `gpui::Length` / `gpui::DefiniteLength`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GpuiLength {
    Px(f32),
    Rem(f32),
    Pct(f32),
    Auto,
}

impl GpuiLength {
    #[must_use]
    pub fn to_length(self) -> Length {
        match self {
            Self::Px(v) => px(v).into(),
            Self::Rem(v) => rems(v).into(),
            Self::Pct(v) => relative(v / 100.0).into(),
            Self::Auto => Length::Auto,
        }
    }

    #[must_use]
    pub fn to_definite(self) -> DefiniteLength {
        match self {
            Self::Px(v) => px(v).into(),
            Self::Rem(v) => rems(v).into(),
            Self::Pct(v) => relative(v / 100.0),
            Self::Auto => px(0.0).into(),
        }
    }

    #[must_use]
    pub fn to_px_f32(self) -> f32 {
        match self {
            Self::Px(v) => v,
            Self::Rem(v) => v * 16.0,
            Self::Pct(v) => v,
            Self::Auto => 0.0,
        }
    }
}

/// Alignment options for flex containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlignItemsVal {
    Start,
    Center,
    End,
    Baseline,
}

/// Main-axis justification options for flex containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JustifyVal {
    Start,
    Center,
    End,
    Between,
    Around,
}

/// Shadow preset levels matching GPUI `shadow_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShadowPreset {
    Sm,
    Md,
    Lg,
    Xl,
}

/// Text alignment matching GPUI `text_left` / `text_center` / `text_right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlignVal {
    Left,
    Center,
    Right,
}

/// Overflow mode for GPUI containers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowVal {
    Visible,
    Hidden,
    Scroll,
    YScroll,
    XScroll,
}

/// Image object-fit mode (VSS §11 image-context modifier).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFitVal {
    Contain,
    Cover,
    Fill,
    ScaleDown,
    None,
}

impl ObjectFitVal {
    #[must_use]
    pub const fn to_gpui(self) -> ObjectFit {
        match self {
            Self::Contain => ObjectFit::Contain,
            Self::Cover => ObjectFit::Cover,
            Self::Fill => ObjectFit::Fill,
            Self::ScaleDown => ObjectFit::ScaleDown,
            Self::None => ObjectFit::None,
        }
    }
}

/// Maps generic CSS font families (such as `"monospace"`) to concrete native platform families
/// recognized by macOS CoreText, Windows DirectWrite, and Linux FontConfig.
#[must_use]
pub fn resolve_platform_font_family(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "monospace" | "ui-monospace" | "mono" => {
            #[cfg(target_os = "macos")]
            {
                "Menlo".to_owned()
            }
            #[cfg(target_os = "windows")]
            {
                "Consolas".to_owned()
            }
            #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
            {
                "DejaVu Sans Mono".to_owned()
            }
        }
        "sans-serif" | "system-ui" | "ui-sans-serif" => ".SystemUIFont".to_owned(),
        _ => name.trim().to_owned(),
    }
}

/// Concrete GPUI style properties resolved from VSS statements + inline `style="..."`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuiResolvedStyle {
    pub display_flex: bool,
    pub display_grid: bool,
    pub grid_cols: Option<u16>,
    pub flex_col: Option<bool>,
    pub flex_reverse: bool,
    pub flex_1: bool,
    pub flex_auto: bool,
    pub flex_none: bool,
    pub flex_grow: bool,
    pub flex_shrink: Option<bool>,
    pub flex_wrap: Option<bool>,

    pub gap: Option<GpuiLength>,
    pub gap_x: Option<GpuiLength>,
    pub gap_y: Option<GpuiLength>,

    pub p: Option<GpuiLength>,
    pub px: Option<GpuiLength>,
    pub py: Option<GpuiLength>,
    pub pt: Option<GpuiLength>,
    pub pb: Option<GpuiLength>,
    pub pl: Option<GpuiLength>,
    pub pr: Option<GpuiLength>,

    pub m: Option<GpuiLength>,
    pub mx: Option<GpuiLength>,
    pub my: Option<GpuiLength>,
    pub mt: Option<GpuiLength>,
    pub mb: Option<GpuiLength>,
    pub ml: Option<GpuiLength>,
    pub mr: Option<GpuiLength>,

    pub w: Option<GpuiLength>,
    pub h: Option<GpuiLength>,
    pub min_w: Option<GpuiLength>,
    pub max_w: Option<GpuiLength>,
    pub min_h: Option<GpuiLength>,
    pub max_h: Option<GpuiLength>,

    pub bg: Option<Hsla>,
    pub text_color: Option<Hsla>,
    pub text_size: Option<GpuiLength>,
    pub font_weight: Option<FontWeight>,
    pub font_family: Option<String>,
    pub italic: bool,
    pub underline: bool,
    pub line_through: bool,
    pub truncate: bool,
    pub text_align: Option<TextAlignVal>,
    pub line_height: Option<GpuiLength>,

    pub rounded: Option<GpuiLength>,
    pub rounded_full: bool,

    pub border_width: Option<f32>,
    pub border_t: Option<f32>,
    pub border_b: Option<f32>,
    pub border_l: Option<f32>,
    pub border_r: Option<f32>,
    pub border_color: Option<Hsla>,
    pub border_dashed: bool,

    pub shadow: Option<ShadowPreset>,
    pub opacity: Option<f32>,

    pub items: Option<AlignItemsVal>,
    pub justify: Option<JustifyVal>,
    pub overflow: Option<OverflowVal>,
    pub cursor_pointer: bool,
    pub relative: bool,
    pub absolute: bool,
    pub inset_0: bool,
    pub top: Option<GpuiLength>,
    pub left: Option<GpuiLength>,
    pub right: Option<GpuiLength>,
    pub bottom: Option<GpuiLength>,

    // Context-specific VSS §11 fields
    pub shape_fill: Option<Hsla>,
    pub shape_stroke: Option<Hsla>,
    pub shape_stroke_width: Option<f32>,
    pub object_fit: Option<ObjectFitVal>,

    // Nested hover style & unidirectional declarative presentation properties
    pub hover_bg: Option<Hsla>,
    pub hover_border_color: Option<Hsla>,
    pub hover_text_color: Option<Hsla>,
    pub hover_opacity: Option<f32>,
    pub on_click_event: Option<String>,
    pub sheet_presented: Option<bool>,
    pub full_screen_cover_presented: Option<bool>,
    pub searchable_text: Option<String>,
    pub searchable_prompt: Option<String>,
    pub slot_refs: BTreeMap<String, String>,
    pub custom_tags: BTreeMap<String, String>,
}

impl GpuiResolvedStyle {
    /// Applies every resolved GPUI fluent modifier directly onto a real [`gpui::Div`].
    #[must_use]
    pub fn apply_to_div(&self, mut el: Div) -> Div {
        if self.display_grid {
            el = el.grid();
            if let Some(cols) = self.grid_cols {
                el = el.grid_cols(cols.max(1));
            }
        } else if self.display_flex {
            el = el.flex();
        }
        if let Some(is_col) = self.flex_col {
            el = match (is_col, self.flex_reverse) {
                (true, false) => el.flex_col(),
                (true, true) => el.flex_col_reverse(),
                (false, false) => el.flex_row(),
                (false, true) => el.flex_row_reverse(),
            };
        }
        if self.flex_1 {
            el = el.flex_1();
        }
        if self.flex_auto {
            el = el.flex_auto();
        }
        if self.flex_none {
            el = el.flex_none();
        }
        if self.flex_grow {
            el = el.flex_grow();
        }
        match self.flex_shrink {
            Some(true) => el = el.flex_shrink(),
            Some(false) => el = el.flex_shrink_0(),
            None => {}
        }
        match self.flex_wrap {
            Some(true) => el = el.flex_wrap(),
            Some(false) => el = el.flex_nowrap(),
            None => {}
        }

        if let Some(g) = self.gap {
            el = el.gap(g.to_definite());
        }
        if let Some(gx) = self.gap_x {
            el = el.gap_x(gx.to_definite());
        }
        if let Some(gy) = self.gap_y {
            el = el.gap_y(gy.to_definite());
        }

        if let Some(v) = self.p {
            el = el.p(v.to_definite());
        }
        if let Some(v) = self.px {
            el = el.px(v.to_definite());
        }
        if let Some(v) = self.py {
            el = el.py(v.to_definite());
        }
        if let Some(v) = self.pt {
            el = el.pt(v.to_definite());
        }
        if let Some(v) = self.pb {
            el = el.pb(v.to_definite());
        }
        if let Some(v) = self.pl {
            el = el.pl(v.to_definite());
        }
        if let Some(v) = self.pr {
            el = el.pr(v.to_definite());
        }

        if let Some(v) = self.m {
            el = el.m(v.to_definite());
        }
        if let Some(v) = self.mx {
            el = el.mx(v.to_definite());
        }
        if let Some(v) = self.my {
            el = el.my(v.to_definite());
        }
        if let Some(v) = self.mt {
            el = el.mt(v.to_definite());
        }
        if let Some(v) = self.mb {
            el = el.mb(v.to_definite());
        }
        if let Some(v) = self.ml {
            el = el.ml(v.to_definite());
        }
        if let Some(v) = self.mr {
            el = el.mr(v.to_definite());
        }

        if let Some(v) = self.w {
            el = el.w(v.to_length());
        }
        if let Some(v) = self.h {
            el = el.h(v.to_length());
        }
        if let Some(v) = self.min_w {
            el = el.min_w(v.to_length());
        }
        if let Some(v) = self.max_w {
            el = el.max_w(v.to_length());
        }
        if let Some(v) = self.min_h {
            el = el.min_h(v.to_length());
        }
        if let Some(v) = self.max_h {
            el = el.max_h(v.to_length());
        }

        if let Some(c) = self.bg {
            el = el.bg(c);
        }
        if let Some(c) = self.text_color {
            el = el.text_color(c);
        }
        if let Some(sz) = self.text_size {
            el = el.text_size(px(sz.to_px_f32()));
        }
        if let Some(fw) = self.font_weight {
            el = el.font_weight(fw);
        }
        if let Some(ref ff) = self.font_family {
            el = el.font_family(SharedString::from(resolve_platform_font_family(ff)));
        }
        if self.italic {
            el = el.italic();
        }
        if self.underline {
            el = el.underline();
        }
        if self.line_through {
            el = el.line_through();
        }
        if self.truncate {
            el = el.truncate();
        }
        match self.text_align {
            Some(TextAlignVal::Left) => el = el.text_left(),
            Some(TextAlignVal::Center) => el = el.text_center(),
            Some(TextAlignVal::Right) => el = el.text_right(),
            None => {}
        }
        if let Some(lh) = self.line_height {
            el = el.line_height(lh.to_definite());
        }

        if self.rounded_full {
            el = el.rounded_full();
        } else if let Some(r) = self.rounded {
            el = el.rounded(px(r.to_px_f32()));
        }

        if let Some(bw) = self.border_width {
            el = el.border(px(bw));
        }
        if let Some(bw) = self.border_t {
            el = el.border_t(px(bw));
        }
        if let Some(bw) = self.border_b {
            el = el.border_b(px(bw));
        }
        if let Some(bw) = self.border_l {
            el = el.border_l(px(bw));
        }
        if let Some(bw) = self.border_r {
            el = el.border_r(px(bw));
        }
        if let Some(bc) = self.border_color {
            el = el.border_color(bc);
        }
        if self.border_dashed {
            el = el.border_dashed();
        }

        match self.shadow {
            Some(ShadowPreset::Sm) => el = el.shadow_sm(),
            Some(ShadowPreset::Md) => el = el.shadow_md(),
            Some(ShadowPreset::Lg) => el = el.shadow_lg(),
            Some(ShadowPreset::Xl) => el = el.shadow_xl(),
            None => {}
        }
        if let Some(op) = self.opacity {
            el = el.opacity(op.clamp(0.0, 1.0));
        }

        match self.items {
            Some(AlignItemsVal::Start) => el = el.items_start(),
            Some(AlignItemsVal::Center) => el = el.items_center(),
            Some(AlignItemsVal::End) => el = el.items_end(),
            Some(AlignItemsVal::Baseline) => el = el.items_baseline(),
            None => {}
        }
        match self.justify {
            Some(JustifyVal::Start) => el = el.justify_start(),
            Some(JustifyVal::Center) => el = el.justify_center(),
            Some(JustifyVal::End) => el = el.justify_end(),
            Some(JustifyVal::Between) => el = el.justify_between(),
            Some(JustifyVal::Around) => el = el.justify_around(),
            None => {}
        }
        match self.overflow {
            Some(OverflowVal::Hidden) => el = el.overflow_hidden(),
            Some(OverflowVal::Scroll) => {
                el.style().overflow.x = Some(Overflow::Scroll);
                el.style().overflow.y = Some(Overflow::Scroll);
            }
            Some(OverflowVal::YScroll) => {
                el.style().overflow.y = Some(Overflow::Scroll);
            }
            Some(OverflowVal::XScroll) => {
                el.style().overflow.x = Some(Overflow::Scroll);
            }
            Some(OverflowVal::Visible) | None => {}
        }
        if self.cursor_pointer {
            el = el.cursor_pointer();
        }
        if self.relative {
            el = el.relative();
        }
        if self.absolute {
            el = el.absolute();
        }
        if self.inset_0 {
            el = el.inset_0();
        }
        if let Some(v) = self.top {
            el = el.top(v.to_length());
        }
        if let Some(v) = self.left {
            el = el.left(v.to_length());
        }
        if let Some(v) = self.right {
            el = el.right(v.to_length());
        }
        if let Some(v) = self.bottom {
            el = el.bottom(v.to_length());
        }

        if self.hover_bg.is_some()
            || self.hover_border_color.is_some()
            || self.hover_text_color.is_some()
            || self.hover_opacity.is_some()
        {
            let hbg = self.hover_bg;
            let hbc = self.hover_border_color;
            let htc = self.hover_text_color;
            let hop = self.hover_opacity;
            el = el.hover(move |mut s| {
                if let Some(c) = hbg {
                    s = s.bg(c);
                }
                if let Some(c) = hbc {
                    s = s.border_color(c);
                }
                if let Some(c) = htc {
                    s = s.text_color(c);
                }
                if let Some(o) = hop {
                    s = s.opacity(o.clamp(0.0, 1.0));
                }
                s
            });
        }

        el
    }
}

/// Custom modifier handler closure (`SPEC.md` §7.2).
/// Returns `Ok(())` if the call was applied, or `Err(reason)` to trigger LIFO fallback to the
/// next handler before emitting `FYRE-MOD-002`.
pub type CustomModifierHandler =
    Arc<dyn Fn(&ModifierCall, &mut GpuiResolvedStyle) -> Result<(), String> + Send + Sync>;

/// Registered custom modifier entry with optional context-restricted element tags (VSS §11).
#[derive(Clone)]
pub struct CustomModifierEntry {
    pub allowed_tags: Option<Vec<String>>,
    pub handler: CustomModifierHandler,
}

/// VSS §11 modifier context classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierContextKind {
    GenericView,
    ImageOnly,
    ShapeOnly,
}

/// Returns whether a built-in modifier is context-specific per VSS §11 (`SPEC.md` §6.3).
#[must_use]
pub fn builtin_modifier_context(name: &str) -> ModifierContextKind {
    match name {
        "object_fit" => ModifierContextKind::ImageOnly,
        "fill" | "stroke" | "stroke_width" => ModifierContextKind::ShapeOnly,
        _ => ModifierContextKind::GenericView,
    }
}

fn is_tag_compatible_with_context(tag: &str, ctx: ModifierContextKind) -> bool {
    match ctx {
        ModifierContextKind::GenericView => true,
        ModifierContextKind::ImageOnly => matches!(tag, "Image" | "AsyncImage"),
        ModifierContextKind::ShapeOnly => {
            matches!(tag, "Canvas" | "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" | "Svg")
        }
    }
}

/// Bounded 512-entry LRU cache keyed by `(source_text, modifier_generation)` (`SPEC.md` §6.2).
#[derive(Debug)]
struct ModifierLruCache {
    capacity: usize,
    entries: HashMap<(String, u64), ParsedModifierChain>,
    order: VecDeque<(String, u64)>,
}

impl ModifierLruCache {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::with_capacity(capacity.min(512)),
            order: VecDeque::with_capacity(capacity.min(512)),
        }
    }

    fn get(&mut self, key: &(String, u64)) -> Option<ParsedModifierChain> {
        let val = self.entries.get(key).cloned()?;
        self.order.retain(|k| k != key);
        self.order.push_back(key.clone());
        Some(val)
    }

    fn insert(&mut self, key: (String, u64), value: ParsedModifierChain) {
        if self.entries.contains_key(&key) {
            self.order.retain(|k| k != &key);
        } else if self.entries.len() >= self.capacity
            && let Some(evicted) = self.order.pop_front()
        {
            self.entries.remove(&evicted);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Zero-dependency GPUI `ModifierParser` with 512-entry LRU cache, DoS budgets, and VSS §11 resolution.
pub struct GpuiModifierParser {
    cache: Mutex<ModifierLruCache>,
}

impl Default for GpuiModifierParser {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuiModifierParser {
    #[must_use]
    pub fn new() -> Self {
        Self { cache: Mutex::new(ModifierLruCache::new(MODIFIER_LRU_CAPACITY)) }
    }

    /// Clears all LRU cache entries (called on `handle_memory_pressure`).
    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.clear();
        }
    }

    /// Returns the number of cached modifier chains currently stored.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.cache.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Parses a modifier chain with 512-entry LRU caching keyed by `(source, generation)`.
    /// Oversized inputs (`> 32 KiB`) and dynamic `attr(...)` expressions bypass the LRU cache.
    #[must_use]
    pub fn parse_cached(&self, source: &str, generation: u64) -> ParsedModifierChain {
        if source.len() > MAX_STYLE_BYTES {
            return ParsedModifierChain {
                calls: Vec::new(),
                diagnostics: vec![FyreDiagnostic::warning(
                    diag_codes::MOD_LIMIT_EXCEEDED,
                    format!(
                        "Style length {} bytes exceeds 32 KiB DoS budget ({MAX_STYLE_BYTES} bytes).",
                        source.len()
                    ),
                )],
                has_dynamic_attr: false,
                budget_exceeded: true,
            };
        }
        let has_attr = contains_attr_fn(source);
        if !has_attr {
            let key = (source.to_owned(), generation);
            if let Ok(mut cache) = self.cache.lock()
                && let Some(hit) = cache.get(&key)
            {
                return hit;
            }
            let parsed = parse_modifier_chain_uncached(source);
            if !parsed.budget_exceeded
                && let Ok(mut cache) = self.cache.lock()
            {
                cache.insert(key, parsed.clone());
            }
            parsed
        } else {
            let mut parsed = parse_modifier_chain_uncached(source);
            parsed.has_dynamic_attr = true;
            parsed
        }
    }

    /// Resolves a list of VSS statements (or inline style string) into a [`GpuiResolvedStyle`],
    /// enforcing VSS §11 cross-statement context partitioning & intra-statement barrier rules,
    /// LIFO custom modifier evaluation, and `FYRE-MOD-001..004` diagnostics.
    #[must_use]
    pub fn resolve_statements(
        &self,
        node_id: FyreNodeId,
        tag_name: &str,
        statements: &[String],
        node_attrs: &BTreeMap<String, String>,
        custom_modifiers: &HashMap<String, Vec<CustomModifierEntry>>,
        generation: u64,
    ) -> (GpuiResolvedStyle, Vec<FyreDiagnostic>) {
        let mut style = GpuiResolvedStyle::default();
        let mut diagnostics = Vec::new();

        // VSS 1.0 §11 cross-statement partitioning:
        // Strictly context-specific statements are partitioned ahead of generic view statements
        // while preserving relative cascade order within each bucket.
        let mut parsed_stmts: Vec<(bool, ParsedModifierChain)> = Vec::with_capacity(statements.len());
        let mut total_calls = 0usize;

        for raw in statements {
            let chain = self.parse_cached(raw, generation);
            for d in &chain.diagnostics {
                if diagnostics.len() < MAX_PARSE_ISSUES {
                    diagnostics.push(d.clone().with_node(node_id));
                }
            }
            let all_context_only = !chain.calls.is_empty()
                && chain.calls.iter().all(|c| {
                    let built = builtin_modifier_context(&c.name) != ModifierContextKind::GenericView;
                    let custom_ctx = custom_modifiers
                        .get(&c.name)
                        .is_some_and(|v| v.last().is_some_and(|e| e.allowed_tags.is_some()));
                    built || custom_ctx
                });
            parsed_stmts.push((all_context_only, chain));
        }

        let ordered_iter = parsed_stmts
            .iter()
            .filter(|(is_ctx, _)| *is_ctx)
            .chain(parsed_stmts.iter().filter(|(is_ctx, _)| !*is_ctx));

        for (_, chain) in ordered_iter {
            // Within a single statement, track whether a generic view modifier has already run
            // to enforce the VSS §11 intra-statement barrier rule (`FYRE-MOD-003`).
            let mut seen_generic_in_stmt = false;

            for raw_call in &chain.calls {
                if total_calls >= MAX_MODIFIERS_PER_NODE {
                    if diagnostics.len() < MAX_PARSE_ISSUES {
                        diagnostics.push(
                            FyreDiagnostic::warning(
                                diag_codes::MOD_LIMIT_EXCEEDED,
                                format!("Exceeded maximum {MAX_MODIFIERS_PER_NODE} modifiers per node."),
                            )
                            .with_node(node_id),
                        );
                    }
                    return (style, diagnostics);
                }
                total_calls += 1;

                let call = resolve_attr_args_for_node(raw_call, node_attrs);

                // 1. Check LIFO custom modifiers first (`SPEC.md` §7.2).
                if let Some(stack) = custom_modifiers.get(&call.name) {
                    let mut matched = false;
                    let mut context_violation = false;
                    let mut last_err: Option<String> = None;

                    for entry in stack.iter().rev() {
                        if let Some(ref allowed) = entry.allowed_tags {
                            if !allowed.iter().any(|t| t == tag_name) {
                                context_violation = true;
                                continue;
                            }
                            if seen_generic_in_stmt {
                                context_violation = true;
                                continue;
                            }
                        }
                        match (entry.handler)(&call, &mut style) {
                            Ok(()) => {
                                matched = true;
                                if entry.allowed_tags.is_none() {
                                    seen_generic_in_stmt = true;
                                }
                                break;
                            }
                            Err(e) => {
                                last_err = Some(e);
                            }
                        }
                    }

                    if matched {
                        continue;
                    }
                    if context_violation && last_err.is_none() {
                        push_diag(
                            &mut diagnostics,
                            FyreDiagnostic::warning(
                                diag_codes::MOD_CONTEXT_MISMATCH,
                                format!(
                                    "Modifier '{}' is out of context on <{tag_name}>.",
                                    call.name
                                ),
                            )
                            .with_node(node_id),
                        );
                        continue;
                    }
                    // Fall through to built-in modifier if custom override rejected args.
                    if is_builtin_modifier_name(&call.name) {
                        if let Err(diag) = apply_builtin_modifier(
                            node_id,
                            tag_name,
                            &call,
                            &mut style,
                            &mut seen_generic_in_stmt,
                        ) {
                            push_diag(&mut diagnostics, diag);
                        }
                        continue;
                    }
                    push_diag(
                        &mut diagnostics,
                        FyreDiagnostic::warning(
                            diag_codes::MOD_INVALID_ARG,
                            format!(
                                "Custom modifier '{}' rejected arguments: {}",
                                call.name,
                                last_err.unwrap_or_else(|| "invalid arguments".to_owned())
                            ),
                        )
                        .with_node(node_id),
                    );
                    continue;
                }

                // 2. Built-in GPUI modifiers.
                if let Err(diag) = apply_builtin_modifier(
                    node_id,
                    tag_name,
                    &call,
                    &mut style,
                    &mut seen_generic_in_stmt,
                ) {
                    push_diag(&mut diagnostics, diag);
                }
            }
        }

        (style, diagnostics)
    }
}

/// Lock-free pure `@supports (...)` probe function (`SPEC.md` §6.4).
///
/// Acquires ZERO UI locks, emits ZERO user-facing diagnostics, and returns `true` iff
/// `statement` parses cleanly and every modifier call is recognized with valid argument types.
#[must_use]
pub fn supports_probe_statement(
    statement: &str,
    custom_modifier_names: &[String],
) -> bool {
    let trimmed = statement.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_STYLE_BYTES {
        return false;
    }
    let parsed = parse_modifier_chain_uncached(trimmed);
    if !parsed.diagnostics.is_empty() || parsed.calls.is_empty() || parsed.budget_exceeded {
        return false;
    }
    for call in &parsed.calls {
        if custom_modifier_names.iter().any(|m| m == &call.name) {
            continue;
        }
        if !is_builtin_modifier_name(&call.name) {
            return false;
        }
        // Validate exact argument signature by trial-applying against a dummy style.
        let mut scratch = GpuiResolvedStyle::default();
        let mut seen = false;
        let test_tag = match builtin_modifier_context(&call.name) {
            ModifierContextKind::ImageOnly => "Image",
            ModifierContextKind::ShapeOnly => "Rectangle",
            ModifierContextKind::GenericView => "Div",
        };
        if apply_builtin_modifier(FyreNodeId(0), test_tag, call, &mut scratch, &mut seen).is_err() {
            return false;
        }
    }
    true
}

/// Returns the canonical list of all built-in GPUI modifier names for `DialectManifest`.
#[must_use]
pub fn builtin_modifier_names() -> Vec<String> {
    GPUI_BUILTIN_MODIFIERS.iter().copied().map(str::to_owned).collect()
}

#[must_use]
pub fn is_builtin_modifier_name(name: &str) -> bool {
    GPUI_BUILTIN_MODIFIERS.contains(&name)
}

fn push_diag(diags: &mut Vec<FyreDiagnostic>, diag: FyreDiagnostic) {
    if diags.len() < MAX_PARSE_ISSUES {
        diags.push(diag);
    }
}

fn contains_attr_fn(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("attr(")
}

fn resolve_attr_args_for_node(
    call: &ModifierCall,
    node_attrs: &BTreeMap<String, String>,
) -> ModifierCall {
    ModifierCall {
        name: call.name.clone(),
        args: call.args.iter().map(|a| resolve_attr_arg(a, node_attrs, 0)).collect(),
    }
}

fn resolve_attr_arg(
    arg: &ModifierArg,
    node_attrs: &BTreeMap<String, String>,
    depth: usize,
) -> ModifierArg {
    if depth > MAX_EXPR_DEPTH {
        return arg.clone();
    }
    match arg {
        ModifierArg::Call { name, args } if name.eq_ignore_ascii_case("attr") => {
            // Supports both `attr(name[, fallback])` and VSS 1.1.0 `attr(name type(<type>|*)[, fallback])`.
            let attr_name = args.first().and_then(arg_as_text);
            let mut type_spec: Option<&str> = None;
            let mut fallback: Option<&ModifierArg> = None;
            for extra in args.iter().skip(1) {
                match extra {
                    ModifierArg::Call { name: fn_name, args: type_args }
                        if fn_name.eq_ignore_ascii_case("type") =>
                    {
                        type_spec = type_args.first().and_then(arg_as_text);
                    }
                    other => {
                        if fallback.is_none() {
                            fallback = Some(other);
                        }
                    }
                }
            }
            if let Some(key) = attr_name {
                let clean_key = key.split_whitespace().next().unwrap_or(key);
                if let Some(val) = node_attrs.get(clean_key)
                    && let Some(typed) = parse_typed_attr_value(val, type_spec)
                {
                    return typed;
                }
            }
            fallback
                .map(|fb| resolve_attr_arg(fb, node_attrs, depth + 1))
                .unwrap_or_else(|| ModifierArg::String(String::new()))
        }
        ModifierArg::Call { name, args } => ModifierArg::Call {
            name: name.clone(),
            args: args.iter().map(|a| resolve_attr_arg(a, node_attrs, depth + 1)).collect(),
        },
        ModifierArg::Named { label, value } => ModifierArg::Named {
            label: label.clone(),
            value: Box::new(resolve_attr_arg(value, node_attrs, depth + 1)),
        },
        other => other.clone(),
    }
}

fn parse_typed_attr_value(raw: &str, type_spec: Option<&str>) -> Option<ModifierArg> {
    let trimmed = raw.trim();
    match type_spec.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        None | Some("*") | Some("<string>") => Some(parse_attr_value_to_arg(trimmed)),
        Some("<color>") => {
            parse_color_str(trimmed)?;
            Some(ModifierArg::Ident(trimmed.to_owned()))
        }
        Some("<number>") => {
            let n = trimmed.parse::<f64>().ok().filter(|v| v.is_finite())?;
            Some(ModifierArg::Number(n, None))
        }
        Some("<integer>") => {
            let n = trimmed.parse::<i64>().ok()?;
            Some(ModifierArg::Number(n as f64, None))
        }
        Some("<length>") => {
            let arg = ModifierArg::Ident(trimmed.to_owned());
            if parse_length_arg(&arg).is_some() {
                Some(arg)
            } else if let Ok(n) = trimmed.parse::<f64>()
                && n.is_finite()
            {
                Some(ModifierArg::Number(n, Some("px".to_owned())))
            } else {
                None
            }
        }
        Some("<percentage>") => {
            let num = trimmed.strip_suffix('%')?.parse::<f64>().ok().filter(|v| v.is_finite())?;
            Some(ModifierArg::Number(num, Some("%".to_owned())))
        }
        Some("<ident>" | "<custom-ident>") => {
            (!trimmed.is_empty() && !trimmed.chars().any(char::is_whitespace))
                .then(|| ModifierArg::Ident(trimmed.to_owned()))
        }
        Some("<angle>" | "<time>" | "<url>") => {
            (!trimmed.is_empty()).then(|| ModifierArg::String(trimmed.to_owned()))
        }
        Some(_) => None,
    }
}

fn parse_attr_value_to_arg(raw: &str) -> ModifierArg {
    let trimmed = raw.trim();
    if let Ok(n) = trimmed.parse::<f64>()
        && n.is_finite()
    {
        return ModifierArg::Number(n, None);
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return ModifierArg::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return ModifierArg::Bool(false);
    }
    ModifierArg::Ident(trimmed.to_owned())
}

// ============================================================================
// Built-in GPUI Modifier Evaluation
// ============================================================================

fn apply_builtin_modifier(
    node_id: FyreNodeId,
    tag_name: &str,
    call: &ModifierCall,
    style: &mut GpuiResolvedStyle,
    seen_generic_in_stmt: &mut bool,
) -> Result<(), FyreDiagnostic> {
    let ctx = builtin_modifier_context(&call.name);
    if ctx != ModifierContextKind::GenericView {
        if !is_tag_compatible_with_context(tag_name, ctx) || *seen_generic_in_stmt {
            return Err(
                FyreDiagnostic::warning(
                    diag_codes::MOD_CONTEXT_MISMATCH,
                    format!(
                        "Context-specific modifier '{}' cannot be applied after generic modifiers or on <{tag_name}>.",
                        call.name
                    ),
                )
                .with_node(node_id),
            );
        }
    } else if is_builtin_modifier_name(&call.name) {
        *seen_generic_in_stmt = true;
    }

    let err_arg = |msg: &str| {
        Err(FyreDiagnostic::warning(
            diag_codes::MOD_INVALID_ARG,
            format!("Modifier '{}': {msg}", call.name),
        )
        .with_node(node_id))
    };

    match call.name.as_str() {
        "flex" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_flex = true;
        }
        "flex_col" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_flex = true;
            style.flex_col = Some(true);
            style.flex_reverse = false;
        }
        "flex_row" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_flex = true;
            style.flex_col = Some(false);
            style.flex_reverse = false;
        }
        "flex_col_reverse" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_flex = true;
            style.flex_col = Some(true);
            style.flex_reverse = true;
        }
        "flex_row_reverse" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_flex = true;
            style.flex_col = Some(false);
            style.flex_reverse = true;
        }
        "flex_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_1 = true;
        }
        "flex_auto" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_auto = true;
        }
        "flex_none" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_none = true;
        }
        "flex_grow" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_grow = true;
        }
        "flex_shrink" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_shrink = Some(true);
        }
        "flex_shrink_0" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_shrink = Some(false);
        }
        "flex_wrap" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_wrap = Some(true);
        }
        "flex_nowrap" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.flex_wrap = Some(false);
        }
        "grid" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.display_grid = true;
        }
        "grid_cols" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let n = arg_as_finite_f64(&call.args[0])
                .filter(|v| *v >= 1.0 && *v <= 64.0)
                .ok_or_else(|| arg_diag(node_id, &call.name, "expected column count 1..=64"))?;
            style.display_grid = true;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                style.grid_cols = Some(n.round() as u16);
            }
        }
        "gap" => {
            style.gap = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "gap_x" => {
            style.gap_x = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "gap_y" => {
            style.gap_y = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "p" | "padding" => {
            style.p = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "px" => style.px = Some(parse_single_non_neg_length(node_id, call)?),
        "py" => style.py = Some(parse_single_non_neg_length(node_id, call)?),
        "pt" => style.pt = Some(parse_single_non_neg_length(node_id, call)?),
        "pb" => style.pb = Some(parse_single_non_neg_length(node_id, call)?),
        "pl" => style.pl = Some(parse_single_non_neg_length(node_id, call)?),
        "pr" => style.pr = Some(parse_single_non_neg_length(node_id, call)?),

        "m" | "margin" => style.m = Some(parse_single_length(node_id, call)?),
        "mx" => style.mx = Some(parse_single_length(node_id, call)?),
        "my" => style.my = Some(parse_single_length(node_id, call)?),
        "mt" => style.mt = Some(parse_single_length(node_id, call)?),
        "mb" => style.mb = Some(parse_single_length(node_id, call)?),
        "ml" => style.ml = Some(parse_single_length(node_id, call)?),
        "mr" => style.mr = Some(parse_single_length(node_id, call)?),

        "w" => style.w = Some(parse_single_non_neg_length(node_id, call)?),
        "w_full" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.w = Some(GpuiLength::Pct(100.0));
        }
        "h" => style.h = Some(parse_single_non_neg_length(node_id, call)?),
        "h_full" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.h = Some(GpuiLength::Pct(100.0));
        }
        "size" => {
            let l = parse_single_non_neg_length(node_id, call)?;
            style.w = Some(l);
            style.h = Some(l);
        }
        "size_full" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.w = Some(GpuiLength::Pct(100.0));
            style.h = Some(GpuiLength::Pct(100.0));
        }
        "min_w" => style.min_w = Some(parse_single_non_neg_length(node_id, call)?),
        "max_w" => style.max_w = Some(parse_single_non_neg_length(node_id, call)?),
        "min_h" => style.min_h = Some(parse_single_non_neg_length(node_id, call)?),
        "max_h" => style.max_h = Some(parse_single_non_neg_length(node_id, call)?),

        "bg" | "background" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let c = parse_color_arg(&call.args[0])
                .ok_or_else(|| arg_diag(node_id, &call.name, "invalid color argument"))?;
            style.bg = Some(c);
        }
        "text_color" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let c = parse_color_arg(&call.args[0])
                .ok_or_else(|| arg_diag(node_id, &call.name, "invalid text color"))?;
            style.text_color = Some(c);
        }
        "text_size" => {
            style.text_size = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "font_weight" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.font_weight = Some(
                parse_font_weight_arg(&call.args[0])
                    .ok_or_else(|| arg_diag(node_id, &call.name, "invalid font weight"))?,
            );
        }
        "font_family" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let name = arg_as_text(&call.args[0])
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| arg_diag(node_id, &call.name, "expected font family string"))?;
            style.font_family = Some(name.trim().to_owned());
        }
        "italic" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.italic = true;
        }
        "underline" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.underline = true;
        }
        "line_through" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.line_through = true;
        }
        "truncate" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.truncate = true;
        }
        "text_left" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.text_align = Some(TextAlignVal::Left);
        }
        "text_center" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.text_align = Some(TextAlignVal::Center);
        }
        "text_right" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.text_align = Some(TextAlignVal::Right);
        }
        "line_height" => {
            style.line_height = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "rounded" => {
            style.rounded_full = false;
            style.rounded = Some(parse_single_non_neg_length(node_id, call)?);
        }
        "rounded_sm" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.rounded_full = false;
            style.rounded = Some(GpuiLength::Px(4.0));
        }
        "rounded_md" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.rounded_full = false;
            style.rounded = Some(GpuiLength::Px(6.0));
        }
        "rounded_lg" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.rounded_full = false;
            style.rounded = Some(GpuiLength::Px(8.0));
        }
        "rounded_xl" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.rounded_full = false;
            style.rounded = Some(GpuiLength::Px(12.0));
        }
        "rounded_full" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.rounded_full = true;
        }
        "border" => {
            let l = parse_single_non_neg_length(node_id, call)?;
            style.border_width = Some(l.to_px_f32());
        }
        "border_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_width = Some(1.0);
        }
        "border_2" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_width = Some(2.0);
        }
        "border_4" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_width = Some(4.0);
        }
        "border_t_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_t = Some(1.0);
        }
        "border_b_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_b = Some(1.0);
        }
        "border_l_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_l = Some(1.0);
        }
        "border_r_1" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_r = Some(1.0);
        }
        "border_color" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let c = parse_color_arg(&call.args[0])
                .ok_or_else(|| arg_diag(node_id, &call.name, "invalid border color"))?;
            style.border_color = Some(c);
        }
        "border_dashed" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.border_dashed = true;
        }
        "shadow_sm" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.shadow = Some(ShadowPreset::Sm);
        }
        "shadow_md" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.shadow = Some(ShadowPreset::Md);
        }
        "shadow_lg" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.shadow = Some(ShadowPreset::Lg);
        }
        "shadow_xl" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.shadow = Some(ShadowPreset::Xl);
        }
        "opacity" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let val = arg_as_finite_f64(&call.args[0])
                .filter(|&v| (0.0..=1.0).contains(&v))
                .ok_or_else(|| arg_diag(node_id, &call.name, "expected finite opacity in 0.0..=1.0"))?;
            #[allow(clippy::cast_possible_truncation)]
            {
                style.opacity = Some(val as f32);
            }
        }
        "items_start" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.items = Some(AlignItemsVal::Start);
        }
        "items_center" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.items = Some(AlignItemsVal::Center);
        }
        "items_end" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.items = Some(AlignItemsVal::End);
        }
        "items_baseline" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.items = Some(AlignItemsVal::Baseline);
        }
        "justify_start" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.justify = Some(JustifyVal::Start);
        }
        "justify_center" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.justify = Some(JustifyVal::Center);
        }
        "justify_end" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.justify = Some(JustifyVal::End);
        }
        "justify_between" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.justify = Some(JustifyVal::Between);
        }
        "justify_around" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.justify = Some(JustifyVal::Around);
        }
        "overflow_hidden" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.overflow = Some(OverflowVal::Hidden);
        }
        "overflow_scroll" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.overflow = Some(OverflowVal::Scroll);
        }
        "overflow_y_scroll" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.overflow = Some(OverflowVal::YScroll);
        }
        "overflow_x_scroll" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.overflow = Some(OverflowVal::XScroll);
        }
        "cursor_pointer" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.cursor_pointer = true;
        }
        "cursor_default" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.cursor_pointer = false;
        }
        "relative" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.relative = true;
        }
        "absolute" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.absolute = true;
        }
        "inset_0" => {
            expect_arity(call, 0).map_err(|m| arg_diag(node_id, &call.name, m))?;
            style.inset_0 = true;
        }
        "top" => style.top = Some(parse_single_length(node_id, call)?),
        "left" => style.left = Some(parse_single_length(node_id, call)?),
        "right" => style.right = Some(parse_single_length(node_id, call)?),
        "bottom" => style.bottom = Some(parse_single_length(node_id, call)?),
        "hover" => {
            if call.args.is_empty() {
                return err_arg("hover(...) expects one or more nested style calls");
            }
            for arg in &call.args {
                match arg {
                    ModifierArg::Call { name, args } if name == "bg" || name == "background" => {
                        let c = args.first().and_then(parse_color_arg)
                            .ok_or_else(|| arg_diag(node_id, "hover", "invalid hover bg color"))?;
                        style.hover_bg = Some(c);
                    }
                    ModifierArg::Call { name, args } if name == "border_color" => {
                        let c = args.first().and_then(parse_color_arg)
                            .ok_or_else(|| arg_diag(node_id, "hover", "invalid hover border_color"))?;
                        style.hover_border_color = Some(c);
                    }
                    ModifierArg::Call { name, args } if name == "text_color" => {
                        let c = args.first().and_then(parse_color_arg)
                            .ok_or_else(|| arg_diag(node_id, "hover", "invalid hover text_color"))?;
                        style.hover_text_color = Some(c);
                    }
                    ModifierArg::Call { name, args } if name == "opacity" => {
                        let v = args.first().and_then(arg_as_finite_f64)
                            .filter(|v| (0.0..=1.0).contains(v))
                            .ok_or_else(|| arg_diag(node_id, "hover", "invalid hover opacity"))?;
                        #[allow(clippy::cast_possible_truncation)]
                        {
                            style.hover_opacity = Some(v as f32);
                        }
                    }
                    _ => return err_arg("unsupported nested call in hover(...)"),
                }
            }
        }
        "on_click" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let ev = arg_as_text(&call.args[0])
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| arg_diag(node_id, &call.name, "expected event name string"))?;
            style.on_click_event = Some(ev.trim().to_owned());
        }
        "sheet" | "fullScreenCover" | "searchable" | "overlay" => {
            // Strict unidirectional presentation modifiers (`SPEC.md` v1.2.0):
            // Read one-way `attr(...)` / literal props + `:slotName` references ONLY;
            // user dismissals & search edits flow strictly upward via CustomEvent/EditControl.
            if call.args.is_empty() {
                return err_arg("expected presentation argument or :slot reference");
            }
            for arg in &call.args {
                match arg {
                    ModifierArg::Named { label, value } => match (call.name.as_str(), label.as_str(), value.as_ref()) {
                        ("sheet", "isPresented" | "open", v) => {
                            style.sheet_presented = Some(arg_as_bool_flag(v));
                        }
                        ("fullScreenCover", "isPresented" | "open", v) => {
                            style.full_screen_cover_presented = Some(arg_as_bool_flag(v));
                        }
                        ("searchable", "text" | "value", v) => {
                            style.searchable_text =
                                Some(arg_as_text(v).unwrap_or_default().to_owned());
                        }
                        ("searchable", "prompt" | "placeholder", v) => {
                            style.searchable_prompt =
                                Some(arg_as_text(v).unwrap_or_default().to_owned());
                        }
                        (_, _, ModifierArg::SlotRef(slot)) => {
                            style.slot_refs.insert(format!("{}.{}", call.name, label), slot.clone());
                        }
                        _ => return err_arg("unsupported named argument value"),
                    },
                    ModifierArg::SlotRef(slot) => {
                        style.slot_refs.insert(call.name.clone(), slot.clone());
                    }
                    ModifierArg::Bool(b) if call.name == "sheet" => {
                        style.sheet_presented = Some(*b);
                    }
                    ModifierArg::Bool(b) if call.name == "fullScreenCover" => {
                        style.full_screen_cover_presented = Some(*b);
                    }
                    ModifierArg::String(s) | ModifierArg::Ident(s) if call.name == "searchable" => {
                        style.searchable_text = Some(s.clone());
                    }
                    _ => return err_arg("expected one-way attr(...), boolean/text value, or :slot reference"),
                }
            }
        }
        // Context-specific VSS §11 shape modifiers:
        "fill" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let c = parse_color_arg(&call.args[0])
                .ok_or_else(|| arg_diag(node_id, &call.name, "invalid fill color"))?;
            style.shape_fill = Some(c);
        }
        "stroke" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let c = parse_color_arg(&call.args[0])
                .ok_or_else(|| arg_diag(node_id, &call.name, "invalid stroke color"))?;
            style.shape_stroke = Some(c);
        }
        "stroke_width" => {
            let l = parse_single_non_neg_length(node_id, call)?;
            style.shape_stroke_width = Some(l.to_px_f32());
        }
        // Context-specific VSS §11 image modifier:
        "object_fit" => {
            expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
            let mode = arg_as_text(&call.args[0])
                .and_then(|s| match s.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
                    "contain" => Some(ObjectFitVal::Contain),
                    "cover" => Some(ObjectFitVal::Cover),
                    "fill" => Some(ObjectFitVal::Fill),
                    "scale_down" | "scaledown" => Some(ObjectFitVal::ScaleDown),
                    "none" => Some(ObjectFitVal::None),
                    _ => None,
                })
                .ok_or_else(|| arg_diag(node_id, &call.name, "expected contain|cover|fill|scale_down|none"))?;
            style.object_fit = Some(mode);
        }
        other => {
            return Err(
                FyreDiagnostic::warning(
                    diag_codes::MOD_UNKNOWN,
                    format!("Unknown GPUI modifier '{other}'."),
                )
                .with_node(node_id),
            );
        }
    }
    Ok(())
}

fn expect_arity(call: &ModifierCall, expected: usize) -> Result<(), String> {
    if call.args.len() == expected {
        Ok(())
    } else {
        Err(format!("expected {expected} argument(s), got {}", call.args.len()))
    }
}

fn arg_diag(node_id: FyreNodeId, name: &str, msg: impl Into<String>) -> FyreDiagnostic {
    FyreDiagnostic::warning(
        diag_codes::MOD_INVALID_ARG,
        format!("Modifier '{name}': {}", msg.into()),
    )
    .with_node(node_id)
}

fn parse_single_length(node_id: FyreNodeId, call: &ModifierCall) -> Result<GpuiLength, FyreDiagnostic> {
    expect_arity(call, 1).map_err(|m| arg_diag(node_id, &call.name, m))?;
    parse_length_arg(&call.args[0])
        .ok_or_else(|| arg_diag(node_id, &call.name, "invalid length argument"))
}

fn parse_single_non_neg_length(
    node_id: FyreNodeId,
    call: &ModifierCall,
) -> Result<GpuiLength, FyreDiagnostic> {
    let l = parse_single_length(node_id, call)?;
    match l {
        GpuiLength::Px(v) | GpuiLength::Rem(v) | GpuiLength::Pct(v) if v < 0.0 => {
            Err(arg_diag(node_id, &call.name, "expected non-negative length"))
        }
        _ => Ok(l),
    }
}

#[must_use]
pub fn parse_length_arg(arg: &ModifierArg) -> Option<GpuiLength> {
    match arg {
        ModifierArg::Number(v, unit) if v.is_finite() => {
            #[allow(clippy::cast_possible_truncation)]
            let f = *v as f32;
            match unit.as_deref().map(str::to_ascii_lowercase).as_deref() {
                None | Some("px") => Some(GpuiLength::Px(f)),
                Some("rem") => Some(GpuiLength::Rem(f)),
                Some("%") => Some(GpuiLength::Pct(f)),
                _ => None,
            }
        }
        ModifierArg::Call { name, args } if args.len() == 1 => {
            let v = arg_as_finite_f64(&args[0])?;
            #[allow(clippy::cast_possible_truncation)]
            let f = v as f32;
            match name.to_ascii_lowercase().as_str() {
                "px" => Some(GpuiLength::Px(f)),
                "rem" | "rems" => Some(GpuiLength::Rem(f)),
                "pct" | "percent" | "relative" => Some(GpuiLength::Pct(if name == "relative" { f * 100.0 } else { f })),
                _ => None,
            }
        }
        ModifierArg::Ident(s) | ModifierArg::String(s) => {
            let t = s.trim().trim_start_matches('.').to_ascii_lowercase();
            match t.as_str() {
                "auto" => Some(GpuiLength::Auto),
                "full" => Some(GpuiLength::Pct(100.0)),
                _ => {
                    if let Some(num) = t.strip_suffix("px").and_then(|x| x.parse::<f32>().ok())
                        && num.is_finite()
                    {
                        Some(GpuiLength::Px(num))
                    } else if let Some(num) = t.strip_suffix("rem").and_then(|x| x.parse::<f32>().ok())
                        && num.is_finite()
                    {
                        Some(GpuiLength::Rem(num))
                    } else if let Some(num) = t.strip_suffix('%').and_then(|x| x.parse::<f32>().ok())
                        && num.is_finite()
                    {
                        Some(GpuiLength::Pct(num))
                    } else {
                        None
                    }
                }
            }
        }
        _ => None,
    }
}

#[must_use]
pub fn arg_as_finite_f64(arg: &ModifierArg) -> Option<f64> {
    match arg {
        ModifierArg::Number(v, None) if v.is_finite() => Some(*v),
        ModifierArg::Ident(s) | ModifierArg::String(s) => {
            s.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        }
        _ => None,
    }
}

#[must_use]
pub fn arg_as_text(arg: &ModifierArg) -> Option<&str> {
    match arg {
        ModifierArg::String(s) | ModifierArg::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn arg_as_bool_flag(arg: &ModifierArg) -> bool {
    match arg {
        ModifierArg::Bool(b) => *b,
        ModifierArg::Number(n, _) => *n != 0.0,
        ModifierArg::String(s) | ModifierArg::Ident(s) => {
            matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "open")
        }
        _ => false,
    }
}

/// Parses a CSS/GPUI color literal (`#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA`, `rgb(...)`,
/// `rgba(...)`, `hsl(...)`, or named token) into [`gpui::Hsla`].
#[must_use]
pub fn parse_color_arg(arg: &ModifierArg) -> Option<Hsla> {
    match arg {
        ModifierArg::Ident(s) | ModifierArg::String(s) => parse_color_str(s),
        ModifierArg::Call { name, args } => match name.to_ascii_lowercase().as_str() {
            "rgb" if args.len() == 3 => {
                let r = arg_as_finite_f64(&args[0])?.clamp(0.0, 255.0) / 255.0;
                let g = arg_as_finite_f64(&args[1])?.clamp(0.0, 255.0) / 255.0;
                let b = arg_as_finite_f64(&args[2])?.clamp(0.0, 255.0) / 255.0;
                #[allow(clippy::cast_possible_truncation)]
                Some(Hsla::from(Rgba { r: r as f32, g: g as f32, b: b as f32, a: 1.0 }))
            }
            "rgba" if args.len() == 4 => {
                let r = arg_as_finite_f64(&args[0])?.clamp(0.0, 255.0) / 255.0;
                let g = arg_as_finite_f64(&args[1])?.clamp(0.0, 255.0) / 255.0;
                let b = arg_as_finite_f64(&args[2])?.clamp(0.0, 255.0) / 255.0;
                let a = arg_as_finite_f64(&args[3])?.clamp(0.0, 1.0);
                #[allow(clippy::cast_possible_truncation)]
                Some(Hsla::from(Rgba { r: r as f32, g: g as f32, b: b as f32, a: a as f32 }))
            }
            "hsl" | "hsla" if args.len() == 3 || args.len() == 4 => {
                let h = (arg_as_finite_f64(&args[0])?.rem_euclid(360.0)) / 360.0;
                let s = parse_pct_or_unit(&args[1])?.clamp(0.0, 1.0);
                let l = parse_pct_or_unit(&args[2])?.clamp(0.0, 1.0);
                let a = if args.len() == 4 {
                    arg_as_finite_f64(&args[3])?.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                #[allow(clippy::cast_possible_truncation)]
                Some(gpui::hsla(h as f32, s as f32, l as f32, a as f32))
            }
            _ => None,
        },
        _ => None,
    }
}

fn parse_pct_or_unit(arg: &ModifierArg) -> Option<f64> {
    match arg {
        ModifierArg::Number(v, Some(u)) if u == "%" && v.is_finite() => Some(*v / 100.0),
        ModifierArg::Number(v, None) if v.is_finite() => {
            Some(if *v > 1.0 { *v / 100.0 } else { *v })
        }
        _ => None,
    }
}

/// Parses a color string (`#RGB`, `#RRGGBB`, `#RRGGBBAA`, `0xRRGGBB`, or named color).
#[must_use]
pub fn parse_color_str(raw: &str) -> Option<Hsla> {
    let trimmed = raw.trim().trim_start_matches('.');
    if let Some(hex) = trimmed.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        return parse_hex_color(hex);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "transparent" | "clear" => Some(gpui::transparent_black()),
        "white" => parse_hex_color("ffffff"),
        "black" => parse_hex_color("000000"),
        "primary" => parse_hex_color("f8fafc"),
        "secondary" | "muted" => parse_hex_color("94a3b8"),
        "accent" => parse_hex_color("ff5a1f"),
        "destructive" | "red" => parse_hex_color("ef4444"),
        "orange" => parse_hex_color("f97316"),
        "amber" => parse_hex_color("f59e0b"),
        "yellow" => parse_hex_color("eab308"),
        "green" => parse_hex_color("22c55e"),
        "emerald" => parse_hex_color("10b981"),
        "teal" => parse_hex_color("14b8a6"),
        "cyan" => parse_hex_color("06b6d4"),
        "sky" => parse_hex_color("38bdf8"),
        "blue" => parse_hex_color("3b82f6"),
        "indigo" => parse_hex_color("6366f1"),
        "violet" => parse_hex_color("8b5cf6"),
        "purple" => parse_hex_color("a855f7"),
        "pink" => parse_hex_color("ec4899"),
        "rose" => parse_hex_color("f43f5e"),
        "slate" => parse_hex_color("64748b"),
        "gray" | "zinc" | "neutral" => parse_hex_color("71717a"),
        _ => None,
    }
}

fn parse_hex_color(hex: &str) -> Option<Hsla> {
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            (r, g, b, 255)
        }
        4 => {
            let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
            let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
            let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
            let a = u8::from_str_radix(&hex[3..4], 16).ok()? * 17;
            (r, g, b, a)
        }
        6 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            (r, g, b, 255)
        }
        8 => {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
            (r, g, b, a)
        }
        _ => return None,
    };
    Some(Hsla::from(Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: f32::from(a) / 255.0,
    }))
}

fn parse_font_weight_arg(arg: &ModifierArg) -> Option<FontWeight> {
    match arg {
        ModifierArg::Number(v, None) if v.is_finite() && (100.0..=950.0).contains(v) => {
            #[allow(clippy::cast_possible_truncation)]
            Some(FontWeight(*v as f32))
        }
        ModifierArg::Ident(s) | ModifierArg::String(s) => {
            match s.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
                "thin" | "100" => Some(FontWeight::THIN),
                "extralight" | "extra_light" | "200" => Some(FontWeight::EXTRA_LIGHT),
                "light" | "300" => Some(FontWeight::LIGHT),
                "normal" | "regular" | "400" => Some(FontWeight::NORMAL),
                "medium" | "500" => Some(FontWeight::MEDIUM),
                "semibold" | "semi_bold" | "600" => Some(FontWeight::SEMIBOLD),
                "bold" | "700" => Some(FontWeight::BOLD),
                "extrabold" | "extra_bold" | "800" => Some(FontWeight::EXTRA_BOLD),
                "black" | "heavy" | "900" => Some(FontWeight::BLACK),
                _ => None,
            }
        }
        _ => None,
    }
}

// ============================================================================
// Zero-Dependency Bounded Lexer & Recursive-Descent Parser (`SPEC.md` §6.2)
// ============================================================================

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Number(f64, Option<String>),
    Str(String),
    SlotRef(String),
    Dot,
    LParen,
    RParen,
    Comma,
    Colon,
    Semi,
    LBrace,
    RBrace,
}

fn parse_modifier_chain_uncached(source: &str) -> ParsedModifierChain {
    let mut out = ParsedModifierChain::default();
    if source.len() > MAX_STYLE_BYTES {
        out.budget_exceeded = true;
        out.diagnostics.push(FyreDiagnostic::warning(
            diag_codes::MOD_LIMIT_EXCEEDED,
            format!("Style length {} exceeds 32 KiB DoS budget.", source.len()),
        ));
        return out;
    }

    let tokens = match lex_modifiers(source) {
        Ok(toks) => toks,
        Err(msg) => {
            out.budget_exceeded = true;
            out.diagnostics.push(FyreDiagnostic::warning(diag_codes::MOD_LIMIT_EXCEEDED, msg));
            return out;
        }
    };

    let mut parser = Parser { tokens, pos: 0, ast_nodes: 0, diags: Vec::new(), budget_hit: false };
    while !parser.at_eof() {
        parser.skip_separators();
        if parser.at_eof() {
            break;
        }
        if out.calls.len() >= MAX_MODIFIERS_PER_NODE {
            parser.push_limit(format!(
                "Exceeded maximum {MAX_MODIFIERS_PER_NODE} modifiers in style chain."
            ));
            break;
        }
        match parser.parse_modifier_call(0) {
            Some(call) => out.calls.push(call),
            None => {
                if parser.budget_hit {
                    break;
                }
                // Advance past bad token to continue parsing remaining valid modifiers.
                parser.pos += 1;
            }
        }
    }
    out.diagnostics = parser.diags;
    out.budget_exceeded = parser.budget_hit;
    out
}

fn lex_modifiers(src: &str) -> Result<Vec<Token>, String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 >= len {
                return Err("Unterminated /* comment in modifier string.".to_owned());
            }
            i += 2;
            continue;
        }
        match b {
            b'.' => {
                // Distinguish `.5` leading decimal vs `.flex()` chain dot or `.primary` enum token.
                if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    let (tok, next) = lex_number(src, i)?;
                    out.push(tok);
                    i = next;
                } else {
                    out.push(Token::Dot);
                    i += 1;
                }
            }
            b'(' => {
                out.push(Token::LParen);
                i += 1;
            }
            b')' => {
                out.push(Token::RParen);
                i += 1;
            }
            b',' => {
                out.push(Token::Comma);
                i += 1;
            }
            b';' => {
                out.push(Token::Semi);
                i += 1;
            }
            b'{' => {
                out.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                out.push(Token::RBrace);
                i += 1;
            }
            b':' => {
                if bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_') {
                    let start = i + 1;
                    let mut end = start;
                    while end < len && is_ident_cont(bytes[end]) {
                        end += 1;
                    }
                    out.push(Token::SlotRef(src[start..end].to_owned()));
                    i = end;
                } else {
                    out.push(Token::Colon);
                    i += 1;
                }
            }
            b'$' => {
                return Err(
                    "Two-way '$' binding syntax is forbidden in VML 2.1.0 / VSS 1.1.0; use one-way attr(...) + CustomEvent/EditControl."
                        .to_owned(),
                );
            }
            b'<' => {
                // Angle-bracketed VSS 1.1.0 `attr(..., type(<color>))` type token.
                let start = i;
                i += 1;
                while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                    i += 1;
                }
                if bytes.get(i) != Some(&b'>') || i <= start + 1 {
                    return Err("Malformed angle-bracketed type token in modifier string.".to_owned());
                }
                i += 1;
                out.push(Token::Ident(src[start..i].to_owned()));
            }
            b'*' => {
                out.push(Token::Ident("*".to_owned()));
                i += 1;
            }
            b'"' | b'\'' => {
                let (s, next) = lex_string(src, i)?;
                out.push(Token::Str(s));
                i = next;
            }
            b'#' => {
                let start = i;
                i += 1;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                out.push(Token::Ident(src[start..i].to_owned()));
            }
            b'0'..=b'9' => {
                let (tok, next) = lex_number(src, i)?;
                out.push(tok);
                i = next;
            }
            b'-' if bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit() || *c == b'.') => {
                let (tok, next) = lex_number(src, i)?;
                out.push(tok);
                i = next;
            }
            _ if b.is_ascii_alphabetic() || b == b'_' || b == b'-' => {
                let start = i;
                while i < len && (is_ident_cont(bytes[i]) || bytes[i] == b'-') {
                    i += 1;
                }
                out.push(Token::Ident(src[start..i].to_owned()));
            }
            _ => {
                let ch = src[i..].chars().next().unwrap_or('\u{FFFD}');
                return Err(format!("Unexpected character '{ch}' in modifier string."));
            }
        }
    }
    Ok(out)
}

fn lex_string(src: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = src.as_bytes();
    let quote = bytes[start];
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return Err("Unterminated escape in modifier string literal.".to_owned());
            }
            let escaped = src[i..]
                .chars()
                .next()
                .ok_or_else(|| "Invalid UTF-8 in escape sequence.".to_owned())?;
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            i += escaped.len_utf8();
            continue;
        }
        if b == quote {
            return Ok((out, i + 1));
        }
        let ch = src[i..].chars().next().ok_or_else(|| "Invalid UTF-8 in string.".to_owned())?;
        out.push(ch);
        i += ch.len_utf8();
    }
    Err("Unterminated string literal in modifier expression.".to_owned())
}

fn lex_number(src: &str, start: usize) -> Result<(Token, usize), String> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = start;
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    // Support 0xRRGGBB hex color literals directly.
    if bytes.get(i) == Some(&b'0') && matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
        i += 2;
        while i < len && bytes[i].is_ascii_hexdigit() {
            i += 1;
        }
        return Ok((Token::Ident(src[start..i].to_owned()), i));
    }
    while i < len && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    let num_str = &src[start..i];
    let val = num_str.parse::<f64>().map_err(|_| format!("Invalid number '{num_str}'"))?;
    if !val.is_finite() {
        return Err(format!("Non-finite number '{num_str}'"));
    }
    let unit_start = i;
    if bytes.get(i) == Some(&b'%') {
        i += 1;
    } else {
        while i < len && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
    }
    let unit = (i > unit_start).then(|| src[unit_start..i].to_owned());
    Ok((Token::Number(val, unit), i))
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    ast_nodes: usize,
    diags: Vec<FyreDiagnostic>,
    budget_hit: bool,
}

impl Parser {
    fn at_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn bump_ast(&mut self) -> bool {
        self.ast_nodes += 1;
        if self.ast_nodes > MAX_AST_NODES {
            self.push_limit(format!("Exceeded AST node budget ({MAX_AST_NODES})."));
            false
        } else {
            true
        }
    }

    fn push_limit(&mut self, msg: String) {
        self.budget_hit = true;
        if self.diags.len() < MAX_PARSE_ISSUES {
            self.diags.push(FyreDiagnostic::warning(diag_codes::MOD_LIMIT_EXCEEDED, msg));
        }
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek(), Some(Token::Semi | Token::Dot)) {
            self.pos += 1;
        }
    }

    fn parse_modifier_call(&mut self, depth: usize) -> Option<ModifierCall> {
        if depth > MAX_EXPR_DEPTH {
            self.push_limit(format!("Exceeded maximum expression nesting depth ({MAX_EXPR_DEPTH})."));
            return None;
        }
        if !self.bump_ast() {
            return None;
        }
        if matches!(self.peek(), Some(Token::LBrace | Token::RBrace)) {
            self.push_limit("Disallowed brace / trailing closure syntax in modifier.".to_owned());
            return None;
        }
        let name = match self.peek()? {
            Token::Ident(s) => s.clone(),
            _ => {
                self.push_limit("Expected modifier identifier.".to_owned());
                return None;
            }
        };
        if DISALLOWED_KEYWORDS.contains(&name.as_str()) {
            self.push_limit(format!("Disallowed host-language keyword '{name}' in modifier."));
            return None;
        }
        self.pos += 1;

        let mut args = Vec::new();
        if matches!(self.peek(), Some(Token::LParen)) {
            self.pos += 1;
            let mut arg_depth_guard = 0usize;
            while !self.at_eof() && !matches!(self.peek(), Some(Token::RParen)) {
                arg_depth_guard += 1;
                if arg_depth_guard > MAX_AST_NODES {
                    self.push_limit("Argument list exceeded AST budget.".to_owned());
                    return None;
                }
                let arg = self.parse_arg(depth + 1)?;
                args.push(arg);
                // Support VSS 1.1.0 space-separated `type(<type>|*)` inside `attr(name type(<color>), #fff)`.
                if name.eq_ignore_ascii_case("attr")
                    && args.len() == 1
                    && matches!(self.peek(), Some(Token::Ident(id)) if id.eq_ignore_ascii_case("type"))
                    && matches!(self.peek_at(1), Some(Token::LParen))
                {
                    let type_arg = self.parse_arg(depth + 1)?;
                    args.push(type_arg);
                }
                if matches!(self.peek(), Some(Token::Comma)) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !matches!(self.peek(), Some(Token::RParen)) {
                self.push_limit(format!("Unclosed '(' in modifier '{name}'."));
                return None;
            }
            self.pos += 1;
        }

        if matches!(self.peek(), Some(Token::LBrace)) {
            self.push_limit(format!("Disallowed trailing closure '{{ ... }}' after '{name}'."));
            return None;
        }

        Some(ModifierCall { name, args })
    }

    fn parse_arg(&mut self, depth: usize) -> Option<ModifierArg> {
        if depth > MAX_EXPR_DEPTH {
            self.push_limit(format!("Exceeded maximum expression nesting depth ({MAX_EXPR_DEPTH})."));
            return None;
        }
        if !self.bump_ast() {
            return None;
        }
        if matches!(self.peek(), Some(Token::LBrace | Token::RBrace)) {
            self.push_limit("Disallowed brace expression in modifier argument.".to_owned());
            return None;
        }
        // Allow leading `.` on nested call or enum token (e.g., `.hover(.bg(#334155))`, `.primary`)
        let had_dot = if matches!(self.peek(), Some(Token::Dot)) {
            self.pos += 1;
            true
        } else {
            false
        };

        let tok = self.peek()?.clone();
        match tok {
            Token::Number(n, u) => {
                self.pos += 1;
                Some(ModifierArg::Number(n, u))
            }
            Token::Str(s) => {
                self.pos += 1;
                Some(ModifierArg::String(s))
            }
            Token::SlotRef(slot) => {
                self.pos += 1;
                Some(ModifierArg::SlotRef(slot))
            }
            Token::Ident(ident) => {
                if DISALLOWED_KEYWORDS.contains(&ident.as_str()) {
                    self.push_limit(format!("Disallowed host-language keyword '{ident}' in argument."));
                    return None;
                }
                // Named argument `label: value`
                if !had_dot && matches!(self.peek_at(1), Some(Token::Colon)) {
                    self.pos += 2;
                    let value = self.parse_arg(depth + 1)?;
                    return Some(ModifierArg::Named { label: ident, value: Box::new(value) });
                }
                // Nested call `rgb(1, 2, 3)` / `.bg(#111)` / `attr(data-x, 12)`
                if matches!(self.peek_at(1), Some(Token::LParen)) {
                    let call = self.parse_modifier_call(depth + 1)?;
                    return Some(ModifierArg::Call { name: call.name, args: call.args });
                }
                self.pos += 1;
                if !had_dot && ident == "true" {
                    Some(ModifierArg::Bool(true))
                } else if !had_dot && ident == "false" {
                    Some(ModifierArg::Bool(false))
                } else {
                    Some(ModifierArg::Ident(ident))
                }
            }
            Token::LParen => {
                self.pos += 1;
                let inner = self.parse_arg(depth + 1)?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    self.push_limit("Unclosed parenthesized argument expression.".to_owned());
                    return None;
                }
                self.pos += 1;
                Some(inner)
            }
            _ => {
                self.push_limit("Unexpected token in modifier argument.".to_owned());
                None
            }
        }
    }
}
