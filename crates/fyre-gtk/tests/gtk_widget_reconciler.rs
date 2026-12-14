//! Main-thread real GTK 4 + Libadwaita widget reconciliation, `CssProvider`, WAI-ARIA
//! (`gtk4::Accessible`), ScrollTo, GeometrySnapshot, and fault-isolation integration tests.
//!
//! Uses `harness = false` in `Cargo.toml` so `main()` executes on the actual OS main thread,
//! satisfying macOS Quartz (`NSApplication`) and Linux Wayland/X11 GTK 4 threading invariants!

use std::sync::Arc;
use std::time::{Duration, Instant};

use fyre_bridge::{
    FyreControlState, FyreDialogKind, FyreDialogRequest, FyreInputEvent,
    FyreLifecyclePresentation, FyreLifecycleTemplateTier, FyreNodeId, FyreScrollAnchor,
    FyreSubtreeNode, FyreTabId, LocalVmlMockHost, RenderCommit, RenderOp, diag_codes,
};
use fyre_gtk::{
    FetchedResource, FyreEngine, FyreGtkReconciler, FyreImageResourceFetcher,
    FyreLifecycleOverlayHost, GtkReconcilerEvent, OfflineLifecycleContext, PendingScrollCommand,
    VSS_MEDIA_TYPE, build_gtk_alert_dialog, gtk_profile_gnome_wayland_dark,
};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

fn pump_gtk_main_context(ms: u64) {
    let ctx = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        if !ctx.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

fn pump_until_allocated(win: &gtk4::Window, max_ms: u64) {
    let ctx = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_millis(max_ms);
    while Instant::now() < deadline {
        if !ctx.iteration(false) {
            std::thread::sleep(Duration::from_millis(2));
        }
        if win.width() > 0 && win.height() > 0 {
            break;
        }
    }
    pump_gtk_main_context(50);
}

fn main() {
    // Initialize GTK 4 + Libadwaita on the OS main thread.
    // On headless CI without a display server, skip gracefully rather than crashing.
    if gtk4::init().is_err() {
        eprintln!("SKIP: GTK 4 display unavailable in headless environment.");
        return;
    }
    adw::init().expect("libadwaita init");

    test_rich_gtk4_and_libadwaita_widget_reconciliation();
    test_incremental_widget_identity_controls_and_zero_css_warnings();
    test_dialogs_modals_and_lifecycle_overlays_mounted();
    test_aria_live_announce_never_spams_on_unchanged_reconcile();
    test_async_image_off_ui_thread_decode_and_picture_render();
    test_2000_depth_iterative_reconcile_and_drop();
    test_wai_aria_13_attributes_and_relations();
    test_fault_isolation_and_unknown_tag_fallback();
    test_lifecycle_context_and_offline_button_actions();
    test_10000_row_listview_virtualization();
    test_one_way_sheet_modal_and_upward_dismiss();
    test_per_node_scoped_css_providers();
    #[cfg(debug_assertions)]
    test_debug_overlays();
    #[cfg(debug_assertions)]
    test_devtools_stop_no_deadlock_on_gtk_main_thread();

    println!("gtk_widget_reconciler: ALL main-thread GTK 4 + Libadwaita widget tests PASSED!");
}

fn test_rich_gtk4_and_libadwaita_widget_reconciliation() {
    let mut host = LocalVmlMockHost::new(gtk_profile_gnome_wayland_dark());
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
            state: FyreControlState::Text { value, .. },
            edit_revision,
        }) if *node_id == tf_id && value == "Grace" && *edit_revision >= 1
    )));

    // Verify GeometrySnapshot populated and ZERO GTK 4 CSS parsing warnings!
    assert!(session.geometry.tracked_count() >= 30);
    assert!(session.geometry.layout_box(btn_id).is_some());
    assert!(
        reconciler.css_parse_errors().is_empty(),
        "unexpected GTK CSS parse warnings: {:?}",
        reconciler.css_parse_errors()
    );
}

fn test_incremental_widget_identity_controls_and_zero_css_warnings() {
    let mut host = LocalVmlMockHost::new(gtk_profile_gnome_wayland_dark());
    host.register_stylesheet(
        "/styles/inc.vss",
        VSS_MEDIA_TYPE,
        r#"
        :root {
            padding(16);
        }
        .centered-box {
            max_width(420);
            max_height(260);
            opacity(0.5);
            scale(1.2);
            rotate(15);
            cursor(pointer);
        }
        .aligned-label {
            text_align(center);
        }
        "#,
    );
    host.register_static_route(
        "/incremental",
        r##"<!doctype gtk+vml>
        <vml>
          <head>
            <title>Incremental Identity Test</title>
            <link rel="stylesheet" type="text/gtk+vss" href="/styles/inc.vss" />
          </head>
          <body>
            <VStack id="root-col" spacing="8">
              <Text id="live-counter" class="aligned-label">Count: 0</Text>
              <VStack id="styled-box" class="centered-box" style="on_click(box_tapped)">
                <Circle id="shape-circle" diameter="72" style="fill(#e5a50a); stroke(#f9f06b, 2)" />
                <Canvas id="shape-canvas" width="120" height="72" style="fill(#3584e4)" />
              </VStack>
              <TextField id="inc-entry" value="Ada" placeholder="Name" />
              <SearchBar id="inc-search" value="" placeholder="Search" />
              <DatePicker id="inc-date" value="2026-12-13" />
              <PreferencesGroup title="Rows">
                <ActionRow title="Row Toggle">
                  <Toggle id="inc-toggle" checked="true" />
                </ActionRow>
                <ExpanderRow id="inc-exp-row" title="Details" expanded="true">
                  <Label text="Inner" />
                </ExpanderRow>
              </PreferencesGroup>
              <DisclosureGroup id="inc-disc" label="Notes" isExpanded="true">
                <Text>Disclosure content</Text>
              </DisclosureGroup>
              <Slider id="inc-slider" value="40" min="0" max="100" step="1" />
              <List id="inc-list" selectionMode="single">
                <ActionRow id="row-0" title="First" />
                <ActionRow id="row-1" title="Second" />
              </List>
              <Menu id="inc-menu" label="Actions" icon="open-menu-symbolic">
                <Button label="Item" />
              </Menu>
              <Image id="inc-pic" src="" style="resizable(); aspect_ratio(cover)" />
              <Spinner id="inc-spinner" spinning="true" />
              <Link id="link-internal" destination="/vss" label="Go VSS" />
              <Link id="link-unsafe" destination="javascript:alert(1)" label="Unsafe" />
              <Toast id="inc-toast" title="Saved" revealed="true" />
            </VStack>
          </body>
        </vml>"##,
    );

    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://test.fyre.local/incremental"));

    let mut reconciler = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    reconciler.set_external_uri_launcher_enabled(false);

    // Mount into a real GTK 4 window so layout allocation runs and compute_bounds() yields non-zero boxes!
    let sc = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(reconciler.root_widget())
        .build();
    let win = gtk4::Window::builder()
        .default_width(800)
        .default_height(640)
        .child(&sc)
        .build();
    win.present();

    let reconcile_frame = |eng: &FyreEngine<LocalVmlMockHost>, rec: &mut FyreGtkReconciler, reduced: bool| {
        let sess = eng.session(tab).unwrap();
        rec.reconcile_with_geometry_arc(
            &sess.store,
            &[],
            reduced,
            None,
            Some(&sess.geometry),
            Some(Arc::clone(&sess.geometry)),
        );
    };

    reconcile_frame(&engine, &mut reconciler, false);
    pump_until_allocated(&win, 800);

    // 1. ZERO invalid GTK 4 CSS warnings!
    assert!(
        reconciler.css_parse_errors().is_empty(),
        "GTK CSS parser reported warnings: {:?}",
        reconciler.css_parse_errors()
    );
    let css = reconciler.compiled_css();
    assert!(css.contains("padding: 16px;"), ":root padding(16) missing from CSS: {css}");
    assert!(!css.contains("max-width:"), "invalid GTK CSS max-width emitted: {css}");
    assert!(!css.contains("max-height:"), "invalid GTK CSS max-height emitted: {css}");
    assert!(!css.contains("text-align:"), "invalid GTK CSS text-align emitted: {css}");
    assert!(!css.contains("opacity:"), "double opacity CSS emitted: {css}");
    assert!(
        css.contains("transform: scale(1.2) rotate(15deg);"),
        "expected concatenated scale+rotate transform in CSS: {css}"
    );

    let find = |eng: &FyreEngine<LocalVmlMockHost>, xml_id: &str| {
        eng.session(tab).unwrap().store.find_by_xml_id(xml_id).unwrap()
    };
    let circle_id = find(&engine, "shape-circle");
    let circle_rule_prefix = format!(".fyre-n-{}", circle_id.0);
    assert!(
        !css.contains(&circle_rule_prefix),
        "Circle fill()/stroke() must draw in Cairo, NOT emit CSS background/border: {css}"
    );

    // Verify native property mappings (GTK 4 quantizes opacity to 8-bit 128/255 ≈ 0.502)
    let styled_box_w = reconciler.widget(find(&engine, "styled-box")).unwrap().clone();
    assert!(
        (styled_box_w.opacity() - 0.5).abs() < 0.01,
        "opacity must be applied once (~0.5), got {}",
        styled_box_w.opacity()
    );
    assert!(styled_box_w.cursor().is_some(), "cursor(pointer) must attach GdkCursor");

    let lbl_id = find(&engine, "live-counter");
    let lbl_w1 = reconciler.widget(lbl_id).unwrap().clone();
    let lbl1 = lbl_w1.downcast_ref::<gtk4::Label>().unwrap();
    assert!((lbl1.xalign() - 0.5).abs() < 1e-5);
    assert_eq!(lbl1.justify(), gtk4::Justification::Center);

    let toggle_w = reconciler.widget(find(&engine, "inc-toggle")).unwrap().clone();
    assert_eq!(toggle_w.valign(), gtk4::Align::Center);
    assert!(toggle_w.downcast_ref::<gtk4::Switch>().unwrap().is_active());

    let menu_w = reconciler.widget(find(&engine, "inc-menu")).unwrap().clone();
    let mb = menu_w.downcast_ref::<gtk4::MenuButton>().unwrap();
    let mb_child = mb.child().expect("MenuButton with icon+label uses ButtonContent child");
    let bc = mb_child.downcast_ref::<adw::ButtonContent>().expect("adw::ButtonContent");
    assert_eq!(bc.label().as_str(), "Actions");
    assert_eq!(bc.icon_name().as_str(), "open-menu-symbolic");

    let pic_w = reconciler.widget(find(&engine, "inc-pic")).unwrap().clone();
    let pic = pic_w.downcast_ref::<gtk4::Picture>().unwrap();
    assert_eq!(pic.content_fit(), gtk4::ContentFit::Cover);

    // Capture exact widget identities across all interactive controls before Frame 2..6
    let entry_id = find(&engine, "inc-entry");
    let search_id = find(&engine, "inc-search");
    let date_id = find(&engine, "inc-date");
    let exp_row_id = find(&engine, "inc-exp-row");
    let disc_id = find(&engine, "inc-disc");
    let slider_id = find(&engine, "inc-slider");
    let list_id = find(&engine, "inc-list");
    let spinner_id = find(&engine, "inc-spinner");
    let root_col_id = find(&engine, "root-col");
    let link_internal_id = find(&engine, "link-internal");
    let link_unsafe_id = find(&engine, "link-unsafe");

    let entry_w1 = reconciler.widget(entry_id).unwrap().clone();
    let search_w1 = reconciler.widget(search_id).unwrap().clone();
    let date_w1 = reconciler.widget(date_id).unwrap().clone();
    let exp_row_w1 = reconciler.widget(exp_row_id).unwrap().clone();
    let disc_w1 = reconciler.widget(disc_id).unwrap().clone();
    let slider_w1 = reconciler.widget(slider_id).unwrap().clone();
    let list_w1 = reconciler.widget(list_id).unwrap().clone();

    // Verify initial DatePicker honors VML value="2026-12-13" (does NOT revert to today!)
    let cal1 = date_w1.downcast_ref::<gtk4::Calendar>().unwrap();
    assert_eq!((cal1.date().year(), cal1.date().month(), cal1.date().day_of_month()), (2026, 12, 13));

    // Verify post-allocation GeometrySnapshot captured REAL non-zero layout bounds!
    let entry_rect = engine
        .session(tab)
        .unwrap()
        .geometry
        .layout_box(entry_id)
        .expect("entry geometry");
    assert!(
        entry_rect.width > 10.0 && entry_rect.height > 10.0,
        "expected real allocated non-zero layout box, got {entry_rect:?} (win realized={} mapped={} {}x{}, root={}x{}, entry={}x{}, bounds={:?})",
        win.is_realized(),
        win.is_mapped(),
        win.width(),
        win.height(),
        reconciler.root_widget().width(),
        reconciler.root_widget().height(),
        entry_w1.width(),
        entry_w1.height(),
        entry_w1.compute_bounds(reconciler.root_widget())
    );

    // ---- Frame 2: Type into Entry, move cursor, dispatch EditControl, reconcile -> identity + cursor preserved! ----
    let entry = entry_w1.downcast_ref::<gtk4::Entry>().unwrap();
    entry.set_text("Grace Hopper");
    entry.set_position(5);
    for ev in reconciler.drain_events() {
        if let GtkReconcilerEvent::Input(inp) = ev {
            engine.dispatch_input(tab, inp);
        }
    }
    reconcile_frame(&engine, &mut reconciler, false);
    assert_eq!(reconciler.widget(entry_id).unwrap(), &entry_w1, "TextField widget MUST NOT be torn down!");
    assert_eq!(entry.text().as_str(), "Grace Hopper");
    assert_eq!(entry.position(), 5, "TextField cursor position must survive reconcile!");

    // ---- Frame 3: Type into SearchEntry -> immediate connect_changed sync (no 150ms wipe!) ----
    let se = search_w1.downcast_ref::<gtk4::SearchEntry>().unwrap();
    se.set_text("wayland");
    let search_evs = reconciler.drain_events();
    assert!(
        search_evs.iter().any(|e| matches!(
            e,
            GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
                node_id,
                state: FyreControlState::Text { value, .. },
                edit_revision,
            }) if *node_id == search_id && value == "wayland" && *edit_revision >= 1
        )),
        "SearchBar must emit immediate EditControl on connect_changed: {search_evs:?}"
    );
    for ev in search_evs {
        if let GtkReconcilerEvent::Input(inp) = ev {
            engine.dispatch_input(tab, inp);
        }
    }
    reconcile_frame(&engine, &mut reconciler, false);
    assert_eq!(reconciler.widget(search_id).unwrap(), &search_w1);
    assert_eq!(se.text().as_str(), "wayland");

    // ---- Frame 4: Select date 2025-07-04 on Calendar -> persists cleanly across reconcile! ----
    let dt_target = glib::DateTime::from_local(2025, 7, 4, 0, 0, 0.0).unwrap();
    #[allow(deprecated)]
    cal1.select_day(&dt_target);
    let date_evs = reconciler.drain_events();
    assert!(
        date_evs.iter().any(|e| matches!(
            e,
            GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
                node_id,
                state: FyreControlState::Date(d),
                edit_revision,
            }) if *node_id == date_id && d == "2025-07-04" && *edit_revision >= 1
        )),
        "DatePicker must emit EditControl::Date: {date_evs:?}"
    );
    for ev in date_evs {
        if let GtkReconcilerEvent::Input(inp) = ev {
            engine.dispatch_input(tab, inp);
        }
    }
    reconcile_frame(&engine, &mut reconciler, false);
    assert_eq!(reconciler.widget(date_id).unwrap(), &date_w1);
    assert_eq!((cal1.date().year(), cal1.date().month(), cal1.date().day_of_month()), (2025, 7, 4));

    // ---- Frame 5: Toggle ExpanderRow, DisclosureGroup, Slider, List -> all emit EditControl & persist! ----
    let exp_row = exp_row_w1.downcast_ref::<adw::ExpanderRow>().unwrap();
    exp_row.set_expanded(false);
    let disc = disc_w1.downcast_ref::<gtk4::Expander>().unwrap();
    disc.set_expanded(false);
    let scale = slider_w1.downcast_ref::<gtk4::Scale>().unwrap();
    scale.set_value(82.0);
    let list = list_w1.downcast_ref::<gtk4::ListView>().expect("virtualized gtk4::ListView");
    let sel_model = list
        .model()
        .expect("ListView model")
        .downcast::<gtk4::SingleSelection>()
        .expect("SingleSelection");
    assert_eq!(sel_model.n_items(), 2);
    sel_model.set_selected(1);

    let ctrl_evs = reconciler.drain_events();
    assert!(ctrl_evs.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
            node_id,
            state: FyreControlState::Checked(false),
            ..
        }) if *node_id == exp_row_id
    )));
    assert!(ctrl_evs.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
            node_id,
            state: FyreControlState::Checked(false),
            ..
        }) if *node_id == disc_id
    )));
    assert!(ctrl_evs.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
            node_id,
            state: FyreControlState::Selection(sel),
            ..
        }) if *node_id == list_id && sel.first().map(String::as_str) == Some("row-1")
    )));
    for ev in ctrl_evs {
        if let GtkReconcilerEvent::Input(inp) = ev {
            engine.dispatch_input(tab, inp);
        }
    }
    reconcile_frame(&engine, &mut reconciler, false);
    assert_eq!(reconciler.widget(exp_row_id).unwrap(), &exp_row_w1);
    assert!(!exp_row.is_expanded());
    assert_eq!(reconciler.widget(disc_id).unwrap(), &disc_w1);
    assert!(!disc.is_expanded());
    assert_eq!(reconciler.widget(slider_id).unwrap(), &slider_w1);
    assert!((scale.value() - 82.0).abs() < 1e-6);
    assert_eq!(reconciler.widget(list_id).unwrap(), &list_w1);
    assert_eq!(sel_model.selected(), 1);

    // ---- Frame 6: Incremental SetText + InsertSubtree + RemoveNode + reduced_motion Spinner ----
    let text_child_id = engine
        .session(tab)
        .unwrap()
        .store
        .node(lbl_id)
        .unwrap()
        .child_ids[0];
    let inserted_id = engine.host().allocate_node_ids(tab, 2).unwrap();
    let inserted_node = FyreSubtreeNode::element(inserted_id, "Text")
        .with_attr("id", "inserted-item")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(inserted_id.0 + 1), "Inserted Live")]);
    let _ = engine.host_mut().emit_ops(
        tab,
        vec![
            RenderOp::SetText { node_id: text_child_id, text: "Count: 42".into() },
            RenderOp::InsertSubtree {
                parent_id: root_col_id,
                previous_sibling_id: Some(lbl_id),
                node: inserted_node,
            },
        ],
    );
    engine.pump_events();
    reconcile_frame(&engine, &mut reconciler, true);

    // Exact widget identities preserved across incremental SetText + InsertSubtree!
    assert_eq!(reconciler.widget(lbl_id).unwrap(), &lbl_w1);
    assert_eq!(lbl1.text().as_str(), "Count: 42");
    assert_eq!(reconciler.widget(entry_id).unwrap(), &entry_w1);
    assert_eq!(
        reconciler
            .widget(inserted_id)
            .unwrap()
            .downcast_ref::<gtk4::Label>()
            .unwrap()
            .text()
            .as_str(),
        "Inserted Live"
    );
    // Spinner stopped on reduced_motion == true
    let sp = reconciler
        .widget(spinner_id)
        .unwrap()
        .downcast_ref::<gtk4::Spinner>()
        .unwrap()
        .clone();
    assert!(!sp.is_spinning(), "Spinner must stop when reduced_motion is active");

    // Incremental RemoveNode removes inserted child while preserving siblings
    let _ = engine
        .host_mut()
        .emit_ops(tab, vec![RenderOp::RemoveNode { node_id: inserted_id }]);
    engine.pump_events();
    reconcile_frame(&engine, &mut reconciler, false);
    assert!(reconciler.widget(inserted_id).is_none());
    assert_eq!(reconciler.widget(entry_id).unwrap(), &entry_w1);
    assert!(sp.is_spinning(), "Spinner resumes when reduced_motion is false");

    // Link: internal `/vss` navigates cleanly; unsafe `javascript:` is blocked!
    let internal_link = reconciler
        .widget(link_internal_id)
        .unwrap()
        .downcast_ref::<gtk4::LinkButton>()
        .unwrap();
    internal_link.emit_by_name::<bool>("activate-link", &[]);
    let link_evs = reconciler.drain_events();
    assert!(link_evs.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::NavigateHref { url, .. } if url == "/vss"
    )));

    let unsafe_link = reconciler
        .widget(link_unsafe_id)
        .unwrap()
        .downcast_ref::<gtk4::LinkButton>()
        .unwrap();
    assert_eq!(unsafe_link.uri().as_str(), "", "unsafe javascript: link must not get fallback URI");
    unsafe_link.emit_by_name::<bool>("activate-link", &[]);
    assert!(
        reconciler.drain_events().is_empty(),
        "clicking unsafe javascript: link must be completely blocked"
    );

    win.close();
}

fn test_dialogs_modals_and_lifecycle_overlays_mounted() {
    // 1. Prompt dialog builds real adw::AlertDialog + editable gtk4::Entry
    let prompt_req = FyreDialogRequest {
        id: 77,
        tab_id: FyreTabId(1),
        kind: FyreDialogKind::Prompt {
            message: "Enter tag:".into(),
            default_text: "FyreCard".into(),
        },
    };
    let (dlg, entry_opt) = build_gtk_alert_dialog(&prompt_req);
    assert_eq!(dlg.heading().as_deref(), Some("Prompt"));
    let entry = entry_opt.expect("Prompt dialog must include real gtk4::Entry");
    assert_eq!(entry.text().as_str(), "FyreCard");
    entry.set_text("CustomWidget");
    assert_eq!(entry.text().as_str(), "CustomWidget");

    // 2. Real mounted FyreLifecycleOverlayHost (`Overlay` & `Replace` + Tier-1 origin check!)
    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/lifecycle",
        r#"<!doctype gtk+vml>
        <vml>
          <head>
            <StatusPage template="disconnected" presentation="overlay" title="Offline Tier 1">
              <Text id="lc-msg" context="errorMessage">Offline</Text>
              <Button id="lc-retry" action="retry" label="Retry" />
            </StatusPage>
            <StatusPage template="error" presentation="replace" title="Error 503 Tier 1">
              <Text id="lc-code" context="statusCode">500</Text>
              <Button id="lc-back" action="back" label="Back" />
            </StatusPage>
          </head>
          <body><Text>Main Live Content</Text></body>
        </vml>"#,
    );
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://showcase.fyre.local/lifecycle"));

    let mut lc_host = FyreLifecycleOverlayHost::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    lc_host.sync(engine.session(tab).unwrap());
    assert!(!lc_host.is_overlay_visible());

    // Trigger simulated offline -> Tier 1 LiveHead Overlay mounted!
    engine.host_mut().set_simulated_offline(true);
    engine.navigate(tab, "https://showcase.fyre.local/uncached");
    {
        let sess = engine.session(tab).unwrap();
        let (tpl, tier) = sess.active_lifecycle.as_ref().expect("active disconnected lifecycle");
        assert_eq!(*tier, FyreLifecycleTemplateTier::LiveHead);
        assert_eq!(tpl.presentation, FyreLifecyclePresentation::Overlay);
        lc_host.sync(sess);
    }
    assert!(lc_host.is_overlay_visible());
    assert!(lc_host.overlay_widget().has_css_class("fyre-lifecycle-scrim"));
    assert!(lc_host.reconciler().widget_count() >= 3);

    // Click Retry button inside mounted lifecycle overlay!
    let retry_btn = find_button_by_label(lc_host.overlay_widget().upcast_ref(), "Retry")
        .expect("mounted Retry button inside lifecycle overlay");
    retry_btn.emit_clicked();
    let evs = lc_host.reconciler_mut().drain_events();
    assert!(evs.iter().any(|e| matches!(e, GtkReconcilerEvent::OfflineAction(a) if a == "retry")));

    // Trigger HTTP 503 -> Tier 1 LiveHead Replace mounted with statusCode="503"!
    engine.host_mut().set_simulated_offline(false);
    engine.host_mut().set_simulated_status("/err503", Some(503));
    engine.navigate(tab, "https://showcase.fyre.local/err503");
    {
        let sess = engine.session(tab).unwrap();
        let (tpl, tier) = sess.active_lifecycle.as_ref().expect("active 503 lifecycle");
        assert_eq!(*tier, FyreLifecycleTemplateTier::LiveHead);
        assert_eq!(tpl.presentation, FyreLifecyclePresentation::Replace);
        lc_host.sync(sess);
    }
    assert!(lc_host.is_overlay_visible());
    assert!(lc_host.overlay_widget().has_css_class("fyre-lifecycle-replace"));
    let back_btn = find_button_by_label(lc_host.overlay_widget().upcast_ref(), "Back")
        .expect("mounted Back button inside replace overlay");
    back_btn.emit_clicked();
    let back_evs = lc_host.reconciler_mut().drain_events();
    assert!(back_evs.iter().any(|e| matches!(e, GtkReconcilerEvent::OfflineAction(a) if a == "back")));
}

fn find_button_by_label(root: &gtk4::Widget, target_label: &str) -> Option<gtk4::Button> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Some(btn) = w.downcast_ref::<gtk4::Button>()
            && btn.label().as_deref() == Some(target_label)
        {
            return Some(btn.clone());
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            stack.push(c.clone());
            child = c.next_sibling();
        }
    }
    None
}

fn test_aria_live_announce_never_spams_on_unchanged_reconcile() {
    let mut store = fyre_gtk::FyreNodeStore::new();
    let root = FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        FyreSubtreeNode::element(FyreNodeId(2), "Text")
            .with_attr("role", "status")
            .with_attr("aria-live", "polite")
            .with_children(vec![FyreSubtreeNode::text(FyreNodeId(3), "Ready")]),
        FyreSubtreeNode::element(FyreNodeId(4), "Text")
            .with_children(vec![FyreSubtreeNode::text(FyreNodeId(5), "Other")]),
    ]);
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

    let reg = Arc::new(fyre_gtk::FyreElementRegistry::new());
    let loader = Arc::new(fyre_gtk::FyreImageLoader::new());
    let mut rec = FyreGtkReconciler::new(reg, loader);

    rec.reconcile(&store, &[], false, None, None);
    assert_eq!(rec.live_announce_count(), 1, "must announce once on initial mount");

    // Mutate unrelated sibling 2x -> live region must NOT re-announce!
    for seq in 2..=3 {
        assert!(
            store
                .apply_commit(&RenderCommit {
                    tab_id: FyreTabId(1),
                    sequence: seq,
                    timestamp_ns: 0,
                    style_table: Vec::new(),
                    ops: vec![RenderOp::SetText {
                        node_id: FyreNodeId(5),
                        text: format!("Other {seq}"),
                    }],
                    diagnostics: Vec::new(),
                })
                .applied
        );
        rec.reconcile(&store, &[], false, None, None);
    }
    assert_eq!(rec.live_announce_count(), 1, "live region must NOT spam on unrelated updates");

    // Now actually change the live-region text -> announces once more
    assert!(
        store
            .apply_commit(&RenderCommit {
                tab_id: FyreTabId(1),
                sequence: 4,
                timestamp_ns: 0,
                style_table: Vec::new(),
                ops: vec![RenderOp::SetText { node_id: FyreNodeId(3), text: "Saved!".into() }],
                diagnostics: Vec::new(),
            })
            .applied
    );
    rec.reconcile(&store, &[], false, None, None);
    assert_eq!(rec.live_announce_count(), 2, "live region must announce when text changes");
}

fn test_async_image_off_ui_thread_decode_and_picture_render() {
    // Minimal valid 1x1 RGBA PNG
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    struct PngFetcher;
    impl FyreImageResourceFetcher for PngFetcher {
        fn fetch_image_data(&self, _url: &str, _max_bytes: usize) -> Result<FetchedResource, String> {
            Ok(FetchedResource {
                data: TINY_PNG.to_vec(),
                mime_type: Some("image/png".into()),
                status_code: Some(200),
                etag: None,
            })
        }
    }

    let mut host = LocalVmlMockHost::default();
    host.register_static_route(
        "/img",
        r#"<!doctype gtk+vml><vml><body>
          <AsyncImage id="hero-img" src="https://cdn.fyre.local/tiny.png">
            <VStack template="phase.empty"><Text>Loading...</Text></VStack>
            <VStack template="phase.success"><Badge>Loaded</Badge></VStack>
          </AsyncImage>
        </body></vml>"#,
    );
    let mut engine = FyreEngine::new(host);
    engine.image_loader().set_fetcher(Arc::new(PngFetcher));
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://test.fyre.local/img"));

    let mut rec = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    // Installing event callback activates non-blocking off-UI-thread fetch & decode!
    rec.set_event_callback(|| {});
    let sess = engine.session(tab).unwrap();
    let img_id = sess.store.find_by_xml_id("hero-img").unwrap();
    rec.reconcile(&sess.store, &[], false, None, None);

    // Wait for background thread decode to emit AsyncImageReady on main context
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut got_ready = false;
    while Instant::now() < deadline {
        pump_gtk_main_context(10);
        for ev in rec.drain_events() {
            if ev == GtkReconcilerEvent::AsyncImageReady(img_id) {
                rec.mark_async_image_ready(img_id);
                got_ready = true;
            }
        }
        if got_ready {
            break;
        }
    }
    assert!(got_ready, "expected off-UI-thread AsyncImageReady notification");

    rec.reconcile(&sess.store, &[], false, None, None);
    let img_box = rec
        .widget(img_id)
        .unwrap()
        .downcast_ref::<gtk4::Box>()
        .expect("AsyncImage container");
    let first = img_box.first_child().expect("Picture widget");
    let pic = first
        .downcast_ref::<gtk4::Picture>()
        .expect("AsyncImage phase.success must render real gtk4::Picture");
    assert!(pic.paintable().is_some(), "decoded gdk::Texture must be attached to Picture");
    assert!(first.next_sibling().is_some(), "phase.success slot child must also remain mounted");
}

fn test_2000_depth_iterative_reconcile_and_drop() {
    let depth = 2_000u64;
    let mut root = FyreSubtreeNode::element(FyreNodeId(depth), "Text")
        .with_children(vec![FyreSubtreeNode::text(FyreNodeId(depth + 1), "deep-leaf")]);
    for id in (1..depth).rev() {
        root = FyreSubtreeNode::element(FyreNodeId(id), "VStack").with_children(vec![root]);
    }
    let mut store = fyre_gtk::FyreNodeStore::new();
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

    let reg = Arc::new(fyre_gtk::FyreElementRegistry::new());
    let loader = Arc::new(fyre_gtk::FyreImageLoader::new());
    let mut rec = FyreGtkReconciler::new(reg, loader);
    rec.reconcile(&store, &[], false, None, None);
    assert_eq!(rec.widget_count(), 2_000);
    let leaf = rec
        .widget(FyreNodeId(depth))
        .unwrap()
        .downcast_ref::<gtk4::Label>()
        .unwrap();
    assert_eq!(leaf.text().as_str(), "deep-leaf");
    drop(rec);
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
        ops: vec![RenderOp::ReplaceRoot { root }],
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

fn test_10000_row_listview_virtualization() {
    // Construct a 10,000-row <List>, 10,000-row <LazyVStack>, and 500-row <Table>
    let mut next_id = 10u64;
    let mut make_rows = |count: usize, prefix: &str| -> Vec<FyreSubtreeNode> {
        let mut rows = Vec::with_capacity(count);
        for i in 0..count {
            let id = next_id;
            next_id += 1;
            rows.push(
                FyreSubtreeNode::element(FyreNodeId(id), "ActionRow")
                    .with_attr("id", format!("{prefix}-{i}"))
                    .with_attr("title", format!("Item #{i}")),
            );
        }
        rows
    };

    let list_rows = make_rows(10_000, "row");
    let lazy_rows = make_rows(10_000, "lazy");
    let mut table_rows = Vec::with_capacity(500);
    for i in 0..500 {
        let row_id = next_id;
        let cell_id = next_id + 1;
        next_id += 2;
        table_rows.push(
            FyreSubtreeNode::element(FyreNodeId(row_id), "TableRow")
                .with_attr("id", format!("tbl-{i}"))
                .with_children(vec![
                    FyreSubtreeNode::element(FyreNodeId(cell_id), "TableCell")
                        .with_attr("text", format!("Cell #{i}")),
                ]),
        );
    }

    let root = FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        FyreSubtreeNode::element(FyreNodeId(2), "List")
            .with_attr("selectionMode", "single")
            .with_children(list_rows),
        FyreSubtreeNode::element(FyreNodeId(3), "LazyVStack")
            .with_attr("selectionMode", "single")
            .with_children(lazy_rows),
        FyreSubtreeNode::element(FyreNodeId(4), "Table")
            .with_attr("selectionMode", "single")
            .with_children(table_rows),
    ]);

    let mut store = fyre_gtk::FyreNodeStore::new();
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
    assert_eq!(store.node_count(), 21_004);

    let reg = Arc::new(fyre_gtk::FyreElementRegistry::new());
    let loader = Arc::new(fyre_gtk::FyreImageLoader::new());
    let mut rec = FyreGtkReconciler::new(reg, loader);

    let t0 = Instant::now();
    rec.reconcile(&store, &[], false, None, None);
    let elapsed = t0.elapsed();

    // Virtualization invariant: ONLY the 4 container widgets (VStack + List + LazyVStack + Table)
    // are instantiated in `rec.nodes`, NEVER 20,500 eager GTK row widgets!
    assert_eq!(
        rec.widget_count(),
        4,
        "virtualized ListView must NOT eagerly mount 20,500 row widgets!"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "virtualized 20,500-row reconcile took too long: {elapsed:?}"
    );

    let lv = rec
        .widget(FyreNodeId(2))
        .unwrap()
        .downcast_ref::<gtk4::ListView>()
        .expect("<List> must use gtk4::ListView");
    let sel = lv
        .model()
        .unwrap()
        .downcast::<gtk4::SingleSelection>()
        .expect("SingleSelection model");
    assert_eq!(sel.n_items(), 10_000);

    let lazy_lv = rec
        .widget(FyreNodeId(3))
        .unwrap()
        .downcast_ref::<gtk4::ListView>()
        .expect("<LazyVStack> must use gtk4::ListView");
    assert_eq!(lazy_lv.model().unwrap().n_items(), 10_000);

    let tbl_box = rec
        .widget(FyreNodeId(4))
        .unwrap()
        .downcast_ref::<gtk4::Box>()
        .expect("<Table> container box");
    let tbl_lv = tbl_box
        .last_child()
        .expect("<Table> ListView child")
        .downcast::<gtk4::ListView>()
        .expect("<Table> must use virtualized gtk4::ListView");
    assert_eq!(tbl_lv.model().unwrap().n_items(), 500);

    // Selecting row 5,432 emits unidirectional EditControl::Selection(["row-5432"])
    sel.set_selected(5_432);
    let evs = rec.drain_events();
    assert!(evs.iter().any(|e| matches!(
        e,
        GtkReconcilerEvent::Input(FyreInputEvent::EditControl {
            node_id,
            state: FyreControlState::Selection(keys),
            edit_revision,
        }) if *node_id == FyreNodeId(2)
            && keys.first().map(String::as_str) == Some("row-5432")
            && *edit_revision >= 1
    )));
}

fn test_one_way_sheet_modal_and_upward_dismiss() {
    let mut host = LocalVmlMockHost::new(gtk_profile_gnome_wayland_dark());
    host.register_static_route(
        "/sheet",
        r#"<!doctype gtk+vml>
        <vml><body>
          <VStack id="host-stack"
                  is-presented="true"
                  title="Sheet Title"
                  style="sheet(attr(is-presented, type(boolean), false), :content)">
            <Text>Main Body</Text>
            <VStack template="content"><Text>Sheet Body</Text></VStack>
          </VStack>
        </body></vml>"#,
    );
    let mut engine = FyreEngine::new(host);
    engine.start().expect("start");
    let tab = engine.open_tab(Some("https://test.fyre.local/sheet"));

    let mut rec = FyreGtkReconciler::new(
        Arc::clone(engine.registry()),
        Arc::clone(engine.image_loader()),
    );
    let sess = engine.session(tab).unwrap();
    let host_id = sess.store.find_by_xml_id("host-stack").expect("host-stack");
    rec.reconcile(&sess.store, &[], false, None, None);

    let dlg = rec
        .modal_dialog(host_id)
        .expect("one-way sheet(attr(is-presented)) must create adw::Dialog")
        .clone();
    assert_eq!(dlg.title().as_str(), "Sheet Title");

    // Emit the Libadwaita dialog "closed" signal (as when user clicks close or presses Escape)
    dlg.emit_by_name::<()>("closed", &[]);
    let evs = rec.drain_events();
    assert!(
        evs.iter().any(|e| matches!(
            e,
            GtkReconcilerEvent::Input(FyreInputEvent::CustomEvent {
                node_id,
                name,
                ..
            }) if *node_id == host_id && name == "dismiss"
        )),
        "closing one-way sheet dialog MUST emit upward 'dismiss' CustomEvent: {evs:?}"
    );
    // Strict unidirectional invariant: DOM attribute `is-presented` MUST remain untouched locally!
    assert_eq!(
        sess.store.node(host_id).unwrap().attr("is-presented"),
        Some("true"),
        "DOM attribute MUST NEVER be mutated locally on dialog close!"
    );
}

fn test_per_node_scoped_css_providers() {
    let mut store = fyre_gtk::FyreNodeStore::new();
    let root = FyreSubtreeNode::element(FyreNodeId(1), "VStack").with_children(vec![
        FyreSubtreeNode::element(FyreNodeId(2), "Card").with_attr("style", "background(#283040)"),
        FyreSubtreeNode::element(FyreNodeId(3), "Text")
            .with_children(vec![FyreSubtreeNode::text(FyreNodeId(4), "Plain")]),
    ]);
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

    let reg = Arc::new(fyre_gtk::FyreElementRegistry::new());
    let loader = Arc::new(fyre_gtk::FyreImageLoader::new());
    let mut rec = FyreGtkReconciler::new(reg, loader);
    rec.reconcile(&store, &[], false, None, None);
    assert_eq!(
        rec.scoped_css_provider_count(),
        1,
        "only styled node 2 should hold a scoped CssProvider"
    );

    // Removing styled node 2 cleans up its scoped CssProvider immediately
    assert!(
        store
            .apply_commit(&RenderCommit {
                tab_id: FyreTabId(1),
                sequence: 2,
                timestamp_ns: 0,
                style_table: Vec::new(),
                ops: vec![RenderOp::RemoveNode { node_id: FyreNodeId(2) }],
                diagnostics: Vec::new(),
            })
            .applied
    );
    rec.reconcile(&store, &[], false, None, None);
    assert_eq!(rec.scoped_css_provider_count(), 0, "removed node CssProvider must be cleaned up");
}

#[cfg(debug_assertions)]
fn test_devtools_stop_no_deadlock_on_gtk_main_thread() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut engine = FyreEngine::new(LocalVmlMockHost::default());
    engine.start().expect("start");
    let info = engine
        .start_devtools(&fyre_bridge::FyreDevToolsOptions {
            enabled: true,
            host: "127.0.0.1".into(),
            port: 0,
            enable_mcp: true,
            mcp_port: 0,
        })
        .expect("start devtools");
    let token = engine
        .devtools_server()
        .expect("devtools server")
        .bearer_token()
        .to_owned();
    let port = info.port;

    // Fire a concurrent capability invocation (which dispatches onto GTK main context)
    // while the GTK main thread calls `stop_devtools()` — MUST NOT deadlock!
    let client_thread = std::thread::spawn(move || {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"fyre.invokeCapability","arguments":{"capability":"fyre.haptics","method":"trigger","argsJson":"{\"style\":\"light\"}"}}}"#;
            let req = format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(req.as_bytes());
            let mut buf = String::new();
            let _ = stream.read_to_string(&mut buf);
        }
    });

    std::thread::sleep(Duration::from_millis(10));
    let t0 = Instant::now();
    engine.stop_devtools();
    let stop_elapsed = t0.elapsed();
    let _ = client_thread.join();

    assert!(
        stop_elapsed < Duration::from_secs(2),
        "DevToolsServer::stop() on GTK main thread took too long / deadlocked: {stop_elapsed:?}"
    );
}
