<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-light.svg" />
    <img alt="fyre" src="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" height="64" />
  </picture>
</p>

# Fyre GTK (`fyre-gtk`)

A native **GTK 4 + Libadwaita** client runtime in Rust for **View Markup Language 2.1 (`text/gtk+vml`)** and **View Style Sheets 1.1 (`text/gtk+vss` & `text/vss`)**, powered by the shared hardened **`fyre-bridge` `v0.3.0`** crate and shared Zig **`crane-mock` `v0.3.0`** engine.

Fyre GTK translates server-driven VML trees, atomic `RenderCommit` batches, and VSS 1.1 Core stylesheets into live native GTK 4 and Libadwaita widgets (`gtk4::Box`, `gtk4::ListView` virtualization backed by `gio::ListStore` + `SignalListItemFactory`, `adw::Clamp`, `adw::HeaderBar`, `adw::PreferencesGroup`, `adw::ActionRow`, `adw::SwitchRow`, `adw::ExpanderRow`, `adw::StatusPage`, `adw::Banner`, `adw::NavigationSplitView`, `adw::AlertDialog`, per-node scoped `gtk4::CssProvider`, and `gtk4::Accessible` WAI-ARIA) across GNOME Wayland, Linux X11, Mobile Linux (Phosh), and macOS Quartz.

## Media Types & Canonical Dialect

| Concept | Value |
| --- | --- |
| **Dialect Token** | `gtk` |
| **VML Media Type** | `text/gtk+vml` (legacy parse alias `application/gtk+vml`) |
| **VSS Media Type** | `text/gtk+vss` (shared token sheet `text/vss`) |
| **Doctype** | `<!doctype gtk+vml>` (or `<!doctype vml>`) |
| **Accept Header** | `Accept: text/gtk+vml; target=linux; os=6.12; input=pointer; color-scheme=dark; contrast=standard; reduced-motion=false; locale=en-US; dir=ltr; scale=1; width=1280; height=800; compositor=wayland; theme=adwaita-dark; accent-color=#3584e4` |

## Four-Layer Architecture

| Layer | Crate(s) | Purpose |
| --- | --- | --- |
| **Layer 1** | `fyre-bridge` (`v0.3.0`, shared crate) | Zero external crate dependencies (`std` + vendored `libcrane_mock.a` `v0.3.0` FFI only). Bounded iterative `FYRE_WIRE_V1` (`0x46595201`) codec (2,000+ depth & DAG rejection), strictly unidirectional 7 `InputEvent`s (`0..=6`), transactional `NodeStore` with undo-log rollback and `u64::MAX -> 1` sequence wraparound, all 14 `RenderOp`s, all 8 `ControlState`s, origin-keyed SHA-256 Tier-2 lifecycle disk cache, `sanitize_url`, `sanitize_font_extension`, and debug-only `devtools_guard`. |
| **Layer 2** | `crates/fyre-gtk` | Native GTK 4 (`0.10.3`, `v4_14`) + Libadwaita (`0.8.1`, `v1_6`) runtime: `FyreEngine`, `FyreTabSession`, `FyreNodeStore`, 60+ PascalCase `FyreElementRegistry` + immutable boot `DialectManifest`, 512-LRU DoS-bounded & CSS-injection-hardened `GtkModifierEngine` + VSS §11 + lock-free `@supports` probe, `FyreGtkReconciler` with per-node `gtk4::CssProvider` and `gtk4::ListView` virtualization (`<List>`, `<LazyVStack>`, `<Table>`), 13-attribute WAI-ARIA `gtk4::Accessible`, `NavigationCoordinator`, 16-entry frozen snapshots, `FyreDeepLinkRouter`, 64 KiB `FyreRestorableSessionState`, `FyreFontRegistry`, `FyreImageLoader` (`<= 4096×4096` pre-decode guard), Tier-A privacy-safe capabilities (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`), and debug-only (`#[cfg(debug_assertions)]`) Bearer-authenticated `FyreDevToolsServer` + overlays. |
| **Layer 3** | `crates/fyre-location`, `crates/fyre-motion`, `crates/fyre-notifications` | Separate opt-in privacy-isolated crates (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`) depending ONLY on `fyre-bridge`. **Never** linked by `fyre-gtk`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`. |
| **Layer 4** | `crates/fyre-showcase-kit`, `crates/fyre-showcase-app`, `crates/fyre-gtk/examples/fyre_starter.rs` | Complete 16-route GTK 4 + Libadwaita showcase with bundled `fyre-mark.svg`, 3-tab syntax-highlighted Source Inspector (`VML`, `gtk.vss`, `tokens.vss`) + Copy button, `--route` / `--inspector` / `--check` / `--bench` flags, and minimal standalone `fyre_starter` example. |

## 16-Route Showcase Catalog

| # | Route | Screen | Highlights |
| --- | --- | --- | --- |
| 01 | `/counter` | Counter & Overview | Live atomic `RenderOp::SetText` counter, dialect & `crane-mock` version badge |
| 02 | `/desktop-native` | Desktop-Native (`Accept`) | Dynamic RFC 9110 `Accept` negotiation across GNOME Wayland Dark, Adwaita Light, Phosh & macOS Quartz |
| 03 | `/vss` | View Style Sheets (VSS) | `/styles/gtk.vss` + `@import /styles/tokens.vss` + inline `<style>`, `@layer`, `@media`, `@supports`, `&`, `var()`, `attr()`, `reset;` |
| 04 | `/typography` | Typography & Fonts | `Heading`, PascalCase `<Title>`, `Label`, `Badge`, `<FontFace>` SFNT/WOFF2 guards |
| 05 | `/buttons` | Buttons, Menus & Actions | Libadwaita button variants, `MenuButton` popover, PascalCase `<Link>` |
| 06 | `/forms` | Forms & Controls | `TextField`, `SecureField`, `SearchBar`, `SwitchRow`, `Toggle`, `Checkbox`, `Slider`, `Stepper`, `Picker`, `ColorPicker`, `TextEditor`, `DatePicker` |
| 07 | `/indicators` | Indicators & Feedback | `Banner`, `ProgressView`, `Gauge`, `Spinner`, `StatusPage`, WAI-ARIA live regions |
| 08 | `/layout` | Layout & Grids | `VStack`, `HStack`, `Grid`, `FlowBox`, `Clamp`, `Card`, `PreferencesGroup`, `ExpanderRow`, `GroupBox` |
| 09 | `/collections` | Lists, Tables & Tabs | `TabView`, `Table`, `List`, `DisclosureGroup`, `ScrollView` |
| 10 | `/graphics` | Graphics & Shapes | Cairo `Rectangle`, `RoundedRectangle`, `Circle`, `Capsule`, `Canvas` + VSS §11 shape modifiers |
| 11 | `/animations` | Motion & Animations | CSS transitions & live `reduced_motion` synchronization |
| 12 | `/media` | Images & Symbols | GTK icon-theme `<Image>` & `<AsyncImage>` (`phase.empty` / `phase.success` / `phase.failure`) |
| 13 | `/navigation` | Navigation & Dialogs | Push/pop stack, `sheet` vs `fullScreenCover`, `AdwAlertDialog` (`alert`, `confirm`, `prompt`) |
| 14 | `/lifecycle` | Lifecycle & Offline | 4-tier `<head>` templates, `overlay` vs `replace`, offline PWA cache, `action="retry|reload|back"`, `<Text context="...">` |
| 15 | `/resiliency` | Resiliency Lab | Intentional `FYRE-TAG-001/002`, `FYRE-MOD-001..003`, `FYRE-ATTR-001`, `FYRE-VIEW-001` fault isolation |
| 16 | `/benchmark` | Benchmark & Stress | 200-op incremental `RenderOp` diff burst with microsecond latency reporting |

## Quick Start

### Prerequisites

- **Rust 1.85+** (Rust 2024 edition; tested on `rustc 1.91.1`)
- **GTK 4.14+** and **Libadwaita 1.6+** development libraries (`pkg-config --modversion gtk4 libadwaita-1`)

### Build, Test, Lint, Run & Benchmark

```bash
# Run full workspace conformance test suite (including main-thread GTK 4 + Libadwaita widget tests)
./scripts/run-showcase.sh test

# Strict Clippy lint gate (0 warnings)
./scripts/run-showcase.sh clippy

# Headless 16-route zero-diagnostic verification
./scripts/run-showcase.sh check

# Launch the interactive GTK 4 + Libadwaita 16-route showcase
./scripts/run-showcase.sh run --route /vss --inspector

# Launch the minimal Layer-2 starter example
./scripts/run-showcase.sh starter

# Full Release build, performance benchmark, privacy isolation audit & nm symbol audit
./scripts/benchmark.sh

# Refresh vendored crane-mock v0.3.0 static libraries (with SHA256SUMS verification)
./scripts/sync-crane-mock.sh

# Run fyre-tck conformance adapter
./scripts/run-tck-adapter.sh
```

## Specifications & Ecosystem

- **Fyre Native Client Specification (`SPEC.md`):** https://github.com/fyre-project/client-spec
- **VML 2.0 Specification:** https://github.com/fyre-project/vml-spec
- **VSS 1.0 Specification:** https://github.com/fyre-project/vss-spec
- **Shared Zig Mock Crane Engine (`crane-mock`):** https://github.com/fyre-project/crane-mock
- **Crane Web Engine:** https://github.com/fyre-project/crane

## License

Licensed under the [MIT License](LICENSE) (`Copyright (c) 2026 Brian Cardarella`).
