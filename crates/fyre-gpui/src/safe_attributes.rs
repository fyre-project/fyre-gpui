//! Centralized VML attribute sanitization (`SafeAttributes` -> `FYRE-ATTR-001`) and
//! complete 13-attribute WAI-ARIA metadata extraction (`SPEC.md` §5.3 & §10.4).

use std::collections::BTreeMap;

use fyre_bridge::{FyreDiagnostic, FyreNodeId, diag_codes};

/// Centralized safe attribute parser emitting `FYRE-ATTR-001` on invalid numbers, negative
/// extents, inverted ranges, or forbidden URL schemes (`SPEC.md` §5.3).
pub struct SafeAttributes;

impl SafeAttributes {
    /// Parses a finite `f64` from `raw`, emitting `FYRE-ATTR-001` and returning `default` on error.
    #[must_use]
    pub fn finite_f64(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        default: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let Some(text) = raw else {
            return default;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return default;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("0x") || lower.starts_with("-0x") || lower.starts_with("+0x") {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected hex float '{trimmed}' on attribute '{attr_name}'."),
                )
                .with_node(node_id),
            );
            return default;
        }
        match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() => v,
            _ => {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!("Invalid or non-finite numeric attribute '{attr_name}'='{trimmed}'."),
                    )
                    .with_node(node_id),
                );
                default
            }
        }
    }

    /// Parses a finite non-negative extent (width, height, spacing, radius, padding).
    #[must_use]
    pub fn non_negative_f64(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        default: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> f64 {
        let val = Self::finite_f64(node_id, attr_name, raw, default, diags);
        if val < 0.0 {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Clamped negative extent '{attr_name}'={val} to 0.0."),
                )
                .with_node(node_id),
            );
            0.0
        } else {
            val
        }
    }

    /// Parses a finite closed numeric range from `in="min...max"` or explicit `min`/`max` attributes,
    /// normalizing inverted bounds (`min > max`) safely with `FYRE-ATTR-001`.
    #[must_use]
    pub fn closed_range(
        node_id: FyreNodeId,
        attrs: &BTreeMap<String, String>,
        default_min: f64,
        default_max: f64,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> (f64, f64) {
        let (mut min_v, mut max_v) = if let Some(in_attr) = attrs.get("in") {
            if let Some((a, b)) = in_attr.split_once("...").or_else(|| in_attr.split_once("..")) {
                let lo = Self::finite_f64(node_id, "in", Some(a), default_min, diags);
                let hi = Self::finite_f64(node_id, "in", Some(b), default_max, diags);
                (lo, hi)
            } else {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!("Malformed range attribute in='{in_attr}'."),
                    )
                    .with_node(node_id),
                );
                (default_min, default_max)
            }
        } else {
            let lo = Self::finite_f64(
                node_id,
                "min",
                attrs.get("min").or_else(|| attrs.get("aria-valuemin")).map(String::as_str),
                default_min,
                diags,
            );
            let hi = Self::finite_f64(
                node_id,
                "max",
                attrs.get("max").or_else(|| attrs.get("aria-valuemax")).map(String::as_str),
                default_max,
                diags,
            );
            (lo, hi)
        };

        if min_v > max_v {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Inverted numeric range ({min_v}..={max_v}); normalized to safe bounds."),
                )
                .with_node(node_id),
            );
            std::mem::swap(&mut min_v, &mut max_v);
        }
        (min_v, max_v)
    }

    /// Validates a navigation/link URL (`http`/`https` or relative path); rejects `javascript:`,
    /// `vbscript:`, `data:`, `file:`, control bytes, backslashes, and path traversal (`FYRE-ATTR-001`).
    #[must_use]
    pub fn safe_url(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        allow_data_media: bool,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> Option<String> {
        let text = raw?.trim();
        if text.is_empty() {
            return None;
        }
        if text.bytes().any(|b| b < 0x20 || b == 0x7F || b == b'\\')
            || text.to_ascii_lowercase().contains("%00")
            || text.to_ascii_lowercase().contains("%5c")
        {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected unsafe control/backslash characters in '{attr_name}' URL."),
                )
                .with_node(node_id),
            );
            return None;
        }
        if has_dot_segment_traversal(text) {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected path-traversal segment in '{attr_name}' URL '{text}'."),
                )
                .with_node(node_id),
            );
            return None;
        }

        if let Some((scheme, rest)) = text.split_once(':') {
            // Distinguish relative paths without a scheme (e.g., `/vss`, `assets/logo.svg`).
            let is_scheme = !scheme.is_empty()
                && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
            if is_scheme {
                let lower = scheme.to_ascii_lowercase();
                match lower.as_str() {
                    "http" | "https" => return Some(text.to_owned()),
                    "data" if allow_data_media && rest.to_ascii_lowercase().starts_with("image/") => {
                        return Some(text.to_owned());
                    }
                    "data" if allow_data_media && rest.to_ascii_lowercase().starts_with("font/") => {
                        return Some(text.to_owned());
                    }
                    "asset" => return Some(text.to_owned()),
                    _ => {
                        diags.push(
                            FyreDiagnostic::warning(
                                diag_codes::ATTR_SANITIZED,
                                format!("Rejected disallowed URL scheme '{lower}:' on '{attr_name}'."),
                            )
                            .with_node(node_id),
                        );
                        return None;
                    }
                }
            }
        }
        Some(text.to_owned())
    }

    /// Presence boolean semantics (VML 2.0 §3.4): absent / `"false"` / `"0"` => `false`;
    /// `""` / matching attribute name / `"true"` / `"1"` => `true`.
    #[must_use]
    pub fn presence_bool(attrs: &BTreeMap<String, String>, name: &str) -> bool {
        let Some(raw) = attrs.get(name) else {
            return false;
        };
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() || lower == "true" || lower == "1" || lower == name.to_ascii_lowercase() {
            true
        } else {
            !matches!(lower.as_str(), "false" | "0" | "no" | "off")
        }
    }

    /// Explicit-value boolean semantics (VML 2.0 §3.4): requires explicit `"true"` or `"false"`.
    #[must_use]
    pub fn explicit_bool(attrs: &BTreeMap<String, String>, name: &str, default: bool) -> bool {
        match attrs.get(name).map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => default,
        }
    }
}

fn has_dot_segment_traversal(url: &str) -> bool {
    let path_part = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest.find('/').map_or("", |idx| &rest[idx..]));
    let without_query = path_part.split(['?', '#']).next().unwrap_or(path_part);
    without_query
        .split('/')
        .any(|seg| seg == ".." || seg == "." || seg.eq_ignore_ascii_case("%2e%2e"))
}

/// Tri-state `aria-checked` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AriaChecked {
    True,
    False,
    Mixed,
}

/// Live-region politeness (`aria-live` / `role="alert"` / `role="status"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaLive {
    #[default]
    Off,
    Polite,
    Assertive,
}

/// Complete 13-attribute WAI-ARIA + `aria-live` accessibility metadata (`SPEC.md` §10.4).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaiAriaMetadata {
    /// 1. `role`
    pub role: Option<String>,
    /// 2. `aria-label`
    pub label: Option<String>,
    /// `aria-labelledby` (IDREF list)
    pub labelled_by: Option<String>,
    /// 3. `aria-hint` / `aria-description`
    pub description: Option<String>,
    /// `aria-describedby` (IDREF list)
    pub described_by: Option<String>,
    /// 4. `aria-hidden`
    pub hidden: bool,
    /// 5. `aria-level` (`1..=6`)
    pub level: Option<u8>,
    /// 6. `aria-checked`
    pub checked: Option<AriaChecked>,
    /// 7. `aria-selected`
    pub selected: Option<bool>,
    /// 8. `aria-expanded`
    pub expanded: Option<bool>,
    /// 9. `aria-disabled`
    pub disabled: Option<bool>,
    /// 10. `aria-valuenow`
    pub value_now: Option<f64>,
    /// 11. `aria-valuemin`
    pub value_min: Option<f64>,
    /// 12. `aria-valuemax`
    pub value_max: Option<f64>,
    /// 13. `aria-valuetext`
    pub value_text: Option<String>,
    /// `aria-live` (`role="alert"` -> `Assertive`, `role="status"` -> `Polite`)
    pub live: AriaLive,
}

impl WaiAriaMetadata {
    /// Parses all 13 standard WAI-ARIA attributes + `aria-live` from `attrs`.
    #[must_use]
    pub fn from_attributes(
        attrs: &BTreeMap<String, String>,
        default_role: Option<&str>,
    ) -> Self {
        let role = attrs
            .get("role")
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .or_else(|| default_role.filter(|r| !r.is_empty()).map(str::to_owned));

        let label = attrs.get("aria-label").cloned().filter(|s| !s.is_empty());
        let labelled_by = attrs.get("aria-labelledby").cloned().filter(|s| !s.is_empty());
        let description = attrs
            .get("aria-description")
            .or_else(|| attrs.get("aria-hint"))
            .cloned()
            .filter(|s| !s.is_empty());
        let described_by = attrs.get("aria-describedby").cloned().filter(|s| !s.is_empty());
        let hidden = attrs
            .get("aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
        let level = attrs
            .get("aria-level")
            .and_then(|v| v.trim().parse::<u8>().ok())
            .filter(|&l| (1..=6).contains(&l));
        let checked = attrs.get("aria-checked").and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "true" => Some(AriaChecked::True),
            "false" => Some(AriaChecked::False),
            "mixed" => Some(AriaChecked::Mixed),
            _ => None,
        });
        let selected = parse_opt_explicit_bool(attrs.get("aria-selected"));
        let expanded = parse_opt_explicit_bool(attrs.get("aria-expanded"));
        let disabled = parse_opt_explicit_bool(attrs.get("aria-disabled"));
        let value_now = parse_opt_finite_f64(attrs.get("aria-valuenow"));
        let value_min = parse_opt_finite_f64(attrs.get("aria-valuemin"));
        let value_max = parse_opt_finite_f64(attrs.get("aria-valuemax"));
        let value_text = attrs.get("aria-valuetext").cloned().filter(|s| !s.is_empty());

        let live = match attrs.get("aria-live").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("assertive") => AriaLive::Assertive,
            Some("polite") => AriaLive::Polite,
            Some("off") => AriaLive::Off,
            _ => match role.as_deref() {
                Some("alert") => AriaLive::Assertive,
                Some("status") => AriaLive::Polite,
                _ => AriaLive::Off,
            },
        };

        Self {
            role,
            label,
            labelled_by,
            description,
            described_by,
            hidden,
            level,
            checked,
            selected,
            expanded,
            disabled,
            value_now,
            value_min,
            value_max,
            value_text,
            live,
        }
    }
}

fn parse_opt_explicit_bool(raw: Option<&String>) -> Option<bool> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn parse_opt_finite_f64(raw: Option<&String>) -> Option<f64> {
    raw?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}
