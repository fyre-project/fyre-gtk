//! Layer 1 Fyre bridge crate implementing VML 2.0 (`text/gtk+vml`) and VSS 1.0 (`text/gtk+vss`)
//! for native GTK 4 + Libadwaita applications, backed by the shared Zig `crane-mock` `v0.2.0` engine.
//!
//! Maintains **0 external crate dependencies** (`std` + `libcrane_mock.a` FFI only).

/// Canonical Fyre dialect identifier for GTK 4 + Libadwaita (`SPEC.md` §2.1).
pub const FYRE_DIALECT: &str = "gtk";
/// Primary VML 2.0 MIME media type for GTK.
pub const VML_MEDIA_TYPE: &str = "text/gtk+vml";
/// Legacy VML 2.0 MIME media type alias accepted on parse (`SPEC.md` §2.1).
pub const VML_LEGACY_MEDIA_TYPE: &str = "application/gtk+vml";
/// Primary VSS 1.0 MIME media type for GTK.
pub const VSS_MEDIA_TYPE: &str = "text/gtk+vss";
/// Legacy VSS 1.0 MIME media type alias accepted on parse.
pub const VSS_LEGACY_MEDIA_TYPE: &str = "application/gtk+vss";
/// Shared dialect-agnostic VSS token sheet MIME media type.
pub const VSS_GENERIC_MEDIA_TYPE: &str = "text/vss";

/// The 8 exact lowercase VML Core envelope tags that MUST NOT be registered as Custom Elements (`SPEC.md` §3.2).
pub const RESERVED_ENVELOPE_TAGS: [&str; 8] =
    ["vml", "head", "body", "script", "style", "link", "title", "meta"];

pub(crate) mod ffi;
pub mod geometry;
pub mod json;
pub mod mock_host;
pub mod profile;
pub mod sha256;
pub mod types;
pub mod vml_parser;
pub mod vss;
pub mod wire;

/// Returns the version string reported by the linked shared Zig `crane-mock` static library.
#[must_use]
pub fn crane_mock_version() -> &'static str {
    ffi::mock_version()
}

pub use ffi::{CRANE_MOCK_ERR_INVALID_ARGUMENT, CRANE_MOCK_ERR_PARSE_FAILED, CRANE_MOCK_OK};
pub use geometry::{FyreRect, FyreScrollMetrics, FyreViewportMetrics, GeometrySnapshot};
pub use json::{JsonValue, map_to_json, write_json_string};
pub use mock_host::{
    CapabilityHookFn, FyreHost, FyreHostEvent, FyreRouteResponse, LocalVmlMockHost,
    MAX_HISTORY_DELTA, NativeFunctionHookFn, ProgrammaticMockHost,
};
pub use profile::{
    FyreClientProfile, FyreColorScheme, FyreCompositor, FyreContrast, FyreGtkTarget,
    FyreInputModality, FyreLayoutDirection, parse_accept_header,
};
pub use sha256::{sha256_bytes, sha256_hex};
pub use types::{
    DiagnosticObserver, FyreCapability, FyreCapabilityRegistry, FyreConnectionState,
    FyreConsoleLevel, FyreConsoleMessage, FyreControlState, FyreControlStateSchema, FyreCssEnv,
    FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic, FyreDiagnosticCategory,
    FyreDiagnosticLog, FyreDiagnosticSeverity, FyreDialectManifest, FyreDialogKind,
    FyreDialogRequest, FyreDialogResponse, FyreElementDefinitionSpec, FyreFontDisplay,
    FyreFontFacePayload, FyreFontStyle, FyreImePhase, FyreInputEvent, FyreInteractionStates,
    FyreLifecyclePresentation, FyreLifecycleTemplate, FyreLifecycleTemplateKind,
    FyreLifecycleTemplateStore, FyreLifecycleTemplateTier, FyreMemoryPressureLevel,
    FyreNavigationEvent, FyreNavigationFailure, FyreNavigationKind, FyreNodeId, FyreNodeKind,
    FyrePresentationHint, FyreReachabilityState, FyreScrollAnchor, FyreSubtreeNode, FyreTabId,
    FyreUserPreferences, LIFECYCLE_CACHE_SCHEMA_VERSION, MAX_DIAGNOSTIC_DEDUPE_KEYS,
    MAX_LIFECYCLE_CACHE_BYTES_PER_ORIGIN, MAX_LIFECYCLE_CACHED_ORIGINS, RenderCommit, RenderOp,
    diag_codes, validate_custom_event_json,
};
pub use vml_parser::{
    LocalVmlParser, MAX_VML_NESTING_DEPTH, ParsedVmlDocument, VmlHeadMetadata,
    VmlInlineStyleSheet, VmlMetaTag, VmlParseError, VmlStylesheetLink,
};
pub use vss::{
    FyreDialectCapabilities, LocalVssEngine, LocalVssParser, MAX_IMPORT_DEPTH, MAX_NESTING_DEPTH,
    MAX_STYLESHEET_BYTES, MAX_VAR_EXPANDED_BYTES, MAX_VAR_EXPANSION_DEPTH,
    VssCompiledStylesheetSet, VssCustomProperty, VssImportLoader, VssInlineStyle, VssInternedDiff,
    VssLoadedStylesheet, VssParsedStylesheet, VssResolutionResult, VssRuleStatement,
    VssStylesheetSource,
};
pub use wire::{
    WIRE_MAGIC, WireError, decode_dialect_manifest, decode_input_event, decode_render_commit,
    encode_dialect_manifest, encode_input_event, encode_render_commit,
};
