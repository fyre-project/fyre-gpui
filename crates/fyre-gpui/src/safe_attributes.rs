//! Centralized VML attribute sanitization (`SafeAttributes` -> `FYRE-ATTR-001`) and
//! complete 14-attribute WAI-ARIA metadata & accessibility tree (`SPEC.md` §5.3 & §10.4).

use std::collections::BTreeMap;

use fyre_bridge::{FyreDiagnostic, FyreNodeId, UrlContext, diag_codes, sanitize_url};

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

    /// Validates a URL strictly via [`fyre_bridge::sanitize_url`] for the given [`UrlContext`],
    /// emitting `FYRE-ATTR-001` on any disallowed scheme, malformed colon prefix (`:javascript:`),
    /// protocol-relative URL (`//...`), control/NUL/CRLF byte, backslash, userinfo, or traversal.
    #[must_use]
    pub fn safe_url_for_context(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        context: UrlContext,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> Option<String> {
        let text = raw?;
        if text.trim().is_empty() {
            return None;
        }
        match sanitize_url(text, context) {
            Ok(clean) => Some(clean),
            Err(err) => {
                diags.push(
                    FyreDiagnostic::warning(
                        diag_codes::ATTR_SANITIZED,
                        format!("Rejected unsafe '{attr_name}' URL: {err}"),
                    )
                    .with_node(node_id),
                );
                None
            }
        }
    }

    /// Validates a link or media URL strictly via [`fyre_bridge::sanitize_url`].
    /// When `allow_data_media` is `true`, uses [`UrlContext::Image`]; otherwise [`UrlContext::Link`].
    #[must_use]
    pub fn safe_url(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        allow_data_media: bool,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> Option<String> {
        let context = if allow_data_media { UrlContext::Image } else { UrlContext::Link };
        Self::safe_url_for_context(node_id, attr_name, raw, context, diags)
    }

    /// Validates a bundled GPUI asset resource key (e.g., `"fyre-preview.png"`, `"icons/mark.svg"`)
    /// strictly without permitting URL schemes (`:`), protocol-relative (`//`), backslashes,
    /// percent escapes, control chars, or dot-segment traversal (`..`).
    #[must_use]
    pub fn safe_bundled_asset_key(
        node_id: FyreNodeId,
        attr_name: &str,
        raw: Option<&str>,
        diags: &mut Vec<FyreDiagnostic>,
    ) -> Option<String> {
        let raw_text = raw?;
        if raw_text.bytes().any(|b| b < 0x20 || b == 0x7F) {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected control bytes in bundled asset key '{attr_name}'."),
                )
                .with_node(node_id),
            );
            return None;
        }
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let key = trimmed.strip_prefix("asset://").unwrap_or(trimmed);
        if key.is_empty()
            || key.starts_with('/')
            || key.contains(':')
            || key.contains('\\')
            || key.contains('%')
            || key.contains("..")
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected unsafe bundled asset key '{trimmed}' on '{attr_name}'."),
                )
                .with_node(node_id),
            );
            return None;
        }
        if key.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
            diags.push(
                FyreDiagnostic::warning(
                    diag_codes::ATTR_SANITIZED,
                    format!("Rejected invalid path segment in bundled asset key '{trimmed}'."),
                )
                .with_node(node_id),
            );
            return None;
        }
        Some(key.to_owned())
    }

    /// Presence boolean semantics (VML 2.1.0 §3.4): absent / `"false"` / `"0"` => `false`;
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

    /// Explicit-value boolean semantics (VML 2.1.0 §3.4): requires explicit `"true"` or `"false"`.
    #[must_use]
    pub fn explicit_bool(attrs: &BTreeMap<String, String>, name: &str, default: bool) -> bool {
        match attrs.get(name).map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => default,
        }
    }
}

/// Tri-state `aria-checked` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AriaChecked {
    True,
    False,
    Mixed,
}

impl AriaChecked {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::True => "true",
            Self::False => "false",
            Self::Mixed => "mixed",
        }
    }
}

/// Live-region politeness (`aria-live` / `role="alert"` / `role="status"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AriaLive {
    #[default]
    Off,
    Polite,
    Assertive,
}

impl AriaLive {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Polite => "polite",
            Self::Assertive => "assertive",
        }
    }
}

/// Complete 14-attribute standard WAI-ARIA metadata (`role` + 13 `aria-*`, `SPEC.md` §10.4).
///
/// Covers strictly standard WAI-ARIA attributes without inventing non-standard aliases:
/// `role`, `aria-label`, `aria-description`, `aria-hidden`, `aria-level`, `aria-checked`,
/// `aria-selected`, `aria-expanded`, `aria-disabled`, `aria-valuenow`, `aria-valuemin`,
/// `aria-valuemax`, `aria-valuetext`, `aria-live` (plus `aria-labelledby` & `aria-describedby`
/// IDREF resolution).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaiAriaMetadata {
    /// 1. `role`
    pub role: Option<String>,
    /// 2. `aria-label`
    pub label: Option<String>,
    /// `aria-labelledby` (IDREF list resolved against sibling/document nodes)
    pub labelled_by: Option<String>,
    /// 3. `aria-description`
    pub description: Option<String>,
    /// `aria-describedby` (IDREF list resolved against sibling/document nodes)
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
    /// 14. `aria-live` (`role="alert"` -> `Assertive`, `role="status"` -> `Polite`)
    pub live: AriaLive,
}

impl WaiAriaMetadata {
    /// Parses all 14 standard WAI-ARIA attributes (`role` + 13 `aria-*`) from `attrs`.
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
        let description = attrs.get("aria-description").cloned().filter(|s| !s.is_empty());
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

/// Single resolved accessibility semantics entry built during GPUI rendering (`SPEC.md` §10.4).
#[derive(Debug, Clone, PartialEq)]
pub struct FyreAccessibilityNode {
    pub node_id: FyreNodeId,
    pub tag_name: String,
    pub role: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub level: Option<u8>,
    pub checked: Option<AriaChecked>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub disabled: bool,
    pub value_now: Option<f64>,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub value_text: Option<String>,
    pub live: AriaLive,
    pub focusable: bool,
    pub child_ids: Vec<FyreNodeId>,
}

/// Live-region screen-reader announcement queued when an `aria-live` node's text changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FyreLiveAnnouncement {
    pub node_id: FyreNodeId,
    pub politeness: AriaLive,
    pub message: String,
}

/// Resolved accessibility semantics tree synchronized on every GPUI render pass (`SPEC.md` §10.4).
///
/// Nodes with `aria-hidden="true"` (and their descendants) are omitted from this tree.
#[derive(Debug, Clone, Default)]
pub struct FyreAccessibilityTree {
    nodes: BTreeMap<FyreNodeId, FyreAccessibilityNode>,
    live_text_cache: BTreeMap<FyreNodeId, String>,
    live_announcements: Vec<FyreLiveAnnouncement>,
}

impl FyreAccessibilityTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the current frame's node map while preserving `live_text_cache` to detect changes.
    pub fn begin_frame(&mut self) {
        self.nodes.clear();
    }

    /// Records a visible (non-`aria-hidden`) node into the active accessibility tree and queues
    /// a [`FyreLiveAnnouncement`] whenever an `aria-live` (`polite`/`assertive`) region updates.
    pub fn record_node(&mut self, entry: FyreAccessibilityNode) {
        if entry.live != AriaLive::Off {
            let announcement_text = entry
                .label
                .clone()
                .or_else(|| entry.value_text.clone())
                .or_else(|| entry.description.clone())
                .unwrap_or_default();
            if !announcement_text.is_empty() {
                let changed = self
                    .live_text_cache
                    .get(&entry.node_id)
                    .map(String::as_str)
                    != Some(announcement_text.as_str());
                if changed {
                    self.live_text_cache.insert(entry.node_id, announcement_text.clone());
                    self.live_announcements.push(FyreLiveAnnouncement {
                        node_id: entry.node_id,
                        politeness: entry.live,
                        message: announcement_text,
                    });
                    if self.live_announcements.len() > 64 {
                        let excess = self.live_announcements.len() - 64;
                        self.live_announcements.drain(..excess);
                    }
                }
            }
        }
        self.nodes.insert(entry.node_id, entry);
    }

    #[must_use]
    pub fn get(&self, node_id: FyreNodeId) -> Option<&FyreAccessibilityNode> {
        self.nodes.get(&node_id)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    #[must_use]
    pub fn nodes(&self) -> &BTreeMap<FyreNodeId, FyreAccessibilityNode> {
        &self.nodes
    }

    #[must_use]
    pub fn live_announcements(&self) -> &[FyreLiveAnnouncement] {
        &self.live_announcements
    }

    pub fn drain_live_announcements(&mut self) -> Vec<FyreLiveAnnouncement> {
        std::mem::take(&mut self.live_announcements)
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
