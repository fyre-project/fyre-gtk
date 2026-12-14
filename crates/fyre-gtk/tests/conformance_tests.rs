//! Layer 2 (`fyre-gtk`) conformance test suite covering SPEC.md §12.1 Categories 2–8 & 10:
//! - Boot-time immutable DialectManifest, custom views/modifiers/functions, FYRE-TAG-001/002/004
//! - Tier-A privacy-safe capabilities (fyre.clipboard, fyre.filePicker, fyre.share, fyre.haptics)
//!   & strict privacy isolation
//! - 2,000-depth store & snapshot safety, DAG rejection, atomic rollback, sequence==0, u64::MAX->1 wrap, resync
//! - Adversarial VML & modifier fuzz matrix (32 KiB, 128 mods, 64 depth, CSS injection, UTF-8 safety,
//!   unidirectional `$` rejection, NaN/Inf, unsafe URLs)
//! - VSS 1.1 cascade, @import, @layer, @media reactivity, @supports probe, VSS §11 partitioning
//! - 4-tier <head> lifecycle cascade + origin-keyed SHA-256 disk cache (128 KiB, 32 origins LRU)
//! - Navigation, go_history ±1024, sheet vs fullScreenCover, 16-entry frozen LRU, FIFO dialogs,
//!   FyreDeepLinkRouter, 64 KiB FyreRestorableSessionState
//! - Remote fonts (16 MiB, WOFF2 FYRE-FONT-002, extension allowlist, inline binary `font_bytes` +
//!   load/error events), AsyncImage pre-decode 4096px bounds check & downsampling
//! - All 23 FYRE-* diagnostic codes + 1,024-key dedupe ring + debug-only authenticated DevTools MCP server
//! - Concurrency & memory-pressure stress tests

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use fyre_bridge::{
    FyreConnectionState, FyreCssEnv, FyreDiagnostic, FyreDiagnosticLog, FyreDialogKind,
    FyreDialogRequest, FyreFontDisplay, FyreFontFacePayload, FyreFontStyle, FyreHost,
    FyreInputEvent, FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreMemoryPressureLevel,
    FyreNavigationEvent, FyreNavigationKind, FyreNodeId, FyrePresentationHint, FyreSubtreeNode,
    FyreTabId, LocalVmlMockHost, LocalVssEngine, MAX_LIFECYCLE_CACHED_ORIGINS,
    ProgrammaticMockHost, RenderCommit, RenderOp, VSS_GENERIC_MEDIA_TYPE, VssLoadedStylesheet,
    VssStylesheetSource, diag_codes,
};
use fyre_gtk::{
    ActiveModalPresentation, AsyncImagePhase, FetchedResource, FyreDeepLinkConfiguration,
    FyreDeepLinkRouter, FyreElementRegistry, FyreEngine, FyreFontRegistry,
    FyreFontResourceFetcher, FyreImageLoader, FyreImageResourceFetcher, FyreNodeStore,
    FyreRestorableSessionState, GtkClipboardCapability, GtkFilePickerCapability,
    GtkHapticsCapability, GtkModifierEngine, GtkShareCapability, MAX_FONT_BYTES,
    MAX_FROZEN_SNAPSHOTS, MAX_MODIFIERS_PER_STYLE, MAX_RESTORABLE_SESSION_BYTES, MAX_STYLE_BYTES,
    NavigationCoordinator, SafeAttributes, TagLookupResult, VSS_MEDIA_TYPE, clamp_dimensions,
    gtk_default_dialect_capabilities, gtk_profile_gnome_wayland_dark,
    gtk_profile_gnome_wayland_light, parse_modifier_chain_uncached,
};

// ============================================================================
// Category 2: Boot-Time Immutable DialectManifest & Custom Extensibility
// ============================================================================

#[test]
fn boot_manifest_immutability_and_tag_lookup_rules() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/",
        r#"<!doctype gtk+vml><vml><body><VStack><Link destination="https://fyre.dev">Go</Link><Title text="Hi"/></VStack></body></vml>"#,
    );
    let mut engine = FyreEngine::new(host);

    // Pre-start custom modifier & function registration succeeds
    engine
        .register_modifier(
            "glow_border",
            Arc::new(|_call, style| {
                style.css_declarations.insert("outline".into(), "2px solid #3584e4".into());
                Ok(())
            }),
        )
        .expect("pre-boot custom modifier");
    engine
        .register_function("echo_fn", Arc::new(|_, _, arg| Ok(format!("{{\"echo\":{arg}}}"))))
        .expect("pre-boot native function");

    // All 9 reserved lowercase envelope tags rejected with FYRE-TAG-004
    for reserved in [
        "vml", "head", "body", "script", "style", "link", "title", "meta", "template",
    ] {
        let err = FyreElementRegistry::validate_tag_name(reserved)
            .expect_err("reserved lowercase tag must fail");
        assert_eq!(err.code, diag_codes::TAG_RESERVED);
    }
    // PascalCase <Link> and <Title> are valid
    assert!(FyreElementRegistry::validate_tag_name("Link").is_ok());
    assert!(FyreElementRegistry::validate_tag_name("Title").is_ok());

    // Exact lookup vs O(1) case-insensitive typo hint (`FYRE-TAG-002`)
    assert!(matches!(engine.registry().lookup("VStack"), TagLookupResult::Registered(_)));
    assert_eq!(
        engine.registry().lookup("vstack"),
        TagLookupResult::CasingMismatch { suggestion: "VStack".into() }
    );
    assert_eq!(engine.registry().lookup("CompletelyUnknownTag"), TagLookupResult::Unknown);

    // Start freezes manifest and publishes to crane-mock
    let manifest = engine.start().expect("engine start").clone();
    assert_eq!(manifest.dialect, "gtk");
    assert_eq!(manifest.content_type, "text/gtk+vml");
    assert_eq!(manifest.vss_media_type, "text/gtk+vss");
    assert!(manifest.elements.len() >= 56);
    assert!(manifest.elements.iter().any(|e| e.tag_name == "Link"));
    assert!(manifest.elements.iter().any(|e| e.tag_name == "Title"));
    assert!(manifest.elements.iter().any(|e| e.tag_name == "LazyVStack"));
    assert!(manifest.modifiers.iter().any(|m| m == "glow_border"));
    assert!(manifest.modifiers.iter().any(|m| m == "sheet"));
    assert!(manifest.modifiers.iter().any(|m| m == "full_screen_cover"));
    assert!(manifest.native_functions.iter().any(|f| f == "echo_fn"));

    // Privacy isolation: Layer 3 capabilities MUST NOT appear in default manifest!
    assert!(!manifest.capability_ids.iter().any(|c| c == "fyre.geolocation"));
    assert!(!manifest.capability_ids.iter().any(|c| c == "fyre.motion"));
    assert!(!manifest.capability_ids.iter().any(|c| c == "fyre.notifications"));
    assert!(manifest.capability_ids.iter().any(|c| c == "fyre.clipboard"));
    assert!(manifest.capability_ids.iter().any(|c| c == "fyre.filePicker"));
    assert!(manifest.capability_ids.iter().any(|c| c == "fyre.share"));
    assert!(manifest.capability_ids.iter().any(|c| c == "fyre.haptics"));

    // Post-boot registration is rejected (immutable browser-lifetime registry, SPEC §3.5)
    assert!(engine.register_function("late_fn", Arc::new(|_, _, _| Ok("{}".into()))).is_err());

    // Verify queried manifest in crane-mock matches published manifest
    assert_eq!(engine.host().query_dialect_manifest().as_ref(), Some(&manifest));
}

// ============================================================================
// Category 3: Capabilities & NativeFunction Hooks
// ============================================================================

#[test]
fn builtin_capabilities_and_native_function_hooks_end_to_end() {
    let host = LocalVmlMockHost::default();
    let mut engine = FyreEngine::new(host);

    // Override built-ins with deterministic injectable handlers before boot
    engine
        .register_capability(Arc::new(GtkClipboardCapability::in_memory()))
        .expect("clipboard");
    engine
        .register_capability(Arc::new(GtkFilePickerCapability::with_handler(|req| {
            Ok(if req.multiple {
                vec![PathBuf::from("/tmp/a.vml"), PathBuf::from("/tmp/b.vml")]
            } else {
                vec![PathBuf::from("/tmp/a.vml")]
            })
        })))
        .expect("filePicker");
    engine
        .register_capability(Arc::new(GtkShareCapability::with_handler(|_| Ok(()))))
        .expect("share");
    engine
        .register_capability(Arc::new(GtkHapticsCapability::new()))
        .expect("haptics");
    engine
        .register_function("add_one", Arc::new(|_, _, arg| Ok(format!("{{\"result\":42,\"echo\":{arg}}}"))))
        .expect("native fn");

    engine.start().expect("start");
    let tab = engine.open_tab(None);

    let write_res = engine
        .host()
        .invoke_capability("fyre.clipboard", "write", r#"{"text":"GTK4 Rocks"}"#)
        .expect("write");
    assert!(write_res.contains("\"ok\":true"));
    let read_res = engine
        .host()
        .invoke_capability("fyre.clipboard", "read", "{}")
        .expect("read");
    assert!(read_res.contains("GTK4 Rocks"));

    let pick_res = engine
        .host()
        .invoke_capability("fyre.filePicker", "pick", r#"{"multiple":true}"#)
        .expect("pick");
    assert!(pick_res.contains("\"files\"") && pick_res.contains("\"cancelled\":false"));
    assert!(pick_res.contains("a.vml") && pick_res.contains("b.vml"));

    // Directory listing MUST be rejected on fyre.filePicker!
    for forbidden in ["list", "listDirectory", "readdir", "scan"] {
        let res = engine
            .host()
            .invoke_capability("fyre.filePicker", forbidden, "{}")
            .expect("structured error json");
        assert!(res.contains("\"error\""), "expected error for filePicker.{forbidden}: {res}");
    }

    let share_res = engine
        .host()
        .invoke_capability("fyre.share", "share", r#"{"title":"Fyre","url":"https://fyre.dev"}"#)
        .expect("share");
    assert!(share_res.contains("\"shared\":true"));

    // Unsafe share URL schemes (`file://`, `javascript:`, `data:`) MUST be rejected!
    for bad_url in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,hi"] {
        let res = engine
            .host()
            .invoke_capability(
                "fyre.share",
                "share",
                &format!(r#"{{"title":"Bad","url":"{bad_url}"}}"#),
            )
            .expect("structured error json");
        assert!(res.contains("\"error\""), "expected error for share url {bad_url}: {res}");
    }

    // Haptics accepts all 7 canonical styles and rejects unknown styles
    for style in ["light", "medium", "heavy", "selection", "success", "warning", "error"] {
        let res = engine
            .host()
            .invoke_capability("fyre.haptics", "trigger", &format!(r#"{{"style":"{style}"}}"#))
            .expect("haptics");
        assert!(res.contains("\"ok\":false"), "desktop default haptics should report ok:false");
    }
    let bad_haptics = engine
        .host()
        .invoke_capability("fyre.haptics", "trigger", r#"{"style":"explosion"}"#)
        .expect("structured error json");
    assert!(bad_haptics.contains("\"error\""));

    // Unregistered capability rejected cleanly by crane-mock (never crashes)
    let unknown_cap =
        engine.host().invoke_capability("fyre.geolocation", "getCurrentPosition", "{}");
    assert!(unknown_cap.is_err());

    // NativeFunction RPC + unknown error handling
    let fn_ok = engine
        .host()
        .invoke_native_function(tab, FyreNodeId(1), "add_one", "{}")
        .expect("native fn");
    assert!(fn_ok.contains("42"));
    let fn_err = engine
        .host()
        .invoke_native_function(tab, FyreNodeId(1), "missing_fn", "{}")
        .expect("structured error json");
    assert!(fn_err.contains("\"error\""));
}

// ============================================================================
// Category 4: 2,000-Depth Stack Safety, DAG Rejection & Sequence Resync
// ============================================================================

#[test]
fn store_depth_2000_dag_rejection_and_sequence_wrap_and_resync() {
    let depth = 2_000u64;
    let mut root = FyreSubtreeNode::element(FyreNodeId(depth), "Text")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(depth + 1), "bottom")]);
    for id in (1..depth).rev() {
        root = FyreSubtreeNode::element(FyreNodeId(id), "VStack").with_children(vec![root]);
    }

    let mut store = FyreNodeStore::new();
    // sequence == 0 MUST be rejected with FYRE-BRIDGE-001
    let bad_seq = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 0,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ReplaceRoot { root }],
        diagnostics: Vec::new(),
    };
    let rep0 = store.apply_commit(&bad_seq);
    assert!(!rep0.applied && rep0.resync_required);
    assert_eq!(rep0.diagnostics[0].code, diag_codes::BRIDGE_PROTOCOL);
    assert_eq!(store.node_count(), 0);

    // Valid commit at u64::MAX followed by wraparound to 1
    let max_commit = RenderCommit { sequence: u64::MAX, ..bad_seq };
    let rep_max = store.apply_commit(&max_commit);
    assert!(rep_max.applied);
    assert_eq!(store.node_count(), depth as usize + 1);
    assert_eq!(store.text_content(FyreNodeId(1)), "bottom");

    // Verify O(N) bottom-up compute_all_text_contents matches text_content across 2,000 depth
    let order: Vec<FyreNodeId> = (1..=depth).map(FyreNodeId).collect();
    let all_texts = store.compute_all_text_contents(&order);
    assert_eq!(all_texts.get(&FyreNodeId(1)).map(String::as_str), Some("bottom"));
    assert_eq!(all_texts.get(&FyreNodeId(depth)).map(String::as_str), Some("bottom"));

    let snap = store.capture_snapshot("https://app.fyre.dev/deep", None).expect("snapshot");
    assert_eq!(snap.root.node_count(), depth as usize + 1);

    // u64::MAX -> 1 wraparound accepted
    let wrap_commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::SetText { node_id: FyreNodeId(depth + 1), text: "wrapped".into() }],
        diagnostics: Vec::new(),
    };
    assert!(store.apply_commit(&wrap_commit).applied);
    assert_eq!(store.text_content(FyreNodeId(1)), "wrapped");

    // Sequence gap (1 -> 5) triggers resync_required + FYRE-BRIDGE-001 even on ReplaceRoot!
    let gap_commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 5,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ReplaceRoot {
            root: FyreSubtreeNode::element(FyreNodeId(99999), "Text"),
        }],
        diagnostics: Vec::new(),
    };
    let rep_gap = store.apply_commit(&gap_commit);
    assert!(!rep_gap.applied && rep_gap.resync_required);
    assert_eq!(rep_gap.diagnostics[0].code, diag_codes::BRIDGE_PROTOCOL);
    assert_eq!(store.root_id(), Some(FyreNodeId(1)));

    // Atomic batch rollback: SetAttribute followed by duplicate-ID InsertSubtree MUST roll back SetAttribute!
    let dup_insert = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 2,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![
            RenderOp::SetAttribute {
                node_id: FyreNodeId(1),
                name: "rolled-back".into(),
                value: "should-not-persist".into(),
            },
            RenderOp::InsertSubtree {
                parent_id: FyreNodeId(1),
                previous_sibling_id: None,
                node: FyreSubtreeNode::element(FyreNodeId(1), "Text"),
            },
        ],
        diagnostics: Vec::new(),
    };
    let rep_dup = store.apply_commit(&dup_insert);
    assert!(!rep_dup.applied && rep_dup.resync_required);
    assert!(
        store.node(FyreNodeId(1)).unwrap().attr("rolled-back").is_none(),
        "atomic rollback MUST undo prior SetAttribute in failing commit!"
    );

    // Iterative teardown via RemoveNode on root
    let remove_root = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 2,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::RemoveNode { node_id: FyreNodeId(1) }],
        diagnostics: Vec::new(),
    };
    assert!(store.apply_commit(&remove_root).applied);
    assert_eq!(store.node_count(), 0);
}

// ============================================================================
// Category 5: Adversarial VML & Modifier Fuzz Matrix
// ============================================================================

#[test]
fn adversarial_modifier_and_safe_attributes_fuzz_matrix() {
    let mod_engine = GtkModifierEngine::new();

    // 1. > 32 KiB rejected immediately & bypasses LRU cache
    let huge = "padding(4).".repeat(4000);
    assert!(huge.len() > MAX_STYLE_BYTES);
    let r_huge = mod_engine.parse_cached(&huge);
    assert!(r_huge.bypassed_cache);
    assert!(r_huge.issues.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));
    assert_eq!(mod_engine.cache_len(), 0);

    // 2. > 128 chained modifiers capped (`FYRE-MOD-004`)
    let many_mods = "padding(4).".repeat(MAX_MODIFIERS_PER_STYLE + 20);
    let r_many = parse_modifier_chain_uncached(&many_mods);
    assert!(r_many.calls.len() <= MAX_MODIFIERS_PER_STYLE);
    assert!(r_many.issues.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));

    // 3. > 64 nested parens aborted safely (`FYRE-MOD-004`)
    let deep_parens = format!("padding({}1{})", "(".repeat(80), ")".repeat(80));
    let r_deep = parse_modifier_chain_uncached(&deep_parens);
    assert!(r_deep.issues.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED));

    // 4. Disallowed host-language constructs (`struct`, `func`, trailing `{}`) and two-way `$` syntax
    for bad in [
        "struct Evil { a: i32 }",
        "func hack() {}",
        "padding(16) { println!() }",
        "padding(\"unterminated",
        "sheet($open, :content)",
    ] {
        let r = parse_modifier_chain_uncached(bad);
        assert!(
            r.issues.iter().any(|d| d.code == diag_codes::MOD_LIMIT_EXCEEDED),
            "expected FYRE-MOD-004 for '{bad}'"
        );
    }

    // 4b. Multi-byte UTF-8 escape / emoji slicing safety (ZERO panics on remote strings!)
    for utf8_input in [
        r#"tooltip("\é"); padding(8)"#,
        "🔥 padding(8)",
        r#"tooltip("héllo \"wörld\" 🚀"); background(#3584e4)"#,
        "padding(8); /* 日本語コメント */ opacity(0.8)",
    ] {
        let parsed = parse_modifier_chain_uncached(utf8_input);
        let (_style, _diags) = mod_engine.resolve_node_style(
            FyreNodeId(99),
            "Card",
            &BTreeMap::new(),
            &[],
            Some(utf8_input),
        );
        assert!(parsed.calls.len() <= MAX_MODIFIERS_PER_STYLE);
    }

    // 4c. GTK CSS injection payloads MUST be rejected and NEVER emitted into scoped CSS!
    for injection in [
        r#"background("red; } * { background: url(http://evil.example/x); }")"#,
        r#"color("blue; @import 'evil.css'")"#,
        r#"font_family("Sans; } * { color: red }")"#,
        r#"background("red\n} body { opacity: 0 }")"#,
        r##"color("#fff /* break */")"##,
        r#"css_class("safe } * { background: red }")"#,
    ] {
        let (style, diags) = mod_engine.resolve_node_style(
            FyreNodeId(101),
            "Card",
            &BTreeMap::new(),
            &[],
            Some(injection),
        );
        let compiled = style.compile_scoped_css(FyreNodeId(101));
        assert!(
            !compiled.contains("@import") && !compiled.contains("url(") && !compiled.contains("/*"),
            "CSS injection leaked into compiled GTK CSS for '{injection}': {compiled}"
        );
        assert!(
            style.css_classes.iter().all(|c| !c.contains('{') && !c.contains('}')),
            "unsafe css_class leaked: {:?}",
            style.css_classes
        );
        assert!(
            !diags.is_empty() || compiled.is_empty(),
            "expected diagnostic or empty CSS for injection '{injection}'"
        );
    }

    // 4d. One-way `sheet(attr(...))` and `full_screen_cover(...)` resolve cleanly without two-way binding
    let mut modal_attrs = BTreeMap::new();
    modal_attrs.insert("is-presented".into(), "true".into());
    let (sheet_style, sheet_diags) = mod_engine.resolve_node_style(
        FyreNodeId(102),
        "VStack",
        &modal_attrs,
        &[],
        Some("sheet(attr(is-presented, type(boolean), false), :content)"),
    );
    assert!(sheet_diags.is_empty(), "unexpected diags: {sheet_diags:?}");
    let modal = sheet_style.modal_presentation.expect("sheet modal spec");
    assert!(!modal.full_screen);
    assert!(modal.is_presented);
    assert_eq!(modal.slot.as_deref(), Some("content"));

    let (cover_style, cover_diags) = mod_engine.resolve_node_style(
        FyreNodeId(103),
        "VStack",
        &BTreeMap::new(),
        &[],
        Some("full_screen_cover(true, :cover)"),
    );
    assert!(cover_diags.is_empty());
    let cover = cover_style.modal_presentation.expect("cover modal spec");
    assert!(cover.full_screen);
    assert!(cover.is_presented);
    assert_eq!(cover.slot.as_deref(), Some("cover"));

    // 5. SafeAttributes NaN, ±Inf, negative extent, inverted range, forbidden URLs -> FYRE-ATTR-001
    let mut attrs = BTreeMap::new();
    attrs.insert("spacing".into(), "NaN".into());
    attrs.insert("width".into(), "-42".into());
    attrs.insert("height".into(), "Infinity".into());
    attrs.insert("min".into(), "100".into());
    attrs.insert("max".into(), "10".into());
    attrs.insert("bad_js".into(), "javascript:alert(1)".into());
    attrs.insert("bad_vbs".into(), "vbscript:msgbox".into());
    attrs.insert("bad_file".into(), "file:///etc/passwd".into());
    attrs.insert("bad_trav".into(), "/assets/../../etc/shadow".into());

    let safe = SafeAttributes::new(&attrs, Some(FyreNodeId(7)));
    let mut diags = Vec::new();
    assert_eq!(safe.non_negative_i32("spacing", 8, &mut diags), 8);
    assert_eq!(safe.non_negative_i32("width", 10, &mut diags), 10);
    assert_eq!(safe.non_negative_f64("height", 20.0, &mut diags), 20.0);
    assert_eq!(safe.closed_range(0.0, 100.0, &mut diags), (10.0, 100.0));
    assert!(safe.safe_url("bad_js", false, &mut diags).is_none());
    assert!(safe.safe_url("bad_vbs", false, &mut diags).is_none());
    assert!(safe.safe_url("bad_file", false, &mut diags).is_none());
    assert!(safe.safe_url("bad_trav", false, &mut diags).is_none());
    assert!(diags.len() >= 8);
    assert!(diags.iter().all(|d| d.code == diag_codes::ATTR_SANITIZED));
}

// ============================================================================
// Category 6: VSS 1.0 Cascade, @supports Probe, VSS §11 Partitioning & LIFO
// ============================================================================

#[test]
fn vss_cascade_supports_probe_vss11_and_lifo_modifiers() {
    let mod_engine = Arc::new(GtkModifierEngine::new());

    // LIFO override & modifier_generation cache invalidation
    let gen0 = mod_engine.generation();
    let _ = mod_engine.parse_cached("padding(12)");
    mod_engine.register_modifier(
        "brand_ring",
        None,
        Arc::new(|_call, style| {
            style.css_declarations.insert("outline".into(), "1px solid #999".into());
            Ok(())
        }),
    );
    let gen1 = mod_engine.generation();
    assert!(gen1 > gen0);
    mod_engine.register_modifier(
        "brand_ring",
        None,
        Arc::new(|_call, style| {
            style.css_declarations.insert("outline".into(), "3px solid #3584e4".into());
            Ok(())
        }),
    );
    let (resolved, diags) = mod_engine.resolve_node_style(
        FyreNodeId(1),
        "Card",
        &BTreeMap::new(),
        &["brand_ring()".into()],
        None,
    );
    assert!(diags.is_empty());
    assert_eq!(resolved.css_declarations.get("outline").map(String::as_str), Some("3px solid #3584e4"));

    // VSS §11: cross-statement context partitioning succeeds, while intra-statement barrier emits FYRE-MOD-003
    let (ok_style, ok_diags) = mod_engine.resolve_node_style(
        FyreNodeId(2),
        "Text",
        &BTreeMap::new(),
        &["padding(8)".into(), "bold()".into()],
        None,
    );
    assert!(ok_diags.is_empty());
    assert_eq!(ok_style.css_declarations.get("font-weight").map(String::as_str), Some("700"));

    let (_, barrier_diags) = mod_engine.resolve_node_style(
        FyreNodeId(3),
        "Text",
        &BTreeMap::new(),
        &[],
        Some("padding(8).bold()"),
    );
    assert!(barrier_diags.iter().any(|d| d.code == diag_codes::MOD_CONTEXT_MISMATCH));

    // Context mismatch (`resizable()` on `VStack`) -> FYRE-MOD-003
    let (_, mismatch_diags) = mod_engine.resolve_node_style(
        FyreNodeId(4),
        "VStack",
        &BTreeMap::new(),
        &["resizable()".into()],
        None,
    );
    assert!(mismatch_diags.iter().any(|d| d.code == diag_codes::MOD_CONTEXT_MISMATCH));

    // Native `attr()` reads strictly same-node attribute & bypasses static LRU cache
    let mut node_attrs = BTreeMap::new();
    node_attrs.insert("data-tone".into(), "#2ec27e".into());
    let (attr_style, _) = mod_engine.resolve_node_style(
        FyreNodeId(5),
        "Card",
        &node_attrs,
        &[],
        Some("background(attr(data-tone, #000000))"),
    );
    assert_eq!(attr_style.css_declarations.get("background-color").map(String::as_str), Some("#2ec27e"));

    // Full VSS 1.0 compile + resolve via crane-mock with @import, @layer, @media, @supports probe, & nesting, reset;
    let tokens = ":root { --accent: #3584e4; } @media (prefers-color-scheme: light) { :root { --accent: #1c71d8; } }";
    let main_vss = r#"
        @layer tokens, components;
        @import url("/styles/tokens.vss") layer(tokens);
        @layer components {
            .card {
                background(#ff0000);
                reset;
                background(var(--accent));
                & .label { color(#ffffff); }
            }
        }
        @supports (border_radius(12)) {
            .card { border_radius(12); }
        }
        @supports (nonexistent_magic_mod(1)) {
            .card { opacity(0.1); }
        }
    "#;
    let loader = |url: &str| {
        (url == "/styles/tokens.vss").then(|| VssLoadedStylesheet {
            css: tokens.to_owned(),
            content_type: Some(VSS_GENERIC_MEDIA_TYPE.to_owned()),
        })
    };
    let compiled = LocalVssEngine::compile(
        &[VssStylesheetSource::new(main_vss)
            .with_url("/styles/gtk.vss")
            .with_content_type(VSS_MEDIA_TYPE)],
        "gtk",
        Some(&loader),
    );
    let tree = FyreSubtreeNode::element(FyreNodeId(1), "Card")
        .with_attr("class", "card")
        .with_children(vec![
            FyreSubtreeNode::element(FyreNodeId(2), "Text").with_attr("class", "label"),
        ]);
    let probe_ref = Arc::clone(&mod_engine);
    let caps = gtk_default_dialect_capabilities()
        .with_signature_probe(move |stmt| probe_ref.probe_supports_signature(stmt));

    let res_dark = LocalVssEngine::resolve(&tree, &compiled, &gtk_profile_gnome_wayland_dark(), &caps);
    let card_dark = res_dark.resolved_by_node.get(&FyreNodeId(1)).expect("card styles");
    assert!(card_dark.iter().any(|s| s.contains("#3584e4")));
    assert!(card_dark.iter().any(|s| s.contains("border_radius(12)")));
    assert!(!card_dark.iter().any(|s| s.contains("opacity(0.1)")));
    assert!(!card_dark.iter().any(|s| s.contains("#ff0000")));

    // Live @media light mode reactivity
    let res_light = LocalVssEngine::resolve(&tree, &compiled, &gtk_profile_gnome_wayland_light(), &caps);
    let card_light = res_light.resolved_by_node.get(&FyreNodeId(1)).expect("card styles light");
    assert!(card_light.iter().any(|s| s.contains("#1c71d8")));
}

// ============================================================================
// Category 7: 4-Tier <head> Lifecycle Cascade, SHA-256 Disk Cache & PWA Offline
// ============================================================================

#[test]
fn lifecycle_4_tier_sha256_disk_cache_and_pwa_offline() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "fyre-gtk-lifecycle-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);

    let mut store = FyreLifecycleTemplateStore::with_cache_dir(&tmp_dir);
    store.set_origin_from_url("https://app.fyre.dev/dashboard");

    // Tier 4 built-in fallback
    let (_, tier4) = store.resolve(FyreLifecycleTemplateKind::Error).expect("tier 4");
    assert_eq!(tier4, FyreLifecycleTemplateTier::BuiltIn);

    // Tier 3 bundled VML overrides Tier 4
    let bundled_vml = r#"<!doctype gtk+vml><vml><head><StatusPage template="error" presentation="replace" title="Bundled Err"/></head><body/></vml>"#;
    assert_eq!(store.register_bundled_vml(bundled_vml).expect("bundled parse"), 1);
    let (t3, tier3) = store.resolve(FyreLifecycleTemplateKind::Error).expect("tier 3");
    assert_eq!(tier3, FyreLifecycleTemplateTier::AppBundled);
    assert_eq!(t3.root.attr("title"), Some("Bundled Err"));

    // Tier 1 live head persists to Tier 2 SHA-256 disk JSON file
    let live_tpl = FyreLifecycleTemplate {
        kind: FyreLifecycleTemplateKind::Error,
        presentation: FyreLifecyclePresentation::Overlay,
        root: FyreSubtreeNode::element(FyreNodeId(1), "StatusPage").with_attr("title", "Live Err"),
    };
    store.set_live_templates(vec![live_tpl], true);
    let (_, tier1) = store.resolve(FyreLifecycleTemplateKind::Error).expect("tier 1");
    assert_eq!(tier1, FyreLifecycleTemplateTier::LiveHead);

    let expected_file = FyreLifecycleTemplateStore::cache_path_for_origin(&tmp_dir, "https://app.fyre.dev");
    assert!(expected_file.exists(), "SHA-256 cache file must exist on disk");
    let raw_disk = fs::read_to_string(&expected_file).expect("read disk cache");
    assert!(raw_disk.contains("\"schemaVersion\":1"));

    // Origin isolation: switching to a different origin must NOT leak origin A's live/persisted template!
    store.set_origin_from_url("https://other.fyre.dev/page");
    let (_, other_tier) = store.resolve(FyreLifecycleTemplateKind::Error).expect("other origin tier");
    assert_eq!(other_tier, FyreLifecycleTemplateTier::AppBundled);
    store.set_origin_from_url("https://app.fyre.dev/dashboard");

    // Non-destructive merge: subsequent page omitting templates keeps Tier 2 persisted!
    store.set_live_templates(Vec::new(), true);
    let (t2, tier2) = store.resolve(FyreLifecycleTemplateKind::Error).expect("tier 2");
    assert_eq!(tier2, FyreLifecycleTemplateTier::PersistedHead);
    assert_eq!(t2.root.attr("title"), Some("Live Err"));

    // Cold reload from disk recovers Tier 2
    let mut cold = FyreLifecycleTemplateStore::with_cache_dir(&tmp_dir);
    cold.set_origin_from_url("https://app.fyre.dev/other");
    let (_, cold_tier) = cold.resolve(FyreLifecycleTemplateKind::Error).expect("cold tier 2");
    assert_eq!(cold_tier, FyreLifecycleTemplateTier::PersistedHead);

    // Corrupt cache file triggers FYRE-LIFECYCLE-001 and discards cleanly
    let bad_origin = "https://corrupt.fyre.dev";
    let bad_path = FyreLifecycleTemplateStore::cache_path_for_origin(&tmp_dir, bad_origin);
    fs::write(&bad_path, "{broken json").expect("write corrupt");
    cold.set_active_origin(bad_origin);
    let diags = cold.take_diagnostics();
    assert!(diags.iter().any(|d| d.code == diag_codes::LIFECYCLE_CACHE));
    assert!(!bad_path.exists());

    // 32-origin LRU cap enforced
    for i in 0..(MAX_LIFECYCLE_CACHED_ORIGINS + 5) {
        let origin = format!("https://origin-{i}.fyre.dev");
        cold.set_persisted_template_for_origin(
            &origin,
            FyreLifecycleTemplate {
                kind: FyreLifecycleTemplateKind::Disconnected,
                presentation: FyreLifecyclePresentation::Overlay,
                root: FyreSubtreeNode::element(FyreNodeId(1), "StatusPage"),
            },
        );
    }
    assert!(cold.cached_origin_count() <= MAX_LIFECYCLE_CACHED_ORIGINS);

    // PWA offline-connected non-interference (`SPEC.md` §9.4)
    let mut host = LocalVmlMockHost::default();
    let pwa_doc = r#"<!doctype gtk+vml><vml><body><Text>Offline PWA OK</Text></body></vml>"#;
    host.register_static_route("/pwa", pwa_doc);
    host.mark_cached_route("/pwa", pwa_doc);
    host.set_simulated_offline(true);
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://pwa.fyre.dev/pwa"));
    assert_eq!(engine.session(tab).unwrap().connection_state, FyreConnectionState::Connected);
    assert!(engine.session(tab).unwrap().active_lifecycle.is_none());

    let _ = fs::remove_dir_all(&tmp_dir);
}

// ============================================================================
// Category 8: Navigation, Modals, Dialogs, Deep Links & 64 KiB Session State
// ============================================================================

#[test]
fn navigation_modals_dialogs_deep_links_and_session_state() {
    let mut nav = NavigationCoordinator::new();
    assert_eq!(NavigationCoordinator::clamp_history_delta(0), None);
    assert_eq!(NavigationCoordinator::clamp_history_delta(5000), Some(1024));
    assert_eq!(NavigationCoordinator::clamp_history_delta(-9999), Some(-1024));

    // Push 20 entries and verify 16-entry LRU cap on frozen snapshots
    for i in 0..20usize {
        let snap = fyre_gtk::FyreNodeSnapshot {
            url: format!("https://app.fyre.dev/p/{i}"),
            title: None,
            root: FyreSubtreeNode::element(FyreNodeId(1), "VStack"),
        };
        nav.apply_navigation_event(
            &FyreNavigationEvent::Committed {
                tab_id: FyreTabId(1),
                url: format!("https://app.fyre.dev/p/{i}"),
                title: Some(format!("Page {i}")),
                entry_index: i,
                entry_key: format!("k-{i}"),
                can_go_back: i > 0,
                can_go_forward: false,
                presentation_hint: FyrePresentationHint::Push,
                navigation_kind: FyreNavigationKind::Committed,
            },
            Some(snap),
            true,
        );
    }
    assert_eq!(nav.frozen_snapshot_count(), MAX_FROZEN_SNAPSHOTS);

    // Distinct Sheet vs FullScreenCover presentations
    nav.apply_navigation_event(
        &FyreNavigationEvent::Committed {
            tab_id: FyreTabId(1),
            url: "https://app.fyre.dev/sheet".into(),
            title: Some("Sheet".into()),
            entry_index: 20,
            entry_key: "sheet-1".into(),
            can_go_back: true,
            can_go_forward: false,
            presentation_hint: FyrePresentationHint::Sheet,
            navigation_kind: FyreNavigationKind::Committed,
        },
        None,
        true,
    );
    assert!(matches!(nav.active_modal(), Some(ActiveModalPresentation::Sheet { .. })));

    nav.apply_navigation_event(
        &FyreNavigationEvent::Committed {
            tab_id: FyreTabId(1),
            url: "https://app.fyre.dev/cover".into(),
            title: Some("Cover".into()),
            entry_index: 21,
            entry_key: "cover-1".into(),
            can_go_back: true,
            can_go_forward: false,
            presentation_hint: FyrePresentationHint::FullScreenCover,
            navigation_kind: FyreNavigationKind::Committed,
        },
        None,
        true,
    );
    assert!(matches!(nav.active_modal(), Some(ActiveModalPresentation::FullScreenCover { .. })));

    // FIFO dialog queue matched by requestID
    let d1 = FyreDialogRequest { id: 101, tab_id: FyreTabId(1), kind: FyreDialogKind::Alert("First".into()) };
    let d2 = FyreDialogRequest { id: 102, tab_id: FyreTabId(1), kind: FyreDialogKind::Confirm("Second".into()) };
    nav.enqueue_dialog(d1);
    nav.enqueue_dialog(d2);
    assert_eq!(nav.active_dialog().map(|d| d.id), Some(101));
    assert!(nav.dequeue_dialog(101).is_some());
    assert_eq!(nav.active_dialog().map(|d| d.id), Some(102));

    // Frozen snapshot suppresses interactive events (`FYRE-EVT-002`)
    let host = ProgrammaticMockHost::default();
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(None);
    engine.session_mut(tab).unwrap().navigation.cache_frozen_snapshot(
        "snap-1",
        fyre_gtk::FyreNodeSnapshot {
            url: "https://app.fyre.dev/a".into(),
            title: None,
            root: FyreSubtreeNode::element(FyreNodeId(1), "Button"),
        },
    );
    assert!(engine.session_mut(tab).unwrap().navigation.activate_frozen_snapshot("snap-1"));
    assert!(!engine.dispatch_input(tab, FyreInputEvent::Activate { node_id: FyreNodeId(1) }));
    assert!(engine.diagnostics_entries().iter().any(|d| d.code == diag_codes::EVT_SUPPRESSED));

    // Deep-link router security checks (`FYRE-NAV-003`)
    let mut custom = HashMap::new();
    custom.insert("fyre".to_owned(), "https://app.fyre.dev".to_owned());
    let router = FyreDeepLinkRouter::new(FyreDeepLinkConfiguration {
        allowed_schemes: vec!["https".into()],
        allowed_hosts: Some(vec!["app.fyre.dev".into()]),
        custom_scheme_to_origin: custom,
    });
    assert_eq!(
        router.resolve("https://app.fyre.dev/docs/vml").expect("valid"),
        "https://app.fyre.dev/docs/vml"
    );
    assert_eq!(
        router.resolve("fyre://profile/settings").expect("custom scheme"),
        "https://app.fyre.dev/profile/settings"
    );
    for bad in [
        "javascript:alert(1)",
        "vbscript:foo",
        "data:text/html,hi",
        "https://app.fyre.dev/a/%00/b",
        "https://app.fyre.dev/a\\b",
        "https://app.fyre.dev/a/../secret",
        "https://evil.example.com/",
        "fyre://user:pass@evil/home",
        "fyre://host:8080/home",
    ] {
        let err = router.resolve(bad).expect_err("unsafe deep link must fail");
        assert_eq!(err.code, diag_codes::NAV_ERROR, "for '{bad}'");
    }

    // 64 KiB FyreRestorableSessionState round-trip & rejection
    let mut state = FyreRestorableSessionState::new("https://app.fyre.dev/vss", Some("VSS".into()));
    state.scroll_offsets.insert("main".into(), (0.0, 240.0));
    let encoded = state.encode_json().expect("encode");
    assert!(encoded.len() <= MAX_RESTORABLE_SESSION_BYTES);
    let restored = FyreRestorableSessionState::decode_json(&encoded).expect("decode");
    assert_eq!(restored, state);

    let oversize = "a".repeat(MAX_RESTORABLE_SESSION_BYTES + 16);
    assert_eq!(
        FyreRestorableSessionState::decode_json(&oversize).unwrap_err().code,
        diag_codes::NAV_ERROR
    );
    assert_eq!(
        FyreRestorableSessionState::decode_json(r#"{"schemaVersion":1,"url":"javascript:alert(1)"}"#)
            .unwrap_err()
            .code,
        diag_codes::NAV_ERROR
    );
}

// ============================================================================
// Media, Remote Fonts, All 22 FYRE-* Diagnostics & Debug-Only DevTools
// ============================================================================

struct MockFetcher(Vec<u8>);
impl FyreFontResourceFetcher for MockFetcher {
    fn fetch_font_data(&self, _url: &str, _max_bytes: usize) -> Result<FetchedResource, String> {
        Ok(FetchedResource { data: self.0.clone(), mime_type: Some("font/ttf".into()), status_code: Some(200), etag: None })
    }
}
impl FyreImageResourceFetcher for MockFetcher {
    fn fetch_image_data(&self, _url: &str, _max_bytes: usize) -> Result<FetchedResource, String> {
        Ok(FetchedResource { data: self.0.clone(), mime_type: Some("image/png".into()), status_code: Some(200), etag: None })
    }
}

#[test]
fn font_registry_image_loader_css_env_and_23_diagnostic_codes() {
    let fonts = FyreFontRegistry::new();
    let valid_sfnt = vec![0x00u8, 0x01, 0x00, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4];
    let payload = FyreFontFacePayload {
        node_id: FyreNodeId(77),
        family: "FyreSans".into(),
        weight: 700,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        src_url: Some("https://cdn.fyre.dev/sans.ttf".into()),
        font_bytes: Some(valid_sfnt.clone()),
    };

    // Font extension allowlist strictly blocks path traversal and executable extensions!
    for ok_ext in ["ttf", "otf", "woff2", "ttc"] {
        assert!(FyreFontRegistry::validate_extension(ok_ext).is_ok(), "should accept {ok_ext}");
    }
    for bad_ext in ["../../../tmp/evil", "..\\evil.ttf", "exe", "sh", "", "ttf.exe", "ttf\0.sh", "svg"] {
        assert!(
            FyreFontRegistry::validate_extension(bad_ext).is_err(),
            "must reject unsafe font extension '{bad_ext}'"
        );
    }

    // Valid inline binary SFNT `font_bytes` passes via load_font_face
    let face = fonts.load_font_face(&payload, Some(FyreNodeId(77))).expect("valid inline SFNT");
    assert_eq!(face.weight, 700);
    let matched = fonts.match_face("fyresans", 650, FyreFontStyle::Normal).expect("CSS L4 match");
    assert_eq!(matched.weight, 700);

    // WOFF2 rejected cleanly with FYRE-FONT-002
    let woff2 = b"wOF2\x00\x01\x00\x00\x00\x00\x00\x10";
    let err_woff2 = fonts.register_font_bytes(&payload, woff2, None).unwrap_err();
    assert_eq!(err_woff2.code, diag_codes::FONT_WOFF_UNSUPPORTED);

    // > 16 MiB rejected with FYRE-FONT-001
    let oversized = vec![0u8; MAX_FONT_BYTES + 1];
    let err_big = fonts.register_font_bytes(&payload, &oversized, None).unwrap_err();
    assert_eq!(err_big.code, diag_codes::FONT_LOAD);

    // CRANE_EVENT_FONT_FACE end-to-end: engine registers inline binary font_bytes and dispatches
    // upward "load" / "error" CustomEvents on non-zero `node_id`!
    let mut host = ProgrammaticMockHost::default();
    let received_events: Arc<std::sync::Mutex<Vec<FyreInputEvent>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let recv_clone = Arc::clone(&received_events);
    host.set_input_hook(Some(Arc::new(move |_tab, ev| {
        recv_clone.lock().unwrap().push(ev.clone());
    })));
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(None);
    engine.set_css_env(tab, FyreCssEnv::new(59.0, 0.0, 34.0, 12.5, 336.25));
    assert_eq!(engine.session(tab).unwrap().css_env.safe_area_top, 59.0);
    assert_eq!(engine.session(tab).unwrap().css_env.keyboard_height, 336.25);

    engine.host_mut().emit_font_face(&payload);
    engine.pump_events();
    let bad_font = FyreFontFacePayload {
        node_id: FyreNodeId(78),
        family: "BrokenFont".into(),
        weight: 400,
        style: FyreFontStyle::Normal,
        display: FyreFontDisplay::Swap,
        src_url: None,
        font_bytes: Some(b"not-a-valid-font".to_vec()),
    };
    engine.host_mut().emit_font_face(&bad_font);
    engine.pump_events();
    {
        let evs = received_events.lock().unwrap();
        assert!(
            evs.iter().any(|e| matches!(
                e,
                FyreInputEvent::CustomEvent { node_id, name, .. }
                if *node_id == FyreNodeId(77) && name == "load"
            )),
            "expected 'load' CustomEvent on font node 77: {evs:?}"
        );
        assert!(
            evs.iter().any(|e| matches!(
                e,
                FyreInputEvent::CustomEvent { node_id, name, .. }
                if *node_id == FyreNodeId(78) && name == "error"
            )),
            "expected 'error' CustomEvent on broken font node 78: {evs:?}"
        );
    }

    // Image loader: pre-decode > 4096x4096 bomb MUST be rejected cleanly with Failure + FYRE-ATTR-001!
    let mut bomb_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
    bomb_png.extend_from_slice(&8192u32.to_be_bytes());
    bomb_png.extend_from_slice(&4096u32.to_be_bytes());
    let loader = FyreImageLoader::new();
    loader.set_fetcher(Arc::new(MockFetcher(bomb_png)));
    let mut diags = Vec::new();
    let bomb_phase = loader.load_phase("https://cdn.fyre.dev/bomb.png", None, &mut diags);
    assert!(matches!(bomb_phase, AsyncImagePhase::Failure(_)), "8192x4096 bomb must fail pre-decode");
    assert!(diags.iter().any(|d| d.code == diag_codes::ATTR_SANITIZED));

    // Valid <= 4096x4096 PNG succeeds!
    let mut ok_png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R'];
    ok_png.extend_from_slice(&640u32.to_be_bytes());
    ok_png.extend_from_slice(&480u32.to_be_bytes());
    let ok_loader = FyreImageLoader::new();
    ok_loader.set_fetcher(Arc::new(MockFetcher(ok_png)));
    let mut ok_diags = Vec::new();
    match ok_loader.load_phase("https://cdn.fyre.dev/hero.png", None, &mut ok_diags) {
        AsyncImagePhase::Success(img) => assert_eq!((img.width, img.height), (640, 480)),
        other => panic!("expected Success phase for 640x480 PNG, got {other:?}"),
    }
    assert!(ok_diags.is_empty());
    assert_eq!(clamp_dimensions(8000, 4000, 1024), (1024, 512));

    // All 23 FYRE-* diagnostic codes + 1,024-key dedup ring + observer hub
    assert_eq!(diag_codes::ALL.len(), 23);
    let mut log = FyreDiagnosticLog::with_capacity(4);
    let observed = Arc::new(AtomicUsize::new(0));
    let obs_clone = Arc::clone(&observed);
    let tok = log.add_observer(Arc::new(move |_| {
        obs_clone.fetch_add(1, Ordering::SeqCst);
    }));
    assert!(log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, "dup")));
    assert!(!log.record(FyreDiagnostic::warning(diag_codes::TAG_UNKNOWN, "dup")));
    assert_eq!(observed.load(Ordering::SeqCst), 1);
    log.remove_observer(tok);
    assert!(log.record(FyreDiagnostic::warning(diag_codes::TAG_CASING, "after remove")));
    assert_eq!(observed.load(Ordering::SeqCst), 1);
}

#[cfg(debug_assertions)]
#[test]
fn debug_devtools_mcp_server_ephemeral_port_and_security_guard() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut engine = FyreEngine::new(LocalVmlMockHost::default());
    engine.start().expect("start");

    // 1. Non-loopback bind (0.0.0.0) MUST be rejected before opening any socket!
    let bad_bind = engine.start_devtools(&fyre_bridge::FyreDevToolsOptions {
        enabled: true,
        host: "0.0.0.0".into(),
        port: 0,
        enable_mcp: true,
        mcp_port: 0,
    });
    assert!(bad_bind.is_err(), "0.0.0.0 DevTools bind must be rejected");
    assert_eq!(bad_bind.unwrap_err().code, diag_codes::DEVTOOLS_ERROR);

    // 2. Loopback bind succeeds with 256-bit Bearer token
    let info = engine
        .start_devtools(&fyre_bridge::FyreDevToolsOptions {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 0,
            enable_mcp: true,
            mcp_port: 0,
        })
        .expect("start devtools");
    assert!(info.active && info.port > 0);
    let token = engine
        .devtools_server()
        .expect("devtools server")
        .bearer_token()
        .to_owned();
    assert!(token.len() >= 64, "expected 256-bit hex Bearer token");

    let send_http = |req: &str| -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", info.port)).expect("connect loopback");
        stream.write_all(req.as_bytes()).expect("write");
        let mut resp = String::new();
        let _ = stream.read_to_string(&mut resp);
        resp
    };

    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

    // 3. Missing Bearer token -> 401 Unauthorized
    let resp_unauth = send_http(&format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n{body}",
        info.port,
        body.len()
    ));
    assert!(resp_unauth.starts_with("HTTP/1.1 401"), "expected 401, got: {resp_unauth}");

    // 4. Cross-origin Origin header (even with valid Bearer token!) -> 403 Forbidden
    let resp_xorigin = send_http(&format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
        info.port,
        body.len()
    ));
    assert!(resp_xorigin.starts_with("HTTP/1.1 403"), "expected 403, got: {resp_xorigin}");

    // 5. Valid loopback Host + Bearer token -> 200 OK with MCP tools
    let resp_ok = send_http(&format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
        info.port,
        body.len()
    ));
    assert!(resp_ok.starts_with("HTTP/1.1 200"), "expected 200, got: {resp_ok}");
    assert!(resp_ok.contains("fyre.getManifest") && resp_ok.contains("fyre.highlightNode"));

    engine.stop_devtools();
}

// ============================================================================
// Category 10: Concurrency & Memory Pressure Stress
// ============================================================================

#[test]
fn concurrent_modifier_engine_and_memory_pressure_safety() {
    let mod_engine = Arc::new(GtkModifierEngine::new());
    let mut handles = Vec::new();
    for t in 0..6 {
        let eng = Arc::clone(&mod_engine);
        handles.push(thread::spawn(move || {
            for i in 0..100 {
                let s = format!("padding({}).background(#1e2430).opacity(0.9)", (i + t) % 24);
                let parsed = eng.parse_cached(&s);
                assert_eq!(parsed.calls.len(), 3);
                assert!(eng.probe_supports_signature("border_radius(12)"));
            }
        }));
    }
    for h in handles {
        h.join().expect("thread join");
    }

    let mut engine = FyreEngine::new(LocalVmlMockHost::default());
    engine.start().expect("start");
    engine.handle_memory_pressure(FyreMemoryPressureLevel::Critical);
    engine.flush_storage();
}
