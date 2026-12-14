//! Fyre Technology Compatibility Kit (`fyre-tck`) conformance test adapter for `fyre-gtk`.
//!
//! Dynamically loads every fixture from `${FYRE_TCK_DIR}/fixtures` (defaulting to `../fyre-tck`):
//! 1. `wire/*.bin` + `wire/manifest.json` (SHA-256 verification + all 7 valid + all 8 invalid wire frames)
//! 2. `store/sequence_and_atomicity.json` (all 7 store sequencing, wraparound, rollback & unidirectional cases)
//! 3. `security/url_and_injection.json` (all 26 URL vectors across all 6 contexts + font extension allowlist)
//! 4. `capabilities/schemas.json` (canonical IDs, forbidden aliases, Tier-A GTK capability JSON contracts)
//! 5. `vss/vss_conformance.json` (case-preserving Link/Title, boolean attrs, one-way attr(), var() cycle/bomb caps, @supports probe)

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use fyre_bridge::{
    DraftReconcileAction, FyreCapabilityProvider, FyreClientProfile, FyreControlState,
    FyreDialectCapabilities, FyreInputEvent, FyreNodeId, FyreNodeKind, FyreSubtreeNode, FyreTabId,
    FyreTextDraftState, JsonValue, LocalVmlParser, LocalVssEngine, RenderCommit, RenderOp,
    UrlContext, VssStylesheetSource, WireError, capability_ids, decode_css_env,
    decode_dialect_manifest, decode_font_face, decode_input_event, decode_input_event_bundle,
    decode_render_commit, encode_css_env, encode_dialect_manifest, encode_font_face,
    encode_input_event, encode_render_commit, sanitize_url, sha256_hex,
};
use fyre_gtk::{
    FyreFontRegistry, FyreNodeStore, GtkClipboardCapability, GtkFilePickerCapability,
    GtkHapticsCapability, GtkShareCapability, SafeAttributes,
};

fn tck_fixtures_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("FYRE_TCK_DIR") {
        let p = PathBuf::from(env_dir).join("fixtures");
        if p.is_dir() {
            return p;
        }
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in ["../../../fyre-tck/fixtures", "../../../../fyre-tck/fixtures"] {
        let candidate = manifest_dir.join(rel);
        if candidate.is_dir() {
            return candidate;
        }
    }
    panic!("Unable to locate fyre-tck fixtures directory; set FYRE_TCK_DIR");
}

fn read_json(path: &Path) -> JsonValue {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed reading {}: {e}", path.display()));
    JsonValue::parse(&raw)
        .unwrap_or_else(|e| panic!("failed parsing JSON {}: {e}", path.display()))
}

fn parse_url_context(name: &str) -> UrlContext {
    match name {
        "navigation" => UrlContext::Navigation,
        "link" => UrlContext::Link,
        "share" => UrlContext::Share,
        "image" => UrlContext::Image,
        "font" => UrlContext::Font,
        "deep_link" => UrlContext::DeepLink,
        other => panic!("unknown UrlContext in TCK fixture: {other}"),
    }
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

fn parse_u64_field(obj: &JsonValue, num_key: &str, str_key: &str) -> u64 {
    if let Some(s) = obj.get(str_key).and_then(JsonValue::as_str) {
        return s.parse::<u64>().expect("valid u64 string");
    }
    obj.get(num_key).and_then(JsonValue::as_u64).expect("valid u64 number")
}

fn json_to_subtree(v: &JsonValue) -> FyreSubtreeNode {
    let id = FyreNodeId(v.get("id").and_then(JsonValue::as_u64).expect("node id"));
    let kind_u8 = v.get("kind").and_then(JsonValue::as_u64).unwrap_or(1);
    let tag = v.get("tag_name").and_then(JsonValue::as_str).unwrap_or("").to_owned();
    let text = v.get("text_value").and_then(JsonValue::as_str).unwrap_or("").to_owned();
    let kind = match kind_u8 {
        2 => FyreNodeKind::Text,
        5 => FyreNodeKind::Fragment,
        _ => FyreNodeKind::Element,
    };
    let mut node = match kind {
        FyreNodeKind::Text => FyreSubtreeNode::text(id, text),
        FyreNodeKind::Fragment => FyreSubtreeNode::fragment(id, Vec::new()),
        FyreNodeKind::Element => FyreSubtreeNode::element(id, tag),
    };
    if let Some(attrs) = v.get("attributes").and_then(JsonValue::as_array) {
        for kv in attrs {
            let k = kv.get("key").and_then(JsonValue::as_str).unwrap_or("");
            let val = kv.get("value").and_then(JsonValue::as_str).unwrap_or("");
            node.attributes.insert(k.to_owned(), val.to_owned());
        }
    }
    if let Some(children) = v.get("children").and_then(JsonValue::as_array) {
        node.children = children.iter().map(json_to_subtree).collect();
    }
    node
}

fn json_to_control_state(v: &JsonValue) -> FyreControlState {
    match v.get("kind").and_then(JsonValue::as_str).unwrap_or("none") {
        "text" => FyreControlState::Text {
            value: v.get("value").and_then(JsonValue::as_str).unwrap_or("").to_owned(),
            selection_start: v
                .get("selection_start")
                .and_then(JsonValue::as_i64)
                .map(|n| i32::try_from(n).unwrap_or(0)),
            selection_end: v
                .get("selection_end")
                .and_then(JsonValue::as_i64)
                .map(|n| i32::try_from(n).unwrap_or(0)),
        },
        "checked" => FyreControlState::Checked(
            v.get("value").and_then(JsonValue::as_bool).unwrap_or(false),
        ),
        other => panic!("unhandled control state kind in TCK fixture: {other}"),
    }
}

fn json_to_op(v: &JsonValue) -> RenderOp {
    match v.get("op").and_then(JsonValue::as_str).expect("op kind") {
        "reset_document" => RenderOp::ReplaceRoot {
            root: json_to_subtree(v.get("root").expect("root")),
        },
        "set_attribute" => RenderOp::SetAttribute {
            node_id: FyreNodeId(v.get("node_id").and_then(JsonValue::as_u64).expect("node_id")),
            name: v.get("name").and_then(JsonValue::as_str).expect("name").to_owned(),
            value: v.get("value").and_then(JsonValue::as_str).expect("value").to_owned(),
        },
        "insert_subtree" => RenderOp::InsertSubtree {
            parent_id: FyreNodeId(v.get("parent_id").and_then(JsonValue::as_u64).expect("parent_id")),
            previous_sibling_id: v
                .get("previous_sibling_id")
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId),
            node: json_to_subtree(v.get("node").expect("node")),
        },
        "set_control_state" => RenderOp::SetControlState {
            node_id: FyreNodeId(v.get("node_id").and_then(JsonValue::as_u64).expect("node_id")),
            state: json_to_control_state(v.get("state").expect("state")),
            acknowledged_edit_revision: v
                .get("acknowledged_edit_revision")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0),
        },
        other => panic!("unhandled RenderOp in TCK fixture: {other}"),
    }
}

fn json_to_commit(v: &JsonValue) -> RenderCommit {
    let seq = parse_u64_field(v, "sequence", "sequence_str");
    let ops = v
        .get("ops")
        .and_then(JsonValue::as_array)
        .expect("ops")
        .iter()
        .map(json_to_op)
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
// 1. Wire Fixtures (`fixtures/wire/manifest.json` + all 15 `.bin` files)
// ============================================================================

#[test]
fn tck_wire_fixtures_valid_and_invalid() {
    let wire_dir = tck_fixtures_dir().join("wire");
    let manifest = read_json(&wire_dir.join("manifest.json"));

    let valid_entries = manifest.get("valid").and_then(JsonValue::as_array).expect("valid array");
    assert_eq!(valid_entries.len(), 7, "expected 7 valid wire fixtures");

    for entry in valid_entries {
        let name = entry.get("name").and_then(JsonValue::as_str).unwrap();
        let bin_name = entry.get("bin").and_then(JsonValue::as_str).unwrap();
        let kind = entry.get("record_kind").and_then(JsonValue::as_str).unwrap();
        let expected_len = entry.get("byte_length").and_then(JsonValue::as_u64).unwrap() as usize;
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).unwrap();
        let json_name = entry.get("json").and_then(JsonValue::as_str).unwrap();

        let raw = fs::read(wire_dir.join(bin_name)).expect("read wire bin");
        assert_eq!(raw.len(), expected_len, "length mismatch for {name}");
        assert_eq!(sha256_hex(&raw), expected_sha, "SHA-256 mismatch for {name}");
        let meta = read_json(&wire_dir.join(json_name));

        match kind {
            "RenderCommit" => {
                let commit = decode_render_commit(&raw)
                    .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
                let expected_seq = parse_u64_field(&meta, "sequence", "sequence_str");
                assert_eq!(commit.sequence, expected_seq, "sequence mismatch in {name}");
                // Verify re-encoding produces a valid decodable commit with identical semantics
                let reencoded = encode_render_commit(&commit);
                let redecoded = decode_render_commit(&reencoded)
                    .unwrap_or_else(|e| panic!("round-trip decode failed for {name}: {e}"));
                assert_eq!(redecoded.sequence, commit.sequence);
                assert_eq!(redecoded.ops.len(), commit.ops.len());
                if name == "deep_tree_2000" {
                    let mut store = FyreNodeStore::new();
                    let rep = store.apply_commit(&commit);
                    assert!(rep.applied, "2000-depth commit must apply iteratively");
                    assert!(store.node_count() >= 2_000);
                }
            }
            "InputEventBundle" => {
                let events = decode_input_event_bundle(&raw)
                    .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
                let expected_count = meta.get("count").and_then(JsonValue::as_u64).unwrap() as usize;
                assert_eq!(events.len(), expected_count);
                // Round-trip every individual input event
                for ev in &events {
                    let enc = encode_input_event(ev);
                    let dec = decode_input_event(&enc).expect("round-trip input event");
                    assert_eq!(&dec, ev);
                }
                assert!(matches!(events[0], FyreInputEvent::Activate { node_id: FyreNodeId(42) }));
                assert!(matches!(
                    events[1],
                    FyreInputEvent::EditControl {
                        node_id: FyreNodeId(4),
                        edit_revision: 7,
                        ..
                    }
                ));
                assert!(matches!(
                    events[6],
                    FyreInputEvent::CustomEvent { node_id: FyreNodeId(99), ref name, .. }
                    if name == "dismiss"
                ));
            }
            "FontFacePayload" => {
                let ff = decode_font_face(&raw)
                    .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
                assert_eq!(ff.node_id, FyreNodeId(77));
                assert_eq!(ff.family, "FyreSans");
                assert_eq!(ff.weight, 600);
                let bytes = ff.font_bytes.as_ref().expect("binary font_bytes");
                assert_eq!(bytes.len(), 20);
                assert!(std::str::from_utf8(bytes).is_err(), "raw binary non-UTF-8 bytes preserved");
                let reenc = encode_font_face(&ff);
                assert_eq!(reenc, raw, "FontFacePayload round-trip must be byte-identical");
            }
            "CSSEnv" => {
                let env = decode_css_env(&raw)
                    .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
                assert_eq!(env.safe_area_top, 59.0);
                assert_eq!(env.safe_area_right, 0.0);
                assert_eq!(env.safe_area_bottom, 34.0);
                assert_eq!(env.safe_area_left, 12.5);
                assert_eq!(env.keyboard_height, 336.25);
                assert_eq!(encode_css_env(&env), raw, "CSSEnv round-trip must be byte-identical");
            }
            "DialectManifest" => {
                let dm = decode_dialect_manifest(&raw)
                    .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
                assert_eq!(dm.dialect, "swiftui");
                assert_eq!(dm.elements.len(), 4);
                assert!(dm.elements.iter().any(|e| e.tag_name == "Link"));
                assert!(dm.elements.iter().any(|e| e.tag_name == "Title"));
                assert_eq!(
                    encode_dialect_manifest(&dm),
                    raw,
                    "DialectManifest round-trip must be byte-identical"
                );
            }
            other => panic!("unexpected valid wire record_kind: {other}"),
        }
    }

    let invalid_entries = manifest
        .get("invalid")
        .and_then(JsonValue::as_array)
        .expect("invalid array");
    assert_eq!(invalid_entries.len(), 8, "expected 8 invalid wire fixtures");

    for entry in invalid_entries {
        let name = entry.get("name").and_then(JsonValue::as_str).unwrap();
        let bin_name = entry.get("bin").and_then(JsonValue::as_str).unwrap();
        let kind = entry.get("record_kind").and_then(JsonValue::as_str).unwrap();
        let expected_sha = entry.get("sha256").and_then(JsonValue::as_str).unwrap();
        let expected_errors: Vec<&str> = entry
            .get("expected_errors")
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();

        let raw = fs::read(wire_dir.join(bin_name)).expect("read invalid wire bin");
        assert_eq!(sha256_hex(&raw), expected_sha, "SHA-256 mismatch for {name}");

        let err = match kind {
            "RenderCommit" => decode_render_commit(&raw).expect_err(&format!("{name} must fail")),
            "InputEvent" => decode_input_event(&raw).expect_err(&format!("{name} must fail")),
            other => panic!("unexpected invalid wire record_kind: {other}"),
        };
        let actual = wire_error_name(&err);
        assert!(
            expected_errors.contains(&actual),
            "invalid fixture {name}: got {actual}, expected one of {expected_errors:?}"
        );
    }
}

// ============================================================================
// 2. Store Sequence, Wraparound, Atomic Rollback & Unidirectional Draft State
// ============================================================================

#[test]
fn tck_store_sequence_and_atomicity() {
    let fixture = read_json(&tck_fixtures_dir().join("store/sequence_and_atomicity.json"));
    let cases = fixture.get("cases").and_then(JsonValue::as_array).expect("cases");
    assert_eq!(cases.len(), 7);

    for case in cases {
        let id = case.get("id").and_then(JsonValue::as_str).unwrap();
        match id {
            "seq_zero_rejected" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                let rep = store.apply_commit(&json_to_commit(&commits[0]));
                assert!(!rep.applied && rep.resync_required);
                assert_eq!(rep.diagnostics[0].code, "FYRE-BRIDGE-001");
                assert_eq!(store.last_applied_sequence(), 0);
                assert_eq!(store.root_id(), None);
                assert_eq!(store.node_count(), 0);
            }
            "seq_duplicate_ignored" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                let r1 = store.apply_commit(&json_to_commit(&commits[0]));
                assert!(r1.applied);
                let r2 = store.apply_commit(&json_to_commit(&commits[1]));
                assert!(!r2.applied && !r2.resync_required);
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.node(FyreNodeId(1)).unwrap().attr("title"), Some("first"));
            }
            "seq_gap_rejected_no_mutation" => {
                let mut store = FyreNodeStore::new();
                let commits = case.get("commits").and_then(JsonValue::as_array).unwrap();
                assert!(store.apply_commit(&json_to_commit(&commits[0])).applied);
                let r2 = store.apply_commit(&json_to_commit(&commits[1]));
                assert!(!r2.applied && r2.resync_required);
                assert_eq!(r2.diagnostics[0].code, "FYRE-BRIDGE-001");
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.node(FyreNodeId(1)).unwrap().attr("state"), Some("clean"));
            }
            "seq_u64_max_wraps_to_1" => {
                let mut store = FyreNodeStore::new();
                let init_seq = parse_u64_field(case, "initial_last_sequence", "initial_last_sequence_str");
                let init_tree = json_to_subtree(case.get("initial_tree").unwrap());
                assert!(
                    store
                        .apply_commit(&RenderCommit {
                            tab_id: FyreTabId(1),
                            sequence: init_seq,
                            timestamp_ns: 0,
                            style_table: Vec::new(),
                            ops: vec![RenderOp::ReplaceRoot { root: init_tree }],
                            diagnostics: Vec::new(),
                        })
                        .applied
                );
                let steps = case.get("steps").and_then(JsonValue::as_array).unwrap();
                // Step 0: reject wrap to 0
                let r0 = store.apply_commit(&json_to_commit(steps[0].get("commit").unwrap()));
                assert!(!r0.applied && r0.resync_required);
                assert_eq!(r0.diagnostics[0].code, "FYRE-BRIDGE-001");
                assert_eq!(store.last_applied_sequence(), u64::MAX);
                assert_eq!(store.node(FyreNodeId(1)).unwrap().attr("step"), Some("max"));
                // Step 1: accept wrap to 1
                let r1 = store.apply_commit(&json_to_commit(steps[1].get("commit").unwrap()));
                assert!(r1.applied);
                assert_eq!(store.last_applied_sequence(), 1);
                assert_eq!(store.node(FyreNodeId(1)).unwrap().attr("step"), Some("wrapped-1"));
            }
            "atomic_batch_rollback_duplicate_id" => {
                let mut store = FyreNodeStore::new();
                assert!(store.apply_commit(&json_to_commit(case.get("setup_commit").unwrap())).applied);
                let fail = store.apply_commit(&json_to_commit(case.get("failing_commit").unwrap()));
                assert!(!fail.applied && fail.resync_required);
                assert_eq!(fail.diagnostics[0].code, "FYRE-BRIDGE-001");
                assert_eq!(store.last_applied_sequence(), 1);
                let n1 = store.node(FyreNodeId(1)).unwrap();
                assert!(n1.attr("k").is_none());
                assert_eq!(n1.child_ids.len(), 0);
            }
            "atomic_batch_rollback_cycle" => {
                let setup = json_to_commit(case.get("setup_commit").unwrap());
                let subcases = case.get("subcases").and_then(JsonValue::as_array).unwrap();
                for sub in subcases {
                    let mut store = FyreNodeStore::new();
                    assert!(store.apply_commit(&setup).applied);
                    let fail = store.apply_commit(&json_to_commit(sub.get("failing_commit").unwrap()));
                    assert!(!fail.applied && fail.resync_required);
                    assert_eq!(fail.diagnostics[0].code, "FYRE-BRIDGE-001");
                    assert_eq!(store.last_applied_sequence(), 1);
                    assert!(store.node(FyreNodeId(2)).unwrap().attr("mutated").is_none());
                    assert!(store.node(FyreNodeId(3)).is_none());
                    assert!(store.node(FyreNodeId(10)).is_none());
                }
            }
            "unidirectional_no_local_attr_mutation" => {
                let node_id = FyreNodeId(case.get("node_id").and_then(JsonValue::as_u64).unwrap());
                let mut store = FyreNodeStore::new();
                let mut root = FyreSubtreeNode::element(node_id, "TextField");
                for (k, v) in case.get("initial_attributes").and_then(JsonValue::as_object).unwrap() {
                    root.attributes.insert(k.clone(), v.as_str().unwrap().to_owned());
                }
                assert!(
                    store
                        .apply_commit(&RenderCommit {
                            tab_id: FyreTabId(1),
                            sequence: 1,
                            timestamp_ns: 0,
                            style_table: Vec::new(),
                            ops: vec![RenderOp::ReplaceRoot { root }],
                            diagnostics: Vec::new(),
                        })
                        .applied
                );

                let mut draft = FyreTextDraftState::new("initial");
                let mut emitted_tags = Vec::new();
                for edit in case.get("local_edits").and_then(JsonValue::as_array).unwrap() {
                    let expected_rev = edit.get("edit_revision").and_then(JsonValue::as_u64).unwrap();
                    let text = edit.get("text").and_then(JsonValue::as_str).unwrap().to_owned();
                    let sel = edit.get("selection_utf16").and_then(JsonValue::as_array).unwrap();
                    let s0 = i32::try_from(sel[0].as_i64().unwrap()).unwrap();
                    let s1 = i32::try_from(sel[1].as_i64().unwrap()).unwrap();
                    let rev = draft.record_local_edit(text.clone(), Some(s0), Some(s1));
                    assert_eq!(rev, expected_rev);
                    let ev = FyreInputEvent::EditControl {
                        node_id,
                        state: FyreControlState::Text {
                            value: text,
                            selection_start: Some(s0),
                            selection_end: Some(s1),
                        },
                        edit_revision: rev,
                    };
                    let wire = encode_input_event(&ev);
                    emitted_tags.push(wire[0]);
                }
                assert_eq!(emitted_tags, vec![1, 1]);
                // DOM attributes MUST remain completely untouched after local edits!
                assert_eq!(store.node(node_id).unwrap().attr("value"), Some("initial"));
                assert_eq!(store.node(node_id).unwrap().attr("data-open"), Some("false"));

                let steps = case.get("reconciliation_steps").and_then(JsonValue::as_array).unwrap();
                for (idx, step) in steps.iter().enumerate() {
                    let name = step.get("name").and_then(JsonValue::as_str).unwrap();
                    let op = json_to_op(step.get("incoming_op").unwrap());
                    let RenderOp::SetControlState { state, acknowledged_edit_revision, .. } = op else {
                        panic!("expected SetControlState");
                    };
                    let action = draft.reconcile_server_state(&state, acknowledged_edit_revision);
                    match idx {
                        0 => assert_eq!(action, DraftReconcileAction::IgnoreStaleEcho, "{name}"),
                        1 => assert_eq!(action, DraftReconcileAction::PreserveCursorAndIme, "{name}"),
                        2 => assert_eq!(action, DraftReconcileAction::ApplyAuthoritative, "{name}"),
                        _ => unreachable!(),
                    }
                    let exp_text = step.get("expected_displayed_text").and_then(JsonValue::as_str).unwrap();
                    let exp_sel = step.get("expected_selection_utf16").and_then(JsonValue::as_array).unwrap();
                    assert_eq!(draft.draft_text, exp_text, "{name}");
                    assert_eq!(draft.selection_start_utf16, Some(i32::try_from(exp_sel[0].as_i64().unwrap()).unwrap()));
                    assert_eq!(draft.selection_end_utf16, Some(i32::try_from(exp_sel[1].as_i64().unwrap()).unwrap()));
                }
            }
            other => panic!("unexpected store TCK case: {other}"),
        }
    }
}

// ============================================================================
// 3. Security URL Matrix (26 Vectors x 6 Contexts) + Font Extension Allowlist
// ============================================================================

#[test]
fn tck_security_url_and_font_extension_allowlist() {
    let fixture = read_json(&tck_fixtures_dir().join("security/url_and_injection.json"));
    let vectors = fixture.get("url_vectors").and_then(JsonValue::as_array).expect("url_vectors");
    assert_eq!(vectors.len(), 26, "expected all 26 URL security vectors");

    for vec_entry in vectors {
        let url = vec_entry.get("url").and_then(JsonValue::as_str).unwrap();
        let cat = vec_entry.get("category").and_then(JsonValue::as_str).unwrap();
        let mut attrs = BTreeMap::new();
        attrs.insert("href".to_owned(), url.to_owned());
        let safe = SafeAttributes::new(&attrs, Some(FyreNodeId(1)));

        for ctx_val in vec_entry.get("allowed_contexts").and_then(JsonValue::as_array).unwrap() {
            let ctx_str = ctx_val.as_str().unwrap();
            let ctx = parse_url_context(ctx_str);
            assert!(
                sanitize_url(url, ctx).is_ok(),
                "vector '{cat}' ({url:?}) MUST be ALLOWED in context '{ctx_str}'"
            );
            let mut diags = Vec::new();
            assert!(
                safe.safe_url_for_context("href", ctx, &mut diags).is_some(),
                "SafeAttributes MUST allow '{cat}' ({url:?}) in context '{ctx_str}'"
            );
            assert!(diags.is_empty());
        }

        for ctx_val in vec_entry.get("denied_contexts").and_then(JsonValue::as_array).unwrap() {
            let ctx_str = ctx_val.as_str().unwrap();
            let ctx = parse_url_context(ctx_str);
            assert!(
                sanitize_url(url, ctx).is_err(),
                "vector '{cat}' ({url:?}) MUST be DENIED in context '{ctx_str}'"
            );
            let mut diags = Vec::new();
            assert!(
                safe.safe_url_for_context("href", ctx, &mut diags).is_none(),
                "SafeAttributes MUST deny '{cat}' ({url:?}) in context '{ctx_str}'"
            );
            assert!(!diags.is_empty());
        }
    }

    let font_list = fixture.get("font_extension_allowlist").expect("font_extension_allowlist");
    for ok_ext in font_list.get("allowed").and_then(JsonValue::as_array).unwrap() {
        let ext = ok_ext.as_str().unwrap();
        assert!(
            FyreFontRegistry::validate_extension(ext).is_ok(),
            "allowed font extension '{ext}' must pass"
        );
    }
    for bad_ext in font_list.get("denied").and_then(JsonValue::as_array).unwrap() {
        let ext = bad_ext.as_str().unwrap();
        assert!(
            FyreFontRegistry::validate_extension(ext).is_err(),
            "denied font extension '{ext:?}' must fail"
        );
    }
}

// ============================================================================
// 4. Canonical 7 Capabilities Contract (`fixtures/capabilities/schemas.json`)
// ============================================================================

#[test]
fn tck_capabilities_schemas() {
    let fixture = read_json(&tck_fixtures_dir().join("capabilities/schemas.json"));

    let canonical_ids: Vec<&str> = fixture
        .get("canonical_ids")
        .and_then(JsonValue::as_array)
        .unwrap()
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    assert_eq!(canonical_ids.len(), 7);
    for id in &canonical_ids {
        assert!(capability_ids::is_canonical(id), "{id} must be canonical");
        assert!(capability_ids::ALL_CANONICAL.contains(id));
    }

    for alias in fixture.get("forbidden_alias_ids").and_then(JsonValue::as_array).unwrap() {
        let a = alias.as_str().unwrap();
        assert!(!capability_ids::is_canonical(a), "forbidden alias '{a}' must be rejected");
    }

    let caps = fixture.get("capabilities").unwrap();

    // 1. fyre.clipboard
    let clip = GtkClipboardCapability::in_memory();
    assert_eq!(clip.capability_id(), "fyre.clipboard");
    let w_resp = JsonValue::parse(&clip.invoke("write", r#"{"text":"tck-clip"}"#).unwrap()).unwrap();
    assert_eq!(w_resp.get("ok").and_then(JsonValue::as_bool), Some(true));
    let r_resp = JsonValue::parse(&clip.invoke("read", "{}").unwrap()).unwrap();
    assert_eq!(r_resp.get("text").and_then(JsonValue::as_str), Some("tck-clip"));

    // 2. fyre.filePicker (including ALL forbidden_methods!)
    let picker = GtkFilePickerCapability::with_handler(|_| Ok(vec![PathBuf::from("/tmp/tck.vml")]));
    assert_eq!(picker.capability_id(), "fyre.filePicker");
    let p_resp = JsonValue::parse(&picker.invoke("pick", r#"{"multiple":false}"#).unwrap()).unwrap();
    assert_eq!(p_resp.get("cancelled").and_then(JsonValue::as_bool), Some(false));
    let files = p_resp.get("files").and_then(JsonValue::as_array).unwrap();
    assert_eq!(files.len(), 1);
    assert!(files[0].get("name").and_then(JsonValue::as_str).is_some());
    assert!(files[0].get("uri").and_then(JsonValue::as_str).is_some());
    for forbidden in caps
        .get("fyre.filePicker")
        .unwrap()
        .get("forbidden_methods")
        .and_then(JsonValue::as_array)
        .unwrap()
    {
        let m = forbidden.as_str().unwrap();
        assert!(
            picker.invoke(m, "{}").is_err(),
            "fyre.filePicker must reject forbidden method '{m}'"
        );
    }

    // 3. fyre.share (including ALL url_forbidden_schemes!)
    let share = GtkShareCapability::with_handler(|_| Ok(()));
    assert_eq!(share.capability_id(), "fyre.share");
    let s_resp =
        JsonValue::parse(&share.invoke("share", r#"{"title":"TCK","url":"https://fyre.dev"}"#).unwrap())
            .unwrap();
    assert_eq!(s_resp.get("shared").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(s_resp.get("cancelled").and_then(JsonValue::as_bool), Some(false));
    for bad_scheme in caps
        .get("fyre.share")
        .unwrap()
        .get("url_forbidden_schemes")
        .and_then(JsonValue::as_array)
        .unwrap()
    {
        let sc = bad_scheme.as_str().unwrap();
        let bad_args = format!(r#"{{"url":"{sc}://evil/payload"}}"#);
        assert!(
            share.invoke("share", &bad_args).is_err(),
            "fyre.share must reject forbidden scheme '{sc}'"
        );
    }

    // 4. fyre.haptics (all 7 allowed_styles!)
    let haptics = GtkHapticsCapability::new();
    assert_eq!(haptics.capability_id(), "fyre.haptics");
    for st in caps
        .get("fyre.haptics")
        .unwrap()
        .get("methods")
        .unwrap()
        .get("trigger")
        .unwrap()
        .get("allowed_styles")
        .and_then(JsonValue::as_array)
        .unwrap()
    {
        let s = st.as_str().unwrap();
        let h_resp = JsonValue::parse(&haptics.invoke("trigger", &format!(r#"{{"style":"{s}"}}"#)).unwrap())
            .unwrap();
        assert!(h_resp.get("ok").and_then(JsonValue::as_bool).is_some());
    }
    assert!(haptics.invoke("trigger", r#"{"style":"invalid"}"#).is_err());
}

// ============================================================================
// 5. VSS Conformance Suite (`fixtures/vss/vss_conformance.json`)
// ============================================================================

fn collect_ids_by_xml_id(root: &FyreSubtreeNode, out: &mut HashMap<String, FyreNodeId>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if let Some(xml_id) = node.attr("id") {
            out.insert(xml_id.to_owned(), node.id);
        }
        for child in &node.children {
            stack.push(child);
        }
    }
}

fn collect_element_tags(root: &FyreSubtreeNode, out: &mut Vec<String>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind == FyreNodeKind::Element {
            out.push(node.tag.clone());
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
}

#[test]
fn tck_vss_conformance() {
    let fixture = read_json(&tck_fixtures_dir().join("vss/vss_conformance.json"));
    let cases = fixture.get("cases").and_then(JsonValue::as_array).expect("cases");
    assert_eq!(cases.len(), 5);

    for case in cases {
        let id = case.get("id").and_then(JsonValue::as_str).unwrap();
        match id {
            "pascal_case_link_and_title_styled" => {
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let expected = case.get("expected").unwrap();

                let parsed = LocalVmlParser::parse(vml).expect("parse vml");
                assert_eq!(
                    parsed.head.title.as_deref(),
                    expected.get("envelope_title").and_then(JsonValue::as_str)
                );
                let hrefs: Vec<&str> = parsed
                    .head
                    .stylesheet_links
                    .iter()
                    .map(|l| l.href.as_str())
                    .collect();
                assert_eq!(hrefs, vec!["/styles/app.vss"]);

                let mut tags = Vec::new();
                collect_element_tags(&parsed.root, &mut tags);
                for req_tag in expected
                    .get("body_elements_present")
                    .and_then(JsonValue::as_array)
                    .unwrap()
                {
                    assert!(tags.iter().any(|t| t == req_tag.as_str().unwrap()));
                }

                let compiled = LocalVssEngine::compile(
                    &[VssStylesheetSource::new(vss).with_content_type("text/swiftui+vss")],
                    "swiftui",
                    None,
                );
                let profile = FyreClientProfile::new("swiftui");
                let caps = FyreDialectCapabilities::empty("swiftui");
                let resolved = LocalVssEngine::resolve(&parsed.root, &compiled, &profile, &caps);
                let mut id_map = HashMap::new();
                collect_ids_by_xml_id(&parsed.root, &mut id_map);
                for (xml_id, exp_list) in expected
                    .get("resolved_styles_by_id")
                    .and_then(JsonValue::as_object)
                    .unwrap()
                {
                    let nid = id_map[xml_id];
                    let actual = resolved.resolved_by_node.get(&nid).cloned().unwrap_or_default();
                    let exp: Vec<String> = exp_list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    assert_eq!(actual, exp, "case {id} node #{xml_id}");
                }
            }
            "boolean_attr_false_and_zero" | "attr_one_way_read_and_fallback" => {
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let expected = case.get("expected").unwrap();

                let parsed = LocalVmlParser::parse(vml).expect("parse vml");
                let before_attrs = parsed.root.clone();
                let compiled = LocalVssEngine::compile(
                    &[VssStylesheetSource::new(vss)],
                    "gtk",
                    None,
                );
                let profile = FyreClientProfile::new("gtk");
                let caps = FyreDialectCapabilities::empty("gtk");
                let resolved = LocalVssEngine::resolve(&parsed.root, &compiled, &profile, &caps);
                assert_eq!(parsed.root, before_attrs, "VSS resolve must NEVER mutate DOM attributes");

                let mut id_map = HashMap::new();
                collect_ids_by_xml_id(&parsed.root, &mut id_map);
                for (xml_id, exp_list) in expected
                    .get("resolved_styles_by_id")
                    .and_then(JsonValue::as_object)
                    .unwrap()
                {
                    let nid = id_map[xml_id];
                    let actual = resolved.resolved_by_node.get(&nid).cloned().unwrap_or_default();
                    let exp: Vec<String> = exp_list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    assert_eq!(actual, exp, "case {id} node #{xml_id}");
                }
            }
            "var_cycle_and_bomb_cap" => {
                for sub in case.get("subcases").and_then(JsonValue::as_array).unwrap() {
                    let sub_name = sub.get("name").and_then(JsonValue::as_str).unwrap();
                    let vml = sub.get("vml").and_then(JsonValue::as_str).unwrap();
                    let vss = sub.get("vss").and_then(JsonValue::as_str).unwrap();
                    let expected = sub.get("expected").unwrap();

                    let parsed = LocalVmlParser::parse(vml).expect("parse vml");
                    let compiled = LocalVssEngine::compile(&[VssStylesheetSource::new(vss)], "gtk", None);
                    let profile = FyreClientProfile::new("gtk");
                    let caps = FyreDialectCapabilities::empty("gtk");
                    let resolved = LocalVssEngine::resolve(&parsed.root, &compiled, &profile, &caps);

                    let mut id_map = HashMap::new();
                    collect_ids_by_xml_id(&parsed.root, &mut id_map);
                    for (xml_id, exp_list) in expected
                        .get("resolved_styles_by_id")
                        .and_then(JsonValue::as_object)
                        .unwrap()
                    {
                        let nid = id_map[xml_id];
                        let actual = resolved.resolved_by_node.get(&nid).cloned().unwrap_or_default();
                        let exp: Vec<String> = exp_list
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|v| v.as_str().unwrap().to_owned())
                            .collect();
                        assert_eq!(actual, exp, "subcase {sub_name} node #{xml_id}");
                    }
                    assert!(
                        !resolved.diagnostics.is_empty() || !compiled.diagnostics.is_empty(),
                        "subcase {sub_name} expected diagnostic for var() cycle/bomb"
                    );
                }
            }
            "supports_modifier_probe" => {
                let dialect = case.get("dialect").and_then(JsonValue::as_str).unwrap();
                let vml = case.get("vml").and_then(JsonValue::as_str).unwrap();
                let vss = case.get("vss").and_then(JsonValue::as_str).unwrap();
                let caps_json = case.get("capabilities").unwrap();
                let expected = case.get("expected").unwrap();

                let els: Vec<String> = caps_json
                    .get("supported_elements")
                    .and_then(JsonValue::as_array)
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
                let mods: Vec<String> = caps_json
                    .get("supported_modifiers")
                    .and_then(JsonValue::as_array)
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
                let mut probe_map = HashMap::new();
                for (k, v) in caps_json
                    .get("probe_responses")
                    .and_then(JsonValue::as_object)
                    .unwrap()
                {
                    probe_map.insert(k.clone(), v.as_bool().unwrap());
                }
                let caps = FyreDialectCapabilities::new(dialect, els, mods)
                    .with_signature_probe(move |sig| probe_map.get(sig.trim()).copied().unwrap_or(false));

                let parsed = LocalVmlParser::parse(vml).expect("parse vml");
                let compiled = LocalVssEngine::compile(
                    &[VssStylesheetSource::new(vss).with_content_type(format!("text/{dialect}+vss"))],
                    dialect,
                    None,
                );
                let profile = FyreClientProfile::new(dialect);
                let resolved = LocalVssEngine::resolve(&parsed.root, &compiled, &profile, &caps);

                let mut id_map = HashMap::new();
                collect_ids_by_xml_id(&parsed.root, &mut id_map);
                for (xml_id, exp_list) in expected
                    .get("resolved_styles_by_id")
                    .and_then(JsonValue::as_object)
                    .unwrap()
                {
                    let nid = id_map[xml_id];
                    let actual = resolved.resolved_by_node.get(&nid).cloned().unwrap_or_default();
                    let exp: Vec<String> = exp_list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap().to_owned())
                        .collect();
                    assert_eq!(actual, exp, "case {id} node #{xml_id}");
                }
            }
            other => panic!("unexpected VSS TCK case: {other}"),
        }
    }
}
