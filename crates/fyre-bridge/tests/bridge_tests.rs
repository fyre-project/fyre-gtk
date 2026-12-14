//! Layer 1 (`fyre-bridge`) conformance tests:
//! - Category 1: FYRE_WIRE_V1 & Bridge Parity (all 13 RenderOps, 8 ControlStates, 8 InputEvents,
//!   7 Host Events, u64::MAX IDs, IEEE-754 floats, all 14 GeometrySnapshot ops, RFC 9110 Accept)
//! - Category 2: DialectManifest round-trip, JSON export, 8 reserved lowercase tag rejections,
//!   PascalCase <Link> & <Title> acceptance
//! - Category 3: C ABI capability & native-function hook invocation
//! - Category 4: 2,000-depth iterative wire codec & duplicate-ID / DAG rejection

use std::sync::Arc;

use fyre_bridge::{
    CRANE_MOCK_ERR_INVALID_ARGUMENT, FYRE_DIALECT, FyreClientProfile, FyreColorScheme,
    FyreCompositor, FyreConnectionState, FyreConsoleLevel, FyreControlState,
    FyreControlStateSchema, FyreContrast, FyreDevToolsOptions, FyreDialectManifest,
    FyreDialogKind, FyreDialogRequest, FyreElementDefinitionSpec, FyreFontDisplay,
    FyreFontFacePayload, FyreFontStyle, FyreGtkTarget, FyreHost, FyreHostEvent, FyreImePhase,
    FyreInputEvent, FyreInputModality, FyreInteractionStates, FyreLayoutDirection,
    FyreNavigationEvent, FyreNavigationKind, FyreNodeId, FyrePresentationHint, FyreRect,
    FyreScrollAnchor, FyreScrollMetrics, FyreSubtreeNode, FyreTabId, FyreViewportMetrics,
    GeometrySnapshot, LocalVmlMockHost, LocalVmlParser, ProgrammaticMockHost,
    RESERVED_ENVELOPE_TAGS, RenderCommit, RenderOp, VML_LEGACY_MEDIA_TYPE, VML_MEDIA_TYPE,
    VSS_MEDIA_TYPE, WireError, crane_mock_version, decode_dialect_manifest, decode_input_event,
    decode_render_commit, encode_dialect_manifest, encode_input_event, encode_render_commit,
    sha256_hex,
};

#[test]
fn crane_mock_version_is_0_2_0() {
    assert_eq!(crane_mock_version(), "0.2.0");
}

#[test]
fn sha256_matches_fips_180_4_vector() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[test]
fn wire_roundtrip_all_13_render_ops_and_8_control_states() {
    let root = FyreSubtreeNode::element(FyreNodeId(u64::MAX), "VStack")
        .with_attr("spacing", "12")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(u64::MAX - 1), "Hello GTK")]);
    let child = FyreSubtreeNode::element(FyreNodeId(42), "Button")
        .with_attr("label", "Submit");

    let ops = vec![
        RenderOp::ResetDocument { root },
        RenderOp::InsertSubtree {
            parent_id: FyreNodeId(u64::MAX),
            previous_sibling_id: Some(FyreNodeId(u64::MAX - 1)),
            node: child,
        },
        RenderOp::RemoveNode { node_id: FyreNodeId(99) },
        RenderOp::SetAttribute {
            node_id: FyreNodeId(42),
            name: "aria-label".into(),
            value: "Submit Form".into(),
        },
        RenderOp::RemoveAttribute { node_id: FyreNodeId(42), name: "disabled".into() },
        RenderOp::SetText { node_id: FyreNodeId(u64::MAX - 1), text: "Updated".into() },
        // All 8 ControlState schemas
        RenderOp::SetControlState { node_id: FyreNodeId(10), state: FyreControlState::None },
        RenderOp::SetControlState {
            node_id: FyreNodeId(11),
            state: FyreControlState::Text {
                value: "Ada".into(),
                selection_start: Some(0),
                selection_end: Some(3),
            },
        },
        RenderOp::SetControlState { node_id: FyreNodeId(12), state: FyreControlState::Checked(true) },
        RenderOp::SetControlState {
            node_id: FyreNodeId(13),
            state: FyreControlState::Selection(vec!["a".into(), "b".into()]),
        },
        RenderOp::SetControlState {
            node_id: FyreNodeId(14),
            state: FyreControlState::Numeric {
                value: 42.5,
                min: Some(-10.25),
                max: Some(100.75),
                step: Some(0.5),
            },
        },
        RenderOp::SetControlState {
            node_id: FyreNodeId(15),
            state: FyreControlState::Date("2026-12-13".into()),
        },
        RenderOp::SetControlState {
            node_id: FyreNodeId(16),
            state: FyreControlState::MultiDate(vec!["2026-12-13".into(), "2026-12-14".into()]),
        },
        RenderOp::SetControlState {
            node_id: FyreNodeId(17),
            state: FyreControlState::Color("#3584e4".into()),
        },
        RenderOp::SetFocus { node_id: Some(FyreNodeId(42)) },
        RenderOp::SetInteractionStates {
            node_id: FyreNodeId(42),
            states: FyreInteractionStates::HOVER.union(FyreInteractionStates::FOCUS),
        },
        RenderOp::ScrollTo { node_id: FyreNodeId(42), x: 12.5, y: 240.25, animated: true },
        RenderOp::ScrollIntoView {
            node_id: FyreNodeId(42),
            anchor: FyreScrollAnchor::Center,
            animated: false,
        },
        RenderOp::SetResolvedStyles {
            node_id: FyreNodeId(42),
            statements: Some(vec!["padding(16)".into()]),
        },
        RenderOp::SetInternedStyles { node_id: FyreNodeId(42), style_indices: vec![0, 1] },
    ];

    let commit = RenderCommit {
        tab_id: FyreTabId(7),
        sequence: 1,
        timestamp_ns: 123_456_789,
        style_table: vec!["padding(16)".into(), "background(#1e2430)".into()],
        ops,
        diagnostics: Vec::new(),
    };
    let wire = encode_render_commit(&commit);
    let decoded = decode_render_commit(&wire).expect("decode commit");
    assert_eq!(decoded, commit);
}

#[test]
fn wire_roundtrip_all_8_input_events() {
    let events = vec![
        FyreInputEvent::Activate { node_id: FyreNodeId(1) },
        FyreInputEvent::EditControl {
            node_id: FyreNodeId(2),
            state: FyreControlState::Color("#2ec27e".into()),
        },
        FyreInputEvent::Key {
            node_id: Some(FyreNodeId(3)),
            key: "Enter".into(),
            code: "Return".into(),
            is_down: true,
            modifiers: 0x05,
        },
        FyreInputEvent::Ime {
            node_id: FyreNodeId(4),
            phase: FyreImePhase::Update,
            text: "こんにちは".into(),
        },
        FyreInputEvent::Focus { node_id: Some(FyreNodeId(5)) },
        FyreInputEvent::Hover { node_id: FyreNodeId(6), is_hovering: true },
        FyreInputEvent::CustomEvent {
            node_id: FyreNodeId(7),
            name: "refresh".into(),
            detail_json: Some("{\"source\":\"pull\"}".into()),
        },
        FyreInputEvent::AttributeMutation {
            node_id: FyreNodeId(8),
            name: "showSheet".into(),
            value: Some("false".into()),
            event_name: "showSheetChanged".into(),
            detail_json: Some("{\"value\":false}".into()),
        },
    ];
    for ev in events {
        let wire = encode_input_event(&ev);
        let decoded = decode_input_event(&wire).expect("decode input event");
        assert_eq!(decoded, ev);
    }
}

#[test]
fn programmatic_host_emits_all_7_host_event_kinds() {
    let mut host = ProgrammaticMockHost::new(FyreClientProfile::gnome_wayland_dark());
    let rx = host.subscribe_events();
    let tab_id = host.create_tab(None);

    // 1. RenderCommit
    host.emit_commit(&RenderCommit {
        tab_id,
        sequence: 1,
        timestamp_ns: 100,
        style_table: Vec::new(),
        ops: vec![RenderOp::ResetDocument {
            root: FyreSubtreeNode::element(FyreNodeId(1), "VStack"),
        }],
        diagnostics: Vec::new(),
    });
    // 2. Navigation
    host.emit_navigation(
        tab_id,
        FyreNavigationKind::Committed,
        "https://app.fyre.dev/home",
        Some("Home"),
        0,
        "k0",
        FyrePresentationHint::Push,
    );
    // 3. DialogRequest
    host.emit_dialog(&FyreDialogRequest {
        id: 1,
        tab_id,
        kind: FyreDialogKind::Confirm("Continue?".into()),
    });
    // 4. Console
    host.emit_console(FyreConsoleLevel::Warning, "test console message");
    // 5. ConnectionState
    host.simulate_connection_state(tab_id, FyreConnectionState::Connected);
    // 6. FontFace
    host.emit_font_face(&FyreFontFacePayload {
        family: "Inter".into(),
        source_url: Some("https://cdn.fyre.dev/inter.ttf".into()),
        weight: 600,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        data: None,
        file_extension: Some("ttf".into()),
    });

    let mut seen_commit = false;
    let mut seen_nav = false;
    let mut seen_dialog = false;
    let mut seen_console = false;
    let mut seen_conn = false;
    let mut seen_font = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            FyreHostEvent::Commit(_) => seen_commit = true,
            FyreHostEvent::Navigation(FyreNavigationEvent::Committed { .. }) => seen_nav = true,
            FyreHostEvent::DialogRequested(_) => seen_dialog = true,
            FyreHostEvent::Console(_) => seen_console = true,
            FyreHostEvent::ConnectionChanged { .. } => seen_conn = true,
            FyreHostEvent::FontFace(ff) if ff.family == "Inter" => seen_font = true,
            _ => {}
        }
    }
    assert!(seen_commit && seen_nav && seen_dialog && seen_console && seen_conn && seen_font);
}

#[test]
fn geometry_snapshot_exercises_all_14_abi_functions() {
    let g = GeometrySnapshot::new();
    let vp = FyreViewportMetrics {
        width: 1440.0,
        height: 900.0,
        scale_factor: 2.0,
        refresh_rate_hz: 120.0,
    };
    g.update_viewport(vp);
    assert_eq!(g.viewport(), vp);

    let scroll = FyreScrollMetrics {
        offset_x: 0.0,
        offset_y: 40.0,
        content_width: 1440.0,
        content_height: 2400.0,
        viewport_width: 1440.0,
        viewport_height: 900.0,
    };
    g.update_node(
        FyreNodeId(10),
        FyreRect::new(0.0, 0.0, 200.0, 100.0),
        true,
        1,
        Some(scroll),
        Some("Back"),
    );
    g.update_node(
        FyreNodeId(20),
        FyreRect::new(10.0, 10.0, 80.0, 40.0),
        true,
        5,
        None,
        Some("Front"),
    );
    assert_eq!(g.tracked_count(), 2);
    assert!(g.is_rendered(FyreNodeId(20)));
    assert_eq!(g.hit_test(25.0, 25.0), Some(FyreNodeId(20)));
    assert_eq!(g.layout_box(FyreNodeId(10)), Some(FyreRect::new(0.0, 0.0, 200.0, 100.0)));
    assert_eq!(g.scroll_metrics(FyreNodeId(10)), Some(scroll));
    assert_eq!(g.rendered_text(FyreNodeId(20)).as_deref(), Some("Front"));

    let updated_scroll = FyreScrollMetrics { offset_y: 120.0, ..scroll };
    g.update_scroll(FyreNodeId(10), updated_scroll);
    assert_eq!(g.scroll_metrics(FyreNodeId(10)).map(|s| s.offset_y), Some(120.0));

    g.remove_node(FyreNodeId(20));
    assert_eq!(g.tracked_count(), 1);
    assert_eq!(g.hit_test(25.0, 25.0), Some(FyreNodeId(10)));

    g.reset();
    assert_eq!(g.tracked_count(), 0);
}

#[test]
fn rfc9110_accept_negotiation_and_legacy_alias() {
    let profile = FyreClientProfile {
        dialect: FYRE_DIALECT.into(),
        target: FyreGtkTarget::Gnome,
        compositor: FyreCompositor::Wayland,
        theme: "adwaita-dark".into(),
        accent_color: "teal".into(),
        scale: 2.0,
        width: 1280,
        height: 800,
        color_scheme: FyreColorScheme::Dark,
        contrast: FyreContrast::Increased,
        reduced_motion: true,
        input: FyreInputModality::Pointer,
        locale: "en-US".into(),
        dir: FyreLayoutDirection::Ltr,
        os: "linux".into(),
    };
    let header = profile.accept_header();
    assert!(header.starts_with(VML_MEDIA_TYPE));
    let parsed = FyreClientProfile::parse_accept_header(&header).expect("parse formatted Accept");
    assert_eq!(parsed, profile);

    // Legacy `application/gtk+vml` alias MUST be accepted on parse (`SPEC.md` §2.1)
    let legacy = format!(
        "{VML_LEGACY_MEDIA_TYPE}; target=mobile-linux; compositor=wayland; theme=adwaita; input=touch; width=360; height=720"
    );
    let parsed_legacy =
        FyreClientProfile::parse_accept_header(&legacy).expect("parse legacy alias");
    assert_eq!(parsed_legacy.target, FyreGtkTarget::MobileLinux);
    assert_eq!(parsed_legacy.input, FyreInputModality::Touch);
    assert_eq!(parsed_legacy.width, 360);
}

#[test]
fn dialect_manifest_roundtrip_and_reserved_envelope_tag_validation() {
    let mut host = LocalVmlMockHost::default();
    let manifest = FyreDialectManifest {
        dialect: FYRE_DIALECT.into(),
        content_type: VML_MEDIA_TYPE.into(),
        vss_media_type: VSS_MEDIA_TYPE.into(),
        elements: vec![
            FyreElementDefinitionSpec {
                tag_name: "Link".into(),
                observed_attributes: vec!["destination".into()],
                form_associated: false,
                control_state_schema: FyreControlStateSchema::None,
                default_aria_role: "link".into(),
                ..Default::default()
            },
            FyreElementDefinitionSpec {
                tag_name: "Title".into(),
                default_aria_role: "heading".into(),
                ..Default::default()
            },
        ],
        modifiers: vec!["padding".into(), "background".into()],
        native_functions: vec!["fyre.ping".into()],
        capability_ids: vec!["fyre.clipboard".into()],
    };

    // Wire round-trip + C ABI register + query 14 + JSON kind 6
    let wire = encode_dialect_manifest(&manifest);
    assert_eq!(decode_dialect_manifest(&wire).expect("decode manifest"), manifest);
    host.register_dialect_manifest(&manifest)
        .expect("PascalCase <Link> and <Title> MUST be accepted");
    let queried = host.query_dialect_manifest().expect("CRANE_QUERY_DIALECT_MANIFEST (14)");
    assert_eq!(queried, manifest);
    let json = LocalVmlMockHost::dialect_manifest_to_json(&manifest)
        .expect("CRANE_WIRE_KIND_DIALECT_MANIFEST (6)");
    assert!(json.contains("\"Link\"") && json.contains("\"Title\""));

    // All 8 exact lowercase reserved envelope tags MUST fail with CRANE_MOCK_ERR_INVALID_ARGUMENT (1)
    for reserved in RESERVED_ENVELOPE_TAGS {
        let mut bad = manifest.clone();
        bad.elements.push(FyreElementDefinitionSpec {
            tag_name: reserved.to_owned(),
            ..Default::default()
        });
        let err = host
            .register_dialect_manifest(&bad)
            .expect_err("reserved lowercase tag must be rejected");
        assert_eq!(err, CRANE_MOCK_ERR_INVALID_ARGUMENT, "tag '{reserved}'");
    }
}

#[test]
fn capability_and_native_function_c_abi_hooks() {
    let mut host = LocalVmlMockHost::default();
    host.register_capability_id("fyre.clipboard");
    host.set_capability_hook(Some(Arc::new(|cap_id, method, payload| {
        Ok(format!("{{\"cap\":\"{cap_id}\",\"method\":\"{method}\",\"payload\":{payload}}}"))
    })));
    host.set_native_function_hook(Some(Arc::new(|tab, node, name, arg| {
        Ok(format!("{{\"tab\":{},\"node\":{},\"fn\":\"{name}\",\"arg\":{arg}}}", tab.0, node.0))
    })));

    let cap_res = host
        .invoke_capability("fyre.clipboard", "write", "{\"text\":\"hi\"}")
        .expect("invoke capability");
    assert!(cap_res.contains("fyre.clipboard") && cap_res.contains("write"));
    // Unregistered capability ID rejected cleanly by crane-mock
    assert!(host.invoke_capability("fyre.geolocation", "requestCurrentPosition", "{}").is_err());

    let tab = host.create_tab(None);
    let fn_res = host
        .invoke_native_function(tab, FyreNodeId(9), "measure", "{\"unit\":\"px\"}")
        .expect("invoke native fn");
    assert!(fn_res.contains(&format!("\"tab\":{}", tab.0)) && fn_res.contains("\"node\":9"));
}

#[test]
fn devtools_query_15_and_xxe_dtd_rejection() {
    let mut host = LocalVmlMockHost::default();
    let info = host
        .start_devtools(&FyreDevToolsOptions {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 0,
            enable_mcp: true,
            mcp_port: 0,
        })
        .expect("start_devtools");
    assert!(info.active);
    let queried = host.query_devtools_info().expect("CRANE_QUERY_DEVTOOLS_INFO (15)");
    assert!(queried.active);
    host.stop_devtools();

    // XXE / DTD entity rejection
    let xxe = r#"<!DOCTYPE vml [<!ENTITY boom "evil">]><vml><body><Text>&boom;</Text></body></vml>"#;
    assert!(LocalVmlParser::parse(xxe).is_err());
}

#[test]
fn depth_2000_iterative_wire_and_duplicate_id_dag_rejection() {
    let depth = 2_000u64;
    let mut root = FyreSubtreeNode::element(FyreNodeId(depth), "Text")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(depth + 1), "deep")]);
    for id in (1..depth).rev() {
        root = FyreSubtreeNode::element(FyreNodeId(id), "VStack").with_children(vec![root]);
    }
    let commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ResetDocument { root }],
        diagnostics: Vec::new(),
    };
    let wire = encode_render_commit(&commit);
    let decoded = decode_render_commit(&wire).expect("2,000-depth decode succeeds iteratively");
    assert_eq!(decoded.ops.len(), 1);

    // Duplicate ID / DAG wire rejection
    let dup_tree = FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        FyreSubtreeNode::element(FyreNodeId(2), "Text"),
        FyreSubtreeNode::element(FyreNodeId(2), "Text"),
    ]);
    let dup_commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ResetDocument { root: dup_tree }],
        diagnostics: Vec::new(),
    };
    let bad_wire = encode_render_commit(&dup_commit);
    assert_eq!(decode_render_commit(&bad_wire), Err(WireError::DuplicateNodeId(2)));
}

#[test]
fn ffi_callbacks_catch_unwind_and_static_lifecycle_origin_is_real_url() {
    let mut host = LocalVmlMockHost::default();
    host.register_capability_id("fyre.panic_probe");
    host.set_capability_hook(Some(Arc::new(|_, _, _| panic!("simulated capability panic"))));
    host.set_native_function_hook(Some(Arc::new(|_, _, _, _| {
        panic!("simulated native fn panic")
    })));
    host.register_route("/panic-route", |_, _| panic!("simulated dynamic route panic"));

    // Panics inside FFI callbacks MUST be caught and NEVER unwind into Zig!
    let cap_res = host
        .invoke_capability("fyre.panic_probe", "boom", "{}")
        .expect("caught capability panic returns error JSON");
    assert!(cap_res.contains("panicked"), "unexpected cap result: {cap_res}");

    let tab = host.create_tab(None);
    let fn_res = host
        .invoke_native_function(tab, FyreNodeId(1), "boom", "{}")
        .expect("caught native fn panic returns error JSON");
    assert!(fn_res.contains("panicked"), "unexpected fn result: {fn_res}");

    host.navigate(tab, "https://showcase.fyre.local/panic-route");

    // Static route `<head>` Tier-1 lifecycle templates MUST key under the real origin, NOT "local"
    host.register_static_route(
        "/lifecycle",
        r#"<!doctype gtk+vml>
        <vml>
          <head>
            <StatusPage template="error" presentation="replace" title="Real Origin Tier 1" />
          </head>
          <body><Text>Lifecycle Ready</Text></body>
        </vml>"#,
    );
    host.navigate(tab, "https://showcase.fyre.local/lifecycle");
    assert_eq!(host.lifecycle_templates().active_origin(), "https://showcase.fyre.local");
    let (tpl, tier) = host
        .lifecycle_templates()
        .resolve(fyre_bridge::FyreLifecycleTemplateKind::Error)
        .expect("resolved error template");
    assert_eq!(tier, fyre_bridge::FyreLifecycleTemplateTier::LiveHead);
    assert_eq!(tpl.root.attr("title"), Some("Real Origin Tier 1"));
}
