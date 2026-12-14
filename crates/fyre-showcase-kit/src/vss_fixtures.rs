//! Authentic VSS 1.0 stylesheets for the GPUI showcase:
//! - `/styles/tokens.vss` (`text/vss`, dialect-agnostic shared design tokens)
//! - `/styles/gpui.vss` (`text/gpui+vss`, GPUI fluent modifiers + `@import` + `@layer` + `@media` + `@supports` + `&` nesting)

/// Shared dialect-agnostic design tokens (`text/vss`, `SPEC.md` §7.3).
pub const TOKENS_VSS: &str = r#"/* Fyre Shared Design Tokens (text/vss) */
:root {
    --surface-canvas: #0b1020;
    --surface-card: #131b2e;
    --surface-elevated: #1e293b;
    --border-subtle: #334155;
    --text-primary: #f8fafc;
    --text-muted: #94a3b8;
    --accent-brand: #ff5a1f;
    --accent-sky: #38bdf8;
    --accent-code: #38bdf8;
    --accent-emerald: #10b981;
    --accent-amber: #f59e0b;
    --radius-card: 12;
    --space-card: 16;
}

@media (prefers-color-scheme: light) {
    :root {
        --surface-canvas: #f8fafc;
        --surface-card: #ffffff;
        --surface-elevated: #f1f5f9;
        --border-subtle: #cbd5e1;
        --text-primary: #0f172a;
        --text-muted: #475569;
        --accent-brand: #ea580c;
        --accent-code: #0369a1;
    }
}
"#;

/// GPUI dialect stylesheet (`text/gpui+vss`) exercising `@import`, `@layer`, `@media`,
/// `@supports` (real signature probe), `&` nesting, `var()`, `attr()`, and `reset;`.
pub const GPUI_VSS: &str = r#"/* Fyre GPUI Dialect Stylesheet (text/gpui+vss) */
@layer tokens, base, components, utilities;
@import url("/styles/tokens.vss") layer(tokens);

@layer base {
    .page {
        .flex();
        .flex_col();
        .gap(16);
        .p(20);
        .w_full();
    }

    .muted {
        .text_color(var(--text-muted));
        .text_size(13);
    }
}

@layer components {
    .hero-card {
        .flex();
        .flex_col();
        .gap(10);
        .p(var(--space-card));
        .bg(var(--surface-card));
        .border_1();
        .border_color(var(--border-subtle));
        .rounded(var(--radius-card));
        .shadow_md();

        & .hero-title {
            .text_size(22);
            .font_weight(bold);
            .text_color(var(--text-primary));
        }

        & .hero-badge {
            .bg(var(--accent-brand));
            .text_color(#ffffff);
            .px(10);
            .py(3);
            .rounded_full();
        }
    }

    .metric-card {
        .flex();
        .flex_col();
        .gap(6);
        .p(14);
        .bg(var(--surface-elevated));
        .border_1();
        .border_color(var(--border-subtle));
        .rounded(10);
    }

    .vss-attr-demo {
        .p(12);
        .rounded(10);
        .border_2();
        .border_color(attr(data-accent, #38bdf8));
        .bg(var(--surface-elevated));
    }

    .vss-reset-demo {
        .bg(#ef4444);
        .p(24);
        reset;
        .p(12);
        .bg(var(--surface-elevated));
        .border_1();
        .border_color(var(--accent-emerald));
        .rounded(8);
    }
}

@supports (shadow_md()) {
    .supports-probe-box {
        .shadow_md();
        .border_2();
        .border_color(var(--accent-emerald));
        .p(12);
        .rounded(10);
    }
}

@supports (nonExistentFutureModifier(42)) {
    .supports-probe-box {
        .bg(#ef4444);
    }
}

@media (prefers-color-scheme: dark) {
    .media-scheme-card {
        .border_color(var(--accent-sky));
    }
}

@media (prefers-color-scheme: light) {
    .media-scheme-card {
        .border_color(var(--accent-brand));
    }
}
"#;
