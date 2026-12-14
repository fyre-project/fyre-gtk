//! Layer 2 Native GTK 4 + Libadwaita Fyre Client Runtime (`fyre-gtk`).
//!
//! Connects Layer 1 (`fyre-bridge` `v0.3.0` over `crane-mock` `v0.3.0`) to real GTK 4 (`gtk4 0.10.3`)
//! and Libadwaita (`libadwaita 0.8.1`) widgets with strict unidirectional data flow and strict
//! privacy isolation (NEVER links Layer-3 opt-in privacy crates `fyre-location`, `fyre-motion`,
//! or `fyre-notifications`).

pub mod a11y;
pub mod attributes;
pub mod capabilities;
#[cfg(all(debug_assertions, not(doctest)))]
pub mod devtools;
pub mod engine;
pub mod media;
pub mod modifiers;
pub mod navigation;
pub mod reconciler;
pub mod registry;
pub mod store;

use std::env;

use fyre_bridge::{
    FyreClientProfile, FyreColorScheme, FyreCompositor, FyreContrast, FyreDialectCapabilities,
    FyreInputModality, FyreLayoutDirection, FyreTarget,
};

/// Canonical Fyre dialect token for GTK 4 + Libadwaita (`SPEC.md` §2.1).
pub const FYRE_DIALECT: &str = "gtk";
/// Canonical VML 2.1 MIME media type for GTK (`text/gtk+vml`).
pub const VML_MEDIA_TYPE: &str = "text/gtk+vml";
/// Canonical VSS 1.1 MIME media type for GTK (`text/gtk+vss`).
pub const VSS_MEDIA_TYPE: &str = "text/gtk+vss";

/// Builds a canonical GNOME Wayland Dark desktop [`FyreClientProfile`] (`text/gtk+vml`).
#[must_use]
pub fn gtk_profile_gnome_wayland_dark() -> FyreClientProfile {
    let mut p = FyreClientProfile::new(FYRE_DIALECT);
    p.target = FyreTarget::Linux;
    p.os = "6.12".to_owned();
    p.input = FyreInputModality::Pointer;
    p.color_scheme = FyreColorScheme::Dark;
    p.contrast = FyreContrast::Standard;
    p.reduced_motion = false;
    p.locale = "en-US".to_owned();
    p.dir = FyreLayoutDirection::Ltr;
    p.scale = 1.0;
    p.width = 1280;
    p.height = 800;
    p.compositor = Some(FyreCompositor::Wayland);
    p.theme = Some("adwaita-dark".to_owned());
    p.extra_params
        .insert("accent-color".to_owned(), "#3584e4".to_owned());
    p
}

/// Builds a canonical GNOME Wayland Light desktop [`FyreClientProfile`] (`text/gtk+vml`).
#[must_use]
pub fn gtk_profile_gnome_wayland_light() -> FyreClientProfile {
    let mut p = gtk_profile_gnome_wayland_dark();
    p.color_scheme = FyreColorScheme::Light;
    p.theme = Some("adwaita-light".to_owned());
    p
}

/// Builds a Mobile Linux (Phosh / Wayland touch) [`FyreClientProfile`].
#[must_use]
pub fn gtk_profile_mobile_linux_phosh() -> FyreClientProfile {
    let mut p = gtk_profile_gnome_wayland_dark();
    p.input = FyreInputModality::Touch;
    p.width = 390;
    p.height = 844;
    p.scale = 2.0;
    p
}

/// Builds a macOS Quartz GTK 4 [`FyreClientProfile`].
#[must_use]
pub fn gtk_profile_macos_quartz() -> FyreClientProfile {
    let mut p = FyreClientProfile::new(FYRE_DIALECT);
    p.target = FyreTarget::Macos;
    p.os = "15.0".to_owned();
    p.input = FyreInputModality::Pointer;
    p.color_scheme = FyreColorScheme::Dark;
    p.contrast = FyreContrast::Standard;
    p.reduced_motion = false;
    p.locale = "en-US".to_owned();
    p.dir = FyreLayoutDirection::Ltr;
    p.scale = 2.0;
    p.width = 1280;
    p.height = 800;
    p.compositor = Some(FyreCompositor::Quartz);
    p.theme = Some("adwaita-dark".to_owned());
    p.extra_params
        .insert("accent-color".to_owned(), "#3584e4".to_owned());
    p
}

/// Detects an authentic GTK [`FyreClientProfile`] from the host environment with concrete
/// `color-scheme` (`light` | `dark`, never `system`) and numeric `<major>.<minor>` `os`.
#[must_use]
pub fn gtk_profile_detect_from_env(width: u32, height: u32) -> FyreClientProfile {
    let mut p = if cfg!(target_os = "macos") {
        gtk_profile_macos_quartz()
    } else {
        let mut linux = gtk_profile_gnome_wayland_dark();
        if env::var("WAYLAND_DISPLAY").is_ok() {
            linux.compositor = Some(FyreCompositor::Wayland);
        } else if env::var("DISPLAY").is_ok() {
            linux.compositor = Some(FyreCompositor::X11);
        }
        linux
    };
    p.width = width.max(1);
    p.height = height.max(1);

    if let Ok(scheme) = env::var("FYRE_COLOR_SCHEME") {
        if let Some(parsed) = FyreColorScheme::from_wire(&scheme) {
            p.color_scheme = parsed;
            p.theme = Some(match parsed {
                FyreColorScheme::Light => "adwaita-light".to_owned(),
                FyreColorScheme::Dark => "adwaita-dark".to_owned(),
            });
        }
    } else if let Ok(gtk_theme) = env::var("GTK_THEME") {
        let lower = gtk_theme.to_ascii_lowercase();
        if lower.contains("light") {
            p.color_scheme = FyreColorScheme::Light;
            p.theme = Some(gtk_theme);
        } else if lower.contains("dark") {
            p.color_scheme = FyreColorScheme::Dark;
            p.theme = Some(gtk_theme);
        }
    }

    if let Ok(lang) = env::var("LC_ALL").or_else(|_| env::var("LANG")) {
        let cleaned = lang
            .split('.')
            .next()
            .unwrap_or("")
            .replace('_', "-");
        if !cleaned.is_empty() && cleaned != "C" && cleaned != "POSIX" {
            p.locale = cleaned;
        }
    }

    p
}

/// Returns default GTK dialect capabilities for `@supports` resolution.
#[must_use]
pub fn gtk_default_dialect_capabilities() -> FyreDialectCapabilities {
    FyreDialectCapabilities::empty(FYRE_DIALECT)
        .with_feature("vss")
        .with_feature("custom-modifiers")
        .with_feature("remote-fonts")
        .with_feature("shadow-slots")
        .with_feature("list-virtualization")
}

pub use a11y::{
    AriaChecked, AriaLive, AriaMetadata, announce_aria_live, apply_aria_relations_only,
    apply_aria_to_widget,
};
pub use attributes::{SafeAttributes, sanitize_url};
pub use capabilities::{
    FilePickerHandler, FilePickerRequest, GtkClipboardCapability, GtkFilePickerCapability,
    GtkHapticsCapability, GtkShareCapability, ShareHandler, SharePayload,
};
#[cfg(all(debug_assertions, not(doctest)))]
pub use devtools::{
    DevToolsSnapshot, FyreDevToolsServer, FyreDiagnosticsOverlay, FyreNodeHighlightOverlay,
};
pub use engine::{
    FyreEngine, FyreLifecycleOverlayHost, FyreReachabilityMonitor, FyreTabSession,
    OfflineLifecycleContext, build_gtk_alert_dialog,
};
pub use media::{
    AsyncImagePhase, CachedImage, DEFAULT_IMAGE_CACHE_ENTRIES, FetchedResource,
    FontConfigRegisterHook, FyreFontRegistry, FyreFontResourceFetcher, FyreImageLoader,
    FyreImageResourceFetcher, MAX_FONT_BYTES, MAX_IMAGE_DIMENSION_PX, RegisteredFontFace,
    clamp_dimensions, is_valid_sfnt, sniff_image_dimensions, validate_image_bounds,
};
pub use modifiers::{
    BUILTIN_MODIFIER_NAMES, CustomModifierHandler, DEFAULT_LRU_CAPACITY, GtkAlignToken,
    GtkModifierEngine, GtkTextAlign, MAX_AST_NODES, MAX_EXPR_DEPTH, MAX_MODIFIERS_PER_STYLE,
    MAX_PARSE_ISSUES, MAX_STYLE_BYTES, ModalModifierSpec, ModifierArg, ModifierCall,
    ModifierContext, ParsedModifierChain, ResolvedGtkStyle, builtin_modifier_context,
    is_builtin_modifier, is_safe_css_class, is_safe_css_value, parse_modifier_chain_uncached,
};
pub use navigation::{
    ActiveModalPresentation, FyreDeepLinkConfiguration, FyreDeepLinkRouter,
    FyreRestorableSessionState, MAX_FROZEN_SNAPSHOTS, MAX_RESTORABLE_SESSION_BYTES,
    NavigationCoordinator, NavigationEntry, NavigationErrorBanner,
    RESTORABLE_SESSION_SCHEMA_VERSION,
};
pub use reconciler::{FyreGtkReconciler, GtkReconcilerEvent};
pub use registry::{
    FyreElementRegistry, GtkThrowingViewBuilder, GtkViewBuilder, NativeFunctionHandler,
    TagLookupResult, builtin_gtk_element_specs,
};
pub use store::{
    CommitApplyReport, FyreNode, FyreNodeSnapshot, FyreNodeStore, PendingScrollCommand,
};
