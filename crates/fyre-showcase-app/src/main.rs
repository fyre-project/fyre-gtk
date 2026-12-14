//! Layer 4 Native GTK 4 + Libadwaita 16-Route Showcase Application (`fyre-gtk-showcase`).
//!
//! CLI Flags (`SPEC.md` §12.2):
//! - `--route /path` (or `--route=/path`): launch directly on a specific showcase screen
//! - `--inspector`: open with the 3-tab syntax-highlighted Source Inspector visible
//! - `--check`: run headless 16-route zero-diagnostic sweep and exit (0 = pass)
//! - `--bench`: run headless Release performance benchmark suite and exit

mod bench;

use std::cell::{Cell, RefCell};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use fyre_bridge::{
    FYRE_DIALECT, FyreClientProfile, FyreColorScheme, FyreDialogResponse, FyreHost,
    crane_mock_version,
};
use fyre_gtk::{
    ActiveModalPresentation, FyreGtkReconciler, FyreLifecycleOverlayHost, build_gtk_alert_dialog,
};
use fyre_showcase_kit::{
    InspectorTab, SHOWCASE_ROUTES, ShowcaseController, find_route, highlight_vml_pango_themed,
    highlight_vss_pango_themed,
};
use gtk4::{gdk, gio, glib};
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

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
        if let Some(existing) = app.active_window() {
            existing.present();
            return;
        }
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

type OverlaySyncSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

#[derive(Default)]
struct ModalHostState {
    active_key: Option<String>,
    active_sheet: Option<adw::Dialog>,
    closing_programmatically: bool,
}

fn install_menubar_and_accels(app: &adw::Application) {
    let menubar = gio::Menu::new();

    let file_menu = gio::Menu::new();
    file_menu.append(Some("Toggle Source Inspector"), Some("win.toggle-inspector"));
    file_menu.append(Some("Close Window"), Some("win.close"));
    file_menu.append(Some("Quit Fyre GTK Showcase"), Some("app.quit"));
    menubar.append_submenu(Some("File"), &file_menu);

    let view_menu = gio::Menu::new();
    view_menu.append(Some("Source Inspector"), Some("win.toggle-inspector"));
    view_menu.append(Some("Reload Route"), Some("win.reload"));
    menubar.append_submenu(Some("View"), &view_menu);

    let nav_menu = gio::Menu::new();
    nav_menu.append(Some("Back"), Some("win.nav-back"));
    nav_menu.append(Some("Forward"), Some("win.nav-forward"));
    menubar.append_submenu(Some("Navigate"), &nav_menu);

    app.set_menubar(Some(&menubar));
    app.set_accels_for_action("app.quit", &["<Primary>q"]);
    app.set_accels_for_action("win.close", &["<Primary>w"]);
    app.set_accels_for_action("win.toggle-inspector", &["<Primary>i"]);
    app.set_accels_for_action("win.reload", &["<Primary>r"]);
    app.set_accels_for_action("win.nav-back", &["<Alt>Left"]);
    app.set_accels_for_action("win.nav-forward", &["<Alt>Right"]);
}

#[allow(clippy::too_many_lines)]
fn build_ui(app: &adw::Application, cfg: &CliConfig) {
    install_menubar_and_accels(app);

    let style_mgr = adw::StyleManager::default();
    let mut profile = FyreClientProfile::detect_from_env(1280, 800);
    if std::env::var_os("FYRE_COLOR_SCHEME").is_none() {
        let os_dark = style_mgr.is_dark();
        profile.color_scheme = if os_dark {
            FyreColorScheme::Dark
        } else {
            FyreColorScheme::Light
        };
        profile.theme = if os_dark {
            "adwaita-dark".to_owned()
        } else {
            "adwaita".to_owned()
        };
    } else {
        match profile.color_scheme {
            FyreColorScheme::Light => style_mgr.set_color_scheme(adw::ColorScheme::ForceLight),
            FyreColorScheme::Dark => style_mgr.set_color_scheme(adw::ColorScheme::ForceDark),
            FyreColorScheme::System => style_mgr.set_color_scheme(adw::ColorScheme::Default),
        }
    }

    let mut initial_ctrl = ShowcaseController::new(profile);
    initial_ctrl.set_inspector_open(cfg.open_inspector);
    initial_ctrl.navigate_to_route(&cfg.initial_route);

    let registry = Arc::clone(initial_ctrl.engine().registry());
    let img_loader = Arc::clone(initial_ctrl.engine().image_loader());

    let ctrl = Rc::new(RefCell::new(initial_ctrl));
    let reconciler = Rc::new(RefCell::new(FyreGtkReconciler::new(
        Arc::clone(&registry),
        Arc::clone(&img_loader),
    )));
    let modal_reconciler = Rc::new(RefCell::new(FyreGtkReconciler::new(
        Arc::clone(&registry),
        Arc::clone(&img_loader),
    )));
    let lifecycle_host = Rc::new(RefCell::new(FyreLifecycleOverlayHost::new(
        Arc::clone(&registry),
        Arc::clone(&img_loader),
    )));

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
    let initial_title = find_route(&cfg.initial_route)
        .map_or("Fyre GTK Showcase", |r| r.title);
    let page_title = adw::WindowTitle::new(initial_title, &cfg.initial_route);
    content_header.set_title_widget(Some(&page_title));

    // Fix: use adw::ButtonContent so icon does NOT clobber "Inspector" label
    let inspector_btn = gtk4::ToggleButton::new();
    let inspector_btn_content = adw::ButtonContent::builder()
        .icon_name("code-context-symbolic")
        .label("Inspector")
        .build();
    inspector_btn.set_child(Some(&inspector_btn_content));
    inspector_btn.set_active(cfg.open_inspector);
    content_header.pack_end(&inspector_btn);
    content_toolbar.add_top_bar(&content_header);
    content_toolbar.add_top_bar(lifecycle_host.borrow().banner_widget());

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
    root_overlay.add_overlay(lifecycle_host.borrow().overlay_widget());

    #[cfg(debug_assertions)]
    let diag_overlay = Rc::new(fyre_gtk::FyreDiagnosticsOverlay::new());
    #[cfg(debug_assertions)]
    root_overlay.add_overlay(diag_overlay.widget());

    content_toolbar.set_content(Some(&root_overlay));

    let split_view = adw::NavigationSplitView::new();
    split_view.set_sidebar(Some(&adw::NavigationPage::new(&sidebar_toolbar, "Routes")));
    split_view.set_content(Some(&adw::NavigationPage::new(&content_toolbar, "Showcase")));

    // Full-window overlay for `FullScreenCover` modals (distinct from `adw::Dialog` sheets)
    let fullscreen_cover_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    fullscreen_cover_box.add_css_class("fyre-fullscreen-cover");
    fullscreen_cover_box.set_hexpand(true);
    fullscreen_cover_box.set_vexpand(true);
    fullscreen_cover_box.set_visible(false);

    let cover_toolbar = adw::ToolbarView::new();
    let cover_header = adw::HeaderBar::new();
    let cover_title = adw::WindowTitle::new("Full Screen Cover", "");
    cover_header.set_title_widget(Some(&cover_title));
    let cover_close_btn = gtk4::Button::with_label("Close");
    cover_close_btn.add_css_class("suggested-action");
    cover_header.pack_end(&cover_close_btn);
    cover_toolbar.add_top_bar(&cover_header);

    let cover_scroll = gtk4::ScrolledWindow::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    cover_toolbar.set_content(Some(&cover_scroll));
    fullscreen_cover_box.append(&cover_toolbar);

    let window_overlay = gtk4::Overlay::new();
    window_overlay.set_child(Some(&split_view));
    window_overlay.add_overlay(&fullscreen_cover_box);

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Fyre GTK 4 + Libadwaita Showcase")
        .default_width(1280)
        .default_height(800)
        .content(&window_overlay)
        .build();

    let suppress_sidebar = Rc::new(Cell::new(false));
    let suppress_style_notify = Rc::new(Cell::new(false));
    let presented_dialog_id: Rc<Cell<Option<u64>>> = Rc::new(Cell::new(None));
    let modal_state = Rc::new(RefCell::new(ModalHostState::default()));
    let did_shutdown = Rc::new(Cell::new(false));

    // ---- Source Inspector-only Refresh (NEVER rebuilds VML widgets!) ----
    let refresh_inspector: Rc<dyn Fn()> = {
        let ctrl = Rc::clone(&ctrl);
        let inspector_label = inspector_label.clone();
        let style_mgr = style_mgr.clone();
        Rc::new(move || {
            let c = ctrl.borrow();
            if !c.inspector_open() {
                return;
            }
            let dark = style_mgr.is_dark();
            let markup = match c.inspector_tab() {
                InspectorTab::Vml => highlight_vml_pango_themed(c.active_vml_source(), dark),
                InspectorTab::GtkVss => highlight_vss_pango_themed(c.gtk_vss_source(), dark),
                InspectorTab::TokensVss => highlight_vss_pango_themed(c.tokens_vss_source(), dark),
            };
            inspector_label.set_markup(&markup);
        })
    };

    // ---- Shell Chrome, Theme, Dialogs, Modals & Lifecycle Sync ----
    let sync_shell_and_overlays: OverlaySyncSlot = Rc::new(RefCell::new(None));

    let refresh_ui: Rc<dyn Fn(bool)> = {
        let ctrl = Rc::clone(&ctrl);
        let reconciler = Rc::clone(&reconciler);
        let modal_reconciler = Rc::clone(&modal_reconciler);
        let lifecycle_host = Rc::clone(&lifecycle_host);
        let page_title = page_title.clone();
        let route_list = route_list.clone();
        let suppress_sidebar = Rc::clone(&suppress_sidebar);
        let suppress_style_notify = Rc::clone(&suppress_style_notify);
        let style_mgr = style_mgr.clone();
        let refresh_inspector = Rc::clone(&refresh_inspector);
        let sync_overlays_slot = Rc::clone(&sync_shell_and_overlays);
        #[cfg(debug_assertions)]
        let diag_overlay = Rc::clone(&diag_overlay);

        Rc::new(move |reconcile_widgets: bool| {
            let mut c = ctrl.borrow_mut();

            // Sync Libadwaita color scheme & GTK animation setting with live ClientProfile
            let prof = c.engine().host().client_profile().clone();
            let desired_scheme = match prof.color_scheme {
                FyreColorScheme::Light => adw::ColorScheme::ForceLight,
                FyreColorScheme::Dark => adw::ColorScheme::ForceDark,
                FyreColorScheme::System => adw::ColorScheme::Default,
            };
            if style_mgr.color_scheme() != desired_scheme {
                suppress_style_notify.set(true);
                style_mgr.set_color_scheme(desired_scheme);
                suppress_style_notify.set(false);
            }
            if let Some(settings) = gtk4::Settings::default() {
                settings.set_gtk_enable_animations(!prof.reduced_motion);
            }

            let tab_id = c.tab_id();
            let has_modal = c
                .engine()
                .session(tab_id)
                .and_then(|s| s.navigation.active_modal())
                .is_some();

            if reconcile_widgets {
                if has_modal {
                    let mut mr = modal_reconciler.borrow_mut();
                    c.reconcile_into(&mut mr);
                } else {
                    let mut r = reconciler.borrow_mut();
                    c.reconcile_into(&mut r);
                }
            }

            // Sync lifecycle overlay & error banner
            if let Some(session) = c.engine().session(tab_id) {
                lifecycle_host.borrow_mut().sync(session);
            }

            // Show pending controller toast on native adw::ToastOverlay
            if let Some(toast_msg) = c.take_toast() {
                reconciler.borrow().show_toast(&toast_msg, 3);
            }

            let active_route = c.active_route().to_owned();
            let route_title = find_route(&active_route).map_or("Fyre GTK Showcase", |r| r.title);
            page_title.set_title(route_title);
            page_title.set_subtitle(&active_route);

            // Keep sidebar selection synchronized when navigating via <Link> or buttons
            if let Some(idx) = SHOWCASE_ROUTES.iter().position(|r| r.path == active_route) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                if let Some(row) = route_list.row_at_index(idx as i32)
                    && route_list.selected_row().as_ref() != Some(&row)
                {
                    suppress_sidebar.set(true);
                    route_list.select_row(Some(&row));
                    suppress_sidebar.set(false);
                }
            }

            #[cfg(debug_assertions)]
            diag_overlay.update(&c.engine().diagnostics_entries());

            drop(c);

            refresh_inspector();
            if let Some(ref sync_fn) = *sync_overlays_slot.borrow() {
                sync_fn();
            }
        })
    };

    // Mount active FIFO dialogs (`adw::AlertDialog`) and modals (`adw::Dialog` Sheet vs FullScreenCover)
    {
        let ctrl = Rc::clone(&ctrl);
        let modal_reconciler = Rc::clone(&modal_reconciler);
        let window = window.clone();
        let presented_dialog_id = Rc::clone(&presented_dialog_id);
        let modal_state = Rc::clone(&modal_state);
        let fullscreen_cover_box = fullscreen_cover_box.clone();
        let cover_title = cover_title.clone();
        let cover_scroll = cover_scroll.clone();
        let refresh_ui = Rc::clone(&refresh_ui);
        let slot_self = Rc::clone(&sync_shell_and_overlays);

        let sync_fn: Rc<dyn Fn()> = Rc::new(move || {
            // 1. Present FIFO `adw::AlertDialog` (`Alert` / `Confirm` / `Prompt`)
            let active_dlg = {
                let c = ctrl.borrow();
                c.engine().active_dialog(c.tab_id()).cloned()
            };
            if let Some(req) = active_dlg
                && presented_dialog_id.get() != Some(req.id)
            {
                presented_dialog_id.set(Some(req.id));
                let (dlg, prompt_entry) = build_gtk_alert_dialog(&req);
                let req_id = req.id;
                let ctrl_c = Rc::clone(&ctrl);
                let presented_c = Rc::clone(&presented_dialog_id);
                let refresh_c = Rc::clone(&refresh_ui);
                let slot_c = Rc::clone(&slot_self);
                dlg.choose(Some(&window), gio::Cancellable::NONE, move |response| {
                    presented_c.set(None);
                    let fyre_resp = if response.as_str() == "ok" {
                        let text = prompt_entry.map(|e| e.text().to_string());
                        FyreDialogResponse::Accepted(text)
                    } else {
                        FyreDialogResponse::Dismissed
                    };
                    ctrl_c.borrow_mut().respond_dialog(req_id, fyre_resp);
                    refresh_c(false);
                    if let Some(ref next_sync) = *slot_c.borrow() {
                        next_sync();
                    }
                });
            }

            // 2. Present active `Sheet` (`adw::Dialog`) or `FullScreenCover` (full-window overlay)
            let active_modal = {
                let c = ctrl.borrow();
                c.engine()
                    .session(c.tab_id())
                    .and_then(|s| s.navigation.active_modal().cloned())
            };
            let desired_key = active_modal.as_ref().map(|m| match m {
                ActiveModalPresentation::Sheet { entry_key, .. } => format!("sheet:{entry_key}"),
                ActiveModalPresentation::FullScreenCover { entry_key, .. } => {
                    format!("cover:{entry_key}")
                }
            });

            let current_key = modal_state.borrow().active_key.clone();
            if current_key == desired_key {
                return;
            }

            // Close prior modal presentation cleanly before mounting next
            {
                let mut ms = modal_state.borrow_mut();
                ms.active_key = desired_key;
                if let Some(prev_sheet) = ms.active_sheet.take() {
                    ms.closing_programmatically = true;
                    prev_sheet.force_close();
                    ms.closing_programmatically = false;
                }
            }
            fullscreen_cover_box.set_visible(false);
            cover_scroll.set_child(None::<&gtk4::Widget>);

            if let Some(modal) = active_modal {
                let modal_root = modal_reconciler.borrow().root_widget().clone();
                if let Some(parent) = modal_root.parent() {
                    if let Some(vp) = parent.downcast_ref::<gtk4::Viewport>() {
                        vp.set_child(None::<&gtk4::Widget>);
                    } else if let Some(sc) = parent.downcast_ref::<gtk4::ScrolledWindow>() {
                        sc.set_child(None::<&gtk4::Widget>);
                    }
                }
                match modal {
                    ActiveModalPresentation::Sheet { title, url, .. } => {
                        let sheet = adw::Dialog::builder()
                            .title(title.as_deref().unwrap_or("Sheet"))
                            .content_width(580)
                            .content_height(440)
                            .build();
                        let tb = adw::ToolbarView::new();
                        let hb = adw::HeaderBar::new();
                        hb.set_title_widget(Some(&adw::WindowTitle::new(
                            title.as_deref().unwrap_or("Sheet"),
                            &url,
                        )));
                        tb.add_top_bar(&hb);
                        let sc = gtk4::ScrolledWindow::builder()
                            .hexpand(true)
                            .vexpand(true)
                            .child(&modal_root)
                            .build();
                        tb.set_content(Some(&sc));
                        sheet.set_child(Some(&tb));

                        let ctrl_c = Rc::clone(&ctrl);
                        let ms_c = Rc::clone(&modal_state);
                        let refresh_c = Rc::clone(&refresh_ui);
                        sheet.connect_closed(move |_| {
                            let is_prog = ms_c.borrow().closing_programmatically;
                            if !is_prog {
                                ms_c.borrow_mut().active_key = None;
                                ms_c.borrow_mut().active_sheet = None;
                                let still_modal = {
                                    let c = ctrl_c.borrow();
                                    c.engine()
                                        .session(c.tab_id())
                                        .and_then(|s| s.navigation.active_modal())
                                        .is_some()
                                };
                                if still_modal {
                                    ctrl_c.borrow_mut().dismiss_modal();
                                    refresh_c(true);
                                }
                            }
                        });

                        modal_state.borrow_mut().active_sheet = Some(sheet.clone());
                        sheet.present(Some(&window));
                    }
                    ActiveModalPresentation::FullScreenCover { title, url, .. } => {
                        cover_title.set_title(title.as_deref().unwrap_or("Full Screen Cover"));
                        cover_title.set_subtitle(&url);
                        cover_scroll.set_child(Some(&modal_root));
                        fullscreen_cover_box.set_visible(true);
                    }
                }
            }
        });
        *sync_shell_and_overlays.borrow_mut() = Some(sync_fn);
    }

    // ---- Event-Driven Dispatch Callback (ZERO 60 Hz Polling!) ----
    let pump_reconciler_events: Rc<dyn Fn()> = {
        let ctrl = Rc::clone(&ctrl);
        let reconciler = Rc::clone(&reconciler);
        let modal_reconciler = Rc::clone(&modal_reconciler);
        let lifecycle_host = Rc::clone(&lifecycle_host);
        let refresh_ui = Rc::clone(&refresh_ui);

        Rc::new(move || {
            let mut events = reconciler.borrow_mut().drain_events();
            events.extend(modal_reconciler.borrow_mut().drain_events());
            events.extend(lifecycle_host.borrow_mut().reconciler_mut().drain_events());
            if events.is_empty() {
                return;
            }

            let has_async_ready = events
                .iter()
                .any(|e| matches!(e, fyre_gtk::GtkReconcilerEvent::AsyncImageReady(_)));

            let before = {
                let c = ctrl.borrow();
                let tab = c.tab_id();
                let sess = c.engine().session(tab);
                let store_ver = sess.map_or(0, |s| s.store.version());
                let doc_gen = sess.map_or(0, |s| s.store.document_generation());
                let dlg_id = sess.and_then(|s| s.navigation.active_dialog()).map(|d| d.id);
                let has_modal = sess.and_then(|s| s.navigation.active_modal()).is_some();
                let has_lc = sess.and_then(|s| s.active_lifecycle.as_ref()).is_some();
                let has_banner = sess.and_then(|s| s.navigation.error_banner()).is_some();
                let route = c.active_route().to_owned();
                let reduced = c.engine().host().client_profile().reduced_motion;
                let scheme = c.engine().host().client_profile().color_scheme;
                (store_ver, doc_gen, dlg_id, has_modal, has_lc, has_banner, route, reduced, scheme)
            };

            {
                let mut c = ctrl.borrow_mut();
                let mut r = reconciler.borrow_mut();
                c.handle_reconciler_events_with_reconciler(events, Some(&mut r));
            }

            let after = {
                let c = ctrl.borrow();
                let tab = c.tab_id();
                let sess = c.engine().session(tab);
                let store_ver = sess.map_or(0, |s| s.store.version());
                let doc_gen = sess.map_or(0, |s| s.store.document_generation());
                let dlg_id = sess.and_then(|s| s.navigation.active_dialog()).map(|d| d.id);
                let has_modal = sess.and_then(|s| s.navigation.active_modal()).is_some();
                let has_lc = sess.and_then(|s| s.active_lifecycle.as_ref()).is_some();
                let has_banner = sess.and_then(|s| s.navigation.error_banner()).is_some();
                let route = c.active_route().to_owned();
                let reduced = c.engine().host().client_profile().reduced_motion;
                let scheme = c.engine().host().client_profile().color_scheme;
                (store_ver, doc_gen, dlg_id, has_modal, has_lc, has_banner, route, reduced, scheme)
            };

            let store_changed = before.0 != after.0
                || before.1 != after.1
                || before.3 != after.3
                || before.7 != after.7
                || before.8 != after.8
                || has_async_ready;
            let any_chrome_changed = before != after || has_async_ready;

            // Raw Hover/Focus/Key events that produced no RenderCommit NEVER trigger reconcile!
            if any_chrome_changed {
                refresh_ui(store_changed);
            }
        })
    };

    {
        let pump = Rc::clone(&pump_reconciler_events);
        reconciler.borrow_mut().set_event_callback(move || pump());
    }
    {
        let pump = Rc::clone(&pump_reconciler_events);
        modal_reconciler.borrow_mut().set_event_callback(move || pump());
    }
    {
        let pump = Rc::clone(&pump_reconciler_events);
        lifecycle_host
            .borrow_mut()
            .reconciler_mut()
            .set_event_callback(move || pump());
    }

    // Wire `error_banner` "Retry" button
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        lifecycle_host.borrow().banner_widget().connect_button_clicked(move |_| {
            ctrl.borrow_mut()
                .handle_reconciler_events(vec![fyre_gtk::GtkReconcilerEvent::OfflineAction(
                    "retry".to_owned(),
                )]);
            refresh(true);
        });
    }

    // Wire FullScreenCover "Close" button
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        cover_close_btn.connect_clicked(move |_| {
            ctrl.borrow_mut().dismiss_modal();
            refresh(true);
        });
    }

    // Sidebar route selection
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        let suppress = Rc::clone(&suppress_sidebar);
        route_list.connect_row_selected(move |_, row| {
            if suppress.get() {
                return;
            }
            if let Some(r) = row
                && let Ok(idx) = usize::try_from(r.index())
                && let Some(route) = SHOWCASE_ROUTES.get(idx)
            {
                ctrl.borrow_mut().navigate_to_route(route.path);
                refresh(true);
            }
        });
    }

    // Inspector toggle & tabs (NEVER calls reconcile_into!)
    {
        let inspector_box = inspector_box.clone();
        let ctrl = Rc::clone(&ctrl);
        let refresh_insp = Rc::clone(&refresh_inspector);
        inspector_btn.connect_toggled(move |btn| {
            let active = btn.is_active();
            inspector_box.set_visible(active);
            ctrl.borrow_mut().set_inspector_open(active);
            if active {
                refresh_insp();
            }
        });
    }
    for (btn, tab) in [
        (&btn_vml, InspectorTab::Vml),
        (&btn_vss, InspectorTab::GtkVss),
        (&btn_tok, InspectorTab::TokensVss),
    ] {
        let ctrl = Rc::clone(&ctrl);
        let refresh_insp = Rc::clone(&refresh_inspector);
        btn.connect_toggled(move |b| {
            if b.is_active() {
                ctrl.borrow_mut().set_inspector_tab(tab);
                refresh_insp();
            }
        });
    }
    {
        let ctrl = Rc::clone(&ctrl);
        let reconciler = Rc::clone(&reconciler);
        copy_btn.connect_clicked(move |_| {
            if ctrl.borrow().copy_active_source_to_clipboard().is_ok() {
                reconciler
                    .borrow()
                    .show_toast("Copied active source to clipboard", 2);
            }
        });
    }

    // Bidirectional OS `adw::StyleManager` theme sync
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        let suppress = Rc::clone(&suppress_style_notify);
        style_mgr.connect_dark_notify(move |mgr| {
            if suppress.get() {
                return;
            }
            ctrl.borrow_mut().sync_system_color_scheme(mgr.is_dark());
            refresh(true);
        });
    }

    // Live Window Resize -> `engine.set_viewport(...)` + `FyreClientProfile` sync (debounced)
    {
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        let resize_timer: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let last_size: Rc<Cell<(i32, i32, i32)>> = Rc::new(Cell::new((1280, 800, 1)));

        let schedule_viewport_sync: Rc<dyn Fn(i32, i32, i32)> = {
            let ctrl = Rc::clone(&ctrl);
            let refresh = Rc::clone(&refresh);
            let resize_timer = Rc::clone(&resize_timer);
            let last_size = Rc::clone(&last_size);
            Rc::new(move |w, h, scale| {
                if w <= 0 || h <= 0 || last_size.get() == (w, h, scale) {
                    return;
                }
                last_size.set((w, h, scale));
                if let Some(prev) = resize_timer.borrow_mut().take() {
                    prev.remove();
                }
                let ctrl_c = Rc::clone(&ctrl);
                let refresh_c = Rc::clone(&refresh);
                let timer_c = Rc::clone(&resize_timer);
                let id = glib::timeout_add_local_once(Duration::from_millis(60), move || {
                    timer_c.borrow_mut().take();
                    ctrl_c.borrow_mut().update_viewport(
                        w.unsigned_abs(),
                        h.unsigned_abs(),
                        f64::from(scale.max(1)),
                    );
                    if ctrl_c.borrow().active_route() == "/desktop-native" {
                        refresh_c(true);
                    }
                });
                *resize_timer.borrow_mut() = Some(id);
            })
        };

        let sync_realize = Rc::clone(&schedule_viewport_sync);
        window.connect_realize(move |win| {
            let sync_layout = Rc::clone(&sync_realize);
            let win_weak = win.downgrade();
            if let Some(surface) = win.surface() {
                surface.connect_layout(move |_, w, h| {
                    let scale = win_weak.upgrade().map_or(1, |w| w.scale_factor());
                    sync_layout(w, h, scale);
                });
            }
        });
        let sync_scale = Rc::clone(&schedule_viewport_sync);
        window.connect_scale_factor_notify(move |win| {
            sync_scale(win.width(), win.height(), win.scale_factor());
        });
    }

    // Window & Application Actions (`app.quit`, `win.close`, `win.toggle-inspector`, etc.)
    let perform_shutdown: Rc<dyn Fn()> = {
        let ctrl = Rc::clone(&ctrl);
        let did_shutdown = Rc::clone(&did_shutdown);
        Rc::new(move || {
            if !did_shutdown.replace(true) {
                let mut c = ctrl.borrow_mut();
                c.engine_mut().flush_storage();
                c.engine_mut().host_mut().shutdown();
            }
        })
    };

    {
        let act_quit = gio::SimpleAction::new("quit", None);
        let app_weak = app.downgrade();
        let shut = Rc::clone(&perform_shutdown);
        act_quit.connect_activate(move |_, _| {
            shut();
            if let Some(a) = app_weak.upgrade() {
                a.quit();
            }
        });
        app.add_action(&act_quit);
    }
    {
        let act_close = gio::SimpleAction::new("close", None);
        let win_weak = window.downgrade();
        act_close.connect_activate(move |_, _| {
            if let Some(w) = win_weak.upgrade() {
                w.close();
            }
        });
        window.add_action(&act_close);
    }
    {
        let act_insp = gio::SimpleAction::new("toggle-inspector", None);
        let btn = inspector_btn.clone();
        act_insp.connect_activate(move |_, _| {
            btn.set_active(!btn.is_active());
        });
        window.add_action(&act_insp);
    }
    {
        let act_reload = gio::SimpleAction::new("reload", None);
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        act_reload.connect_activate(move |_, _| {
            let tab = ctrl.borrow().tab_id();
            ctrl.borrow_mut().engine_mut().reload(tab);
            refresh(true);
        });
        window.add_action(&act_reload);
    }
    {
        let act_back = gio::SimpleAction::new("nav-back", None);
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        act_back.connect_activate(move |_, _| {
            ctrl.borrow_mut().dismiss_modal();
            refresh(true);
        });
        window.add_action(&act_back);
    }
    {
        let act_fwd = gio::SimpleAction::new("nav-forward", None);
        let ctrl = Rc::clone(&ctrl);
        let refresh = Rc::clone(&refresh_ui);
        act_fwd.connect_activate(move |_, _| {
            let tab = ctrl.borrow().tab_id();
            if ctrl.borrow_mut().engine_mut().go_forward(tab) {
                refresh(true);
            }
        });
        window.add_action(&act_fwd);
    }

    // Clean shutdown hooks
    {
        let shut = Rc::clone(&perform_shutdown);
        window.connect_close_request(move |_| {
            shut();
            glib::Propagation::Proceed
        });
    }
    {
        let shut = Rc::clone(&perform_shutdown);
        app.connect_shutdown(move |_| {
            shut();
        });
    }

    if let Some(row) = route_list.row_at_index(initial_row_idx) {
        suppress_sidebar.set(true);
        route_list.select_row(Some(&row));
        suppress_sidebar.set(false);
    }
    refresh_ui(true);

    window.present();
}
