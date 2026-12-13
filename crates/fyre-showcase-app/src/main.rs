//! Layer 4 Native GTK 4 + Libadwaita 16-Route Showcase Application (`fyre-gtk-showcase`).
//!
//! CLI Flags (`SPEC.md` §12.2):
//! - `--route /path` (or `--route=/path`): launch directly on a specific showcase screen
//! - `--inspector`: open with the 3-tab syntax-highlighted Source Inspector visible
//! - `--check`: run headless 16-route zero-diagnostic sweep and exit (0 = pass)
//! - `--bench`: run headless Release performance benchmark suite and exit

mod bench;

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use fyre_bridge::{FYRE_DIALECT, FyreClientProfile, crane_mock_version};
use fyre_gtk::FyreGtkReconciler;
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, highlight_vml_pango, highlight_vss_pango,
};
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

const FYRE_MARK_SVG: &[u8] = include_bytes!("../../../assets/fyre-mark.svg");

#[derive(Debug, Clone)]
struct CliConfig {
    initial_route: String,
    open_inspector: bool,
    headless_check: bool,
    headless_bench: bool,
}

impl Default for CliConfig {
    fn default() -> Self {
        Self {
            initial_route: "/counter".to_owned(),
            open_inspector: false,
            headless_check: false,
            headless_bench: false,
        }
    }
}

fn parse_cli_args() -> Result<CliConfig, String> {
    let mut cfg = CliConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--inspector" {
            cfg.open_inspector = true;
        } else if arg == "--check" {
            cfg.headless_check = true;
        } else if arg == "--bench" {
            cfg.headless_bench = true;
        } else if arg == "--route" {
            let Some(route) = args.next() else {
                return Err("missing value after --route".to_owned());
            };
            cfg.initial_route = route;
        } else if let Some(route) = arg.strip_prefix("--route=") {
            cfg.initial_route = route.to_owned();
        } else if arg == "--help" || arg == "-h" {
            println!(
                "fyre-gtk-showcase — Fyre Native GTK 4 + Libadwaita 16-Route Showcase\n\n\
                 USAGE:\n  fyre-gtk-showcase [--route /path] [--inspector] [--check] [--bench]\n"
            );
            std::process::exit(0);
        } else {
            return Err(format!("unknown argument: {arg}"));
        }
    }
    Ok(cfg)
}

fn run_headless_check() -> ExitCode {
    let mut ctrl = ShowcaseController::new(FyreClientProfile::gnome_wayland_dark());
    let results = ctrl.run_16_route_check();
    let mut failures = 0usize;
    println!(
        "=== Fyre GTK 16-Route Headless Conformance Check (dialect={FYRE_DIALECT}, crane-mock={}) ===",
        crane_mock_version()
    );
    for r in &results {
        let status = if r.node_count > 0 && r.unexpected_diagnostics.is_empty() {
            "PASS"
        } else {
            failures += 1;
            "FAIL"
        };
        println!(
            "  [{status}] {:<18} nodes={:<4} diagnostics={:<2} unexpected={}",
            r.path,
            r.node_count,
            r.diagnostic_count,
            r.unexpected_diagnostics.len()
        );
        for d in &r.unexpected_diagnostics {
            eprintln!("         -> [{}] {}", d.code, d.message);
        }
    }
    if failures == 0 {
        println!("All {} showcase routes PASSED with 0 unexpected diagnostics.", results.len());
        ExitCode::SUCCESS
    } else {
        eprintln!("{failures} showcase route(s) FAILED.");
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let cfg = match parse_cli_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    if cfg.headless_check {
        return run_headless_check();
    }
    if cfg.headless_bench {
        return match bench::run_benchmarks() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("benchmark error: {e}");
                ExitCode::FAILURE
            }
        };
    }

    let app = adw::Application::builder()
        .application_id("dev.fyre.gtk.showcase")
        .build();

    let cfg_clone = cfg.clone();
    app.connect_activate(move |app| {
        build_ui(app, &cfg_clone);
    });

    // Pass empty slice so GApplication does not reject `--route` / `--inspector`
    let exit_code = app.run_with_args::<&str>(&[]);
    if exit_code == glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build_ui(app: &adw::Application, cfg: &CliConfig) {
    let profile = FyreClientProfile::detect_from_env(1280, 800);
    let mut initial_ctrl = ShowcaseController::new(profile);
    initial_ctrl.set_inspector_open(cfg.open_inspector);
    initial_ctrl.navigate_to_route(&cfg.initial_route);

    let registry = Arc::clone(initial_ctrl.engine().registry());
    let img_loader = Arc::clone(initial_ctrl.engine().image_loader());

    let ctrl = Rc::new(RefCell::new(initial_ctrl));
    let reconciler = Rc::new(RefCell::new(FyreGtkReconciler::new(registry, img_loader)));

    // ---- Sidebar with Bundled Fyre Faceted Glass Planes SVG Mark ----
    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_header = adw::HeaderBar::new();

    let brand_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_static(FYRE_MARK_SVG)) {
        let pic = gtk4::Picture::for_paintable(&tex);
        pic.set_size_request(24, 24);
        pic.set_can_shrink(true);
        brand_box.append(&pic);
    }
    let brand_lbl = gtk4::Label::new(Some("Fyre GTK"));
    brand_lbl.add_css_class("heading");
    brand_box.append(&brand_lbl);
    sidebar_header.set_title_widget(Some(&brand_box));
    sidebar_toolbar.add_top_bar(&sidebar_header);

    let route_list = gtk4::ListBox::new();
    route_list.add_css_class("navigation-sidebar");
    route_list.set_selection_mode(gtk4::SelectionMode::Single);

    let mut initial_row_idx = 0i32;
    for (idx, r) in SHOWCASE_ROUTES.iter().enumerate() {
        let row_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
        row_box.set_margin_top(6);
        row_box.set_margin_bottom(6);
        row_box.set_margin_start(6);
        row_box.set_margin_end(6);
        row_box.append(&gtk4::Image::from_icon_name(r.icon_name));
        let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let t = gtk4::Label::new(Some(r.title));
        t.set_xalign(0.0);
        t.add_css_class("heading");
        let sub = gtk4::Label::new(Some(r.path));
        sub.set_xalign(0.0);
        sub.add_css_class("dim-label");
        sub.add_css_class("caption");
        text_col.append(&t);
        text_col.append(&sub);
        row_box.append(&text_col);
        route_list.append(&row_box);
        if r.path == cfg.initial_route {
            #[allow(clippy::cast_possible_truncation)]
            {
                initial_row_idx = idx as i32;
            }
        }
    }

    let sidebar_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .child(&route_list)
        .build();
    sidebar_toolbar.set_content(Some(&sidebar_scroll));

    // ---- Main Content + Toggleable 3-Tab Source Inspector ----
    let content_toolbar = adw::ToolbarView::new();
    let content_header = adw::HeaderBar::new();
    let page_title = adw::WindowTitle::new("Fyre GTK Showcase", &cfg.initial_route);
    content_header.set_title_widget(Some(&page_title));

    let inspector_btn = gtk4::ToggleButton::with_label("Inspector");
    inspector_btn.set_icon_name("code-context-symbolic");
    inspector_btn.set_active(cfg.open_inspector);
    content_header.pack_end(&inspector_btn);
    content_toolbar.add_top_bar(&content_header);

    let main_scroll = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(reconciler.borrow().root_widget())
        .build();

    // 3-Tab Source Inspector (`VML` | `gtk.vss` | `tokens.vss`) + Copy Button
    let inspector_box = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
    inspector_box.set_width_request(420);
    inspector_box.set_margin_start(8);
    inspector_box.set_margin_end(8);
    inspector_box.set_margin_top(8);
    inspector_box.set_margin_bottom(8);
    inspector_box.set_visible(cfg.open_inspector);

    let tab_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    let btn_vml = gtk4::ToggleButton::with_label(InspectorTab::Vml.title());
    let btn_vss = gtk4::ToggleButton::with_label(InspectorTab::GtkVss.title());
    let btn_tok = gtk4::ToggleButton::with_label(InspectorTab::TokensVss.title());
    btn_vss.set_group(Some(&btn_vml));
    btn_tok.set_group(Some(&btn_vml));
    btn_vml.set_active(true);

    let copy_btn = gtk4::Button::with_label("Copy");
    copy_btn.add_css_class("suggested-action");
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    tab_bar.append(&btn_vml);
    tab_bar.append(&btn_vss);
    tab_bar.append(&btn_tok);
    tab_bar.append(&spacer);
    tab_bar.append(&copy_btn);
    inspector_box.append(&tab_bar);

    let inspector_label = gtk4::Label::new(None);
    inspector_label.set_xalign(0.0);
    inspector_label.set_yalign(0.0);
    inspector_label.set_selectable(true);
    inspector_label.set_wrap(true);
    inspector_label.add_css_class("monospace");
    let inspector_scroll = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .child(&inspector_label)
        .build();
    inspector_box.append(&inspector_scroll);

    let content_split = gtk4::Paned::new(gtk4::Orientation::Horizontal);
    content_split.set_start_child(Some(&main_scroll));
    content_split.set_end_child(Some(&inspector_box));
    content_split.set_resize_start_child(true);
    content_split.set_resize_end_child(false);

    let root_overlay = gtk4::Overlay::new();
    root_overlay.set_child(Some(&content_split));

    #[cfg(debug_assertions)]
    let diag_overlay = Rc::new(fyre_gtk::FyreDiagnosticsOverlay::new());
    #[cfg(debug_assertions)]
    root_overlay.add_overlay(diag_overlay.widget());

    content_toolbar.set_content(Some(&root_overlay));

    let split_view = adw::NavigationSplitView::new();
    split_view.set_sidebar(Some(&adw::NavigationPage::new(&sidebar_toolbar, "Routes")));
    split_view.set_content(Some(&adw::NavigationPage::new(&content_toolbar, "Showcase")));

    // Refresh helper closure
    let refresh_ui: Rc<dyn Fn()> = {
        let ctrl = Rc::clone(&ctrl);
        let reconciler = Rc::clone(&reconciler);
        let page_title = page_title.clone();
        let inspector_label = inspector_label.clone();
        #[cfg(debug_assertions)]
        let diag_overlay = Rc::clone(&diag_overlay);
        Rc::new(move || {
            let mut c = ctrl.borrow_mut();
            let mut r = reconciler.borrow_mut();
            c.reconcile_into(&mut r);
            page_title.set_subtitle(c.active_route());
            let markup = match c.inspector_tab() {
                InspectorTab::Vml => highlight_vml_pango(c.active_vml_source()),
                InspectorTab::GtkVss => highlight_vss_pango(c.gtk_vss_source()),
                InspectorTab::TokensVss => highlight_vss_pango(c.tokens_vss_source()),
            };
            inspector_label.set_markup(&markup);
            #[cfg(debug_assertions)]
            diag_overlay.update(&c.engine().diagnostics_entries());
        })
    };

    // Route selection
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        let page_title = page_title.clone();
        route_list.connect_row_selected(move |_, row| {
            if let Some(r) = row
                && let Ok(idx) = usize::try_from(r.index())
                && let Some(route) = SHOWCASE_ROUTES.get(idx)
            {
                ctrl.borrow_mut().navigate_to_route(route.path);
                page_title.set_title(route.title);
                refresh();
            }
        });
    }

    // Inspector toggle & tabs
    {
        let inspector_box = inspector_box.clone();
        let ctrl = Rc::clone(&ctrl);
        inspector_btn.connect_toggled(move |btn| {
            let active = btn.is_active();
            inspector_box.set_visible(active);
            ctrl.borrow_mut().set_inspector_open(active);
        });
    }
    for (btn, tab) in [
        (&btn_vml, InspectorTab::Vml),
        (&btn_vss, InspectorTab::GtkVss),
        (&btn_tok, InspectorTab::TokensVss),
    ] {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        btn.connect_toggled(move |b| {
            if b.is_active() {
                ctrl.borrow_mut().set_inspector_tab(tab);
                refresh();
            }
        });
    }
    {
        let ctrl = Rc::clone(&ctrl);
        copy_btn.connect_clicked(move |_| {
            let _ = ctrl.borrow().copy_active_source_to_clipboard();
        });
    }

    // Pump GTK reconciler widget events back into `ShowcaseController` at 60 Hz
    {
        let ctrl = Rc::clone(&ctrl);
        let reconciler = Rc::clone(&reconciler);
        let refresh = Rc::clone(&refresh_ui);
        glib::timeout_add_local(std::time::Duration::from_millis(16), move || {
            let events = reconciler.borrow_mut().drain_events();
            if !events.is_empty() {
                ctrl.borrow_mut().handle_reconciler_events(events);
                refresh();
            }
            glib::ControlFlow::Continue
        });
    }

    if let Some(row) = route_list.row_at_index(initial_row_idx) {
        route_list.select_row(Some(&row));
    }
    refresh_ui();

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Fyre GTK 4 + Libadwaita Showcase")
        .default_width(1280)
        .default_height(800)
        .content(&split_view)
        .build();
    window.present();
}
