//! 3-tab syntax-highlighted Source Inspector (`VML`, `gtk.vss`, `tokens.vss`) (`SPEC.md` §12.2).

use std::fmt::Write as _;

/// Active tab inside the 3-tab Source Inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Vml,
    GtkVss,
    TokensVss,
}

impl InspectorTab {
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Vml => "VML",
            Self::GtkVss => "gtk.vss",
            Self::TokensVss => "tokens.vss",
        }
    }
}

/// Escapes text for GTK Pango markup (`<`, `>`, `&`).
#[must_use]
pub fn escape_pango(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
    out
}

/// Produces Pango-highlighted markup for a VML 2.0 XML document.
#[must_use]
pub fn highlight_vml_pango(vml: &str) -> String {
    let mut out = String::with_capacity(vml.len() * 2);
    let mut chars = vml.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' {
            let mut tag_buf = String::new();
            while let Some(&c) = chars.peek() {
                chars.next();
                if c == '>' {
                    break;
                }
                tag_buf.push(c);
            }
            if tag_buf.starts_with("!--") {
                let _ = write!(
                    out,
                    "<span foreground=\"#7d8590\">&lt;{}&gt;</span>",
                    escape_pango(&tag_buf)
                );
            } else if tag_buf.starts_with('!') {
                let _ = write!(
                    out,
                    "<span foreground=\"#d2a8ff\" weight=\"bold\">&lt;{}&gt;</span>",
                    escape_pango(&tag_buf)
                );
            } else {
                out.push_str("<span foreground=\"#8b949e\">&lt;</span>");
                let mut parts = tag_buf.splitn(2, char::is_whitespace);
                let name = parts.next().unwrap_or("");
                let rest = parts.next().unwrap_or("");
                let _ = write!(
                    out,
                    "<span foreground=\"#7ee787\" weight=\"bold\">{}</span>",
                    escape_pango(name)
                );
                if !rest.is_empty() {
                    out.push(' ');
                    highlight_vml_attrs(&mut out, rest);
                }
                out.push_str("<span foreground=\"#8b949e\">&gt;</span>");
            }
        } else {
            out.push_str(&escape_pango(&ch.to_string()));
        }
    }
    out
}

fn highlight_vml_attrs(out: &mut String, raw: &str) {
    let mut in_quote = false;
    let mut quote_ch = '"';
    let mut buf = String::new();
    for ch in raw.chars() {
        if in_quote {
            buf.push(ch);
            if ch == quote_ch {
                let _ = write!(out, "<span foreground=\"#a5d6ff\">{}</span>", escape_pango(&buf));
                buf.clear();
                in_quote = false;
            }
        } else if ch == '"' || ch == '\'' {
            if !buf.is_empty() {
                let _ = write!(out, "<span foreground=\"#79c0ff\">{}</span>", escape_pango(&buf));
                buf.clear();
            }
            in_quote = true;
            quote_ch = ch;
            buf.push(ch);
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        let _ = write!(out, "<span foreground=\"#79c0ff\">{}</span>", escape_pango(&buf));
    }
}

/// Produces Pango-highlighted markup for a VSS 1.0 stylesheet (`gtk.vss` or `tokens.vss`).
#[must_use]
pub fn highlight_vss_pango(vss: &str) -> String {
    let mut out = String::with_capacity(vss.len() * 2);
    for line in vss.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("/*") || trimmed.starts_with('*') {
            let _ = writeln!(
                out,
                "<span foreground=\"#7d8590\">{}</span>",
                escape_pango(line)
            );
        } else if trimmed.starts_with('@') {
            let _ = writeln!(
                out,
                "<span foreground=\"#d2a8ff\" weight=\"bold\">{}</span>",
                escape_pango(line)
            );
        } else if trimmed.starts_with("--") {
            let _ = writeln!(
                out,
                "<span foreground=\"#79c0ff\">{}</span>",
                escape_pango(line)
            );
        } else if trimmed.ends_with('{') || trimmed == "}" {
            let _ = writeln!(
                out,
                "<span foreground=\"#7ee787\" weight=\"bold\">{}</span>",
                escape_pango(line)
            );
        } else {
            let _ = writeln!(
                out,
                "<span foreground=\"#e6edf3\">{}</span>",
                escape_pango(line)
            );
        }
    }
    out
}
