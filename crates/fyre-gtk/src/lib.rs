//! Layer 2 Native GTK 4 + Libadwaita Fyre Client Runtime (`fyre-gtk`).
//!
//! Connects Layer 1 (`fyre-bridge` over `crane-mock` `v0.2.0`) to real GTK 4 (`gtk4 0.10.3`)
//! and Libadwaita (`libadwaita 0.8.1`) widgets with strict privacy isolation (NEVER links
//! Layer-3 opt-in privacy crates `fyre-location`, `fyre-motion`, or `fyre-notifications`).

pub mod a11y;
pub mod attributes;
pub mod capabilities;
#[cfg(debug_assertions)]
pub mod devtools;
pub mod engine;
pub mod media;
pub mod modifiers;
pub mod navigation;
pub mod reconciler;
pub mod registry;
pub mod store;

pub use a11y::{
    AriaChecked, AriaLive, AriaMetadata, announce_aria_live, apply_aria_relations_only,
    apply_aria_to_widget,
};
pub use attributes::{SafeAttributes, sanitize_url};
pub use capabilities::{
    FilePickerHandler, FilePickerRequest, GtkClipboardCapability, GtkFilePickerCapability,
    GtkShareCapability, ShareHandler, SharePayload,
};
#[cfg(debug_assertions)]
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
    clamp_dimensions, is_valid_sfnt, sniff_image_dimensions,
};
pub use modifiers::{
    BUILTIN_MODIFIER_NAMES, CustomModifierHandler, DEFAULT_LRU_CAPACITY, GtkAlignToken,
    GtkModifierEngine, GtkTextAlign, MAX_AST_NODES, MAX_EXPR_DEPTH, MAX_MODIFIERS_PER_STYLE,
    MAX_PARSE_ISSUES, MAX_STYLE_BYTES, ModifierArg, ModifierCall, ModifierContext,
    ParsedModifierChain, ResolvedGtkStyle, builtin_modifier_context, is_builtin_modifier,
    parse_modifier_chain_uncached,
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
