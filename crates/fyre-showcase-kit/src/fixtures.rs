//! All 16 canonical VML 2.0 (`<!doctype gtk+vml>`) showcase screens, dynamic `/desktop-native`
//! RFC 9110 `Accept` generator, navigation detail subroutes, and offline/error fixtures.

use fyre_bridge::{FyreClientProfile, FyreInputModality, FyreTarget, crane_mock_version};
use fyre_gtk::FYRE_DIALECT;

/// Wraps body markup in a canonical `<!doctype gtk+vml>` envelope linked to `/styles/gtk.vss`.
fn wrap_vml(title: &str, extra_head: &str, body: &str) -> String {
    let safe_title = escape_xml(title);
    format!(
        r#"<!doctype gtk+vml>
<vml>
  <head>
    <title>{safe_title}</title>
    <link rel="stylesheet" type="text/gtk+vss" href="/styles/gtk.vss" />
{extra_head}  </head>
  <body>
    <Clamp maximumSize="880">
      <VStack spacing="14">
{body}
      </VStack>
    </Clamp>
  </body>
</vml>"#
    )
}

/// 01. `/counter` — Counter & Overview
#[must_use]
pub fn route_counter(count: i64) -> String {
    let ver = crane_mock_version();
    wrap_vml(
        "Counter & Overview",
        "",
        &format!(
            r#"        <Card class="hero-card elevated" title="Fyre GTK 4 + Libadwaita" subtitle="VML 2.0 (text/{FYRE_DIALECT}+vml) · crane-mock v{ver}">
          <HStack spacing="10">
            <Badge variant="success">Dialect: {FYRE_DIALECT}</Badge>
            <Badge>crane-mock v{ver}</Badge>
            <Badge>GTK 4 + Adwaita</Badge>
          </HStack>
        </Card>
        <Card class="metric-card" title="Live Atomic Counter">
          <VStack spacing="10">
            <Heading id="counter-value" level="1">Count: {count}</Heading>
            <Text>Mutations apply atomically via RenderOp::SetText without rebuilding sibling GTK widgets.</Text>
            <HStack spacing="8">
              <Button id="btn-dec" label="Decrement" variant="flat" />
              <Button id="btn-inc" label="Increment (+1)" variant="suggested" />
              <Button id="btn-reset" label="Reset" variant="destructive" />
            </HStack>
          </VStack>
        </Card>"#
        ),
    )
}

/// 02. `/desktop-native` — Live Dynamic RFC 9110 `Accept: text/gtk+vml; ...` Negotiation
#[must_use]
pub fn route_desktop_native(profile: &FyreClientProfile, accept_header: &str) -> String {
    let layout_mode = match (profile.target, profile.input) {
        (FyreTarget::Linux, FyreInputModality::Touch) => {
            "Compact Single-Column Touch Layout (Phosh)"
        }
        (FyreTarget::Macos, _) => "Retina Quartz Desktop Shell (macOS GTK 4)",
        (FyreTarget::Linux, _) => "GNOME Adaptive Split-View Desktop (Wayland)",
        _ => "Desktop GTK 4 Workspace",
    };
    let safe_accept = escape_xml(accept_header);
    let safe_theme = escape_xml(profile.theme.as_deref().unwrap_or("adwaita-dark"));
    let safe_accent = escape_xml(
        profile
            .extra_params
            .get("accent-color")
            .map(String::as_str)
            .unwrap_or("#3584e4"),
    );
    let safe_locale = escape_xml(&profile.locale);
    let safe_os = escape_xml(&profile.os);
    let compositor_str = profile.compositor.map_or("wayland", |c| c.as_str());

    wrap_vml(
        "Desktop-Native (RFC 9110 Accept)",
        "",
        &format!(
            r#"        <Card class="hero-card elevated" title="Desktop-Native Content Negotiation" subtitle="{layout_mode}">
          <VStack spacing="8">
            <Text class="hero-accent">Server dynamically negotiated this VML view from live Accept header parameters:</Text>
            <Text id="accept-header-echo">{safe_accept}</Text>
          </VStack>
        </Card>
        <PreferencesGroup title="Negotiated Client Profile">
          <ActionRow title="Target &amp; Compositor" subtitle="target={} · compositor={} · os={safe_os}" />
          <ActionRow title="Theme &amp; Accent" subtitle="theme={safe_theme} · accent-color={safe_accent} · color-scheme={}" />
          <ActionRow title="Viewport &amp; Input" subtitle="{}x{} @ {}x · input={} · contrast={}" />
          <ActionRow title="Locale &amp; Accessibility" subtitle="locale={safe_locale} · dir={} · reduced-motion={}" />
        </PreferencesGroup>
        <Card class="metric-card" title="Switch Live Negotiation Preset">
          <HStack spacing="8">
            <Button id="preset-gnome-dark" label="GNOME Wayland Dark" variant="suggested" />
            <Button id="preset-gnome-light" label="Adwaita Light" />
            <Button id="preset-phosh" label="Mobile Linux (Phosh)" />
            <Button id="preset-macos" label="macOS Quartz" />
          </HStack>
        </Card>"#,
            profile.target.as_str(),
            compositor_str,
            profile.color_scheme.as_str(),
            profile.width,
            profile.height,
            profile.scale,
            profile.input.as_str(),
            profile.contrast.as_str(),
            profile.dir.as_str(),
            profile.reduced_motion,
        ),
    )
}

/// 03. `/vss` — Real VSS 1.0 Showcase (`/styles/gtk.vss` + `@import /styles/tokens.vss` + inline `<style>`)
#[must_use]
pub fn route_vss() -> String {
    let inline_style = r#"    <style type="text/gtk+vss">
      @layer utilities {
        .inline-badge {
          background(#2ec27e);
          color(#0f172a);
          border_radius(999);
          padding(4, 12);
        }
      }
    </style>
"#;
    wrap_vml(
        "View Style Sheets (VSS 1.0)",
        inline_style,
        r##"        <Card class="hero-card elevated" title="VSS 1.0 Cascade + GTK CssProvider" subtitle="External text/gtk+vss + @import /styles/tokens.vss + inline &lt;style&gt;">
          <VStack spacing="10">
            <Text class="hero-accent">Nested &amp; selector styled via --fyre-accent custom property.</Text>
            <HStack spacing="8">
              <Text class="vss-demo-chip">var(--fyre-accent)</Text>
              <Text class="inline-badge">Inline &lt;style&gt; utility layer</Text>
            </HStack>
            <VStack class="vss-reset-box">
              <Text>This box applies reset; before setting its final Adwaita elevated surface.</Text>
            </VStack>
            <VStack class="attr-accent" data-accent="#2ec27e">
              <Text>Reactive border color expanded from attr(data-accent, #3584e4).</Text>
            </VStack>
          </VStack>
        </Card>"##,
    )
}

/// 04. `/typography` — Typography & Remote Fonts
#[must_use]
pub fn route_typography() -> String {
    let font_head = r#"    <FontFace family="FyreDisplay" src="https://fonts.fyre.local/fyre-display.ttf" weight="700" fontStyle="normal" display="swap" />
"#;
    wrap_vml(
        "Typography & Fonts",
        font_head,
        r#"        <Card class="hero-card" title="GTK 4 + Pango Typography Scale">
          <VStack spacing="8">
            <Heading level="1">Display Heading Level 1</Heading>
            <Heading level="2">Section Heading Level 2</Heading>
            <Title text="PascalCase &lt;Title&gt; Custom Element" />
            <Text style="bold()">Bold context-specific modifier on Text element.</Text>
            <Text style="italic()">Italic Pango style modifier with wrapping enabled.</Text>
            <Label text="Selectable GTK Label with explicit font styling" selectable="true" style="font_size(14); letter_spacing(1)" />
            <HStack spacing="8">
              <Badge variant="success">SFNT Validated</Badge>
              <Badge variant="warning">WOFF2 Guarded (FYRE-FONT-002)</Badge>
              <Badge>16 MiB Cap</Badge>
            </HStack>
          </VStack>
        </Card>"#,
    )
}

/// 05. `/buttons` — Buttons, Menus, Popovers & Links
#[must_use]
pub fn route_buttons(clicks: u32) -> String {
    wrap_vml(
        "Buttons, Menus & Actions",
        "",
        &format!(
            r#"        <Card class="hero-card" title="Buttons, Menus &amp; Actions" subtitle="Native Libadwaita button appearances, LinkButton, and MenuButton popovers">
          <VStack spacing="12">
            <HStack spacing="8">
              <Button id="btn-suggested" label="Suggested Action" variant="suggested" />
              <Button id="btn-destructive" label="Destructive" variant="destructive" />
              <Button id="btn-flat" label="Flat Button" variant="flat" />
              <Button id="btn-pill" label="Pill CTA" variant="pill" />
              <Button id="btn-disabled" label="Disabled" disabled="true" />
            </HStack>
            <HStack spacing="10">
              <Menu label="Actions Menu" icon="open-menu-symbolic">
                <Button id="menu-copy" label="Copy Spec URL" variant="flat" />
                <Button id="menu-share" label="Share Document" variant="flat" />
              </Menu>
              <Link destination="https://fyre.dev" label="Visit fyre.dev (PascalCase &lt;Link&gt;)" />
            </HStack>
            <Text id="buttons-click-echo">Total action activations: {clicks}</Text>
          </VStack>
        </Card>"#
        ),
    )
}

/// 06. `/forms` — Interactive Forms & Unidirectional Controls
#[must_use]
pub fn route_forms() -> String {
    wrap_vml(
        "Forms & Controls",
        "",
        r##"        <Card class="hero-card" title="Interactive GTK 4 Form Controls" subtitle="All 8 ControlState schemas synced via unidirectional InputEvent::EditControl">
          <Form>
            <VStack spacing="10">
              <TextField id="form-name" value="Ada Lovelace" placeholder="Full name" aria-label="Full Name" />
              <SecureField id="form-pass" value="secret" placeholder="Passphrase" showPeekIcon="true" />
              <SearchBar id="form-search" value="" placeholder="Filter preferences…" />
              <PreferencesGroup title="Toggles &amp; Selections">
                <SwitchRow id="form-switch-row" title="Enable Wayland Fractional Scaling" subtitle="Synced as ControlState::Checked" isOn="true" />
                <ActionRow title="Primary Toggle">
                  <Toggle id="form-toggle" isOn="true" />
                </ActionRow>
              </PreferencesGroup>
              <Checkbox id="form-checkbox" label="Accept VML 2.1 strict XML parsing" checked="true" />
              <HStack spacing="12">
                <Slider id="form-slider" value="65" min="0" max="100" step="5" />
                <Stepper id="form-stepper" value="4" min="0" max="20" step="1" />
              </HStack>
              <HStack spacing="12">
                <Picker id="form-picker" selection="Adwaita Dark" options="Adwaita Dark,Adwaita Light,High Contrast" />
                <ColorPicker id="form-color" value="#3584e4" title="Accent Color" />
              </HStack>
              <TextEditor id="form-notes" value="Multi-line GtkTextView synced via unidirectional EditControl." />
              <DatePicker id="form-date" value="2026-12-13" />
            </VStack>
          </Form>
        </Card>"##,
    )
}

/// 07. `/indicators` — Indicators, Feedback & WAI-ARIA Live Regions
#[must_use]
pub fn route_indicators() -> String {
    wrap_vml(
        "Indicators & Feedback",
        "",
        r#"        <Banner title="Live GTK 4 Banner Notification" buttonLabel="Acknowledge" revealed="true" />
        <Card class="hero-card" title="Progress, Gauges &amp; ARIA Live Regions">
          <VStack spacing="12">
            <ProgressView value="0.72" total="1.0" text="72% Synced" aria-label="Sync progress" aria-valuenow="72" aria-valuemin="0" aria-valuemax="100" aria-valuetext="72 percent" />
            <Gauge value="0.85" min="0" max="1" aria-label="Signal Strength" />
            <HStack spacing="10">
              <Spinner spinning="true" />
              <Text role="status" aria-live="polite">Background synchronization healthy.</Text>
              <Badge variant="success">Online</Badge>
            </HStack>
          </VStack>
        </Card>
        <StatusPage title="All Systems Nominal" description="Native adw::StatusPage indicator surface." icon="emblem-ok-symbolic" />"#,
    )
}

/// 08. `/layout` — Adaptive Layout & Libadwaita Containers
#[must_use]
pub fn route_layout() -> String {
    wrap_vml(
        "Layout & Grids",
        "",
        r#"        <Card class="hero-card" title="GTK 4 + Libadwaita Layout Primitives">
          <VStack spacing="12">
            <Grid columns="3" rowSpacing="8" columnSpacing="8" homogeneous="true">
              <Card class="metric-card" title="Cell 1"><Text>Grid Col 1</Text></Card>
              <Card class="metric-card" title="Cell 2"><Text>Grid Col 2</Text></Card>
              <Card class="metric-card" title="Cell 3"><Text>Grid Col 3</Text></Card>
            </Grid>
            <Divider orientation="horizontal" />
            <FlowBox rowSpacing="6" columnSpacing="6" maxChildrenPerLine="4">
              <Badge>VStack</Badge>
              <Badge>HStack</Badge>
              <Badge>ZStack</Badge>
              <Badge>Clamp</Badge>
              <Badge>FlowBox</Badge>
            </FlowBox>
            <GroupBox label="Grouped Libadwaita Rows">
              <PreferencesGroup title="PreferencesGroup">
                <ExpanderRow title="ExpanderRow Details" subtitle="Expandable nested rows" expanded="true">
                  <ActionRow title="Nested ActionRow" subtitle="Rendered inside adw::ExpanderRow" />
                </ExpanderRow>
              </PreferencesGroup>
            </GroupBox>
          </VStack>
        </Card>"#,
    )
}

/// 09. `/collections` — Lists, Tables, TabView & ScrollView
#[must_use]
pub fn route_collections() -> String {
    wrap_vml(
        "Lists, Tables & Collections",
        "",
        r#"        <Card class="hero-card" title="Lists, Multi-Column Tables &amp; Tabs">
          <VStack spacing="12">
            <TabView selection="table-tab">
              <Tab id="table-tab" title="Table">
                <Table>
                  <TableColumn title="Layer" />
                  <TableColumn title="Crate" />
                  <TableColumn title="Dependencies" />
                  <TableRow id="r1">
                    <TableCell><Text>Layer 1</Text></TableCell>
                    <TableCell><Text>fyre-bridge</Text></TableCell>
                    <TableCell><Badge variant="success">0 external</Badge></TableCell>
                  </TableRow>
                  <TableRow id="r2">
                    <TableCell><Text>Layer 2</Text></TableCell>
                    <TableCell><Text>fyre-gtk</Text></TableCell>
                    <TableCell><Badge>gtk4 + adw</Badge></TableCell>
                  </TableRow>
                </Table>
              </Tab>
              <Tab id="list-tab" title="ListView">
                <List selectionMode="single">
                  <ActionRow title="GNOME Wayland" subtitle="Primary Linux compositor" />
                  <ActionRow title="macOS Quartz" subtitle="Native macOS GDK backend" />
                </List>
              </Tab>
            </TabView>
            <DisclosureGroup label="Scrollable Disclosure Notes" isExpanded="true">
              <ScrollView>
                <Text>Scrollable GTK ScrolledWindow controlled by RenderOp::ScrollTo and ScrollIntoView.</Text>
              </ScrollView>
            </DisclosureGroup>
          </VStack>
        </Card>"#,
    )
}

/// 10. `/graphics` — Graphics, Shapes & Cairo DrawingArea
#[must_use]
pub fn route_graphics() -> String {
    wrap_vml(
        "Graphics & Shapes",
        "",
        r#"        <Card class="hero-card" title="GTK 4 Cairo Shapes &amp; DrawingArea" subtitle="Context-specific Shape modifiers (fill, stroke) rendered directly in Cairo">
          <HStack spacing="16">
            <Rectangle width="96" height="72" style="fill(#3584e4); stroke(#99c1f1, 2)" />
            <RoundedRectangle width="96" height="72" cornerRadius="16" style="fill(#2ec27e); stroke(#8ff0a4, 2)" />
            <Circle diameter="72" style="fill(#e5a50a); stroke(#f9f06b, 2)" />
            <Capsule width="120" height="48" style="fill(#9141ac); stroke(#dc8add, 2)" />
            <Canvas width="144" height="84" style="fill(#3584e4); stroke(#62a0ea, 2)" />
          </HStack>
        </Card>"#,
    )
}

/// 11. `/animations` — Motion, Transitions & Reduced Motion
#[must_use]
pub fn route_animations(reduced_motion: bool) -> String {
    let status = if reduced_motion {
        "Reduced Motion ACTIVE — CSS transitions, GTK animations &amp; spinners paused."
    } else {
        "Full Motion ENABLED — Smooth GTK CSS transitions &amp; spinners active."
    };
    let spinning = if reduced_motion { "false" } else { "true" };
    wrap_vml(
        "Motion & Animations",
        "",
        &format!(
            r#"        <Card class="hero-card" title="Declarative Motion &amp; Reduced-Motion Sync" subtitle="{status}">
          <VStack spacing="12">
            <HStack spacing="10">
              <Spinner id="anim-spinner" spinning="{spinning}" />
              <Text style="transition('all 200ms ease-out')">Animated surface synced with ClientProfile.reduced_motion &amp; gtk-enable-animations.</Text>
            </HStack>
            <Button id="btn-toggle-reduced-motion" label="Toggle Reduced Motion" variant="suggested" />
          </VStack>
        </Card>"#
        ),
    )
}

/// 12. `/media` — Images, Icon Theme Symbols & `<AsyncImage>` Phase Slots
#[must_use]
pub fn route_media() -> String {
    wrap_vml(
        "Images & Symbols",
        "",
        r#"        <Card class="hero-card" title="Native Icon Theme Symbols &amp; AsyncImage Phases">
          <VStack spacing="12">
            <HStack spacing="12">
              <Image icon="applications-system-symbolic" pixelSize="32" alt="System" />
              <Image icon="weather-clear-symbolic" pixelSize="32" alt="Clear" />
              <Image icon="emblem-favorite-symbolic" pixelSize="32" alt="Favorite" />
              <Image icon="security-high-symbolic" pixelSize="32" alt="Security" />
            </HStack>
            <AsyncImage src="https://cdn.fyre.local/demo-banner.png" alt="Demo Banner">
              <VStack template="phase.empty"><Text>Loading remote image…</Text></VStack>
              <VStack template="phase.success"><Badge variant="success">Loaded GdkTexture</Badge></VStack>
              <VStack template="phase.failure"><Badge variant="error">Image Unavailable</Badge></VStack>
            </AsyncImage>
          </VStack>
        </Card>"#,
    )
}

/// 13. `/navigation` — Navigation Stack, Sheets, FullScreenCovers & Dialogs
#[must_use]
pub fn route_navigation() -> String {
    wrap_vml(
        "Navigation, Sheets & Dialogs",
        "",
        r#"        <Card class="hero-card" title="NavigationCoordinator, Modals &amp; FIFO Dialogs">
          <VStack spacing="10">
            <HStack spacing="8">
              <NavigationLink destination="/navigation/detail-1" title="Push Detail #1" presentation="push" />
              <Button id="btn-open-sheet" label="Present Sheet" variant="suggested" />
              <Button id="btn-open-cover" label="Present FullScreenCover" />
            </HStack>
            <HStack spacing="8">
              <Button id="btn-dialog-alert" label="Alert Dialog" />
              <Button id="btn-dialog-confirm" label="Confirm Dialog" />
              <Button id="btn-dialog-prompt" label="Prompt Dialog" />
            </HStack>
          </VStack>
        </Card>"#,
    )
}

#[must_use]
pub fn route_navigation_detail(level: u8) -> String {
    let next_btn = if level == 1 {
        r#"<NavigationLink destination="/navigation/detail-2" title="Push Detail #2" presentation="push" />"#
    } else {
        r#"<Button id="btn-pop-root" label="Pop to Root" variant="destructive" />"#
    };
    wrap_vml(
        &format!("Navigation Detail #{level}"),
        "",
        &format!(
            r#"        <Card class="hero-card" title="Navigation Stack Depth #{level}">
          <VStack spacing="10">
            <Text>Frozen back-stack snapshot captured prior to push (16-entry LRU).</Text>
            <HStack spacing="8">
              <Button id="btn-nav-back" label="Go Back" />
              {next_btn}
            </HStack>
          </VStack>
        </Card>"#
        ),
    )
}

/// 14. `/lifecycle` — 4-Tier `<head>` Lifecycle Templates & Offline PWA UX
#[must_use]
pub fn route_lifecycle() -> String {
    let head_templates = r#"    <StatusPage template="disconnected" presentation="overlay" title="Offline (Tier 1 Live Head)" description="Live &lt;head&gt; template rendered while preserving the DOM underneath.">
      <Text context="errorMessage">Connection lost.</Text>
      <HStack spacing="8">
        <Button action="retry" label="Retry Route" variant="suggested" />
        <Button action="back" label="Dismiss" />
      </HStack>
    </StatusPage>
    <StatusPage template="error" presentation="replace" title="Server Error (Tier 1 Live Head)" description="Full-screen replace cover keeping FyreNodeStore intact underneath.">
      <Text context="statusCode">503</Text>
      <Text context="failedURL">/lifecycle/error</Text>
      <HStack spacing="8">
        <Button action="retry" label="Retry" variant="suggested" />
        <Button action="reload" label="Reload" />
        <Button action="back" label="Back" />
      </HStack>
    </StatusPage>
"#;
    wrap_vml(
        "Lifecycle Templates & Offline",
        head_templates,
        r#"        <Card class="hero-card" title="4-Tier &lt;head&gt; Lifecycle Cascade &amp; Offline PWA">
          <VStack spacing="10">
            <Text>Tier 1 LiveHead &gt; Tier 2 SHA-256 Disk Cache &gt; Tier 3 Bundled &gt; Tier 4 Built-in.</Text>
            <HStack spacing="8">
              <Button id="btn-sim-offline" label="Toggle Offline Mode" />
              <Button id="btn-sim-error" label="Trigger HTTP 503" variant="destructive" />
              <Button id="btn-open-cached" label="Open Offline-Cached Route" variant="suggested" />
            </HStack>
          </VStack>
        </Card>"#,
    )
}

/// 15. `/resiliency` — Intentional Fault-Isolation & Diagnostics Lab
#[must_use]
pub fn route_resiliency() -> String {
    wrap_vml(
        "Resiliency & Diagnostics Lab",
        "",
        r#"        <Card class="hero-card" title="Resiliency &amp; Fault-Isolation Lab" subtitle="Intentionally triggers FYRE-TAG/MOD/ATTR/VIEW diagnostics without crashing">
          <VStack spacing="10">
            <UnknownGtkWidget>
              <Text>Child of unknown tag renders transparently (FYRE-TAG-001).</Text>
            </UnknownGtkWidget>
            <vstack>
              <Text>Lowercase casing typo suggests &lt;VStack&gt; (FYRE-TAG-002).</Text>
            </vstack>
            <Text style="nonexistent_mod(); opacity(99); fill(#3584e4)">Invalid modifier recovery (FYRE-MOD-001/002/003).</Text>
            <HStack spacing="NaN">
              <Link destination="javascript:alert(1)" label="Sanitized unsafe URL (FYRE-ATTR-001)" />
            </HStack>
            <ThrowingProbeView />
            <Text role="region" aria-label="Accessible Resiliency Status">Siblings remain intact after isolated view fault (FYRE-VIEW-001).</Text>
          </VStack>
        </Card>"#,
    )
}

/// 16. `/benchmark` — Incremental `RenderOp` Diff Stress
#[must_use]
pub fn route_benchmark(last_us: u128) -> String {
    let mut rows = String::new();
    for i in 1..=20 {
        rows.push_str(&format!(
            "            <ActionRow id=\"bench-row-{i}\" title=\"Row #{i}\" subtitle=\"Idle\" />\n"
        ));
    }
    let summary = if last_us == 0 {
        "Click 'Run 200-Op Diff Burst' to measure live 200-op incremental reconcile timing.".to_owned()
    } else {
        format!("Last 200-op incremental burst: {last_us} µs")
    };
    wrap_vml(
        "Benchmark & Diff Stress",
        "",
        &format!(
            r#"        <Card id="bench-card" class="hero-card" title="200-Op Incremental Diff Benchmark" subtitle="Last burst duration: {last_us} µs">
          <VStack spacing="8">
            <Text id="bench-summary">{summary}</Text>
            <Button id="btn-run-burst" label="Run 200-Op Diff Burst" variant="suggested" />
            <PreferencesGroup title="Live Mutation Targets">
{rows}            </PreferencesGroup>
          </VStack>
        </Card>"#
        ),
    )
}

/// Builds a valid, zero-dependency 280×96 RGBA PNG banner for `/media`'s `<AsyncImage>` demo
/// so `gdk::Texture::from_bytes` decodes a real visual graphic without external assets.
#[must_use]
pub fn demo_banner_png_bytes() -> Vec<u8> {
    let width: u32 = 280;
    let height: u32 = 96;
    let row_bytes = (width as usize) * 4 + 1;
    let mut raw = Vec::with_capacity(row_bytes * height as usize);

    for y in 0..height {
        raw.push(0u8); // PNG filter type 0 (None)
        let yf = f64::from(y) / f64::from(height);
        for x in 0..width {
            let xf = f64::from(x) / f64::from(width);
            // Fyre faceted orange-coral to Adwaita cobalt gradient with geometric diagonal facet
            let facet = if (xf * 0.75 + yf * 0.45) > 0.58 { 1.12 } else { 0.92 };
            let r = ((255.0 * (1.0 - xf) + 53.0 * xf) * facet).clamp(0.0, 255.0);
            let g = ((94.0 * (1.0 - xf) + 132.0 * xf + 28.0 * (1.0 - yf)) * facet).clamp(0.0, 255.0);
            let b = ((38.0 * (1.0 - xf) + 228.0 * xf) * facet).clamp(0.0, 255.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                raw.push(r as u8);
                raw.push(g as u8);
                raw.push(b as u8);
                raw.push(255u8);
            }
        }
    }

    // Wrap raw scanlines in valid RFC 1950 zlib stream using uncompressed DEFLATE blocks
    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78);
    zlib.push(0x01);
    let mut offset = 0usize;
    while offset < raw.len() {
        let remaining = raw.len() - offset;
        let block_len = remaining.min(65_535);
        let is_final = offset + block_len == raw.len();
        zlib.push(u8::from(is_final));
        #[allow(clippy::cast_possible_truncation)]
        let len_u16 = block_len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + block_len]);
        offset += block_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 128);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA color type
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_png_chunk(&mut png, *b"IHDR", &ihdr);
    write_png_chunk(&mut png, *b"IDAT", &zlib);
    write_png_chunk(&mut png, *b"IEND", &[]);
    png
}

/// Builds a compact, structurally valid TrueType SFNT (`.ttf`) font for `"FyreDisplay"` with
/// accurate OpenType table directory, required tables (`cmap`, `glyf`, `head`, `hhea`, `hmtx`,
/// `loca`, `maxp`, `name`, `post`), and exact SFNT table + `head.checkSumAdjustment` checksums.
#[must_use]
pub fn demo_sfnt_font_bytes() -> Vec<u8> {
    // 1. `head` table (54 bytes; magic 0x5F0F3CF5, unitsPerEm = 1000, indexToLocFormat = 0 short)
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]); // major/minor 1.0
    head[4..8].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]); // fontRevision 1.0
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
    head[16..18].copy_from_slice(&0x000Bu16.to_be_bytes()); // flags
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
    head[36..38].copy_from_slice(&0i16.to_be_bytes()); // xMin
    head[38..40].copy_from_slice(&(-200i16).to_be_bytes()); // yMin
    head[40..42].copy_from_slice(&600i16.to_be_bytes()); // xMax
    head[42..44].copy_from_slice(&800i16.to_be_bytes()); // yMax
    head[46..48].copy_from_slice(&8u16.to_be_bytes()); // lowestRecPPEM
    head[48..50].copy_from_slice(&2i16.to_be_bytes()); // fontDirectionHint

    // 2. `hhea` table (36 bytes)
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascender
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descender
    hhea[10..12].copy_from_slice(&600u16.to_be_bytes()); // advanceWidthMax
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics

    // 3. `maxp` table (version 1.0, 32 bytes, 1 glyph `.notdef`)
    let mut maxp = vec![0u8; 32];
    maxp[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]);
    maxp[4..6].copy_from_slice(&1u16.to_be_bytes()); // numGlyphs = 1

    // 4. `hmtx` table (4 bytes: 1 metric = advance 600, lsb 0)
    let mut hmtx = Vec::with_capacity(4);
    hmtx.extend_from_slice(&600u16.to_be_bytes());
    hmtx.extend_from_slice(&0i16.to_be_bytes());

    // 5. `loca` (short format: 2 entries = 4 bytes) & `glyf` (4 zero bytes for empty .notdef)
    let loca = vec![0u8; 4];
    let glyf = vec![0u8; 4];

    // 6. `post` table (format 3.0, 32 bytes)
    let mut post = vec![0u8; 32];
    post[0..4].copy_from_slice(&[0x00, 0x03, 0x00, 0x00]);

    // 7. `cmap` table (minimal format 4 subtable mapping BMP space -> glyph 0)
    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes()); // version
    cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
    cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = Windows
    cmap.extend_from_slice(&1u16.to_be_bytes()); // encodingID = Unicode BMP
    cmap.extend_from_slice(&12u32.to_be_bytes()); // offset
    // Format 4 subtable (32 bytes, 1 end-sentinel segment 0xFFFF)
    cmap.extend_from_slice(&4u16.to_be_bytes()); // format
    cmap.extend_from_slice(&32u16.to_be_bytes()); // length
    cmap.extend_from_slice(&0u16.to_be_bytes()); // language
    cmap.extend_from_slice(&4u16.to_be_bytes()); // segCountX2 = 2 * 2
    cmap.extend_from_slice(&2u16.to_be_bytes()); // searchRange
    cmap.extend_from_slice(&0u16.to_be_bytes()); // entrySelector
    cmap.extend_from_slice(&2u16.to_be_bytes()); // rangeShift
    cmap.extend_from_slice(&0x0020u16.to_be_bytes()); // endCode[0] = ' '
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes()); // endCode[1]
    cmap.extend_from_slice(&0u16.to_be_bytes()); // reservedPad
    cmap.extend_from_slice(&0x0020u16.to_be_bytes()); // startCode[0]
    cmap.extend_from_slice(&0xFFFFu16.to_be_bytes()); // startCode[1]
    cmap.extend_from_slice(&(-32i16).to_be_bytes()); // idDelta[0] -> 0
    cmap.extend_from_slice(&1i16.to_be_bytes()); // idDelta[1] -> 0
    cmap.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset[0]
    cmap.extend_from_slice(&0u16.to_be_bytes()); // idRangeOffset[1]

    // 8. `name` table naming the family "FyreDisplay" (Windows Unicode BMP UTF-16BE)
    let family_utf16: Vec<u8> = "FyreDisplay"
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    let subfam_utf16: Vec<u8> = "Bold"
        .encode_utf16()
        .flat_map(u16::to_be_bytes)
        .collect();
    let mut name = Vec::new();
    let records: [(u16, &[u8]); 3] = [
        (1, &family_utf16), // Font Family
        (2, &subfam_utf16), // Font Subfamily
        (4, &family_utf16), // Full Font Name
    ];
    let header_len = 6 + records.len() * 12;
    name.extend_from_slice(&0u16.to_be_bytes()); // format 0
    #[allow(clippy::cast_possible_truncation)]
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    #[allow(clippy::cast_possible_truncation)]
    name.extend_from_slice(&(header_len as u16).to_be_bytes());
    let mut str_offset = 0u16;
    for (name_id, bytes) in &records {
        name.extend_from_slice(&3u16.to_be_bytes()); // platformID Windows
        name.extend_from_slice(&1u16.to_be_bytes()); // encodingID Unicode BMP
        name.extend_from_slice(&0x0409u16.to_be_bytes()); // en-US
        name.extend_from_slice(&name_id.to_be_bytes());
        #[allow(clippy::cast_possible_truncation)]
        let blen = bytes.len() as u16;
        name.extend_from_slice(&blen.to_be_bytes());
        name.extend_from_slice(&str_offset.to_be_bytes());
        str_offset = str_offset.saturating_add(blen);
    }
    for (_, bytes) in &records {
        name.extend_from_slice(bytes);
    }

    // Assemble sorted SFNT table directory
    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name),
        (*b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    #[allow(clippy::cast_possible_truncation)]
    let num_tables = tables.len() as u16;
    let entry_selector = (num_tables.ilog2()) as u16;
    let search_range = (1u16 << entry_selector) * 16;
    let range_shift = num_tables * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]); // sfntVersion TrueType
    out.extend_from_slice(&num_tables.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut next_offset = 12usize + tables.len() * 16;
    let mut head_offset = 0usize;
    for (tag, data) in &tables {
        if tag == b"head" {
            head_offset = next_offset;
        }
        let checksum = sfnt_checksum(data);
        out.extend_from_slice(tag);
        out.extend_from_slice(&checksum.to_be_bytes());
        #[allow(clippy::cast_possible_truncation)]
        out.extend_from_slice(&(next_offset as u32).to_be_bytes());
        #[allow(clippy::cast_possible_truncation)]
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        next_offset += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    // Write `head.checkSumAdjustment = 0xB1B0AFBA - whole_font_checksum`
    let whole_sum = sfnt_checksum(&out);
    let adj = 0xB1B0_AFBAu32.wrapping_sub(whole_sum);
    if head_offset + 12 <= out.len() {
        out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
    }
    out
}

fn sfnt_checksum(bytes: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = bytes.get(i + 1).copied().unwrap_or(0);
        let b2 = bytes.get(i + 2).copied().unwrap_or(0);
        let b3 = bytes.get(i + 3).copied().unwrap_or(0);
        sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
        i += 4;
    }
    sum
}

fn write_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    #[allow(clippy::cast_possible_truncation)]
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in bytes {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
