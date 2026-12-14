//! Native GPUI [`ShowcaseView`] (`impl gpui::Render`) hosting the branded 16-route sidebar,
//! toolbar, live composable Fyre VML viewport, and collapsible 3-tab syntax-highlighted Source
//! Inspector (`VML` / `gpui.vss` / `tokens.vss`) + Copy button.

use std::sync::Arc;

use fyre_bridge::{FyreColorScheme, FyreHost};
use fyre_gpui::{
    FyreRenderCallbacks, GpuiHandleCache, GpuiThemePalette, render_tab_tree,
};
use gpui::{
    AnyElement, ClipboardItem, Context, ElementId, FontWeight, Hsla, InteractiveElement,
    IntoElement, ParentElement, Render, Rgba, ScrollHandle, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px, svg,
};

use crate::controller::{
    HighlightTokenKind, InspectorTab, ShowcaseController, highlight_source_line,
};
use crate::routes::SHOWCASE_ROUTES;

/// Root GPUI view for the interactive 16-route Fyre GPUI Showcase application.
pub struct ShowcaseView {
    pub controller: ShowcaseController,
    handles: GpuiHandleCache,
    sidebar_scroll: ScrollHandle,
    inspector_scroll: ScrollHandle,
}

impl ShowcaseView {
    #[must_use]
    pub fn new(initial_route: &str, inspector_open: bool) -> Self {
        Self {
            controller: ShowcaseController::new(initial_route, inspector_open),
            handles: GpuiHandleCache::default(),
            sidebar_scroll: ScrollHandle::new(),
            inspector_scroll: ScrollHandle::new(),
        }
    }

    fn token_color(kind: HighlightTokenKind, scheme: FyreColorScheme) -> Hsla {
        let dark = scheme == FyreColorScheme::Dark;
        let rgb = match (kind, dark) {
            (HighlightTokenKind::Tag, true) => 0x38bdf8,
            (HighlightTokenKind::Tag, false) => 0x0284c7,
            (HighlightTokenKind::Attribute, true) => 0xfbbf24,
            (HighlightTokenKind::Attribute, false) => 0xb45309,
            (HighlightTokenKind::StringLit, true) => 0x34d399,
            (HighlightTokenKind::StringLit, false) => 0x047857,
            (HighlightTokenKind::Keyword, true) => 0xf472b6,
            (HighlightTokenKind::Keyword, false) => 0xbe185d,
            (HighlightTokenKind::Modifier, true) => 0xa78bfa,
            (HighlightTokenKind::Modifier, false) => 0x6d28d9,
            (HighlightTokenKind::Comment, true) => 0x64748b,
            (HighlightTokenKind::Comment, false) => 0x64748b,
            (HighlightTokenKind::Plain, true) => 0xe2e8f0,
            (HighlightTokenKind::Plain, false) => 0x1e293b,
        };
        let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
        let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
        let b = (rgb & 0xff) as f32 / 255.0;
        Hsla::from(Rgba { r, g, b, a: 1.0 })
    }

    #[inline(never)]
    fn render_sidebar(&self, palette: GpuiThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let mut route_list = div()
            .id(ElementId::Name("showcase-sidebar-scroll".into()))
            .flex()
            .flex_col()
            .flex_1()
            .gap(px(2.0))
            .overflow_y_scroll()
            .track_scroll(&self.sidebar_scroll);

        for route in &SHOWCASE_ROUTES {
            let is_active = self.controller.current_path == route.path;
            let route_path = route.path;
            let row_bg = if is_active { palette.accent } else { palette.surface_bg };
            let row_fg = if is_active { palette.accent_text } else { palette.text_primary };
            let sub_fg = if is_active { palette.accent_text } else { palette.text_muted };

            route_list = route_list.child(
                div()
                    .id(ElementId::Name(format!("nav-route-{}", route.index).into()))
                    .flex()
                    .flex_col()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .bg(row_bg)
                    .text_color(row_fg)
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _ev, _w, cx| {
                        view.controller.navigate(route_path);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(if is_active {
                                FontWeight::BOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .child(format!("{:02}. {}", route.index, route.title)),
                    )
                    .child(div().text_size(px(10.0)).text_color(sub_fg).child(route.path)),
            );
        }

        div()
            .flex()
            .flex_col()
            .w(px(236.0))
            .h_full()
            .p(px(12.0))
            .gap(px(10.0))
            .bg(palette.surface_bg)
            .border_r_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .pb(px(8.0))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        svg()
                            .path(SharedString::from("fyre-mark.svg"))
                            .size(px(28.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(15.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(palette.text_primary)
                                    .child("Fyre GPUI"),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(palette.text_muted)
                                    .child("text/gpui+vml · 16 routes"),
                            ),
                    ),
            )
            .child(route_list)
            .into_any_element()
    }

    #[inline(never)]
    fn render_toolbar(
        &self,
        scheme: FyreColorScheme,
        palette: GpuiThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let gpu_label = self.controller.engine.host().client_profile().gpu.as_str().to_uppercase();
        let theme_label = match scheme {
            FyreColorScheme::Dark => "Dark",
            FyreColorScheme::Light => "Light",
        };
        let inspector_open = self.controller.inspector_open;

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px(px(14.0))
            .py(px(8.0))
            .gap(px(10.0))
            .bg(palette.surface_bg)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(ElementId::Name("tb-back".into()))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                let _ = view.controller.go_back();
                                cx.notify();
                            }))
                            .child("←"),
                    )
                    .child(
                        div()
                            .id(ElementId::Name("tb-forward".into()))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                let _ = view.controller.go_forward();
                                cx.notify();
                            }))
                            .child("→"),
                    )
                    .child(
                        div()
                            .id(ElementId::Name("tb-reload".into()))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.controller.reload();
                                cx.notify();
                            }))
                            .child("↻"),
                    )
                    .child(
                        div()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .text_size(px(12.0))
                            .text_color(palette.text_primary)
                            .child(format!("fyre://gpui{}", self.controller.current_path)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .text_size(px(11.0))
                            .text_color(palette.text_muted)
                            .child(format!("GPU: {gpu_label}")),
                    )
                    .child(
                        div()
                            .id(ElementId::Name("tb-theme".into()))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.surface_alt)
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.controller.toggle_color_scheme();
                                cx.notify();
                            }))
                            .child(format!("Theme: {theme_label}")),
                    )
                    .child(
                        div()
                            .id(ElementId::Name("tb-inspector".into()))
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(if inspector_open { palette.accent } else { palette.surface_alt })
                            .text_color(if inspector_open {
                                palette.accent_text
                            } else {
                                palette.text_primary
                            })
                            .text_size(px(12.0))
                            .cursor_pointer()
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.controller.inspector_open = !view.controller.inspector_open;
                                cx.notify();
                            }))
                            .child(if inspector_open { "Hide Source" } else { "Source Inspector" }),
                    ),
            )
            .into_any_element()
    }

    #[inline(never)]
    fn render_inspector(
        &self,
        scheme: FyreColorScheme,
        palette: GpuiThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active_tab = self.controller.inspector_tab;
        let raw_source = self.controller.active_inspector_source();

        let mut tab_bar = div().flex().flex_row().items_center().gap(px(4.0));
        for tab in InspectorTab::all() {
            let selected = tab == active_tab;
            tab_bar = tab_bar.child(
                div()
                    .id(ElementId::Name(format!("insp-tab-{}", tab.label()).into()))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if selected { palette.accent } else { palette.surface_alt })
                    .text_color(if selected {
                        palette.accent_text
                    } else {
                        palette.text_primary
                    })
                    .text_size(px(11.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.controller.inspector_tab = tab;
                        cx.notify();
                    }))
                    .child(tab.label()),
            );
        }

        let copy_btn = div()
            .id(ElementId::Name("insp-copy-btn".into()))
            .px(px(9.0))
            .py(px(4.0))
            .rounded(px(5.0))
            .bg(palette.surface_alt)
            .border_1()
            .border_color(palette.border)
            .text_size(px(11.0))
            .cursor_pointer()
            .on_click(cx.listener(|view, _, _, cx| {
                let src = view.controller.active_inspector_source();
                cx.write_to_clipboard(ClipboardItem::new_string(src));
                let _ = view.controller.copy_active_source_via_capability();
                cx.notify();
            }))
            .child("Copy");

        let mut code_lines = div()
            .id(ElementId::Name("insp-code-scroll".into()))
            .flex()
            .flex_col()
            .flex_1()
            .gap(px(2.0))
            .p(px(10.0))
            .overflow_y_scroll()
            .track_scroll(&self.inspector_scroll);

        for (idx, line) in raw_source.lines().enumerate() {
            let spans = highlight_source_line(line, active_tab);
            let mut row = div().flex().flex_row().gap(px(8.0)).text_size(px(11.0));
            row = row.child(
                div()
                    .w(px(28.0))
                    .text_color(palette.text_muted)
                    .child(format!("{:>3}", idx + 1)),
            );
            let mut line_text = div().flex().flex_row().flex_1();
            for sp in spans {
                line_text = line_text.child(
                    div().text_color(Self::token_color(sp.kind, scheme)).child(sp.text),
                );
            }
            code_lines = code_lines.child(row.child(line_text));
        }

        let mut inspector_panel = div()
            .flex()
            .flex_col()
            .w(px(420.0))
            .h_full()
            .bg(palette.surface_bg)
            .border_l_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .p(px(8.0))
                    .border_b_1()
                    .border_color(palette.border)
                    .child(tab_bar)
                    .child(copy_btn),
            )
            .child(code_lines);

        if let Some(ref banner) = self.controller.status_banner {
            inspector_panel = inspector_panel.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .border_t_1()
                    .border_color(palette.border)
                    .text_size(px(11.0))
                    .text_color(palette.success)
                    .child(banner.clone()),
            );
        }

        inspector_panel.into_any_element()
    }
}

impl Render for ShowcaseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scheme = self.controller.engine.host().client_profile().color_scheme;
        let palette = GpuiThemePalette::for_scheme(scheme);
        let entity_handle = cx.entity().downgrade();

        let callbacks = {
            let h_in = entity_handle.clone();
            let h_nav = entity_handle.clone();
            let h_lc = entity_handle.clone();
            let h_dlg = entity_handle.clone();
            let h_modal = entity_handle.clone();
            let h_banner = entity_handle.clone();
            FyreRenderCallbacks {
                on_input: Arc::new(move |_tab, ev, _w, app| {
                    let _ = h_in.update(app, |view, cx| {
                        view.controller.handle_input(ev);
                        cx.notify();
                    });
                }),
                on_navigate: Arc::new(move |_tab, url, _w, app| {
                    let _ = h_nav.update(app, |view, cx| {
                        view.controller.navigate(&url);
                        cx.notify();
                    });
                }),
                on_lifecycle_action: Arc::new(move |tab, action, _w, app| {
                    let _ = h_lc.update(app, |view, cx| {
                        let _ = view.controller.engine.trigger_lifecycle_action(tab, &action);
                        cx.notify();
                    });
                }),
                on_dialog_respond: Arc::new(move |_tab, req_id, resp, _w, app| {
                    let _ = h_dlg.update(app, |view, cx| {
                        view.controller.respond_dialog(req_id, resp);
                        cx.notify();
                    });
                }),
                on_dismiss_modal: Arc::new(move |tab, _w, app| {
                    let _ = h_modal.update(app, |view, cx| {
                        let _ = view.controller.engine.dismiss_modal(tab);
                        cx.notify();
                    });
                }),
                on_dismiss_banner: Arc::new(move |tab, _w, app| {
                    let _ = h_banner.update(app, |view, cx| {
                        if let Some(s) = view.controller.engine.session_mut(tab) {
                            s.navigation.dismiss_error_banner();
                        }
                        cx.notify();
                    });
                }),
            }
        };

        let sidebar = self.render_sidebar(palette, cx);
        let toolbar = self.render_toolbar(scheme, palette, cx);
        let tab_id = self.controller.tab_id;
        let fyre_body = render_tab_tree(
            &mut self.controller.engine,
            tab_id,
            &mut self.handles,
            &callbacks,
            window,
            cx,
        );

        let mut content_row = div()
            .flex()
            .flex_row()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .child(div().flex_1().size_full().overflow_hidden().child(fyre_body));

        if self.controller.inspector_open {
            content_row = content_row.child(self.render_inspector(scheme, palette, cx));
        }

        div()
            .flex()
            .flex_row()
            .size_full()
            .bg(palette.canvas_bg)
            .text_color(palette.text_primary)
            .child(sidebar)
            .child(div().flex().flex_col().flex_1().size_full().child(toolbar).child(content_row))
    }
}
