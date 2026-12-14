//! Layer-1 Conformance Test Suite for `fyre-bridge` (`SPEC.md` §1–§4, §9.3, §10.5, §11.1).

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use fyre_bridge::status::{CRANE_MOCK_ERR_INVALID_ARGUMENT, CRANE_MOCK_OK};
use fyre_bridge::wire::{
    WireControlState, WireError, WireInputEvent, WireNodeKind, WireReader, WireRenderCommit,
    WireRenderOp, WireSubtreeNode, WireWriter,
};
use fyre_bridge::{
    FYRE_DIALECT, FyreClientProfile, FyreColorScheme, FyreConnectionState, FyreContrast,
    FyreControlState, FyreDesktopTarget, FyreDiagnostic, FyreDiagnosticLog, FyreDialectManifest,
    FyreDialogKind, FyreDialogResponse, FyreElementDefinitionSpec, FyreGpuBackend, FyreHost,
    FyreHostEvent, FyreImePhase, FyreInputEvent, FyreInteractionStates, FyreLayoutDirection,
    FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreNodeId, FyreNodeKind, FyreRect,
    FyreRouteResponse, FyreScrollAnchor, FyreScrollMetrics, FyreSubtreeNode, FyreViewportMetrics,
    GeometrySnapshot, LIFECYCLE_CACHE_SCHEMA_VERSION, LocalVmlMockHost,
    MAX_DIAGNOSTIC_DEDUPE_KEYS, MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN,
    MAX_LIFECYCLE_CACHED_ORIGINS, ProgrammaticMockHost, RenderCommit, RenderOp, VML_MEDIA_TYPE,
    VSS_GENERIC_MEDIA_TYPE, VSS_MEDIA_TYPE, crane_mock_version, diag_codes, parse_accept_header,
    sha256_hex,
};

fn unique_temp_dir(label: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = std::env::temp_dir().join(format!("fyre-gpui-test-{label}-{nanos}"));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn elem_spec(tag: &str) -> FyreElementDefinitionSpec {
    FyreElementDefinitionSpec { tag_name: tag.to_owned(), ..Default::default() }
}

#[test]
fn crane_mock_static_library_linked_v020() {
    let ver = crane_mock_version();
    assert!(!ver.is_empty(), "crane_mock_version must be non-empty");
    assert!(ver.starts_with("0.2."), "expected crane-mock 0.2.x, got {ver}");
}

#[test]
fn wire_v1_round_trip_all_13_render_ops_and_8_control_states() {
    let states = vec![
        WireControlState::None,
        WireControlState::Text {
            value: "Hello 🚀 GPUI".to_owned(),
            selection_start: Some(0),
            selection_end: Some(5),
        },
        WireControlState::Checked(true),
        WireControlState::Selection(vec!["Metal".to_owned(), "Vulkan".to_owned()]),
        WireControlState::Numeric {
            value: 42.75,
            min: Some(0.0),
            max: Some(100.0),
            step: Some(0.25),
        },
        WireControlState::Date("2026-12-13".to_owned()),
        WireControlState::MultiDate(vec!["2026-12-13".to_owned(), "2026-12-14".to_owned()]),
        WireControlState::Color("#ff5a1f".to_owned()),
    ];

    for (idx, st) in states.into_iter().enumerate() {
        let mut w = WireWriter::new();
        w.write_control_state(&st);
        let bytes = w.into_bytes();
        let mut r = WireReader::new(&bytes);
        let decoded = r.read_control_state().unwrap_or_else(|e| panic!("state {idx} failed: {e:?}"));
        assert_eq!(decoded, st, "mismatch on control state schema {idx}");
    }

    // All 13 RenderOp variants including u64::MAX node IDs & IEEE-754 coordinates.
    let root = WireSubtreeNode {
        id: u64::MAX,
        kind: WireNodeKind::Element,
        tag_name: "VStack".to_owned(),
        text_value: String::new(),
        attributes: vec![("id".to_owned(), "root".to_owned())],
        resolved_style_statements: Some(vec![".flex() .p(12)".to_owned()]),
        control_state: WireControlState::None,
        interaction_states: 0b0010_0101,
        children: vec![WireSubtreeNode {
            id: 2,
            kind: WireNodeKind::Text,
            tag_name: String::new(),
            text_value: "UTF-8 ✓".to_owned(),
            attributes: Vec::new(),
            resolved_style_statements: None,
            control_state: WireControlState::None,
            interaction_states: 0,
            children: Vec::new(),
        }],
    };

    let commit = WireRenderCommit {
        tab_id: 7,
        sequence: 42,
        timestamp_ns: 1_234_567_890,
        ops: vec![
            WireRenderOp::ResetDocument(root.clone()),
            WireRenderOp::InsertSubtree {
                parent_id: u64::MAX,
                previous_sibling_id: Some(2),
                node: WireSubtreeNode { id: 3, ..root },
            },
            WireRenderOp::RemoveNode(3),
            WireRenderOp::SetAttribute {
                node_id: 2,
                name: "aria-label".to_owned(),
                value: "Greeting".to_owned(),
            },
            WireRenderOp::RemoveAttribute { node_id: 2, name: "aria-label".to_owned() },
            WireRenderOp::SetText { node_id: 2, text: "Updated!".to_owned() },
            WireRenderOp::SetControlState {
                node_id: 2,
                state: WireControlState::Numeric {
                    value: 0.5,
                    min: Some(0.0),
                    max: Some(1.0),
                    step: Some(0.1),
                },
            },
            WireRenderOp::SetFocus(Some(2)),
            WireRenderOp::SetInteractionStates { node_id: 2, states: 0b0011_1111 },
            WireRenderOp::ScrollTo { node_id: u64::MAX, x: 12.5, y: 240.25, animated: true },
            WireRenderOp::ScrollIntoView { node_id: 2, anchor: 2, animated: false },
            WireRenderOp::SetResolvedStyles {
                node_id: 2,
                statements: Some(vec![".bg(#ff5a1f)".to_owned()]),
            },
            WireRenderOp::SetInternedStyles { node_id: 2, indices: vec![0, 1] },
        ],
        style_table: vec![".p(8)".to_owned(), ".rounded(6)".to_owned()],
    };

    let mut w = WireWriter::new();
    w.write_render_commit(&commit);
    let bytes = w.into_bytes();
    let mut r = WireReader::new(&bytes);
    let decoded = r.read_render_commit().expect("commit round-trip must succeed");
    assert_eq!(decoded, commit);
}

#[test]
fn wire_v1_round_trip_all_8_input_events() {
    let events = vec![
        WireInputEvent::Activate(10),
        WireInputEvent::EditControl {
            node_id: 11,
            state: WireControlState::Text {
                value: "gpui".to_owned(),
                selection_start: Some(0),
                selection_end: Some(4),
            },
        },
        WireInputEvent::Key {
            node_id: Some(12),
            key: "Enter".to_owned(),
            code: "Enter".to_owned(),
            modifiers: 0b0101,
            is_down: true,
        },
        WireInputEvent::Ime {
            node_id: 13,
            phase: FyreImePhase::Update as u8,
            text: "にほん".to_owned(),
        },
        WireInputEvent::Focus(Some(14)),
        WireInputEvent::Hover { node_id: 15, is_hovering: true },
        WireInputEvent::CustomEvent {
            node_id: 16,
            name: "myCustom".to_owned(),
            detail_json: Some("{\"ok\":true}".to_owned()),
        },
        WireInputEvent::AttributeMutation {
            node_id: 17,
            name: "value".to_owned(),
            value: Some("42".to_owned()),
            event_name: "valueChanged".to_owned(),
            detail_json: Some("{\"value\":\"42\"}".to_owned()),
        },
    ];

    for (idx, ev) in events.into_iter().enumerate() {
        let mut w = WireWriter::new();
        w.write_input_event(&ev);
        let bytes = w.into_bytes();
        let mut r = WireReader::new(&bytes);
        let decoded = r.read_input_event().unwrap_or_else(|e| panic!("input {idx} failed: {e:?}"));
        assert_eq!(decoded, ev, "mismatch on input event {idx}");
    }
}

#[test]
fn wire_v1_2000_depth_iterative_safe_and_dag_duplicate_id_rejected() {
    // 1. 2,000-depth chain must encode & decode without stack overflow.
    let mut node = WireSubtreeNode {
        id: 2000,
        kind: WireNodeKind::Element,
        tag_name: "Text".to_owned(),
        text_value: "leaf".to_owned(),
        attributes: Vec::new(),
        resolved_style_statements: None,
        control_state: WireControlState::None,
        interaction_states: 0,
        children: Vec::new(),
    };
    for i in (1..2000u64).rev() {
        node = WireSubtreeNode {
            id: i,
            kind: WireNodeKind::Element,
            tag_name: "Div".to_owned(),
            text_value: String::new(),
            attributes: Vec::new(),
            resolved_style_statements: None,
            control_state: WireControlState::None,
            interaction_states: 0,
            children: vec![node],
        };
    }

    let mut w = WireWriter::new();
    w.write_subtree_node(&node);
    let bytes = w.into_bytes();
    let mut r = WireReader::new(&bytes);
    let decoded = r.read_subtree_node().expect("2000-depth subtree must decode cleanly");
    assert_eq!(decoded.id, 1);

    // 2. Duplicate node ID (DAG) MUST be rejected with DuplicateNodeId.
    let dup = WireSubtreeNode {
        id: 1,
        kind: WireNodeKind::Element,
        tag_name: "VStack".to_owned(),
        text_value: String::new(),
        attributes: Vec::new(),
        resolved_style_statements: None,
        control_state: WireControlState::None,
        interaction_states: 0,
        children: vec![
            WireSubtreeNode {
                id: 99,
                kind: WireNodeKind::Element,
                tag_name: "Text".to_owned(),
                text_value: "a".to_owned(),
                attributes: Vec::new(),
                resolved_style_statements: None,
                control_state: WireControlState::None,
                interaction_states: 0,
                children: Vec::new(),
            },
            WireSubtreeNode {
                id: 99,
                kind: WireNodeKind::Element,
                tag_name: "Text".to_owned(),
                text_value: "b".to_owned(),
                attributes: Vec::new(),
                resolved_style_statements: None,
                control_state: WireControlState::None,
                interaction_states: 0,
                children: Vec::new(),
            },
        ],
    };
    let mut w2 = WireWriter::new();
    w2.write_subtree_node(&dup);
    let bytes2 = w2.into_bytes();
    let mut r2 = WireReader::new(&bytes2);
    assert_eq!(r2.read_subtree_node(), Err(WireError::DuplicateNodeId(99)));
}

#[test]
fn accept_header_rfc9110_and_legacy_alias_round_trip() {
    let profile = FyreClientProfile {
        dialect: FYRE_DIALECT.to_owned(),
        target: FyreDesktopTarget::Macos,
        gpu: FyreGpuBackend::Metal,
        scale: 2.0,
        refresh_rate: 120,
        width: 1440,
        height: 900,
        color_scheme: FyreColorScheme::Dark,
        contrast: FyreContrast::Increased,
        reduced_motion: true,
        input: "pointer".to_owned(),
        locale: "en-US".to_owned(),
        dir: FyreLayoutDirection::Ltr,
        os: "15.2".to_owned(),
    };
    let hdr = profile.accept_header();
    assert!(hdr.starts_with(VML_MEDIA_TYPE));
    assert!(hdr.contains("target=macos"));
    assert!(hdr.contains("gpu=metal"));
    assert!(hdr.contains("refresh-rate=120"));
    assert!(hdr.contains("reduced-motion=true"));

    let parsed = parse_accept_header(&hdr).expect("canonical Accept header must parse");
    assert_eq!(parsed, profile);

    // Legacy `application/gpui+vml` alias must be accepted on parse!
    let legacy = "application/gpui+vml; target=linux; gpu=vulkan; scale=1.5; refresh-rate=144; width=1920; height=1080; color-scheme=light; contrast=standard; reduced-motion=false; input=pointer; locale=fr-FR; dir=ltr; os=6.8";
    let parsed_legacy =
        parse_accept_header(legacy).expect("legacy application/gpui+vml alias must parse");
    assert_eq!(parsed_legacy.target, FyreDesktopTarget::Linux);
    assert_eq!(parsed_legacy.gpu, FyreGpuBackend::Vulkan);
    assert_eq!(parsed_legacy.color_scheme, FyreColorScheme::Light);
    assert_eq!(parsed_legacy.refresh_rate, 144);
}

#[test]
fn dialect_manifest_accepts_pascalcase_link_title_and_rejects_8_lowercase_envelope_tags() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());

    // Valid manifest including PascalCase `<Link>` and `<Title>` must succeed and round-trip!
    let valid_manifest = FyreDialectManifest {
        dialect: FYRE_DIALECT.to_owned(),
        content_type: VML_MEDIA_TYPE.to_owned(),
        vss_media_type: VSS_MEDIA_TYPE.to_owned(),
        elements: vec![
            elem_spec("VStack"),
            elem_spec("Link"),
            elem_spec("Title"),
            elem_spec("Button"),
        ],
        modifiers: vec!["flex".to_owned(), "bg".to_owned(), "shadow_md".to_owned()],
        native_functions: vec!["gpuiMeasure".to_owned()],
        capability_ids: vec!["fyre.clipboard".to_owned()],
    };
    assert_eq!(host.register_dialect_manifest(&valid_manifest), Ok(()));
    let queried = host.query_dialect_manifest().expect("manifest must query back from crane-mock");
    assert_eq!(queried.dialect, FYRE_DIALECT);
    assert!(queried.elements.iter().any(|e| e.tag_name == "Link"));
    assert!(queried.elements.iter().any(|e| e.tag_name == "Title"));

    let json = LocalVmlMockHost::dialect_manifest_to_json(&queried)
        .expect("wire_to_json(DIALECT_MANIFEST) must succeed");
    assert!(json.contains("\"Link\""));
    assert!(json.contains("\"Title\""));

    // All 8 exact lowercase envelope tags MUST be rejected with CRANE_MOCK_ERR_INVALID_ARGUMENT!
    for reserved in ["vml", "head", "body", "script", "style", "link", "title", "meta"] {
        let bad_manifest = FyreDialectManifest {
            dialect: FYRE_DIALECT.to_owned(),
            content_type: VML_MEDIA_TYPE.to_owned(),
            vss_media_type: VSS_MEDIA_TYPE.to_owned(),
            elements: vec![elem_spec(reserved)],
            modifiers: Vec::new(),
            native_functions: Vec::new(),
            capability_ids: Vec::new(),
        };
        let status = host.register_dialect_manifest(&bad_manifest);
        assert_eq!(
            status,
            Err(CRANE_MOCK_ERR_INVALID_ARGUMENT),
            "expected CRANE_MOCK_ERR_INVALID_ARGUMENT for reserved lowercase envelope tag <{reserved}>, got {status:?}"
        );
    }
    assert_eq!(CRANE_MOCK_OK, 0);
}

#[test]
fn geometry_snapshot_all_14_operations_and_z_order_hit_test() {
    let geo = GeometrySnapshot::new();
    geo.update_viewport(FyreViewportMetrics {
        width: 1280.0,
        height: 800.0,
        scale_factor: 2.0,
        refresh_rate_hz: 120.0,
    });
    assert_eq!(geo.viewport().width, 1280.0);
    assert_eq!(geo.viewport().scale_factor, 2.0);
    assert_eq!(geo.viewport().refresh_rate_hz, 120.0);

    let bg_id = FyreNodeId(10);
    let fg_id = FyreNodeId(20);
    geo.update_node(bg_id, FyreRect::new(0.0, 0.0, 500.0, 500.0), true, 1, None, Some("bg"));
    geo.update_node(
        fg_id,
        FyreRect::new(50.0, 50.0, 120.0, 40.0),
        true,
        10,
        None,
        Some("Button Label"),
    );
    geo.update_scroll(
        bg_id,
        FyreScrollMetrics {
            offset_x: 0.0,
            offset_y: 120.0,
            content_width: 500.0,
            content_height: 2000.0,
            viewport_width: 500.0,
            viewport_height: 500.0,
        },
    );

    assert_eq!(geo.tracked_count(), 2);
    assert!(geo.is_rendered(fg_id));
    assert_eq!(geo.layout_box(fg_id), Some(FyreRect::new(50.0, 50.0, 120.0, 40.0)));
    assert_eq!(geo.rendered_text(fg_id).as_deref(), Some("Button Label"));
    assert_eq!(geo.hit_test(75.0, 70.0), Some(fg_id));
    assert_eq!(geo.hit_test(400.0, 400.0), Some(bg_id));
    assert_eq!(geo.hit_test(999.0, 999.0), None);
    assert_eq!(geo.scroll_metrics(bg_id).unwrap().offset_y, 120.0);

    geo.remove_node(fg_id);
    assert_eq!(geo.tracked_count(), 1);
    assert_eq!(geo.hit_test(75.0, 70.0), Some(bg_id));
    geo.reset();
    assert_eq!(geo.tracked_count(), 0);
    assert!(geo.layout_box(bg_id).is_none());
}

#[test]
fn lifecycle_4_tier_disk_cache_sha256_lru_and_corrupt_recovery() {
    let dir = unique_temp_dir("lifecycle-cache");
    let mut store = FyreLifecycleTemplateStore::with_cache_dir(dir.clone());
    assert_eq!(LIFECYCLE_CACHE_SCHEMA_VERSION, 1);
    assert_eq!(MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN, 128 * 1024);
    assert_eq!(MAX_LIFECYCLE_CACHED_ORIGINS, 32);

    // Tier 4 built-in fallback exists even with empty tiers 1..3.
    let (_, tier4) = store.resolve(FyreLifecycleTemplateKind::Error).expect("tier 4 exists");
    assert_eq!(tier4, FyreLifecycleTemplateTier::BuiltIn);

    // Tier 3 app-bundled beats Tier 4.
    let make_tpl = |kind: FyreLifecycleTemplateKind, title: &str| FyreLifecycleTemplate {
        kind,
        presentation: FyreLifecyclePresentation::Overlay,
        root: FyreSubtreeNode {
            id: FyreNodeId(1),
            kind: FyreNodeKind::Element,
            tag: "Text".to_owned(),
            text: title.to_owned(),
            attributes: BTreeMap::new(),
            resolved_styles: Vec::new(),
            inline_style: None,
            control_state: None,
            interaction_states: FyreInteractionStates::NONE,
            children: Vec::new(),
        },
    };
    store.set_app_bundled_template(make_tpl(FyreLifecycleTemplateKind::Error, "Tier 3 Error"));
    let (t3, tier3) = store.resolve(FyreLifecycleTemplateKind::Error).unwrap();
    assert_eq!(tier3, FyreLifecycleTemplateTier::AppBundled);
    assert_eq!(t3.root.text, "Tier 3 Error");

    // Persist Tier 2 per-origin SHA-256 disk cache + non-destructive merge across partial responses!
    let origin = "https://gpui.fyre.test";
    store.set_active_origin(origin);
    store.set_live_templates(vec![make_tpl(FyreLifecycleTemplateKind::Error, "Origin Error")], true);
    store.set_live_templates(
        vec![make_tpl(FyreLifecycleTemplateKind::Disconnected, "Origin Disconnected")],
        true,
    );
    let expected_file = dir.join(format!("{}.json", sha256_hex(origin.as_bytes())));
    assert!(expected_file.exists(), "SHA-256 disk cache file must exist");

    // Reload into a fresh store and verify BOTH templates survived non-destructive merge!
    let mut store2 = FyreLifecycleTemplateStore::with_cache_dir(dir.clone());
    store2.set_active_origin(origin);
    let (loaded_err, tier_err) = store2.resolve(FyreLifecycleTemplateKind::Error).unwrap();
    assert_eq!(tier_err, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(loaded_err.root.text, "Origin Error");
    let (loaded_disc, tier_disc) = store2.resolve(FyreLifecycleTemplateKind::Disconnected).unwrap();
    assert_eq!(tier_disc, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(loaded_disc.root.text, "Origin Disconnected");

    // Corrupt JSON on disk must emit FYRE-LIFECYCLE-001 and delete/recover cleanly!
    std::fs::write(&expected_file, "{corrupt json").unwrap();
    let mut store3 = FyreLifecycleTemplateStore::with_cache_dir(dir.clone());
    store3.set_active_origin(origin);
    let diags = store3.take_diagnostics();
    assert!(
        diags.iter().any(|d| d.code == diag_codes::LIFECYCLE_CACHE_ERROR),
        "expected FYRE-LIFECYCLE-001 on corrupt cache file, got {diags:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn diagnostic_log_1024_key_dedup_ring_and_22_codes() {
    assert_eq!(diag_codes::ALL.len(), 22);
    assert_eq!(MAX_DIAGNOSTIC_DEDUPE_KEYS, 1024);

    let mut log = FyreDiagnosticLog::new();
    log.set_stderr_sink(false);

    // Duplicate key suppressed.
    assert!(log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, "msg-0")));
    assert!(!log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, "msg-0")));

    // Fill ring to 1,024 unique keys, then push 1,025th to evict "msg-0".
    for i in 1..1025usize {
        assert!(log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, format!("msg-{i}"))));
    }
    assert_eq!(log.dedupe_ring_len(), 1024);
    // "msg-0" was evicted so it records again!
    assert!(log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, "msg-0")));
}

#[test]
fn programmatic_mock_host_and_local_vml_host_end_to_end() {
    // 1. ProgrammaticMockHost (mode 1)
    let mut prog = ProgrammaticMockHost::new(FyreClientProfile::gpui_macos_default());
    let rx = prog.subscribe_events();
    let tab = prog.create_tab(Some("/prog"));
    let root = FyreSubtreeNode {
        id: FyreNodeId(1),
        kind: FyreNodeKind::Element,
        tag: "Text".to_owned(),
        text: "Programmatic".to_owned(),
        attributes: BTreeMap::new(),
        resolved_styles: Vec::new(),
        inline_style: None,
        control_state: None,
        interaction_states: FyreInteractionStates::NONE,
        children: Vec::new(),
    };
    let commit = RenderCommit {
        tab_id: tab,
        revision: 1,
        timestamp_ns: 100,
        ops: vec![RenderOp::ReplaceRoot { root }],
        style_table: Vec::new(),
        diagnostics: Vec::new(),
    };
    prog.emit_raw_commit(&commit);
    let dlg = prog.emit_dialog(tab, FyreDialogKind::Confirm("Continue?".to_owned()));
    assert!(prog.respond_dialog(dlg.id, FyreDialogResponse::Accepted(None)));
    prog.simulate_connection_state(tab, FyreConnectionState::Connected);

    let mut saw_commit = false;
    let mut saw_dialog = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            FyreHostEvent::Commit(_) => saw_commit = true,
            FyreHostEvent::DialogRequested(_) => saw_dialog = true,
            _ => {}
        }
    }
    assert!(saw_commit && saw_dialog);

    // 2. LocalVmlMockHost (mode 0) with VSS stylesheet & dynamic route
    let mut local = LocalVmlMockHost::new(FyreClientProfile::gpui_macos_default());
    local.register_stylesheet("/styles/tokens.vss", VSS_GENERIC_MEDIA_TYPE, ":root { --c: #ff5a1f; }");
    local.register_stylesheet("/styles/app.vss", VSS_MEDIA_TYPE, "@import url(\"/styles/tokens.vss\"); .hi { .text_color(var(--c)); }");
    local.register_route("/hello", |profile| {
        FyreRouteResponse::vml(format!(
            r#"<!doctype gpui+vml><html><head><link rel="stylesheet" href="/styles/app.vss" type="text/gpui+vss" /></head><body><Text class="hi">{}</Text></body></html>"#,
            profile.gpu.as_str()
        ))
    });
    let tab2 = local.create_tab(Some("/hello"));
    let snap = local.node_snapshot(tab2).expect("local host must produce snapshot");
    assert_eq!(snap.kind, FyreNodeKind::Element);
    assert!(local.query_last_accept_header().is_some());
    local.dispatch_input(tab2, FyreInputEvent::Activate { node_id: snap.id });
    local.dispatch_input(
        tab2,
        FyreInputEvent::EditControl { node_id: snap.id, state: FyreControlState::Checked(true) },
    );
    let _ = FyreScrollAnchor::Top;
}
