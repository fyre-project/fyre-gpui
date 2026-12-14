//! Canonical VML 2.1.0 (`<!doctype gpui+vml>`) fixtures for all 16 Fyre GPUI showcase routes
//! plus navigation detail / modal sub-routes (`SPEC.md` §12.2).

use fyre_bridge::FyreClientProfile;

/// Mutable interactive state reflected in live showcase routes.
#[derive(Debug, Clone)]
pub struct ShowcaseState {
    pub counter: i64,
    pub last_action: String,
    pub name_input: String,
    pub password_input: String,
    pub notes_input: String,
    pub toggle_metal_sync: bool,
    pub checkbox_notifications: bool,
    pub switch_gpu_vsync: bool,
    pub radio_quality: String,
    pub slider_blur: f64,
    pub stepper_columns: i64,
    pub picker_backend: String,
    pub progress_value: f64,
    pub active_tab: usize,
    pub disclosure_expanded: bool,
    pub animation_expanded: bool,
    pub bench_last_us: f64,
    pub bench_ops_applied: usize,
    pub dialog_status: String,
    pub lifecycle_status: String,
}

impl Default for ShowcaseState {
    fn default() -> Self {
        Self {
            counter: 0,
            last_action: "Ready — click any control to dispatch a native GPUI event".to_owned(),
            name_input: "Ada Lovelace".to_owned(),
            password_input: "••••••••".to_owned(),
            notes_input: "GPU-accelerated composable GPUI VML tree.".to_owned(),
            toggle_metal_sync: true,
            checkbox_notifications: true,
            switch_gpu_vsync: true,
            radio_quality: "ultra".to_owned(),
            slider_blur: 0.65,
            stepper_columns: 3,
            picker_backend: "Metal".to_owned(),
            progress_value: 0.72,
            active_tab: 0,
            disclosure_expanded: true,
            animation_expanded: false,
            bench_last_us: 0.0,
            bench_ops_applied: 0,
            dialog_status: "No dialog answered yet.".to_owned(),
            lifecycle_status: "Online · Tier 1 <head> templates registered".to_owned(),
        }
    }
}

fn esc_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn doc(title: &str, extra_head: &str, body: &str) -> String {
    let title_esc = esc_xml(title);
    format!(
        r#"<!doctype gpui+vml>
<html>
  <head>
    <title>{title_esc}</title>
    <link rel="stylesheet" href="/styles/gpui.vss" type="text/gpui+vss" />
{extra_head}
  </head>
  <body>
    <ScrollView class="page">
{body}
    </ScrollView>
  </body>
</html>
"#
    )
}

/// Route 1: `/counter` — Incremental `RenderOp` counter + architecture overview.
#[must_use]
pub fn route_counter(state: &ShowcaseState) -> String {
    let count = state.counter;
    let action = esc_xml(&state.last_action);
    doc(
        "Counter & Overview",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <HStack style=".items_center() .justify_between()">
          <Heading level="1" class="hero-title">Fyre GPUI Native Client</Heading>
          <Badge class="hero-badge">text/gpui+vml · Metal</Badge>
        </HStack>
        <Text class="muted">Zero-DOM GPU-accelerated composable GPUI trees driven end-to-end by Crane / crane-mock v0.3.0 and VSS 1.1.0.</Text>
      </VStack>

      <Card style=".p(20) .gap(14)">
        <Heading level="2">Interactive Counter (Incremental RenderOp Diffs)</Heading>
        <HStack style=".items_center() .gap(16)">
          <Text id="counter-value" style=".text_size(36) .font_weight(bold) .text_color(var(--accent-brand))">{count}</Text>
          <Text id="counter-caption" class="muted">Updated via atomic SetText + SetAttribute commits without re-mounting the tree.</Text>
        </HStack>
        <HStack style=".gap(10)">
          <Button id="btn-dec" variant="secondary">- Decrement</Button>
          <Button id="btn-inc" variant="primary">+ Increment</Button>
          <Button id="btn-inc10" variant="secondary">+10 Burst</Button>
          <Button id="btn-reset" variant="destructive">Reset</Button>
        </HStack>
        <Text id="counter-status" class="muted">{action}</Text>
      </Card>

      <Grid columns="3" style=".gap(12)">
        <VStack class="metric-card">
          <Text class="muted">Layer 1 · fyre-bridge v0.3.0</Text>
          <Heading level="3">0 External Crates</Heading>
          <Text class="muted">FYRE_WIRE_V1 codec + libcrane_mock.a C ABI + GeometrySnapshot.</Text>
        </VStack>
        <VStack class="metric-card">
          <Text class="muted">Layer 2 · fyre-gpui</Text>
          <Heading level="3">57 GPUI Elements</Heading>
          <Text class="muted">Composable Div/Svg/Img/Canvas/UniformList + VSS 1.1.0 + Focus/Scroll.</Text>
        </VStack>
        <VStack class="metric-card">
          <Text class="muted">Layer 3 · Privacy Isolation</Text>
          <Heading level="3">Opt-In Only</Heading>
          <Text class="muted">Geolocation, Motion &amp; Notifications live in separate crates.</Text>
        </VStack>
      </Grid>"#
        ),
    )
}

/// Route 2: `/desktop-native` — Live RFC 9110 `Accept` content negotiation (Metal/Vulkan/DX12, HiDPI, dark/light).
#[must_use]
pub fn route_desktop_native(profile: &FyreClientProfile, accept_header: &str) -> String {
    let accept_escaped = esc_xml(accept_header);
    let gpu = esc_xml(profile.gpu.map_or("metal", |g| g.as_str()));
    let target = esc_xml(profile.target.as_str());
    let os = esc_xml(&profile.os);
    let scheme = profile.color_scheme.as_str();
    let contrast = profile.contrast.as_str();
    let locale = esc_xml(&profile.locale);
    let scale = format!("{:.2}x", profile.scale);
    let hz = format!("{} Hz", profile.refresh_rate.unwrap_or(60));
    let vp = format!("{} × {}", profile.width, profile.height);
    let rm = if profile.reduced_motion { "true" } else { "false" };

    doc(
        "Desktop Native (RFC 9110 Accept)",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <HStack style=".items_center() .justify_between()">
          <Heading level="1" class="hero-title">Desktop Native Content Negotiation</Heading>
          <Badge class="hero-badge">GPU: {gpu}</Badge>
        </HStack>
        <Text class="muted">Dynamic route generated live from the RFC 9110 Accept header negotiated with crane-mock.</Text>
      </VStack>

      <Card style=".p(16) .gap(10)">
        <Heading level="2">Live Negotiated Accept Header</Heading>
        <Div style=".p(12) .bg(var(--surface-elevated)) .rounded(8) .border_1() .border_color(var(--border-subtle))">
          <Text id="accept-header-value" style=".font_family(monospace) .text_size(12) .text_color(var(--accent-code))">{accept_escaped}</Text>
        </Div>
      </Card>

      <Grid columns="4" style=".gap(10)">
        <VStack class="metric-card">
          <Text class="muted">Target / OS</Text>
          <Heading level="3">{target} · {os}</Heading>
        </VStack>
        <VStack class="metric-card">
          <Text class="muted">GPU Backend</Text>
          <Heading level="3">{gpu}</Heading>
        </VStack>
        <VStack class="metric-card">
          <Text class="muted">Display Scale &amp; Refresh</Text>
          <Heading level="3">{scale} @ {hz}</Heading>
        </VStack>
        <VStack class="metric-card">
          <Text class="muted">Viewport &amp; Theme</Text>
          <Heading level="3">{vp} · {scheme}</Heading>
        </VStack>
      </Grid>

      <Card style=".p(16) .gap(10)">
        <Heading level="2">Switch Desktop Preset Live</Heading>
        <Text class="muted">Contrast: {contrast} · Reduced Motion: {rm} · Locale: {locale}</Text>
        <HStack style=".gap(10)">
          <Button id="preset-metal" variant="primary">macOS Metal (2x · 120Hz)</Button>
          <Button id="preset-vulkan" variant="secondary">Linux Vulkan (1.5x · 144Hz)</Button>
          <Button id="preset-dx12" variant="secondary">Windows DX12 (1.25x · 60Hz)</Button>
          <Button id="preset-toggle-theme" variant="secondary">Toggle Dark / Light</Button>
        </HStack>
      </Card>"#
        ),
    )
}

/// Route 3: `/vss` — Authentic VSS 1.0 cascade (`gpui.vss`, `@import tokens.vss`, inline `<style>`, `@layer`, `@supports`, `var()`, `attr()`, `reset;`).
#[must_use]
pub fn route_vss() -> String {
    let inline_style = r#"    <style type="text/gpui+vss">
      @layer utilities {
        .inline-accent-pill {
          .bg(#10b981);
          .text_color(#ffffff);
          .px(10);
          .py(4);
          .rounded_full();
        }
      }
    </style>"#;

    doc(
        "View Style Sheets (VSS 1.1.0)",
        inline_style,
        r##"      <VStack class="hero-card media-scheme-card">
        <HStack style=".items_center() .justify_between()">
          <Heading level="1" class="hero-title">View Style Sheets (VSS 1.1.0)</Heading>
          <Badge class="inline-accent-pill">@layer utilities</Badge>
        </HStack>
        <Text class="muted">Loaded from /styles/gpui.vss (text/gpui+vss) + @import /styles/tokens.vss (text/vss) + inline &lt;style&gt;.</Text>
      </VStack>

      <Grid columns="2" style=".gap(12)">
        <VStack class="supports-probe-box">
          <Heading level="3">@supports (shadow_md()) Signature Probe</Heading>
          <Text class="muted">Evaluated live via lock-free crane_supports_probe_fn: shadow_md() matches; unknown future modifiers are ignored.</Text>
        </VStack>

        <VStack class="vss-attr-demo" data-accent="#38bdf8">
          <Heading level="3">Dynamic attr(data-accent, #38bdf8)</Heading>
          <Text class="muted">Border color resolved directly from the VML element attribute with fallback token.</Text>
        </VStack>

        <VStack class="vss-reset-demo">
          <Heading level="3">VSS reset; Cascade Escape Hatch</Heading>
          <Text class="muted">Earlier red background and 24px padding cleared cleanly by reset; before emerald border styles apply.</Text>
        </VStack>

        <VStack class="metric-card">
          <Heading level="3">Nested &amp; Selectors &amp; Design Tokens</Heading>
          <Text class="muted">Shared var(--surface-card), var(--accent-brand), and @media (prefers-color-scheme) synchronize automatically.</Text>
        </VStack>
      </Grid>"##,
    )
}

/// Route 4: `/typography` — Heading hierarchy, font weights, alignment, truncation, and system monospace.
#[must_use]
pub fn route_typography() -> String {
    doc(
        "Typography & Fonts",
        "",
        r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Typography &amp; Web Fonts</Heading>
        <Text class="muted">GPU-rasterized text runs via GPUI TextSystem with Heading H1–H4, Label, font weights, alignment, and native monospace mapping.</Text>
      </VStack>

      <Card style=".p(16) .gap(10)">
        <Heading level="1">Heading Level 1 — 28px Bold</Heading>
        <Heading level="2">Heading Level 2 — 22px Semibold</Heading>
        <Heading level="3">Heading Level 3 — 18px Semibold</Heading>
        <Heading level="4">Heading Level 4 — 15px Medium</Heading>
        <Divider />
        <Text style=".font_weight(light)">Light (300) · Crisp Metal subpixel antialiasing</Text>
        <Text style=".font_weight(normal)">Regular (400) · Primary body copy</Text>
        <Text style=".font_weight(medium)">Medium (500) · Emphasized interface labels</Text>
        <Text style=".font_weight(bold)">Bold (700) · Key numerical readouts</Text>
        <Text style=".italic() .underline()">Italic + Underlined typographic accents</Text>
        <Text style=".line_through() .text_color(var(--text-muted))">Strikethrough deprecated value</Text>
        <Text style=".font_family(monospace) .text_size(13) .text_color(var(--accent-code))">fn render_gpu(frame: &amp;mut Frame) -&gt; AnyElement</Text>
        <HStack style=".gap(12) .items_center()">
          <Label icon="⚡">Icon-prefixed Label</Label>
          <Label icon="🎨">Color-token Label</Label>
          <Badge>SFNT / TTF / OTF Registry</Badge>
        </HStack>
      </Card>"#,
    )
}

/// Route 5: `/buttons` — Button variants, links, hover/focus, and disabled state suppression.
#[must_use]
pub fn route_buttons(state: &ShowcaseState) -> String {
    let action = esc_xml(&state.last_action);
    doc(
        "Buttons & Actions",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Buttons, Links &amp; Action States</Heading>
        <Text class="muted">Real GPUI Stateful&lt;Div&gt; on_click, on_hover, cursor_pointer, FocusHandle, and disabled suppression.</Text>
      </VStack>

      <Card style=".p(16) .gap(12)">
        <Heading level="2">Interactive Variants</Heading>
        <HStack style=".gap(10) .items_center()">
          <Button id="btn-primary-demo" variant="primary">Primary Action</Button>
          <Button id="btn-secondary-demo" variant="secondary">Secondary</Button>
          <Button id="btn-ghost-demo" variant="ghost">Ghost</Button>
          <Button id="btn-destructive-demo" variant="destructive">Destructive</Button>
          <Button id="btn-disabled-demo" variant="primary" disabled="true">Disabled (Suppressed)</Button>
        </HStack>
        <Divider />
        <HStack style=".gap(14) .items_center()">
          <Link id="link-to-vss" href="/vss">PascalCase &lt;Link&gt; to /vss</Link>
          <NavigationLink id="navlink-to-nav" destination="/navigation">NavigationLink → /navigation</NavigationLink>
        </HStack>
        <Text id="button-last-action" class="muted">{action}</Text>
      </Card>"#
        ),
    )
}

/// Route 6: `/forms` — Unidirectional TextField, SecureField, TextEditor, Checkbox, Toggle, Switch, Radio, Slider, Stepper, Picker.
#[must_use]
pub fn route_forms(state: &ShowcaseState) -> String {
    let name = esc_xml(&state.name_input);
    let pwd = esc_xml(&state.password_input);
    let notes = esc_xml(&state.notes_input);
    let blur_pct = (state.slider_blur * 100.0).round() as i64;
    let picker = esc_xml(&state.picker_backend);
    let radio = esc_xml(&state.radio_quality);
    doc(
        "Forms & Controls",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Forms &amp; Unidirectional Native Controls</Heading>
        <Text class="muted">Dispatches strict unidirectional EditControl (with monotonic edit_revision) &amp; CustomEvent messages upward to crane-mock.</Text>
      </VStack>

      <Form style=".gap(14) .p(16) .bg(var(--surface-card)) .rounded(12) .border_1() .border_color(var(--border-subtle))">
        <Grid columns="2" style=".gap(12)">
          <VStack style=".gap(6)">
            <Label>Display Name (TextField)</Label>
            <TextField id="form-name" value="{name}" placeholder="Enter your name" aria-label="Display Name" />
          </VStack>
          <VStack style=".gap(6)">
            <Label>API Token (SecureField)</Label>
            <SecureField id="form-secret" value="{pwd}" placeholder="Secret token" aria-label="API Token" />
          </VStack>
        </Grid>

        <VStack style=".gap(6)">
          <Label>Notes (TextEditor)</Label>
          <TextEditor id="form-notes" value="{notes}" placeholder="Write multi-line notes" />
        </VStack>

        <Divider />

        <HStack style=".gap(16) .items_center()">
          <Checkbox id="form-checkbox" checked="{cb}">Enable GPU Diagnostics</Checkbox>
          <Toggle id="form-toggle" checked="{tg}">Metal Frame Pacing</Toggle>
          <Switch id="form-switch" checked="{sw}">VSync Lock</Switch>
        </HStack>

        <HStack style=".gap(16) .items_center()">
          <Radio id="form-radio-high" name="quality" value="high" checked="{rh}">Quality: High</Radio>
          <Radio id="form-radio-ultra" name="quality" value="ultra" checked="{ru}">Quality: Ultra</Radio>
          <Text id="form-radio-status" class="muted">Active quality: {radio}</Text>
        </HStack>

        <Grid columns="3" style=".gap(12)">
          <VStack style=".gap(6)">
            <Label id="form-blur-label">Surface Blur ({blur_pct}%)</Label>
            <Slider id="form-slider" value="{slider:.2}" min="0" max="1" step="0.05" />
          </VStack>
          <VStack style=".gap(6)">
            <Label>Grid Columns (Stepper)</Label>
            <Stepper id="form-stepper" value="{step}" min="1" max="8" step="1" />
          </VStack>
          <VStack style=".gap(6)">
            <Label>Preferred GPU (Picker)</Label>
            <Picker id="form-picker" value="{picker}" options="Metal,Vulkan,DX12" />
          </VStack>
        </Grid>
      </Form>"#,
            cb = state.checkbox_notifications,
            tg = state.toggle_metal_sync,
            sw = state.switch_gpu_vsync,
            rh = state.radio_quality == "high",
            ru = state.radio_quality == "ultra",
            slider = state.slider_blur,
            step = state.stepper_columns,
        ),
    )
}

/// Route 7: `/indicators` — ProgressView, Gauge, Spinner, Badge, Tooltip, ContentUnavailableView & ARIA live.
#[must_use]
pub fn route_indicators(state: &ShowcaseState) -> String {
    let pct = (state.progress_value * 100.0).round() as i64;
    doc(
        "Indicators & Feedback",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Indicators, Status &amp; ARIA Live Feedback</Heading>
        <Text class="muted">Determinate progress bars, gauges, spinners, badges, tooltips, and empty states.</Text>
      </VStack>

      <Card style=".p(16) .gap(12)">
        <HStack style=".items_center() .justify_between()">
          <Heading id="indicator-heading" level="2">Shader Pipeline Warmup ({pct}%)</Heading>
          <HStack style=".gap(8)">
            <Button id="btn-progress-step" variant="primary">+10% Progress</Button>
            <Button id="btn-progress-reset" variant="secondary">Reset</Button>
          </HStack>
        </HStack>
        <ProgressView id="indicator-progress" value="{val:.2}" max="1.0" aria-valuenow="{pct}" aria-valuemin="0" aria-valuemax="100" />
        <HStack style=".gap(16) .items_center()">
          <Gauge id="indicator-gauge" value="{val:.2}" min="0" max="1" label="GPU Utilization" />
          <Spinner label="Syncing Wire Commit" />
          <Badge variant="success">Healthy</Badge>
          <Tooltip content="Announced politely to assistive technologies">
            <Text id="indicator-live-status" role="status" aria-live="polite" class="muted">Live status: {pct}% compiled (hover for tooltip)</Text>
          </Tooltip>
        </HStack>
      </Card>

      <ContentUnavailableView title="No Pending Alerts" description="All 16 showcase views report healthy GPU frame timing." />"#,
            val = state.progress_value,
        ),
    )
}

/// Route 8: `/layout` — VStack, HStack, ZStack, Flex, Grid, Card, GroupBox, Section, Spacer, Divider, ScrollView.
#[must_use]
pub fn route_layout() -> String {
    doc(
        "Layout & Grids",
        "",
        r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Composable GPUI Layout Primitives</Heading>
        <Text class="muted">Flexbox VStack/HStack, layered ZStack, multi-column Grid, Card, GroupBox, Section, Spacer, and Divider.</Text>
      </VStack>

      <GroupBox title="HStack with Spacer">
        <HStack style=".items_center() .w_full() .p(8)">
          <Badge>Leading</Badge>
          <Spacer />
          <Text class="muted">Centered gap pushed cleanly by &lt;Spacer /&gt;</Text>
          <Spacer />
          <Badge>Trailing</Badge>
        </HStack>
      </GroupBox>

      <Section title="3-Column Responsive Grid">
        <Grid columns="3" style=".gap(10)">
          <Card style=".p(12)"><Heading level="4">Cell A</Heading><Text class="muted">Flex 1 column</Text></Card>
          <Card style=".p(12)"><Heading level="4">Cell B</Heading><Text class="muted">Border + radius</Text></Card>
          <Card style=".p(12)"><Heading level="4">Cell C</Heading><Text class="muted">Shadow preset</Text></Card>
        </Grid>
      </Section>

      <Section title="ZStack Layered Overlay">
        <ZStack style=".h(104) .w_full() .rounded(10) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle))">
          <Div style=".w_full() .h_full() .p(16) .justify_center()">
            <Text class="muted">Base ZStack layer — cleanly separated from the floating top-right badge</Text>
          </Div>
          <Div style=".absolute() .top(10) .right(12)">
            <Badge variant="accent">Top ZStack badge</Badge>
          </Div>
        </ZStack>
      </Section>"#,
    )
}

/// Route 9: `/collections` — UniformList, List, Table (`TableColumn` + `TableRow`), TabView/Tab, DisclosureGroup.
#[must_use]
pub fn route_collections(state: &ShowcaseState) -> String {
    let tab = state.active_tab;
    let expanded = state.disclosure_expanded;
    doc(
        "Lists, Tables & Collections",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Collections, Virtualized UniformList &amp; Tables</Heading>
        <Text class="muted">Uses GPUI uniform_list() for O(visible) scrolling plus structured Table, TabView, and DisclosureGroup.</Text>
      </VStack>

      <TabView id="collections-tabs" selected="{tab}">
        <Tab value="0" title="Table &amp; Disclosure">
          <VStack style=".gap(12) .p(12)">
            <Table>
              <TableColumn title="Element" />
              <TableColumn title="GPUI Primitive" />
              <TableColumn title="Status" />
              <TableRow><Text>UniformList</Text><Text>gpui::uniform_list</Text><Badge>Virtualized</Badge></TableRow>
              <TableRow><Text>Canvas</Text><Text>gpui::canvas</Text><Badge>Prepaint Bounds</Badge></TableRow>
              <TableRow><Text>Svg</Text><Text>gpui::img (resvg)</Text><Badge>Polychrome Assets</Badge></TableRow>
            </Table>

            <DisclosureGroup id="collections-disclosure" title="Architecture Notes (Click to toggle)" expanded="{expanded}">
              <Text class="muted">All Table columns enforce the 16-column guardrail (FYRE-VIEW-002) and preserve deterministic layout.</Text>
            </DisclosureGroup>
          </VStack>
        </Tab>
        <Tab value="1" title="UniformList (24 rich rows)">
          <UniformList style=".h(240) .p(8)">
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 01 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 02 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 03 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 04 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 05 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 06 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 07 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 08 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 09 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 10 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 11 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 12 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 13 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 14 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 15 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 16 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 17 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 18 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 19 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 20 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 21 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 22 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 23 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
            <HStack style=".items_center() .justify_between() .px(10) .py(6) .bg(var(--surface-elevated)) .border_1() .border_color(var(--border-subtle)) .rounded(6)"><Text>Virtualized Row 24 · Composable GPUI subtree</Text><Badge>Metal</Badge></HStack>
          </UniformList>
        </Tab>
      </TabView>"#
        ),
    )
}

/// Route 10: `/graphics` — Canvas, Shapes (Rectangle, RoundedRectangle, Circle, Capsule), Svg & VSS §11 fill/stroke.
#[must_use]
pub fn route_graphics() -> String {
    doc(
        "Graphics, Shapes & Canvas",
        "",
        r##"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">GPU Graphics, Shapes &amp; Canvas</Heading>
        <Text class="muted">Vector primitives painted via gpui::canvas and shape-context modifiers (.fill / .stroke) partitioned by VSS §11.</Text>
      </VStack>

      <Card style=".p(16) .gap(14)">
        <Heading level="2">Vector Shape Primitives</Heading>
        <HStack style=".gap(16) .items_center()">
          <Rectangle style=".fill(#ff5a1f) .stroke(#f8fafc) .stroke_width(2) .w(72) .h(48)" />
          <RoundedRectangle style=".fill(#38bdf8) .stroke(#0ea5e9) .stroke_width(2) .w(72) .h(48) .rounded(12)" />
          <Circle style=".fill(#10b981) .stroke(#34d399) .stroke_width(3) .w(56) .h(56)" />
          <Capsule style=".fill(#f59e0b) .stroke(#fbbf24) .stroke_width(2) .w(96) .h(40)" />
        </HStack>
      </Card>

      <Card style=".p(16) .gap(12)">
        <Heading level="2">Direct GPUI Canvas Surface</Heading>
        <HStack style=".gap(14) .items_center()">
          <Canvas width="360" height="140" kind="bars" stroke="#ff5a1f" strokeWidth="2.5" data="0.38,0.74,0.56,0.92,0.68,0.85" />
          <Canvas width="220" height="140" kind="shapes" stroke="#ff5a1f" strokeWidth="3" />
        </HStack>
      </Card>"##,
    )
}

/// Route 11: `/animations` — Motion & Animations honoring `prefers-reduced-motion` (`SPEC.md` §10.2).
#[must_use]
pub fn route_animations(state: &ShowcaseState, reduced_motion: bool) -> String {
    let expanded = state.animation_expanded;
    let rm_label = if reduced_motion {
        "Reduced Motion ACTIVE (instant snap, 0ms transition)"
    } else {
        "Full Motion enabled (smooth GPUI transitions)"
    };
    let box_style = if expanded {
        ".w(360) .h(76) .bg(#ff5a1f) .rounded(16) .p(14) .shadow_lg()"
    } else {
        ".w(200) .h(52) .bg(#38bdf8) .rounded(8) .p(10) .shadow_sm()"
    };
    doc(
        "Motion & Animations",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Motion &amp; Reduced-Motion Accessibility</Heading>
        <Text id="anim-rm-label" class="muted">{rm_label}</Text>
      </VStack>

      <Card style=".p(16) .gap(14)">
        <HStack style=".gap(10) .items_center()">
          <Button id="btn-anim-toggle" variant="primary">Toggle Animated Card Size</Button>
          <Button id="btn-toggle-reduced-motion" variant="secondary">Toggle prefers-reduced-motion</Button>
          <Spinner label="Active GPU Motion" />
        </HStack>
        <Div id="anim-target" data-animate="true" style="{box_style}">
          <Text id="anim-target-label" style=".text_color(#ffffff) .font_weight(bold)">{state_txt}</Text>
        </Div>
      </Card>"#,
            state_txt = if expanded { "Expanded GPU Surface (360×76)" } else { "Compact Surface (200×52)" },
        ),
    )
}

/// Route 12: `/media` — Bundled Fyre SVG mark, `Image`, and `AsyncImage` phase slots (`empty`/`success`/`failure`).
#[must_use]
pub fn route_media() -> String {
    doc(
        "Images, SVG & Media",
        "",
        r##"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Images, SVG Assets &amp; AsyncImage Phases</Heading>
        <Text class="muted">Bundled fyre-mark.svg loaded via FyreAssetSource plus bounded AsyncImage cache &amp; 4,096px downsampling.</Text>
      </VStack>

      <Grid columns="3" style=".gap(12)">
        <Card style=".p(16) .gap(10) .items_center()">
          <Heading level="3">Polychrome Fyre Brand SVG</Heading>
          <Svg src="fyre-mark.svg" width="56" height="56" />
          <Text class="muted">Full-color Faceted Glass Planes via gpui::img()</Text>
        </Card>

        <Card style=".p(16) .gap(10) .items_center()">
          <Heading level="3">Bundled Raster Image</Heading>
          <Image src="fyre-preview.png" width="128" height="80" alt="Fyre GPU gradient" style=".object_fit(cover)" />
          <Text class="muted">GPU texture via FyreAssetSource + .object_fit(cover)</Text>
        </Card>

        <Card style=".p(16) .gap(10)">
          <Heading level="3">AsyncImage Phases</Heading>
          <AsyncImage src="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAGCAYAAAD+Bd/7AAAAxElEQVR42g3KLYsCQQCA4a2GKwZBDBc0aBAxuDAqiqiwYQ2Ke2EQPxBUUETDIeyI4S4IIqYLClMsgv3Clen3K+avvO6THyfZGCH6XeS8iQpd9CWLuaewv2/w7+AkKwuEL5FDH7Wpo7+KmJ8M9pGAv1gUSltEe4r8CFAzD70rY4557PUdnvEoFEJEbYXsDFGDLnrZxCgXe8rCLRWF3DfC/US25qieRI99zLqO3RfhlIlC+owoHJDVDcqbooMAM/Gw6zKEeV7FEGrI7EQzWAAAAABJRU5ErkJggg==" alt="Inline decoded PNG">
            <template name="phase.empty"><Spinner label="Loading…" /></template>
            <template name="phase.success"><Badge variant="success">Loaded · Real Pixels Decoded</Badge></template>
            <template name="phase.failure"><Text>Fallback slot</Text></template>
          </AsyncImage>
          <AsyncImage src="" phase="failure" alt="Missing asset">
            <template name="phase.empty"><Spinner label="Pending" /></template>
            <template name="phase.failure"><Badge>phase.failure slot active</Badge></template>
          </AsyncImage>
        </Card>
      </Grid>"##,
    )
}

/// Route 13: `/navigation` — Push stack, `sheet` vs `fullScreenCover`, and FIFO `alert`/`confirm`/`prompt` dialogs.
#[must_use]
pub fn route_navigation(state: &ShowcaseState) -> String {
    let dlg_status = esc_xml(&state.dialog_status);
    doc(
        "Navigation, Modals & Dialogs",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Navigation Stack, Modals &amp; FIFO Dialogs</Heading>
        <Text class="muted">Multi-level push history, distinct sheet vs fullScreenCover presentations, and queued dialogs.</Text>
      </VStack>

      <Card style=".p(16) .gap(12)">
        <Heading level="2">Navigation Stack &amp; Modal Presentations</Heading>
        <HStack style=".gap(10)">
          <Button id="nav-push-detail1" variant="primary">Push Detail 1</Button>
          <Button id="nav-open-sheet" variant="secondary">Present Sheet</Button>
          <Button id="nav-open-cover" variant="secondary">Present FullScreenCover</Button>
        </HStack>
      </Card>

      <Card style=".p(16) .gap(12)">
        <Heading level="2">FIFO Native Dialog Queue (alert / confirm / prompt)</Heading>
        <HStack style=".gap(10)">
          <Button id="dlg-alert" variant="secondary">Queue Alert</Button>
          <Button id="dlg-confirm" variant="secondary">Queue Confirm</Button>
          <Button id="dlg-prompt" variant="primary">Queue Prompt</Button>
        </HStack>
        <Text id="dlg-status" class="muted">{dlg_status}</Text>
      </Card>"#
        ),
    )
}

#[must_use]
pub fn route_navigation_detail(level: u8) -> String {
    let next_btn = if level == 1 {
        r#"<Button id="nav-push-detail2" variant="primary">Push Detail 2</Button>"#
    } else {
        r#"<Button id="nav-pop-root" variant="primary">Pop to Root (/navigation)</Button>"#
    };
    doc(
        &format!("Navigation Detail {level}"),
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Navigation Detail Level {level}</Heading>
        <Text class="muted">Frozen snapshot of the previous route is preserved in the 16-entry LRU cache.</Text>
      </VStack>
      <HStack style=".gap(10)">
        <Button id="nav-go-back" variant="secondary">← Back</Button>
        {next_btn}
      </HStack>"#
        ),
    )
}

/// Route 14: `/lifecycle` — 4-tier `<head>` lifecycle templates (`launch`/`connecting`/`disconnected`/`error`), `overlay`/`replace`, `action="retry|reload|back"`, `<Text context="...">`.
#[must_use]
pub fn route_lifecycle(state: &ShowcaseState) -> String {
    let status = esc_xml(&state.lifecycle_status);
    let head_templates = r#"    <template name="disconnected" presentation="overlay">
      <Card style=".p(20) .gap(10) .w(420)">
        <Heading level="2">Connection Interrupted</Heading>
        <Text context="errorMessage">Lost connection to the origin server.</Text>
        <HStack style=".gap(8)">
          <Button action="retry" variant="primary">Retry Connection</Button>
          <Button action="back" variant="secondary">Dismiss Overlay</Button>
        </HStack>
      </Card>
    </template>
    <template name="error" presentation="replace">
      <Card style=".p(20) .gap(10) .w(440)">
        <Heading level="2">Upstream Error</Heading>
        <Text context="statusCode">503</Text>
        <Text context="errorMessage">Service temporarily unavailable.</Text>
        <Text context="failedURL">/lifecycle</Text>
        <HStack style=".gap(8)">
          <Button action="retry" variant="primary">Retry</Button>
          <Button action="reload" variant="secondary">Reload</Button>
          <Button action="back" variant="ghost">Back</Button>
        </HStack>
      </Card>
    </template>"#;

    doc(
        "Lifecycle & Offline Resilience",
        head_templates,
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">4-Tier Lifecycle Templates &amp; Offline Resilience</Heading>
        <Text class="muted">Tier 1 &lt;head&gt; templates · Tier 2 SHA-256 disk cache · Tier 3 App bundle · Tier 4 Built-in fallback.</Text>
      </VStack>

      <Card style=".p(16) .gap(12)">
        <Heading level="2">Simulate Connection Lifecycle States</Heading>
        <HStack style=".gap(10)">
          <Button id="lc-disconnect" variant="secondary">Simulate Disconnected (Overlay)</Button>
          <Button id="lc-error-503" variant="destructive">Simulate 503 Error (Replace)</Button>
          <Button id="lc-online" variant="primary">Restore Connected</Button>
        </HStack>
        <Text id="lc-status" class="muted">{status}</Text>
      </Card>"#
        ),
    )
}

/// Route 15: `/resiliency` — Intentional diagnostic lab (`FYRE-TAG-001/002/003`, `FYRE-MOD-001..004`, `FYRE-ATTR-001`, `FYRE-VIEW-001`, 14 WAI-ARIA attrs).
#[must_use]
pub fn route_resiliency() -> String {
    doc(
        "Resiliency & Diagnostics Lab",
        "",
        r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Resiliency, Fault Isolation &amp; WAI-ARIA Lab</Heading>
        <Text class="muted">Intentionally triggers FYRE-* guardrails while keeping the entire GPUI frame healthy and crash-free.</Text>
      </VStack>

      <Card style=".p(16) .gap(10)" role="region" aria-label="Fault Isolation Zone" aria-description="Interactive guardrail test zone" aria-labelledby="res-hdr" aria-describedby="res-desc" aria-hidden="false" aria-level="2" aria-disabled="false" aria-selected="true" aria-checked="true" aria-expanded="true" aria-live="polite" aria-valuenow="50" aria-valuemin="0" aria-valuemax="100" aria-valuetext="50 percent">
        <Heading id="res-hdr" level="2">Intentional Fault Isolation Checks</Heading>
        <Text id="res-desc" class="muted">All 14 standard WAI-ARIA attributes (role + 13 aria-*) are mapped into GPUI accessibility semantics on this Card.</Text>

        <ExplodingDemo />
        <UnknownFutureWidget><Text class="muted">Children of FYRE-TAG-001 unknown tag still render transparently!</Text></UnknownFutureWidget>
        <vstack><Text class="muted">Casing typo &lt;vstack&gt; triggers FYRE-TAG-002 hint ("Did you mean &lt;VStack&gt;?").</Text></vstack>
        <Div style=".nonExistentModifier(42) .p(abc) .fill(#ff0000) .bg(var(--missing-slot))">
          <Text class="muted">Invalid modifier (FYRE-MOD-001), bad arg (FYRE-MOD-002), shape-only .fill on Div (FYRE-MOD-003).</Text>
        </Div>
        <Div width="NaN" opacity="999">
          <Text class="muted">Sanitized NaN / out-of-range attributes via SafeAttributes (FYRE-ATTR-001).</Text>
        </Div>
      </Card>"#,
    )
}

/// Route 16: `/benchmark` — 200-op incremental `RenderOp` diff burst & live microsecond latency readout.
#[must_use]
pub fn route_benchmark(state: &ShowcaseState) -> String {
    let us = format!("{:.1} µs", state.bench_last_us);
    let ops = state.bench_ops_applied;
    doc(
        "Benchmark Stress Test",
        "",
        &format!(
            r#"      <VStack class="hero-card">
        <Heading level="1" class="hero-title">Incremental RenderOp Diff Benchmark</Heading>
        <Text class="muted">Applies a live 200-operation atomic RenderCommit burst through crane-mock &amp; FyreNodeStore.</Text>
      </VStack>

      <Card style=".p(16) .gap(12)">
        <HStack style=".items_center() .justify_between()">
          <VStack style=".gap(4)">
            <Text class="muted">Last 200-Op Commit Latency</Text>
            <Heading id="bench-latency" level="2">{us}</Heading>
            <Text id="bench-ops" class="muted">Total benchmark ops applied: {ops}</Text>
          </VStack>
          <Button id="btn-run-bench" variant="primary">Run 200-Op Diff Burst</Button>
        </HStack>
      </Card>

      <Grid columns="4" style=".gap(8)">
        <VStack class="metric-card"><Text id="bench-cell-0">Cell 00 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-1">Cell 01 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-2">Cell 02 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-3">Cell 03 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-4">Cell 04 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-5">Cell 05 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-6">Cell 06 · idle</Text></VStack>
        <VStack class="metric-card"><Text id="bench-cell-7">Cell 07 · idle</Text></VStack>
      </Grid>"#
        ),
    )
}
