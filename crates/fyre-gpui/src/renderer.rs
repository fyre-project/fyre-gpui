//! Pure composable GPUI `AnyElement` / `Div` tree renderer for all 57 built-in exact
//! PascalCase GPUI VML elements, custom fault-isolated views (`FYRE-VIEW-001`),
//! transparent unknown-tag fallbacks (`FYRE-TAG-001`/`002`), live `GeometrySnapshot`
//! prepaint bounds measurement via `gpui::canvas`, `FocusHandle`, `ScrollHandle`,
//! `gpui::uniform_list`, `gpui::img`, `gpui::svg`, modal sheets/covers, FIFO dialogs,
//! and 4-tier lifecycle overlays (`SPEC.md` §5, §9, §10).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreColorScheme, FyreControlState, FyreDiagnostic, FyreDialogKind, FyreDialogResponse,
    FyreHost, FyreInputEvent, FyreInteractionStates, FyreLifecyclePresentation, FyreNodeId,
    FyreNodeKind, FyreRect, FyreScrollAnchor, FyreScrollMetrics, FyreTabId, GeometrySnapshot,
    LocalVmlMockHost, diag_codes,
};
use gpui::{
    AnyElement, App, Bounds, ClickEvent, Context, Div, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, Point, Render, Rgba, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Window, canvas, div, fill, img, px, svg, uniform_list,
};

use crate::engine::FyreEngine;
use crate::media::AsyncImagePhase;
use crate::modifiers::{GpuiResolvedStyle, parse_color_str};
use crate::navigation::ActiveModalPresentation;
use crate::registry::{CustomViewContext, TagLookupResult};
use crate::safe_attributes::SafeAttributes;
use crate::store::{FyreNode, FyreNodeStore, PendingScrollRequest};

/// Structural limit for `<Table>` columns (`SPEC.md` §5.4 / `FYRE-VIEW-002`).
pub const MAX_TABLE_COLUMNS: usize = 16;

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

/// Persistent per-node GPUI `FocusHandle` and `ScrollHandle` cache maintained across frames.
#[derive(Default)]
pub struct GpuiHandleCache {
    pub focus_handles: HashMap<FyreNodeId, FocusHandle>,
    pub scroll_handles: HashMap<FyreNodeId, ScrollHandle>,
    pub dialog_prompt_drafts: HashMap<u64, String>,
}

impl GpuiHandleCache {
    pub fn focus_handle(&mut self, node_id: FyreNodeId, cx: &mut App) -> FocusHandle {
        self.focus_handles.entry(node_id).or_insert_with(|| cx.focus_handle()).clone()
    }

    pub fn scroll_handle(&mut self, node_id: FyreNodeId) -> ScrollHandle {
        self.scroll_handles.entry(node_id).or_default().clone()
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
                    geometry.update_scroll(
                        node_id,
                        FyreScrollMetrics {
                            offset_x: x,
                            offset_y: y,
                            content_width: f64::from(f32::from(bounds.size.width)),
                            content_height: f64::from(f32::from(bounds.size.height)),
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
                    geometry.update_scroll(
                        node_id,
                        FyreScrollMetrics {
                            offset_x: f64::from(-f32::from(offset.x)),
                            offset_y: f64::from(-f32::from(offset.y)),
                            content_width: f64::from(f32::from(bounds.size.width)),
                            content_height: f64::from(f32::from(bounds.size.height)),
                            viewport_width: f64::from(f32::from(bounds.size.width)),
                            viewport_height: f64::from(f32::from(bounds.size.height)),
                        },
                    );
                }
            }
        }
    }
}

/// Composes a complete live GPUI [`AnyElement`] tree for `tab_id` inside `engine`,
/// including modal sheets/covers, FIFO alert/confirm/prompt dialogs, non-blocking error banners,
/// 4-tier lifecycle overlays/replaces, and live `GeometrySnapshot` measurement canvases.
pub fn render_tab_tree<H: FyreHost>(
    engine: &mut FyreEngine<H>,
    tab_id: FyreTabId,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let scheme = engine.host().client_profile().color_scheme;
    let palette = GpuiThemePalette::for_scheme(scheme);

    // Flush any newly loaded remote web fonts into GPUI's live text system (`cx.text_system().add_fonts`).
    if let Ok(mut fonts) = engine.font_registry().lock() {
        let _ = fonts.flush_to_gpui(cx);
    }

    let Some(session_check) = engine.session_mut(tab_id) else {
        engine.diagnostics_mut().record(FyreDiagnostic::warning(
            diag_codes::ENV_DETACHED,
            format!("Rendered Fyre view outside an active session for {tab_id}."),
        ));
        return div().into_any_element();
    };

    let geometry = Arc::clone(&session_check.geometry);
    let pending_scrolls = session_check.store.drain_scroll_requests();
    handles.apply_pending_scrolls(pending_scrolls, &geometry);

    let is_frozen = session_check.navigation.is_rendering_frozen_snapshot();
    let effective_lifecycle = session_check.effective_lifecycle_presentation();
    let active_lifecycle_tpl = session_check.active_lifecycle.as_ref().map(|(t, _)| t.clone());
    let active_modal = session_check.navigation.active_modal().cloned();
    let active_dialog = session_check.navigation.active_dialog().cloned();
    let error_banner = session_check.navigation.error_banner().cloned();
    let focused_node = session_check.store.focused_node_id();

    // Sync programmatic `RenderOp::SetFocus` onto GPUI's `FocusHandle` (`SPEC.md` §10.4).
    if let Some(focus_id) = focused_node {
        let fh = handles.focus_handle(focus_id, cx);
        if !fh.is_focused(window) {
            fh.focus(window);
        }
    }

    // 1. Render primary body (or frozen back-stack snapshot if active).
    let mut root_container = div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .bg(palette.canvas_bg)
        .text_color(palette.text_primary);

    let body_el = if is_frozen {
        if let Some(snap) = engine
            .session(tab_id)
            .and_then(|s| s.navigation.active_frozen_snapshot().cloned())
        {
            let mut frozen_store = FyreNodeStore::new();
            let commit = fyre_bridge::RenderCommit {
                tab_id,
                revision: 1,
                timestamp_ns: 0,
                ops: vec![fyre_bridge::RenderOp::ReplaceRoot { root: snap.root }],
                style_table: Vec::new(),
                diagnostics: Vec::new(),
            };
            let _ = frozen_store.apply_commit(&commit, None);
            if let Some(rid) = frozen_store.root_id() {
                let mut z = 1i64;
                render_node_recursive(
                    engine,
                    tab_id,
                    &frozen_store,
                    rid,
                    &geometry,
                    handles,
                    callbacks,
                    palette,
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
    } else if let Some(root_id) = engine.session(tab_id).and_then(|s| s.store.root_id()) {
        // Clone store snapshot reference cleanly by reading out tree into a local store?
        // To keep borrow splitting clean and zero-copy for nodes, export or pass store via snapshot.
        let tree_snap = engine
            .session(tab_id)
            .and_then(|s| s.store.export_subtree(root_id));
        if let Some(sub) = tree_snap {
            let mut local_store = FyreNodeStore::new();
            let commit = fyre_bridge::RenderCommit {
                tab_id,
                revision: 1,
                timestamp_ns: 0,
                ops: vec![fyre_bridge::RenderOp::ReplaceRoot { root: sub }],
                style_table: Vec::new(),
                diagnostics: Vec::new(),
            };
            let _ = local_store.apply_commit(&commit, None);
            let mut z = 1i64;
            render_node_recursive(
                engine,
                tab_id,
                &local_store,
                root_id,
                &geometry,
                handles,
                callbacks,
                palette,
                false,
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
    };

    root_container = root_container.child(div().flex_1().flex().flex_col().size_full().child(body_el));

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

    // 3. Distinct `sheet` vs `fullScreenCover` modal presentations (`SPEC.md` §9.2).
    if let Some(modal) = active_modal {
        let on_dismiss = Arc::clone(&callbacks.on_dismiss_modal);
        let (is_cover, title, url) = match modal {
            ActiveModalPresentation::Sheet { url, title, .. } => {
                (false, title.unwrap_or_else(|| "Sheet".to_owned()), url)
            }
            ActiveModalPresentation::FullScreenCover { url, title, .. } => {
                (true, title.unwrap_or_else(|| "Full Screen Cover".to_owned()), url)
            }
        };
        let modal_el = if is_cover {
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .p(px(24.0))
                .gap(px(16.0))
                .bg(palette.canvas_bg)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(20.0)).font_weight(FontWeight::BOLD).child(title))
                        .child(
                            div()
                                .id(ElementId::Name("fyre-cover-close".into()))
                                .px(px(12.0))
                                .py(px(6.0))
                                .bg(palette.surface_alt)
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .on_click(move |_, w, cx| on_dismiss(tab_id, w, cx))
                                .child("Close"),
                        ),
                )
                .child(div().text_color(palette.text_muted).child(format!("FullScreenCover · {url}")))
        } else {
            div()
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
                        .w(px(520.0))
                        .p(px(20.0))
                        .gap(px(12.0))
                        .bg(palette.surface_bg)
                        .border_1()
                        .border_color(palette.border)
                        .rounded(px(12.0))
                        .shadow_xl()
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(16.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .id(ElementId::Name("fyre-sheet-close".into()))
                                        .px(px(10.0))
                                        .py(px(4.0))
                                        .bg(palette.surface_alt)
                                        .rounded(px(6.0))
                                        .cursor_pointer()
                                        .on_click(move |_, w, cx| on_dismiss(tab_id, w, cx))
                                        .child("Done"),
                                ),
                        )
                        .child(div().text_color(palette.text_muted).child(format!("Sheet · {url}"))),
                )
        };
        root_container = root_container.child(modal_el);
    }

    // 4. 4-Tier `<head>` Lifecycle template overlay / replace (`SPEC.md` §9.3–§9.4).
    if let (Some(pres), Some(tpl)) = (effective_lifecycle, active_lifecycle_tpl) {
        let mut tpl_store = FyreNodeStore::new();
        let tpl_root_id = tpl.root.id;
        let commit = fyre_bridge::RenderCommit {
            tab_id,
            revision: 1,
            timestamp_ns: 0,
            ops: vec![fyre_bridge::RenderOp::ReplaceRoot { root: tpl.root }],
            style_table: Vec::new(),
            diagnostics: Vec::new(),
        };
        let _ = tpl_store.apply_commit(&commit, None);
        let mut z = 1000i64;
        let tpl_el = render_node_recursive(
            engine,
            tab_id,
            &tpl_store,
            tpl_root_id,
            &geometry,
            handles,
            callbacks,
            palette,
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

    // 5. FIFO Pending Dialog (`alert` / `confirm` / `prompt`, `SPEC.md` §9.2).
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
        let draft = prompt_default.as_ref().map(|def| {
            handles
                .dialog_prompt_drafts
                .entry(req_id)
                .or_insert_with(|| def.clone())
                .clone()
        });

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
            .child(div().text_color(palette.text_muted).child(msg));

        if let Some(ref text_val) = draft {
            card = card.child(
                div()
                    .p(px(8.0))
                    .bg(palette.surface_alt)
                    .border_1()
                    .border_color(palette.border)
                    .rounded(px(6.0))
                    .child(text_val.clone()),
            );
        }

        let mut actions = div().flex().flex_row().justify_end().gap(px(8.0));
        if show_cancel {
            actions = actions.child(
                div()
                    .id(ElementId::Name(format!("fyre-dlg-cancel-{req_id}").into()))
                    .px(px(12.0))
                    .py(px(6.0))
                    .bg(palette.surface_alt)
                    .rounded(px(6.0))
                    .cursor_pointer()
                    .on_click(move |_, w, cx| {
                        on_resp_cancel(tab_id, req_id, FyreDialogResponse::Dismissed, w, cx);
                    })
                    .child("Cancel"),
            );
        }
        let accepted_text = draft.clone();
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
                    on_resp_ok(
                        tab_id,
                        req_id,
                        FyreDialogResponse::Accepted(accepted_text.clone()),
                        w,
                        cx,
                    );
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

    root_container.into_any_element()
}

/// Pure recursive GPUI `AnyElement` composer covering all 57 built-in PascalCase tags,
/// custom fault-isolated views, unknown-tag transparent child fallback, and live
/// `GeometrySnapshot` prepaint bounds recording.
#[allow(clippy::too_many_arguments, clippy::too_many_lines, clippy::only_used_in_recursion)]
fn render_node_recursive<H: FyreHost>(
    engine: &mut FyreEngine<H>,
    tab_id: FyreTabId,
    store: &FyreNodeStore,
    node_id: FyreNodeId,
    geometry: &Arc<GeometrySnapshot>,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
    is_frozen: bool,
    in_lifecycle_template: bool,
    z_order: &mut i64,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let Some(node) = store.get(node_id).cloned() else {
        return div().into_any_element();
    };

    if node.kind == FyreNodeKind::Text {
        let txt = node.text.trim();
        if txt.is_empty() {
            return div().into_any_element();
        }
        return div().child(txt.to_owned()).into_any_element();
    }

    if node.tag == "template" {
        return div().into_any_element();
    }

    if node.kind == FyreNodeKind::Fragment || node.tag == "body" {
        let mut container = div().flex().flex_col().gap(px(8.0)).size_full();
        for &cid in &node.child_ids {
            container = container.child(render_node_recursive(
                engine,
                tab_id,
                store,
                cid,
                geometry,
                handles,
                callbacks,
                palette,
                is_frozen,
                in_lifecycle_template,
                z_order,
                window,
                cx,
            ));
        }
        return container.into_any_element();
    }

    // 1. Resolve VSS + inline GPUI modifiers.
    let style = engine.resolve_node_style(
        node.id,
        &node.tag,
        &node.resolved_styles,
        node.inline_style.as_deref(),
        &node.attributes,
    );

    // 2. Check named `:slotName` references (`FYRE-TAG-003`).
    for slot_name in style.slot_refs.values() {
        let found = find_template_slot_child(store, &node, slot_name).is_some();
        if !found {
            engine.diagnostics_mut().record(
                FyreDiagnostic::warning(
                    diag_codes::TAG_CONTEXT,
                    format!("Missing referenced template slot ':{slot_name}' on <{}>.", node.tag),
                )
                .with_node(node.id),
            );
        }
    }

    // 3. Exact case-sensitive registry lookup (`FYRE-TAG-001` / `FYRE-TAG-002`).
    let (lookup, has_custom) = {
        let reg = engine.registry();
        let guard = reg.read().expect("registry lock");
        (guard.lookup(&node.tag), guard.has_custom_builder(&node.tag))
    };

    match lookup {
        TagLookupResult::Unknown => {
            engine.diagnostics_mut().record(
                FyreDiagnostic::warning(
                    diag_codes::TAG_UNKNOWN,
                    format!("Unregistered VML element <{}>; rendering children transparently.", node.tag),
                )
                .with_node(node.id),
            );
            let mut group = div().flex().flex_col();
            for &cid in &node.child_ids {
                group = group.child(render_node_recursive(
                    engine,
                    tab_id,
                    store,
                    cid,
                    geometry,
                    handles,
                    callbacks,
                    palette,
                    is_frozen,
                    in_lifecycle_template,
                    z_order,
                    window,
                    cx,
                ));
            }
            return group.into_any_element();
        }
        TagLookupResult::CasingMismatch { suggestion } => {
            engine.diagnostics_mut().record(
                FyreDiagnostic::warning(
                    diag_codes::TAG_CASING,
                    format!("Unregistered element <{}>. Did you mean <{suggestion}>?", node.tag),
                )
                .with_hint(format!("Did you mean <{suggestion}>?"))
                .with_node(node.id),
            );
            let mut group = div().flex().flex_col();
            for &cid in &node.child_ids {
                group = group.child(render_node_recursive(
                    engine,
                    tab_id,
                    store,
                    cid,
                    geometry,
                    handles,
                    callbacks,
                    palette,
                    is_frozen,
                    in_lifecycle_template,
                    z_order,
                    window,
                    cx,
                ));
            }
            return group.into_any_element();
        }
        TagLookupResult::Found => {}
    }

    // 4. Custom view builder (with `catch_unwind` + `Result` fault isolation -> `FYRE-VIEW-001`).
    if has_custom {
        let mut rendered_children = Vec::with_capacity(node.child_ids.len());
        for &cid in &node.child_ids {
            rendered_children.push(render_node_recursive(
                engine,
                tab_id,
                store,
                cid,
                geometry,
                handles,
                callbacks,
                palette,
                is_frozen,
                in_lifecycle_template,
                z_order,
                window,
                cx,
            ));
        }
        let custom_res = {
            let reg = engine.registry();
            let guard = reg.read().expect("registry lock");
            let ctx = CustomViewContext {
                node: &node,
                store,
                style: &style,
                children: rendered_children,
            };
            guard.render_custom_view(&node.tag, &ctx, window, cx)
        };
        if let Some(res) = custom_res {
            return match res {
                Ok(el) => el,
                Err(diag) => {
                    engine.diagnostics_mut().record(diag);
                    div().into_any_element()
                }
            };
        }
    }

    // 5. Render built-in GPUI elements (`57` exact PascalCase tags).
    *z_order += 1;
    let my_z = *z_order;
    let node_text = store.text_content(node.id);
    let mut attr_diags = Vec::new();

    let rendered: AnyElement = match node.tag.as_str() {
        "TableColumn" | "FontFace" => div().into_any_element(),
        "UniformList" => render_uniform_list_leaf(&node, store, &style, my_z, geometry, palette),
        "Tooltip" | "Spacer" | "Divider" | "Text" | "Heading" | "Label" | "Badge" | "Button"
        | "Link" | "NavigationLink" => {
            let lifecycle_text = if node.tag == "Text"
                && in_lifecycle_template
                && let Some(ctx_key) = node.attr("context")
                && let Some(session) = engine.session(tab_id)
            {
                Some(session.resolve_lifecycle_context(ctx_key, &node_text))
            } else {
                None
            };
            render_text_and_action_leaf(
                tab_id,
                &node,
                &style,
                &node_text,
                lifecycle_text,
                my_z,
                geometry,
                handles,
                callbacks,
                palette,
                in_lifecycle_template,
                &mut attr_diags,
                cx,
            )
        }
        "Checkbox" | "Toggle" | "Switch" | "Radio" | "Slider" | "Stepper" | "Picker"
        | "TextField" | "SecureField" | "TextEditor" => render_form_control_leaf(
            tab_id,
            &node,
            &style,
            &node_text,
            handles,
            callbacks,
            palette,
            &mut attr_diags,
            cx,
        ),
        "ProgressView" | "Gauge" | "Spinner" | "Canvas" | "Rectangle" | "RoundedRectangle"
        | "Circle" | "Capsule" | "Image" | "Svg" => render_media_and_shape_leaf(
            &node,
            &style,
            &node_text,
            my_z,
            geometry,
            palette,
            &mut attr_diags,
        ),
        "AsyncImage" => {
            let raw_src = node.attr("src").unwrap_or("");
            let phase = engine.image_loader().resolve_phase(node.id, raw_src, &mut attr_diags);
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
            if let Some(slot_cid) = find_template_slot_child(store, &node, slot_name) {
                let ids: Vec<FyreNodeId> = store
                    .get(slot_cid)
                    .filter(|s| s.tag == "template")
                    .map_or_else(|| vec![slot_cid], |s| s.child_ids.clone());
                let mut children = Vec::with_capacity(ids.len());
                for cid in ids {
                    children.push(render_node_recursive(
                        engine, tab_id, store, cid, geometry, handles, callbacks, palette,
                        is_frozen, in_lifecycle_template, z_order, window, cx,
                    ));
                }
                wrap_plain_children(children)
            } else {
                render_async_image_fallback(&node, &style, phase, palette)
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
                engine.diagnostics_mut().record(
                    FyreDiagnostic::warning(
                        diag_codes::VIEW_CONSTRAINT,
                        format!(
                            "<Table> has {total_cols} columns (max {MAX_TABLE_COLUMNS}); truncating gracefully."
                        ),
                    )
                    .with_node(node.id),
                );
            }
            let mut rows = Vec::with_capacity(row_ids.len());
            for rid in row_ids {
                rows.push(render_node_recursive(
                    engine, tab_id, store, rid, geometry, handles, callbacks, palette, is_frozen,
                    in_lifecycle_template, z_order, window, cx,
                ));
            }
            wrap_table_element(&node, &style, col_titles, rows, my_z, geometry, palette)
        }
        "TableRow" => {
            if node.child_ids.is_empty() {
                engine.diagnostics_mut().record(
                    FyreDiagnostic::warning(
                        diag_codes::VIEW_CONSTRAINT,
                        "<TableRow> contains 0 cells; rendering empty row cleanly.",
                    )
                    .with_node(node.id),
                );
            }
            let mut cells = Vec::with_capacity(node.child_ids.len());
            for &cid in &node.child_ids {
                cells.push(render_node_recursive(
                    engine, tab_id, store, cid, geometry, handles, callbacks, palette, is_frozen,
                    in_lifecycle_template, z_order, window, cx,
                ));
            }
            wrap_table_row_element(tab_id, &node, &style, cells, callbacks, palette)
        }
        "DisclosureGroup" => {
            let expanded = matches!(node.control_state, Some(FyreControlState::Checked(true)))
                || SafeAttributes::explicit_bool(&node.attributes, "isExpanded", false)
                || SafeAttributes::explicit_bool(&node.attributes, "expanded", false);
            let mut children = Vec::new();
            if expanded {
                for &cid in &node.child_ids {
                    children.push(render_node_recursive(
                        engine, tab_id, store, cid, geometry, handles, callbacks, palette,
                        is_frozen, in_lifecycle_template, z_order, window, cx,
                    ));
                }
            }
            wrap_disclosure_element(tab_id, &node, &style, expanded, children, callbacks, palette)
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
                let val = tab_node
                    .attr("value")
                    .or_else(|| tab_node.attr("title"))
                    .unwrap_or("tab")
                    .to_owned();
                let title = tab_node.attr("title").unwrap_or(&val).to_owned();
                let is_sel = (!selected_key.is_empty()
                    && (selected_key == val || selected_key == tab_idx.to_string()))
                    || (selected_key.is_empty() && tab_idx == 0);
                if is_sel {
                    active_tab_id = Some(cid);
                }
                tab_headers.push((cid, val, title, is_sel));
                tab_idx += 1;
            }
            let active_body = active_tab_id.map(|active_id| {
                render_node_recursive(
                    engine, tab_id, store, active_id, geometry, handles, callbacks, palette,
                    is_frozen, in_lifecycle_template, z_order, window, cx,
                )
            });
            wrap_tab_view_element(
                tab_id,
                &node,
                &style,
                tab_headers,
                active_body,
                callbacks,
                palette,
            )
        }
        "Modal" | "Dialog" | "Popover" => {
            let open = SafeAttributes::explicit_bool(&node.attributes, "open", true);
            if !open {
                return div().into_any_element();
            }
            let mut children = Vec::with_capacity(node.child_ids.len());
            for &cid in &node.child_ids {
                children.push(render_node_recursive(
                    engine, tab_id, store, cid, geometry, handles, callbacks, palette, is_frozen,
                    in_lifecycle_template, z_order, window, cx,
                ));
            }
            wrap_container_element(
                &node,
                &style,
                children,
                my_z,
                geometry,
                handles,
                palette,
                &mut attr_diags,
            )
        }
        _ => {
            let mut children = Vec::with_capacity(node.child_ids.len());
            for &cid in &node.child_ids {
                children.push(render_node_recursive(
                    engine, tab_id, store, cid, geometry, handles, callbacks, palette, is_frozen,
                    in_lifecycle_template, z_order, window, cx,
                ));
            }
            wrap_container_element(
                &node,
                &style,
                children,
                my_z,
                geometry,
                handles,
                palette,
                &mut attr_diags,
            )
        }
    };

    for d in attr_diags {
        engine.diagnostics_mut().record(d);
    }
    rendered
}

#[inline(never)]
fn wrap_plain_children(children: Vec<AnyElement>) -> AnyElement {
    let mut wrap = div().flex().flex_col();
    for ch in children {
        wrap = wrap.child(ch);
    }
    wrap.into_any_element()
}

#[inline(never)]
fn render_async_image_fallback(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    phase: AsyncImagePhase,
    palette: GpuiThemePalette,
) -> AnyElement {
    let summary = match phase {
        AsyncImagePhase::Empty => "Loading image...".to_owned(),
        AsyncImagePhase::Success(info) => {
            format!("{} ({}×{})", node.attr("alt").unwrap_or("Loaded"), info.width, info.height)
        }
        AsyncImagePhase::Failure(_) => node.attr("alt").unwrap_or("Image unavailable").to_owned(),
    };
    let mut el = div()
        .p(px(10.0))
        .bg(palette.surface_alt)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.0))
        .text_size(px(12.0))
        .text_color(palette.text_muted)
        .child(summary);
    el = style.apply_to_div(el);
    el.into_any_element()
}

#[inline(never)]
fn render_uniform_list_leaf(
    node: &FyreNode,
    store: &FyreNodeStore,
    style: &GpuiResolvedStyle,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    palette: GpuiThemePalette,
) -> AnyElement {
    let items: Vec<String> = node
        .child_ids
        .iter()
        .filter_map(|&cid| {
            let t = store.text_content(cid);
            (!t.trim().is_empty()).then(|| t.trim().to_owned())
        })
        .collect();
    let count = items.len();
    let row_bg = palette.surface_alt;
    let border = palette.border;
    let text_col = palette.text_primary;
    let list_el = uniform_list(
        ElementId::Name(format!("fyre-ulist-{}", node.id.0).into()),
        count,
        move |range, _w, _cx| {
            range
                .map(|ix| {
                    let label = items.get(ix).cloned().unwrap_or_default();
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .mb(px(4.0))
                        .bg(row_bg)
                        .border_1()
                        .border_color(border)
                        .rounded(px(6.0))
                        .text_color(text_col)
                        .child(label)
                })
                .collect()
        },
    )
    .h(px(180.0))
    .w_full();
    let mut wrap = div().flex().flex_col().w_full();
    wrap = style.apply_to_div(wrap).child(list_el);
    attach_geometry_probe(wrap, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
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
    attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
}

#[inline(never)]
fn wrap_table_row_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    cells: Vec<AnyElement>,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
) -> AnyElement {
    let selected = node.attr("selected").is_some_and(|v| v == "true");
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .p(px(8.0))
        .border_b_1()
        .border_color(palette.border);
    if selected {
        row = row.bg(palette.surface_alt);
    }
    row = style.apply_to_div(row);
    for cell in cells {
        row = row.child(div().flex_1().child(cell));
    }
    let on_in = Arc::clone(&callbacks.on_input);
    let nid = node.id;
    row.id(ElementId::Name(format!("fyre-row-{}", nid.0).into()))
        .cursor_pointer()
        .on_click(move |_, w, cx| {
            on_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
        })
        .into_any_element()
}

#[inline(never)]
fn wrap_disclosure_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    expanded: bool,
    children: Vec<AnyElement>,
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
    container.into_any_element()
}

#[inline(never)]
fn wrap_tab_view_element(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    headers: Vec<(FyreNodeId, String, String, bool)>,
    active_body: Option<AnyElement>,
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
    for (cid, val, title, is_sel) in headers {
        let nid = node.id;
        let on_in = Arc::clone(&callbacks.on_input);
        let btn = div()
            .id(ElementId::Name(format!("fyre-tab-{}-{}", nid.0, cid.0).into()))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .bg(if is_sel { palette.accent } else { palette.surface_alt })
            .text_color(if is_sel { palette.accent_text } else { palette.text_primary })
            .on_click(move |_, w, cx| {
                on_in(
                    tab_id,
                    FyreInputEvent::EditControl {
                        node_id: nid,
                        state: FyreControlState::single_selection(val.clone()),
                    },
                    w,
                    cx,
                );
            })
            .child(title);
        tab_bar = tab_bar.child(btn);
    }
    let mut el = div().flex().flex_col().gap(px(10.0)).w_full();
    el = style.apply_to_div(el).child(tab_bar);
    if let Some(body) = active_body {
        el = el.child(body);
    }
    el.into_any_element()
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
    attr_diags: &mut Vec<FyreDiagnostic>,
) -> AnyElement {
    match node.tag.as_str() {
        "Div" | "Flex" | "NavigationStack" | "Form" => {
            let mut el = div().flex().flex_col();
            if node.tag == "Flex" && node.attr("direction") == Some("row") {
                el = el.flex_row();
            }
            if let Some(gap) = node.attr("gap") {
                let g = SafeAttributes::non_negative_f64(node.id, "gap", Some(gap), 0.0, attr_diags);
                #[allow(clippy::cast_possible_truncation)]
                {
                    el = el.gap(px(g as f32));
                }
            }
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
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
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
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
            let mut el = div().flex().flex_row().items_center().gap(px(spacing as f32));
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "ZStack" => {
            let mut el = div().relative().flex().items_center().justify_center();
            el = style.apply_to_div(el);
            for (idx, child_el) in children.into_iter().enumerate() {
                if idx == 0 {
                    el = el.child(child_el);
                } else {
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
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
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
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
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
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "NavigationSplitView" => {
            let mut el = div().flex().flex_row().gap(px(12.0)).size_full();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "ScrollView" => {
            let scroll_handle = handles.scroll_handle(node.id);
            let mut el = div().flex().flex_col().gap(px(8.0));
            el = style.apply_to_div(el);
            let mut stateful = el
                .id(ElementId::Name(format!("fyre-scroll-{}", node.id.0).into()))
                .overflow_y_scroll()
                .track_scroll(&scroll_handle);
            for ch in children {
                stateful = stateful.child(ch);
            }
            stateful.into_any_element()
        }
        "List" => {
            let mut el = div().flex().flex_col().gap(px(4.0)).w_full();
            el = style.apply_to_div(el);
            for ch in children {
                el = el.child(ch);
            }
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "Tab" => {
            let mut el = div().flex().flex_col().gap(px(8.0));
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
    cx: &mut App,
) -> AnyElement {
    match node.tag.as_str() {
        "Tooltip" => {
            let tip = node.attr("text").unwrap_or(node_text).to_owned();
            let mut el = div()
                .px(px(8.0))
                .py(px(4.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(palette.text_muted)
                .child(tip);
            el = style.apply_to_div(el);
            el.into_any_element()
        }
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
            attach_geometry_probe(el, node.id, my_z, Some(display), Arc::clone(geometry))
                .into_any_element()
        }
        "Heading" => {
            let level = node
                .attr("level")
                .or_else(|| node.attr("aria-level"))
                .and_then(|v| v.trim().parse::<u8>().ok())
                .unwrap_or(1)
                .clamp(1, 6);
            let font_px = match level {
                1 => 26.0,
                2 => 20.0,
                3 => 17.0,
                4 => 15.0,
                _ => 14.0,
            };
            let mut el = div()
                .text_size(px(font_px))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.text_primary)
                .child(node_text.to_owned());
            el = style.apply_to_div(el);
            attach_geometry_probe(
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
            attach_geometry_probe(el, node.id, my_z, Some(text), Arc::clone(geometry))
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
            attach_geometry_probe(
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
                .border_1()
                .border_color(palette.border)
                .rounded(px(7.0))
                .text_size(px(13.0))
                .font_weight(FontWeight::MEDIUM)
                .child(if node_text.is_empty() { "Button".to_owned() } else { node_text.to_owned() });
            if disabled {
                el = el.opacity(0.45);
            } else {
                el = el.cursor_pointer();
            }
            el = style.apply_to_div(el);

            let fh = handles.focus_handle(node.id, cx);
            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            let on_in_hover = Arc::clone(&callbacks.on_input);
            let on_in_key = Arc::clone(&callbacks.on_input);
            let on_nav = Arc::clone(&callbacks.on_navigate);
            let on_life = Arc::clone(&callbacks.on_lifecycle_action);
            let lifecycle_action =
                in_lifecycle_template.then(|| node.attr("action").map(str::to_owned)).flatten();
            let safe_href =
                SafeAttributes::safe_url(node.id, "href", node.attr("href"), false, attr_diags);
            let custom_click = style.on_click_event.clone();

            el.id(ElementId::Name(format!("fyre-btn-{}", nid.0).into()))
                .track_focus(&fh)
                .on_hover(move |hovered: &bool, w, cx| {
                    on_in_hover(
                        tab_id,
                        FyreInputEvent::Hover { node_id: nid, is_hovering: *hovered },
                        w,
                        cx,
                    );
                })
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    on_in_key(
                        tab_id,
                        FyreInputEvent::Key {
                            node_id: Some(nid),
                            key: ev.keystroke.key.clone(),
                            code: ev.keystroke.key.clone(),
                            is_down: true,
                            modifiers: 0,
                        },
                        w,
                        cx,
                    );
                })
                .on_click(move |_ev: &ClickEvent, w, cx| {
                    if let Some(ref act) = lifecycle_action {
                        on_life(tab_id, act.clone(), w, cx);
                    } else if let Some(ref dest) = safe_href {
                        on_nav(tab_id, dest.clone(), w, cx);
                    } else if let Some(ref ev_name) = custom_click {
                        on_in(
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
                        on_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
                    }
                })
                .into_any_element()
        }
        "Link" | "NavigationLink" => {
            let dest = SafeAttributes::safe_url(
                node.id,
                "href",
                node.attr("href").or_else(|| node.attr("destination")),
                false,
                attr_diags,
            );
            let label = if node_text.is_empty() {
                dest.clone().unwrap_or_else(|| "Link".to_owned())
            } else {
                node_text.to_owned()
            };
            let mut el =
                div().text_color(palette.accent).underline().cursor_pointer().child(label);
            el = style.apply_to_div(el);
            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            let on_nav = Arc::clone(&callbacks.on_navigate);
            el.id(ElementId::Name(format!("fyre-link-{}", nid.0).into()))
                .on_click(move |_, w, cx| {
                    if let Some(ref url) = dest {
                        on_nav(tab_id, url.clone(), w, cx);
                    }
                    on_in(tab_id, FyreInputEvent::Activate { node_id: nid }, w, cx);
                })
                .into_any_element()
        }
        _ => div().into_any_element(),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_form_control_leaf(
    tab_id: FyreTabId,
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    node_text: &str,
    handles: &mut GpuiHandleCache,
    callbacks: &FyreRenderCallbacks,
    palette: GpuiThemePalette,
    attr_diags: &mut Vec<FyreDiagnostic>,
    cx: &mut App,
) -> AnyElement {
    match node.tag.as_str() {
        "Checkbox" | "Toggle" | "Switch" | "Radio" => {
            let checked = matches!(node.control_state, Some(FyreControlState::Checked(true)))
                || node.interaction_states.contains(FyreInteractionStates::CHECKED);
            let label =
                node.attr("label").map(str::to_owned).unwrap_or_else(|| node_text.to_owned());
            let indicator = match node.tag.as_str() {
                "Radio" => {
                    if checked { "◉" } else { "○" }
                }
                "Toggle" | "Switch" => {
                    if checked { "●━" } else { "━○" }
                }
                _ => {
                    if checked { "☑" } else { "☐" }
                }
            };
            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .px(px(10.0))
                .py(px(6.0))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(if checked { palette.accent } else { palette.border })
                .rounded(px(7.0))
                .cursor_pointer()
                .child(
                    div()
                        .text_color(if checked { palette.accent } else { palette.text_muted })
                        .child(indicator),
                )
                .child(label);
            el = style.apply_to_div(el);
            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            el.id(ElementId::Name(format!("fyre-chk-{}", nid.0).into()))
                .on_click(move |_, w, cx| {
                    on_in(
                        tab_id,
                        FyreInputEvent::EditControl {
                            node_id: nid,
                            state: FyreControlState::Checked(!checked),
                        },
                        w,
                        cx,
                    );
                })
                .into_any_element()
        }
        "Slider" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let raw_val =
                node.control_state.as_ref().and_then(FyreControlState::as_number).unwrap_or_else(
                    || {
                        SafeAttributes::finite_f64(
                            node.id,
                            "value",
                            node.attr("value"),
                            min_v,
                            attr_diags,
                        )
                    },
                );
            let clamped = raw_val.clamp(min_v, max_v);
            let ratio = if (max_v - min_v).abs() > f64::EPSILON {
                ((clamped - min_v) / (max_v - min_v)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let step =
                SafeAttributes::non_negative_f64(node.id, "step", node.attr("step"), 5.0, attr_diags)
                    .max(0.1);
            let next_val = if clamped + step <= max_v { clamped + step } else { min_v };
            let nid = node.id;
            let on_in = Arc::clone(&callbacks.on_input);
            #[allow(clippy::cast_possible_truncation)]
            let fill_pct = (ratio * 100.0) as f32;

            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.0))
                        .text_color(palette.text_muted)
                        .child(if node_text.is_empty() {
                            "Slider".to_owned()
                        } else {
                            node_text.to_owned()
                        })
                        .child(format!("{clamped:.1} / {max_v:.0}")),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(8.0))
                        .bg(palette.surface_alt)
                        .rounded_full()
                        .overflow_hidden()
                        .child(
                            div().h_full().w(gpui::relative(fill_pct / 100.0)).bg(palette.accent),
                        ),
                );
            el = style.apply_to_div(el);
            el.id(ElementId::Name(format!("fyre-slider-{}", nid.0).into()))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_ev: &MouseDownEvent, w, cx| {
                    on_in(
                        tab_id,
                        FyreInputEvent::EditControl {
                            node_id: nid,
                            state: FyreControlState::number_with_bounds(
                                next_val,
                                Some(min_v),
                                Some(max_v),
                                Some(step),
                            ),
                        },
                        w,
                        cx,
                    );
                })
                .into_any_element()
        }
        "Stepper" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let step =
                SafeAttributes::non_negative_f64(node.id, "step", node.attr("step"), 1.0, attr_diags)
                    .max(0.1);
            let cur =
                node.control_state.as_ref().and_then(FyreControlState::as_number).unwrap_or_else(
                    || {
                        SafeAttributes::finite_f64(
                            node.id,
                            "value",
                            node.attr("value"),
                            min_v,
                            attr_diags,
                        )
                    },
                );
            let nid = node.id;
            let on_dec = Arc::clone(&callbacks.on_input);
            let on_inc = Arc::clone(&callbacks.on_input);
            let dec_val = (cur - step).clamp(min_v, max_v);
            let inc_val = (cur + step).clamp(min_v, max_v);

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id(ElementId::Name(format!("fyre-step-dec-{}", nid.0).into()))
                        .px(px(10.0))
                        .py(px(4.0))
                        .bg(palette.surface_alt)
                        .border_1()
                        .border_color(palette.border)
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .on_click(move |_, w, cx| {
                            on_dec(
                                tab_id,
                                FyreInputEvent::EditControl {
                                    node_id: nid,
                                    state: FyreControlState::number_with_bounds(
                                        dec_val,
                                        Some(min_v),
                                        Some(max_v),
                                        Some(step),
                                    ),
                                },
                                w,
                                cx,
                            );
                        })
                        .child("−"),
                )
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{cur:.0}")))
                .child(
                    div()
                        .id(ElementId::Name(format!("fyre-step-inc-{}", nid.0).into()))
                        .px(px(10.0))
                        .py(px(4.0))
                        .bg(palette.surface_alt)
                        .border_1()
                        .border_color(palette.border)
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .on_click(move |_, w, cx| {
                            on_inc(
                                tab_id,
                                FyreInputEvent::EditControl {
                                    node_id: nid,
                                    state: FyreControlState::number_with_bounds(
                                        inc_val,
                                        Some(min_v),
                                        Some(max_v),
                                        Some(step),
                                    ),
                                },
                                w,
                                cx,
                            );
                        })
                        .child("+"),
                );
            el = style.apply_to_div(el);
            el.into_any_element()
        }
        "Picker" => {
            let options: Vec<String> = node
                .attr("options")
                .map(|s| {
                    s.split(',').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect()
                })
                .unwrap_or_default();
            let selected = node
                .control_state
                .as_ref()
                .and_then(FyreControlState::as_selection)
                .or_else(|| node.attr("selection"))
                .or_else(|| node.attr("value"))
                .unwrap_or("")
                .to_owned();
            let mut row = div().flex().flex_row().flex_wrap().gap(px(6.0));
            row = style.apply_to_div(row);
            for opt in options {
                let is_sel = opt == selected;
                let nid = node.id;
                let on_in = Arc::clone(&callbacks.on_input);
                let opt_val = opt.clone();
                row = row.child(
                    div()
                        .id(ElementId::Name(format!("fyre-pick-{}-{}", nid.0, opt).into()))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if is_sel { palette.accent } else { palette.border })
                        .bg(if is_sel { palette.accent } else { palette.surface_alt })
                        .text_color(if is_sel { palette.accent_text } else { palette.text_primary })
                        .cursor_pointer()
                        .on_click(move |_, w, cx| {
                            on_in(
                                tab_id,
                                FyreInputEvent::EditControl {
                                    node_id: nid,
                                    state: FyreControlState::single_selection(opt_val.clone()),
                                },
                                w,
                                cx,
                            );
                        })
                        .child(opt),
                );
            }
            row.into_any_element()
        }
        "TextField" | "SecureField" | "TextEditor" => {
            let raw_val = node
                .control_state
                .as_ref()
                .and_then(FyreControlState::as_text)
                .or_else(|| node.attr("value"))
                .unwrap_or("")
                .to_owned();
            let placeholder = node.attr("placeholder").unwrap_or("Type here...").to_owned();
            let is_secure = node.tag == "SecureField";
            let is_editor = node.tag == "TextEditor";
            let shown = if raw_val.is_empty() {
                placeholder
            } else if is_secure {
                "•".repeat(raw_val.chars().count())
            } else {
                raw_val.clone()
            };
            let is_placeholder = raw_val.is_empty();
            let fh = handles.focus_handle(node.id, cx);
            let nid = node.id;
            let on_in_key = Arc::clone(&callbacks.on_input);
            let on_in_focus = Arc::clone(&callbacks.on_input);
            let cur_val = raw_val;

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .px(px(10.0))
                .py(px(if is_editor { 10.0 } else { 7.0 }))
                .min_h(px(if is_editor { 76.0 } else { 34.0 }))
                .w_full()
                .bg(palette.surface_alt)
                .border_1()
                .border_color(if node.interaction_states.contains(FyreInteractionStates::FOCUS) {
                    palette.accent
                } else {
                    palette.border
                })
                .rounded(px(7.0))
                .text_color(if is_placeholder { palette.text_muted } else { palette.text_primary })
                .child(shown);
            el = style.apply_to_div(el);
            el.id(ElementId::Name(format!("fyre-input-{}", nid.0).into()))
                .track_focus(&fh)
                .cursor_pointer()
                .on_click(move |_, w, cx| {
                    fh.focus(w);
                    on_in_focus(tab_id, FyreInputEvent::Focus { node_id: Some(nid) }, w, cx);
                })
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    let mut next = cur_val.clone();
                    if ev.keystroke.key == "backspace" {
                        next.pop();
                    } else if let Some(ref kc) = ev.keystroke.key_char
                        && !kc.chars().any(char::is_control)
                    {
                        next.push_str(kc);
                    } else {
                        return;
                    }
                    on_in_key(
                        tab_id,
                        FyreInputEvent::EditControl {
                            node_id: nid,
                            state: FyreControlState::text(next),
                        },
                        w,
                        cx,
                    );
                })
                .into_any_element()
        }
        _ => div().into_any_element(),
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn render_media_and_shape_leaf(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    node_text: &str,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    palette: GpuiThemePalette,
    attr_diags: &mut Vec<FyreDiagnostic>,
) -> AnyElement {
    match node.tag.as_str() {
        "ProgressView" | "Gauge" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let total = SafeAttributes::non_negative_f64(
                node.id,
                "total",
                node.attr("total"),
                max_v,
                attr_diags,
            )
            .max(min_v + 0.001);
            let value =
                SafeAttributes::finite_f64(node.id, "value", node.attr("value"), 0.0, attr_diags)
                    .clamp(min_v, total);
            let pct = ((value - min_v) / (total - min_v)).clamp(0.0, 1.0);
            #[allow(clippy::cast_possible_truncation)]
            let pct_f32 = pct as f32;
            let label = node
                .attr("label")
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{:.0}%", pct * 100.0));
            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.0))
                        .text_color(palette.text_muted)
                        .child(if node_text.is_empty() {
                            label.clone()
                        } else {
                            node_text.to_owned()
                        })
                        .child(format!("{:.0}%", pct * 100.0)),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(8.0))
                        .bg(palette.surface_alt)
                        .rounded_full()
                        .overflow_hidden()
                        .child(div().h_full().w(gpui::relative(pct_f32)).bg(palette.accent)),
                );
            el = style.apply_to_div(el);
            attach_geometry_probe(el, node.id, my_z, Some(label), Arc::clone(geometry))
                .into_any_element()
        }
        "Spinner" => {
            let label = node.attr("label").unwrap_or("Loading...").to_owned();
            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_color(palette.accent)
                .child("◌")
                .child(div().text_color(palette.text_muted).child(label));
            el = style.apply_to_div(el);
            el.into_any_element()
        }
        "Canvas" => {
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                260.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                120.0,
                attr_diags,
            );
            let fill_col = style
                .shape_fill
                .or_else(|| node.attr("fill").and_then(parse_color_str))
                .unwrap_or(palette.accent);
            let geo_clone = Arc::clone(geometry);
            let nid = node.id;
            let bar_values: Vec<f32> = node
                .attr("data")
                .map(|s| {
                    s.split(',')
                        .filter_map(|v| v.trim().parse::<f32>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .collect()
                })
                .filter(|v: &Vec<f32>| !v.is_empty())
                .unwrap_or_else(|| vec![0.35, 0.72, 0.55, 0.90, 0.64, 0.82]);

            #[allow(clippy::cast_possible_truncation)]
            let mut el = div()
                .w(px(w_px as f32))
                .h(px(h_px as f32))
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(8.0))
                .overflow_hidden();
            el = style.apply_to_div(el).child(
                canvas(
                    move |bounds: Bounds<Pixels>, _w, _cx| {
                        geo_clone.update_node(
                            nid,
                            bounds_to_rect(bounds),
                            true,
                            my_z,
                            None,
                            None,
                        );
                        bounds
                    },
                    move |bounds: Bounds<Pixels>, _prepaint, window, _cx| {
                        let count = bar_values.len().max(1);
                        let bw = f32::from(bounds.size.width) / (count as f32);
                        let bh = f32::from(bounds.size.height);
                        for (i, &val) in bar_values.iter().enumerate() {
                            let clamped = val.clamp(0.05, 1.0);
                            let h = (bh - 16.0).max(4.0) * clamped;
                            let rect = Bounds::new(
                                Point::new(
                                    bounds.origin.x + px((i as f32) * bw + 4.0),
                                    bounds.origin.y + px(bh - h - 8.0),
                                ),
                                gpui::size(px((bw - 8.0).max(4.0)), px(h)),
                            );
                            window.paint_quad(fill(rect, fill_col));
                        }
                    },
                )
                .size_full(),
            );
            el.into_any_element()
        }
        "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" => {
            let default_size = SafeAttributes::non_negative_f64(
                node.id,
                "size",
                node.attr("size"),
                56.0,
                attr_diags,
            );
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                default_size,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                default_size,
                attr_diags,
            );
            let radius = SafeAttributes::non_negative_f64(
                node.id,
                "cornerRadius",
                node.attr("cornerRadius"),
                10.0,
                attr_diags,
            );
            let fill_col = style
                .shape_fill
                .or_else(|| node.attr("fill").and_then(parse_color_str))
                .unwrap_or(palette.accent);
            let stroke_col = style
                .shape_stroke
                .or_else(|| node.attr("stroke").and_then(parse_color_str));
            #[allow(clippy::cast_possible_truncation)]
            let mut el = div().w(px(w_px as f32)).h(px(h_px as f32)).bg(fill_col);
            match node.tag.as_str() {
                "RoundedRectangle" => {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        el = el.rounded(px(radius as f32));
                    }
                }
                "Circle" | "Capsule" => {
                    el = el.rounded_full();
                }
                _ => {}
            }
            if let Some(sc) = stroke_col {
                el = el.border_2().border_color(sc);
            }
            el = style.apply_to_div(el);
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "Image" => {
            let safe_src =
                SafeAttributes::safe_url(node.id, "src", node.attr("src"), true, attr_diags);
            let alt = node.attr("alt").unwrap_or("Image").to_owned();
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                96.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                64.0,
                attr_diags,
            );
            let mut el = div()
                .flex()
                .items_center()
                .justify_center()
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(8.0))
                .overflow_hidden();
            #[allow(clippy::cast_possible_truncation)]
            {
                el = el.w(px(w_px as f32)).h(px(h_px as f32));
            }
            if let Some(src) = safe_src {
                el = el.child(img(SharedString::from(src)).size_full());
            } else {
                el = el.text_size(px(12.0)).text_color(palette.text_muted).child(alt);
            }
            el = style.apply_to_div(el);
            attach_geometry_probe(el, node.id, my_z, None, Arc::clone(geometry)).into_any_element()
        }
        "Svg" => {
            let path = node
                .attr("path")
                .or_else(|| node.attr("src"))
                .unwrap_or("fyre-mark.svg")
                .to_owned();
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                32.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                32.0,
                attr_diags,
            );
            #[allow(clippy::cast_possible_truncation)]
            let mut svg_el =
                svg().path(SharedString::from(path)).w(px(w_px as f32)).h(px(h_px as f32));
            if let Some(col) = node.attr("color").and_then(parse_color_str).or(style.text_color) {
                svg_el = svg_el.text_color(col);
            }
            let mut wrap = div().flex().items_center().justify_center();
            wrap = style.apply_to_div(wrap).child(svg_el);
            attach_geometry_probe(wrap, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        _ => div().into_any_element(),
    }
}

/// Attaches a zero-paint GPUI `canvas(...)` prepaint bounds observer onto `el` so
/// `GeometrySnapshot` receives live pixel layout rects directly from GPUI's layout engine (`SPEC.md` §3.6 & §10.4).
fn attach_geometry_probe(
    el: Div,
    node_id: FyreNodeId,
    z_order: i64,
    rendered_text: Option<String>,
    geometry: Arc<GeometrySnapshot>,
) -> Div {
    el.relative().child(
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

fn bounds_to_rect(bounds: Bounds<Pixels>) -> FyreRect {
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

/// Ready-to-mount GPUI [`Render`] view hosting a live [`FyreEngine`] tab (`SPEC.md` §12.2 starter).
pub struct FyreRootView<H: FyreHost + 'static = LocalVmlMockHost> {
    pub engine: Arc<Mutex<FyreEngine<H>>>,
    pub tab_id: FyreTabId,
    pub handles: GpuiHandleCache,
    #[cfg(debug_assertions)]
    pub show_debug_diagnostics: bool,
    #[cfg(debug_assertions)]
    pub highlight_node_id: Option<FyreNodeId>,
}

impl<H: FyreHost + 'static> FyreRootView<H> {
    #[must_use]
    pub fn new(engine: Arc<Mutex<FyreEngine<H>>>, tab_id: FyreTabId) -> Self {
        Self {
            engine,
            tab_id,
            handles: GpuiHandleCache::default(),
            #[cfg(debug_assertions)]
            show_debug_diagnostics: false,
            #[cfg(debug_assertions)]
            highlight_node_id: None,
        }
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
                if let Ok(mut guard) = eng_in.lock() {
                    guard.dispatch_input(tid, ev);
                }
                let _ = e1.update(cx, |_, cx| cx.notify());
            }),
            on_navigate: Arc::new(move |tid, url, _w, cx| {
                if let Ok(mut guard) = eng_nav.lock() {
                    guard.navigate(tid, &url);
                }
                let _ = e2.update(cx, |_, cx| cx.notify());
            }),
            on_lifecycle_action: Arc::new(move |tid, act, _w, cx| {
                if let Ok(mut guard) = eng_life.lock() {
                    guard.trigger_lifecycle_action(tid, &act);
                }
                let _ = e3.update(cx, |_, cx| cx.notify());
            }),
            on_dialog_respond: Arc::new(move |tid, req_id, resp, _w, cx| {
                if let Ok(mut guard) = eng_dlg.lock() {
                    guard.respond_dialog(tid, req_id, resp);
                }
                let _ = e4.update(cx, |_, cx| cx.notify());
            }),
            on_dismiss_modal: Arc::new(move |tid, _w, cx| {
                if let Ok(mut guard) = eng_mod.lock() {
                    guard.dismiss_modal(tid);
                }
                let _ = e5.update(cx, |_, cx| cx.notify());
            }),
            on_dismiss_banner: Arc::new(move |tid, _w, cx| {
                if let Ok(mut guard) = eng_ban.lock()
                    && let Some(s) = guard.session_mut(tid)
                {
                    s.navigation.dismiss_error_banner();
                }
                let _ = e6.update(cx, |_, cx| cx.notify());
            }),
        };

        let mut root = div().relative().size_full();
        if let Ok(mut guard) = self.engine.lock() {
            let tree = render_tab_tree(
                &mut *guard,
                self.tab_id,
                &mut self.handles,
                &callbacks,
                window,
                cx,
            );
            root = root.child(tree);

            #[cfg(debug_assertions)]
            if self.show_debug_diagnostics {
                root = root.child(crate::devtools::FyreDiagnosticsOverlay::render(
                    guard.diagnostics().entries(),
                    true,
                ));
            }
            #[cfg(debug_assertions)]
            if let Some(hid) = self.highlight_node_id
                && let Some(session) = guard.session(self.tab_id)
                && let Some(rect) = session.geometry.layout_box(hid)
            {
                let tag = session.store.get(hid).map_or("Node", |n| n.tag.as_str());
                #[allow(clippy::cast_possible_truncation)]
                {
                    root = root.child(crate::devtools::FyreNodeHighlightOverlay::render(
                        tag,
                        rect.x as f32,
                        rect.y as f32,
                        rect.width as f32,
                        rect.height as f32,
                    ));
                }
            }
        }
        root
    }
}
