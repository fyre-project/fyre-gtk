//! Minimal standalone Fyre GTK 4 + Libadwaita starter application (`SPEC.md` §12.2).
//!
//! Proves clean Layer-2-only linkage (`fyre-gtk` + `fyre-bridge`, ZERO showcase or
//! Layer-3 privacy crate dependencies) and demonstrates boot-time `DialectManifest`
//! publication, custom view & modifier registration, and live `FyreGtkReconciler` mounting.

use std::sync::Arc;

use fyre_bridge::{FyreClientProfile, LocalVmlMockHost, VSS_MEDIA_TYPE};
use fyre_gtk::{FyreEngine, FyreGtkReconciler};
use gtk4::prelude::*;
use libadwaita as adw;

const STARTER_VSS: &str = r#"
@layer components {
  .starter-card {
    background(#242b38);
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
          <Text>Driven by crane-mock with an immutable boot-time DialectManifest.</Text>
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
        let mut host = LocalVmlMockHost::new(FyreClientProfile::detect_from_env(720, 480));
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

        let mut reconciler = FyreGtkReconciler::new(
            Arc::clone(engine.registry()),
            Arc::clone(engine.image_loader()),
        );
        if let Some(session) = engine.session(tab_id) {
            reconciler.reconcile(&session.store, &[], false, None, Some(&session.geometry));
        }

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(reconciler.root_widget()));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Fyre GTK Starter")
            .default_width(720)
            .default_height(480)
            .content(&toolbar)
            .build();
        window.present();
    });

    let _ = app.run_with_args::<&str>(&[]);
}
