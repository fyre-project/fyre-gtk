//! Layer 4 (`fyre-showcase-kit`) conformance tests covering Category 9 (`SPEC.md` §12.1):
//! - Full 16-route zero-diagnostic sweep
//! - Live RFC 9110 `Accept` negotiation across GNOME Wayland Dark, Adwaita Light, Phosh, macOS
//! - 3-tab syntax-highlighted Source Inspector (`VML`, `gtk.vss`, `tokens.vss`) + Copy (`fyre.clipboard`)
//! - Interactive counter atomic diff & 200-op `/benchmark` burst

use fyre_bridge::FyreHost;
use fyre_gtk::{
    gtk_profile_gnome_wayland_dark, gtk_profile_gnome_wayland_light, gtk_profile_macos_quartz,
    gtk_profile_mobile_linux_phosh,
};
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, highlight_vml_pango, highlight_vss_pango,
};

#[test]
fn sixteen_route_zero_diagnostic_sweep() {
    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    let results = ctrl.run_16_route_check();
    assert_eq!(results.len(), 16);
    assert_eq!(SHOWCASE_ROUTES.len(), 16);

    for res in &results {
        assert!(res.node_count > 0, "route '{}' rendered empty tree", res.path);
        assert!(
            res.unexpected_diagnostics.is_empty(),
            "route '{}' emitted unexpected diagnostics: {:?}",
            res.path,
            res.unexpected_diagnostics
        );
    }

    // `/resiliency` must emit its intentional fault/diagnostic triggers without crashing
    let resiliency = results.iter().find(|r| r.path == "/resiliency").expect("/resiliency");
    assert!(
        resiliency.diagnostic_count >= 4,
        "expected >= 4 resiliency diagnostics, got {}",
        resiliency.diagnostic_count
    );
}

#[test]
fn desktop_native_live_rfc9110_accept_negotiation_all_4_presets() {
    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    for (preset, expected_text) in [
        (gtk_profile_gnome_wayland_dark(), "GNOME Adaptive Split-View"),
        (gtk_profile_gnome_wayland_light(), "theme=adwaita-light"),
        (gtk_profile_mobile_linux_phosh(), "Compact Single-Column Touch Layout (Phosh)"),
        (gtk_profile_macos_quartz(), "Retina Quartz Desktop Shell (macOS GTK 4)"),
    ] {
        ctrl.engine_mut().set_client_profile(preset);
        ctrl.navigate_to_route("/desktop-native");
        let vml = ctrl.active_vml_source();
        assert!(
            vml.contains(expected_text),
            "expected '{expected_text}' in /desktop-native VML:\n{vml}"
        );
    }
}

#[test]
fn three_tab_source_inspector_and_clipboard_copy() {
    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    ctrl.navigate_to_route("/vss");

    // VML tab
    ctrl.set_inspector_tab(InspectorTab::Vml);
    let vml_hi = highlight_vml_pango(ctrl.active_inspector_source());
    assert!(vml_hi.contains("<span"));
    let copy_vml = ctrl.copy_active_source_to_clipboard().expect("copy VML");
    assert!(copy_vml.contains("\"ok\":true"));

    // gtk.vss tab
    ctrl.set_inspector_tab(InspectorTab::GtkVss);
    let vss_hi = highlight_vss_pango(ctrl.active_inspector_source());
    assert!(vss_hi.contains("@import") && vss_hi.contains("@layer"));

    // tokens.vss tab
    ctrl.set_inspector_tab(InspectorTab::TokensVss);
    let tok_hi = highlight_vss_pango(ctrl.active_inspector_source());
    assert!(tok_hi.contains("--fyre-accent"));

    let copy_tok = ctrl.copy_active_source_to_clipboard().expect("copy tokens");
    assert!(copy_tok.contains("\"ok\":true"));
    let clip_read = ctrl
        .engine()
        .host()
        .invoke_capability("fyre.clipboard", "read", "{}")
        .expect("read clipboard");
    assert!(clip_read.contains("--fyre-accent"));
}

#[test]
fn benchmark_200_op_burst_succeeds() {
    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    ctrl.navigate_to_route("/benchmark");
    let us = ctrl.run_benchmark_burst();
    assert!(us < 5_000_000, "200-op burst took unusually long: {us} µs");
    assert_eq!(ctrl.last_bench_us(), us);

    // Verify visible summary text and card subtitle updated (NOT stuck at "0 µs"!)
    let session = ctrl.engine().session(ctrl.tab_id()).expect("session");
    let summary_id = session.store.find_by_xml_id("bench-summary").expect("bench-summary");
    let summary_txt = session.store.text_content(summary_id);
    assert!(
        summary_txt.contains(&format!("{us} µs")),
        "expected visible benchmark summary to contain '{us} µs', got '{summary_txt}'"
    );
    let card_id = session.store.find_by_xml_id("bench-card").expect("bench-card");
    let card_sub = session.store.node(card_id).unwrap().attr("subtitle").unwrap_or("");
    assert!(
        card_sub.contains(&format!("{us} µs")),
        "expected card subtitle to contain '{us} µs', got '{card_sub}'"
    );
}

#[test]
fn showcase_honesty_media_png_typography_sfnt_buttons_lifecycle_and_light_inspector() {
    // 1. /media embedded PNG has valid PNG signature & 280x96 dimensions
    let png = fyre_showcase_kit::fixtures::demo_banner_png_bytes();
    assert_eq!(fyre_gtk::sniff_image_dimensions(&png), Some((280, 96)));

    // 2. /typography embedded SFNT is structurally valid and registers cleanly
    let sfnt = fyre_showcase_kit::fixtures::demo_sfnt_font_bytes();
    assert!(fyre_gtk::is_valid_sfnt(&sfnt));
    assert!(sfnt.len() > 256, "expected real multi-table SFNT, got {} bytes", sfnt.len());

    let mut ctrl = ShowcaseController::new(gtk_profile_gnome_wayland_dark());
    ctrl.navigate_to_route("/typography");
    assert!(
        ctrl.engine().font_registry().match_face("FyreDisplay", 700, fyre_bridge::FyreFontStyle::Normal).is_some(),
        "expected /typography <FontFace> to register FyreDisplay cleanly"
    );

    // 3. /media image loader returns Success with embedded PNG
    let mut diags = Vec::new();
    match ctrl
        .engine()
        .image_loader()
        .load_phase("https://cdn.fyre.local/demo-banner.png", None, &mut diags)
    {
        fyre_gtk::AsyncImagePhase::Success(img) => {
            assert_eq!((img.width, img.height), (280, 96));
        }
        other => panic!("expected Success for /media banner, got {other:?}"),
    }
    assert!(diags.is_empty());

    // 4. /buttons menu-copy actually writes to fyre.clipboard
    ctrl.navigate_to_route("/buttons");
    let copy_id = ctrl
        .engine()
        .session(ctrl.tab_id())
        .unwrap()
        .store
        .find_by_xml_id("menu-copy")
        .expect("menu-copy");
    ctrl.handle_reconciler_events(vec![fyre_gtk::GtkReconcilerEvent::Input(
        fyre_bridge::FyreInputEvent::Activate { node_id: copy_id },
    )]);
    let clip = ctrl
        .engine()
        .host()
        .invoke_capability("fyre.clipboard", "read", "{}")
        .expect("read clipboard");
    assert!(clip.contains("https://fyre.dev/spec"), "clipboard was: {clip}");

    // 5. /lifecycle Tier-1 <head> templates resolve as LiveHead under https://showcase.fyre.local
    ctrl.navigate_to_route("/lifecycle");
    let err_btn_id = ctrl
        .engine()
        .session(ctrl.tab_id())
        .unwrap()
        .store
        .find_by_xml_id("btn-sim-error")
        .expect("btn-sim-error");
    ctrl.handle_reconciler_events(vec![fyre_gtk::GtkReconcilerEvent::Input(
        fyre_bridge::FyreInputEvent::Activate { node_id: err_btn_id },
    )]);
    let (tpl, tier) = ctrl
        .engine()
        .session(ctrl.tab_id())
        .unwrap()
        .active_lifecycle
        .as_ref()
        .expect("active lifecycle template after 503");
    assert_eq!(*tier, fyre_bridge::FyreLifecycleTemplateTier::LiveHead);
    assert_eq!(tpl.presentation, fyre_bridge::FyreLifecyclePresentation::Replace);

    // 6. Light Mode Source Inspector uses dark high-contrast ink (no invisible white text!)
    let light_vml = fyre_showcase_kit::highlight_vml_pango_themed("<Card title=\"Hi\"/>", false);
    assert!(light_vml.contains("#116329") && light_vml.contains("#0550ae"));
    let light_vss = fyre_showcase_kit::highlight_vss_pango_themed("padding(16);", false);
    assert!(light_vss.contains("#1f2328") && !light_vss.contains("#e6edf3"));
}
