//! Layer 4 Fyre GTK 4 + Libadwaita 16-Route Showcase Kit (`fyre-showcase-kit`).
//!
//! Drives all 16 canonical showcase routes end-to-end through `crane-mock` and `FyreEngine`
//! with a 3-tab syntax-highlighted Source Inspector (`VML`, `gtk.vss`, `tokens.vss`).
//! Strictly isolated from Layer-3 opt-in privacy crates.

pub mod controller;
pub mod fixtures;
pub mod inspector;
pub mod routes;
pub mod vss_fixtures;

pub use controller::{RouteCheckResult, ShowcaseController};
pub use inspector::{
    InspectorTab, escape_pango, highlight_vml_pango, highlight_vml_pango_themed,
    highlight_vss_pango, highlight_vss_pango_themed,
};
pub use routes::{SHOWCASE_ROUTES, ShowcaseRoute, find_route};
pub use vss_fixtures::{GTK_VSS, TOKENS_VSS};
