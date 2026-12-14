//! Layer-4 Conformance & Honest Multi-Frame End-to-End Interaction Test Suite for
//! `fyre-showcase-kit` (`SPEC.md` §12.2–§12.4).
//!
//! Simulates REAL GPUI clicks, drags, keystrokes, focus preservation, scrolling, tab switching,
//! modals, prompt dialogs, disabled suppression, window resize, and verifies the ACTUAL rendered
//! `FyreNodeStore` text/control nodes and `GeometrySnapshot` pixel rects mutate as expected.

use fyre_bridge::{
    FyreColorScheme, FyreControlState, FyreDialogResponse, FyreGpuBackend, FyreHost,
    FyreInputEvent, diag_codes,
};
use fyre_gpui::ActiveModalPresentation;
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, ShowcaseView, highlight_source_line,
    showcase_asset_source,
};
use gpui::{
    Modifiers, MouseButton, Point, ScrollDelta, ScrollWheelEvent, TouchPhase, VisualTestContext,
    point, px, size,
};

fn node_center(view: &gpui::Entity<ShowcaseView>, vcx: &VisualTestContext, dom_id: &str) -> Point<gpui::Pixels> {
    view.read_with(vcx, |showcase, _cx| {
        let session = showcase.controller.session().expect("session");
        let nid = session
            .store
            .find_by_attr_id(dom_id)
            .unwrap_or_else(|| panic!("DOM element #{dom_id} not found"));
        let rect = session
            .geometry
            .layout_box(nid)
            .unwrap_or_else(|| panic!("GeometrySnapshot missing rect for #{dom_id}"));
        assert!(
            rect.width > 0.0 && rect.height > 0.0,
            "#{dom_id} must have positive layout bounds, got {rect:?}"
        );
        #[allow(clippy::cast_possible_truncation)]
        point(px((rect.x + rect.width * 0.5) as f32), px((rect.y + rect.height * 0.5) as f32))
    })
}

fn node_rect(view: &gpui::Entity<ShowcaseView>, vcx: &VisualTestContext, dom_id: &str) -> fyre_bridge::FyreRect {
    view.read_with(vcx, |showcase, _cx| {
        let session = showcase.controller.session().expect("session");
        let nid = session
            .store
            .find_by_attr_id(dom_id)
            .unwrap_or_else(|| panic!("DOM element #{dom_id} not found"));
        let rect = session
            .geometry
            .layout_box(nid)
            .unwrap_or_else(|| panic!("GeometrySnapshot missing rect for #{dom_id}"));
        assert!(rect.width > 0.0 && rect.height > 0.0, "#{dom_id} rect={rect:?}");
        rect
    })
}

fn rendered_text_of(view: &gpui::Entity<ShowcaseView>, vcx: &VisualTestContext, dom_id: &str) -> String {
    view.read_with(vcx, |showcase, _cx| {
        let session = showcase.controller.session().expect("session");
        let nid = session
            .store
            .find_by_attr_id(dom_id)
            .unwrap_or_else(|| panic!("DOM element #{dom_id} not found"));
        session.store.text_content(nid)
    })
}

#[test]
fn all_16_routes_pass_zero_diagnostic_sweep() {
    let mut ctrl = ShowcaseController::new("/counter", true);
    let report = ctrl.verify_all_16_routes();
    assert_eq!(report.results.len(), 16);
    for r in &report.results {
        assert!(
            r.passed,
            "route {} failed check: nodes={} diagnostics={} intentional={}",
            r.path, r.node_count, r.diagnostics_count, r.intentional_diagnostics
        );
    }
    assert!(report.all_passed());
    assert!(showcase_asset_source().contains("fyre-mark.svg"));
    assert!(showcase_asset_source().contains("fyre-preview.png"));
}

#[test]
fn counter_incremental_diff_desktop_native_accept_and_source_inspector_copy() {
    let mut ctrl = ShowcaseController::new("/counter", true);

    // 1. Counter incremental `RenderOp::SetText` diffing mutates the RENDERED store text node!
    let inc_id = ctrl.session().unwrap().store.find_by_attr_id("btn-inc").unwrap();
    let val_id = ctrl.session().unwrap().store.find_by_attr_id("counter-value").unwrap();
    assert_eq!(ctrl.session().unwrap().store.text_content(val_id), "0");

    ctrl.handle_input(FyreInputEvent::Activate { node_id: inc_id });
    assert_eq!(ctrl.session().unwrap().store.text_content(val_id), "1");
    ctrl.handle_input(FyreInputEvent::Activate { node_id: inc_id });
    assert_eq!(ctrl.session().unwrap().store.text_content(val_id), "2");
    assert_eq!(ctrl.state.lock().unwrap().counter, 2);

    // 2. `/desktop-native` live RFC 9110 Accept negotiation across Metal / Vulkan / DX12 & Dark/Light!
    ctrl.navigate("/desktop-native");
    let hist_before = ctrl.session().unwrap().navigation.entries().len();
    assert_eq!(ctrl.engine.host().client_profile().gpu, Some(FyreGpuBackend::Metal));
    ctrl.apply_desktop_preset("vulkan");
    assert_eq!(ctrl.engine.host().client_profile().gpu, Some(FyreGpuBackend::Vulkan));
    assert!(ctrl.current_vml_source().contains("gpu=vulkan"));
    ctrl.apply_desktop_preset("dx12");
    assert_eq!(ctrl.engine.host().client_profile().gpu, Some(FyreGpuBackend::Dx12));
    assert!(ctrl.current_vml_source().contains("gpu=dx12"));
    ctrl.toggle_color_scheme();
    assert_eq!(ctrl.engine.host().client_profile().color_scheme, FyreColorScheme::Light);
    // Preset & theme reload MUST NOT pollute history stack!
    assert_eq!(ctrl.session().unwrap().navigation.entries().len(), hist_before);

    // 3. 3-tab syntax-highlighted Source Inspector (`VML` / `gpui.vss` / `tokens.vss`) + Copy via `fyre.clipboard`!
    for tab in InspectorTab::all() {
        ctrl.inspector_tab = tab;
        let src = ctrl.active_inspector_source();
        assert!(!src.is_empty());
        let first_line = src.lines().next().unwrap_or("");
        assert!(!highlight_source_line(first_line, tab).is_empty());
        let copy_res = ctrl.copy_active_source_via_capability();
        assert!(copy_res.is_ok(), "copy via fyre.clipboard failed for {tab:?}: {copy_res:?}");
    }
}

#[test]
fn navigation_modals_dialogs_lifecycle_and_200_op_benchmark_burst() {
    let mut ctrl = ShowcaseController::new("/navigation", false);

    // Queue FIFO dialog and answer it; verify rendered status text mutates!
    let dlg_btn = ctrl.session().unwrap().store.find_by_attr_id("dlg-prompt").unwrap();
    ctrl.handle_input(FyreInputEvent::Activate { node_id: dlg_btn });
    let active_dlg = ctrl.session().unwrap().active_dialog().expect("prompt dialog queued").id;
    ctrl.respond_dialog(active_dlg, FyreDialogResponse::Accepted(Some("gpui-ok".to_owned())));
    assert!(ctrl.session().unwrap().active_dialog().is_none());
    let dlg_status_id = ctrl.session().unwrap().store.find_by_attr_id("dlg-status").unwrap();
    assert!(ctrl.session().unwrap().store.text_content(dlg_status_id).contains("gpui-ok"));

    // Lifecycle disconnect overlay & back dismissal.
    ctrl.navigate("/lifecycle");
    let disc_btn = ctrl.session().unwrap().store.find_by_attr_id("lc-disconnect").unwrap();
    ctrl.handle_input(FyreInputEvent::Activate { node_id: disc_btn });
    assert!(ctrl.session().unwrap().active_lifecycle.is_some());
    assert!(ctrl.engine.trigger_lifecycle_action(ctrl.tab_id, "back"));
    assert!(ctrl.session().unwrap().active_lifecycle.is_none());

    // 200-op benchmark diff burst mutates rendered DOM text nodes (not just hidden state)!
    ctrl.navigate("/benchmark");
    let (us, ops) = ctrl.run_benchmark_burst();
    assert_eq!(ops, 200);
    assert!(us > 0.0);
    let cell0 = ctrl.session().unwrap().store.find_by_attr_id("bench-cell-0").unwrap();
    let lat_id = ctrl.session().unwrap().store.find_by_attr_id("bench-latency").unwrap();
    assert!(ctrl.session().unwrap().store.text_content(cell0).contains("op #"));
    assert!(ctrl.session().unwrap().store.text_content(lat_id).ends_with("µs"));
    assert_ne!(ctrl.session().unwrap().store.text_content(lat_id), "0.0 µs");
}

#[gpui::test]
fn headless_gpui_showcase_renders_all_16_routes_and_resiliency_fault_isolation(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx) = cx.add_window_view(|window, cx| {
        ShowcaseView::new_with_window("/counter", true, window, cx)
    });
    vcx.run_until_parked();

    for route in &SHOWCASE_ROUTES {
        let route_path = route.path;
        view.update(vcx, |showcase, cx| {
            showcase.controller.engine.diagnostics_mut().clear();
            showcase.controller.navigate(route_path);
            cx.notify();
        });
        vcx.run_until_parked();

        view.read_with(vcx, |showcase, _cx| {
            let diags = showcase.controller.engine.diagnostics().entries();
            if route.intentional_diagnostics {
                // `/resiliency` must isolate `<ExplodingDemo>` (`FYRE-VIEW-001`), tag/mod faults, AND `FYRE-ATTR-001`!
                assert!(
                    diags.iter().any(|d| d.code == diag_codes::VIEW_FAULT),
                    "expected FYRE-VIEW-001 on /resiliency during live GPUI render, got {diags:?}"
                );
                assert!(
                    diags.iter().any(|d| d.code == diag_codes::TAG_UNKNOWN),
                    "expected FYRE-TAG-001 on /resiliency"
                );
                assert!(
                    diags.iter().any(|d| d.code == diag_codes::TAG_CASING),
                    "expected FYRE-TAG-002 on /resiliency"
                );
                assert!(
                    diags.iter().any(|d| d.code == diag_codes::ATTR_SANITIZED),
                    "expected FYRE-ATTR-001 on /resiliency, got {diags:?}"
                );
            } else {
                assert!(
                    diags.is_empty(),
                    "route {} produced unexpected GPUI render diagnostics: {:?}",
                    route.path,
                    diags
                );
            }
        });
    }
}

#[gpui::test]
fn e2e_counter_buttons_and_benchmark_clicks_mutate_rendered_text(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = cx.add_window_view(|window, cx| {
        ShowcaseView::new_with_window("/counter", false, window, cx)
    });
    vcx.run_until_parked();

    // 1. `/counter` live mouse clicks mutate rendered `store.text_content(counter-value)` -> "1", "2", "0".
    assert_eq!(rendered_text_of(&view, vcx, "counter-value"), "0");
    let inc_pt = node_center(&view, vcx, "btn-inc");
    vcx.simulate_click(inc_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "counter-value"), "1");

    vcx.simulate_click(inc_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "counter-value"), "2");

    let reset_pt = node_center(&view, vcx, "btn-reset");
    vcx.simulate_click(reset_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "counter-value"), "0");

    // 2. `/buttons` live click mutates `#button-last-action`, disabled button stays suppressed,
    //    and `<Link>` navigates cleanly with ZERO spurious `FYRE-EVT-002`.
    view.update(vcx, |showcase, cx| {
        showcase.controller.engine.diagnostics_mut().clear();
        showcase.controller.navigate("/buttons");
        cx.notify();
    });
    vcx.run_until_parked();

    let primary_pt = node_center(&view, vcx, "btn-primary-demo");
    vcx.simulate_click(primary_pt, Modifiers::none());
    vcx.run_until_parked();
    let after_primary = rendered_text_of(&view, vcx, "button-last-action");
    assert!(
        after_primary.contains("btn-primary-demo"),
        "expected #button-last-action to update on click, got '{after_primary}'"
    );

    let disabled_pt = node_center(&view, vcx, "btn-disabled-demo");
    vcx.simulate_click(disabled_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        rendered_text_of(&view, vcx, "button-last-action"),
        after_primary,
        "disabled button must NOT fire click handler"
    );

    let link_pt = node_center(&view, vcx, "link-to-vss");
    vcx.simulate_click(link_pt, Modifiers::none());
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        assert_eq!(showcase.controller.current_path, "/vss");
        assert!(
            !showcase
                .controller
                .engine
                .diagnostics()
                .entries()
                .iter()
                .any(|d| d.code == diag_codes::EVT_SUPPRESSED),
            "clicking <Link> must not emit stale-node FYRE-EVT-002"
        );
    });

    // 3. `/benchmark` live click updates actual rendered `#bench-cell-0` and `#bench-latency`.
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/benchmark");
        cx.notify();
    });
    vcx.run_until_parked();

    let bench_pt = node_center(&view, vcx, "btn-run-bench");
    vcx.simulate_click(bench_pt, Modifiers::none());
    vcx.run_until_parked();
    let cell0_txt = rendered_text_of(&view, vcx, "bench-cell-0");
    let lat_txt = rendered_text_of(&view, vcx, "bench-latency");
    assert!(cell0_txt.contains("Cell 00 · op #"), "unexpected bench-cell-0: {cell0_txt}");
    assert!(lat_txt.ends_with("µs") && lat_txt != "0.0 µs", "unexpected bench-latency: {lat_txt}");
}

#[gpui::test]
fn e2e_forms_typing_preserves_focus_slider_drag_radio_and_zero_history_pollution(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx) = cx.add_window_view(|window, cx| {
        ShowcaseView::new_with_window("/forms", false, window, cx)
    });
    vcx.run_until_parked();

    let (hist_len_before, root_before, name_nid, notes_nid) = view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        (
            s.navigation.entries().len(),
            s.store.root_id(),
            s.store.find_by_attr_id("form-name").unwrap(),
            s.store.find_by_attr_id("form-notes").unwrap(),
        )
    });

    // 1. Focus `#form-name`, select all, delete, type multi-char string with backspace & space!
    let name_pt = node_center(&view, vcx, "form-name");
    vcx.simulate_click(name_pt, Modifiers::none());
    vcx.run_until_parked();

    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("Fyrex");
    vcx.simulate_keystrokes("backspace space");
    vcx.simulate_input("GPUI");
    vcx.run_until_parked();

    view.update_in(vcx, |showcase, window, _cx| {
        let fh = showcase.handles.focus_handles.get(&name_nid).expect("focus handle");
        assert!(fh.is_focused(window), "typing into TextField MUST preserve focus across edits!");
        let s = showcase.controller.session().unwrap();
        assert_eq!(s.store.root_id(), root_before, "typing must NOT wipe FyreNodeStore!");
        assert_eq!(
            s.navigation.entries().len(),
            hist_len_before,
            "typing must NOT pollute back-stack history!"
        );
        let committed = s
            .store
            .get(name_nid)
            .and_then(|n| n.control_state.as_ref())
            .and_then(FyreControlState::as_text)
            .unwrap_or("");
        assert_eq!(committed, "Fyre GPUI");
    });

    // 2. Focus `<TextEditor id="form-notes">`, verify Enter inserts newline & preserves focus!
    let notes_pt = node_center(&view, vcx, "form-notes");
    vcx.simulate_click(notes_pt, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("Line1");
    vcx.simulate_keystrokes("enter");
    vcx.simulate_input("Line2");
    vcx.run_until_parked();

    view.update_in(vcx, |showcase, window, _cx| {
        let fh = showcase.handles.focus_handles.get(&notes_nid).expect("notes focus handle");
        assert!(fh.is_focused(window), "TextEditor must preserve focus after Enter & typing!");
        let s = showcase.controller.session().unwrap();
        assert_eq!(s.navigation.entries().len(), hist_len_before);
        let committed = s
            .store
            .get(notes_nid)
            .and_then(|n| n.control_state.as_ref())
            .and_then(FyreControlState::as_text)
            .unwrap_or("");
        assert_eq!(committed, "Line1\nLine2");
    });

    // 3. Mutually exclusive `<Radio>` group: click High -> Ultra unchecks; clicking High again keeps it checked!
    let high_pt = node_center(&view, vcx, "form-radio-high");
    vcx.simulate_click(high_pt, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "form-radio-status"), "Active quality: high");

    vcx.simulate_click(high_pt, Modifiers::none());
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        let high_id = s.store.find_by_attr_id("form-radio-high").unwrap();
        let ultra_id = s.store.find_by_attr_id("form-radio-ultra").unwrap();
        assert_eq!(s.store.get(high_id).unwrap().control_state, Some(FyreControlState::Checked(true)));
        assert_eq!(s.store.get(ultra_id).unwrap().control_state, Some(FyreControlState::Checked(false)));
    });

    // 4. `<Slider>` click-to-seek + mouse-move drag with `step="0.05"` precision!
    let sl_rect = node_rect(&view, vcx, "form-slider");
    #[allow(clippy::cast_possible_truncation)]
    let pt_25 = point(
        px((sl_rect.x + sl_rect.width * 0.25) as f32),
        px((sl_rect.y + sl_rect.height * 0.5) as f32),
    );
    #[allow(clippy::cast_possible_truncation)]
    let pt_80 = point(
        px((sl_rect.x + sl_rect.width * 0.80) as f32),
        px((sl_rect.y + sl_rect.height * 0.5) as f32),
    );
    vcx.simulate_mouse_down(pt_25, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "form-blur-label"), "Surface Blur (25%)");

    vcx.simulate_mouse_move(pt_80, Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(pt_80, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(rendered_text_of(&view, vcx, "form-blur-label"), "Surface Blur (80%)");

    // 5. `<Picker>` dropdown trigger opens popup menu.
    let picker_pt = node_center(&view, vcx, "form-picker");
    vcx.simulate_click(picker_pt, Modifiers::none());
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let picker_id = showcase.controller.session().unwrap().store.find_by_attr_id("form-picker").unwrap();
        assert_eq!(*showcase.handles.open_picker.lock().unwrap(), Some(picker_id));
    });
}

#[gpui::test]
fn e2e_tabview_scrollview_prompt_dialog_modals_and_live_resize(cx: &mut gpui::TestAppContext) {
    let (view, vcx) = cx.add_window_view(|window, cx| {
        ShowcaseView::new_with_window("/collections", false, window, cx)
    });
    vcx.run_until_parked();

    // 1. `<TabView>` switching to Tab 2 (`UniformList (24 items)`) renders all 24 items!
    let tab2_pt = view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        let tab2_id = s
            .store
            .nodes()
            .values()
            .find(|n| n.tag == "Tab" && n.attr("value") == Some("1"))
            .expect("Tab value=1 must exist")
            .id;
        let rect = s.geometry.layout_box(tab2_id).expect("Tab 2 header must have geometry bounds");
        #[allow(clippy::cast_possible_truncation)]
        point(px((rect.x + rect.width * 0.5) as f32), px((rect.y + rect.height * 0.5) as f32))
    });
    vcx.simulate_click(tab2_pt, Modifiers::none());
    vcx.run_until_parked();

    view.read_with(vcx, |showcase, _cx| {
        assert_eq!(showcase.controller.state.lock().unwrap().active_tab, 1);
        let s = showcase.controller.session().unwrap();
        let ulist = s
            .store
            .nodes()
            .values()
            .find(|n| n.tag == "UniformList")
            .expect("UniformList must be mounted in Tab 2");
        assert_eq!(ulist.child_ids.len(), 24, "Tab 2 UniformList must have all 24 items");
        // Verify UniformList actually painted non-zero bounds now that Tab 2 is active!
        let rect = s
            .geometry
            .layout_box(ulist.id)
            .expect("Active Tab 2 UniformList must populate GeometrySnapshot");
        assert!(rect.width > 0.0 && rect.height > 0.0, "UniformList rect={rect:?}");
    });

    // 2. `<ScrollView>` actually overflows & scrolls on a shorter window!
    vcx.simulate_resize(size(px(960.0), px(460.0)));
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/forms");
        cx.notify();
    });
    vcx.run_until_parked();

    // Verify live window resize propagated into `FyreClientProfile`!
    view.read_with(vcx, |showcase, _cx| {
        let prof = showcase.controller.engine.host().client_profile();
        assert_eq!(prof.width, 960);
        assert_eq!(prof.height, 460);
    });

    let (scroll_nid, sv_center, max_h_before) = view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        let sv = s
            .store
            .nodes()
            .values()
            .find(|n| n.tag == "ScrollView")
            .expect("ScrollView");
        let sh = showcase.handles.scroll_handles.get(&sv.id).expect("ScrollHandle");
        let rect = s.geometry.layout_box(sv.id).expect("ScrollView geometry");
        #[allow(clippy::cast_possible_truncation)]
        let center =
            point(px((rect.x + rect.width * 0.5) as f32), px((rect.y + rect.height * 0.5) as f32));
        (sv.id, center, f32::from(sh.max_offset().height))
    });
    assert!(
        max_h_before > 10.0,
        "ScrollView on /forms at 460px viewport height must have positive max_offset, got {max_h_before}"
    );

    vcx.simulate_event(ScrollWheelEvent {
        position: sv_center,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let sh = showcase.handles.scroll_handles.get(&scroll_nid).expect("ScrollHandle");
        assert!(
            f32::from(sh.offset().y) < -1.0,
            "ScrollView must scroll on mouse wheel, got offset {:?}",
            sh.offset()
        );
    });

    // 3. `/navigation`: editable Prompt dialog accepts typed input & submits via Enter!
    vcx.simulate_resize(size(px(1200.0), px(820.0)));
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/navigation");
        cx.notify();
    });
    vcx.run_until_parked();

    let prompt_btn = node_center(&view, vcx, "dlg-prompt");
    vcx.simulate_click(prompt_btn, Modifiers::none());
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |s, _| s.controller.session().unwrap().active_dialog().is_some()));

    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("metal-pro");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |s, _| s.controller.session().unwrap().active_dialog().is_none()));
    assert!(
        rendered_text_of(&view, vcx, "dlg-status").contains("metal-pro"),
        "Prompt dialog must submit live typed input"
    );

    // 4. Sheet & FullScreenCover preserve underlying page DOM, render actual modal VML, and sync `current_path` on dismiss!
    let sheet_btn = node_center(&view, vcx, "nav-open-sheet");
    vcx.simulate_click(sheet_btn, Modifiers::none());
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        assert!(matches!(s.navigation.active_modal(), Some(ActiveModalPresentation::Sheet { .. })));
        assert!(
            s.modal_background_store.is_some(),
            "Sheet MUST preserve underlying page DOM in modal_background_store"
        );
        let modal_root = s.store.root_id().unwrap();
        let modal_text = s.store.text_content(modal_root);
        assert!(
            modal_text.contains("Navigation Detail Level 1"),
            "Sheet must render actual modal VML content, got '{modal_text}'"
        );
    });
    view.update(vcx, |showcase, cx| {
        assert!(showcase.controller.dismiss_modal());
        cx.notify();
    });
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        assert!(showcase.controller.session().unwrap().navigation.active_modal().is_none());
        assert_eq!(showcase.controller.current_path, "/navigation");
    });

    let cover_btn = node_center(&view, vcx, "nav-open-cover");
    vcx.simulate_click(cover_btn, Modifiers::none());
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let s = showcase.controller.session().unwrap();
        assert!(matches!(
            s.navigation.active_modal(),
            Some(ActiveModalPresentation::FullScreenCover { .. })
        ));
        let modal_root = s.store.root_id().unwrap();
        assert!(s.store.text_content(modal_root).contains("Navigation Detail Level 2"));
    });
    view.update(vcx, |showcase, cx| {
        assert!(showcase.controller.dismiss_modal());
        cx.notify();
    });
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        assert!(showcase.controller.session().unwrap().navigation.active_modal().is_none());
        assert_eq!(showcase.controller.current_path, "/navigation");
    });

    // 5. Handle cache pruning: navigating away drops stale handles from previous route!
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/counter");
        cx.notify();
    });
    vcx.run_until_parked();
    view.read_with(vcx, |showcase, _cx| {
        let live = showcase.controller.session().unwrap().store.nodes();
        assert!(
            showcase.handles.focus_handles.keys().all(|k| live.contains_key(k)),
            "GpuiHandleCache must prune unmounted FocusHandles"
        );
        assert!(
            showcase.handles.text_inputs.is_empty(),
            "GpuiHandleCache must prune unmounted TextInputStates on route change"
        );
    });
}

#[gpui::test]
fn e2e_text_input_cursor_clipboard_and_animations_indicators_incremental(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx) = cx.add_window_view(|window, cx| {
        ShowcaseView::new_with_window("/forms", false, window, cx)
    });
    vcx.run_until_parked();

    // Test Left/Right/Home/End/Delete and Cmd+A/Cmd+C/Cmd+V in `<TextField id="form-name">`.
    let name_pt = node_center(&view, vcx, "form-name");
    vcx.simulate_click(name_pt, Modifiers::none());
    vcx.run_until_parked();

    vcx.simulate_keystrokes("cmd-a backspace");
    vcx.simulate_input("abcd");
    // Move left twice (between b and c), insert X -> "abXcd", press delete -> "abXd", press home, insert ">" -> ">abXd"
    vcx.simulate_keystrokes("left left");
    vcx.simulate_input("X");
    vcx.simulate_keystrokes("delete home");
    vcx.simulate_input(">");
    vcx.run_until_parked();

    let name_nid = view.read_with(vcx, |s, _| {
        s.controller.session().unwrap().store.find_by_attr_id("form-name").unwrap()
    });
    let val_after_nav = view.read_with(vcx, |s, _| {
        s.controller
            .session()
            .unwrap()
            .store
            .get(name_nid)
            .and_then(|n| n.control_state.as_ref())
            .and_then(FyreControlState::as_text)
            .unwrap_or("")
            .to_owned()
    });
    assert_eq!(val_after_nav, ">abXd");

    // Copy all via Cmd+A -> Cmd+C -> End -> Cmd+V -> ">abXd>abXd"
    vcx.simulate_keystrokes("cmd-a cmd-c end cmd-v");
    vcx.run_until_parked();
    let val_after_paste = view.read_with(vcx, |s, _| {
        s.controller
            .session()
            .unwrap()
            .store
            .get(name_nid)
            .and_then(|n| n.control_state.as_ref())
            .and_then(FyreControlState::as_text)
            .unwrap_or("")
            .to_owned()
    });
    assert_eq!(val_after_paste, ">abXd>abXd");

    // Test `/animations` toggle updates `#anim-target-label` & reduced-motion toggle updates `#anim-rm-label`.
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/animations");
        cx.notify();
    });
    vcx.run_until_parked();

    let anim_btn = node_center(&view, vcx, "btn-anim-toggle");
    vcx.simulate_click(anim_btn, Modifiers::none());
    vcx.run_until_parked();
    assert!(rendered_text_of(&view, vcx, "anim-target-label").contains("Expanded"));

    let rm_btn = node_center(&view, vcx, "btn-toggle-reduced-motion");
    vcx.simulate_click(rm_btn, Modifiers::none());
    vcx.run_until_parked();
    assert!(rendered_text_of(&view, vcx, "anim-rm-label").contains("Reduced Motion ACTIVE"));

    // Test `/indicators` +10% button updates `#indicator-heading` incrementally.
    view.update(vcx, |showcase, cx| {
        showcase.controller.navigate("/indicators");
        cx.notify();
    });
    vcx.run_until_parked();
    let step_btn = node_center(&view, vcx, "btn-progress-step");
    vcx.simulate_click(step_btn, Modifiers::none());
    vcx.run_until_parked();
    assert!(rendered_text_of(&view, vcx, "indicator-heading").contains("82%"));
}
