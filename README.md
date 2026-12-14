<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-light.svg" />
    <img alt="fyre" src="https://raw.githubusercontent.com/fyre-project/fyre-brand/main/svg/fyre-lockup-dark.svg" height="64" />
  </picture>
</p>

# Fyre GPUI

A native **GPUI (`gpui 0.2.2`)** runtime for **VML 2.1.0 (`text/gpui+vml`)** and **View Style Sheets 1.1.0 (`text/gpui+vss` & `text/vss`)** conforming to **`client-spec v1.2.0`** in pure Rust — delivering GPU-accelerated, composable native desktop UIs powered by Metal (macOS), Vulkan (Linux), and DirectX 12 (Windows) with strict unidirectional data flow.

Fyre GPUI translates live server-driven VML trees, atomic `RenderCommit` diffs, and VSS 1.1.0 stylesheets directly into real composable GPUI elements (`gpui::div`, `gpui::svg`, `gpui::img`, `gpui::canvas`, `gpui::uniform_list`, `FocusHandle`, `ScrollHandle`) backed by the shared **`fyre-bridge` (`v0.3.0`)** crate and Zig **`crane-mock` (`v0.3.0`)** engine.

## Media Types & Dialect

| Concept | Value |
| --- | --- |
| **Dialect** | `gpui` |
| **VML Media Type** | `text/gpui+vml` (legacy alias `text/vml+gpui`) |
| **VSS Media Type** | `text/gpui+vss` (legacy alias `text/vss+gpui`, generic `text/vss`) |
| **Doctype** | `<!doctype gpui+vml>` (or `<!doctype vml>`) |
| **Conformance Class** | GPU-Accelerated Composable Desktop GUI (`target=macos\|linux\|windows`, `gpu=metal\|vulkan\|dx12`) |
| **Accept Header** | `Accept: text/gpui+vml; target=macos; gpu=metal; scale=2; refresh-rate=120; width=1280; height=800; color-scheme=dark; contrast=standard; reduced-motion=false; input=pointer; locale=en-US; dir=ltr; os=15.0` |

## 4-Layer Architecture

| Layer | Crate(s) | Purpose |
| --- | --- | --- |
| **Layer 1** | Shared `fyre-bridge` (`v0.3.0`) | **0 external crate dependencies** (`std` + vendored `crane-mock v0.3.0` `libcrane_mock.a` FFI). Bounded iterative `FYRE_WIRE_V1` (`0x46595201`) codec (2,000-depth safe + OOM `DecodeBudget` + DAG/duplicate-ID rejection), all 13 `RenderOp`s, all 8 `ControlState`s, all 7 strictly unidirectional `InputEvent`s (`tags 0..=6`), all 7 Host Events (binary `FontFacePayload`, physical clockwise TRBL `CSSEnv`), `DialectManifest`, `DevToolsInfo`, thread-safe `GeometrySnapshot` (all 14 `crane_geometry_*`), origin-keyed 4-tier SHA-256 `FyreLifecycleTemplateStore`, `sanitize_url`, debug-only `devtools_guard`, `LocalVmlMockHost`, and `ProgrammaticMockHost`. |
| **Layer 2** | `crates/fyre-gpui` | Stack-safe iterative composable GPUI `AnyElement` / `Div` renderer for **57 exact PascalCase built-in GPUI elements**, true `O(visible_rows)` rich `<UniformList>` virtualization, boot-time immutable element/modifier/function `DialectManifest` + dynamic runtime capabilities, `FyreElementRegistry` (`register_view`, `register_throwing_view` with fault isolation, LIFO `register_modifier`, `register_function`), zero-dep GPUI `ModifierParser` with 512-entry LRU & VSS §11 context partitioning & one-way typed `attr(...)`, `SafeAttributes` + all **14 standard WAI-ARIA attributes** (`role` + 13 `aria-*`), `FyreFontRegistry` (immediate raw byte release after `cx.text_system().add_fonts`), `FyreImageLoader` (pre-decode `4,096×4,096` cap), cached frozen `NavigationCoordinator` snapshots, Layer-2 capabilities (`fyre.clipboard`, `fyre.filePicker`, `fyre.share`), and `#[cfg(debug_assertions)]` debug-only hardened `DevToolsServer` & overlays. |
| **Layer 3** | `crates/fyre-location`, `crates/fyre-motion`, `crates/fyre-notifications` | Strictly **opt-in privacy crates** (`fyre.geolocation`, `fyre.motion`, `fyre.notifications`) that are **never** linked by `fyre-gpui`, `fyre-showcase-kit`, `fyre-showcase-app`, or `fyre_starter`. Honest `{"error":"unavailable"}` defaults and strict finite-float / bounds validation. |
| **Layer 4** | `crates/fyre-showcase-kit`, `crates/fyre-showcase-app`, `examples/fyre_starter.rs` | Complete **16-route interactive desktop showcase** with native macOS titlebar & menu bar, official Fyre SVG brand mark sidebar, live 3-tab syntax-highlighted Source Inspector (`VML` / `gpui.vss` / `tokens.vss`) + Copy button, headless `--check` & `--bench` modes, and standalone `fyre_starter` example. |

## 16-Route Showcase Catalog

| # | Route | Title | Highlights |
| --- | --- | --- | --- |
| 01 | `/counter` | Counter & Overview | Incremental `RenderOp::SetText` diffs & 4-layer architecture overview |
| 02 | `/desktop-native` | Desktop Native (Accept) | Live RFC 9110 `Accept` negotiation across macOS Metal / Linux Vulkan / Windows DX12 & Dark/Light |
| 03 | `/vss` | View Style Sheets | `/styles/gpui.vss` + `@import /styles/tokens.vss` + inline `<style>`, `@layer`, `@media`, `@supports`, `&` nesting, `var()`, `attr()`, `reset;` |
| 04 | `/typography` | Typography & Fonts | Heading H1–H4, font weights, monospace, `<Label>`, `<Badge>`, `<FontFace>` |
| 05 | `/buttons` | Buttons & Actions | Variants, hover/focus, disabled suppression, PascalCase `<Link>` & `<NavigationLink>` |
| 06 | `/forms` | Forms & Controls | Strict unidirectional `TextField`, `SecureField`, `TextEditor`, `Checkbox`, `Toggle`, `Switch`, `Radio`, `Slider`, `Stepper`, `Picker` (`EditControl` + monotonic `edit_revision`) |
| 07 | `/indicators` | Indicators & Feedback | `ProgressView`, `Gauge`, `Spinner`, `Badge`, `Tooltip`, `ContentUnavailableView` & `aria-live="polite"` |
| 08 | `/layout` | Layout & Grids | `VStack`, `HStack`, `ZStack`, `Grid`, `Card`, `GroupBox`, `Section`, `Spacer`, `Divider`, `ScrollView` |
| 09 | `/collections` | Lists & Tables | True rich-row virtualized `gpui::uniform_list`, `List`, `Table` (16-col cap), `TabView`/`Tab`, `DisclosureGroup` |
| 10 | `/graphics` | Graphics & Canvas | `gpui::canvas`, `Rectangle`, `RoundedRectangle`, `Circle`, `Capsule` & VSS §11 `.fill`/`.stroke` |
| 11 | `/animations` | Motion & Animations | GPU state transitions & `prefers-reduced-motion` awareness |
| 12 | `/media` | Images & Symbols | Bundled `fyre-mark.svg` via `FyreAssetSource`, `Image` & `AsyncImage` phase slots |
| 13 | `/navigation` | Navigation & Dialogs | Push stack, 16-entry cached frozen snapshot LRU, distinct `sheet` vs `fullScreenCover` & FIFO dialogs |
| 14 | `/lifecycle` | Lifecycle & Offline | Origin-keyed 4-tier `<head>` templates (`overlay` / `replace`), `action="retry\|reload\|back"`, `<Text context="...">` |
| 15 | `/resiliency` | Resiliency & Lab | Fault isolation (`FYRE-VIEW-001` `<ExplodingDemo>`, `FYRE-TAG-001/002`, `FYRE-MOD-001..003`, `FYRE-ATTR-001`) + all 14 standard WAI-ARIA attrs |
| 16 | `/benchmark` | Benchmark Stress | Live 200-op incremental `RenderCommit` diff latency burst |

## Quick Start

### Prerequisites

- **Rust 1.91+** (Rust 2024 edition)
- macOS Apple Silicon / Intel (Metal), Linux (Vulkan), or Windows (DX12)

### Run, Test, Lint, TCK, and Benchmark

```bash
# Run full workspace test suite (all conformance categories + headless GPUI TestAppContext tests)
./scripts/run-showcase.sh test

# Run official fyre-tck conformance adapter
./scripts/run-tck-adapter.sh

# Strict Clippy lint gate (0 warnings)
./scripts/run-showcase.sh clippy

# Headless 16-route & starter verification
./scripts/run-showcase.sh check

# Launch the interactive native GPU-accelerated GPUI desktop showcase
./scripts/run-showcase.sh run --route /vss --inspector

# Full Release build, perf benchmarks, privacy isolation audit & DEBUG symbol strip audit
./scripts/benchmark.sh
```

## Specifications & Shared Engine

- **Fyre Client Specification (`client-spec` v1.2.0)**: https://github.com/fyre-project/client-spec
- **VML 2.1.0 Specification (`vml-spec`)**: https://github.com/fyre-project/vml-spec
- **VSS 1.1.0 Specification (`vss-spec`)**: https://github.com/fyre-project/vss-spec
- **Shared Rust Bridge (`fyre-bridge-rs` v0.3.0)**: https://github.com/fyre-project/fyre-bridge-rs
- **Shared Zig Mock Crane Engine (`crane-mock` v0.3.0)**: https://github.com/fyre-project/crane-mock (refresh vendored static libraries via `./scripts/sync-crane-mock.sh`)
- **Crane Production Engine (`crane`)**: https://github.com/fyre-project/crane

## License

Licensed under the **MIT License** — `Copyright (c) 2026 Brian Cardarella`. See [LICENSE](LICENSE) for details.
