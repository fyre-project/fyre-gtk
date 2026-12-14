//! Real VSS 1.0 stylesheets for the 16-route GTK 4 + Libadwaita showcase:
//! - `/styles/tokens.vss` (`text/vss` — dialect-agnostic shared design tokens)
//! - `/styles/gtk.vss` (`text/gtk+vss` — imports `tokens.vss` via `@import ... layer(tokens)`,
//!   demonstrating `@layer`, `@media`, `@supports`, `&` nesting, `var()`, `attr()`, and `reset;`).

/// Shared dialect-agnostic design tokens (`text/vss`).
pub const TOKENS_VSS: &str = r#"/* Fyre Shared Design Tokens (text/vss) */
:root {
  --fyre-accent: #3584e4;
  --fyre-accent-hover: #62a0ea;
  --fyre-surface: #1e2430;
  --fyre-surface-elevated: #283040;
  --fyre-border: #3d485c;
  --fyre-text-primary: #f6f8fa;
  --fyre-text-muted: #9aa7bd;
  --fyre-success: #2ec27e;
  --fyre-warning: #e5a50a;
  --fyre-danger: #e01b24;
  --fyre-radius-md: 12px;
  --fyre-radius-sm: 8px;
  --fyre-pad-md: 16px;
}

@media (prefers-color-scheme: light) {
  :root {
    --fyre-accent: #1c71d8;
    --fyre-surface: #ffffff;
    --fyre-surface-elevated: #f2f4f8;
    --fyre-border: #d0d7de;
    --fyre-text-primary: #1f2328;
    --fyre-text-muted: #59636e;
  }
}
"#;

/// Canonical GTK 4 + Libadwaita dialect stylesheet (`text/gtk+vss`).
pub const GTK_VSS: &str = r#"/* Fyre GTK 4 + Libadwaita Dialect Stylesheet (text/gtk+vss) */
@layer tokens, base, components, utilities;
@import url("/styles/tokens.vss") layer(tokens);

@layer base {
  :root {
    padding(16);
    color(var(--fyre-text-primary));
  }

  Heading {
    font_weight(700);
    margin(0, 0, 6, 0);
  }
}

@layer components {
  .hero-card {
    background(var(--fyre-surface-elevated));
    color(var(--fyre-text-primary));
    border_radius(var(--fyre-radius-md));
    border(1, var(--fyre-border));
    padding(var(--fyre-pad-md));

    & .hero-accent {
      color(var(--fyre-accent));
      font_weight(700);
    }
  }

  .metric-card {
    background(var(--fyre-surface));
    color(var(--fyre-text-primary));
    border_radius(var(--fyre-radius-sm));
    border(1, var(--fyre-border));
    padding(12);
  }

  .vss-demo-chip {
    background(var(--fyre-accent));
    color(#ffffff);
    border_radius(8);
    padding(6, 12);
  }

  .vss-reset-box {
    background(#ff0000);
    reset;
    background(var(--fyre-surface-elevated));
    color(var(--fyre-text-primary));
    border_radius(10);
    padding(10);
  }

  .attr-accent {
    border(2, attr(data-accent, #3584e4));
    border_radius(10);
    padding(10);
  }
}

@supports (shadow(0, 4, 12, rgba(0, 0, 0, 0.25))) {
  @layer utilities {
    .elevated {
      shadow(0, 4, 12, rgba(0, 0, 0, 0.25));
    }
  }
}

@media (prefers-contrast: more) {
  @layer utilities {
    .hero-card {
      border(2, var(--fyre-accent));
    }
  }
}
"#;
