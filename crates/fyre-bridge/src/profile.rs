//! Native GNOME / GTK 4 + Libadwaita GUI client capability profile and RFC 9110 `Accept`
//! negotiation for `text/gtk+vml` (with legacy `application/gtk+vml` alias support),
//! delegating header parsing and formatting to `crane-mock`.

use std::collections::BTreeMap;
use std::env;

use crate::ffi;
use crate::wire::{WireClientProfile, WireReader, encode_client_profile};
use crate::{FYRE_DIALECT, VML_MEDIA_TYPE};

/// Target desktop / mobile Linux environment negotiated in `Accept: text/gtk+vml; target=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreGtkTarget {
    /// Standard GNOME Desktop running GTK 4 + Libadwaita.
    #[default]
    Gnome,
    /// Generic Linux desktop (XFCE, Sway, Hyprland, KDE, etc.).
    Linux,
    /// macOS running GTK 4 + Libadwaita via Quartz backend.
    MacOs,
    /// Mobile Linux shell (Phosh, Plasma Mobile, compact touch layout).
    MobileLinux,
}

impl FyreGtkTarget {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gnome => "gnome",
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::MobileLinux => "mobile-linux",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "gnome" => Some(Self::Gnome),
            "linux" => Some(Self::Linux),
            "macos" | "darwin" => Some(Self::MacOs),
            "mobile-linux" | "phosh" | "mobile" => Some(Self::MobileLinux),
            _ => None,
        }
    }
}

/// Active GDK display server / compositor backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreCompositor {
    #[default]
    Wayland,
    X11,
    Quartz,
}

impl FyreCompositor {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wayland => "wayland",
            Self::X11 => "x11",
            Self::Quartz => "quartz",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wayland" | "mutter" | "sway" | "hyprland" | "phoc" => Some(Self::Wayland),
            "x11" | "xorg" => Some(Self::X11),
            "quartz" | "macos" => Some(Self::Quartz),
            _ => None,
        }
    }
}

/// Appearance polarity negotiated via `color-scheme=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreColorScheme {
    #[default]
    Light,
    Dark,
    System,
}

impl FyreColorScheme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            "system" => Some(Self::System),
            _ => None,
        }
    }

    /// Resolves `System` to a concrete wire polarity (`0 = light`, `1 = dark`).
    #[must_use]
    pub const fn wire_u8(self) -> u8 {
        match self {
            Self::Light | Self::System => 0,
            Self::Dark => 1,
        }
    }
}

/// Contrast preference negotiated via `contrast=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreContrast {
    #[default]
    Standard,
    Increased,
}

impl FyreContrast {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Increased => "increased",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" | "normal" => Some(Self::Standard),
            "increased" | "high" | "more" => Some(Self::Increased),
            _ => None,
        }
    }
}

/// Primary active input modality negotiated via `input=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreInputModality {
    #[default]
    Pointer,
    Touch,
    Keyboard,
}

impl FyreInputModality {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pointer => "pointer",
            Self::Touch => "touch",
            Self::Keyboard => "keyboard",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pointer" | "mouse" => Some(Self::Pointer),
            "touch" => Some(Self::Touch),
            "keyboard" => Some(Self::Keyboard),
            _ => None,
        }
    }
}

/// Layout direction negotiated via `dir=...`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FyreLayoutDirection {
    #[default]
    Ltr,
    Rtl,
}

impl FyreLayoutDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ltr => "ltr",
            Self::Rtl => "rtl",
        }
    }

    #[must_use]
    pub fn from_wire(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ltr" => Some(Self::Ltr),
            "rtl" => Some(Self::Rtl),
            _ => None,
        }
    }
}

/// GNOME / GTK 4 + Libadwaita GUI capability profile serialized into RFC 9110
/// `Accept: text/gtk+vml; ...` and evaluated by VSS `@media (...)` queries.
#[derive(Debug, Clone, PartialEq)]
pub struct FyreClientProfile {
    /// Active VML/VSS dialect identifier (always `"gtk"`).
    pub dialect: String,
    /// Primary target platform (`gnome`, `linux`, `macos`, `mobile-linux`).
    pub target: FyreGtkTarget,
    /// Active compositor / GDK backend (`wayland`, `x11`, `quartz`).
    pub compositor: FyreCompositor,
    /// Active Libadwaita / GTK theme token (`adwaita`, `adwaita-dark`, etc.).
    pub theme: String,
    /// Libadwaita 1.6+ system accent color token (`blue`, `teal`, `green`, `orange`, `purple`, etc.).
    pub accent_color: String,
    /// Display HiDPI backing scale factor (e.g., `1.0`, `2.0`).
    pub scale: f64,
    /// Current logical window width in points/px.
    pub width: u32,
    /// Current logical window height in points/px.
    pub height: u32,
    /// Appearance polarity (`light`, `dark`, `system`).
    pub color_scheme: FyreColorScheme,
    /// Accessibility contrast preference (`standard`, `increased`).
    pub contrast: FyreContrast,
    /// Accessibility reduced-motion preference.
    pub reduced_motion: bool,
    /// Primary input modality (`pointer`, `touch`, `keyboard`).
    pub input: FyreInputModality,
    /// BCP 47 user locale tag (e.g., `"en-US"`).
    pub locale: String,
    /// Text & layout direction (`ltr`, `rtl`).
    pub dir: FyreLayoutDirection,
    /// Operating system identifier (e.g., `"linux"`, `"macos"`).
    pub os: String,
}

impl Default for FyreClientProfile {
    fn default() -> Self {
        let is_macos = cfg!(target_os = "macos");
        Self {
            dialect: FYRE_DIALECT.to_owned(),
            target: if is_macos { FyreGtkTarget::MacOs } else { FyreGtkTarget::Gnome },
            compositor: if is_macos { FyreCompositor::Quartz } else { FyreCompositor::Wayland },
            theme: "adwaita-dark".to_owned(),
            accent_color: "blue".to_owned(),
            scale: if is_macos { 2.0 } else { 1.0 },
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: FyreInputModality::Pointer,
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: env::consts::OS.to_owned(),
        }
    }
}

impl FyreClientProfile {
    /// Detects the active desktop environment profile from OS / GTK environment variables.
    #[must_use]
    pub fn detect_from_env(width: u32, height: u32) -> Self {
        let mut profile = Self {
            width: width.max(1),
            height: height.max(1),
            ..Self::default()
        };

        if cfg!(target_os = "macos") {
            profile.target = FyreGtkTarget::MacOs;
            profile.compositor = FyreCompositor::Quartz;
        } else {
            let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_ascii_lowercase();
            let session_type = env::var("XDG_SESSION_TYPE").unwrap_or_default().to_ascii_lowercase();
            if desktop.contains("phosh") || width < 520 {
                profile.target = FyreGtkTarget::MobileLinux;
                profile.input = FyreInputModality::Touch;
            } else if desktop.contains("gnome") {
                profile.target = FyreGtkTarget::Gnome;
            } else {
                profile.target = FyreGtkTarget::Linux;
            }
            profile.compositor = if session_type == "x11" || env::var_os("WAYLAND_DISPLAY").is_none() && env::var_os("DISPLAY").is_some() {
                FyreCompositor::X11
            } else {
                FyreCompositor::Wayland
            };
        }

        if let Ok(scheme) = env::var("FYRE_COLOR_SCHEME")
            && let Some(parsed) = FyreColorScheme::from_wire(&scheme)
        {
            profile.color_scheme = parsed;
            profile.theme = if parsed == FyreColorScheme::Dark {
                "adwaita-dark".to_owned()
            } else {
                "adwaita".to_owned()
            };
        }
        if let Ok(raw_locale) = env::var("LC_ALL").or_else(|_| env::var("LANG")) {
            profile.locale = normalize_locale(&raw_locale);
        }
        if let Ok(rm) = env::var("REDUCED_MOTION") {
            profile.reduced_motion = parse_bool_token(&rm).unwrap_or(false);
        }
        profile
    }

    /// Preset: GNOME Desktop (Wayland, Adwaita Dark, pointer).
    #[must_use]
    pub fn gnome_wayland_dark() -> Self {
        Self {
            target: FyreGtkTarget::Gnome,
            compositor: FyreCompositor::Wayland,
            theme: "adwaita-dark".to_owned(),
            accent_color: "blue".to_owned(),
            scale: 2.0,
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: FyreInputModality::Pointer,
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "linux".to_owned(),
            ..Self::default()
        }
    }

    /// Preset: GNOME Desktop (Wayland, Adwaita Light, teal accent).
    #[must_use]
    pub fn gnome_wayland_light() -> Self {
        Self {
            target: FyreGtkTarget::Gnome,
            compositor: FyreCompositor::Wayland,
            theme: "adwaita".to_owned(),
            accent_color: "teal".to_owned(),
            scale: 1.0,
            width: 1280,
            height: 800,
            color_scheme: FyreColorScheme::Light,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: FyreInputModality::Pointer,
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "linux".to_owned(),
            ..Self::default()
        }
    }

    /// Preset: Mobile Linux / Phosh (Wayland, compact touch layout).
    #[must_use]
    pub fn mobile_linux_phosh() -> Self {
        Self {
            target: FyreGtkTarget::MobileLinux,
            compositor: FyreCompositor::Wayland,
            theme: "adwaita-dark".to_owned(),
            accent_color: "orange".to_owned(),
            scale: 2.0,
            width: 360,
            height: 720,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: FyreInputModality::Touch,
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "linux".to_owned(),
            ..Self::default()
        }
    }

    /// Preset: macOS GTK 4 (Quartz, Retina 2x, Adwaita Dark).
    #[must_use]
    pub fn macos_quartz() -> Self {
        Self {
            target: FyreGtkTarget::MacOs,
            compositor: FyreCompositor::Quartz,
            theme: "adwaita-dark".to_owned(),
            accent_color: "purple".to_owned(),
            scale: 2.0,
            width: 1440,
            height: 900,
            color_scheme: FyreColorScheme::Dark,
            contrast: FyreContrast::Standard,
            reduced_motion: false,
            input: FyreInputModality::Pointer,
            locale: "en-US".to_owned(),
            dir: FyreLayoutDirection::Ltr,
            os: "macos".to_owned(),
            ..Self::default()
        }
    }

    /// Emits an RFC 9110 `Accept` header value negotiating `text/gtk+vml` with all profile
    /// parameters via `crane_accept_format`.
    #[must_use]
    pub fn accept_header(&self) -> String {
        let wire = WireClientProfile::from_fyre(self);
        let bytes = encode_client_profile(&wire);
        ffi::accept_format(&bytes).unwrap_or_else(|_| VML_MEDIA_TYPE.to_owned())
    }

    /// Parses an RFC 9110 `Accept` header containing `text/gtk+vml` or legacy
    /// `application/gtk+vml` via `crane_accept_parse_detailed`.
    #[must_use]
    pub fn parse_accept_header(header: &str) -> Option<Self> {
        let (owned_wire, _quality) = ffi::accept_parse_detailed(header, FYRE_DIALECT)?;
        let mut reader = WireReader::new(owned_wire.as_slice());
        let wire = reader.read_client_profile().ok()?;
        Some(Self::from_wire_profile(&wire))
    }

    /// Parses an RFC 9110 `Accept` header and also returns the matched quality factor `q`.
    #[must_use]
    pub fn parse_accept_header_with_quality(header: &str) -> Option<(Self, f64)> {
        let (owned_wire, quality) = ffi::accept_parse_detailed(header, FYRE_DIALECT)?;
        let mut reader = WireReader::new(owned_wire.as_slice());
        let wire = reader.read_client_profile().ok()?;
        Some((Self::from_wire_profile(&wire), quality))
    }

    /// Converts a decoded `crane-mock` [`WireClientProfile`] into a GTK [`FyreClientProfile`].
    #[must_use]
    pub(crate) fn from_wire_profile(wire: &WireClientProfile) -> Self {
        let params: BTreeMap<&str, &str> =
            wire.params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

        let mut profile = Self::default();
        if let Some(target) = params.get("target").and_then(|v| FyreGtkTarget::from_wire(v)) {
            profile.target = target;
        }
        if let Some(comp) = params.get("compositor").and_then(|v| FyreCompositor::from_wire(v)) {
            profile.compositor = comp;
        }
        if let Some(theme) = params.get("theme").filter(|v| !v.trim().is_empty()) {
            profile.theme = (*theme).to_owned();
        }
        if let Some(accent) = params.get("accent-color").filter(|v| !v.trim().is_empty()) {
            profile.accent_color = (*accent).to_owned();
        }
        if let Some(scale) = params
            .get("scale")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            profile.scale = scale;
        }
        if let Some(w) = params.get("width").and_then(|v| v.trim().parse::<u32>().ok()) {
            profile.width = w;
        }
        if let Some(h) = params.get("height").and_then(|v| v.trim().parse::<u32>().ok()) {
            profile.height = h;
        }
        if let Some(scheme) = params.get("color-scheme").and_then(|v| FyreColorScheme::from_wire(v))
        {
            profile.color_scheme = scheme;
        }
        if let Some(contrast) = params.get("contrast").and_then(|v| FyreContrast::from_wire(v)) {
            profile.contrast = contrast;
        }
        if let Some(rm) = params.get("reduced-motion").and_then(|v| parse_bool_token(v)) {
            profile.reduced_motion = rm;
        }
        if let Some(input) = params.get("input").and_then(|v| FyreInputModality::from_wire(v)) {
            profile.input = input;
        }
        if let Some(locale) = params.get("locale").filter(|v| !v.trim().is_empty()) {
            profile.locale = (*locale).to_owned();
        }
        if let Some(dir) = params.get("dir").and_then(|v| FyreLayoutDirection::from_wire(v)) {
            profile.dir = dir;
        }
        if let Some(os) = params.get("os").filter(|v| !v.trim().is_empty()) {
            profile.os = (*os).to_owned();
        }
        profile
    }
}

/// Top-level convenience wrapper for [`FyreClientProfile::parse_accept_header`].
#[must_use]
pub fn parse_accept_header(header: &str) -> Option<FyreClientProfile> {
    FyreClientProfile::parse_accept_header(header)
}

fn parse_bool_token(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn normalize_locale(raw: &str) -> String {
    let base = raw
        .split('.')
        .next()
        .unwrap_or(raw)
        .split('@')
        .next()
        .unwrap_or(raw)
        .trim();
    if base.is_empty() || base.eq_ignore_ascii_case("C") || base.eq_ignore_ascii_case("POSIX") {
        "en-US".to_owned()
    } else {
        base.replace('_', "-")
    }
}
