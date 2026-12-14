//! Canonical 16-route showcase catalog (`SPEC.md` §12.2).

/// Metadata for a showcase screen in the sidebar & route switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShowcaseRoute {
    pub index: usize,
    pub path: &'static str,
    pub title: &'static str,
    pub subtitle: &'static str,
    pub icon_name: &'static str,
    pub expects_resiliency_diagnostics: bool,
}

/// All 16 canonical showcase routes (`SPEC.md` §12.2).
pub const SHOWCASE_ROUTES: [ShowcaseRoute; 16] = [
    ShowcaseRoute {
        index: 1,
        path: "/counter",
        title: "Counter & Overview",
        subtitle: "Live RenderOp diffs & architecture",
        icon_name: "view-refresh-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 2,
        path: "/desktop-native",
        title: "Desktop-Native (Accept)",
        subtitle: "GNOME, Adwaita, Phosh & macOS",
        icon_name: "computer-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 3,
        path: "/vss",
        title: "View Style Sheets (VSS)",
        subtitle: "@layer, @media, @supports, var()",
        icon_name: "applications-graphics-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 4,
        path: "/typography",
        title: "Typography & Fonts",
        subtitle: "Hierarchy, badges & FontFace",
        icon_name: "font-x-generic-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 5,
        path: "/buttons",
        title: "Buttons, Menus & Actions",
        subtitle: "Styles, menus, popovers & links",
        icon_name: "input-mouse-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 6,
        path: "/forms",
        title: "Forms & Controls",
        subtitle: "Unidirectional EditControl widgets",
        icon_name: "document-edit-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 7,
        path: "/indicators",
        title: "Indicators & Feedback",
        subtitle: "Progress, gauges, spinners & ARIA",
        icon_name: "emblem-synchronizing-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 8,
        path: "/layout",
        title: "Layout & Grids",
        subtitle: "Stacks, Grid, Clamp & Adw rows",
        icon_name: "view-grid-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 9,
        path: "/collections",
        title: "Lists, Tables & Tabs",
        subtitle: "Virtualized ListView, Table & TabView",
        icon_name: "view-list-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 10,
        path: "/graphics",
        title: "Graphics & Shapes",
        subtitle: "Shapes, Cairo Canvas & strokes",
        icon_name: "draw-freehand-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 11,
        path: "/animations",
        title: "Motion & Animations",
        subtitle: "Transitions & reduced-motion",
        icon_name: "media-playback-start-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 12,
        path: "/media",
        title: "Images & Symbols",
        subtitle: "Icons & AsyncImage phase slots",
        icon_name: "image-x-generic-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 13,
        path: "/navigation",
        title: "Navigation & Dialogs",
        subtitle: "Stack, sheets, covers & dialogs",
        icon_name: "go-next-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 14,
        path: "/lifecycle",
        title: "Lifecycle & Offline",
        subtitle: "4-tier <head> templates & PWA",
        icon_name: "network-offline-symbolic",
        expects_resiliency_diagnostics: false,
    },
    ShowcaseRoute {
        index: 15,
        path: "/resiliency",
        title: "Resiliency Lab",
        subtitle: "Fault isolation & FYRE-* feed",
        icon_name: "dialog-warning-symbolic",
        expects_resiliency_diagnostics: true,
    },
    ShowcaseRoute {
        index: 16,
        path: "/benchmark",
        title: "Benchmark & Stress",
        subtitle: "200-op incremental diff burst",
        icon_name: "utilities-system-monitor-symbolic",
        expects_resiliency_diagnostics: false,
    },
];

#[must_use]
pub fn find_route(path: &str) -> Option<&'static ShowcaseRoute> {
    let norm = path.split(['?', '#']).next().unwrap_or(path);
    SHOWCASE_ROUTES.iter().find(|r| r.path == norm)
}
