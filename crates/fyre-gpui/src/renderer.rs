//! Pure composable GPUI `AnyElement` / `Div` tree renderer for all 57 built-in exact
//! PascalCase GPUI VML elements, custom fault-isolated views (`FYRE-VIEW-001`),
//! transparent unknown-tag fallbacks (`FYRE-TAG-001`/`002`), zero-copy `&FyreNodeStore`
//! traversal, live `GeometrySnapshot` prepaint bounds measurement via `gpui::canvas`,
//! `FocusHandle`, `ScrollHandle`, `gpui::uniform_list`, smooth `with_animation` transitions,
//! modal sheets/covers preserving background DOM, editable FIFO prompt dialogs, and
//! 4-tier lifecycle overlays (`SPEC.md` §5, §9, §10).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use fyre_bridge::{
    FyreColorScheme, FyreControlState, FyreCssEnv, FyreDiagnostic, FyreDiagnosticLog,
    FyreDialogKind, FyreDialogResponse, FyreHost, FyreInputEvent, FyreLifecyclePresentation,
    FyreNodeId, FyreNodeKind, FyreRect, FyreScrollAnchor, FyreScrollMetrics, FyreTabId,
    GeometrySnapshot, LocalVmlMockHost, UrlContext, diag_codes, key_modifiers,
};
use gpui::{
    Animation, AnimationExt, AnyElement, AnyView, App, AppContext, Bounds, ClickEvent, Context,
    ElementId, FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Pixels, Point, Render, Rgba, ScrollHandle, StatefulInteractiveElement, Styled,
    Subscription, Window, WindowAppearance, canvas, div, fill, px, uniform_list,
};

use crate::controls::{
    SliderDragState, TextInputState, render_form_control_leaf, render_interactive_text_input,
};
use crate::engine::{FyreEngine, FyreTabSession};
use crate::media::{AsyncImagePhase, FyreImageLoader};
use crate::media_shapes::{render_async_image_fallback, render_media_and_shape_leaf};
use crate::modifiers::{GpuiModifierParser, GpuiResolvedStyle};
use crate::navigation::ActiveModalPresentation;
use crate::registry::{CustomViewContext, FyreElementRegistry, TagLookupResult};
use crate::safe_attributes::{
    AriaChecked, FyreAccessibilityNode, FyreAccessibilityTree, SafeAttributes,
};
use crate::store::{FyreNode, FyreNodeStore, PendingScrollRequest};

/// Structural limit for `<Table>` columns (`SPEC.md` §5.4 / `FYRE-VIEW-002`).
pub const MAX_TABLE_COLUMNS: usize = 16;

/// Maximum GPUI visual element nesting depth emitted before flattening deeper descendants
/// iteratively (`FYRE-VIEW-002`). Keeps GPUI's internal recursive layout/prepaint/paint/drop
/// traversal strictly stack-safe even on 2,000+ deep VML trees in Debug builds.
pub const MAX_GPUI_RENDER_DEPTH: usize = 64;

/// Live virtualization metrics recorded for each `<UniformList>` node (`O(visible_rows)`).
#[derive(Debug, Default)]
pub struct UniformListVirtualizationStats {
    pub total_rows: AtomicUsize,
    pub last_rendered_row_count: AtomicUsize,
    pub cumulative_rendered_rows: AtomicUsize,
}

impl UniformListVirtualizationStats {
    #[must_use]
    pub fn total_rows(&self) -> usize {
        self.total_rows.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn last_rendered_row_count(&self) -> usize {
        self.last_rendered_row_count.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn cumulative_rendered_rows(&self) -> usize {
        self.cumulative_rendered_rows.load(Ordering::Acquire)
    }
}

/// Theme palette synchronized with `FyreColorScheme` (`dark` vs `light`).
#[derive(Debug, Clone, Copy)]
pub struct GpuiThemePalette {
    pub canvas_bg: Hsla,
    pub surface_bg: Hsla,
    pub surface_alt: Hsla,
    pub border: Hsla,
    pub text_primary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_text: Hsla,
    pub destructive: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
}

impl GpuiThemePalette {
    #[must_use]
    pub fn for_scheme(scheme: FyreColorScheme) -> Self {
        match scheme {
            FyreColorScheme::Dark => Self {
                canvas_bg: hex(0x0b1020),
                surface_bg: hex(0x131b2e),
                surface_alt: hex(0x1e293b),
                border: hex(0x334155),
                text_primary: hex(0xf8fafc),
                text_muted: hex(0x94a3b8),
                accent: hex(0xff5a1f),
                accent_text: hex(0xffffff),
                destructive: hex(0xef4444),
                success: hex(0x10b981),
                warning: hex(0xf59e0b),
            },
            FyreColorScheme::Light => Self {
                canvas_bg: hex(0xf8fafc),
                surface_bg: hex(0xffffff),
                surface_alt: hex(0xf1f5f9),
                border: hex(0xcbd5e1),
                text_primary: hex(0x0f172a),
                text_muted: hex(0x475569),
                accent: hex(0xea580c),
                accent_text: hex(0xffffff),
                destructive: hex(0xdc2626),
                success: hex(0x059669),
                warning: hex(0xd97706),
            },
        }
    }
}

#[must_use]
fn hex(rgb: u32) -> Hsla {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    Hsla::from(Rgba { r, g, b, a: 1.0 })
}

pub type InputCallbackFn = Arc<dyn Fn(FyreTabId, FyreInputEvent, &mut Window, &mut App) + Send + Sync>;
pub type RouteCallbackFn = Arc<dyn Fn(FyreTabId, String, &mut Window, &mut App) + Send + Sync>;
pub type DialogCallbackFn =
    Arc<dyn Fn(FyreTabId, u64, FyreDialogResponse, &mut Window, &mut App) + Send + Sync>;
pub type TabCallbackFn = Arc<dyn Fn(FyreTabId, &mut Window, &mut App) + Send + Sync>;

/// Interactive callback hooks supplied by the GPUI root view to bridge DOM clicks, edits,
/// hover, focus, keys, dialog answers, and lifecycle actions back into [`FyreEngine`].
#[derive(Clone)]
pub struct FyreRenderCallbacks {
    pub on_input: InputCallbackFn,
    pub on_navigate: RouteCallbackFn,
    pub on_lifecycle_action: RouteCallbackFn,
    pub on_dialog_respond: DialogCallbackFn,
    pub on_dismiss_modal: TabCallbackFn,
    pub on_dismiss_banner: TabCallbackFn,
}

impl Default for FyreRenderCallbacks {
    fn default() -> Self {
        Self {
            on_input: Arc::new(|_, _, _, _| {}),
            on_navigate: Arc::new(|_, _, _, _| {}),
            on_lifecycle_action: Arc::new(|_, _, _, _| {}),
            on_dialog_respond: Arc::new(|_, _, _, _, _| {}),
            on_dismiss_modal: Arc::new(|_, _, _| {}),
            on_dismiss_banner: Arc::new(|_, _, _| {}),
        }
    }
}

/// Snapshot of animated box style properties for smooth GPUI `with_animation` transitions.
#[derive(Debug, Clone, Copy)]
pub struct AnimVisualSnapshot {
    pub width: Option<f32>,
    pub height: Option<f32>,
    pub bg: Option<Hsla>,
    pub rounded: Option<f32>,
}

impl AnimVisualSnapshot {
    fn from_style(style: &GpuiResolvedStyle) -> Self {
        Self {
            width: style.w.map(|l| l.to_px_f32()),
            height: style.h.map(|l| l.to_px_f32()),
            bg: style.bg,
            rounded: style.rounded.map(|l| l.to_px_f32()),
        }
    }

    fn differs_from(&self, other: &Self) -> bool {
        let f_diff = |a: Option<f32>, b: Option<f32>| match (a, b) {
            (Some(x), Some(y)) => (x - y).abs() > 0.5,
            (None, None) => false,
            _ => true,
        };
        f_diff(self.width, other.width)
            || f_diff(self.height, other.height)
            || f_diff(self.rounded, other.rounded)
            || self.bg != other.bg
    }
}

#[derive(Debug, Clone)]
pub struct AnimTransitionState {
    pub from: AnimVisualSnapshot,
    pub to: AnimVisualSnapshot,
    pub generation: u64,
}

/// Persistent per-node GPUI `FocusHandle`, `ScrollHandle`, text-input cursor state, slider drag
/// state, picker dropdown state, and animation transition snapshots — automatically pruned on
/// node unmount/navigation so handles never leak.
#[derive(Default)]
pub struct GpuiHandleCache {
    pub focus_handles: HashMap<FyreNodeId, FocusHandle>,
    pub scroll_handles: HashMap<FyreNodeId, ScrollHandle>,
    pub text_inputs: HashMap<FyreNodeId, Arc<Mutex<TextInputState>>>,
    pub slider_drags: HashMap<FyreNodeId, Arc<Mutex<SliderDragState>>>,
    pub open_picker: Arc<Mutex<Option<FyreNodeId>>>,
    pub dialog_prompt_drafts: HashMap<u64, Arc<Mutex<TextInputState>>>,
    pub dialog_prompt_focus: HashMap<u64, FocusHandle>,
    pub anim_transitions: HashMap<String, AnimTransitionState>,
    pub searchable_inputs: HashMap<FyreNodeId, Arc<Mutex<TextInputState>>>,
    pub searchable_focus: HashMap<FyreNodeId, FocusHandle>,
    pub uniform_list_stats: HashMap<FyreNodeId, Arc<UniformListVirtualizationStats>>,
}

impl GpuiHandleCache {
    pub fn focus_handle(&mut self, node_id: FyreNodeId, cx: &mut App) -> FocusHandle {
        self.focus_handles.entry(node_id).or_insert_with(|| cx.focus_handle()).clone()
    }

    pub fn scroll_handle(&mut self, node_id: FyreNodeId) -> ScrollHandle {
        self.scroll_handles.entry(node_id).or_default().clone()
    }

    pub fn text_input_state(
        &mut self,
        node_id: FyreNodeId,
        committed_value: &str,
    ) -> Arc<Mutex<TextInputState>> {
        let entry = self
            .text_inputs
            .entry(node_id)
            .or_insert_with(|| Arc::new(Mutex::new(TextInputState::new(committed_value.to_owned()))));
        {
            let mut st = entry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.sync_external(committed_value);
        }
        Arc::clone(entry)
    }

    pub fn slider_drag_state(&mut self, node_id: FyreNodeId) -> Arc<Mutex<SliderDragState>> {
        Arc::clone(
            self.slider_drags
                .entry(node_id)
                .or_insert_with(|| Arc::new(Mutex::new(SliderDragState::default()))),
        )
    }

    pub fn prompt_input_state(
        &mut self,
        dialog_id: u64,
        default_text: &str,
    ) -> Arc<Mutex<TextInputState>> {
        Arc::clone(self.dialog_prompt_drafts.entry(dialog_id).or_insert_with(|| {
            Arc::new(Mutex::new(TextInputState::new(default_text.to_owned())))
        }))
    }

    pub fn prompt_focus_handle(&mut self, dialog_id: u64, cx: &mut App) -> (FocusHandle, bool) {
        let mut newly_created = false;
        let fh = self
            .dialog_prompt_focus
            .entry(dialog_id)
            .or_insert_with(|| {
                newly_created = true;
                cx.focus_handle()
            })
            .clone();
        (fh, newly_created)
    }

    pub fn searchable_input(
        &mut self,
        node_id: FyreNodeId,
        initial: &str,
        cx: &mut App,
    ) -> (Arc<Mutex<TextInputState>>, FocusHandle) {
        let st = Arc::clone(self.searchable_inputs.entry(node_id).or_insert_with(|| {
            Arc::new(Mutex::new(TextInputState::new(initial.to_owned())))
        }));
        {
            let mut g = st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            g.sync_external(initial);
        }
        let fh = self
            .searchable_focus
            .entry(node_id)
            .or_insert_with(|| cx.focus_handle())
            .clone();
        (st, fh)
    }

    pub fn uniform_list_stats(
        &mut self,
        node_id: FyreNodeId,
    ) -> Arc<UniformListVirtualizationStats> {
        Arc::clone(
            self.uniform_list_stats
                .entry(node_id)
                .or_insert_with(|| Arc::new(UniformListVirtualizationStats::default())),
        )
    }

    /// Prunes all handles for nodes that have been unmounted or replaced on navigation/reset.
    pub fn prune(&mut self, store: &FyreNodeStore, active_dialog_id: Option<u64>) {
        let live = store.nodes();
        self.focus_handles.retain(|id, _| live.contains_key(id));
        self.scroll_handles.retain(|id, _| live.contains_key(id));
        self.text_inputs.retain(|id, _| live.contains_key(id));
        self.slider_drags.retain(|id, _| live.contains_key(id));
        self.searchable_inputs.retain(|id, _| live.contains_key(id));
        self.searchable_focus.retain(|id, _| live.contains_key(id));
        self.uniform_list_stats.retain(|id, _| live.contains_key(id));
        {
            let mut open = self
                .open_picker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pid) = *open
                && !live.contains_key(&pid)
            {
                *open = None;
            }
        }
        self.dialog_prompt_drafts.retain(|&id, _| Some(id) == active_dialog_id);
        self.dialog_prompt_focus.retain(|&id, _| Some(id) == active_dialog_id);
    }

    /// Processes queued `RenderOp::ScrollTo` and `RenderOp::ScrollIntoView` commands on live
    /// GPUI [`ScrollHandle`]s and publishes updated scroll metrics to `GeometrySnapshot`.
    pub fn apply_pending_scrolls(
        &mut self,
        requests: Vec<PendingScrollRequest>,
        geometry: &GeometrySnapshot,
    ) {
        for req in requests {
            match req {
                PendingScrollRequest::ScrollTo { node_id, x, y, .. } => {
                    let handle = self.scroll_handle(node_id);
                    #[allow(clippy::cast_possible_truncation)]
                    handle.set_offset(Point::new(px(-(x as f32)), px(-(y as f32))));
                    let bounds = handle.bounds();
                    let max_off = handle.max_offset();
                    geometry.update_scroll(
                        node_id,
                        FyreScrollMetrics {
                            offset_x: x,
                            offset_y: y,
                            content_width: f64::from(f32::from(bounds.size.width + max_off.width)),
                            content_height: f64::from(f32::from(
                                bounds.size.height + max_off.height,
                            )),
                            viewport_width: f64::from(f32::from(bounds.size.width)),
                            viewport_height: f64::from(f32::from(bounds.size.height)),
                        },
                    );
                }
                PendingScrollRequest::ScrollIntoView { node_id, anchor, .. } => {
                    let handle = self.scroll_handle(node_id);
                    match anchor {
                        FyreScrollAnchor::Bottom => handle.scroll_to_bottom(),
                        FyreScrollAnchor::Top | FyreScrollAnchor::Leading => {
                            handle.set_offset(Point::new(px(0.0), px(0.0)));
                        }
                        _ => handle.scroll_to_item(0),
                    }
                    let offset = handle.offset();
                    let bounds = handle.bounds();
                    let max_off = handle.max_offset();
                    geometry.update_scroll(
                        node_id,
                        FyreScrollMetrics {
                            offset_x: f64::from(-f32::from(offset.x)),
                            offset_y: f64::from(-f32::from(offset.y)),
                            content_width: f64::from(f32::from(bounds.size.width + max_off.width)),
                            content_height: f64::from(f32::from(
                                bounds.size.height + max_off.height,
                            )),
                            viewport_width: f64::from(f32::from(bounds.size.width)),
                            viewport_height: f64::from(f32::from(bounds.size.height)),
                        },
                    );
                }
            }
        }
    }
}

/// Borrowed runtime context passed through the stack-safe iterative renderer.
struct RenderCtx<'a> {
    tab_id: FyreTabId,
    session_ref: Option<&'a FyreTabSession>,
    accessibility: &'a mut FyreAccessibilityTree,
    registry: &'a Arc<RwLock<FyreElementRegistry>>,
    modifier_parser: &'a Arc<GpuiModifierParser>,
    image_loader: &'a Arc<FyreImageLoader>,
    diagnostics: &'a mut FyreDiagnosticLog,
    geometry: &'a Arc<GeometrySnapshot>,
    handles: &'a mut GpuiHandleCache,
    callbacks: &'a FyreRenderCallbacks,
    palette: GpuiThemePalette,
    reduced_motion: bool,
}

impl RenderCtx<'_> {
    fn resolve_style(
        &mut self,
        node_id: FyreNodeId,
        tag_name: &str,
        resolved_styles: &[String],
        inline_style: Option<&str>,
        attrs: &BTreeMap<String, String>,
    ) -> GpuiResolvedStyle {
        let mut stmts: Vec<String> = resolved_styles.to_vec();
        if stmts.is_empty()
            && let Some(raw) = inline_style
            && !raw.trim().is_empty()
        {
            stmts.push(raw.to_owned());
        }
        if stmts.is_empty() {
            return GpuiResolvedStyle::default();
        }
        let (style, diags) = {
            let reg =
                self.registry.read().unwrap_or_else(std::sync::PoisonError::into_inner);
            let modifier_gen = reg.modifier_generation();
            self.modifier_parser.resolve_statements(
                node_id,
                tag_name,
                &stmts,
                attrs,
                reg.custom_modifiers(),
                modifier_gen,
            )
        };
        for d in diags {
            self.diagnostics.record(d);
        }
        style
    }
}

/// Native GPUI hover tooltip view created lazily when the user hovers a `<Tooltip>` target.
struct FyreTooltipView {
    text: String,
    palette: GpuiThemePalette,
}

impl Render for FyreTooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(6.0))
            .bg(self.palette.surface_bg)
            .border_1()
            .border_color(self.palette.border)
            .rounded(px(6.0))
            .shadow_md()
            .text_size(px(12.0))
            .text_color(self.palette.text_primary)
            .child(self.text.clone())
    }
}

/// Composes a complete live GPUI [`AnyElement`] tree for `tab_id` inside `engine` by borrowing
/// `&FyreNodeStore` directly (ZERO per-frame `export_subtree` / DOM deep-clone!), including
/// real Sheet/FullScreenCover modals preserving background DOM, editable FIFO dialogs,
/// non-blocking error banners, 4-tier lifecycle overlays, and live `GeometrySnapshot` bounds.
#[allow(clippy::too_many_lines)]
pub fn render_tab_tree<H: FyreHost>(
    engine: &mut FyreEngine<H>,
    tab_id: FyreTabId,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(parts) = engine.render_parts_mut(tab_id) else {
        engine.diagnostics_mut().record(FyreDiagnostic::warning(
            diag_codes::ENV_DETACHED,
            format!("Rendered Fyre view outside an active session for {tab_id}."),
        ));
        return div().into_any_element();
    };

    // Side-effects (remote fonts & GPUI capability actions) are drained via
    // `engine.take_pending_gpui_side_effects()` and flushed by the caller AFTER releasing
    // any `engine.lock()` so re-entrant GPUI callbacks can never deadlock!
    let palette = GpuiThemePalette::for_scheme(parts.color_scheme);
    let geometry = Arc::clone(&parts.session.geometry);
    let pending_scrolls = parts.session.store.drain_scroll_requests();
    handles.apply_pending_scrolls(pending_scrolls, &geometry);

    let active_dialog = parts.session.navigation.active_dialog().cloned();
    handles.prune(&parts.session.store, active_dialog.as_ref().map(|d| d.id));

    let is_frozen = parts.session.navigation.is_rendering_frozen_snapshot();
    let effective_lifecycle = parts.session.effective_lifecycle_presentation();
    let active_lifecycle_tpl = parts.session.active_lifecycle.as_ref().map(|(t, _)| t.clone());
    let active_modal = parts.session.navigation.active_modal().cloned();
    let error_banner = parts.session.navigation.error_banner().cloned();
    let focused_node = parts.session.store.focused_node_id();

    // Sync programmatic `RenderOp::SetFocus` onto GPUI's `FocusHandle` (`SPEC.md` §10.4).
    if let Some(focus_id) = focused_node {
        let fh = handles.focus_handle(focus_id, cx);
        if !fh.is_focused(window) {
            fh.focus(window);
        }
    }

    // Extract the live accessibility tree for this render pass (preserving live-region cache),
    // then reborrow `parts.session` immutably -> zero-copy!
    let mut accessibility = std::mem::take(&mut parts.session.accessibility);
    accessibility.begin_frame();
    let session_ref: &FyreTabSession = &*parts.session;
    let mut rctx = RenderCtx {
        tab_id,
        session_ref: Some(session_ref),
        accessibility: &mut accessibility,
        registry: parts.registry,
        modifier_parser: parts.modifier_parser,
        image_loader: parts.image_loader,
        diagnostics: parts.diagnostics,
        geometry: &geometry,
        handles,
        callbacks,
        palette,
        reduced_motion: parts.reduced_motion,
    };

    let mut root_container = div()
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .w_full()
        .h_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .bg(palette.canvas_bg)
        .text_color(palette.text_primary);

    // 1. Primary body:
    //    - If a Sheet/FullScreenCover modal is active AND we preserved the underlying page in
    //      `modal_background_store`, render the cached Arc background DOM underneath the modal!
    //    - If rendering a frozen back-stack snapshot, borrow `snap.cached_store()` in O(1) (ZERO cloning!).
    //    - Otherwise borrow `&session_ref.store` directly with ZERO cloning!
    let body_el = if active_modal.is_some()
        && let Some(ref bg_store) = session_ref.modal_background_store
        && let Some(bg_root) = bg_store.root_id()
    {
        let mut z = 1i64;
        render_subtree_iterative(&mut rctx, bg_store, bg_root, true, false, &mut z, window, cx)
    } else if is_frozen {
        if let Some(snap) = session_ref.navigation.active_frozen_snapshot() {
            let frozen_store = snap.cached_store();
            if let Some(rid) = frozen_store.root_id() {
                let mut z = 1i64;
                render_subtree_iterative(
                    &mut rctx,
                    frozen_store,
                    rid,
                    true,
                    false,
                    &mut z,
                    window,
                    cx,
                )
            } else {
                div().into_any_element()
            }
        } else {
            div().into_any_element()
        }
    } else if let Some(root_id) = session_ref.store.root_id() {
        let mut z = 1i64;
        render_subtree_iterative(
            &mut rctx,
            &session_ref.store,
            root_id,
            false,
            false,
            &mut z,
            window,
            cx,
        )
    } else {
        div().into_any_element()
    };

    root_container = root_container.child(
        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .h_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(body_el),
    );

    // 2. Non-blocking navigation error banner (`SPEC.md` §9.1).
    if let Some(banner) = error_banner {
        let on_retry = Arc::clone(&callbacks.on_lifecycle_action);
        let on_dismiss = Arc::clone(&callbacks.on_dismiss_banner);
        root_container = root_container.child(
            div()
                .absolute()
                .top(px(12.0))
                .left(px(16.0))
                .right(px(16.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .p(px(12.0))
                .bg(palette.surface_bg)
                .border_1()
                .border_color(palette.destructive)
                .rounded(px(8.0))
                .shadow_md()
                .child(format!(
                    "Navigation failed ({}): {}",
                    banner.failed_url, banner.message
                ))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(ElementId::Name("fyre-banner-retry".into()))
                                .px(px(10.0))
                                .py(px(4.0))
                                .bg(palette.accent)
                                .text_color(palette.accent_text)
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .on_click(move |_, w, cx| {
                                    on_retry(tab_id, "retry".to_owned(), w, cx);
                                })
                                .child("Retry"),
                        )
                        .child(
                            div()
                                .id(ElementId::Name("fyre-banner-dismiss".into()))
                                .px(px(10.0))
                                .py(px(4.0))
                                .bg(palette.surface_alt)
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .on_click(move |_, w, cx| {
                                    on_dismiss(tab_id, w, cx);
                                })
                                .child("Dismiss"),
                        ),
                ),
        );
    }

    // 3. Distinct `sheet` vs `fullScreenCover` modal presentations (`SPEC.md` §9.2),
    //    rendering the ACTUAL modal VML tree from `&session_ref.store` (never empty placeholders!).
    if let Some(modal) = active_modal {
        let on_dismiss = Arc::clone(&callbacks.on_dismiss_modal);
        let on_dismiss_backdrop = Arc::clone(&callbacks.on_dismiss_modal);
        let (is_cover, title, url) = match modal {
            ActiveModalPresentation::Sheet { url, title, .. } => {
                (false, title.unwrap_or_else(|| "Sheet".to_owned()), url)
            }
            ActiveModalPresentation::FullScreenCover { url, title, .. } => {
                (true, title.unwrap_or_else(|| "Full Screen Cover".to_owned()), url)
            }
        };

        let modal_body = if let Some(modal_root) = session_ref.store.root_id() {
            let mut z = 500i64;
            render_subtree_iterative(
                &mut rctx,
                &session_ref.store,
                modal_root,
                false,
                false,
                &mut z,
                window,
                cx,
            )
        } else {
            div().text_color(palette.text_muted).child(url.clone()).into_any_element()
        };

        let modal_el = if is_cover {
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .bg(palette.canvas_bg)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(20.0))
                        .py(px(12.0))
                        .bg(palette.surface_bg)
                        .border_b_1()
                        .border_color(palette.border)
                        .flex_shrink_0()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::BOLD)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(palette.text_muted)
                                        .child(format!("FullScreenCover · {url}")),
                                ),
                        )
                        .child(
                            div()
                                .id(ElementId::Name("fyre-cover-close".into()))
                                .px(px(12.0))
                                .py(px(6.0))
                                .bg(palette.surface_alt)
                                .border_1()
                                .border_color(palette.border)
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .on_click(move |_, w, cx| on_dismiss(tab_id, w, cx))
                                .child("Close"),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .w_full()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .child(modal_body),
                )
                .into_any_element()
        } else {
            div()
                .id(ElementId::Name("fyre-sheet-backdrop".into()))
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(Hsla::from(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.55 }))
                .on_click(move |_, w, cx| on_dismiss_backdrop(tab_id, w, cx))
                .child(
                    div()
                        .id(ElementId::Name("fyre-sheet-card".into()))
                        .flex()
                        .flex_col()
                        .w(px(640.0))
                        .max_w_full()
                        .h(px(460.0))
                        .max_h_full()
                        .bg(palette.surface_bg)
                        .border_1()
                        .border_color(palette.border)
                        .rounded(px(12.0))
                        .shadow_xl()
                        .overflow_hidden()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px(px(16.0))
                                .py(px(12.0))
                                .border_b_1()
                                .border_color(palette.border)
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_size(px(15.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(title),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(palette.text_muted)
                                                .child(format!("Sheet · {url}")),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name("fyre-sheet-close".into()))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .bg(palette.accent)
                                        .text_color(palette.accent_text)
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .on_click(move |_, w, cx| on_dismiss(tab_id, w, cx))
                                        .child("Done"),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .w_full()
                                .min_h_0()
                                .min_w_0()
                                .overflow_hidden()
                                .child(modal_body),
                        ),
                )
                .into_any_element()
        };
        root_container = root_container.child(modal_el);
    }

    // 4. 4-Tier `<head>` Lifecycle template overlay / replace (`SPEC.md` §9.3–§9.4).
    if let (Some(pres), Some(tpl)) = (effective_lifecycle, active_lifecycle_tpl) {
        let mut tpl_store = FyreNodeStore::new();
        let tpl_root_id = tpl.root.id;
        let commit = fyre_bridge::RenderCommit {
            tab_id,
            sequence: 1,
            timestamp_ns: 0,
            ops: vec![fyre_bridge::RenderOp::ReplaceRoot { root: tpl.root }],
            style_table: Vec::new(),
            diagnostics: Vec::new(),
        };
        let _ = tpl_store.apply_commit(&commit, None);
        let mut z = 1000i64;
        let tpl_el = render_subtree_iterative(
            &mut rctx,
            &tpl_store,
            tpl_root_id,
            false,
            true,
            &mut z,
            window,
            cx,
        );
        let wrapper = match pres {
            FyreLifecyclePresentation::Replace => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(palette.canvas_bg)
                .child(tpl_el),
            FyreLifecyclePresentation::Overlay | FyreLifecyclePresentation::Automatic => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(Hsla::from(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.55 }))
                .child(tpl_el),
        };
        root_container = root_container.child(wrapper);
    }

    // 5. FIFO Pending Dialog (`alert` / `confirm` / `prompt`, `SPEC.md` §9.2)
    //    with a real interactive GPUI text input for `Prompt` dialogs!
    if let Some(dialog) = active_dialog {
        let req_id = dialog.id;
        let on_resp_ok = Arc::clone(&callbacks.on_dialog_respond);
        let on_resp_cancel = Arc::clone(&callbacks.on_dialog_respond);
        let (title, msg, show_cancel, prompt_default) = match &dialog.kind {
            FyreDialogKind::Alert(m) => ("Alert", m.clone(), false, None),
            FyreDialogKind::Confirm(m) => ("Confirm", m.clone(), true, None),
            FyreDialogKind::Prompt { message, default_text } => {
                ("Prompt", message.clone(), true, Some(default_text.clone()))
            }
        };

        let mut card = div()
            .flex()
            .flex_col()
            .w(px(420.0))
            .p(px(20.0))
            .gap(px(12.0))
            .bg(palette.surface_bg)
            .border_1()
            .border_color(palette.border)
            .rounded(px(12.0))
            .shadow_xl()
            .child(div().text_size(px(16.0)).font_weight(FontWeight::BOLD).child(title))
            .child(div().text_size(px(13.0)).text_color(palette.text_muted).child(msg));

        let prompt_state_opt = prompt_default.as_ref().map(|def| {
            let st_arc = rctx.handles.prompt_input_state(req_id, def);
            let (fh, newly_created) = rctx.handles.prompt_focus_handle(req_id, cx);
            if newly_created {
                fh.focus(window);
            }
            let on_submit_dlg = Arc::clone(&callbacks.on_dialog_respond);
            let input_el = render_interactive_text_input(
                ElementId::Name(format!("fyre-dlg-prompt-input-{req_id}").into()),
                Arc::clone(&st_arc),
                fh,
                "Enter response...".to_owned(),
                false,
                false,
                false,
                false,
                None,
                palette,
                None,
                None,
                Arc::new(|_, _, _| {}),
                Some(Arc::new(move |val: String, w, cx| {
                    on_submit_dlg(tab_id, req_id, FyreDialogResponse::Accepted(Some(val)), w, cx);
                })),
                window,
            );
            (st_arc, input_el)
        });

        let prompt_draft_arc = if let Some((st_arc, input_el)) = prompt_state_opt {
            card = card.child(input_el);
            Some(st_arc)
        } else {
            None
        };

        let mut actions = div().flex().flex_row().justify_end().gap(px(8.0));
        if show_cancel {
            actions = actions.child(
                div()
                    .id(ElementId::Name(format!("fyre-dlg-cancel-{req_id}").into()))
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(palette.surface_alt)
                    .border_1()
                    .border_color(palette.border)
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .on_click(move |_, w, cx| {
                        on_resp_cancel(tab_id, req_id, FyreDialogResponse::Dismissed, w, cx);
                    })
                    .child("Cancel"),
            );
        }
        actions = actions.child(
            div()
                .id(ElementId::Name(format!("fyre-dlg-ok-{req_id}").into()))
                .px(px(12.0))
                .py(px(6.0))
                .bg(palette.accent)
                .text_color(palette.accent_text)
                .rounded(px(6.0))
                .cursor_pointer()
                .on_click(move |_, w, cx| {
                    let answer = prompt_draft_arc.as_ref().map(|arc| {
                        arc.lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .text
                            .clone()
                    });
                    on_resp_ok(tab_id, req_id, FyreDialogResponse::Accepted(answer), w, cx);
                })
                .child("OK"),
        );

        root_container = root_container.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(Hsla::from(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.6 }))
                .child(card.child(actions)),
        );
    }

    let _ = rctx;
    parts.session.accessibility = accessibility;
    root_container.into_any_element()
}

enum AssembleKind {
    Fragment {
        child_count: usize,
    },
    TransparentGroup {
        child_count: usize,
    },
    CustomView {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        child_count: usize,
    },
    Tooltip {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        tip_text: String,
        my_z: i64,
        child_count: usize,
    },
    AsyncImage {
        leading_img: Option<AnyElement>,
        child_count: usize,
    },
    Table {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        col_titles: Vec<String>,
        my_z: i64,
        child_count: usize,
    },
    TableRow {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        my_z: i64,
        child_count: usize,
    },
    DisclosureGroup {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        expanded: bool,
        my_z: i64,
        child_count: usize,
    },
    TabView {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        tab_headers: Vec<(FyreNodeId, String, String, bool)>,
        has_active_body: bool,
        my_z: i64,
    },
    Container {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        my_z: i64,
        child_count: usize,
    },
    DeclarativeOverlays {
        node_id: FyreNodeId,
        style: Box<GpuiResolvedStyle>,
        overlay_count: usize,
        sheet_count: usize,
        cover_count: usize,
    },
}

enum RenderWork {
    Visit { node_id: FyreNodeId, aria_hidden_inherited: bool, depth: usize },
    Assemble(AssembleKind),
}

/// Stack-safe iterative pre-pass for subtrees exceeding [`MAX_GPUI_RENDER_DEPTH`]: records
/// non-hidden WAI-ARIA metadata for every descendant and collects leaf text into a flat GPUI node
/// so GPUI's internal layout/prepaint/paint/drop recursion can never overflow the thread stack.
fn flatten_deep_subtree_iterative(
    rctx: &mut RenderCtx<'_>,
    store: &FyreNodeStore,
    start_id: FyreNodeId,
    aria_hidden_inherited: bool,
) -> AnyElement {
    let mut stack: Vec<(FyreNodeId, bool)> = vec![(start_id, aria_hidden_inherited)];
    let mut collected_text: Vec<String> = Vec::new();
    const MAX_COLLECTED_FRAGMENTS: usize = 64;

    while let Some((nid, hidden_parent)) = stack.pop() {
        let Some(node) = store.get(nid) else {
            continue;
        };
        if node.kind == FyreNodeKind::Text {
            let t = node.text.trim();
            if !t.is_empty() && collected_text.len() < MAX_COLLECTED_FRAGMENTS {
                collected_text.push(t.to_owned());
            }
            continue;
        }
        if matches!(
            node.tag.as_str(),
            "head" | "title" | "meta" | "link" | "style" | "script" | "template"
        ) {
            continue;
        }
        let hidden = hidden_parent || node.aria.hidden;
        if node.kind == FyreNodeKind::Element && !hidden && node.tag != "FontFace" {
            let role = {
                let guard = rctx.registry.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .element_spec(&node.tag)
                    .map(|s| s.default_aria_role.clone())
                    .unwrap_or_else(|| "generic".to_owned())
            };
            record_aria_node(rctx, store, node, &role, None);
        }
        for &cid in node.child_ids.iter().rev() {
            stack.push((cid, hidden));
        }
    }

    if collected_text.is_empty() {
        div().into_any_element()
    } else {
        div().child(collected_text.join(" ")).into_any_element()
    }
}

fn slot_children_ids(store: &FyreNodeStore, parent: &FyreNode, slot_name: &str) -> Vec<FyreNodeId> {
    let Some(slot_cid) = find_template_slot_child(store, parent, slot_name) else {
        return Vec::new();
    };
    store
        .get(slot_cid)
        .filter(|s| s.tag == "template")
        .map_or_else(|| vec![slot_cid], |s| s.child_ids.clone())
}

fn resolve_idref_text(store: &FyreNodeStore, idrefs: &str) -> Option<String> {
    let mut parts = Vec::new();
    for id_token in idrefs.split_whitespace() {
        if let Some(target_id) = store.find_by_attr_id(id_token) {
            let txt = store.text_content(target_id);
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_owned());
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn record_aria_node(
    rctx: &mut RenderCtx<'_>,
    store: &FyreNodeStore,
    node: &FyreNode,
    default_role: &str,
    node_text_opt: Option<&str>,
) {
    let role = node
        .aria
        .role
        .clone()
        .unwrap_or_else(|| {
            if default_role.is_empty() {
                "generic".to_owned()
            } else {
                default_role.to_owned()
            }
        });

    let label = node
        .aria
        .label
        .clone()
        .or_else(|| {
            node.aria
                .labelled_by
                .as_deref()
                .and_then(|ids| resolve_idref_text(store, ids))
        })
        .or_else(|| {
            node.attr("label")
                .or_else(|| node.attr("title"))
                .or_else(|| node.attr("alt"))
                .map(str::to_owned)
        })
        .or_else(|| {
            node_text_opt
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            // For live regions on container tags, collect announcement text cleanly.
            if node.aria.live != crate::safe_attributes::AriaLive::Off {
                let txt = store.text_content(node.id);
                let trimmed = txt.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            } else {
                None
            }
        });

    let description = node.aria.description.clone().or_else(|| {
        node.aria
            .described_by
            .as_deref()
            .and_then(|ids| resolve_idref_text(store, ids))
    });

    let level = node.aria.level.or_else(|| {
        (node.tag == "Heading")
            .then(|| node.attr("level").and_then(|v| v.trim().parse::<u8>().ok()))
            .flatten()
            .filter(|&l| (1..=6).contains(&l))
    });

    let checked = node.aria.checked.or(match &node.control_state {
        Some(FyreControlState::Checked(true)) => Some(AriaChecked::True),
        Some(FyreControlState::Checked(false)) => Some(AriaChecked::False),
        _ => None,
    });

    let selected = node.aria.selected.or_else(|| {
        matches!(node.tag.as_str(), "Tab" | "TableRow")
            .then(|| SafeAttributes::explicit_bool(&node.attributes, "selected", false))
    });

    let expanded = node.aria.expanded.or_else(|| {
        (node.tag == "DisclosureGroup").then(|| match &node.control_state {
            Some(FyreControlState::Checked(b)) => *b,
            _ => {
                SafeAttributes::explicit_bool(&node.attributes, "isExpanded", false)
                    || SafeAttributes::explicit_bool(&node.attributes, "expanded", false)
            }
        })
    });

    let disabled = node.is_disabled();
    let value_now = node
        .aria
        .value_now
        .or_else(|| node.control_state.as_ref().and_then(FyreControlState::as_number))
        .or_else(|| {
            matches!(node.tag.as_str(), "Slider" | "Stepper" | "ProgressView" | "Gauge")
                .then(|| node.attr("value").and_then(|v| v.trim().parse::<f64>().ok()))
                .flatten()
                .filter(|v| v.is_finite())
        });
    let value_min = node.aria.value_min.or_else(|| {
        node.attr("min")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    });
    let value_max = node.aria.value_max.or_else(|| {
        node.attr("max")
            .or_else(|| node.attr("total"))
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite())
    });
    let value_text = node.aria.value_text.clone();
    let focusable = !disabled
        && matches!(
            node.tag.as_str(),
            "Button"
                | "Link"
                | "NavigationLink"
                | "Checkbox"
                | "Toggle"
                | "Switch"
                | "Radio"
                | "Slider"
                | "Stepper"
                | "Picker"
                | "TextField"
                | "SecureField"
                | "TextEditor"
                | "Tab"
                | "TableRow"
                | "DisclosureGroup"
        );

    let visible_children: Vec<FyreNodeId> = node
        .child_ids
        .iter()
        .copied()
        .filter(|&cid| {
            store
                .get(cid)
                .is_some_and(|c| c.kind == FyreNodeKind::Element && c.tag != "template" && !c.aria.hidden)
        })
        .collect();

    rctx.accessibility.record_node(FyreAccessibilityNode {
        node_id: node.id,
        tag_name: node.tag.clone(),
        role,
        label,
        description,
        level,
        checked,
        selected,
        expanded,
        disabled,
        value_now,
        value_min,
        value_max,
        value_text,
        live: node.aria.live,
        focusable,
        child_ids: visible_children,
    });
}

/// Stack-safe iterative GPUI `AnyElement` composer covering all 57 built-in PascalCase tags,
/// all 14 standard WAI-ARIA attributes, custom fault-isolated views (`FYRE-VIEW-001`),
/// unknown-tag transparent child fallback (`FYRE-TAG-001`/`002`), true `O(visible_rows)`
/// `<UniformList>` virtualization, and live `GeometrySnapshot` prepaint bounds recording.
///
/// Uses an explicit heap work-stack so 2,000+ deep VML trees NEVER overflow the Rust call stack!
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_subtree_iterative(
    rctx: &mut RenderCtx<'_>,
    store: &FyreNodeStore,
    root_node_id: FyreNodeId,
    is_frozen: bool,
    in_lifecycle_template: bool,
    z_order: &mut i64,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mut work: Vec<RenderWork> = vec![RenderWork::Visit {
        node_id: root_node_id,
        aria_hidden_inherited: false,
        depth: 0,
    }];
    let mut results: Vec<AnyElement> = Vec::new();

    while let Some(task) = work.pop() {
        match task {
            RenderWork::Visit { node_id, aria_hidden_inherited, depth } => {
                let Some(node) = store.get(node_id) else {
                    results.push(div().into_any_element());
                    continue;
                };

                if node.kind == FyreNodeKind::Text {
                    let txt = node.text.trim();
                    if txt.is_empty() {
                        results.push(div().into_any_element());
                    } else {
                        results.push(div().child(txt.to_owned()).into_any_element());
                    }
                    continue;
                }

                // Non-visual lowercase VML 2.1.0 envelope metadata tags (`SPEC.md` §3.4 / VML §2):
                // never render visually and never trigger FYRE-TAG-001/002. PascalCase `<Link>`
                // and `<Title>` are NOT matched here and render as full GPUI UI elements.
                if matches!(
                    node.tag.as_str(),
                    "head" | "title" | "meta" | "link" | "style" | "script" | "template"
                ) {
                    results.push(div().into_any_element());
                    continue;
                }

                if depth >= MAX_GPUI_RENDER_DEPTH {
                    rctx.diagnostics.record(
                        FyreDiagnostic::warning(
                            diag_codes::VIEW_CONSTRAINT,
                            format!(
                                "VML nesting depth exceeded GPUI safe render cap ({MAX_GPUI_RENDER_DEPTH}); flattening deeper descendants iteratively."
                            ),
                        )
                        .with_node(node.id),
                    );
                    results.push(flatten_deep_subtree_iterative(
                        rctx,
                        store,
                        node.id,
                        aria_hidden_inherited,
                    ));
                    continue;
                }

                let next_depth = depth + 1;
                let effective_aria_hidden = aria_hidden_inherited || node.aria.hidden;

                if node.kind == FyreNodeKind::Fragment
                    || matches!(node.tag.as_str(), "html" | "vml" | "body")
                {
                    let visual_children: Vec<FyreNodeId> = node
                        .child_ids
                        .iter()
                        .copied()
                        .filter(|&cid| {
                            store.get(cid).is_some_and(|c| {
                                !matches!(
                                    c.tag.as_str(),
                                    "head" | "title" | "meta" | "link" | "style" | "script" | "template"
                                )
                            })
                        })
                        .collect();
                    work.push(RenderWork::Assemble(AssembleKind::Fragment {
                        child_count: visual_children.len(),
                    }));
                    for cid in visual_children.into_iter().rev() {
                        work.push(RenderWork::Visit {
                            node_id: cid,
                            aria_hidden_inherited: effective_aria_hidden,
                            depth: next_depth,
                        });
                    }
                    continue;
                }

                // 1. Resolve VSS + inline GPUI modifiers.
                let style = rctx.resolve_style(
                    node.id,
                    &node.tag,
                    &node.resolved_styles,
                    node.inline_style.as_deref(),
                    &node.attributes,
                );

                // 2. Check named `:slotName` references (`FYRE-TAG-003`).
                for slot_name in style.slot_refs.values() {
                    if find_template_slot_child(store, node, slot_name).is_none() {
                        rctx.diagnostics.record(
                            FyreDiagnostic::warning(
                                diag_codes::TAG_CONTEXT,
                                format!(
                                    "Missing referenced template slot ':{slot_name}' on <{}>.",
                                    node.tag
                                ),
                            )
                            .with_node(node.id),
                        );
                    }
                }

                // 3. Exact case-sensitive registry lookup (`FYRE-TAG-001` / `FYRE-TAG-002`).
                let (lookup, has_custom, default_role) = {
                    let guard =
                        rctx.registry.read().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let role = guard
                        .element_spec(&node.tag)
                        .map(|s| s.default_aria_role.clone())
                        .unwrap_or_else(|| "generic".to_owned());
                    (guard.lookup(&node.tag), guard.has_custom_builder(&node.tag), role)
                };

                match lookup {
                    TagLookupResult::Unknown => {
                        rctx.diagnostics.record(
                            FyreDiagnostic::warning(
                                diag_codes::TAG_UNKNOWN,
                                format!(
                                    "Unregistered VML element <{}>; rendering children transparently.",
                                    node.tag
                                ),
                            )
                            .with_node(node.id),
                        );
                        work.push(RenderWork::Assemble(AssembleKind::TransparentGroup {
                            child_count: node.child_ids.len(),
                        }));
                        for &cid in node.child_ids.iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: cid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                        continue;
                    }
                    TagLookupResult::CasingMismatch { suggestion } => {
                        rctx.diagnostics.record(
                            FyreDiagnostic::warning(
                                diag_codes::TAG_CASING,
                                format!(
                                    "Unregistered element <{}>. Did you mean <{suggestion}>?",
                                    node.tag
                                ),
                            )
                            .with_hint(format!("Did you mean <{suggestion}>?"))
                            .with_node(node.id),
                        );
                        work.push(RenderWork::Assemble(AssembleKind::TransparentGroup {
                            child_count: node.child_ids.len(),
                        }));
                        for &cid in node.child_ids.iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: cid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                        continue;
                    }
                    TagLookupResult::Found => {}
                }

                // 4. Custom view builder (with `catch_unwind` + `Result` fault isolation -> `FYRE-VIEW-001`).
                if has_custom {
                    if !effective_aria_hidden {
                        record_aria_node(rctx, store, node, &default_role, None);
                    }
                    work.push(RenderWork::Assemble(AssembleKind::CustomView {
                        node_id: node.id,
                        style: Box::new(style),
                        child_count: node.child_ids.len(),
                    }));
                    for &cid in node.child_ids.iter().rev() {
                        work.push(RenderWork::Visit {
                            node_id: cid,
                            aria_hidden_inherited: effective_aria_hidden,
                            depth: next_depth,
                        });
                    }
                    continue;
                }

                // 5. Prepare declarative unidirectional modifier overlays if present on this node.
                let overlay_ids: Vec<FyreNodeId> = style
                    .slot_refs
                    .get("overlay")
                    .or_else(|| {
                        style
                            .slot_refs
                            .iter()
                            .find(|(k, _)| k.starts_with("overlay."))
                            .map(|(_, v)| v)
                    })
                    .map(|s| slot_children_ids(store, node, s))
                    .unwrap_or_default();

                let sheet_ids: Vec<FyreNodeId> = if style.sheet_presented == Some(true) {
                    style
                        .slot_refs
                        .get("sheet")
                        .or_else(|| {
                            style
                                .slot_refs
                                .iter()
                                .find(|(k, _)| k.starts_with("sheet."))
                                .map(|(_, v)| v)
                        })
                        .map(|s| slot_children_ids(store, node, s))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };

                let cover_ids: Vec<FyreNodeId> = if style.full_screen_cover_presented == Some(true) {
                    style
                        .slot_refs
                        .get("fullScreenCover")
                        .or_else(|| {
                            style
                                .slot_refs
                                .iter()
                                .find(|(k, _)| k.starts_with("fullScreenCover."))
                                .map(|(_, v)| v)
                        })
                        .map(|s| slot_children_ids(store, node, s))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };

                let has_overlays = style.searchable_text.is_some()
                    || !overlay_ids.is_empty()
                    || !sheet_ids.is_empty()
                    || !cover_ids.is_empty();

                if has_overlays {
                    work.push(RenderWork::Assemble(AssembleKind::DeclarativeOverlays {
                        node_id: node.id,
                        style: Box::new(style.clone()),
                        overlay_count: overlay_ids.len(),
                        sheet_count: sheet_ids.len(),
                        cover_count: cover_ids.len(),
                    }));
                    for &cid in cover_ids.iter().rev() {
                        work.push(RenderWork::Visit {
                            node_id: cid,
                            aria_hidden_inherited: effective_aria_hidden,
                            depth: next_depth,
                        });
                    }
                    for &cid in sheet_ids.iter().rev() {
                        work.push(RenderWork::Visit {
                            node_id: cid,
                            aria_hidden_inherited: effective_aria_hidden,
                            depth: next_depth,
                        });
                    }
                    for &cid in overlay_ids.iter().rev() {
                        work.push(RenderWork::Visit {
                            node_id: cid,
                            aria_hidden_inherited: effective_aria_hidden,
                            depth: next_depth,
                        });
                    }
                }

                // 6. Render built-in GPUI element (`57` exact PascalCase tags).
                *z_order += 1;
                let my_z = *z_order;
                let needs_leaf_text = matches!(
                    node.tag.as_str(),
                    "Tooltip"
                        | "Spacer"
                        | "Divider"
                        | "Text"
                        | "Heading"
                        | "Label"
                        | "Badge"
                        | "Button"
                        | "Link"
                        | "NavigationLink"
                        | "Checkbox"
                        | "Toggle"
                        | "Switch"
                        | "Radio"
                        | "Slider"
                        | "Stepper"
                        | "Picker"
                        | "TextField"
                        | "SecureField"
                        | "TextEditor"
                        | "ProgressView"
                        | "Gauge"
                        | "Spinner"
                );
                let node_text =
                    if needs_leaf_text { store.text_content(node.id) } else { String::new() };

                if !effective_aria_hidden && node.tag != "FontFace" {
                    record_aria_node(
                        rctx,
                        store,
                        node,
                        &default_role,
                        needs_leaf_text.then_some(node_text.as_str()),
                    );
                }

                let mut attr_diags = Vec::new();
                let palette = rctx.palette;

                match node.tag.as_str() {
                    "TableColumn" | "FontFace" => {
                        results.push(div().into_any_element());
                    }
                    "UniformList" => {
                        let el = render_uniform_list_leaf(rctx, node, store, &style, my_z, is_frozen);
                        results.push(el);
                    }
                    "Tooltip" => {
                        let tip_text = node
                            .attr("content")
                            .or_else(|| node.attr("text"))
                            .unwrap_or(&node_text)
                            .to_owned();
                        work.push(RenderWork::Assemble(AssembleKind::Tooltip {
                            node_id: node.id,
                            style: Box::new(style),
                            tip_text,
                            my_z,
                            child_count: node.child_ids.len(),
                        }));
                        for &cid in node.child_ids.iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: cid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                    }
                    "Spacer" | "Divider" | "Text" | "Heading" | "Label" | "Badge" | "Button"
                    | "Link" | "NavigationLink" => {
                        let lifecycle_text = if node.tag == "Text"
                            && in_lifecycle_template
                            && let Some(ctx_key) = node.attr("context")
                            && let Some(sess) = rctx.session_ref
                        {
                            Some(sess.resolve_lifecycle_context(ctx_key, &node_text))
                        } else {
                            None
                        };
                        let el = render_text_and_action_leaf(
                            rctx.tab_id,
                            node,
                            &style,
                            &node_text,
                            lifecycle_text,
                            my_z,
                            rctx.geometry,
                            rctx.handles,
                            rctx.callbacks,
                            palette,
                            in_lifecycle_template,
                            &mut attr_diags,
                            window,
                            cx,
                        );
                        results.push(el);
                    }
                    "Checkbox" | "Toggle" | "Switch" | "Radio" | "Slider" | "Stepper"
                    | "Picker" | "TextField" | "SecureField" | "TextEditor" => {
                        let el = render_form_control_leaf(
                            rctx.tab_id,
                            node,
                            store,
                            &style,
                            &node_text,
                            my_z,
                            rctx.geometry,
                            rctx.handles,
                            rctx.callbacks,
                            palette,
                            &mut attr_diags,
                            window,
                            cx,
                        );
                        results.push(el);
                    }
                    "ProgressView" | "Gauge" | "Spinner" | "Canvas" | "Rectangle"
                    | "RoundedRectangle" | "Circle" | "Capsule" | "Image" | "Svg" => {
                        let el = render_media_and_shape_leaf(
                            node,
                            &style,
                            &node_text,
                            my_z,
                            rctx.geometry,
                            rctx.image_loader,
                            palette,
                            rctx.reduced_motion,
                            &mut attr_diags,
                        );
                        results.push(el);
                    }
                    "AsyncImage" => {
                        let raw_src = node.attr("src").unwrap_or("");
                        let phase = rctx.image_loader.resolve_phase_nonblocking(
                            node.id,
                            raw_src,
                            &mut attr_diags,
                            None,
                        );
                        let slot_name = match node.attr("phase") {
                            Some("empty") => "phase.empty",
                            Some("success") => "phase.success",
                            Some("failure") => "phase.failure",
                            _ => match &phase {
                                AsyncImagePhase::Empty => "phase.empty",
                                AsyncImagePhase::Success(_) => "phase.success",
                                AsyncImagePhase::Failure(_) => "phase.failure",
                            },
                        };
                        let has_real_pixels =
                            matches!(&phase, AsyncImagePhase::Success(e) if e.gpui_image.is_some());
                        if let Some(slot_cid) = find_template_slot_child(store, node, slot_name) {
                            let ids: Vec<FyreNodeId> = store
                                .get(slot_cid)
                                .filter(|s| s.tag == "template")
                                .map_or_else(|| vec![slot_cid], |s| s.child_ids.clone());
                            let leading_img = (has_real_pixels && slot_name == "phase.success")
                                .then(|| render_async_image_fallback(node, &style, phase, palette));
                            work.push(RenderWork::Assemble(AssembleKind::AsyncImage {
                                leading_img,
                                child_count: ids.len(),
                            }));
                            for cid in ids.into_iter().rev() {
                                work.push(RenderWork::Visit {
                                    node_id: cid,
                                    aria_hidden_inherited: effective_aria_hidden,
                                    depth: next_depth,
                                });
                            }
                        } else {
                            results.push(render_async_image_fallback(node, &style, phase, palette));
                        }
                    }
                    "Table" => {
                        let mut col_titles = Vec::new();
                        let mut row_ids = Vec::new();
                        let mut total_cols = 0usize;
                        for &cid in &node.child_ids {
                            if let Some(c) = store.get(cid) {
                                if c.tag == "TableColumn" {
                                    total_cols += 1;
                                    if col_titles.len() < MAX_TABLE_COLUMNS {
                                        let title = c
                                            .attr("title")
                                            .map(str::to_owned)
                                            .unwrap_or_else(|| store.text_content(cid));
                                        col_titles.push(title);
                                    }
                                } else if c.tag == "TableRow" {
                                    row_ids.push(cid);
                                }
                            }
                        }
                        if total_cols > MAX_TABLE_COLUMNS {
                            rctx.diagnostics.record(
                                FyreDiagnostic::warning(
                                    diag_codes::VIEW_CONSTRAINT,
                                    format!(
                                        "<Table> has {total_cols} columns (max {MAX_TABLE_COLUMNS}); truncating gracefully."
                                    ),
                                )
                                .with_node(node.id),
                            );
                        }
                        work.push(RenderWork::Assemble(AssembleKind::Table {
                            node_id: node.id,
                            style: Box::new(style),
                            col_titles,
                            my_z,
                            child_count: row_ids.len(),
                        }));
                        for rid in row_ids.into_iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: rid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                    }
                    "TableRow" => {
                        if node.child_ids.is_empty() {
                            rctx.diagnostics.record(
                                FyreDiagnostic::warning(
                                    diag_codes::VIEW_CONSTRAINT,
                                    "<TableRow> contains 0 cells; rendering empty row cleanly.",
                                )
                                .with_node(node.id),
                            );
                        }
                        work.push(RenderWork::Assemble(AssembleKind::TableRow {
                            node_id: node.id,
                            style: Box::new(style),
                            my_z,
                            child_count: node.child_ids.len(),
                        }));
                        for &cid in node.child_ids.iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: cid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                    }
                    "DisclosureGroup" => {
                        let expanded = match &node.control_state {
                            Some(FyreControlState::Checked(b)) => *b,
                            _ => {
                                node.aria.expanded.unwrap_or_else(|| {
                                    SafeAttributes::explicit_bool(
                                        &node.attributes,
                                        "isExpanded",
                                        false,
                                    ) || SafeAttributes::explicit_bool(
                                        &node.attributes,
                                        "expanded",
                                        false,
                                    )
                                })
                            }
                        };
                        let child_count = if expanded { node.child_ids.len() } else { 0 };
                        work.push(RenderWork::Assemble(AssembleKind::DisclosureGroup {
                            node_id: node.id,
                            style: Box::new(style),
                            expanded,
                            my_z,
                            child_count,
                        }));
                        if expanded {
                            for &cid in node.child_ids.iter().rev() {
                                work.push(RenderWork::Visit {
                                    node_id: cid,
                                    aria_hidden_inherited: effective_aria_hidden,
                                    depth: next_depth,
                                });
                            }
                        }
                    }
                    "TabView" => {
                        let selected_key = node
                            .control_state
                            .as_ref()
                            .and_then(FyreControlState::as_selection)
                            .or_else(|| node.attr("selection"))
                            .or_else(|| node.attr("selected"))
                            .unwrap_or("")
                            .to_owned();
                        let mut tab_headers: Vec<(FyreNodeId, String, String, bool)> = Vec::new();
                        let mut active_tab_id: Option<FyreNodeId> = None;
                        let mut tab_idx = 0usize;
                        for &cid in &node.child_ids {
                            let Some(tab_node) = store.get(cid) else { continue };
                            if tab_node.tag != "Tab" {
                                continue;
                            }
                            let idx_str = tab_idx.to_string();
                            let val = tab_node
                                .attr("value")
                                .map(str::to_owned)
                                .unwrap_or_else(|| idx_str.clone());
                            let title = tab_node.attr("title").unwrap_or(&val).to_owned();
                            let is_sel = tab_node.aria.selected == Some(true)
                                || (!selected_key.is_empty()
                                    && (selected_key == val
                                        || selected_key == idx_str
                                        || selected_key == title))
                                || (selected_key.is_empty() && tab_idx == 0);
                            if is_sel {
                                active_tab_id = Some(cid);
                            }
                            tab_headers.push((cid, val, title, is_sel));
                            tab_idx += 1;
                        }
                        work.push(RenderWork::Assemble(AssembleKind::TabView {
                            node_id: node.id,
                            style: Box::new(style),
                            tab_headers,
                            has_active_body: active_tab_id.is_some(),
                            my_z,
                        }));
                        if let Some(active_id) = active_tab_id {
                            work.push(RenderWork::Visit {
                                node_id: active_id,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                    }
                    "Modal" | "Dialog" | "Popover" => {
                        let open = SafeAttributes::explicit_bool(&node.attributes, "open", true);
                        if !open {
                            results.push(div().into_any_element());
                        } else {
                            work.push(RenderWork::Assemble(AssembleKind::Container {
                                node_id: node.id,
                                style: Box::new(style),
                                my_z,
                                child_count: node.child_ids.len(),
                            }));
                            for &cid in node.child_ids.iter().rev() {
                                work.push(RenderWork::Visit {
                                    node_id: cid,
                                    aria_hidden_inherited: effective_aria_hidden,
                                    depth: next_depth,
                                });
                            }
                        }
                    }
                    _ => {
                        work.push(RenderWork::Assemble(AssembleKind::Container {
                            node_id: node.id,
                            style: Box::new(style),
                            my_z,
                            child_count: node.child_ids.len(),
                        }));
                        for &cid in node.child_ids.iter().rev() {
                            work.push(RenderWork::Visit {
                                node_id: cid,
                                aria_hidden_inherited: effective_aria_hidden,
                                depth: next_depth,
                            });
                        }
                    }
                }

                for d in attr_diags {
                    rctx.diagnostics.record(d);
                }
            }
            RenderWork::Assemble(kind) => {
                let palette = rctx.palette;
                let assembled = match kind {
                    AssembleKind::Fragment { child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let children = results.split_off(start);
                        let mut container = div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .w_full()
                            .h_full()
                            .min_h_0()
                            .min_w_0();
                        for ch in children {
                            container = container.child(ch);
                        }
                        container.into_any_element()
                    }
                    AssembleKind::TransparentGroup { child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let children = results.split_off(start);
                        let mut group = div().flex().flex_col();
                        for ch in children {
                            group = group.child(ch);
                        }
                        group.into_any_element()
                    }
                    AssembleKind::CustomView { node_id, style, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let rendered_children = results.split_off(start);
                        if let Some(node) = store.get(node_id) {
                            let custom_res = {
                                let guard = rctx
                                    .registry
                                    .read()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                let ctx = CustomViewContext {
                                    node,
                                    store,
                                    style: &style,
                                    children: rendered_children,
                                };
                                guard.render_custom_view(&node.tag, &ctx, window, cx)
                            };
                            match custom_res {
                                Some(Ok(el)) => el,
                                Some(Err(diag)) => {
                                    rctx.diagnostics.record(diag);
                                    div().into_any_element()
                                }
                                None => div().into_any_element(),
                            }
                        } else {
                            div().into_any_element()
                        }
                    }
                    AssembleKind::Tooltip { node_id, style, tip_text, my_z, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let children = results.split_off(start);
                        let mut el = div().flex().flex_row().items_center().gap(px(4.0));
                        if children.is_empty() {
                            el = el
                                .text_size(px(12.0))
                                .text_color(palette.text_muted)
                                .child(tip_text.clone());
                        } else {
                            for ch in children {
                                el = el.child(ch);
                            }
                        }
                        el = style.apply_to_div(el);
                        let stateful = el
                            .id(ElementId::Name(format!("fyre-tooltip-{}", node_id.0).into()))
                            .tooltip(move |_w, cx| {
                                let view: AnyView = cx
                                    .new(|_cx| FyreTooltipView {
                                        text: tip_text.clone(),
                                        palette,
                                    })
                                    .into();
                                view
                            });
                        attach_geometry_probe_to(
                            stateful,
                            node_id,
                            my_z,
                            None,
                            Arc::clone(rctx.geometry),
                        )
                        .into_any_element()
                    }
                    AssembleKind::AsyncImage { leading_img, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let mut slot_children = results.split_off(start);
                        if let Some(img_el) = leading_img {
                            let mut all = Vec::with_capacity(slot_children.len() + 1);
                            all.push(img_el);
                            all.append(&mut slot_children);
                            wrap_plain_children(all)
                        } else {
                            wrap_plain_children(slot_children)
                        }
                    }
                    AssembleKind::Table { node_id, style, col_titles, my_z, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let rows = results.split_off(start);
                        if let Some(node) = store.get(node_id) {
                            wrap_table_element(
                                node,
                                &style,
                                col_titles,
                                rows,
                                my_z,
                                rctx.geometry,
                                palette,
                            )
                        } else {
                            div().into_any_element()
                        }
                    }
                    AssembleKind::TableRow { node_id, style, my_z, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let cells = results.split_off(start);
                        if let Some(node) = store.get(node_id) {
                            wrap_table_row_element(
                                rctx.tab_id,
                                node,
                                &style,
                                cells,
                                my_z,
                                rctx.geometry,
                                rctx.callbacks,
                                palette,
                            )
                        } else {
                            div().into_any_element()
                        }
                    }
                    AssembleKind::DisclosureGroup {
                        node_id,
                        style,
                        expanded,
                        my_z,
                        child_count,
                    } => {
                        let start = results.len().saturating_sub(child_count);
                        let children = results.split_off(start);
                        if let Some(node) = store.get(node_id) {
                            wrap_disclosure_element(
                                rctx.tab_id,
                                node,
                                &style,
                                expanded,
                                children,
                                my_z,
                                rctx.geometry,
                                rctx.callbacks,
                                palette,
                            )
                        } else {
                            div().into_any_element()
                        }
                    }
                    AssembleKind::TabView {
                        node_id,
                        style,
                        tab_headers,
                        has_active_body,
                        my_z,
                    } => {
                        let active_body = if has_active_body { results.pop() } else { None };
                        if let Some(node) = store.get(node_id) {
                            wrap_tab_view_element(
                                rctx.tab_id,
                                node,
                                &style,
                                tab_headers,
                                active_body,
                                my_z,
                                rctx.geometry,
                                rctx.callbacks,
                                palette,
                            )
                        } else {
                            div().into_any_element()
                        }
                    }
                    AssembleKind::Container { node_id, style, my_z, child_count } => {
                        let start = results.len().saturating_sub(child_count);
                        let children = results.split_off(start);
                        let mut attr_diags = Vec::new();
                        let el = if let Some(node) = store.get(node_id) {
                            wrap_container_element(
                                node,
                                &style,
                                children,
                                my_z,
                                rctx.geometry,
                                rctx.handles,
                                palette,
                                rctx.reduced_motion,
                                &mut attr_diags,
                            )
                        } else {
                            div().into_any_element()
                        };
                        for d in attr_diags {
                            rctx.diagnostics.record(d);
                        }
                        el
                    }
                    AssembleKind::DeclarativeOverlays {
                        node_id,
                        style,
                        overlay_count,
                        sheet_count,
                        cover_count,
                    } => {
                        let cover_start = results.len().saturating_sub(cover_count);
                        let cover_children = results.split_off(cover_start);
                        let sheet_start = results.len().saturating_sub(sheet_count);
                        let sheet_children = results.split_off(sheet_start);
                        let ov_start = results.len().saturating_sub(overlay_count);
                        let overlay_children = results.split_off(ov_start);
                        let base = results.pop().unwrap_or_else(|| div().into_any_element());
                        if let Some(node) = store.get(node_id) {
                            assemble_declarative_modifier_overlays(
                                rctx,
                                node,
                                &style,
                                base,
                                overlay_children,
                                sheet_children,
                                cover_children,
                                window,
                                cx,
                            )
                        } else {
                            base
                        }
                    }
                };
                results.push(assembled);
            }
        }
    }

    results.pop().unwrap_or_else(|| div().into_any_element())
}

#[allow(clippy::too_many_arguments)]
fn assemble_declarative_modifier_overlays(
    rctx: &mut RenderCtx<'_>,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    mut base: AnyElement,
    overlay_children: Vec<AnyElement>,
    sheet_children: Vec<AnyElement>,
    cover_children: Vec<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let palette = rctx.palette;
    let tab_id = rctx.tab_id;
    let nid = node.id;

    // 1. Strict unidirectional `.searchable(text: attr(query, ""))` -> emits `CustomEvent("input")`!
    if let Some(ref current_q) = style.searchable_text {
        let prompt = style
            .searchable_prompt
            .clone()
            .unwrap_or_else(|| "Search...".to_owned());
        let (st_arc, fh) = rctx.handles.searchable_input(nid, current_q, cx);
        let on_in = Arc::clone(&rctx.callbacks.on_input);
        let search_bar = render_interactive_text_input(
            ElementId::Name(format!("fyre-search-{}", nid.0).into()),
            st_arc,
            fh,
            prompt,
            false,
            false,
            node.is_disabled(),
            false,
            None,
            palette,
            None,
            None,
            Arc::new(move |val: String, w, cx| {
                let mut detail = String::from("{\"value\":");
                fyre_bridge::write_json_string(&mut detail, &val);
                detail.push('}');
                on_in(
                    tab_id,
                    FyreInputEvent::CustomEvent {
                        node_id: nid,
                        name: "input".to_owned(),
                        detail_json: Some(detail),
                    },
                    w,
                    cx,
                );
            }),
            None,
            window,
        );
        base = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .w_full()
            .child(search_bar)
            .child(base)
            .into_any_element();
    }

    // 2. `.overlay(:slot)` -> layers `<template name="...">` children over `base`.
    if !overlay_children.is_empty() {
        let overlay_el = wrap_plain_children(overlay_children);
        base = div()
            .relative()
            .child(base)
            .child(div().absolute().inset_0().child(overlay_el))
            .into_any_element();
    }

    // 3. Strict unidirectional `.sheet(isPresented: attr(...), content: :slot)` -> emits `CustomEvent("dismiss")`!
    if !sheet_children.is_empty() {
        let content = wrap_plain_children(sheet_children);
        let on_in = Arc::clone(&rctx.callbacks.on_input);
        let close_btn = div()
            .id(ElementId::Name(format!("fyre-mod-sheet-close-{}", nid.0).into()))
            .px(px(10.0))
            .py(px(4.0))
            .bg(palette.accent)
            .text_color(palette.accent_text)
            .rounded(px(6.0))
            .cursor_pointer()
            .on_click(move |_, w, cx| {
                on_in(
                    tab_id,
                    FyreInputEvent::CustomEvent {
                        node_id: nid,
                        name: "dismiss".to_owned(),
                        detail_json: Some("{\"presentation\":\"sheet\"}".to_owned()),
                    },
                    w,
                    cx,
                );
            })
            .child("Done");
        let modal_panel = div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(Hsla::from(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 0.55 }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(16.0))
                    .bg(palette.surface_bg)
                    .border_1()
                    .border_color(palette.border)
                    .rounded(px(12.0))
                    .shadow_xl()
                    .child(div().flex().flex_row().justify_end().child(close_btn))
                    .child(content),
            );
        base = div().relative().child(base).child(modal_panel).into_any_element();
    }

    // 4. Strict unidirectional `.fullScreenCover(isPresented: attr(...), content: :slot)` -> emits `CustomEvent("dismiss")`!
    if !cover_children.is_empty() {
        let content = wrap_plain_children(cover_children);
        let on_in = Arc::clone(&rctx.callbacks.on_input);
        let close_btn = div()
            .id(ElementId::Name(format!("fyre-mod-fullScreenCover-close-{}", nid.0).into()))
            .px(px(10.0))
            .py(px(4.0))
            .bg(palette.accent)
            .text_color(palette.accent_text)
            .rounded(px(6.0))
            .cursor_pointer()
            .on_click(move |_, w, cx| {
                on_in(
                    tab_id,
                    FyreInputEvent::CustomEvent {
                        node_id: nid,
                        name: "dismiss".to_owned(),
                        detail_json: Some("{\"presentation\":\"fullScreenCover\"}".to_owned()),
                    },
                    w,
                    cx,
                );
            })
            .child("Close");
        let modal_panel = div()
            .absolute()
            .inset_0()
            .flex()
            .flex_col()
            .p(px(20.0))
            .gap(px(12.0))
            .bg(palette.canvas_bg)
            .child(div().flex().flex_row().justify_end().child(close_btn))
            .child(content);
        base = div().relative().child(base).child(modal_panel).into_any_element();
    }

    base
}

#[inline(never)]
fn wrap_plain_children(children: Vec<AnyElement>) -> AnyElement {
    let mut wrap = div().flex().flex_col().gap(px(6.0));
    for ch in children {
        wrap = wrap.child(ch);
    }
    wrap.into_any_element()
}

/// Real `O(visible_rows)` virtualized `<UniformList>` renderer: shares `store.nodes_arc()` in
/// O(1) and renders ONLY the visible `range` rows inside GPUI's `uniform_list` callback using
/// the full composable Fyre GPUI node renderer (stacks, icons, badges, buttons, styles, clicks).
#[inline(never)]
fn render_uniform_list_leaf(
    rctx: &mut RenderCtx<'_>,
    node: &FyreNode,
    store: &FyreNodeStore,
    style: &GpuiResolvedStyle,
    my_z: i64,
    is_frozen: bool,
) -> AnyElement {
    let row_ids: Arc<Vec<FyreNodeId>> = Arc::new(
        node.child_ids
            .iter()
            .copied()
            .filter(|&cid| store.get(cid).is_some_and(|c| c.tag != "template"))
            .collect(),
    );
    let count = row_ids.len();
    let stats = rctx.handles.uniform_list_stats(node.id);
    stats.total_rows.store(count, Ordering::Release);

    let nodes_arc = store.nodes_arc();
    let registry = Arc::clone(rctx.registry);
    let modifier_parser = Arc::clone(rctx.modifier_parser);
    let image_loader = Arc::clone(rctx.image_loader);
    let geometry = Arc::clone(rctx.geometry);
    let callbacks = rctx.callbacks.clone();
    let palette = rctx.palette;
    let reduced_motion = rctx.reduced_motion;
    let tab_id = rctx.tab_id;
    let height_px = style.h.map_or(220.0, |l| l.to_px_f32()).max(80.0);

    let list_el = uniform_list(
        ElementId::Name(format!("fyre-ulist-{}", node.id.0).into()),
        count,
        move |range, window, cx| {
            stats.last_rendered_row_count.store(range.len(), Ordering::Release);
            stats.cumulative_rendered_rows.fetch_add(range.len(), Ordering::AcqRel);

            let shared_store = FyreNodeStore::from_shared_nodes(None, Arc::clone(&nodes_arc));
            let mut row_handles = GpuiHandleCache::default();
            let mut row_diags = FyreDiagnosticLog::new();
            let mut row_aria = FyreAccessibilityTree::new();
            let mut row_rctx = RenderCtx {
                tab_id,
                session_ref: None,
                accessibility: &mut row_aria,
                registry: &registry,
                modifier_parser: &modifier_parser,
                image_loader: &image_loader,
                diagnostics: &mut row_diags,
                geometry: &geometry,
                handles: &mut row_handles,
                callbacks: &callbacks,
                palette,
                reduced_motion,
            };

            range
                .map(|ix| {
                    let Some(&row_id) = row_ids.get(ix) else {
                        return div().w_full().into_any_element();
                    };
                    let mut row_z = my_z + 1 + (ix as i64);
                    let rendered = render_subtree_iterative(
                        &mut row_rctx,
                        &shared_store,
                        row_id,
                        is_frozen,
                        false,
                        &mut row_z,
                        window,
                        cx,
                    );
                    let is_bare_text = shared_store
                        .get(row_id)
                        .is_some_and(|n| n.tag == "Text" || n.kind == FyreNodeKind::Text);
                    if is_bare_text {
                        div()
                            .w_full()
                            .px(px(10.0))
                            .py(px(6.0))
                            .mb(px(4.0))
                            .bg(palette.surface_alt)
                            .border_1()
                            .border_color(palette.border)
                            .rounded(px(6.0))
                            .child(rendered)
                            .into_any_element()
                    } else {
                        div().w_full().pb(px(4.0)).child(rendered).into_any_element()
                    }
                })
                .collect()
        },
    )
    .h(px(height_px))
    .w_full();
    let mut wrap = div().flex().flex_col().w_full().min_w_0();
    wrap = style.apply_to_div(wrap).child(list_el);
    attach_geometry_probe_to(wrap, node.id, my_z, None, Arc::clone(rctx.geometry))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_table_element(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    col_titles: Vec<String>,
    rows: Vec<AnyElement>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    palette: GpuiThemePalette,
) -> AnyElement {
    let mut el = div()
        .flex()
        .flex_col()
        .w_full()
        .bg(palette.surface_bg)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.0))
        .overflow_hidden();
    el = style.apply_to_div(el);
    if !col_titles.is_empty() {
        let mut hdr = div()
            .flex()
            .flex_row()
            .p(px(8.0))
            .bg(palette.surface_alt)
            .border_b_1()
            .border_color(palette.border);
        for title in col_titles {
            hdr = hdr.child(
                div()
                    .flex_1()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(palette.text_muted)
                    .child(title),
            );
        }
        el = el.child(hdr);
    }
    for row in rows {
        el = el.child(row);
    }
    attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_table_row_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    cells: Vec<AnyElement>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
) -> AnyElement {
    let selected = node.attr("selected").is_some_and(|v| v == "true");
    let hover_bg = palette.surface_alt;
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .p(px(8.0))
        .border_b_1()
        .border_color(palette.border)
        .hover(move |s| s.bg(hover_bg));
    if selected {
        row = row.bg(palette.surface_alt);
    }
    row = style.apply_to_div(row);
    for cell in cells {
        row = row.child(div().flex_1().child(cell));
    }
    let on_in = Arc::clone(&callbacks.on_input);
    let nid = node.id;
    let stateful = row
        .id(ElementId::Name(format!("fyre-row-{}", nid.0).into()))
        .cursor_pointer()
        .on_click(move |_, w, cx| {
            on_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
        });
    attach_geometry_probe_to(stateful, nid, my_z, None, Arc::clone(geometry)).into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_disclosure_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    expanded: bool,
    children: Vec<AnyElement>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
) -> AnyElement {
    let label =
        node.attr("label").or_else(|| node.attr("title")).unwrap_or("Details").to_owned();
    let arrow = if expanded { "▾" } else { "▸" };
    let nid = node.id;
    let on_in = Arc::clone(&callbacks.on_input);

    let mut container = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .bg(palette.surface_bg)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.0));
    container = style.apply_to_div(container);
    container = container.child(
        div()
            .id(ElementId::Name(format!("fyre-disc-{}", nid.0).into()))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .font_weight(FontWeight::SEMIBOLD)
            .on_click(move |_, w, cx| {
                on_in(
                    tab_id,
                    FyreInputEvent::EditControl {
                        node_id: nid,
                        state: FyreControlState::Checked(!expanded),
                        edit_revision: 0,
                    },
                    w,
                    cx,
                );
            })
            .child(format!("{arrow} {label}")),
    );
    for ch in children {
        container = container.child(ch);
    }
    attach_geometry_probe_to(container, nid, my_z, Some(label), Arc::clone(geometry))
        .into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn wrap_tab_view_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    headers: Vec<(FyreNodeId, String, String, bool)>,
    active_body: Option<AnyElement>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
) -> AnyElement {
    let mut tab_bar = div()
        .flex()
        .flex_row()
        .gap(px(6.0))
        .border_b_1()
        .border_color(palette.border)
        .pb(px(6.0));
    let hover_border = palette.accent;
    for (cid, val, title, is_sel) in headers {
        let nid = node.id;
        let on_in = Arc::clone(&callbacks.on_input);
        let btn = div()
            .id(ElementId::Name(format!("fyre-tab-{}-{}", nid.0, cid.0).into()))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if is_sel { palette.accent } else { palette.border })
            .cursor_pointer()
            .bg(if is_sel { palette.accent } else { palette.surface_alt })
            .text_color(if is_sel { palette.accent_text } else { palette.text_primary })
            .hover(move |s| s.border_color(hover_border))
            .on_click(move |_, w, cx| {
                on_in(
                    tab_id,
                    FyreInputEvent::EditControl {
                        node_id: nid,
                        state: FyreControlState::single_selection(val.clone()),
                        edit_revision: 0,
                    },
                    w,
                    cx,
                );
            })
            .child(title.clone());
        let btn = attach_geometry_probe_to(btn, cid, my_z + 1, Some(title), Arc::clone(geometry));
        tab_bar = tab_bar.child(btn);
    }
    let mut el = div().flex().flex_col().gap(px(10.0)).w_full();
    el = style.apply_to_div(el).child(tab_bar);
    if let Some(body) = active_body {
        el = el.child(body);
    }
    attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
}

#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn wrap_container_element(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    children: Vec<AnyElement>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    handles: &mut GpuiHandleCache,
    palette: GpuiThemePalette,
    reduced_motion: bool,
    attr_diags: &mut Vec<FyreDiagnostic>,
) -> AnyElement {
    match node.tag.as_str() {
        "Div" | "Flex" | "NavigationStack" | "Form" => {
            let mut el = div().flex().flex_col();
            if node.tag == "Flex" && node.attr("direction") == Some("row") {
                el = el.flex_row();
            }
            if let Some(gap) = node.attr("gap") {
                let g =
                    SafeAttributes::non_negative_f64(node.id, "gap", Some(gap), 0.0, attr_diags);
                #[allow(clippy::cast_possible_truncation)]
                {
                    el = el.gap(px(g as f32));
                }
            }
            if let Some(w_attr) = node.attr("width") {
                let w =
                    SafeAttributes::non_negative_f64(node.id, "width", Some(w_attr), 0.0, attr_diags);
                if w > 0.0 {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        el = el.w(px(w as f32));
                    }
                }
            }
            if let Some(h_attr) = node.attr("height") {
                let h = SafeAttributes::non_negative_f64(
                    node.id,
                    "height",
                    Some(h_attr),
                    0.0,
                    attr_diags,
                );
                if h > 0.0 {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        el = el.h(px(h as f32));
                    }
                }
            }
            if let Some(op_attr) = node.attr("opacity") {
                let op =
                    SafeAttributes::finite_f64(node.id, "opacity", Some(op_attr), 1.0, attr_diags);
                if !(0.0..=1.0).contains(&op) {
                    attr_diags.push(
                        FyreDiagnostic::warning(
                            diag_codes::ATTR_SANITIZED,
                            format!("Clamped out-of-range opacity='{op_attr}' to 0.0..=1.0."),
                        )
                        .with_node(node.id),
                    );
                }
                #[allow(clippy::cast_possible_truncation)]
                {
                    el = el.opacity(op.clamp(0.0, 1.0) as f32);
                }
            }
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            let probed = attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry));

            // Smooth GPUI `with_animation` transition for animated elements (collapses cleanly when
            // `reduced_motion == true`!).
            let is_animated = node.attr("id") == Some("anim-target")
                || SafeAttributes::presence_bool(&node.attributes, "data-animate")
                || node.attr("transition").is_some();
            if is_animated {
                let key = node
                    .attr("id")
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("node-{}", node.id.0));
                let target_snap = AnimVisualSnapshot::from_style(style);
                let transition = handles
                    .anim_transitions
                    .entry(key.clone())
                    .and_modify(|tr| {
                        if tr.to.differs_from(&target_snap) {
                            tr.from = tr.to;
                            tr.to = target_snap;
                            tr.generation = tr.generation.saturating_add(1);
                        }
                    })
                    .or_insert_with(|| AnimTransitionState {
                        from: target_snap,
                        to: target_snap,
                        generation: 0,
                    })
                    .clone();

                if !reduced_motion
                    && transition.generation > 0
                    && transition.from.differs_from(&transition.to)
                {
                    let from = transition.from;
                    let to = transition.to;
                    return probed
                        .with_animation(
                            ElementId::Name(
                                format!("fyre-anim-{}-{}", key, transition.generation).into(),
                            ),
                            Animation::new(Duration::from_millis(320))
                                .with_easing(|t| 1.0 - (1.0 - t).powi(3)),
                            move |mut d, t| {
                                if let (Some(w0), Some(w1)) = (from.width, to.width) {
                                    d = d.w(px(w0 + (w1 - w0) * t));
                                }
                                if let (Some(h0), Some(h1)) = (from.height, to.height) {
                                    d = d.h(px(h0 + (h1 - h0) * t));
                                }
                                if let (Some(r0), Some(r1)) = (from.rounded, to.rounded) {
                                    d = d.rounded(px(r0 + (r1 - r0) * t));
                                }
                                if let (Some(c0), Some(c1)) = (from.bg, to.bg) {
                                    let a = c0.to_rgb();
                                    let b = c1.to_rgb();
                                    d = d.bg(Hsla::from(Rgba {
                                        r: a.r + (b.r - a.r) * t,
                                        g: a.g + (b.g - a.g) * t,
                                        b: a.b + (b.b - a.b) * t,
                                        a: a.a + (b.a - a.a) * t,
                                    }));
                                }
                                d
                            },
                        )
                        .into_any_element();
                }
            }

            probed.into_any_element()
        }
        "VStack" => {
            let spacing = SafeAttributes::non_negative_f64(
                node.id,
                "spacing",
                node.attr("spacing").or_else(|| node.attr("gap")),
                8.0,
                attr_diags,
            );
            #[allow(clippy::cast_possible_truncation)]
            let mut el = div().flex().flex_col().gap(px(spacing as f32));
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "HStack" => {
            let spacing = SafeAttributes::non_negative_f64(
                node.id,
                "spacing",
                node.attr("spacing").or_else(|| node.attr("gap")),
                8.0,
                attr_diags,
            );
            #[allow(clippy::cast_possible_truncation)]
            let mut el = div().flex().flex_row().items_center().flex_wrap().gap(px(spacing as f32));
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "ZStack" => {
            let mut el = div().relative().flex().items_center().justify_center();
            el = style.apply_to_div(el);
            for (idx, child_el) in children.into_iter().enumerate() {
                if idx == 0 {
                    el = el.child(child_el);
                } else {
                    // Preserve child's own positioning if styled; otherwise anchor overlay cleanly.
                    el = el.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(child_el),
                    );
                }
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "Grid" => {
            let cols = SafeAttributes::non_negative_f64(
                node.id,
                "columns",
                node.attr("columns"),
                2.0,
                attr_diags,
            )
            .clamp(1.0, 12.0);
            let gap_v =
                SafeAttributes::non_negative_f64(node.id, "gap", node.attr("gap"), 12.0, attr_diags);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let mut el = div().grid().grid_cols(cols.round() as u16).gap(px(gap_v as f32));
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "Card" | "GroupBox" | "Section" => {
            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .p(px(14.0))
                .bg(palette.surface_bg)
                .border_1()
                .border_color(palette.border)
                .rounded(px(10.0));
            el = style.apply_to_div(el);
            if let Some(title) = node
                .attr("title")
                .or_else(|| node.attr("label"))
                .or_else(|| node.attr("header"))
            {
                el = el.child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_primary)
                        .child(title.to_owned()),
                );
            }
            if let Some(sub) = node.attr("subtitle") {
                el = el.child(
                    div().text_size(px(12.0)).text_color(palette.text_muted).child(sub.to_owned()),
                );
            }
            for ch in children {
                el = el.child(ch);
            }
            if let Some(footer) = node.attr("footer") {
                el = el.child(
                    div()
                        .pt(px(6.0))
                        .border_t_1()
                        .border_color(palette.border)
                        .text_size(px(11.0))
                        .text_color(palette.text_muted)
                        .child(footer.to_owned()),
                );
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "NavigationSplitView" => {
            let mut el = div().flex().flex_row().gap(px(12.0)).flex_1().size_full().min_h_0().min_w_0();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "ScrollView" => {
            let scroll_handle = handles.scroll_handle(node.id);
            let axis = node.attr("axis").unwrap_or("vertical").to_ascii_lowercase();
            let shows_indicators =
                SafeAttributes::explicit_bool(&node.attributes, "showsIndicators", true);

            // Inner non-shrinking content container holds the user's padding/gap/flex style so
            // Taffy computes true overflowing content height/width inside the constrained viewport!
            let mut content = if axis == "horizontal" || axis == "x" {
                div().flex().flex_row().gap(px(8.0)).flex_shrink_0()
            } else {
                div().flex().flex_col().gap(px(8.0)).w_full().flex_shrink_0()
            };
            content = style.apply_to_div(content);
            for ch in children {
                content = content.child(ch);
            }

            let base_viewport = div()
                .id(ElementId::Name(format!("fyre-scroll-{}", node.id.0).into()))
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .h_full()
                .min_h_0()
                .min_w_0();

            let stateful = match axis.as_str() {
                "horizontal" | "x" => base_viewport.overflow_x_scroll(),
                "both" => base_viewport.overflow_scroll(),
                _ => base_viewport.overflow_y_scroll(),
            }
            .track_scroll(&scroll_handle)
            .child(content);

            let nid = node.id;
            let geo_arc = Arc::clone(geometry);
            let sh_paint = scroll_handle;
            let thumb_col = Hsla::from(Rgba {
                r: palette.text_muted.to_rgb().r,
                g: palette.text_muted.to_rgb().g,
                b: palette.text_muted.to_rgb().b,
                a: 0.48,
            });
            let is_horizontal = axis == "horizontal" || axis == "x";

            let scrollbar_overlay = canvas(
                move |bounds: Bounds<Pixels>, _w, _cx| {
                    let off = sh_paint.offset();
                    let max_off = sh_paint.max_offset();
                    geo_arc.update_node(nid, bounds_to_rect(bounds), true, my_z, None, None);
                    geo_arc.update_scroll(
                        nid,
                        FyreScrollMetrics {
                            offset_x: f64::from(-f32::from(off.x)),
                            offset_y: f64::from(-f32::from(off.y)),
                            content_width: f64::from(f32::from(bounds.size.width + max_off.width)),
                            content_height: f64::from(f32::from(
                                bounds.size.height + max_off.height,
                            )),
                            viewport_width: f64::from(f32::from(bounds.size.width)),
                            viewport_height: f64::from(f32::from(bounds.size.height)),
                        },
                    );
                    (off, max_off)
                },
                move |bounds: Bounds<Pixels>, (off, max_off), window, _cx| {
                    if !shows_indicators {
                        return;
                    }
                    let vw = f32::from(bounds.size.width);
                    let vh = f32::from(bounds.size.height);
                    if is_horizontal {
                        let max_x = f32::from(max_off.width);
                        if max_x > 1.0 && vw > 16.0 {
                            let content_w = vw + max_x;
                            let thumb_w = ((vw / content_w) * vw).clamp(24.0, vw - 8.0);
                            let ratio = (-f32::from(off.x) / max_x).clamp(0.0, 1.0);
                            let tx = f32::from(bounds.origin.x) + 4.0 + ratio * (vw - thumb_w - 8.0);
                            let ty = f32::from(bounds.origin.y) + vh - 7.0;
                            window.paint_quad(fill(
                                Bounds::new(Point::new(px(tx), px(ty)), gpui::size(px(thumb_w), px(4.0))),
                                thumb_col,
                            ));
                        }
                    } else {
                        let max_y = f32::from(max_off.height);
                        if max_y > 1.0 && vh > 16.0 {
                            let content_h = vh + max_y;
                            let thumb_h = ((vh / content_h) * vh).clamp(24.0, vh - 8.0);
                            let ratio = (-f32::from(off.y) / max_y).clamp(0.0, 1.0);
                            let tx = f32::from(bounds.origin.x) + vw - 7.0;
                            let ty = f32::from(bounds.origin.y) + 4.0 + ratio * (vh - thumb_h - 8.0);
                            window.paint_quad(fill(
                                Bounds::new(Point::new(px(tx), px(ty)), gpui::size(px(4.0), px(thumb_h))),
                                thumb_col,
                            ));
                        }
                    }
                },
            )
            .absolute()
            .inset_0();

            div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .w_full()
                .h_full()
                .min_h_0()
                .min_w_0()
                .overflow_hidden()
                .child(stateful)
                .child(scrollbar_overlay)
                .into_any_element()
        }
        "List" => {
            let mut el = div().flex().flex_col().gap(px(4.0)).w_full();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "Tab" => {
            let mut el = div().flex().flex_col().gap(px(8.0)).w_full();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            el.into_any_element()
        }
        "Modal" | "Dialog" | "Popover" => {
            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .p(px(16.0))
                .bg(palette.surface_bg)
                .border_1()
                .border_color(palette.border)
                .rounded(px(10.0))
                .shadow_lg();
            el = style.apply_to_div(el);
            if let Some(title) = node.attr("title") {
                el = el.child(
                    div().text_size(px(15.0)).font_weight(FontWeight::BOLD).child(title.to_owned()),
                );
            }
            for ch in children {
                el = el.child(ch);
            }
            el.into_any_element()
        }
        "ContentUnavailableView" => {
            let title = node.attr("title").unwrap_or("No Content").to_owned();
            let desc = node.attr("description").unwrap_or("").to_owned();
            let mut el = div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .p(px(24.0))
                .bg(palette.surface_bg)
                .border_1()
                .border_color(palette.border)
                .rounded(px(10.0))
                .child(div().text_size(px(16.0)).font_weight(FontWeight::SEMIBOLD).child(title));
            if !desc.is_empty() {
                el = el.child(div().text_size(px(13.0)).text_color(palette.text_muted).child(desc));
            }
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            el.into_any_element()
        }
        _ => {
            let mut el = div().flex().flex_col();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            el.into_any_element()
        }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_text_and_action_leaf(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    node_text: &str,
    lifecycle_text: Option<String>,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
    in_lifecycle_template: bool,
    attr_diags: &mut Vec<FyreDiagnostic>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    match node.tag.as_str() {
        "Spacer" => {
            let min_len = SafeAttributes::non_negative_f64(
                node.id,
                "minLength",
                node.attr("minLength"),
                8.0,
                attr_diags,
            );
            #[allow(clippy::cast_possible_truncation)]
            let mut el = div().flex_1().min_w(px(min_len as f32)).min_h(px(min_len as f32));
            el = style.apply_to_div(el);
            el.into_any_element()
        }
        "Divider" => {
            let vertical = node.attr("orientation") == Some("vertical");
            let mut el = if vertical {
                div().w(px(1.0)).h_full().bg(palette.border)
            } else {
                div().h(px(1.0)).w_full().bg(palette.border)
            };
            el = style.apply_to_div(el);
            el.into_any_element()
        }
        "Text" => {
            let display = lifecycle_text.unwrap_or_else(|| node_text.to_owned());
            let mut el =
                div().text_size(px(14.0)).text_color(palette.text_primary).child(display.clone());
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, node.id, my_z, Some(display), Arc::clone(geometry))
                .into_any_element()
        }
        "Heading" => {
            let level = node
                .attr("level")
                .or_else(|| node.attr("aria-level"))
                .and_then(|v| v.trim().parse::<u8>().ok())
                .unwrap_or(1)
                .clamp(1, 6);
            let (font_px, weight) = match level {
                1 => (28.0, FontWeight::BOLD),
                2 => (22.0, FontWeight::SEMIBOLD),
                3 => (18.0, FontWeight::SEMIBOLD),
                4 => (15.0, FontWeight::MEDIUM),
                _ => (14.0, FontWeight::MEDIUM),
            };
            let mut el = div()
                .text_size(px(font_px))
                .font_weight(weight)
                .text_color(palette.text_primary)
                .child(node_text.to_owned());
            el = style.apply_to_div(el);
            attach_geometry_probe_to(
                el,
                node.id,
                my_z,
                Some(node_text.to_owned()),
                Arc::clone(geometry),
            )
            .into_any_element()
        }
        "Label" => {
            let icon = node.attr("icon").unwrap_or("");
            let text =
                if icon.is_empty() { node_text.to_owned() } else { format!("{icon} {node_text}") };
            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .text_size(px(13.0))
                .text_color(palette.text_primary)
                .child(text.clone());
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, node.id, my_z, Some(text), Arc::clone(geometry))
                .into_any_element()
        }
        "Badge" => {
            let bg = match node.attr("variant").unwrap_or("default") {
                "accent" | "primary" => palette.accent,
                "success" => palette.success,
                "warning" => palette.warning,
                "destructive" | "danger" => palette.destructive,
                _ => palette.surface_alt,
            };
            let fg = if matches!(
                node.attr("variant"),
                Some("accent" | "primary" | "success" | "destructive" | "danger")
            ) {
                palette.accent_text
            } else {
                palette.text_primary
            };
            let mut el = div()
                .px(px(8.0))
                .py(px(2.0))
                .bg(bg)
                .text_color(fg)
                .rounded_full()
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(node_text.to_owned());
            el = style.apply_to_div(el);
            attach_geometry_probe_to(
                el,
                node.id,
                my_z,
                Some(node_text.to_owned()),
                Arc::clone(geometry),
            )
            .into_any_element()
        }
        "Button" => {
            let disabled = node.is_disabled();
            let variant = node.attr("variant").unwrap_or("secondary");
            let (bg, fg) = match variant {
                "primary" | "borderedProminent" => (palette.accent, palette.accent_text),
                "destructive" => (palette.destructive, palette.accent_text),
                "plain" | "ghost" => (gpui::transparent_black(), palette.text_primary),
                _ => (palette.surface_alt, palette.text_primary),
            };
            let label = if node_text.is_empty() {
                node.aria.label.clone().unwrap_or_else(|| "Button".to_owned())
            } else {
                node_text.to_owned()
            };
            let fh = handles.focus_handle(node.id, cx);
            let is_focused = !disabled && fh.is_focused(window);

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .px(px(14.0))
                .py(px(7.0))
                .bg(bg)
                .text_color(fg)
                .border(px(if is_focused { 2.0 } else { 1.0 }))
                .border_color(if is_focused { palette.accent } else { palette.border })
                .rounded(px(7.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .child(label.clone());

            if disabled {
                el = el.opacity(0.45);
            } else {
                // Native GPUI `.hover(...)` + `.active(...)` styling — ZERO `on_hover` notify storms!
                let hover_border = palette.accent;
                el = el
                    .cursor_pointer()
                    .hover(move |s| s.opacity(0.92).border_color(hover_border));
            }
            el = style.apply_to_div(el);

            let nid = node.id;
            let mut stateful = el.id(ElementId::Name(format!("fyre-btn-{}", nid.0).into()));
            if !disabled {
                stateful = stateful.track_focus(&fh).active(|s| s.opacity(0.8));
            }
            stateful = attach_geometry_probe_to(
                stateful,
                nid,
                my_z,
                Some(label),
                Arc::clone(geometry),
            );

            // Strict `disabled` enforcement: never fire click, href, lifecycle, or key activation!
            if disabled {
                return stateful.into_any_element();
            }

            let lifecycle_action =
                in_lifecycle_template.then(|| node.attr("action").map(str::to_owned)).flatten();
            let safe_href = SafeAttributes::safe_url_for_context(
                node.id,
                "href",
                node.attr("href"),
                UrlContext::Link,
                attr_diags,
            );
            let custom_click = style.on_click_event.clone();

            let on_in_click = Arc::clone(&callbacks.on_input);
            let on_nav_click = Arc::clone(&callbacks.on_navigate);
            let on_life_click = Arc::clone(&callbacks.on_lifecycle_action);
            let fire_activate = Arc::new(move |w: &mut Window, cx: &mut App| {
                if let Some(ref act) = lifecycle_action {
                    on_life_click(tab_id, act.clone(), w, cx);
                } else if let Some(ref dest) = safe_href {
                    on_nav_click(tab_id, dest.clone(), w, cx);
                } else if let Some(ref ev_name) = custom_click {
                    on_in_click(
                        tab_id,
                        FyreInputEvent::CustomEvent {
                            node_id: nid,
                            name: ev_name.clone(),
                            detail_json: Some("{\"source\":\"click\"}".to_owned()),
                        },
                        w,
                        cx,
                    );
                } else {
                    on_in_click(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
                }
            });

            let fire_key = Arc::clone(&fire_activate);
            let on_in_key = Arc::clone(&callbacks.on_input);
            stateful
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    if ev.keystroke.key == "enter" || ev.keystroke.key == "space" {
                        fire_key(w, cx);
                        cx.stop_propagation();
                    } else {
                        let mut mod_mask: u32 = 0;
                        if ev.keystroke.modifiers.shift {
                            mod_mask |= key_modifiers::SHIFT;
                        }
                        if ev.keystroke.modifiers.control {
                            mod_mask |= key_modifiers::CONTROL;
                        }
                        if ev.keystroke.modifiers.alt {
                            mod_mask |= key_modifiers::ALT;
                        }
                        if ev.keystroke.modifiers.platform {
                            mod_mask |= key_modifiers::META;
                        }
                        on_in_key(
                            tab_id,
                            FyreInputEvent::Key {
                                node_id: Some(nid),
                                key: ev.keystroke.key.clone(),
                                code: ev.keystroke.key.clone(),
                                is_down: true,
                                modifiers: mod_mask,
                            },
                            w,
                            cx,
                        );
                    }
                })
                .on_click(move |_ev: &ClickEvent, w, cx| {
                    fire_activate(w, cx);
                })
                .into_any_element()
        }
        "Link" | "NavigationLink" => {
            let disabled = node.is_disabled();
            let dest = SafeAttributes::safe_url_for_context(
                node.id,
                "href",
                node.attr("href").or_else(|| node.attr("destination")),
                UrlContext::Link,
                attr_diags,
            );
            let label = if node_text.is_empty() {
                node.aria
                    .label
                    .clone()
                    .or_else(|| dest.clone())
                    .unwrap_or_else(|| "Link".to_owned())
            } else {
                node_text.to_owned()
            };
            let mut el = div().text_color(palette.accent).underline().child(label.clone());
            if disabled {
                el = el.opacity(0.45);
            } else {
                el = el.cursor_pointer().hover(|s| s.opacity(0.82));
            }
            el = style.apply_to_div(el);
            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            let on_nav = Arc::clone(&callbacks.on_navigate);
            let mut stateful = el.id(ElementId::Name(format!("fyre-link-{}", nid.0).into()));
            stateful = attach_geometry_probe_to(
                stateful,
                nid,
                my_z,
                Some(label),
                Arc::clone(geometry),
            );
            if !disabled {
                stateful = stateful.on_click(move |_, w, cx| {
                    // Navigate cleanly without firing a stale-node `Activate` on an unmounted node
                    // (which would trigger spurious `FYRE-EVT-002`)!
                    if let Some(ref url) = dest {
                        on_nav(tab_id, url.clone(), w, cx);
                    } else {
                        on_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
                    }
                });
            }
            stateful.into_any_element()
        }
        _ => div().into_any_element(),
    }
}

/// Attaches a zero-paint GPUI `canvas(...)` prepaint bounds observer onto any `Div` or
/// `Stateful<Div>` WITHOUT clobbering `.absolute()` positioning (`SPEC.md` §3.6 & §10.4).
pub(crate) fn attach_geometry_probe_to<E: ParentElement + Styled>(
    mut el: E,
    node_id: FyreNodeId,
    z_order: i64,
    rendered_text: Option<String>,
    geometry: Arc<GeometrySnapshot>,
) -> E {
    if el.style().position.is_none() {
        el = el.relative();
    }
    el.child(
        canvas(
            move |bounds: Bounds<Pixels>, _w, _cx| {
                geometry.update_node(
                    node_id,
                    bounds_to_rect(bounds),
                    true,
                    z_order,
                    None,
                    rendered_text.as_deref(),
                );
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

pub(crate) fn bounds_to_rect(bounds: Bounds<Pixels>) -> FyreRect {
    FyreRect::new(
        f64::from(f32::from(bounds.origin.x)),
        f64::from(f32::from(bounds.origin.y)),
        f64::from(f32::from(bounds.size.width)),
        f64::from(f32::from(bounds.size.height)),
    )
}

fn find_template_slot_child(
    store: &FyreNodeStore,
    parent: &FyreNode,
    slot_name: &str,
) -> Option<FyreNodeId> {
    parent.child_ids.iter().copied().find(|&cid| {
        store.get(cid).is_some_and(|c| {
            c.attr("template") == Some(slot_name)
                || c.attr("slot") == Some(slot_name)
                || (c.tag == "template" && c.attr("name") == Some(slot_name))
        })
    })
}

/// Maps GPUI's OS [`WindowAppearance`] to Fyre's [`FyreColorScheme`].
#[must_use]
pub const fn window_appearance_to_color_scheme(appearance: WindowAppearance) -> FyreColorScheme {
    match appearance {
        WindowAppearance::Light | WindowAppearance::VibrantLight => FyreColorScheme::Light,
        WindowAppearance::Dark | WindowAppearance::VibrantDark => FyreColorScheme::Dark,
    }
}

/// Ready-to-mount GPUI [`Render`] view hosting a live [`FyreEngine`] tab (`SPEC.md` §12.2 starter).
pub struct FyreRootView<H: FyreHost + 'static = LocalVmlMockHost> {
    pub engine: Arc<Mutex<FyreEngine<H>>>,
    pub tab_id: FyreTabId,
    pub handles: GpuiHandleCache,
    _window_subscriptions: Vec<Subscription>,
    #[cfg(all(debug_assertions, not(doctest)))]
    pub show_debug_diagnostics: bool,
    #[cfg(all(debug_assertions, not(doctest)))]
    pub highlight_node_id: Option<FyreNodeId>,
}

impl<H: FyreHost + 'static> FyreRootView<H> {
    #[must_use]
    pub fn new(engine: Arc<Mutex<FyreEngine<H>>>, tab_id: FyreTabId) -> Self {
        Self {
            engine,
            tab_id,
            handles: GpuiHandleCache::default(),
            _window_subscriptions: Vec::new(),
            #[cfg(all(debug_assertions, not(doctest)))]
            show_debug_diagnostics: false,
            #[cfg(all(debug_assertions, not(doctest)))]
            highlight_node_id: None,
        }
    }

    /// Creates a [`FyreRootView`] wired to live `observe_window_bounds` and
    /// `observe_window_appearance` observers so `viewport_size`, `scale_factor`, and OS color
    /// scheme stay synchronized with `FyreEngine` / `crane-mock`.
    #[must_use]
    pub fn new_with_window(
        engine: Arc<Mutex<FyreEngine<H>>>,
        tab_id: FyreTabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self
    where
        H: Send,
    {
        sync_engine_viewport_from_window(&engine, tab_id, window);
        let bounds_sub = cx.observe_window_bounds(window, |view, window, cx| {
            sync_engine_viewport_from_window(&view.engine, view.tab_id, window);
            cx.notify();
        });
        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            let scheme = window_appearance_to_color_scheme(window.appearance());
            {
                let mut guard =
                    view.engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.set_color_scheme(scheme);
            }
            cx.notify();
        });
        let mut view = Self::new(engine, tab_id);
        view._window_subscriptions.push(bounds_sub);
        view._window_subscriptions.push(appearance_sub);
        view
    }
}

fn sync_engine_viewport_from_window<H: FyreHost>(
    engine: &Arc<Mutex<FyreEngine<H>>>,
    tab_id: FyreTabId,
    window: &Window,
) {
    let vp = window.viewport_size();
    let scale = f64::from(window.scale_factor());
    let w = f64::from(f32::from(vp.width));
    let h = f64::from(f32::from(vp.height));
    if w > 0.0 && h > 0.0 {
        let mut guard = engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let refresh_rate_hz = guard.host().client_profile().refresh_rate.unwrap_or(60);
        guard.set_viewport(
            tab_id,
            fyre_bridge::FyreViewportMetrics {
                width: w,
                height: h,
                scale_factor: scale,
                refresh_rate_hz: f64::from(refresh_rate_hz),
            },
        );
        // Push physical clockwise TRBL `FyreCssEnv` (`SPEC.md` v1.2.0) on geometry changes.
        guard.set_css_env(
            tab_id,
            FyreCssEnv {
                safe_area_top: 0.0,
                safe_area_right: 0.0,
                safe_area_bottom: 0.0,
                safe_area_left: 0.0,
                keyboard_height: 0.0,
            },
        );
        let mut profile = guard.host().client_profile().clone();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            profile.width = w.round() as u32;
            profile.height = h.round() as u32;
        }
        profile.scale = scale;
        guard.set_client_profile(profile);
    }
}

impl<H: FyreHost + Send + 'static> Render for FyreRootView<H> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let eng_in = Arc::clone(&self.engine);
        let eng_nav = Arc::clone(&self.engine);
        let eng_life = Arc::clone(&self.engine);
        let eng_dlg = Arc::clone(&self.engine);
        let eng_mod = Arc::clone(&self.engine);
        let eng_ban = Arc::clone(&self.engine);

        let e1 = entity.clone();
        let e2 = entity.clone();
        let e3 = entity.clone();
        let e4 = entity.clone();
        let e5 = entity.clone();
        let e6 = entity;

        let callbacks = FyreRenderCallbacks {
            on_input: Arc::new(move |tid, ev, _w, cx| {
                {
                    let mut guard = eng_in.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.dispatch_input(tid, ev);
                }
                let _ = e1.update(cx, |_, cx| cx.notify());
            }),
            on_navigate: Arc::new(move |tid, url, _w, cx| {
                {
                    let mut guard =
                        eng_nav.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.navigate(tid, &url);
                }
                let _ = e2.update(cx, |_, cx| cx.notify());
            }),
            on_lifecycle_action: Arc::new(move |tid, act, _w, cx| {
                {
                    let mut guard =
                        eng_life.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.trigger_lifecycle_action(tid, &act);
                }
                let _ = e3.update(cx, |_, cx| cx.notify());
            }),
            on_dialog_respond: Arc::new(move |tid, req_id, resp, _w, cx| {
                {
                    let mut guard =
                        eng_dlg.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.respond_dialog(tid, req_id, resp);
                }
                let _ = e4.update(cx, |_, cx| cx.notify());
            }),
            on_dismiss_modal: Arc::new(move |tid, _w, cx| {
                {
                    let mut guard =
                        eng_mod.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.dismiss_modal(tid);
                }
                let _ = e5.update(cx, |_, cx| cx.notify());
            }),
            on_dismiss_banner: Arc::new(move |tid, _w, cx| {
                {
                    let mut guard =
                        eng_ban.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(s) = guard.session_mut(tid) {
                        s.navigation.dismiss_error_banner();
                    }
                }
                let _ = e6.update(cx, |_, cx| cx.notify());
            }),
        };

        let mut root = div().relative().flex().flex_col().size_full().min_h_0().min_w_0();
        let (tree, side_effects, debug_overlays) = {
            let mut guard =
                self.engine.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let tree = render_tab_tree(
                &mut *guard,
                self.tab_id,
                &mut self.handles,
                &callbacks,
                window,
                cx,
            );
            let side_effects = guard.take_pending_gpui_side_effects();

            #[allow(unused_mut)]
            let mut debug_overlays: Vec<AnyElement> = Vec::new();
            #[cfg(all(debug_assertions, not(doctest)))]
            if self.show_debug_diagnostics {
                debug_overlays.push(crate::devtools::FyreDiagnosticsOverlay::render(
                    guard.diagnostics().entries(),
                    true,
                ));
            }
            #[cfg(all(debug_assertions, not(doctest)))]
            if let Some(hid) = self.highlight_node_id
                && let Some(session) = guard.session(self.tab_id)
                && let Some(rect) = session.geometry.layout_box(hid)
            {
                let tag = session.store.get(hid).map_or("Node", |n| n.tag.as_str());
                #[allow(clippy::cast_possible_truncation)]
                debug_overlays.push(crate::devtools::FyreNodeHighlightOverlay::render(
                    tag,
                    rect.x as f32,
                    rect.y as f32,
                    rect.width as f32,
                    rect.height as f32,
                ));
            }
            (tree, side_effects, debug_overlays)
        };
        // CRITICAL: `self.engine.lock()` has been released BEFORE flushing fonts & capability
        // actions onto GPUI's `App` so any re-entrant callback cannot deadlock!
        side_effects.flush(cx);

        root = root.child(tree);
        for overlay in debug_overlays {
            root = root.child(overlay);
        }
        root
    }
}
