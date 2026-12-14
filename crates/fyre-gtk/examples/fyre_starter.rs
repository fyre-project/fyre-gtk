//! Minimal standalone Fyre GTK 4 + Libadwaita starter application (`SPEC.md` §12.2).
//!
//! Proves clean Layer-2-only linkage (`fyre-gtk` + `fyre-bridge`, ZERO showcase or
//! Layer-3 privacy crate dependencies) and demonstrates boot-time `DialectManifest`
//! publication, custom view & modifier registration, native menu bar/accelerators,
//! persistent `FyreEngine` + `FyreGtkReconciler` ownership, and live incremental updates.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use fyre_bridge::{FyreHost, FyreInputEvent, LocalVmlMockHost, RenderOp};
use fyre_gtk::{
    FyreEngine, FyreGtkReconciler, GtkReconcilerEvent, VSS_MEDIA_TYPE,
    gtk_profile_detect_from_env,
};
use gtk4::{gio, glib};
use gtk4::prelude::*;
use libadwaita as adw;

const STARTER_VSS: &str = r#"
@layer components {
  .starter-card {
    background(#242b38);
    color(#f6f8fa);
    border_radius(14);
    border(1, #3d485c);
    padding(20);
  }
}
"#;

const STARTER_VML: &str = r#"<!doctype gtk+vml>
<vml>
  <head>
    <title>Fyre GTK Starter</title>
    <link rel="stylesheet" type="text/gtk+vss" href="/styles/starter.vss" />
  </head>
  <body>
    <Clamp maximumSize="560">
      <Card class="starter-card" title="Hello from Fyre GTK 4">
        <VStack spacing="12">
          <Heading level="2">Native Libadwaita + VML 2.0</Heading>
          <Text id="starter-status">Driven by crane-mock with an immutable boot-time DialectManifest.</Text>
          <StarterPill label="Custom Native GTK View" />
          <Button id="btn-hello" label="Get Started" variant="suggested" />
        </VStack>
      </Card>
    </Clamp>
  </body>
</vml>
"#;

fn main() {
    let app = adw::Application::builder()
        .application_id("dev.fyre.gtk.starter")
        .build();

    app.connect_activate(|app| {
        if let Some(existing) = app.active_window() {
            existing.present();
            return;
        }

        let menubar = gio::Menu::new();
        let file_menu = gio::Menu::new();
        file_menu.append(Some("Close Window"), Some("win.close"));
        file_menu.append(Some("Quit"), Some("app.quit"));
        menubar.append_submenu(Some("File"), &file_menu);
        app.set_menubar(Some(&menubar));
        app.set_accels_for_action("app.quit", &["<Primary>q"]);
        app.set_accels_for_action("win.close", &["<Primary>w"]);

        let mut host = LocalVmlMockHost::new(gtk_profile_detect_from_env(720, 480));
        host.register_stylesheet("/styles/starter.vss", VSS_MEDIA_TYPE, STARTER_VSS);
        host.register_static_route("/", STARTER_VML);

        let mut engine = FyreEngine::new(host);

        // Register a custom view & custom modifier BEFORE `engine.start()` (`SPEC.md` §3.5)
        engine
            .register_view(
                "StarterPill",
                None,
                Arc::new(|node, _| {
                    let lbl = gtk4::Label::new(Some(node.attr("label").unwrap_or("Pill")));
                    lbl.add_css_class("fyre-badge");
                    lbl.upcast()
                }),
            )
            .expect("register custom StarterPill view");

        engine
            .register_modifier(
                "accent_tint",
                Arc::new(|_call, style| {
                    style.css_declarations.insert("color".into(), "#62a0ea".into());
                    Ok(())
                }),
            )
            .expect("register custom accent_tint modifier");

        engine.start().expect("publish immutable boot-time DialectManifest");
        let tab_id = engine.open_tab(Some("https://starter.fyre.local/"));

        let reconciler = Rc::new(RefCell::new(FyreGtkReconciler::new(
            Arc::clone(engine.registry()),
            Arc::clone(engine.image_loader()),
        )));
        let engine = Rc::new(RefCell::new(engine));
        let clicks = Rc::new(Cell::new(0u32));

        // Initial render
        {
            let eng = engine.borrow();
            if let Some(session) = eng.session(tab_id) {
                reconciler.borrow_mut().reconcile_with_geometry_arc(
                    &session.store,
                    &[],
                    session.reduced_motion,
                    None,
                    Some(&session.geometry),
                    Some(Arc::clone(&session.geometry)),
                );
            }
        }

        // Event-driven incremental updates (keeps `engine` & `reconciler` alive!)
        {
            let eng = Rc::clone(&engine);
            let rec = Rc::clone(&reconciler);
            let clicks_c = Rc::clone(&clicks);
            reconciler.borrow_mut().set_event_callback(move || {
                let events = rec.borrow_mut().drain_events();
                let mut mutated = false;
                for ev in events {
                    if let GtkReconcilerEvent::Input(FyreInputEvent::Activate { node_id }) = ev {
                        let is_hello = eng
                            .borrow()
                            .session(tab_id)
                            .and_then(|s| s.store.node(node_id))
                            .and_then(|n| n.attr("id"))
                            == Some("btn-hello");
                        if is_hello {
                            let next = clicks_c.get() + 1;
                            clicks_c.set(next);
                            let target = eng.borrow().session(tab_id).and_then(|s| {
                                let el = s.store.find_by_xml_id("starter-status")?;
                                s.store.node(el)?.child_ids.first().copied().or(Some(el))
                            });
                            if let Some(tid) = target {
                                let _ = eng.borrow_mut().host_mut().emit_ops(
                                    tab_id,
                                    vec![RenderOp::SetText {
                                        node_id: tid,
                                        text: format!("Get Started clicked {next} time(s) via incremental RenderOp::SetText!"),
                                    }],
                                );
                                eng.borrow_mut().pump_events();
                                mutated = true;
                            }
                        }
                    }
                }
                if mutated {
                    let e = eng.borrow();
                    if let Some(session) = e.session(tab_id) {
                        rec.borrow_mut().reconcile_with_geometry_arc(
                            &session.store,
                            &[],
                            session.reduced_motion,
                            None,
                            Some(&session.geometry),
                            Some(Arc::clone(&session.geometry)),
                        );
                    }
                }
            });
        }

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(reconciler.borrow().root_widget()));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Fyre GTK Starter")
            .default_width(720)
            .default_height(480)
            .content(&toolbar)
            .build();

        // Retain `engine` & `reconciler` for the full window lifetime + clean shutdown
        let eng_close = Rc::clone(&engine);
        let rec_keep = Rc::clone(&reconciler);
        window.connect_close_request(move |_| {
            let _keep_alive = &rec_keep;
            eng_close.borrow_mut().flush_storage();
            eng_close.borrow_mut().host_mut().shutdown();
            glib::Propagation::Proceed
        });

        let act_quit = gio::SimpleAction::new("quit", None);
        let app_weak = app.downgrade();
        act_quit.connect_activate(move |_, _| {
            if let Some(a) = app_weak.upgrade() {
                a.quit();
            }
        });
        app.add_action(&act_quit);

        let act_close = gio::SimpleAction::new("close", None);
        let win_weak = window.downgrade();
        act_close.connect_activate(move |_, _| {
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
        });
        window.add_action(&act_close);

        window.present();
    });

    let _ = app.run_with_args::<&str>(&[]);
}
