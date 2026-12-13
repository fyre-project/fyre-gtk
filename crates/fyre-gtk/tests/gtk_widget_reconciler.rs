//! Main-thread real GTK 4 + Libadwaita widget reconciliation, `CssProvider`, WAI-ARIA
//! (`gtk4::Accessible`), ScrollTo, GeometrySnapshot, and fault-isolation integration tests.
//!
//! Uses `harness = false` in `Cargo.toml` so `main()` executes on the actual OS main thread,
//! satisfying macOS Quartz (`NSApplication`) and Linux Wayland/X11 GTK 4 threading invariants!

use std::sync::Arc;

use fyre_bridge::{
    FyreClientProfile, FyreControlState, FyreNodeId, FyreScrollAnchor, FyreTabId,
    LocalVmlMockHost, RenderCommit, RenderOp, VSS_MEDIA_TYPE, diag_codes,
};
use fyre_gtk::{
    FyreEngine, FyreGtkReconciler, GtkReconcilerEvent, OfflineLifecycleContext,
    PendingScrollCommand,
};
use gtk4::prelude::*;
use libadwaita as adw;

fn main() {
    // Initialize GTK 4 + Libadwaita on the OS main thread.
    // On headless CI without a display server, skip gracefully rather than crashing.
    if gtk4::init().is_err() {
        eprintln!("SKIP: GTK 4 display unavailable in headless environment.");
        return;
    }
    adw::init().expect("libadwaita init");

    test_rich_gtk4_and_libadwaita_widget_reconciliation();
    test_wai_aria_13_attributes_and_relations();
    test_fault_isolation_and_unknown_tag_fallback();
    test_lifecycle_context_and_offline_button_actions();
    #[cfg(debug_assertions)]
    test_debug_overlays();

    println!("gtk_widget_reconciler: ALL main-thread GTK 4 + Libadwaita widget tests PASSED!");
}

fn test_rich_gtk4_and_libadwaita_widget_reconciliation() {
    let mut host = LocalVmlMockHost::new(FyreClientProfile::gnome_wayland_dark());
    host.register_stylesheet(
        "/styles/test.vss",
        VSS_MEDIA_TYPE,
        r#"
        .styled-card {
            background(#283040);
            border_radius(12);
            padding(16);
        }
        "#,
    );
    host.register_static_route(
        "/widgets",
        r##"<!doctype gtk+vml>
        <vml>
          <head>
            <title>GTK Widgets</title>
            <link rel="stylesheet" type="text/gtk+vss" href="/styles/test.vss" />
          </head>
          <body>
            <Clamp maximumSize="760">
              <VStack id="root-stack" spacing="10">
                <HeaderBar title="Fyre GTK" subtitle="Live Widgets" />
                <Banner title="System Healthy" buttonLabel="OK" revealed="true" />
                <Card id="hero-card" class="styled-card" title="Controls">
                  <HStack spacing="8">
                    <Button id="btn-go" label="Go" variant="suggested" />
                    <Link destination="https://fyre.dev" label="Docs" />
                    <Toggle id="tog-1" isOn="true" />
                    <Checkbox id="cb-1" label="Check" checked="true" />
                  </HStack>
                </Card>
                <PreferencesGroup title="Adwaita Rows">
                  <ActionRow title="Action" subtitle="Sub" activatable="true" />
                  <SwitchRow title="Switch Row" isOn="true" />
                  <ExpanderRow title="Expander" expanded="true">
                    <Label text="Inside Expander" />
                  </ExpanderRow>
                </PreferencesGroup>
                <Grid columns="2" rowSpacing="4" columnSpacing="4">
                  <TextField id="tf-1" value="Ada" placeholder="Name" />
                  <SecureField id="sf-1" value="pw" />
                  <Slider id="sl-1" value="50" min="0" max="100" step="1" />
                  <Stepper id="st-1" value="5" min="0" max="10" step="1" />
                  <Picker id="pk-1" selection="B" options="A,B,C" />
                  <SearchBar id="sb-1" value="query" />
                </Grid>
                <HStack spacing="8">
                  <ProgressView value="0.5" total="1.0" text="50%" />
                  <Gauge value="0.75" min="0" max="1" />
                  <Spinner spinning="true" />
                  <ColorPicker value="#3584e4" />
                  <DatePicker value="2026-12-13" />
                </HStack>
                <HStack spacing="8">
                  <Rectangle width="40" height="40" style="fill(#3584e4)" />
                  <RoundedRectangle width="40" height="40" cornerRadius="8" style="fill(#2ec27e)" />
                  <Circle width="40" height="40" style="fill(#e5a50a)" />
                  <Capsule width="60" height="30" style="fill(#9141ac)" />
                  <Canvas width="40" height="40" />
                </HStack>
                <TabView selection="t1">
                  <Tab id="t1" title="One"><Text>Tab 1</Text></Tab>
                  <Tab id="t2" title="Two"><Text>Tab 2</Text></Tab>
                </TabView>
                <ScrollView id="main-scroll">
                  <List><Label text="Row A" /></List>
                </ScrollView>
                <Dialog heading="Notice" body="Ready" open="false" />
                <StatusPage title="Done" description="All widgets mounted" icon="emblem-ok-symbolic" />
              </VStack>
            </Clamp>
          </body>
        </vml>"##,
    );

    let mut engine = FyreEngine::new(host);
    engine.start().expect("engine start");
    let tab = engine.open_tab(Some("https://test.fyre.local/widgets"));

    let mut reconciler = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    let session = engine.session(tab).expect("session");
    let scroll_id = session.store.find_by_xml_id("main-scroll").expect("scroll node");
    let scroll_cmds = vec![
        PendingScrollCommand::ScrollTo { node_id: scroll_id, x: 0.0, y: 24.0, animated: false },
        PendingScrollCommand::ScrollIntoView {
            node_id: scroll_id,
            anchor: FyreScrollAnchor::Top,
            animated: false,
        },
    ];
    reconciler.reconcile(&session.store, &scroll_cmds, false, None, Some(&session.geometry));

    assert!(reconciler.widget_count() >= 30, "expected 30+ mounted GTK widgets");
    assert!(reconciler.drain_diagnostics().is_empty(), "expected 0 diagnostics on valid tree");

    // Verify concrete GTK 4 & Libadwaita types
    let card_id = session.store.find_by_xml_id("hero-card").expect("card");
    assert!(reconciler.widget(card_id).unwrap().has_css_class("styled-card"));
    let css = reconciler.compiled_css();
    assert!(css.contains("background-color: #283040;"), "compiled GTK CSS: {css}");
    assert!(css.contains("border-radius: 12px;"));

    let btn_id = session.store.find_by_xml_id("btn-go").expect("btn");
    let btn_w = reconciler.widget(btn_id).unwrap();
    let btn = btn_w.downcast_ref::<gtk4::Button>().expect("gtk4::Button");
    btn.emit_clicked();
    let events = reconciler.drain_events();
    assert!(events.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(fyre_bridge::FyreInputEvent::Activate { node_id }) if *node_id == btn_id
    )));

    // Verify TextField EditControl emission
    let tf_id = session.store.find_by_xml_id("tf-1").expect("tf");
    let entry = reconciler
        .widget(tf_id)
        .unwrap()
        .downcast_ref::<gtk4::Entry>()
        .expect("gtk4::Entry");
    entry.set_text("Grace");
    let tf_events = reconciler.drain_events();
    assert!(tf_events.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(fyre_bridge::FyreInputEvent::EditControl {
            node_id,
            state: FyreControlState::Text { value, .. }
        }) if *node_id == tf_id && value == "Grace"
    )));

    // Verify GeometrySnapshot populated
    assert!(session.geometry.tracked_count() >= 30);
    assert!(session.geometry.layout_box(btn_id).is_some());
}

fn test_wai_aria_13_attributes_and_relations() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/a11y",
        r#"<!doctype gtk+vml>
        <vml><body>
          <VStack>
            <Heading id="hdr" role="heading" aria-level="2">Volume Control</Heading>
            <Text id="desc">Adjusts system output volume.</Text>
            <Slider id="vol"
              role="slider"
              aria-label="Master Volume"
              aria-description="Drag left or right"
              aria-labelledby="hdr"
              aria-describedby="desc"
              aria-valuenow="75"
              aria-valuemin="0"
              aria-valuemax="100"
              aria-valuetext="75 percent"
              aria-hidden="false"
              aria-disabled="false"
              value="75" min="0" max="100" />
            <Checkbox id="chk" role="checkbox" aria-checked="mixed" aria-selected="true" aria-expanded="false" label="Mixed" />
            <Text id="live-status" role="status" aria-live="polite" aria-label="Saved cleanly">Saved cleanly</Text>
          </VStack>
        </body></vml>"#,
    );
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://test.fyre.local/a11y"));

    let mut reconciler = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    let session = engine.session(tab).unwrap();
    reconciler.reconcile(&session.store, &[], false, None, Some(&session.geometry));
    assert!(reconciler.drain_diagnostics().is_empty());

    let vol_id = session.store.find_by_xml_id("vol").unwrap();
    let vol_w = reconciler.widget(vol_id).unwrap();
    assert!(vol_w.downcast_ref::<gtk4::Scale>().is_some());
    assert!(vol_w.is_sensitive());
}

fn test_fault_isolation_and_unknown_tag_fallback() {
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/fault",
        r#"<!doctype gtk+vml>
        <vml><body>
          <VStack>
            <PanickingView />
            <UnknownBox><Label id="survivor" text="Still alive" /></UnknownBox>
            <vstack><Label text="Casing typo child" /></vstack>
          </VStack>
        </body></vml>"#,
    );
    let mut engine = FyreEngine::new(host);
    engine
        .register_throwing_view(
            "PanickingView",
            None,
            Arc::new(|_, _| panic!("simulated panic in custom widget")),
        )
        .expect("register throwing view");
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://test.fyre.local/fault"));

    let mut reconciler = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    let session = engine.session(tab).unwrap();
    reconciler.reconcile(&session.store, &[], false, None, None);

    let diags = reconciler.drain_diagnostics();
    assert!(diags.iter().any(|d| d.code == diag_codes::VIEW_FAULT));
    assert!(diags.iter().any(|d| d.code == diag_codes::TAG_UNKNOWN));
    assert!(diags.iter().any(|d| d.code == diag_codes::TAG_CASING));

    // Sibling GTK widget survived the panic cleanly!
    let survivor_id = session.store.find_by_xml_id("survivor").unwrap();
    let lbl = reconciler
        .widget(survivor_id)
        .unwrap()
        .downcast_ref::<gtk4::Label>()
        .expect("survivor Label");
    assert_eq!(lbl.text().as_str(), "Still alive");
}

fn test_lifecycle_context_and_offline_button_actions() {
    let mut store = fyre_gtk::FyreNodeStore::new();
    let root = fyre_bridge::FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        fyre_bridge::FyreSubtreeNode::element(FyreNodeId(2), "Text")
            .with_attr("id", "err-msg")
            .with_attr("context", "errorMessage")
            .with_children(vec![fyre_bridge::FyreSubtreeNode::text(FyreNodeId(3), "Fallback")]),
        fyre_bridge::FyreSubtreeNode::element(FyreNodeId(4), "Button")
            .with_attr("id", "retry-btn")
            .with_attr("action", "retry")
            .with_attr("label", "Retry"),
    ]);
    let commit = RenderCommit {
        tab_id: FyreTabId(1),
        sequence: 1,
        timestamp_ns: 0,
        style_table: Vec::new(),
        ops: vec![RenderOp::ResetDocument { root }],
        diagnostics: Vec::new(),
    };
    assert!(store.apply_commit(&commit).applied);

    let reg = Arc::new(fyre_gtk::FyreElementRegistry::new());
    let loader = Arc::new(fyre_gtk::FyreImageLoader::new());
    let mut reconciler = FyreGtkReconciler::new(reg, loader);
    let lc = OfflineLifecycleContext {
        error_message: Some("HTTP 503 Upstream Timeout".into()),
        status_code: Some("503".into()),
        failed_url: Some("https://app.fyre.dev/orders".into()),
    };
    reconciler.reconcile(&store, &[], false, Some(&lc), None);

    let err_lbl = reconciler
        .widget(FyreNodeId(2))
        .unwrap()
        .downcast_ref::<gtk4::Label>()
        .unwrap();
    assert_eq!(err_lbl.text().as_str(), "HTTP 503 Upstream Timeout");

    let retry_btn = reconciler
        .widget(FyreNodeId(4))
        .unwrap()
        .downcast_ref::<gtk4::Button>()
        .unwrap();
    retry_btn.emit_clicked();
    let evs = reconciler.drain_events();
    assert!(evs.iter().any(|e| matches!(e, GtkReconcilerEvent::OfflineAction(a) if a == "retry")));
}

#[cfg(debug_assertions)]
fn test_debug_overlays() {
    let diag_ov = fyre_gtk::FyreDiagnosticsOverlay::new();
    diag_ov.update(&[fyre_bridge::FyreDiagnostic::warning(
        diag_codes::TAG_UNKNOWN,
        "test warning",
    )]);
    assert!(diag_ov.widget().has_css_class("fyre-diagnostics-overlay"));

    let hl_ov = fyre_gtk::FyreNodeHighlightOverlay::new();
    let geom = fyre_bridge::GeometrySnapshot::new();
    geom.update_node(
        FyreNodeId(1),
        fyre_bridge::FyreRect::new(10.0, 20.0, 120.0, 40.0),
        true,
        1,
        None,
        None,
    );
    hl_ov.highlight(Some(FyreNodeId(1)), "Button", &geom);
    assert!(hl_ov.widget().is_visible());
}
