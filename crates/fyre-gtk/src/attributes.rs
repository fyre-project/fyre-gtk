//! Centralized `SafeAttributes` sanitization (`SPEC.md` §5.3) emitting `FYRE-ATTR-001`
//! whenever attributes carry `NaN`, `±Infinity`, negative extents, inverted ranges,
//! or disallowed URL schemes.

use std::collections::BTreeMap;

use fyre_bridge::{FyreDiagnostic, FyreNodeId, diag_codes};

/// Safe attribute parser & sanitizer bound to an optional [`FyreNodeId`].
#[derive(Debug, Clone, Copy)]
pub struct SafeAttributes<'a> {
    node_id: Option<FyreNodeId>,
    attrs: &'a BTreeMap<String, String>,
}

impl<'a> SafeAttributes<'a> {
    #[must_use]
    pub const fn new(attrs: &'a BTreeMap<String, String>, node_id: Option<FyreNodeId>) -> Self {
        Self { node_id, attrs }
    }

    #[must_use]
    pub fn raw(&self, name: &str) -> Option<&'a str> {
        self.attrs.get(name).map(String::as_str)
    }

    /// Parses a finite decimal `f64`, rejecting `NaN`, `±Infinity`, hex floats, and invalid strings.
    pub fn finite_f64(
        &self,
        name: &str,
        default: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(raw) = self.raw(name) else {
            return default;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("0x")
            || trimmed.starts_with("0X")
            || trimmed.starts_with("-0x")
            || trimmed.starts_with("+0x")
        {
            self.push_diag(diags, name, raw, "expected finite decimal number");
            return default;
        }
        match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() => v,
            _ => {
                self.push_diag(diags, name, raw, "non-finite or non-numeric value");
                default
            }
        }
    }

    /// Parses a non-negative finite extent (`>= 0.0`), clamping/falling back with `FYRE-ATTR-001`.
    pub fn non_negative_f64(
        &self,
        name: &str,
        default: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(raw) = self.raw(name) else {
            return default;
        };
        let val = self.finite_f64(name, default, diags);
        if val < 0.0 {
            self.push_diag(diags, name, raw, "negative extent rejected; clamped to default");
            default.max(0.0)
        } else {
            val
        }
    }

    /// Parses a non-negative `i32` extent suitable for GTK spacing/margins/requests.
    pub fn non_negative_i32(
        &self,
        name: &str,
        default: i32,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> i32 {
        let Some(raw) = self.raw(name) else {
            return default;
        };
        let val = self.finite_f64(name, f64::from(default), diags);
        if val < 0.0 || val > f64::from(i32::MAX) {
            self.push_diag(diags, name, raw, "extent out of valid GTK i32 range");
            default.max(0)
        } else {
            #[allow(clippy::cast_possible_truncation)]
            let clamped = val.round() as i32;
            clamped.max(0)
        }
    }

    /// Parses a safe closed range `(min, max)` from `in="min...max"` or `min`/`max` attributes.
    /// Guarantees `min <= max` and emits `FYRE-ATTR-001` on inverted or non-finite bounds.
    pub fn closed_range(
        &self,
        default_min: f64,
        default_max: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> (f64, f64) {
        let (mut min_v, mut max_v) = (default_min, default_max);
        if let Some(in_raw) = self.raw("in") {
            let parts: Option<(&str, &str)> = in_raw
                .split_once("...")
                .or_else(|| in_raw.split_once("..="))
                .or_else(|| in_raw.split_once(".."));
            if let Some((a, b)) = parts {
                match (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
                    (Ok(lo), Ok(hi)) if lo.is_finite() && hi.is_finite() => {
                        min_v = lo;
                        max_v = hi;
                    }
                    _ => {
                        self.push_diag(diags, "in", in_raw, "invalid closed range syntax");
                    }
                }
            } else {
                self.push_diag(diags, "in", in_raw, "malformed range attribute");
            }
        }
        if self.raw("min").is_some() {
            min_v = self.finite_f64("min", min_v, diags);
        }
        if self.raw("max").is_some() {
            max_v = self.finite_f64("max", max_v, diags);
        }
        if min_v > max_v {
            self.push_diag(
                diags,
                "min/max",
                &format!("{min_v}..{max_v}"),
                "inverted range (min > max); normalized safely",
            );
            (max_v, min_v)
        } else {
            (min_v, max_v)
        }
    }

    /// Validates a URL attribute against safe schemes (`http`, `https`, relative `/...`,
    /// and `data:` ONLY when `allow_data` is `true`). Rejects `javascript:`, `vbscript:`,
    /// `file:`, control chars, backslashes, and `..` path traversal (`FYRE-ATTR-001`).
    pub fn safe_url(
        &self,
        name: &str,
        allow_data: bool,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> Option<String> {
        let raw = self.raw(name)?;
        match sanitize_url(raw, allow_data) {
            Ok(clean) => Some(clean),
            Err(reason) => {
                self.push_diag(diags, name, raw, &reason);
                None
            }
        }
    }

    /// Presence boolean semantics (`VML 2.0 §3.4`):
    /// absent / `"false"` / `"0"` -> `false`; `""` / attr name / `"true"` / `"1"` -> `true`.
    #[must_use]
    pub fn presence_bool(&self, name: &str) -> bool {
        let Some(raw) = self.raw(name) else {
            return false;
        };
        let norm = raw.trim().to_ascii_lowercase();
        if norm.is_empty() || norm == "true" || norm == "1" || norm == name.to_ascii_lowercase() {
            return true;
        }
        if norm == "false" || norm == "0" {
            return false;
        }
        true
    }

    /// Explicit-value boolean semantics (`VML 2.0 §3.4`):
    /// requires explicit `"true"` or `"false"` to override `default`.
    #[must_use]
    pub fn explicit_bool(&self, name: &str, default: bool) -> bool {
        let Some(raw) = self.raw(name) else {
            return default;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" => true,
            "false" => false,
            _ => default,
        }
    }

    fn push_diag(&self, diags: &mut Vec<FyreDiagnostic>, attr: &str, raw: &str, reason: &str) {
        let mut d = FyreDiagnostic::warning(
            diag_codes::ATTR_SANITIZED,
            format!("Sanitized attribute '{attr}' (raw='{raw}'): {reason}"),
        );
        if let Some(id) = self.node_id {
            d = d.with_node(id);
        }
        diags.push(d);
    }
}

/// Standalone URL sanitizer enforcing `SPEC.md` §5.3 URL scheme & traversal rules.
pub fn sanitize_url(raw: &str, allow_data: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty URL".to_owned());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("URL contains ASCII control characters".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("%00") || lower.contains('\\') || lower.contains("%5c") {
        return Err("URL contains disallowed null byte or backslash".to_owned());
    }
    for seg in trimmed.split(['/', '?', '#']) {
        if seg == ".." || seg.eq_ignore_ascii_case("%2e%2e") {
            return Err("URL contains path traversal segment '..'".to_owned());
        }
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return Ok(trimmed.to_owned());
    }
    if let Some((scheme, _rest)) = trimmed.split_once(':') {
        let scheme_l = scheme.trim().to_ascii_lowercase();
        match scheme_l.as_str() {
            "http" | "https" => Ok(trimmed.to_owned()),
            "data" if allow_data => Ok(trimmed.to_owned()),
            "javascript" | "vbscript" | "file" | "data" => {
                Err(format!("disallowed URL scheme '{scheme_l}:'"))
            }
            other => Err(format!("unsupported URL scheme '{other}:'")),
        }
    } else {
        Ok(trimmed.to_owned())
    }
}
