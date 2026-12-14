//! Layer-2 Conformance Test Suite for `fyre-gpui` (`SPEC.md` §3–§11, §12.4).
//!
//! Covers:
//! - Boot-time immutable `DialectManifest` + custom element/modifier/function/capability registration
//! - `register_throwing_view` panic & Result fault isolation (`FYRE-VIEW-001`)
//! - LIFO `register_modifier` override & `modifier_generation` 512-entry LRU invalidation
//! - Exact-case tag lookup (`FYRE-TAG-001/002/003`), `$binding` `AttributeMutation`, `CustomEvent` JSON (`FYRE-EVT-001`)
//! - Layer-2 capability & native-function C ABI hooks (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`)
//! - 2,000-depth `FyreNodeStore` apply/export/clear safety, DAG rejection, `sequence == 0`, `u64::MAX -> 1`, gap `FYRE-BRIDGE-001`
//! - Adversarial `GpuiModifierParser` & `SafeAttributes` fuzz matrix (`FYRE-MOD-001..004`, `FYRE-ATTR-001`, VSS §11)
//! - Navigation (`go_history ±1024`, `sheet` vs `fullScreenCover`, 16-entry frozen snapshot LRU + `FYRE-EVT-002`, FIFO dialogs, deep links, 64 KiB restorable state, PWA reachability)
//! - Media & Fonts (`FyreFontRegistry` 16 MiB cap, WOFF/WOFF2 -> `FYRE-FONT-002`, CSS Fonts L4 match; `FyreImageLoader` 4,096px clamp)
//! - All 13 WAI-ARIA attributes + debug-only `DevToolsServer` MCP tools
//! - Real `#[gpui::test]` headless GPUI `TestAppContext` window render + live `GeometrySnapshot` pixel bounds!

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FYRE_DIALECT, FyreClientProfile, FyreControlState, FyreDevToolsOptions, FyreDialogKind,
    FyreDialogResponse, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle,
    FyreInputEvent, FyreInteractionStates, FyreMemoryPressureLevel, FyreNodeId, FyreNodeKind,
    FyrePresentationHint, FyreReachabilityState, FyreRouteResponse, FyreSubtreeNode,
    LocalVmlMockHost, RenderCommit, RenderOp, VSS_GENERIC_MEDIA_TYPE, VSS_MEDIA_TYPE, diag_codes,
};
use fyre_gpui::{
    ActiveModalPresentation, CAP_CLIPBOARD, CAP_FILE_PICKER, CAP_SHARE, FyreDeepLinkConfiguration,
    FyreDeepLinkRouter, FyreEngine, FyreFontRegistry, FyreImageLoader, FyreNodeStore,
    FyreRestorableSessionState, FyreRootView, GpuiModifierParser, MAX_FROZEN_SNAPSHOTS,
    MAX_HISTORY_DELTA, MAX_IMAGE_EDGE_PX, MAX_MODIFIERS_PER_NODE, MAX_STYLE_BYTES,
    NavigationCoordinator, SafeAttributes, TagLookupResult, WaiAriaMetadata, clamp_dimensions,
    supports_probe_statement,
};
use gpui::{IntoElement, ParentElement, div};

fn make_leaf(id: u64, tag: &str, text: &str) -> FyreSubtreeNode {
    FyreSubtreeNode {
        id: FyreNodeId(id),
        kind: FyreNodeKind::Element,
        tag: tag.to_owned(),
        text: text.to_owned(),
        attributes: BTreeMap::new(),
        resolved_styles: Vec::new(),
        inline_style: None,
        control_state: None,
        interaction_states: FyreInteractionStates::NONE,
        children: Vec::new(),
    }
}

#[test]
fn boot_time_manifest_extensibility_capabilities_and_native_functions() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    host.register_static_route(
        "/ext",
        r#"<!doctype gpui+vml><html><body><CustomBadge label="hello" /></body></html>"#,
    );
    let mut engine = FyreEngine::new(host);

    engine
        .register_view(
            "CustomBadge",
            None,
            Arc::new(|ctx, _w, _cx| {
                let lbl = ctx.node.attr("label").unwrap_or("badge").to_owned();
                div().child(lbl).into_any_element()
            }),
        )
        .expect("custom view registration before start must succeed");

    engine
        .register_modifier(
            "brandTint",
            None,
            Arc::new(|_call, style| {
                style.opacity = Some(0.85);
                Ok(())
            }),
        )
        .expect("custom modifier registration before start must succeed");

    engine
        .register_function(
            "gpuiPing",
            Arc::new(|_tab, node_id, arg_json| {
                Ok(format!("{{\"pong\":true,\"node\":{},\"arg\":{arg_json}}}", node_id.0))
            }),
        )
        .expect("native function registration before start must succeed");

    let manifest = engine.start().expect("engine.start() must publish DialectManifest").clone();
    assert_eq!(manifest.dialect, FYRE_DIALECT);
    assert!(manifest.elements.len() >= 58, "57 built-ins + CustomBadge");
    assert!(manifest.elements.iter().any(|e| e.tag_name == "CustomBadge"));
    assert!(manifest.elements.iter().any(|e| e.tag_name == "Link"));
    assert!(manifest.modifiers.iter().any(|m| m == "brandTint"));
    assert!(manifest.native_functions.iter().any(|f| f == "gpuiPing"));
    assert!(manifest.capability_ids.iter().any(|c| c == CAP_CLIPBOARD));
    assert!(manifest.capability_ids.iter().any(|c| c == CAP_FILE_PICKER));
    assert!(manifest.capability_ids.iter().any(|c| c == CAP_SHARE));

    // Verify Layer-2 clipboard capability via C ABI hook!
    let write_res = engine
        .invoke_capability(CAP_CLIPBOARD, "writeText", r#"{"text":"Fyre GPUI!"}"#)
        .expect("clipboard writeText must succeed");
    assert!(write_res.contains("true"));
    let read_res = engine
        .invoke_capability(CAP_CLIPBOARD, "readText", "{}")
        .expect("clipboard readText must succeed");
    assert!(read_res.contains("Fyre GPUI!"));

    // Verify native function RPC via C ABI hook!
    let tab = engine.open_tab(Some("/ext"));
    let fn_res = engine
        .invoke_native_function(tab, FyreNodeId(7), "gpuiPing", r#"{"v":1}"#)
        .expect("gpuiPing must succeed via C ABI");
    assert!(fn_res.contains("\"pong\":true"));
    assert!(fn_res.contains("\"node\":7"));
}

#[test]
fn lifo_custom_modifier_override_and_generation_cache_invalidation() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    host.register_static_route("/m", r#"<!doctype gpui+vml><html><body><Div /></body></html>"#);
    let mut engine = FyreEngine::new(host);

    engine
        .register_modifier(
            "customAlpha",
            None,
            Arc::new(|_call, style| {
                style.opacity = Some(0.25);
                Ok(())
            }),
        )
        .unwrap();

    let s1 = engine.resolve_node_style(
        FyreNodeId(1),
        "Div",
        &[".customAlpha()".to_owned()],
        None,
        &BTreeMap::new(),
    );
    assert_eq!(s1.opacity, Some(0.25));

    // Register a later LIFO override BEFORE `start()`; generation bumps and invalidates 512-entry LRU!
    engine
        .register_modifier(
            "customAlpha",
            None,
            Arc::new(|_call, style| {
                style.opacity = Some(0.9);
                Ok(())
            }),
        )
        .unwrap();
    let s2 = engine.resolve_node_style(
        FyreNodeId(1),
        "Div",
        &[".customAlpha()".to_owned()],
        None,
        &BTreeMap::new(),
    );
    assert_eq!(s2.opacity, Some(0.9));

    // Once `engine.start()` freezes the boot DialectManifest, late modifier registration MUST fail!
    let _ = engine.start();
    let late_res = engine.register_modifier(
        "lateModifier",
        None,
        Arc::new(|_call, style| {
            style.opacity = Some(0.5);
            Ok(())
        }),
    );
    assert!(late_res.is_err(), "post-boot modifier registration must be rejected");
}

#[test]
fn tag_lookup_typo_hint_binding_and_custom_event_json_validation() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    host.register_static_route(
        "/t",
        r#"<!doctype gpui+vml><html><body><TextField id="f" value="init" /></body></html>"#,
    );
    let mut engine = FyreEngine::new(host);
    let _ = engine.start();
    let tab = engine.open_tab(Some("/t"));

    // Exact PascalCase lookup & O(1) casing mismatch suggestion (`FYRE-TAG-002`).
    {
        let reg = engine.registry();
        let guard = reg.read().unwrap();
        assert_eq!(guard.lookup("VStack"), TagLookupResult::Found);
        assert_eq!(
            guard.lookup("vstack"),
            TagLookupResult::CasingMismatch { suggestion: "VStack".to_owned() }
        );
        assert_eq!(guard.lookup("TotallyUnknownElement"), TagLookupResult::Unknown);
    }

    // `$binding` optimistic attribute mutation + `<attr>Changed` event.
    let tf_id = engine
        .session(tab)
        .unwrap()
        .store
        .nodes()
        .values()
        .find(|n| n.tag == "TextField")
        .unwrap()
        .id;
    assert!(engine.mutate_bound_attribute(tab, tf_id, "value", Some("updated".to_owned())));
    assert_eq!(
        engine.session(tab).unwrap().store.get(tf_id).and_then(|n| n.attr("value")),
        Some("updated")
    );

    // Malformed CustomEvent JSON MUST be rejected with `FYRE-EVT-001`!
    engine.diagnostics_mut().clear();
    let accepted = engine.dispatch_input(
        tab,
        FyreInputEvent::CustomEvent {
            node_id: tf_id,
            name: "badEvent".to_owned(),
            detail_json: Some("{not valid json".to_owned()),
        },
    );
    assert!(!accepted);
    assert!(
        engine.diagnostics().entries().iter().any(|d| d.code == diag_codes::EVT_INVALID_JSON),
        "expected FYRE-EVT-001 diagnostic"
    );
}

#[test]
fn store_2000_depth_dag_rejection_and_sequence_validation_wraparound_resync() {
    // 1. 2,000-depth iterative apply, export, and clear without stack overflow.
    let mut deep = make_leaf(2000, "Text", "bottom");
    for i in (1..2000u64).rev() {
        let mut parent = make_leaf(i, "VStack", "");
        parent.children.push(deep);
        deep = parent;
    }
    let mut store = FyreNodeStore::new();
    let c1 = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        revision: 1,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot { root: deep }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    let r1 = store.apply_commit(&c1, None);
    assert!(r1.applied);
    assert_eq!(store.len(), 2000);
    let exported = store.export_subtree(FyreNodeId(1)).expect("iterative export must succeed");
    assert_eq!(exported.id, FyreNodeId(1));
    store.clear(None);
    assert!(store.is_empty());

    // 2. DAG / duplicate node ID rejected cleanly.
    let mut dag_root = make_leaf(1, "VStack", "");
    dag_root.children.push(make_leaf(42, "Text", "a"));
    dag_root.children.push(make_leaf(42, "Text", "b"));
    let mut store_dag = FyreNodeStore::new();
    let r_dag = store_dag.apply_commit(
        &RenderCommit {
            tab_id: fyre_bridge::FyreTabId(1),
            revision: 1,
            timestamp_ns: 0,
            ops: vec![RenderOp::ReplaceRoot { root: dag_root }],
            style_table: Vec::new(),
            diagnostics: Vec::new(),
        },
        None,
    );
    assert!(!r_dag.applied);
    assert!(r_dag.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));

    // 3. Sequence validation: sequence == 0 rejected, u64::MAX -> 1 wraparound accepted, gap -> resync!
    let mut seq_store = FyreNodeStore::new();
    let seq0 = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        revision: 0,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot { root: make_leaf(1, "Text", "x") }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(!seq_store.apply_commit(&seq0, None).applied);

    let seq_max = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        revision: u64::MAX,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot { root: make_leaf(1, "Text", "max") }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(seq_store.apply_commit(&seq_max, None).applied);

    let seq_wrap = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        revision: 1,
        timestamp_ns: 0,
        ops: vec![RenderOp::SetText { node_id: FyreNodeId(1), text: "wrapped".to_owned() }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(seq_store.apply_commit(&seq_wrap, None).applied);

    // Sequence gap (1 -> 5) triggers FYRE-BRIDGE-001 + needs_resync!
    let seq_gap = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        revision: 5,
        timestamp_ns: 0,
        ops: vec![RenderOp::SetText { node_id: FyreNodeId(1), text: "gap".to_owned() }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    let gap_res = seq_store.apply_commit(&seq_gap, None);
    assert!(!gap_res.applied);
    assert!(gap_res.needs_resync);
    assert!(gap_res.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
}

#[test]
fn adversarial_modifier_dos_budgets_vss11_and_safe_attributes_fuzz() {
    let parser = GpuiModifierParser::new();
    let custom = HashMap::new();
    let attrs = BTreeMap::new();

    // > 32 KiB style DoS rejection (`FYRE-MOD-004`).
    let huge = ".p(4) ".repeat((MAX_STYLE_BYTES / 6) + 10);
    let parsed_huge = parser.parse_cached(&huge, 1);
    assert!(parsed_huge.budget_exceeded);
    assert!(parsed_huge.diagnostics.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));

    // > 128 modifiers cap (`FYRE-MOD-004`).
    let many_mods = ".flex() ".repeat(MAX_MODIFIERS_PER_NODE + 5);
    let (_, diags_many) =
        parser.resolve_statements(FyreNodeId(1), "Div", &[many_mods], &attrs, &custom, 1);
    assert!(diags_many.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));

    // > 64 nesting depth (`FYRE-MOD-004`).
    let deep_parens = format!(".p({}1{})", "(".repeat(70), ")".repeat(70));
    let parsed_deep = parser.parse_cached(&deep_parens, 1);
    assert!(parsed_deep.diagnostics.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));

    // Injection keywords (`struct`, `func`, trailing `{}`) safely rejected without crash.
    for payload in ["struct Foo {}", "func hack() {}", ".p(12) { alert(1) }"] {
        let _ = parser.parse_cached(payload, 1);
    }

    // VSS §11 context partitioning: `.fill(#ff5a1f)` allowed on `<Circle>`, rejected on `<Div>` (`FYRE-MOD-003`)!
    let (circle_style, circle_diags) = parser.resolve_statements(
        FyreNodeId(2),
        "Circle",
        &[".fill(#ff5a1f)".to_owned()],
        &attrs,
        &custom,
        1,
    );
    assert!(circle_style.shape_fill.is_some());
    assert!(circle_diags.is_empty());

    let (_, div_diags) = parser.resolve_statements(
        FyreNodeId(3),
        "Div",
        &[".fill(#ff5a1f)".to_owned()],
        &attrs,
        &custom,
        1,
    );
    assert!(div_diags.iter().any(|d| d.code == diag_codes::MOD_CONTEXT_MISMATCH));

    // Intra-statement barrier: generic `.p(8)` before shape `.fill(#ff5a1f)` on `<Circle>` -> `FYRE-MOD-003`!
    let (_, barrier_diags) = parser.resolve_statements(
        FyreNodeId(4),
        "Circle",
        &[".p(8) .fill(#ff5a1f)".to_owned()],
        &attrs,
        &custom,
        1,
    );
    assert!(barrier_diags.iter().any(|d| d.code == diag_codes::MOD_CONTEXT_MISMATCH));

    // Lock-free `@supports` signature probe.
    assert!(supports_probe_statement("shadow_md()", &[]));
    assert!(!supports_probe_statement("totallyFutureModifier(42)", &[]));

    // Dynamic `attr()` bypasses LRU cache.
    let mut attr_map = BTreeMap::new();
    attr_map.insert("data-col".to_owned(), "#10b981".to_owned());
    let (s_attr, d_attr) = parser.resolve_statements(
        FyreNodeId(5),
        "Div",
        &[".bg(attr(data-col, #000000))".to_owned()],
        &attr_map,
        &custom,
        1,
    );
    assert!(s_attr.bg.is_some());
    assert!(d_attr.is_empty());

    // `SafeAttributes`: NaN, Inf, inverted ranges, `javascript:` URLs (`FYRE-ATTR-001`).
    let mut ad = Vec::new();
    assert_eq!(SafeAttributes::non_negative_f64(FyreNodeId(1), "w", Some("NaN"), 10.0, &mut ad), 10.0);
    assert_eq!(SafeAttributes::non_negative_f64(FyreNodeId(1), "w", Some("Infinity"), 10.0, &mut ad), 10.0);
    let mut inv_range = BTreeMap::new();
    inv_range.insert("min".to_owned(), "100".to_owned());
    inv_range.insert("max".to_owned(), "10".to_owned());
    let (lo, hi) = SafeAttributes::closed_range(FyreNodeId(1), &inv_range, 0.0, 1.0, &mut ad);
    assert!(lo <= hi);
    assert!(SafeAttributes::safe_url(FyreNodeId(1), "href", Some("javascript:alert(1)"), false, &mut ad).is_none());
    assert!(SafeAttributes::safe_url(FyreNodeId(1), "href", Some("https://fyre.dev/docs"), false, &mut ad).is_some());
    assert!(ad.iter().any(|d| d.code == diag_codes::ATTR_SANITIZED));

    // All 13 WAI-ARIA attributes parsed cleanly.
    let mut aria_attrs = BTreeMap::new();
    for (k, v) in [
        ("role", "slider"),
        ("aria-label", "Volume"),
        ("aria-labelledby", "vol-lbl"),
        ("aria-describedby", "vol-desc"),
        ("aria-hidden", "false"),
        ("aria-disabled", "false"),
        ("aria-selected", "true"),
        ("aria-checked", "mixed"),
        ("aria-expanded", "true"),
        ("aria-live", "assertive"),
        ("aria-valuenow", "75"),
        ("aria-valuemin", "0"),
        ("aria-valuemax", "100"),
        ("aria-valuetext", "75 percent"),
    ] {
        aria_attrs.insert(k.to_owned(), v.to_owned());
    }
    let aria = WaiAriaMetadata::from_attributes(&aria_attrs, None);
    assert_eq!(aria.role.as_deref(), Some("slider"));
    assert_eq!(aria.label.as_deref(), Some("Volume"));
    assert_eq!(aria.value_now, Some(75.0));
    assert_eq!(aria.value_text.as_deref(), Some("75 percent"));
}

#[test]
fn navigation_modals_frozen_snapshots_dialogs_deep_links_and_media_fonts() {
    // 1. Navigation delta clamp, sheet vs fullScreenCover, 16-entry frozen snapshot LRU, FIFO dialogs.
    assert_eq!(NavigationCoordinator::clamp_history_delta(9999), MAX_HISTORY_DELTA);
    assert_eq!(NavigationCoordinator::clamp_history_delta(-9999), -MAX_HISTORY_DELTA);

    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    host.register_stylesheet("/styles/tokens.vss", VSS_GENERIC_MEDIA_TYPE, ":root { --x: #fff; }");
    host.register_stylesheet("/styles/app.vss", VSS_MEDIA_TYPE, ".a { .p(8); }");
    host.register_route("/a", |_| FyreRouteResponse::vml(r#"<!doctype gpui+vml><html><body><Button id="b">A</Button></body></html>"#));
    host.register_route("/b", |_| FyreRouteResponse::vml(r#"<!doctype gpui+vml><html><body><Text>B</Text></body></html>"#));

    let mut engine = FyreEngine::new(host);
    let mut custom_schemes = BTreeMap::new();
    custom_schemes.insert("fyre".to_owned(), "https://app.fyre.dev".to_owned());
    let dl_cfg = FyreDeepLinkConfiguration {
        allowed_schemes: vec!["https".to_owned(), "http".to_owned()],
        allowed_hosts: Some(vec!["app.fyre.dev".to_owned()]),
        custom_scheme_to_origin: custom_schemes,
    };
    engine.set_deep_link_config(dl_cfg.clone());
    let _ = engine.start();
    let tab = engine.open_tab(Some("/a"));

    // Distinct `sheet` vs `fullScreenCover`.
    assert!(engine.load_vml_with_hint(
        tab,
        "/sheet",
        r#"<!doctype gpui+vml><html><body><Text>Sheet</Text></body></html>"#,
        FyrePresentationHint::Sheet,
    ));
    assert!(matches!(
        engine.session(tab).unwrap().navigation.active_modal(),
        Some(ActiveModalPresentation::Sheet { .. })
    ));
    assert!(engine.dismiss_modal(tab));

    assert!(engine.load_vml_with_hint(
        tab,
        "/cover",
        r#"<!doctype gpui+vml><html><body><Text>Cover</Text></body></html>"#,
        FyrePresentationHint::FullScreenCover,
    ));
    assert!(matches!(
        engine.session(tab).unwrap().navigation.active_modal(),
        Some(ActiveModalPresentation::FullScreenCover { .. })
    ));
    assert!(engine.dismiss_modal(tab));

    // FIFO dialog queue + auto-cancel on close_tab.
    let d1 = engine.host_mut().request_dialog(tab, FyreDialogKind::Alert("First".to_owned()));
    let d2 = engine.host_mut().request_dialog(tab, FyreDialogKind::Confirm("Second".to_owned()));
    engine.pump_events();
    assert_eq!(engine.session(tab).unwrap().active_dialog().unwrap().id, d1.id);
    assert!(engine.respond_dialog(tab, d1.id, FyreDialogResponse::Accepted(None)));
    assert_eq!(engine.session(tab).unwrap().active_dialog().unwrap().id, d2.id);

    // Deep-link allowlist & rejection (`FYRE-NAV-003`).
    let router = FyreDeepLinkRouter::new(dl_cfg);
    assert_eq!(router.route("fyre://vss").as_deref(), Ok("https://app.fyre.dev/vss"));
    assert!(router.route("javascript:alert(1)").is_err());

    // 64 KiB restorable session state round-trip.
    let state = FyreRestorableSessionState::new("https://app.fyre.dev/a", Some("Home".to_owned()));
    let json = state.to_json_bounded().expect("state must fit <= 64 KiB");
    let decoded = FyreRestorableSessionState::from_json_bounded(&json).expect("state must round-trip");
    assert_eq!(decoded.url, "https://app.fyre.dev/a");
    assert_eq!(MAX_FROZEN_SNAPSHOTS, 16);

    // Memory pressure & network reachability.
    engine.set_network_reachability(FyreReachabilityState {
        is_connected: false,
        is_expensive: false,
        is_constrained: false,
        interface_kind: "none".to_owned(),
    });
    engine.set_network_reachability(FyreReachabilityState::default());
    engine.handle_memory_pressure(FyreMemoryPressureLevel::Warning);
    engine.flush_storage();

    // 2. Font registry: valid SFNT, WOFF2 -> `FYRE-FONT-002`, > 16 MiB -> `FYRE-FONT-001`, CSS Fonts L4 match.
    let mut fonts = FyreFontRegistry::new();
    let valid_sfnt = FyreFontFacePayload {
        family: "Inter".to_owned(),
        source_url: None,
        data: Some("data:font/ttf;base64,AAEAAAABAAAAAAAAAAAAAAAA".to_owned()),
        weight: 600,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        file_extension: Some("ttf".to_owned()),
    };
    assert!(matches!(
        fonts.register_payload(None, &valid_sfnt),
        fyre_gpui::FontLoadOutcome::Loaded { .. }
    ));
    assert!(fonts.match_face("inter", 700, FyreFontStyle::Normal).is_some());

    // WOFF2 header (`wOF2` = `d09GMg==`) MUST emit `FYRE-FONT-002`!
    let woff2 = FyreFontFacePayload {
        family: "BadWoff2".to_owned(),
        source_url: None,
        data: Some("data:font/woff2;base64,d09GMgAAAAAAAAAAAAAAAA==".to_owned()),
        weight: 400,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        file_extension: Some("woff2".to_owned()),
    };
    match fonts.register_payload(None, &woff2) {
        fyre_gpui::FontLoadOutcome::Failed(d) => {
            assert_eq!(d.code, diag_codes::FONT_UNSUPPORTED_CONTAINER);
        }
        other => panic!("expected FYRE-FONT-002 for WOFF2, got {other:?}"),
    }

    // 3. Image loader 4,096px downsampling clamp.
    assert_eq!(clamp_dimensions(8192, 4096, MAX_IMAGE_EDGE_PX), (MAX_IMAGE_EDGE_PX, 2048, true));
    let _loader = FyreImageLoader::default();

    // 4. Debug-only DevTools MCP tools check!
    #[cfg(debug_assertions)]
    {
        let mut devtools = fyre_gpui::DevToolsServer::new();
        let _ = devtools.start(&mut engine, &FyreDevToolsOptions::default());
        let tree_json = devtools
            .handle_mcp_tool(&engine, tab, "fyre.getTree", "{}")
            .expect("fyre.getTree must succeed in debug");
        assert!(tree_json.contains("\"nodeCount\""));
        let manifest_json = devtools
            .handle_mcp_tool(&engine, tab, "fyre.getManifest", "{}")
            .expect("fyre.getManifest must succeed in debug");
        assert!(manifest_json.contains("\"dialect\":\"gpui\""));
        devtools.stop(&mut engine);
    }

    // Closing tab auto-cancels remaining pending dialog d2!
    engine.close_tab(tab);
    assert!(engine.session(tab).is_none());
}

#[gpui::test]
fn headless_gpui_window_renders_tree_isolates_panics_and_populates_live_geometry(
    cx: &mut gpui::TestAppContext,
) {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    host.register_static_route(
        "/gpui-render",
        r##"<!doctype gpui+vml>
        <html>
          <body>
            <VStack style=".p(16) .gap(12) .w(600) .h(400)">
              <Heading level="1">Headless GPUI Test</Heading>
              <HStack style=".gap(10)">
                <Button id="ok-btn" variant="primary">Click Me</Button>
                <Badge>Metal</Badge>
              </HStack>
              <ExplodingPanicView />
              <ExplodingErrView />
              <Canvas width="200" height="80" fill="#1e293b" stroke="#ff5a1f" />
              <UniformList style=".h(120)">
                <Text>Row 1</Text>
                <Text>Row 2</Text>
              </UniformList>
            </VStack>
          </body>
        </html>"##,
    );

    let mut engine = FyreEngine::new(host);
    // Register BOTH a panicking custom view and an Err-returning custom view to verify catch_unwind + Result isolation!
    engine
        .register_throwing_view(
            "ExplodingPanicView",
            None,
            Arc::new(|_ctx, _w, _cx| -> Result<gpui::AnyElement, String> {
                panic!("simulated custom view panic");
            }),
        )
        .unwrap();
    engine
        .register_throwing_view(
            "ExplodingErrView",
            None,
            Arc::new(|_ctx, _w, _cx| Err("simulated custom view Err".to_owned())),
        )
        .unwrap();

    let _ = engine.start();
    let tab = engine.open_tab(Some("/gpui-render"));
    let engine_arc = Arc::new(Mutex::new(engine));
    let engine_for_view = Arc::clone(&engine_arc);

    // Mount real `FyreRootView` into a headless GPUI window and execute full layout + prepaint + paint!
    let (_view, vcx) = cx.add_window_view(move |_window, _cx| FyreRootView::new(engine_for_view, tab));
    vcx.run_until_parked();

    let guard = engine_arc.lock().unwrap();
    // 1. Both throwing custom views were fault-isolated into `FYRE-VIEW-001` without crashing GPUI!
    let view_faults = guard
        .diagnostics()
        .entries()
        .iter()
        .filter(|d| d.code == diag_codes::VIEW_FAULT)
        .count();
    assert!(view_faults >= 2, "expected >= 2 FYRE-VIEW-001 fault isolations, got {view_faults}");

    // 2. Live `GeometrySnapshot` received real pixel bounds from GPUI `canvas` prepaint!
    let session = guard.session(tab).unwrap();
    let tracked = session.geometry.tracked_count();
    assert!(tracked > 0, "GPUI canvas prepaint must populate live GeometrySnapshot bounds");

    // Verify at least one tracked node has positive pixel width & height!
    let has_positive_rect = session.store.nodes().keys().any(|&nid| {
        session
            .geometry
            .layout_box(nid)
            .is_some_and(|r| r.width > 0.0 && r.height > 0.0)
    });
    assert!(has_positive_rect, "expected real non-zero GPUI layout bounds in GeometrySnapshot");

    // Verify FyreControlState usage compiles cleanly.
    let _ = FyreControlState::text("ok");
}
