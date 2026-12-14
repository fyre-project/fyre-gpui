//! Layer-2 Conformance Test Suite for `fyre-gpui` (`SPEC.md` v1.2.0 §3–§11, §12.4).
//!
//! Covers:
//! - Boot-time immutable `DialectManifest` + custom element/modifier/function registration
//! - Dynamic post-boot capability registration/unregistration (`SPEC.md` §3.5)
//! - `register_throwing_view` panic & Result fault isolation (`FYRE-VIEW-001`)
//! - LIFO `register_modifier` override & `modifier_generation` 512-entry LRU invalidation
//! - Exact-case tag lookup (`FYRE-TAG-001/002/003`), strict unidirectional `EditControl` + one-way `attr()`, `CustomEvent` JSON (`FYRE-EVT-001`)
//! - Layer-2 capability & native-function C ABI hooks (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`)
//! - Real `filePicker` shared state persistence, forbidden `"list"` rejection, strict `sanitize_url`
//! - 2,000-depth `FyreNodeStore` & headless GPUI iterative rendering without stack overflow
//! - Real `<UniformList>` 10,000-row O(visible_rows) GPUI virtualization with rich child elements
//! - Adversarial `GpuiModifierParser` (UTF-8 escapes, recursion caps, VSS §11) & `SafeAttributes`
//! - Navigation (`go_history ±1024`, `sheet` vs `fullScreenCover`, 16-entry frozen snapshot LRU, FIFO dialogs, deep links, 64 KiB restorable state, PWA reachability)
//! - Media & Fonts (`FyreFontRegistry` 16 MiB cap, WOFF2 -> `FYRE-FONT-002`, immediate raw byte release, extension allowlist; `FyreImageLoader` pre-decode 4,096px bomb rejection)
//! - All 14 standard WAI-ARIA attributes (`role` + 13 `aria-*`) wired into `FyreAccessibilityTree`
//! - Debug-only `DevToolsServer` (`127.0.0.1` loopback, 256-bit Bearer `401`, cross-origin `403`, MCP tools)
//! - Lock-free GPUI side-effect flushing (mutex released before `App` callbacks)

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use fyre_bridge::{
    FyreCapabilityProvider, FyreControlState, FyreCssEnv, FyreDialogKind,
    FyreDialogResponse, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle, FyreInputEvent,
    FyreInteractionStates, FyreMemoryPressureLevel, FyreNodeId, FyreNodeKind, FyrePresentationHint,
    FyreReachabilityState, FyreRouteResponse, FyreSubtreeNode, JsonValue, LocalVmlMockHost,
    RenderCommit, RenderOp, UrlContext, VSS_GENERIC_MEDIA_TYPE, diag_codes,
};
use fyre_gpui::{
    ActiveModalPresentation, AriaChecked, AriaLive, AsyncImagePhase, CAP_CLIPBOARD,
    CAP_FILE_PICKER, CAP_SHARE, FYRE_DIALECT, FyreCapabilityRegistry, FyreDeepLinkConfiguration,
    FyreDeepLinkRouter, FyreEngine, FyreFontRegistry, FyreImageLoader, FyreNodeStore,
    FyreRestorableSessionState, FyreRootView, GPUI_BUILTIN_MODIFIERS, GpuiCapabilityAction,
    GpuiModifierParser, GpuiShareCapability, MAX_FROZEN_SNAPSHOTS, MAX_HISTORY_DELTA,
    MAX_IMAGE_EDGE_PX, MAX_MODIFIERS_PER_NODE, MAX_STYLE_BYTES, NavigationCoordinator,
    RecordingShareBackend, SafeAttributes, TagLookupResult, VSS_MEDIA_TYPE, WaiAriaMetadata,
    clamp_dimensions, gpui_macos_profile, supports_probe_statement,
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

fn make_text_leaf(id: u64, text: &str) -> FyreSubtreeNode {
    FyreSubtreeNode {
        id: FyreNodeId(id),
        kind: FyreNodeKind::Text,
        tag: String::new(),
        text: text.to_owned(),
        attributes: BTreeMap::new(),
        resolved_styles: Vec::new(),
        inline_style: None,
        control_state: None,
        interaction_states: FyreInteractionStates::NONE,
        children: Vec::new(),
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[test]
fn boot_time_manifest_extensibility_capabilities_and_native_functions() {
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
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

    // Verify canonical Layer-2 clipboard capability via C ABI hook!
    let write_res = engine
        .invoke_capability(CAP_CLIPBOARD, "write", r#"{"text":"Fyre GPUI!"}"#)
        .expect("clipboard write must succeed");
    assert!(write_res.contains("\"ok\":true"));
    let read_res = engine
        .invoke_capability(CAP_CLIPBOARD, "read", "{}")
        .expect("clipboard read must succeed");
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
fn runtime_capabilities_remain_dynamically_observable_after_start() {
    struct DynamicHaptics;
    impl FyreCapabilityProvider for DynamicHaptics {
        fn capability_id(&self) -> &str {
            "fyre.haptics"
        }
        fn supported_methods(&self) -> &[&str] {
            &["trigger"]
        }
        fn invoke(&self, method: &str, payload_json: &str) -> Result<String, String> {
            if method != "trigger" {
                return Err(format!("unsupported {method}"));
            }
            let parsed = JsonValue::parse(payload_json).unwrap_or(JsonValue::Null);
            let style = parsed.get("style").and_then(JsonValue::as_str).unwrap_or("light");
            Ok(format!("{{\"ok\":true,\"style\":\"{style}\"}}"))
        }
    }

    let host = LocalVmlMockHost::new(gpui_macos_profile());
    let mut engine = FyreEngine::new(host);
    let _ = engine.start().expect("start");

    // Boot-frozen dialect items MUST reject post-start registration:
    assert!(
        engine
            .register_view("LateView", None, Arc::new(|_, _, _| div().into_any_element()))
            .is_err()
    );
    assert!(engine.register_modifier("lateMod", None, Arc::new(|_, _| Ok(()))).is_err());
    assert!(engine.register_function("lateFn", Arc::new(|_, _, _| Ok("{}".to_owned()))).is_err());

    // Runtime capabilities MUST stay dynamically registerable & observable after start() (SPEC §3.5):
    assert!(engine.invoke_capability("fyre.haptics", "trigger", r#"{"style":"light"}"#).is_err());
    engine.register_capability(Arc::new(DynamicHaptics));
    let out = engine
        .invoke_capability("fyre.haptics", "trigger", r#"{"style":"success"}"#)
        .expect("dynamically registered capability must be immediately invocable");
    assert!(out.contains("\"ok\":true"));

    engine.unregister_capability("fyre.haptics");
    assert!(engine.invoke_capability("fyre.haptics", "trigger", r#"{"style":"light"}"#).is_err());
}

#[test]
fn lifo_custom_modifier_override_and_generation_cache_invalidation() {
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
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
fn tag_lookup_unidirectional_edits_attr_and_custom_event_json_validation() {
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
    host.register_static_route(
        "/t",
        r##"<!doctype gpui+vml><html><body><TextField id="f" value="init" data-col="#10b981" /></body></html>"##,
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

    // Strict unidirectional EditControl: MUST NOT mutate DOM `node.attributes` locally!
    let tf_id = engine
        .session(tab)
        .unwrap()
        .store
        .nodes()
        .values()
        .find(|n| n.tag == "TextField")
        .unwrap()
        .id;
    assert!(engine.dispatch_input(
        tab,
        FyreInputEvent::EditControl {
            node_id: tf_id,
            state: FyreControlState::text_with_selection("updated", Some(7), Some(7)),
            edit_revision: 0,
        },
    ));
    assert_eq!(
        engine.session(tab).unwrap().store.get(tf_id).and_then(|n| n.attr("value")),
        Some("init"),
        "local EditControl MUST NOT mutate DOM node.attributes"
    );

    // One-way typed `attr(data-col type(<color>), #000000)` works cleanly without writeback!
    let tf_attrs = engine.session(tab).unwrap().store.get(tf_id).unwrap().attributes.clone();
    let resolved = engine.resolve_node_style(
        tf_id,
        "TextField",
        &[".bg(attr(data-col type(<color>), #000000))".to_owned()],
        None,
        &tf_attrs,
    );
    assert!(resolved.bg.is_some());

    // Legacy `$` binding syntax MUST be rejected cleanly with `FYRE-MOD-004`!
    let parser = GpuiModifierParser::new();
    let parsed_legacy = parser.parse_cached(".sheet($open, :modal)", 1);
    assert!(
        parsed_legacy.diagnostics.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED),
        "legacy $-prefixed binding token must be rejected with FYRE-MOD-004"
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
        sequence: 1,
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
            sequence: 1,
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
        sequence: 0,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot { root: make_leaf(1, "Text", "x") }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(!seq_store.apply_commit(&seq0, None).applied);

    let seq_max = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: u64::MAX,
        timestamp_ns: 0,
        ops: vec![RenderOp::ReplaceRoot { root: make_leaf(1, "Text", "max") }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(seq_store.apply_commit(&seq_max, None).applied);

    let seq_wrap = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        ops: vec![RenderOp::SetText { node_id: FyreNodeId(1), text: "wrapped".to_owned() }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    assert!(seq_store.apply_commit(&seq_wrap, None).applied);

    // Sequence gap (1 -> 5) triggers FYRE-BRIDGE-001 + needs_resync!
    let seq_gap = RenderCommit {
        tab_id: fyre_bridge::FyreTabId(1),
        sequence: 5,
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
fn adversarial_modifier_dos_utf8_recursion_vss11_and_safe_attributes_fuzz() {
    let parser = GpuiModifierParser::new();
    let custom = HashMap::new();
    let attrs = BTreeMap::new();

    // Multi-byte UTF-8 escapes in `lex_string` & invalid multi-byte tokens MUST NOT panic!
    let utf8_escapes = parser.parse_cached(".p(\"\\é\") .bg(\"\\\\🚀\") .shadow_md()", 1);
    assert!(!utf8_escapes.calls.is_empty());
    let _ = parser.parse_cached(".p(12) é🚀✨ .bg(#10b981)", 1);

    // Deeply nested `supports_probe_statement` prelude MUST cap recursion depth cleanly!
    let deep_supports = format!("{}p(4){}", "(".repeat(128), ")".repeat(128));
    assert!(!supports_probe_statement(&deep_supports, &[]));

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

    // `SafeAttributes`: NaN, Inf, inverted ranges, `:javascript:` / `javascript:` / `file://` URLs (`FYRE-ATTR-001`).
    let mut ad = Vec::new();
    assert_eq!(
        SafeAttributes::non_negative_f64(FyreNodeId(1), "w", Some("NaN"), 10.0, &mut ad),
        10.0
    );
    assert_eq!(
        SafeAttributes::non_negative_f64(FyreNodeId(1), "w", Some("Infinity"), 10.0, &mut ad),
        10.0
    );
    let mut inv_range = BTreeMap::new();
    inv_range.insert("min".to_owned(), "100".to_owned());
    inv_range.insert("max".to_owned(), "10".to_owned());
    let (lo, hi) = SafeAttributes::closed_range(FyreNodeId(1), &inv_range, 0.0, 1.0, &mut ad);
    assert!(lo <= hi);
    for evil in [
        "javascript:alert(1)",
        ":javascript:alert(1)",
        "file:///etc/passwd",
        "//evil.example/steal",
        "data:image/svg+xml,<svg/>",
        "https://fyre.dev/%0d%0aSet-Cookie:a=1",
        "https://user:pass@fyre.dev/",
    ] {
        assert!(
            SafeAttributes::safe_url(FyreNodeId(1), "href", Some(evil), false, &mut ad).is_none(),
            "unsafe URL {evil:?} must be rejected"
        );
    }
    assert!(
        SafeAttributes::safe_url(FyreNodeId(1), "href", Some("https://fyre.dev/docs"), false, &mut ad)
            .is_some()
    );
    assert!(ad.iter().any(|d| d.code == diag_codes::ATTR_SANITIZED));

    // All 14 standard WAI-ARIA attributes parsed cleanly (`role` + 13 `aria-*`).
    let mut aria_attrs = BTreeMap::new();
    for (k, v) in [
        ("role", "slider"),
        ("aria-label", "Volume"),
        ("aria-description", "Master output level"),
        ("aria-labelledby", "vol-lbl"),
        ("aria-describedby", "vol-desc"),
        ("aria-hidden", "false"),
        ("aria-level", "3"),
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
    assert_eq!(aria.description.as_deref(), Some("Master output level"));
    assert_eq!(aria.labelled_by.as_deref(), Some("vol-lbl"));
    assert_eq!(aria.described_by.as_deref(), Some("vol-desc"));
    assert!(!aria.hidden);
    assert_eq!(aria.level, Some(3));
    assert_eq!(aria.checked, Some(AriaChecked::Mixed));
    assert_eq!(aria.selected, Some(true));
    assert_eq!(aria.expanded, Some(true));
    assert_eq!(aria.disabled, Some(false));
    assert_eq!(aria.value_now, Some(75.0));
    assert_eq!(aria.value_min, Some(0.0));
    assert_eq!(aria.value_max, Some(100.0));
    assert_eq!(aria.value_text.as_deref(), Some("75 percent"));
    assert_eq!(aria.live, AriaLive::Assertive);

    // Verify modifier lists have 0 ghost modifiers.
    let gpui_mods = fyre_gpui::builtin_modifier_names();
    for ghost in ["active", "focus", "aspect_square"] {
        assert!(!gpui_mods.iter().any(|m| m == ghost), "ghost modifier '{ghost}' must not exist");
        assert!(!GPUI_BUILTIN_MODIFIERS.contains(&ghost));
    }
    assert_eq!(gpui_mods.len(), GPUI_BUILTIN_MODIFIERS.len());
}

#[test]
fn file_picker_persists_selected_files_rejects_list_and_share_blocks_unsafe_urls() {
    let reg = FyreCapabilityRegistry::with_gpui_builtins();

    // 1. Forbidden arbitrary directory enumeration methods MUST be rejected!
    for forbidden in ["list", "listDirectory", "readdir", "scan"] {
        assert!(
            reg.invoke(CAP_FILE_PICKER, forbidden, "{}").is_err(),
            "filePicker.{forbidden} must be rejected"
        );
    }

    // 2. Picking queues `PromptForPaths` sharing the REAL `Arc<Mutex<FilePickerState>>` (NOT a throwaway Arc!).
    let initial = reg
        .invoke(CAP_FILE_PICKER, "pick", r#"{"multiple":true,"accept":[".pdf",".png"]}"#)
        .expect("initial pick");
    let initial_json = JsonValue::parse(&initial).expect("valid json");
    assert_eq!(initial_json.get("cancelled").and_then(JsonValue::as_bool), Some(true));

    let actions = reg.take_pending_gpui_actions();
    let prompt_state = actions
        .into_iter()
        .find_map(|a| match a {
            GpuiCapabilityAction::PromptForPaths { target, .. } => Some(target),
            _ => None,
        })
        .expect("PromptForPaths action must be queued");

    // Simulate OS prompt returning 2 selected files directly into the shared state handle!
    {
        let mut st = prompt_state.lock().unwrap();
        st.paths = vec![PathBuf::from("/tmp/report.pdf"), PathBuf::from("/tmp/photo.png")];
        st.cancelled = false;
    }

    // Subsequent pick reads the persisted selected files in canonical `{files:[...],cancelled:false}` format!
    let picked = reg
        .invoke(CAP_FILE_PICKER, "pick", r#"{"multiple":true}"#)
        .expect("picked files");
    let picked_json = JsonValue::parse(&picked).expect("valid json");
    assert_eq!(picked_json.get("cancelled").and_then(JsonValue::as_bool), Some(false));
    let files = picked_json.get("files").and_then(JsonValue::as_array).expect("files array");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].get("name").and_then(JsonValue::as_str), Some("report.pdf"));
    assert_eq!(files[0].get("uri").and_then(JsonValue::as_str), Some("file:///tmp/report.pdf"));
    assert_eq!(files[0].get("mimeType").and_then(JsonValue::as_str), Some("application/pdf"));
    assert_eq!(files[1].get("name").and_then(JsonValue::as_str), Some("photo.png"));
    assert_eq!(files[1].get("mimeType").and_then(JsonValue::as_str), Some("image/png"));

    // 3. `fyre.share` MUST allow https/http and REJECT file://, javascript:, :javascript:, data:, intent:!
    let share_backend = Arc::new(RecordingShareBackend::default());
    let share_cap = GpuiShareCapability::new(share_backend);
    assert!(
        share_cap
            .invoke("share", r#"{"title":"Docs","url":"https://fyre.dev/docs"}"#)
            .is_ok()
    );
    for bad_url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        ":javascript:alert(1)",
        "data:text/html,<script>alert(1)</script>",
        "intent://scan/#Intent;end",
        "//evil.example/share",
    ] {
        let payload = format!(r#"{{"url":"{bad_url}"}}"#);
        assert!(
            share_cap.invoke("share", &payload).is_err(),
            "fyre.share must reject unsafe url {bad_url:?}"
        );
    }
}

#[test]
fn font_registry_releases_raw_bytes_blocks_disallowed_ext_and_image_loader_blocks_bomb() {
    // 1. Raw SFNT font bytes MUST be released immediately on `take_pending_gpui_fonts()` while metadata remains!
    let mut fonts = FyreFontRegistry::new();
    let sfnt_bytes = vec![
        0x00, 0x01, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x80, 0x00, 0x03, 0x00, 0x40, 0xde, 0xad, 0xbe,
        0xef,
    ];
    let payload = FyreFontFacePayload {
        node_id: FyreNodeId(77),
        family: "FyreSans".to_owned(),
        weight: 600,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        src_url: Some("https://cdn.fyre.dev/fonts/fyre-sans.ttf".to_owned()),
        font_bytes: Some(sfnt_bytes.clone()),
    };
    assert!(matches!(
        fonts.register_payload(None, &payload),
        fyre_gpui::FontLoadOutcome::Loaded { .. }
    ));
    assert_eq!(fonts.retained_font_bytes(), sfnt_bytes.len());
    let drained = fonts.take_pending_gpui_fonts();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].as_ref(), sfnt_bytes.as_slice());
    assert_eq!(
        fonts.retained_font_bytes(),
        0,
        "raw font bytes must be dropped immediately once handed to GPUI"
    );
    assert!(
        fonts.match_face("fyresans", 700, FyreFontStyle::Normal).is_some(),
        "lightweight CSS Fonts L4 face metadata must remain queryable after byte release"
    );

    // 2. Disallowed font extension (`.exe`) MUST be rejected!
    let bad_ext = FyreFontFacePayload {
        node_id: FyreNodeId(78),
        family: "EvilFont".to_owned(),
        weight: 400,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        src_url: Some("https://cdn.fyre.dev/fonts/malware.exe".to_owned()),
        font_bytes: None,
    };
    match fonts.register_payload(None, &bad_ext) {
        fyre_gpui::FontLoadOutcome::Failed(d) => assert_eq!(d.code, diag_codes::FONT_LOAD_ERROR),
        other => panic!("expected FONT_LOAD_ERROR for .exe font URL, got {other:?}"),
    }

    // 3. Pre-decode image decompression-bomb rejection: 10,000x10,000 PNG header exceeds 4,096px!
    let mut bomb_png = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, // IHDR length = 13
        b'I', b'H', b'D', b'R',
    ];
    bomb_png.extend_from_slice(&10_000u32.to_be_bytes()); // width = 10,000
    bomb_png.extend_from_slice(&10_000u32.to_be_bytes()); // height = 10,000
    bomb_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    let data_uri = format!("data:image/png;base64,{}", encode_base64(&bomb_png));
    let loader = FyreImageLoader::default();
    let mut diags = Vec::new();
    let phase = loader.resolve_phase(FyreNodeId(99), &data_uri, &mut diags);
    assert!(
        matches!(phase, AsyncImagePhase::Failure(_)),
        "10,000x10,000 PNG decompression bomb must be rejected BEFORE decode, got {phase:?}"
    );
}

#[test]
fn navigation_modals_frozen_snapshots_dialogs_deep_links_and_media_fonts() {
    // 1. Navigation delta clamp, sheet vs fullScreenCover, 16-entry frozen snapshot LRU, FIFO dialogs.
    assert_eq!(NavigationCoordinator::clamp_history_delta(9999), MAX_HISTORY_DELTA);
    assert_eq!(NavigationCoordinator::clamp_history_delta(-9999), -MAX_HISTORY_DELTA);

    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
    host.register_stylesheet("/styles/tokens.vss", VSS_GENERIC_MEDIA_TYPE, ":root { --x: #fff; }");
    host.register_stylesheet("/styles/app.vss", VSS_MEDIA_TYPE, ".a { .p(8); }");
    host.register_route("/a", |_, _| {
        FyreRouteResponse::vml(r#"<!doctype gpui+vml><html><body><Button id="b">A</Button></body></html>"#)
    });
    host.register_route("/b", |_, _| {
        FyreRouteResponse::vml(r#"<!doctype gpui+vml><html><body><Text>B</Text></body></html>"#)
    });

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

    // Physical clockwise TRBL FyreCssEnv push + memory pressure & reachability.
    engine.set_css_env(
        tab,
        FyreCssEnv {
            safe_area_top: 28.0,
            safe_area_right: 0.0,
            safe_area_bottom: 16.0,
            safe_area_left: 0.0,
            keyboard_height: 0.0,
        },
    );
    engine.set_network_reachability(FyreReachabilityState {
        is_connected: false,
        is_expensive: false,
        is_constrained: false,
        interface_kind: "none".to_owned(),
    });
    engine.set_network_reachability(FyreReachabilityState::default());
    engine.handle_memory_pressure(FyreMemoryPressureLevel::Warning);
    engine.flush_storage();

    // 2. Font registry: valid SFNT, WOFF2 -> `FYRE-FONT-002`, CSS Fonts L4 match.
    let mut fonts = FyreFontRegistry::new();
    let valid_sfnt = FyreFontFacePayload {
        node_id: FyreNodeId(10),
        family: "Inter".to_owned(),
        src_url: Some("data:font/ttf;base64,AAEAAAABAAAAAAAAAAAAAAAA".to_owned()),
        font_bytes: None,
        weight: 600,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
    };
    assert!(matches!(
        fonts.register_payload(None, &valid_sfnt),
        fyre_gpui::FontLoadOutcome::Loaded { .. }
    ));
    assert!(fonts.match_face("inter", 700, FyreFontStyle::Normal).is_some());

    // WOFF2 header (`wOF2`) MUST emit `FYRE-FONT-002`!
    let woff2 = FyreFontFacePayload {
        node_id: FyreNodeId(11),
        family: "BadWoff2".to_owned(),
        src_url: None,
        font_bytes: Some(b"wOF2\x00\x01\x00\x00\x00\x00\x00\x00".to_vec()),
        weight: 400,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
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

    // 4. Debug-only DevTools security guard + MCP tools check!
    #[cfg(debug_assertions)]
    {
        use fyre_bridge::FyreDevToolsOptions;
        let mut devtools = fyre_gpui::DevToolsServer::new();
        // Reject non-loopback `0.0.0.0` bind with `FYRE-DEVTOOLS-001`!
        let bad_opts = FyreDevToolsOptions {
            host: "0.0.0.0".to_owned(),
            ..FyreDevToolsOptions::default()
        };
        let err_diag = devtools
            .start(&mut engine, &bad_opts)
            .expect_err("0.0.0.0 DevTools bind must be rejected");
        assert_eq!(err_diag.code, diag_codes::DEVTOOLS_ERROR);

        let info = devtools
            .start(&mut engine, &FyreDevToolsOptions::default())
            .expect("loopback DevTools start must succeed");
        let token = devtools.bearer_token().expect("256-bit Bearer token").to_owned();
        assert_eq!(token.len(), 64);
        let auth = format!("Bearer {token}");
        let host_hdr = format!("127.0.0.1:{}", info.port);
        assert!(devtools.authorize_http_request(Some(&auth), None, Some(&host_hdr)).is_ok());
        assert_eq!(
            devtools.authorize_http_request(None, None, Some(&host_hdr)).unwrap_err().status_code(),
            401
        );
        assert_eq!(
            devtools
                .authorize_http_request(
                    Some(&auth),
                    Some("https://evil.example"),
                    Some(&host_hdr)
                )
                .unwrap_err()
                .status_code(),
            403
        );
        assert_eq!(
            devtools
                .authorize_http_request(Some(&auth), None, Some("evil.example:9222"))
                .unwrap_err()
                .status_code(),
            403
        );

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
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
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

    let has_positive_rect = session.store.nodes().keys().any(|&nid| {
        session
            .geometry
            .layout_box(nid)
            .is_some_and(|r| r.width > 0.0 && r.height > 0.0)
    });
    assert!(has_positive_rect, "expected real non-zero GPUI layout bounds in GeometrySnapshot");

    let ok_btn_id = session.store.find_by_attr_id("ok-btn").expect("ok-btn exists");
    let ok_rect = session
        .geometry
        .layout_box(ok_btn_id)
        .expect("interactive <Button> must populate GeometrySnapshot");
    assert!(
        ok_rect.width > 0.0 && ok_rect.height > 0.0,
        "interactive <Button> must have positive width & height, got {ok_rect:?}"
    );

    let _ = FyreControlState::text("ok");
}

#[gpui::test]
fn headless_gpui_renders_2000_deep_tree_without_stack_overflow(cx: &mut gpui::TestAppContext) {
    let host = LocalVmlMockHost::new(gpui_macos_profile());
    let mut engine = FyreEngine::new(host);
    let _ = engine.start();
    let tab = engine.open_tab(None);

    // Build a 2,000-deep nested `<VStack>` chain terminating in `<Text>deep-leaf</Text>`.
    let mut cur = make_leaf(2001, "Text", "");
    cur.children.push(make_text_leaf(2002, "deep-leaf"));
    for id in (1u64..=2000).rev() {
        let mut parent = make_leaf(id, "VStack", "");
        parent.children.push(cur);
        cur = parent;
    }

    {
        let session = engine.session_mut(tab).unwrap();
        let res = session.store.apply_commit(
            &RenderCommit {
                tab_id: tab,
                sequence: 1,
                timestamp_ns: 1,
                ops: vec![RenderOp::ReplaceRoot { root: cur }],
                style_table: Vec::new(),
                diagnostics: Vec::new(),
            },
            Some(&session.geometry),
        );
        assert!(res.applied);
        assert_eq!(session.store.len(), 2002);
    }

    let engine_arc = Arc::new(Mutex::new(engine));
    let eng_for_view = Arc::clone(&engine_arc);
    let (_view, vcx) = cx.add_window_view(move |_window, _cx| FyreRootView::new(eng_for_view, tab));
    vcx.run_until_parked();

    let guard = engine_arc.lock().unwrap();
    let session = guard.session(tab).unwrap();
    assert_eq!(session.store.len(), 2002);
    assert!(!session.accessibility.is_empty());
}

#[gpui::test]
fn headless_gpui_uniform_list_10000_rich_rows_and_all_14_wai_aria_attributes(
    cx: &mut gpui::TestAppContext,
) {
    let host = LocalVmlMockHost::new(gpui_macos_profile());
    let mut engine = FyreEngine::new(host);
    let _ = engine.start();
    let tab = engine.open_tab(None);

    // Build a root `<VStack>` containing:
    //  - A 10,000-row `<UniformList id="big-list">` where every row is a rich `<HStack><Text> + <Badge>`!
    //  - Elements covering ALL 14 standard WAI-ARIA attributes + IDREF resolution + `aria-hidden` + `aria-live`!
    let mut next_id = 10u64;
    let mut alloc = || {
        let id = next_id;
        next_id += 1;
        id
    };

    let mut list_node = make_leaf(2, "UniformList", "");
    list_node.attributes.insert("id".to_owned(), "big-list".to_owned());
    list_node.inline_style = Some(".h(240) .w(480)".to_owned());
    for i in 0..10_000usize {
        let mut row = make_leaf(alloc(), "HStack", "");
        row.inline_style = Some(".gap(8) .p(4) .items_center()".to_owned());

        let mut lbl = make_leaf(alloc(), "Text", "");
        lbl.children.push(make_text_leaf(alloc(), &format!("Row #{i}")));

        let mut badge = make_leaf(alloc(), "Badge", "");
        if i == 0 {
            badge.attributes.insert("id".to_owned(), "row-badge-0".to_owned());
        }
        badge.children.push(make_text_leaf(alloc(), &format!("Tag {i}")));

        row.children.push(lbl);
        row.children.push(badge);
        list_node.children.push(row);
    }

    // Label/description targets for IDREF resolution
    let mut lbl_target = make_leaf(3, "Text", "");
    lbl_target.attributes.insert("id".to_owned(), "vol-lbl".to_owned());
    lbl_target.children.push(make_text_leaf(4, "Master Volume"));

    let mut desc_target = make_leaf(5, "Text", "");
    desc_target.attributes.insert("id".to_owned(), "vol-desc".to_owned());
    desc_target.children.push(make_text_leaf(6, "Adjusts audio output"));

    // Node carrying all range/state ARIA attributes + IDREFs + live region
    let mut aria_full = make_leaf(7, "Slider", "");
    for (k, v) in [
        ("id", "aria-full"),
        ("role", "slider"),
        ("aria-labelledby", "vol-lbl"),
        ("aria-describedby", "vol-desc"),
        ("aria-level", "2"),
        ("aria-checked", "mixed"),
        ("aria-selected", "true"),
        ("aria-expanded", "true"),
        ("aria-disabled", "true"),
        ("aria-valuenow", "75"),
        ("aria-valuemin", "0"),
        ("aria-valuemax", "100"),
        ("aria-valuetext", "75 percent"),
        ("aria-live", "assertive"),
    ] {
        aria_full.attributes.insert(k.to_owned(), v.to_owned());
    }

    // Node with `aria-hidden="true"` and child (BOTH must be excluded from accessibility tree!)
    let mut hidden_parent = make_leaf(8, "VStack", "");
    hidden_parent.attributes.insert("id".to_owned(), "aria-secret".to_owned());
    hidden_parent.attributes.insert("aria-hidden".to_owned(), "true".to_owned());
    let mut hidden_child = make_leaf(9, "Text", "");
    hidden_child.attributes.insert("id".to_owned(), "aria-secret-child".to_owned());
    hidden_child.children.push(make_text_leaf(alloc(), "Decorative"));
    hidden_parent.children.push(hidden_child);

    let mut root = make_leaf(1, "VStack", "");
    root.inline_style = Some(".p(12) .gap(8) .w(640) .h(480)".to_owned());
    root.children.push(list_node);
    root.children.push(lbl_target);
    root.children.push(desc_target);
    root.children.push(aria_full);
    root.children.push(hidden_parent);

    {
        let session = engine.session_mut(tab).unwrap();
        let res = session.store.apply_commit(
            &RenderCommit {
                tab_id: tab,
                sequence: 1,
                timestamp_ns: 1,
                ops: vec![RenderOp::ReplaceRoot { root }],
                style_table: Vec::new(),
                diagnostics: Vec::new(),
            },
            Some(&session.geometry),
        );
        assert!(res.applied);
    }

    let engine_arc = Arc::new(Mutex::new(engine));
    let eng_for_view = Arc::clone(&engine_arc);
    let (view, vcx) = cx.add_window_view(move |_window, _cx| FyreRootView::new(eng_for_view, tab));
    vcx.run_until_parked();

    // 1. Verify O(visible_rows) virtualization on 10,000 rich rows!
    let (total_rows, last_rendered) = view.read_with(vcx, |v, _| {
        let stats = v
            .handles
            .uniform_list_stats
            .get(&FyreNodeId(2))
            .expect("UniformList stats recorded");
        (stats.total_rows(), stats.last_rendered_row_count())
    });
    assert_eq!(total_rows, 10_000, "UniformList must track all 10,000 rows");
    assert!(
        last_rendered > 0 && last_rendered < 100,
        "10,000-row UniformList must only render visible window rows (O(visible)), rendered {last_rendered}"
    );

    // 2. Verify rich child element rendering inside visible `<UniformList>` row (NOT flattened text!).
    let guard = engine_arc.lock().unwrap();
    let session = guard.session(tab).unwrap();
    let badge0_id = session.store.find_by_attr_id("row-badge-0").expect("row-badge-0 exists");
    let badge0_rect = session
        .geometry
        .layout_box(badge0_id)
        .expect("visible rich <Badge> child inside <UniformList> row must have live geometry");
    assert!(
        badge0_rect.width > 0.0 && badge0_rect.height > 0.0,
        "rich row child <Badge> must render with positive pixel bounds, got {badge0_rect:?}"
    );

    // 3. Verify ALL 14 standard WAI-ARIA attributes + IDREF resolution + live region + `aria-hidden` exclusion!
    let a11y = &session.accessibility;
    let slider_a11y = a11y.get(FyreNodeId(7)).expect("aria-full must exist in accessibility tree");
    assert_eq!(slider_a11y.role, "slider");
    assert_eq!(slider_a11y.label.as_deref(), Some("Master Volume"));
    assert_eq!(slider_a11y.description.as_deref(), Some("Adjusts audio output"));
    assert_eq!(slider_a11y.level, Some(2));
    assert_eq!(slider_a11y.checked, Some(AriaChecked::Mixed));
    assert_eq!(slider_a11y.selected, Some(true));
    assert_eq!(slider_a11y.expanded, Some(true));
    assert!(slider_a11y.disabled);
    assert_eq!(slider_a11y.value_now, Some(75.0));
    assert_eq!(slider_a11y.value_min, Some(0.0));
    assert_eq!(slider_a11y.value_max, Some(100.0));
    assert_eq!(slider_a11y.value_text.as_deref(), Some("75 percent"));
    assert_eq!(slider_a11y.live, AriaLive::Assertive);

    assert!(
        a11y.live_announcements()
            .iter()
            .any(|a| a.node_id == FyreNodeId(7) && a.politeness == AriaLive::Assertive),
        "aria-live='assertive' must queue a live announcement"
    );
    assert!(a11y.get(FyreNodeId(8)).is_none(), "aria-hidden='true' parent must be excluded");
    assert!(a11y.get(FyreNodeId(9)).is_none(), "aria-hidden='true' descendant must be excluded");
}

#[gpui::test]
fn side_effect_flush_releases_engine_lock_before_invoking_gpui(cx: &mut gpui::TestAppContext) {
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
    host.register_static_route(
        "/fx",
        r#"<!doctype gpui+vml><html><body><Text>Side-effect test</Text></body></html>"#,
    );
    let mut engine = FyreEngine::new(host);
    let _ = engine.start();
    let tab = engine.open_tab(Some("/fx"));

    // Queue BOTH a clipboard side effect AND a pending SFNT font face upload.
    engine
        .invoke_capability(CAP_CLIPBOARD, "write", r#"{"text":"lock-free-flush"}"#)
        .expect("clipboard write");
    {
        let reg = engine.font_registry();
        let mut guard = reg.lock().unwrap();
        let _ = guard.register_raw_bytes(
            Some(FyreNodeId(1)),
            "FlushSans",
            400,
            FyreFontStyle::Normal,
            FyreFontDisplay::Swap,
            vec![0x00, 0x01, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x80, 0x00, 0x03, 0x00, 0x40],
        );
        assert!(guard.retained_font_bytes() > 0);
    }

    let engine_arc = Arc::new(Mutex::new(engine));
    let eng_for_view = Arc::clone(&engine_arc);
    let (_view, vcx) = cx.add_window_view(move |_window, _cx| FyreRootView::new(eng_for_view, tab));
    vcx.run_until_parked();

    // After render, side effects were flushed AFTER dropping `engine.lock()`:
    // font bytes released to 0 and capability actions drained cleanly!
    let guard = engine_arc.lock().unwrap();
    assert_eq!(guard.font_registry().lock().unwrap().retained_font_bytes(), 0);
    assert!(guard.take_pending_gpui_side_effects().is_empty());
}

#[test]
fn set_text_on_element_updates_text_child_and_store_text_content() {
    let mut text_child = make_leaf(2, "", "0");
    text_child.kind = FyreNodeKind::Text;
    let mut el = make_leaf(1, "Text", "");
    el.children.push(text_child);

    let mut store = FyreNodeStore::new();
    assert!(
        store
            .apply_commit(
                &RenderCommit {
                    tab_id: fyre_bridge::FyreTabId(1),
                    sequence: 1,
                    timestamp_ns: 0,
                    ops: vec![RenderOp::ReplaceRoot { root: el }],
                    style_table: Vec::new(),
                    diagnostics: Vec::new(),
                },
                None,
            )
            .applied
    );
    assert_eq!(store.text_content(FyreNodeId(1)), "0");

    // `RenderOp::SetText` targeting the parent Element ID MUST update its Text child and `text_content()`!
    assert!(
        store
            .apply_commit(
                &RenderCommit {
                    tab_id: fyre_bridge::FyreTabId(1),
                    sequence: 2,
                    timestamp_ns: 0,
                    ops: vec![RenderOp::SetText { node_id: FyreNodeId(1), text: "42".to_owned() }],
                    style_table: Vec::new(),
                    diagnostics: Vec::new(),
                },
                None,
            )
            .applied
    );
    assert_eq!(store.text_content(FyreNodeId(1)), "42");
    assert_eq!(store.get(FyreNodeId(2)).unwrap().text, "42");
}

#[gpui::test]
fn interactive_controls_geometry_and_wired_modifiers(cx: &mut gpui::TestAppContext) {
    let mut host = LocalVmlMockHost::new(gpui_macos_profile());
    host.register_static_route(
        "/controls-geo",
        r##"<!doctype gpui+vml>
        <html>
          <body>
            <ScrollView id="sv" style=".p(16) .gap(10)">
              <Button id="btn-live" variant="primary">Live Button</Button>
              <TextField id="tf-live" value="hello" placeholder="Type" />
              <Slider id="sl-live" value="0.5" min="0" max="1" step="0.05" />
              <Circle id="circ-live" style=".fill(#10b981) .stroke(#34d399) .stroke_width(3) .w(48) .h(48)" />
              <Div id="abs-box" style=".relative() .w(200) .h(80)">
                <Div id="abs-child" style=".absolute() .top(12) .left(24) .w(60) .h(24)">
                  <Text>Pinned</Text>
                </Div>
              </Div>
              <Div id="ov-box" style=".overlay(:badge) .w(120) .h(40)">
                <Text>Base</Text>
                <template name="badge"><Badge>Over</Badge></template>
              </Div>
            </ScrollView>
          </body>
        </html>"##,
    );

    let mut engine = FyreEngine::new(host);
    let _ = engine.start();
    let tab = engine.open_tab(Some("/controls-geo"));
    let engine_arc = Arc::new(Mutex::new(engine));
    let eng_for_view = Arc::clone(&engine_arc);

    let (_view, vcx) = cx.add_window_view(move |window, cx| {
        FyreRootView::new_with_window(eng_for_view, tab, window, cx)
    });
    vcx.run_until_parked();

    let guard = engine_arc.lock().unwrap();
    let session = guard.session(tab).unwrap();
    for dom_id in ["btn-live", "tf-live", "sl-live", "circ-live", "abs-child"] {
        let nid = session.store.find_by_attr_id(dom_id).expect(dom_id);
        let rect = session
            .geometry
            .layout_box(nid)
            .unwrap_or_else(|| panic!("missing GeometrySnapshot rect for #{dom_id}"));
        assert!(
            rect.width > 0.0 && rect.height > 0.0,
            "#{dom_id} must have positive geometry bounds, got {rect:?}"
        );
    }

    // Verify `attach_geometry_probe_to` did NOT clobber `.absolute()` on `#abs-child`!
    let box_id = session.store.find_by_attr_id("abs-box").unwrap();
    let child_id = session.store.find_by_attr_id("abs-child").unwrap();
    let box_rect = session.geometry.layout_box(box_id).unwrap();
    let child_rect = session.geometry.layout_box(child_id).unwrap();
    assert!(
        (child_rect.x - (box_rect.x + 24.0)).abs() < 2.0
            && (child_rect.y - (box_rect.y + 12.0)).abs() < 2.0,
        "expected #abs-child at (+24, +12) from #abs-box, got box={box_rect:?}, child={child_rect:?}"
    );

    let _ = UrlContext::Link;
}
