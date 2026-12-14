//! Debug-only DevTools / MCP inspection server and visual inspection overlays
//! (`FyreDiagnosticsOverlay`, `FyreNodeHighlightOverlay`) (`SPEC.md` §11.3–§11.4).
//!
//! Strictly compiled ONLY under `#[cfg(debug_assertions)]` (gated in `lib.rs`) so ZERO
//! DevTools server, MCP endpoint, security guard, or inspection overlay symbols ever leak into
//! Release binaries!
//!
//! Hardened via [`fyre_bridge::devtools_guard::DevToolsSecurityGuard`]:
//! - Loopback-only binding (`127.0.0.1` / `::1`)
//! - 256-bit OS CSPRNG Bearer token authentication (`401 Unauthorized`)
//! - Cross-origin `Origin` & DNS-rebinding `Host` rejection (`403 Forbidden`)

use fyre_bridge::devtools_guard::{DevToolsHttpRejection, DevToolsSecurityGuard};
use fyre_bridge::{
    FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic, FyreDiagnosticSeverity, FyreHost,
    FyreNodeId, FyreTabId, JsonValue, diag_codes, write_json_string,
};
use gpui::{AnyElement, Hsla, IntoElement, ParentElement, Rgba, Styled, div, px};

use crate::engine::FyreEngine;

/// Debug-only DevTools & MCP JSON-RPC dispatcher (`SPEC.md` §11.3).
pub struct DevToolsServer {
    info: Option<FyreDevToolsInfo>,
    guard: Option<DevToolsSecurityGuard>,
    highlighted_node: Option<FyreNodeId>,
}

impl Default for DevToolsServer {
    fn default() -> Self {
        Self::new()
    }
}

impl DevToolsServer {
    #[must_use]
    pub const fn new() -> Self {
        Self { info: None, guard: None, highlighted_node: None }
    }

    /// Validates loopback-only bind via [`DevToolsSecurityGuard`], generates a 256-bit CSPRNG
    /// Bearer token, and starts DevTools & MCP via `crane_mock_host_start_devtools`.
    pub fn start<H: FyreHost>(
        &mut self,
        engine: &mut FyreEngine<H>,
        options: &FyreDevToolsOptions,
    ) -> Result<FyreDevToolsInfo, FyreDiagnostic> {
        let mut guard = match DevToolsSecurityGuard::new(&options.host, options.port) {
            Ok(g) => g,
            Err(err) => {
                let diag = err.to_diagnostic();
                engine.diagnostics_mut().record(diag.clone());
                return Err(diag);
            }
        };

        match engine.host_mut().start_devtools(options) {
            Ok(info) => {
                guard.set_bound_port(info.port);
                self.guard = Some(guard);
                self.info = Some(info.clone());
                Ok(info)
            }
            Err(err) => {
                let diag = FyreDiagnostic::warning(
                    diag_codes::DEVTOOLS_ERROR,
                    format!("Failed to start DevTools server: {err}"),
                )
                .with_hint("Try passing ephemeral port = 0.");
                engine.diagnostics_mut().record(diag.clone());
                Err(diag)
            }
        }
    }

    pub fn stop<H: FyreHost>(&mut self, engine: &mut FyreEngine<H>) {
        engine.host_mut().stop_devtools();
        self.info = None;
        self.guard = None;
        self.highlighted_node = None;
    }

    #[must_use]
    pub const fn info(&self) -> Option<&FyreDevToolsInfo> {
        self.info.as_ref()
    }

    #[must_use]
    pub const fn security_guard(&self) -> Option<&DevToolsSecurityGuard> {
        self.guard.as_ref()
    }

    #[must_use]
    pub fn bearer_token(&self) -> Option<&str> {
        self.guard.as_ref().map(DevToolsSecurityGuard::bearer_token)
    }

    /// Authorizes an incoming DevTools/MCP HTTP or WebSocket request (`401` on invalid/missing
    /// 256-bit Bearer token, `403` on cross-origin `Origin` or DNS-rebinding `Host`).
    pub fn authorize_http_request(
        &self,
        authorization_header: Option<&str>,
        origin_header: Option<&str>,
        host_header: Option<&str>,
    ) -> Result<(), DevToolsHttpRejection> {
        let Some(ref guard) = self.guard else {
            return Err(DevToolsHttpRejection::Unauthorized);
        };
        guard.authorize_request(authorization_header, origin_header, host_header)
    }

    #[must_use]
    pub const fn highlighted_node(&self) -> Option<FyreNodeId> {
        self.highlighted_node
    }

    /// Handles all 7 normative Fyre MCP tools (`SPEC.md` §11.3):
    /// `fyre.getManifest`, `fyre.getTree`, `fyre.getGeometry`, `fyre.getDiagnostics`,
    /// `fyre.highlightNode`, `fyre.invokeCapability`, `fyre.invokeFunction`.
    pub fn handle_mcp_tool<H: FyreHost>(
        &mut self,
        engine: &FyreEngine<H>,
        tab_id: FyreTabId,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String, String> {
        let args = JsonValue::parse(args_json).unwrap_or(JsonValue::Null);
        match tool_name {
            "fyre.getManifest" => {
                let manifest = engine
                    .boot_manifest()
                    .ok_or_else(|| "Engine not started; no boot DialectManifest".to_owned())?;
                Ok(format!(
                    "{{\"dialect\":\"{}\",\"contentType\":\"{}\",\"elementCount\":{},\"modifierCount\":{},\"capabilityCount\":{}}}",
                    manifest.dialect,
                    manifest.content_type,
                    manifest.elements.len(),
                    manifest.modifiers.len(),
                    manifest.capability_ids.len()
                ))
            }
            "fyre.getTree" => {
                let session = engine
                    .session(tab_id)
                    .ok_or_else(|| format!("No active session for {tab_id}"))?;
                Ok(format!(
                    "{{\"tabId\":{},\"nodeCount\":{},\"rootId\":{},\"accessibilityCount\":{}}}",
                    tab_id.0,
                    session.store.len(),
                    session.store.root_id().map_or(0, |id| id.0),
                    session.accessibility.len()
                ))
            }
            "fyre.getGeometry" => {
                let session = engine
                    .session(tab_id)
                    .ok_or_else(|| format!("No active session for {tab_id}"))?;
                let vp = session.geometry.viewport();
                let w = finite_or_zero(vp.width);
                let h = finite_or_zero(vp.height);
                let s = finite_or_zero(vp.scale_factor);
                Ok(format!(
                    "{{\"trackedCount\":{},\"viewport\":{{\"width\":{w},\"height\":{h},\"scale\":{s}}}}}",
                    session.geometry.tracked_count(),
                ))
            }
            "fyre.getDiagnostics" => {
                let entries = engine.diagnostics().entries();
                let mut out = String::from("{\"count\":");
                out.push_str(&entries.len().to_string());
                out.push_str(",\"items\":[");
                for (i, d) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"code\":");
                    write_json_string(&mut out, &d.code);
                    out.push_str(",\"message\":");
                    write_json_string(&mut out, &d.message);
                    out.push('}');
                }
                out.push_str("]}");
                Ok(out)
            }
            "fyre.highlightNode" => {
                let nid = args.get("nodeId").and_then(JsonValue::as_u64);
                self.highlighted_node = nid.filter(|&n| n > 0).map(FyreNodeId);
                Ok(format!(
                    "{{\"highlightedNodeId\":{}}}",
                    self.highlighted_node.map_or_else(|| "null".to_owned(), |id| id.0.to_string())
                ))
            }
            "fyre.invokeCapability" => {
                let cap_id = args
                    .get("capabilityId")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing capabilityId".to_owned())?;
                let method = args
                    .get("method")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing method".to_owned())?;
                let payload = args
                    .get("payload")
                    .map(JsonValue::to_json_string)
                    .unwrap_or_else(|| "{}".to_owned());
                engine.invoke_capability(cap_id, method, &payload)
            }
            "fyre.invokeFunction" => {
                let node_id = FyreNodeId(args.get("nodeId").and_then(JsonValue::as_u64).unwrap_or(0));
                let name = args
                    .get("functionName")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| "missing functionName".to_owned())?;
                let payload = args
                    .get("argument")
                    .map(JsonValue::to_json_string)
                    .unwrap_or_else(|| "{}".to_owned());
                engine.invoke_native_function(tab_id, node_id, name, &payload)
            }
            other => Err(format!("Unknown MCP tool '{other}'")),
        }
    }
}

#[inline]
fn finite_or_zero(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Debug-only visual diagnostics pill & expandable log drawer (`SPEC.md` §11.3).
pub struct FyreDiagnosticsOverlay;

impl FyreDiagnosticsOverlay {
    #[must_use]
    pub fn render(entries: &[FyreDiagnostic], expanded: bool) -> AnyElement {
        let warn_count =
            entries.iter().filter(|d| d.severity == FyreDiagnosticSeverity::Warning).count();
        let err_count =
            entries.iter().filter(|d| d.severity == FyreDiagnosticSeverity::Error).count();

        let bg = Hsla::from(Rgba { r: 0.09, g: 0.11, b: 0.16, a: 0.94 });
        let border = if err_count > 0 {
            Hsla::from(Rgba { r: 0.94, g: 0.27, b: 0.27, a: 0.9 })
        } else if warn_count > 0 {
            Hsla::from(Rgba { r: 0.96, g: 0.62, b: 0.04, a: 0.9 })
        } else {
            Hsla::from(Rgba { r: 0.16, g: 0.72, b: 0.51, a: 0.9 })
        };

        let mut panel = div()
            .absolute()
            .bottom(px(12.0))
            .right(px(12.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .rounded(px(8.0))
            .shadow_md()
            .text_color(Hsla::from(Rgba { r: 0.95, g: 0.97, b: 1.0, a: 1.0 }))
            .text_size(px(12.0))
            .child(format!(
                "Fyre Diagnostics (DEBUG) · {} err · {} warn · {} total",
                err_count,
                warn_count,
                entries.len()
            ));

        if expanded {
            for d in entries.iter().rev().take(8) {
                panel = panel.child(format!("[{}] {}", d.code, d.message));
            }
        }
        panel.into_any_element()
    }
}

/// Debug-only bounding box & tag/size highlight overlay driven by `GeometrySnapshot` (`SPEC.md` §11.3).
pub struct FyreNodeHighlightOverlay;

impl FyreNodeHighlightOverlay {
    #[must_use]
    pub fn render(tag: &str, x: f32, y: f32, width: f32, height: f32) -> AnyElement {
        let stroke = Hsla::from(Rgba { r: 1.0, g: 0.35, b: 0.12, a: 0.95 });
        let fill = Hsla::from(Rgba { r: 1.0, g: 0.35, b: 0.12, a: 0.12 });
        div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width.max(2.0)))
            .h(px(height.max(2.0)))
            .bg(fill)
            .border_2()
            .border_color(stroke)
            .child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .bg(stroke)
                    .text_color(Hsla::from(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }))
                    .text_size(px(10.0))
                    .child(format!("<{tag}> {:.0}×{:.0}", width, height)),
            )
            .into_any_element()
    }
}
