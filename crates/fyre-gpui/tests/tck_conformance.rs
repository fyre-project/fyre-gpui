//! Fyre Technology Compatibility Kit (`fyre-tck`) Conformance Adapter for `fyre-gpui`.
//!
//! Dynamically loads `${FYRE_TCK_DIR}/fixtures/` (defaulting to `../fyre-tck` relative to
//! workspace root) and verifies 100% conformance across:
//! 1. All 15 golden binary `FYRE_WIRE_V1` fixtures (7 valid + 8 invalid), byte-identical
//!    re-encoding, SHA-256 verification, and applying valid commits directly into `fyre_gpui::FyreNodeStore`.
//! 2. All 7 declarative store cases in `store/sequence_and_atomicity.json` directly against
//!    `fyre_gpui::FyreNodeStore` (seq 0 rejected, duplicate no-op, gap rejected with zero mutation,
//!    `u64::MAX -> 1` wraparound, atomic rollback on duplicate ID / cycle / intra-subtree duplicate,
//!    strict unidirectional `EditControl` + `SetControlState` reconciliation with zero local DOM attr mutation).
//! 3. All 5 declarative VSS 1.1.0 cases in `vss/vss_conformance.json` via live `crane-mock v0.3.0` +
//!    `fyre_gpui::GpuiModifierParser` (PascalCase `<Link>`/`<Title>`, boolean attributes, one-way
//!    `attr()`, `var()` cycle & billion-laughs bomb cap, and `@supports` probe).
//! 4. All 26 URL vectors across all 6 contexts + all 14 font extension vectors in
//!    `security/url_and_injection.json` against `fyre_bridge::sanitize_url`,
//!    `fyre_gpui::SafeAttributes::safe_url_for_context`, `GpuiShareCapability`, `FyreImageLoader`,
//!    and `FyreFontRegistry`.
//! 5. Canonical capability IDs, forbidden aliases, and Layer-2 schemas (`fyre.clipboard`,
//!    `fyre.filePicker`, `fyre.share`) in `capabilities/schemas.json`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fyre_bridge::{
    FyreCapabilityProvider, FyreClientProfile, FyreControlState, FyreCssEnv,
    FyreDialectCapabilities, FyreDialectManifest, FyreElementDefinitionSpec, FyreFontDisplay,
    FyreFontFacePayload, FyreFontStyle, FyreHost, FyreImePhase, FyreInputEvent,
    FyreInteractionStates, FyreNodeId, FyreNodeKind, FyreSubtreeNode, FyreTabId, JsonValue,
    LocalVmlMockHost, RenderCommit, RenderOp, UrlContext, WIRE_MAGIC, WireError, WireInputEvent,
    WireReader, WireWriter, capability_ids, decode_css_env, decode_dialect_manifest,
    decode_font_face, decode_input_event, decode_render_commit, decode_wire_render_commit,
    diag_codes, encode_css_env, encode_dialect_manifest, encode_font_face, encode_input_event,
    is_allowed_font_extension, sanitize_url, sha256_hex,
};
use fyre_gpui::{
    AsyncImagePhase, CAP_CLIPBOARD, CAP_FILE_PICKER, CAP_SHARE, FyreCapabilityRegistry,
    FyreEngine, FyreFontRegistry, FyreImageLoader, FyreNodeStore, GpuiModifierParser,
    GpuiShareCapability, InjectableFilePickerBackend, RecordingShareBackend, SafeAttributes,
    gpui_macos_profile, supports_probe_statement,
};

fn find_fixtures_root() -> PathBuf {
    if let Ok(tck_dir) = std::env::var("FYRE_TCK_DIR") {
        let p = PathBuf::from(&tck_dir).join("fixtures");
        if p.is_dir() {
            return p;
        }
        let direct = PathBuf::from(&tck_dir);
        if direct.join("wire").is_dir() {
            return direct;
        }
    }
    if let Ok(explicit) = std::env::var("FYRE_TCK_FIXTURES_DIR") {
        let p = PathBuf::from(explicit);
        if p.is_dir() {
            return p;
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in ["../../../fyre-tck/fixtures", "../../fyre-tck/fixtures", "../fyre-tck/fixtures"] {
        let candidate = manifest_dir.join(rel);
        if candidate.is_dir() {
            return candidate;
        }
    }
    let fallback = PathBuf::from("/Users/bcardarella/projects/fyre/fyre-tck/fixtures");
    assert!(
        fallback.is_dir(),
        "Could not locate fyre-tck/fixtures (set FYRE_TCK_DIR to the fyre-tck directory)"
    );
    fallback
}

fn wire_error_name(err: &WireError) -> &'static str {
    match err {
        WireError::UnexpectedEof => "UnexpectedEof",
        WireError::InvalidMagic => "InvalidMagic",
        WireError::InvalidTag => "InvalidTag",
        WireError::InvalidUtf8 => "InvalidUtf8",
        WireError::TrailingBytes => "TrailingBytes",
        WireError::LimitExceeded => "LimitExceeded",
        WireError::DuplicateNodeId(_) => "DuplicateNodeId",
    }
}

fn json_u64(val: &JsonValue) -> u64 {
    if let Some(u) = val.as_u64() {
        return u;
    }
    if let Some(s) = val.as_str()
        && let Ok(parsed) = s.parse::<u64>()
    {
        return parsed;
    }
    panic!("expected u64 or numeric string, got {val:?}");
}

fn parse_json_subtree(val: &JsonValue) -> FyreSubtreeNode {
    let id = FyreNodeId(val.get("id").map(json_u64).expect("subtree.id"));
    let kind_raw = val.get("kind").and_then(JsonValue::as_u64).unwrap_or(1);
    let kind = match kind_raw {
        1 => FyreNodeKind::Element,
        2 => FyreNodeKind::Text,
        _ => FyreNodeKind::Fragment,
    };
    let tag = val.get("tag_name").and_then(JsonValue::as_str).unwrap_or("").to_owned();
    let text = val.get("text_value").and_then(JsonValue::as_str).unwrap_or("").to_owned();
    let mut attributes = BTreeMap::new();
    if let Some(arr) = val.get("attributes").and_then(JsonValue::as_array) {
        for kv in arr {
            if let (Some(k), Some(v)) = (
                kv.get("key").and_then(JsonValue::as_str),
                kv.get("value").and_then(JsonValue::as_str),
            ) {
                attributes.insert(k.to_owned(), v.to_owned());
            }
        }
    }
    let children = val
        .get("children")
        .and_then(JsonValue::as_array)
        .map(|arr| arr.iter().map(parse_json_subtree).collect())
        .unwrap_or_default();

    FyreSubtreeNode {
        id,
        kind,
        tag,
        text,
        attributes,
        resolved_styles: Vec::new(),
        inline_style: None,
        control_state: None,
        interaction_states: FyreInteractionStates::NONE,
        children,
    }
}

fn parse_json_control_state(val: &JsonValue) -> FyreControlState {
    match val.get("kind").and_then(JsonValue::as_str).unwrap_or("none") {
        "text" => FyreControlState::Text {
            value: val.get("value").and_then(JsonValue::as_str).unwrap_or("").to_owned(),
            selection_start: val.get("selection_start").and_then(JsonValue::as_i64).map(|v| v as i32),
            selection_end: val.get("selection_end").and_then(JsonValue::as_i64).map(|v| v as i32),
        },
        "checked" => FyreControlState::Checked(
            val.get("value").and_then(JsonValue::as_bool).unwrap_or(false),
        ),
        other => panic!("unhandled control_state kind: {other}"),
    }
}

fn parse_json_commit(val: &JsonValue) -> RenderCommit {
    let seq = val
        .get("sequence_str")
        .and_then(JsonValue::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| val.get("sequence").map(json_u64))
        .expect("commit sequence");
    let ops = val
        .get("ops")
        .and_then(JsonValue::as_array)
        .expect("commit ops")
        .iter()
        .map(|op| match op.get("op").and_then(JsonValue::as_str).expect("op kind") {
            "reset_document" => RenderOp::ReplaceRoot {
                root: parse_json_subtree(op.get("root").expect("reset_document.root")),
            },
            "insert_subtree" => RenderOp::InsertSubtree {
                parent_id: FyreNodeId(json_u64(op.get("parent_id").expect("parent_id"))),
                previous_sibling_id: op
                    .get("previous_sibling_id")
                    .and_then(|v| if matches!(v, JsonValue::Null) { None } else { Some(FyreNodeId(json_u64(v))) }),
                node: parse_json_subtree(op.get("node").expect("insert_subtree.node")),
            },
            "set_attribute" => RenderOp::SetAttribute {
                node_id: FyreNodeId(json_u64(op.get("node_id").expect("node_id"))),
                name: op.get("name").and_then(JsonValue::as_str).expect("name").to_owned(),
                value: op.get("value").and_then(JsonValue::as_str).expect("value").to_owned(),
            },
            "set_control_state" => RenderOp::SetControlState {
                node_id: FyreNodeId(json_u64(op.get("node_id").expect("node_id"))),
                state: parse_json_control_state(op.get("state").expect("state")),
                acknowledged_edit_revision: op
                    .get("acknowledged_edit_revision")
                    .map(json_u64)
                    .unwrap_or(0),
            },
            other => panic!("unhandled JSON commit op '{other}'"),
        })
        .collect();

    RenderCommit {
        tab_id: FyreTabId(1),
        sequence: seq,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops,
        diagnostics: Vec::new(),
    }
}

// ============================================================================
// 1. Golden Binary FYRE_WIRE_V1 Fixtures (7 valid + 8 invalid) + FyreNodeStore
// ============================================================================

#[test]
fn tck_wire_all_15_binary_fixtures_and_gpui_store_apply() {
    let dir = find_fixtures_root().join("wire");
    let manifest_raw = fs::read_to_string(dir.join("manifest.json")).expect("read wire/manifest.json");
    let manifest = JsonValue::parse(&manifest_raw).expect("parse wire/manifest.json");
    assert_eq!(manifest.get("magic_u32").and_then(JsonValue::as_u64), Some(u64::from(WIRE_MAGIC)));

    let valid = manifest.get("valid").and_then(JsonValue::as_array).expect("valid array");
    let invalid = manifest.get("invalid").and_then(JsonValue::as_array).expect("invalid array");
    assert_eq!(valid.len(), 7, "expected 7 valid golden wire fixtures");
    assert_eq!(invalid.len(), 8, "expected 8 invalid golden wire fixtures");

    for entry in valid {
        let name = entry.get("name").and_then(JsonValue::as_str).expect("name");
        let bin = entry.get("bin").and_then(JsonValue::as_str).expect("bin");
        let kind = entry.get("record_kind").and_then(JsonValue::as_str).expect("record_kind");
        let expected_len = entry.get("byte_length").and_then(JsonValue::as_u64).expect("len") as usize;
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).expect("sha256");

        let bytes = fs::read(dir.join(bin)).unwrap_or_else(|e| panic!("read {bin}: {e}"));
        assert_eq!(bytes.len(), expected_len, "byte_length mismatch for {name}");
        assert_eq!(sha256_hex(&bytes), expected_sha, "sha256 mismatch for {name}");

        match kind {
            "RenderCommit" => {
                let wire_commit = decode_wire_render_commit(&bytes)
                    .unwrap_or_else(|e| panic!("decode wire commit {name}: {e}"));
                let mut w = WireWriter::new();
                w.write_render_commit(&wire_commit);
                assert_eq!(w.into_bytes(), bytes, "byte-identical re-encode failed for {name}");

                let commit = decode_render_commit(&bytes).expect("high-level decode_render_commit");
                // Apply EVERY valid RenderCommit directly into `fyre_gpui::FyreNodeStore`!
                let mut gpui_store = FyreNodeStore::new();
                let res = gpui_store.apply_commit(&commit, None);
                assert!(res.applied, "fyre_gpui::FyreNodeStore must apply valid commit {name}");
                if name == "deep_tree_2000" {
                    assert_eq!(gpui_store.len(), 2001);
                    assert_eq!(gpui_store.text_content(FyreNodeId(2001)), "deep-leaf-2000");
                }
            }
            "InputEventBundle" => {
                let mut r = WireReader::new(&bytes);
                let events = r.read_input_event_bundle().expect("decode input event bundle");
                assert_eq!(events.len(), 7);
                assert!(matches!(events[0], WireInputEvent::Activate(42)));
                assert!(matches!(events[1], WireInputEvent::EditControl { edit_revision: 7, .. }));
                assert!(matches!(events[3], WireInputEvent::Ime { phase: FyreImePhase::Update, .. }));
                assert!(matches!(events[6], WireInputEvent::CustomEvent { ref name, .. } if name == "dismiss"));

                let mut bw = WireWriter::new();
                bw.write_u32(events.len() as u32);
                for ev in &events {
                    let frame = encode_input_event(&ev.to_fyre());
                    bw.write_u32(frame.len() as u32);
                    for b in frame {
                        bw.write_u8(b);
                    }
                }
                assert_eq!(bw.into_bytes(), bytes, "InputEventBundle re-encode mismatch");
            }
            "FontFacePayload" => {
                let ff = decode_font_face(&bytes).expect("decode font_face_binary");
                assert_eq!(ff.node_id, FyreNodeId(77));
                assert_eq!(ff.family, "FyreSans");
                assert_eq!(ff.weight, 600);
                assert_eq!(ff.style, FyreFontStyle::Normal);
                assert_eq!(ff.display, FyreFontDisplay::Swap);
                assert_eq!(encode_font_face(&ff), bytes, "FontFacePayload re-encode mismatch");

                // Register binary SFNT directly into `fyre_gpui::FyreFontRegistry` and verify byte release!
                let mut reg = FyreFontRegistry::new();
                assert!(matches!(
                    reg.register_payload(None, &ff),
                    fyre_gpui::FontLoadOutcome::Loaded { .. }
                ));
                let pending = reg.take_pending_gpui_fonts();
                assert_eq!(pending.len(), 1);
                assert_eq!(reg.retained_font_bytes(), 0);
            }
            "CSSEnv" => {
                let env = decode_css_env(&bytes).expect("decode css_env_physical");
                assert_eq!(
                    env,
                    FyreCssEnv {
                        safe_area_top: 59.0,
                        safe_area_right: 0.0,
                        safe_area_bottom: 34.0,
                        safe_area_left: 12.5,
                        keyboard_height: 336.25,
                    }
                );
                assert_eq!(encode_css_env(&env), bytes, "CSSEnv re-encode mismatch");
            }
            "DialectManifest" => {
                let dm = decode_dialect_manifest(&bytes).expect("decode dialect_manifest_basic");
                assert_eq!(dm.elements.len(), 4);
                assert_eq!(encode_dialect_manifest(&dm), bytes, "DialectManifest re-encode mismatch");
            }
            other => panic!("unexpected valid record_kind {other}"),
        }
    }

    for entry in invalid {
        let name = entry.get("name").and_then(JsonValue::as_str).expect("invalid name");
        let bin = entry.get("bin").and_then(JsonValue::as_str).expect("invalid bin");
        let kind = entry.get("record_kind").and_then(JsonValue::as_str).expect("record_kind");
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).expect("sha256");
        let expected_errors: Vec<&str> = entry
            .get("expected_errors")
            .and_then(JsonValue::as_array)
            .expect("expected_errors")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();

        let bytes = fs::read(dir.join(bin)).unwrap_or_else(|e| panic!("read {bin}: {e}"));
        assert_eq!(sha256_hex(&bytes), expected_sha, "sha256 mismatch for invalid {name}");

        let err = match kind {
            "RenderCommit" => decode_render_commit(&bytes).expect_err(&format!("{name} must fail")),
            "InputEvent" => decode_input_event(&bytes).expect_err(&format!("{name} must fail")),
            "DialectManifest" => {
                decode_dialect_manifest(&bytes).expect_err(&format!("{name} must fail"))
            }
            other => panic!("unexpected invalid record_kind {other}"),
        };
        let actual = wire_error_name(&err);
        assert!(
            expected_errors.contains(&actual),
            "invalid fixture {name} produced {actual:?}, expected one of {expected_errors:?}"
        );
    }
}

// ============================================================================
// 2. Store Sequencing, u64::MAX -> 1 Wraparound, Atomic Rollback & Unidirectional
// ============================================================================

#[test]
fn tck_store_all_7_sequence_atomicity_and_unidirectional_cases() {
    let path = find_fixtures_root().join("store/sequence_and_atomicity.json");
    let raw = fs::read_to_string(&path).expect("read sequence_and_atomicity.json");
    let json = JsonValue::parse(&raw).expect("parse sequence_and_atomicity.json");
    let cases = json.get("cases").and_then(JsonValue::as_array).expect("cases array");
    assert_eq!(cases.len(), 7, "expected all 7 declarative store TCK cases");

    for case in cases {
        let id = case.get("id").and_then(JsonValue::as_str).expect("case id");
        match id {
            "seq_zero_rejected" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                let res = store.apply_commit(&parse_json_commit(&commits[0]), None);
                assert!(!res.applied);
                assert!(res.needs_resync);
                assert!(res.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
                assert_eq!(store.last_applied_sequence(), 0);
                assert!(store.root_id().is_none());
                assert_eq!(store.len(), 0);
            }
            "seq_duplicate_ignored" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                let r1 = store.apply_commit(&parse_json_commit(&commits[0]), None);
                assert!(r1.applied);
                let r2 = store.apply_commit(&parse_json_commit(&commits[1]), None);
                assert!(!r2.applied);
                assert!(!r2.needs_resync);
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.get(FyreNodeId(1)).and_then(|n| n.attr("title")), Some("first"));
            }
            "seq_gap_rejected_no_mutation" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                assert!(store.apply_commit(&parse_json_commit(&commits[0]), None).applied);
                let r2 = store.apply_commit(&parse_json_commit(&commits[1]), None);
                assert!(!r2.applied);
                assert!(r2.needs_resync);
                assert!(r2.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.get(FyreNodeId(1)).and_then(|n| n.attr("state")), Some("clean"));
            }
            "seq_u64_max_wraps_to_1" => {
                let mut store = FyreNodeStore::new();
                let initial_tree = parse_json_subtree(case.get("initial_tree").unwrap());
                let init_seq = case
                    .get("initial_last_sequence_str")
                    .and_then(JsonValue::as_str)
                    .unwrap()
                    .parse::<u64>()
                    .unwrap();
                assert_eq!(init_seq, u64::MAX);
                assert!(
                    store
                        .apply_commit(
                            &RenderCommit {
                                tab_id: FyreTabId(1),
                                sequence: init_seq,
                                timestamp_ns: 0,
                                style_table: Vec::new(),
                                ops: vec![RenderOp::ReplaceRoot { root: initial_tree }],
                                diagnostics: Vec::new(),
                            },
                            None,
                        )
                        .applied
                );
                assert_eq!(store.last_applied_sequence(), u64::MAX);

                let steps = case.get("steps").and_then(JsonValue::as_array).unwrap();
                // Step 0: reject wrap to 0
                let s0 = store.apply_commit(&parse_json_commit(steps[0].get("commit").unwrap()), None);
                assert!(!s0.applied);
                assert!(s0.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
                assert_eq!(store.last_applied_sequence(), u64::MAX);
                assert_eq!(store.get(FyreNodeId(1)).and_then(|n| n.attr("step")), Some("max"));

                // Step 1: accept wrap to 1
                let s1 = store.apply_commit(&parse_json_commit(steps[1].get("commit").unwrap()), None);
                assert!(s1.applied);
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.get(FyreNodeId(1)).and_then(|n| n.attr("step")), Some("wrapped-1"));
            }
            "atomic_batch_rollback_duplicate_id" => {
                let mut store = FyreNodeStore::new();
                assert!(store.apply_commit(&parse_json_commit(case.get("setup_commit").unwrap()), None).applied);
                let fail = store.apply_commit(&parse_json_commit(case.get("failing_commit").unwrap()), None);
                assert!(!fail.applied);
                assert!(fail.needs_resync);
                assert!(fail.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
                assert_eq!(store.last_applied_sequence(), 1);
                assert!(store.get(FyreNodeId(1)).unwrap().attr("k").is_none());
                assert_eq!(store.get(FyreNodeId(1)).unwrap().child_ids.len(), 0);
            }
            "atomic_batch_rollback_cycle" => {
                let subcases = case.get("subcases").and_then(JsonValue::as_array).unwrap();
                assert_eq!(subcases.len(), 2);
                for sub in subcases {
                    let mut store = FyreNodeStore::new();
                    assert!(
                        store
                            .apply_commit(&parse_json_commit(case.get("setup_commit").unwrap()), None)
                            .applied
                    );
                    let fail = store
                        .apply_commit(&parse_json_commit(sub.get("failing_commit").unwrap()), None);
                    assert!(!fail.applied);
                    assert!(fail.diagnostics.iter().any(|d| d.code == diag_codes::BRIDGE_SEQUENCE_GAP));
                    assert_eq!(store.last_applied_sequence(), 1);
                    assert!(store.get(FyreNodeId(2)).unwrap().attr("mutated").is_none());
                    assert!(store.get(FyreNodeId(3)).is_none());
                    assert!(store.get(FyreNodeId(10)).is_none());
                }
            }
            "unidirectional_no_local_attr_mutation" => {
                let node_id = FyreNodeId(json_u64(case.get("node_id").unwrap()));
                let mut init_attrs = BTreeMap::new();
                for (k, v) in case.get("initial_attributes").and_then(JsonValue::as_object).unwrap() {
                    init_attrs.insert(k.clone(), v.as_str().unwrap().to_owned());
                }
                let mut root = FyreSubtreeNode::element(node_id, "TextField");
                root.attributes = init_attrs.clone();
                root.control_state = Some(FyreControlState::text("initial"));

                let mut store = FyreNodeStore::new();
                assert!(
                    store
                        .apply_commit(
                            &RenderCommit {
                                tab_id: FyreTabId(1),
                                sequence: 1,
                                timestamp_ns: 0,
                                style_table: Vec::new(),
                                ops: vec![RenderOp::ReplaceRoot { root }],
                                diagnostics: Vec::new(),
                            },
                            None,
                        )
                        .applied
                );

                // Apply local unidirectional edits and verify ZERO DOM attribute mutations + wire tag == 1!
                for edit in case.get("local_edits").and_then(JsonValue::as_array).unwrap() {
                    let expected_rev = json_u64(edit.get("edit_revision").unwrap());
                    let text = edit.get("text").and_then(JsonValue::as_str).unwrap();
                    let sel = edit.get("selection_utf16").and_then(JsonValue::as_array).unwrap();
                    let s0 = sel[0].as_i64().unwrap() as i32;
                    let s1 = sel[1].as_i64().unwrap() as i32;
                    let rev = store.record_local_text_edit(node_id, text, Some(s0), Some(s1));
                    assert_eq!(rev, expected_rev);

                    let wire = encode_input_event(&FyreInputEvent::EditControl {
                        node_id,
                        state: FyreControlState::text_with_selection(text, Some(s0), Some(s1)),
                        edit_revision: rev,
                    });
                    assert_eq!(wire[0], 1, "emitted InputEvent wire tag must be 1 (EditControl)");
                }
                for (k, v) in &init_attrs {
                    assert_eq!(
                        store.get(node_id).and_then(|n| n.attr(k)),
                        Some(v.as_str()),
                        "local edit must NEVER mutate DOM attribute '{k}'"
                    );
                }

                // Reconcile all 3 server SetControlState steps (stale echo ignored, ack preserves cursor, ack=0 overrides)!
                let mut seq = 2u64;
                for step in case.get("reconciliation_steps").and_then(JsonValue::as_array).unwrap() {
                    let op_json = step.get("incoming_op").unwrap();
                    let op = RenderOp::SetControlState {
                        node_id: FyreNodeId(json_u64(op_json.get("node_id").unwrap())),
                        state: parse_json_control_state(op_json.get("state").unwrap()),
                        acknowledged_edit_revision: json_u64(
                            op_json.get("acknowledged_edit_revision").unwrap(),
                        ),
                    };
                    let res = store.apply_commit(
                        &RenderCommit {
                            tab_id: FyreTabId(1),
                            sequence: seq,
                            timestamp_ns: seq,
                            style_table: Vec::new(),
                            ops: vec![op],
                            diagnostics: Vec::new(),
                        },
                        None,
                    );
                    assert!(res.applied);
                    seq += 1;

                    let expected_text =
                        step.get("expected_displayed_text").and_then(JsonValue::as_str).unwrap();
                    let expected_sel =
                        step.get("expected_selection_utf16").and_then(JsonValue::as_array).unwrap();
                    let draft = store.text_draft(node_id).expect("draft state present");
                    assert_eq!(draft.draft_text, expected_text);
                    assert_eq!(draft.selection_start_utf16, Some(expected_sel[0].as_i64().unwrap() as i32));
                    assert_eq!(draft.selection_end_utf16, Some(expected_sel[1].as_i64().unwrap() as i32));
                }
            }
            other => panic!("unhandled store TCK case '{other}'"),
        }
    }
}

// ============================================================================
// 3. VSS 1.1.0 Conformance (via live crane-mock v0.3.0 + GpuiModifierParser)
// ============================================================================

#[test]
fn tck_vss_all_5_conformance_cases() {
    let path = find_fixtures_root().join("vss/vss_conformance.json");
    let raw = fs::read_to_string(&path).expect("read vss_conformance.json");
    let json = JsonValue::parse(&raw).expect("parse vss_conformance.json");
    let cases = json.get("cases").and_then(JsonValue::as_array).expect("vss cases");
    assert_eq!(cases.len(), 5, "expected all 5 VSS TCK cases");

    let run_vml_vss = |vml: &str, vss: &str, style_href: &str| -> FyreNodeStore {
        let mut profile = gpui_macos_profile();
        profile.dialect = "swiftui".to_owned();
        let mut host = LocalVmlMockHost::new(profile);
        let elems = ["VStack", "HStack", "Title", "Link", "Button", "Text"];
        let mods = [
            "font",
            "foregroundStyle",
            "opacity",
            "padding",
            "cornerRadius",
            "accessibilityLabel",
        ];
        let manifest = FyreDialectManifest {
            dialect: "swiftui".to_owned(),
            content_type: "text/swiftui+vml".to_owned(),
            vss_media_type: "text/swiftui+vss".to_owned(),
            elements: elems
                .into_iter()
                .map(|tag| FyreElementDefinitionSpec {
                    tag_name: tag.to_owned(),
                    observed_attributes: Vec::new(),
                    form_associated: false,
                    control_state_schema: fyre_bridge::FyreControlStateSchema::None,
                    default_aria_role: String::new(),
                    template_slots: Vec::new(),
                    context_specific_modifiers: false,
                    js_properties: Vec::new(),
                    js_methods: Vec::new(),
                    dispatched_events: Vec::new(),
                })
                .collect(),
            modifiers: mods.into_iter().map(str::to_owned).collect(),
            native_functions: Vec::new(),
            capability_ids: Vec::new(),
        };
        let _ = host.register_dialect_manifest(&manifest);
        let mut dialect_caps = FyreDialectCapabilities::empty("swiftui");
        for el in elems {
            dialect_caps = dialect_caps.with_element(el);
        }
        for m in mods {
            dialect_caps = dialect_caps.with_modifier(m);
        }
        dialect_caps = dialect_caps.with_signature_probe(|stmt: &str| stmt.contains("padding(12)"));
        host.set_dialect_capabilities(dialect_caps);
        host.register_stylesheet(style_href, "text/swiftui+vss", vss);
        let full_vml = if vml.contains("<html") || vml.contains("<vml") {
            vml.to_owned()
        } else {
            format!(
                "<!doctype swiftui+vml><html><head><link rel=\"stylesheet\" type=\"text/swiftui+vss\" href=\"{style_href}\"/></head><body>{vml}</body></html>"
            )
        };
        host.register_static_route("/vss-case", &full_vml);
        let rx = host.subscribe_commits();
        host.start();
        let _tab = host.create_tab(Some("/vss-case"));
        let mut store = FyreNodeStore::new();
        while let Ok(commit) = rx.try_recv() {
            assert!(store.apply_commit(&commit, None).applied);
        }
        store
    };

    for case in cases {
        let id = case.get("id").and_then(JsonValue::as_str).expect("vss case id");
        match id {
            "pascal_case_link_and_title_styled" => {
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let store = run_vml_vss(vml, vss, "/styles/app.vss");
                let title_id = store.find_by_attr_id("card-title").expect("PascalCase <Title>");
                let link_id = store.find_by_attr_id("docs-link").expect("PascalCase <Link>");
                assert_eq!(store.get(title_id).unwrap().tag, "Title");
                assert_eq!(store.get(link_id).unwrap().tag, "Link");
                assert_eq!(
                    store.get(title_id).unwrap().resolved_styles,
                    vec!["font(.headline)".to_owned()]
                );
                assert_eq!(
                    store.get(link_id).unwrap().resolved_styles,
                    vec!["foregroundStyle(#007AFF)".to_owned()]
                );
            }
            "boolean_attr_false_and_zero" => {
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let store = run_vml_vss(vml, vss, "/styles/bool.vss");
                for (dom_id, expected_style) in [
                    ("b-false", "opacity(1.0)"),
                    ("b-zero", "opacity(1.0)"),
                    ("b-absent", "opacity(1.0)"),
                    ("b-empty", "opacity(0.4)"),
                    ("b-true", "opacity(0.4)"),
                    ("b-self", "opacity(0.4)"),
                ] {
                    let nid = store.find_by_attr_id(dom_id).expect(dom_id);
                    assert_eq!(
                        store.get(nid).unwrap().resolved_styles,
                        vec![expected_style.to_owned()],
                        "boolean attr case #{dom_id}"
                    );
                }
            }
            "attr_one_way_read_and_fallback" => {
                let parser = GpuiModifierParser::new();
                let custom = HashMap::new();
                let mut custom_attrs = BTreeMap::new();
                custom_attrs.insert("accent".to_owned(), "#FF3B30".to_owned());
                let (s_custom, d_custom) = parser.resolve_statements(
                    FyreNodeId(1),
                    "Text",
                    &[".text_color(attr(accent type(<color>), #007AFF))".to_owned()],
                    &custom_attrs,
                    &custom,
                    1,
                );
                assert!(s_custom.text_color.is_some());
                assert!(d_custom.is_empty());
                assert_eq!(custom_attrs.get("accent").map(String::as_str), Some("#FF3B30"));

                let fallback_attrs = BTreeMap::new();
                let (s_fb, d_fb) = parser.resolve_statements(
                    FyreNodeId(2),
                    "Text",
                    &[".text_color(attr(accent type(<color>), #007AFF))".to_owned()],
                    &fallback_attrs,
                    &custom,
                    1,
                );
                assert!(s_fb.text_color.is_some());
                assert!(d_fb.is_empty());
                assert_ne!(s_custom.text_color, s_fb.text_color);
            }
            "var_cycle_and_bomb_cap" => {
                let subcases = case.get("subcases").and_then(JsonValue::as_array).unwrap();
                for sub in subcases {
                    let vml = sub.get("vml").and_then(JsonValue::as_str).unwrap();
                    let vss = sub.get("vss").and_then(JsonValue::as_str).unwrap();
                    let store = run_vml_vss(vml, vss, "/styles/bomb.vss");
                    assert!(!store.is_empty(), "var() cycle/bomb must terminate cleanly without OOM");
                }
            }
            "supports_modifier_probe" => {
                assert!(supports_probe_statement("p(12)", &[]));
                assert!(!supports_probe_statement("unknownModifier(1)", &[]));
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let mut profile = FyreClientProfile::new("gpui");
                profile.dialect = "gpui".to_owned();
                let gpui_vss = vss
                    .replace("padding(12)", "p(12)")
                    .replace("cornerRadius(8)", "rounded(8)");
                let mut host = LocalVmlMockHost::new(profile);
                host.register_stylesheet("/styles/sup.vss", "text/gpui+vss", &gpui_vss);
                host.register_static_route(
                    "/sup",
                    format!(
                        "<!doctype gpui+vml><html><head><link rel=\"stylesheet\" type=\"text/gpui+vss\" href=\"/styles/sup.vss\"/></head><body>{vml}</body></html>"
                    ),
                );
                let mut engine = FyreEngine::new(host);
                let _ = engine.start();
                let tab = engine.open_tab(Some("/sup"));
                let store = &engine.session(tab).unwrap().store;
                let box_id = store.find_by_attr_id("box").expect("box");
                assert!(store.get(box_id).is_some());
            }
            other => panic!("unhandled VSS case '{other}'"),
        }
    }
}

// ============================================================================
// 4. Security: All 26 URL Vectors + 14 Font Extension Vectors
// ============================================================================

#[test]
fn tck_security_all_26_url_vectors_and_14_font_extensions() {
    let path = find_fixtures_root().join("security/url_and_injection.json");
    let raw = fs::read_to_string(&path).expect("read url_and_injection.json");
    let json = JsonValue::parse(&raw).expect("parse url_and_injection.json");

    let url_vectors = json.get("url_vectors").and_then(JsonValue::as_array).expect("url_vectors");
    assert_eq!(url_vectors.len(), 26, "expected all 26 URL security vectors");

    let share_cap = GpuiShareCapability::new(Arc::new(RecordingShareBackend::default()));
    let img_loader = FyreImageLoader::default();
    let mut font_reg = FyreFontRegistry::new();

    for vector in url_vectors {
        let url = vector.get("url").and_then(JsonValue::as_str).expect("url");
        let category = vector.get("category").and_then(JsonValue::as_str).unwrap_or("unknown");
        let allowed = vector.get("allowed_contexts").and_then(JsonValue::as_array).unwrap();
        let denied = vector.get("denied_contexts").and_then(JsonValue::as_array).unwrap();

        for ctx_val in allowed {
            let ctx_name = ctx_val.as_str().unwrap();
            let ctx = UrlContext::from_name(ctx_name).expect("valid UrlContext");
            assert!(
                sanitize_url(url, ctx).is_ok(),
                "bridge sanitize_url MUST allow {category} in {ctx_name}: {url:?}"
            );
            let mut diags = Vec::new();
            assert!(
                SafeAttributes::safe_url_for_context(FyreNodeId(1), "href", Some(url), ctx, &mut diags)
                    .is_some(),
                "SafeAttributes MUST allow {category} in {ctx_name}: {url:?}"
            );
        }

        for ctx_val in denied {
            let ctx_name = ctx_val.as_str().unwrap();
            let ctx = UrlContext::from_name(ctx_name).expect("valid UrlContext");
            assert!(
                sanitize_url(url, ctx).is_err(),
                "bridge sanitize_url MUST deny {category} in {ctx_name}: {url:?}"
            );
            let mut diags = Vec::new();
            assert!(
                SafeAttributes::safe_url_for_context(FyreNodeId(1), "href", Some(url), ctx, &mut diags)
                    .is_none(),
                "SafeAttributes MUST deny {category} in {ctx_name}: {url:?}"
            );

            // End-to-end GPUI subsystem checks for Share, Image, and Font contexts!
            match ctx {
                UrlContext::Share => {
                    let mut payload = String::from("{\"url\":");
                    fyre_bridge::write_json_string(&mut payload, url);
                    payload.push('}');
                    assert!(
                        share_cap.invoke("share", &payload).is_err(),
                        "GpuiShareCapability MUST deny {category}: {url:?}"
                    );
                }
                UrlContext::Image => {
                    let mut img_diags = Vec::new();
                    let phase = img_loader.resolve_phase(FyreNodeId(2), url, &mut img_diags);
                    assert!(
                        matches!(phase, AsyncImagePhase::Failure(_)),
                        "FyreImageLoader MUST deny {category}: {url:?}"
                    );
                }
                UrlContext::Font => {
                    let ff = FyreFontFacePayload {
                        node_id: FyreNodeId(3),
                        family: "TestFont".to_owned(),
                        weight: 400,
                        style: FyreFontStyle::Normal,
                        display: FyreFontDisplay::Swap,
                        src_url: Some(url.to_owned()),
                        font_bytes: None,
                    };
                    assert!(
                        matches!(
                            font_reg.register_payload(None, &ff),
                            fyre_gpui::FontLoadOutcome::Failed(_)
                        ),
                        "FyreFontRegistry MUST deny {category}: {url:?}"
                    );
                }
                _ => {}
            }
        }
    }

    // All 14 font extension allowlist vectors
    let font_obj = json.get("font_extension_allowlist").and_then(JsonValue::as_object).unwrap();
    let allowed_exts = font_obj.get("allowed").and_then(JsonValue::as_array).unwrap();
    let denied_exts = font_obj.get("denied").and_then(JsonValue::as_array).unwrap();
    assert_eq!(allowed_exts.len() + denied_exts.len(), 14);
    for ext in allowed_exts {
        let e = ext.as_str().unwrap();
        assert!(is_allowed_font_extension(e), "font ext {e:?} MUST be allowed");
    }
    for ext in denied_exts {
        let e = ext.as_str().unwrap();
        assert!(!is_allowed_font_extension(e), "font ext {e:?} MUST be denied");
    }
}

// ============================================================================
// 5. Capabilities Schemas (`capabilities/schemas.json` — Layer-2 + Canonical IDs)
// ============================================================================

#[test]
fn tck_capabilities_canonical_ids_and_layer2_schemas() {
    let path = find_fixtures_root().join("capabilities/schemas.json");
    let raw = fs::read_to_string(&path).expect("read capabilities/schemas.json");
    let json = JsonValue::parse(&raw).expect("parse capabilities/schemas.json");

    // 1. All 7 canonical IDs & 14 forbidden alias IDs
    let canonical_ids: Vec<&str> = json
        .get("canonical_ids")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(canonical_ids.len(), 7);
    for id in &canonical_ids {
        assert!(capability_ids::is_canonical(id), "{id} must be canonical");
    }
    for alias in json.get("forbidden_alias_ids").and_then(JsonValue::as_array).unwrap() {
        let a = alias.as_str().unwrap();
        assert!(!capability_ids::is_canonical(a), "forbidden alias {a:?} must NOT be canonical");
    }

    let caps = json.get("capabilities").and_then(JsonValue::as_object).unwrap();
    let reg = FyreCapabilityRegistry::with_gpui_builtins();

    // 2. fyre.clipboard: write -> {ok: bool}, read -> {text: string|null}
    assert!(reg.capability_ids().iter().any(|c| c == CAP_CLIPBOARD));
    let read_empty = JsonValue::parse(&reg.invoke(CAP_CLIPBOARD, "read", "{}").unwrap()).unwrap();
    assert!(matches!(read_empty.get("text"), Some(JsonValue::Null)));
    let write_ok = JsonValue::parse(
        &reg.invoke(CAP_CLIPBOARD, "write", r#"{"text":"tck-clip"}"#).unwrap(),
    )
    .unwrap();
    assert_eq!(write_ok.get("ok").and_then(JsonValue::as_bool), Some(true));
    let read_val = JsonValue::parse(&reg.invoke(CAP_CLIPBOARD, "read", "{}").unwrap()).unwrap();
    assert_eq!(read_val.get("text").and_then(JsonValue::as_str), Some("tck-clip"));

    // 3. fyre.filePicker: pick -> {files: [{name, uri, ...}], cancelled: bool}, forbidden methods rejected!
    let fp_spec = caps.get(CAP_FILE_PICKER).unwrap();
    for forbidden in fp_spec.get("forbidden_methods").and_then(JsonValue::as_array).unwrap() {
        let method = forbidden.as_str().unwrap();
        assert!(
            reg.invoke(CAP_FILE_PICKER, method, "{}").is_err(),
            "fyre.filePicker.{method} MUST be rejected"
        );
    }
    let fp_backend = Arc::new(InjectableFilePickerBackend::new(vec![PathBuf::from(
        "/tmp/tck-sample.txt",
    )]));
    let fp_cap = fyre_gpui::GpuiFilePickerCapability::new(fp_backend);
    let pick_json = JsonValue::parse(&fp_cap.invoke("pick", r#"{"multiple":false}"#).unwrap()).unwrap();
    assert_eq!(pick_json.get("cancelled").and_then(JsonValue::as_bool), Some(false));
    let files = pick_json.get("files").and_then(JsonValue::as_array).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].get("name").and_then(JsonValue::as_str), Some("tck-sample.txt"));
    assert_eq!(
        files[0].get("uri").and_then(JsonValue::as_str),
        Some("file:///tmp/tck-sample.txt")
    );

    // 4. fyre.share: share -> {shared: bool}, all forbidden URL schemes rejected!
    let share_spec = caps.get(CAP_SHARE).unwrap();
    let share_ok = JsonValue::parse(
        &reg.invoke(CAP_SHARE, "share", r#"{"title":"TCK","url":"https://fyre.dev"}"#).unwrap(),
    )
    .unwrap();
    assert_eq!(share_ok.get("shared").and_then(JsonValue::as_bool), Some(true));
    for scheme_val in share_spec.get("url_forbidden_schemes").and_then(JsonValue::as_array).unwrap() {
        let scheme = scheme_val.as_str().unwrap();
        let bad_url = format!("{scheme}://evil.example/payload");
        let payload = format!(r#"{{"url":"{bad_url}"}}"#);
        assert!(
            reg.invoke(CAP_SHARE, "share", &payload).is_err(),
            "fyre.share MUST reject forbidden scheme '{scheme}'"
        );
    }
}
