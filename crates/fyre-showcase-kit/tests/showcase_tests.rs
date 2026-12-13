//! Layer 4 (`fyre-showcase-kit`) conformance tests covering Category 9 (`SPEC.md` §12.1):
//! - Full 16-route zero-diagnostic sweep
//! - Live RFC 9110 `Accept` negotiation across GNOME Wayland Dark, Adwaita Light, Phosh, macOS
//! - 3-tab syntax-highlighted Source Inspector (`VML`, `gtk.vss`, `tokens.vss`) + Copy (`fyre.clipboard`)
//! - Interactive counter atomic diff & 200-op `/benchmark` burst

use fyre_bridge::{FyreClientProfile, FyreHost};
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, highlight_vml_pango, highlight_vss_pango,
};

#[test]
fn sixteen_route_zero_diagnostic_sweep() {
    let mut ctrl = ShowcaseController::new(FyreClientProfile::gnome_wayland_dark());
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
    let mut ctrl = ShowcaseController::new(FyreClientProfile::gnome_wayland_dark());
    for (preset, expected_text) in [
        (FyreClientProfile::gnome_wayland_dark(), "GNOME Adaptive Split-View"),
        (FyreClientProfile::gnome_wayland_light(), "theme=adwaita"),
        (FyreClientProfile::mobile_linux_phosh(), "Compact Single-Column Touch Layout (Phosh)"),
        (FyreClientProfile::macos_quartz(), "Retina Quartz Desktop Shell (macOS GTK 4)"),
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
    let mut ctrl = ShowcaseController::new(FyreClientProfile::gnome_wayland_dark());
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
        .invoke_capability("fyre.clipboard", "readString", "{}")
        .expect("read clipboard");
    assert!(clip_read.contains("--fyre-accent"));
}

#[test]
fn benchmark_200_op_burst_succeeds() {
    let mut ctrl = ShowcaseController::new(FyreClientProfile::gnome_wayland_dark());
    ctrl.navigate_to_route("/benchmark");
    let us = ctrl.run_benchmark_burst();
    assert!(us < 5_000_000, "200-op burst took unusually long: {us} µs");
}
