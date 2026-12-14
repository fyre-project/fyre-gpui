//! Layer-4 Conformance Test Suite for `fyre-showcase-kit` (`SPEC.md` §12.2–§12.4).
//!
//! Verifies all 16 canonical showcase routes (including headless GPUI `TestAppContext` rendering
//! across every route), dynamic `/desktop-native` RFC 9110 `Accept` negotiation, `/vss` cascade,
//! `/counter` incremental `RenderOp` diffing, `/benchmark` 200-op burst, `/navigation` modals &
//! FIFO dialogs, `/lifecycle` overlays, `/resiliency` fault isolation, and 3-tab Source Inspector
//! + `fyre.clipboard` Copy.

use fyre_bridge::{
    FyreColorScheme, FyreDialogResponse, FyreGpuBackend, FyreHost, FyreInputEvent, diag_codes,
};
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, ShowcaseView, highlight_source_line,
    showcase_asset_source,
};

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
}

#[test]
fn counter_incremental_diff_desktop_native_accept_and_source_inspector_copy() {
    let mut ctrl = ShowcaseController::new("/counter", true);

    // 1. Counter incremental `RenderOp::SetText` diffing without re-navigation.
    let inc_id = ctrl
        .session()
        .unwrap()
        .store
        .nodes()
        .values()
        .find(|n| n.attr("id") == Some("btn-inc"))
        .unwrap()
        .id;
    ctrl.handle_input(FyreInputEvent::Activate { node_id: inc_id });
    ctrl.handle_input(FyreInputEvent::Activate { node_id: inc_id });
    assert_eq!(ctrl.state.lock().unwrap().counter, 2);

    // 2. `/desktop-native` live RFC 9110 Accept negotiation across Metal / Vulkan / DX12 & Dark/Light!
    ctrl.navigate("/desktop-native");
    assert_eq!(ctrl.engine.host().client_profile().gpu, FyreGpuBackend::Metal);
    ctrl.apply_desktop_preset("vulkan");
    assert_eq!(ctrl.engine.host().client_profile().gpu, FyreGpuBackend::Vulkan);
    assert!(ctrl.current_vml_source().contains("gpu=vulkan"));
    ctrl.apply_desktop_preset("dx12");
    assert_eq!(ctrl.engine.host().client_profile().gpu, FyreGpuBackend::Dx12);
    assert!(ctrl.current_vml_source().contains("gpu=dx12"));
    ctrl.toggle_color_scheme();
    assert_eq!(ctrl.engine.host().client_profile().color_scheme, FyreColorScheme::Light);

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

    // Queue FIFO dialog and answer it.
    let dlg_btn = ctrl
        .session()
        .unwrap()
        .store
        .nodes()
        .values()
        .find(|n| n.attr("id") == Some("dlg-prompt"))
        .unwrap()
        .id;
    ctrl.handle_input(FyreInputEvent::Activate { node_id: dlg_btn });
    let active_dlg = ctrl.session().unwrap().active_dialog().expect("prompt dialog queued").id;
    ctrl.respond_dialog(active_dlg, FyreDialogResponse::Accepted(Some("gpui-ok".to_owned())));
    assert!(ctrl.session().unwrap().active_dialog().is_none());

    // Lifecycle disconnect overlay & back dismissal.
    ctrl.navigate("/lifecycle");
    let disc_btn = ctrl
        .session()
        .unwrap()
        .store
        .nodes()
        .values()
        .find(|n| n.attr("id") == Some("lc-disconnect"))
        .unwrap()
        .id;
    ctrl.handle_input(FyreInputEvent::Activate { node_id: disc_btn });
    assert!(ctrl.session().unwrap().active_lifecycle.is_some());
    assert!(ctrl.engine.trigger_lifecycle_action(ctrl.tab_id, "back"));
    assert!(ctrl.session().unwrap().active_lifecycle.is_none());

    // 200-op benchmark diff burst.
    ctrl.navigate("/benchmark");
    let (us, ops) = ctrl.run_benchmark_burst();
    assert_eq!(ops, 200);
    assert!(us > 0.0);
}

#[gpui::test]
fn headless_gpui_showcase_renders_all_16_routes_and_resiliency_fault_isolation(
    cx: &mut gpui::TestAppContext,
) {
    let (view, vcx) = cx.add_window_view(|_window, _cx| ShowcaseView::new("/counter", true));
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
                // `/resiliency` must isolate `<ExplodingDemo>` (`FYRE-VIEW-001`) + tag/mod faults!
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
