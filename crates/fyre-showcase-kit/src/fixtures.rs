//! All 16 canonical VML 2.0 (`<!doctype gtk+vml>`) showcase screens, dynamic `/desktop-native`
//! RFC 9110 `Accept` generator, navigation detail subroutes, and offline/error fixtures.

use fyre_bridge::{FYRE_DIALECT, FyreClientProfile, FyreGtkTarget, crane_mock_version};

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
    let layout_mode = match profile.target {
        FyreGtkTarget::MobileLinux => "Compact Single-Column Touch Layout (Phosh)",
        FyreGtkTarget::MacOs => "Retina Quartz Desktop Shell (macOS GTK 4)",
        FyreGtkTarget::Gnome => "GNOME Adaptive Split-View Desktop (Wayland)",
        FyreGtkTarget::Linux => "Linux Desktop GTK 4 Workspace",
    };
    let safe_accept = escape_xml(accept_header);
    let safe_theme = escape_xml(&profile.theme);
    let safe_accent = escape_xml(&profile.accent_color);
    let safe_locale = escape_xml(&profile.locale);
    let safe_os = escape_xml(&profile.os);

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
            profile.compositor.as_str(),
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

/// 06. `/forms` — Interactive Forms & Two-Way Controls
#[must_use]
pub fn route_forms() -> String {
    wrap_vml(
        "Forms & Controls",
        "",
        r##"        <Card class="hero-card" title="Interactive GTK 4 Form Controls" subtitle="All 8 ControlState schemas synced via InputEvent::EditControl">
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
              <Checkbox id="form-checkbox" label="Accept VML 2.0 strict XML parsing" checked="true" />
              <HStack spacing="12">
                <Slider id="form-slider" value="65" min="0" max="100" step="5" />
                <Stepper id="form-stepper" value="4" min="0" max="20" step="1" />
              </HStack>
              <HStack spacing="12">
                <Picker id="form-picker" selection="Adwaita Dark" options="Adwaita Dark,Adwaita Light,High Contrast" />
                <ColorPicker id="form-color" value="#3584e4" title="Accent Color" />
              </HStack>
              <TextEditor id="form-notes" value="Multi-line GtkTextView synced bidirectionally." />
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
              <Tab id="list-tab" title="ListBox">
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
        r#"        <Card class="hero-card" title="GTK 4 Cairo Shapes &amp; DrawingArea" subtitle="Context-specific Shape modifiers (fill, stroke) enforced via VSS §11">
          <HStack spacing="16">
            <Rectangle width="96" height="72" style="fill(#3584e4); stroke(#99c1f1, 2)" />
            <RoundedRectangle width="96" height="72" cornerRadius="16" style="fill(#2ec27e)" />
            <Circle width="72" height="72" style="fill(#e5a50a)" />
            <Capsule width="120" height="48" style="fill(#9141ac)" />
            <Canvas width="96" height="72" style="fill(#e01b24)" />
          </HStack>
        </Card>"#,
    )
}

/// 11. `/animations` — Motion, Transitions & Reduced Motion
#[must_use]
pub fn route_animations(reduced_motion: bool) -> String {
    let status = if reduced_motion {
        "Reduced Motion ACTIVE — CSS transitions & animations minimized."
    } else {
        "Full Motion ENABLED — Smooth GTK CSS transitions active."
    };
    wrap_vml(
        "Motion & Animations",
        "",
        &format!(
            r#"        <Card class="hero-card" title="Declarative Motion &amp; Reduced-Motion Sync" subtitle="{status}">
          <VStack spacing="12">
            <HStack spacing="10">
              <Spinner spinning="true" />
              <Text style="transition('all 200ms ease-out')">Animated surface synced with ClientProfile.reduced_motion.</Text>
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
    wrap_vml(
        "Benchmark & Diff Stress",
        "",
        &format!(
            r#"        <Card class="hero-card" title="200-Op Incremental Diff Benchmark" subtitle="Last burst duration: {last_us} µs">
          <VStack spacing="8">
            <Button id="btn-run-burst" label="Run 200-Op Diff Burst" variant="suggested" />
            <PreferencesGroup title="Live Mutation Targets">
{rows}            </PreferencesGroup>
          </VStack>
        </Card>"#
        ),
    )
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
