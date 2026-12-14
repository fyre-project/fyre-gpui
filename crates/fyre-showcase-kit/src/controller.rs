//! Interactive [`ShowcaseController`] driving all 16 canonical routes through `crane-mock`
//! and [`FyreEngine`], with incremental `RenderOp` diffs, live 3-tab syntax-highlighted Source
//! Inspector, clipboard copy via `fyre.clipboard`, and headless 16-route verification.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use fyre_bridge::{
    FyreClientProfile, FyreColorScheme, FyreConnectionState, FyreControlState, FyreCssEnv,
    FyreDialogKind, FyreDialogResponse, FyreHost, FyreInputEvent, FyreNodeId,
    FyrePresentationHint, FyreRouteResponse, FyreTabId, LocalVmlMockHost, RenderOp,
    VSS_GENERIC_MEDIA_TYPE, write_json_string,
};
use fyre_gpui::{
    CAP_CLIPBOARD, FYRE_DIALECT, FyreAssetSource, FyreEngine, FyreTabSession, VSS_MEDIA_TYPE,
    gpui_linux_vulkan_profile, gpui_macos_profile, gpui_windows_dx12_profile,
};

use crate::fixtures::{
    self, ShowcaseState, route_animations, route_benchmark, route_buttons, route_collections,
    route_counter, route_desktop_native, route_forms, route_graphics, route_indicators,
    route_layout, route_lifecycle, route_media, route_navigation, route_navigation_detail,
    route_resiliency, route_typography, route_vss,
};
use crate::routes::{SHOWCASE_ROUTES, find_route};
use crate::vss_fixtures::{GPUI_VSS, TOKENS_VSS};

/// Embedded official Fyre brand SVG mark (`fyre-brand/svg/fyre-mark.svg`).
pub const FYRE_MARK_SVG_BYTES: &[u8] = include_bytes!("../assets/fyre-mark.svg");
/// Embedded raster PNG preview asset for `/media`.
pub const FYRE_PREVIEW_PNG_BYTES: &[u8] = include_bytes!("../assets/fyre-preview.png");

/// Creates a [`FyreAssetSource`] preloaded with bundled Fyre showcase assets.
#[must_use]
pub fn showcase_asset_source() -> FyreAssetSource {
    let source = FyreAssetSource::new();
    source.register_static("fyre-mark.svg", FYRE_MARK_SVG_BYTES);
    source.register_static("fyre-preview.png", FYRE_PREVIEW_PNG_BYTES);
    source
}

/// Active tab inside the live 3-tab Source Inspector (`SPEC.md` §12.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectorTab {
    Vml,
    GpuiVss,
    TokensVss,
}

impl InspectorTab {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Vml => "VML",
            Self::GpuiVss => "gpui.vss",
            Self::TokensVss => "tokens.vss",
        }
    }

    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Vml, Self::GpuiVss, Self::TokensVss]
    }
}

/// Token classification for lightweight deterministic syntax highlighting in the Source Inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightTokenKind {
    Plain,
    Tag,
    Attribute,
    StringLit,
    Keyword,
    Modifier,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HighlightSpan {
    pub kind: HighlightTokenKind,
    pub text: String,
}

/// Per-route verification summary returned by [`ShowcaseController::verify_all_16_routes`].
#[derive(Debug, Clone)]
pub struct RouteCheckResult {
    pub path: &'static str,
    pub title: &'static str,
    pub node_count: usize,
    pub diagnostics_count: usize,
    pub intentional_diagnostics: bool,
    pub passed: bool,
}

/// Aggregate verification report across all 16 canonical routes.
#[derive(Debug, Clone)]
pub struct ShowcaseVerificationReport {
    pub results: Vec<RouteCheckResult>,
}

impl ShowcaseVerificationReport {
    #[must_use]
    pub fn all_passed(&self) -> bool {
        self.results.len() == 16 && self.results.iter().all(|r| r.passed)
    }

    #[must_use]
    pub fn total_nodes(&self) -> usize {
        self.results.iter().map(|r| r.node_count).sum()
    }
}

/// Stateful controller managing the Fyre showcase [`FyreEngine`] and interactive demo actions.
pub struct ShowcaseController {
    pub engine: FyreEngine<LocalVmlMockHost>,
    pub tab_id: FyreTabId,
    pub current_path: String,
    pub state: Arc<Mutex<ShowcaseState>>,
    pub inspector_open: bool,
    pub inspector_tab: InspectorTab,
    pub status_banner: Option<String>,
}

impl ShowcaseController {
    /// Boots a complete 16-route GPUI showcase session backed by `crane-mock`.
    #[must_use]
    pub fn new(initial_route: &str, inspector_open: bool) -> Self {
        let profile = gpui_macos_profile();
        let mut host = LocalVmlMockHost::new(profile);
        host.register_stylesheet("/styles/tokens.vss", VSS_GENERIC_MEDIA_TYPE, TOKENS_VSS);
        host.register_stylesheet("/styles/gpui.vss", VSS_MEDIA_TYPE, GPUI_VSS);

        let state = Arc::new(Mutex::new(ShowcaseState::default()));
        register_all_showcase_routes(&mut host, &state);

        let mut engine = FyreEngine::new(host);

        // Register `<ExplodingDemo>` as a throwing custom view BEFORE `engine.start()`
        // so `/resiliency` validates `FYRE-VIEW-001` fault isolation while keeping the frame intact.
        let _ = engine.register_throwing_view(
            "ExplodingDemo",
            None,
            Arc::new(|_ctx, _window, _cx| {
                Err("Intentional <ExplodingDemo> custom view failure (FYRE-VIEW-001 demo)".to_owned())
            }),
        );

        let _ = engine.start();

        let resolved_initial = find_route(initial_route)
            .map(|r| r.path)
            .unwrap_or("/counter")
            .to_owned();

        let tab_id = engine.open_tab(Some(&resolved_initial));

        Self {
            engine,
            tab_id,
            current_path: resolved_initial,
            state,
            inspector_open,
            inspector_tab: InspectorTab::Vml,
            status_banner: None,
        }
    }

    /// Returns the active [`FyreTabSession`].
    #[must_use]
    pub fn session(&self) -> Option<&FyreTabSession> {
        self.engine.session(self.tab_id)
    }

    /// Navigates to any showcase route (including `/device-native` alias and sub-routes).
    pub fn navigate(&mut self, path: &str) {
        let normalized = if path == "/device-native" { "/desktop-native" } else { path };
        self.current_path = normalized.to_owned();
        self.engine.navigate(self.tab_id, normalized);
    }

    pub fn go_back(&mut self) -> bool {
        let moved = self.engine.go_back(self.tab_id);
        if moved && let Some(url) = self.session().and_then(|s| s.navigation.current_url()) {
            self.current_path = url.to_owned();
        }
        moved
    }

    pub fn go_forward(&mut self) -> bool {
        let moved = self.engine.go_forward(self.tab_id);
        if moved && let Some(url) = self.session().and_then(|s| s.navigation.current_url()) {
            self.current_path = url.to_owned();
        }
        moved
    }

    pub fn reload(&mut self) {
        self.engine.reload(self.tab_id);
        self.sync_current_path();
    }

    /// Synchronizes `self.current_path` from the live tab's navigation stack.
    pub fn sync_current_path(&mut self) {
        if let Some(url) = self.session().and_then(|s| s.navigation.current_url()) {
            self.current_path = url.to_owned();
        }
    }

    /// Dismisses an active Sheet or FullScreenCover modal and syncs `current_path`.
    pub fn dismiss_modal(&mut self) -> bool {
        let dismissed = self.engine.dismiss_modal(self.tab_id);
        self.sync_current_path();
        dismissed
    }

    /// Returns a human-readable window title for the active route.
    #[must_use]
    pub fn window_title(&self) -> String {
        if let Some(title) = self.session().and_then(|s| s.navigation.current_title())
            && !title.trim().is_empty()
        {
            return format!("Fyre GPUI Showcase — {title}");
        }
        if let Some(route) = find_route(&self.current_path) {
            format!("Fyre GPUI Showcase — {}", route.title)
        } else {
            format!("Fyre GPUI Showcase — {}", self.current_path)
        }
    }

    /// Pushes live GPUI window viewport dimensions and display scale factor into `FyreEngine`.
    pub fn sync_window_viewport(&mut self, width: f64, height: f64, scale: f64) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let refresh = self.engine.host().client_profile().refresh_rate.unwrap_or(60);
        self.engine.set_viewport(
            self.tab_id,
            fyre_bridge::FyreViewportMetrics {
                width,
                height,
                scale_factor: scale,
                refresh_rate_hz: f64::from(refresh),
            },
        );
        self.engine.set_css_env(self.tab_id, FyreCssEnv::default());
        let mut profile = self.engine.host().client_profile().clone();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (nw, nh) = (width.round() as u32, height.round() as u32);
        if profile.width != nw || profile.height != nh || (profile.scale - scale).abs() > 0.01 {
            profile.width = nw;
            profile.height = nh;
            profile.scale = scale;
            self.engine.set_client_profile(profile);
        }
    }

    /// Synchronizes OS dark/light appearance changes into `FyreEngine` without polluting history.
    pub fn sync_window_appearance(&mut self, scheme: FyreColorScheme) {
        if self.engine.host().client_profile().color_scheme != scheme {
            self.engine.set_color_scheme(scheme);
            self.engine.reload(self.tab_id);
        }
    }

    /// Switches the active desktop GPU / OS profile preset (`metal`, `vulkan`, `dx12`).
    pub fn apply_desktop_preset(&mut self, preset: &str) {
        let current_scheme = self.engine.host().client_profile().color_scheme;
        let mut profile = match preset {
            "vulkan" => gpui_linux_vulkan_profile(),
            "dx12" => gpui_windows_dx12_profile(),
            _ => gpui_macos_profile(),
        };
        profile.color_scheme = current_scheme;
        self.engine.set_client_profile(profile);
        self.engine.reload(self.tab_id);
    }

    /// Toggles dark / light color scheme live across `Accept`, VSS `@media`, and GPUI palette.
    pub fn toggle_color_scheme(&mut self) {
        let next = match self.engine.host().client_profile().color_scheme {
            FyreColorScheme::Dark => FyreColorScheme::Light,
            FyreColorScheme::Light => FyreColorScheme::Dark,
        };
        self.engine.set_color_scheme(next);
        self.engine.reload(self.tab_id);
    }

    /// Handles a user DOM input event dispatched from GPUI, driving interactive showcase state
    /// and incremental `RenderOp` diffs.
    pub fn handle_input(&mut self, event: FyreInputEvent) {
        // Resolve the VML `id` attribute of the targeted node before dispatching.
        let target_node_id = match &event {
            FyreInputEvent::Activate { node_id }
            | FyreInputEvent::EditControl { node_id, .. }
            | FyreInputEvent::CustomEvent { node_id, .. } => Some(*node_id),
            _ => None,
        };
        let element_dom_id = target_node_id.and_then(|nid| {
            self.engine
                .session(self.tab_id)
                .and_then(|s| s.store.get(nid))
                .and_then(|n| n.attr("id").map(str::to_owned))
        });

        let accepted = self.engine.dispatch_input(self.tab_id, event.clone());
        if !accepted {
            return;
        }

        let Some(dom_id) = element_dom_id else {
            return;
        };

        match (&event, dom_id.as_str()) {
            // ---- Route 1: /counter (incremental RenderOp diffs!) ----
            (FyreInputEvent::Activate { .. }, "btn-inc") => {
                self.bump_counter(1, "Dispatched Activate → incremental SetText (+1)");
            }
            (FyreInputEvent::Activate { .. }, "btn-dec") => {
                self.bump_counter(-1, "Dispatched Activate → incremental SetText (-1)");
            }
            (FyreInputEvent::Activate { .. }, "btn-inc10") => {
                self.bump_counter(10, "Dispatched Activate → incremental SetText (+10 burst)");
            }
            (FyreInputEvent::Activate { .. }, "btn-reset") => {
                if let Ok(mut st) = self.state.lock() {
                    st.counter = 0;
                    st.last_action = "Counter reset via incremental RenderOp::SetText".to_owned();
                }
                self.emit_counter_diff();
            }

            // ---- Route 2: /desktop-native presets ----
            (FyreInputEvent::Activate { .. }, "preset-metal") => self.apply_desktop_preset("metal"),
            (FyreInputEvent::Activate { .. }, "preset-vulkan") => self.apply_desktop_preset("vulkan"),
            (FyreInputEvent::Activate { .. }, "preset-dx12") => self.apply_desktop_preset("dx12"),
            (FyreInputEvent::Activate { .. }, "preset-toggle-theme") => self.toggle_color_scheme(),

            // ---- Route 5: /buttons ----
            (FyreInputEvent::Activate { .. }, id)
                if id.starts_with("btn-") && id.ends_with("-demo") =>
            {
                let msg = format!("Clicked <Button id=\"{id}\"> via native GPUI on_click");
                if let Ok(mut st) = self.state.lock() {
                    st.last_action.clone_from(&msg);
                }
                if let Some(status_nid) = self.find_text_target_node("button-last-action") {
                    self.emit_incremental_ops(vec![RenderOp::SetText {
                        node_id: status_nid,
                        text: msg,
                    }]);
                }
            }

            // ---- Route 6 & 9: /forms and /collections (incremental unidirectional updates — NEVER reload!) ----
            (FyreInputEvent::EditControl { node_id, state: ctrl, edit_revision }, id) => {
                let mut ops: Vec<RenderOp> = vec![RenderOp::SetControlState {
                    node_id: *node_id,
                    state: ctrl.clone(),
                    acknowledged_edit_revision: *edit_revision,
                }];
                let mut radio_selected: Option<&'static str> = None;
                let mut new_blur_pct: Option<i64> = None;

                if let Ok(mut st) = self.state.lock() {
                    match (id, ctrl) {
                        ("form-name", FyreControlState::Text { value: t, .. }) => {
                            st.name_input.clone_from(t);
                        }
                        ("form-secret", FyreControlState::Text { value: t, .. }) => {
                            st.password_input.clone_from(t);
                        }
                        ("form-notes", FyreControlState::Text { value: t, .. }) => {
                            st.notes_input.clone_from(t);
                        }
                        ("form-checkbox", FyreControlState::Checked(v)) => {
                            st.checkbox_notifications = *v;
                        }
                        ("form-toggle", FyreControlState::Checked(v)) => {
                            st.toggle_metal_sync = *v;
                        }
                        ("form-switch", FyreControlState::Checked(v)) => {
                            st.switch_gpu_vsync = *v;
                        }
                        ("form-radio-high", FyreControlState::Checked(true)) => {
                            st.radio_quality = "high".to_owned();
                            radio_selected = Some("high");
                        }
                        ("form-radio-ultra", FyreControlState::Checked(true)) => {
                            st.radio_quality = "ultra".to_owned();
                            radio_selected = Some("ultra");
                        }
                        ("form-slider", FyreControlState::Numeric { value: v, .. }) => {
                            st.slider_blur = v.clamp(0.0, 1.0);
                            new_blur_pct = Some((st.slider_blur * 100.0).round() as i64);
                        }
                        ("form-stepper", FyreControlState::Numeric { value: v, .. }) => {
                            #[allow(clippy::cast_possible_truncation)]
                            {
                                st.stepper_columns = (v.round() as i64).clamp(1, 8);
                            }
                        }
                        ("form-picker", FyreControlState::Selection(vals)) => {
                            if let Some(v) = vals.first() {
                                st.picker_backend.clone_from(v);
                            }
                        }
                        ("collections-tabs", FyreControlState::Selection(vals)) => {
                            if let Some(raw) = vals.first() {
                                let idx = raw.parse::<usize>().ok().or_else(|| {
                                    if raw.contains("UniformList") {
                                        Some(1)
                                    } else if raw.contains("Table") {
                                        Some(0)
                                    } else {
                                        None
                                    }
                                });
                                if let Some(i) = idx {
                                    st.active_tab = i;
                                    ops[0] = RenderOp::SetControlState {
                                        node_id: *node_id,
                                        state: FyreControlState::single_selection(i.to_string()),
                                        acknowledged_edit_revision: *edit_revision,
                                    };
                                }
                            }
                        }
                        ("collections-disclosure", FyreControlState::Checked(v)) => {
                            st.disclosure_expanded = *v;
                        }
                        _ => {}
                    }
                }

                // Enforce mutually exclusive sibling radio group incrementally.
                if let Some(selected_q) = radio_selected {
                    if let Some(high_id) = self.find_node_by_dom_id("form-radio-high") {
                        ops.push(RenderOp::SetControlState {
                            node_id: high_id,
                            state: FyreControlState::Checked(selected_q == "high"),
                            acknowledged_edit_revision: 0,
                        });
                    }
                    if let Some(ultra_id) = self.find_node_by_dom_id("form-radio-ultra") {
                        ops.push(RenderOp::SetControlState {
                            node_id: ultra_id,
                            state: FyreControlState::Checked(selected_q == "ultra"),
                            acknowledged_edit_revision: 0,
                        });
                    }
                    if let Some(lbl_id) = self.find_text_target_node("form-radio-status") {
                        ops.push(RenderOp::SetText {
                            node_id: lbl_id,
                            text: format!("Active quality: {selected_q}"),
                        });
                    }
                }

                if let Some(pct) = new_blur_pct
                    && let Some(lbl_id) = self.find_text_target_node("form-blur-label")
                {
                    ops.push(RenderOp::SetText {
                        node_id: lbl_id,
                        text: format!("Surface Blur ({pct}%)"),
                    });
                }

                self.emit_incremental_ops(ops);
            }

            // ---- Route 7: /indicators (incremental updates) ----
            (FyreInputEvent::Activate { .. }, "btn-progress-step") => {
                let next_val = if let Ok(mut st) = self.state.lock() {
                    st.progress_value = (st.progress_value + 0.1).min(1.0);
                    st.progress_value
                } else {
                    0.0
                };
                self.emit_indicator_diff(next_val);
            }
            (FyreInputEvent::Activate { .. }, "btn-progress-reset") => {
                if let Ok(mut st) = self.state.lock() {
                    st.progress_value = 0.0;
                }
                self.emit_indicator_diff(0.0);
            }

            // ---- Route 11: /animations (incremental diff triggers smooth GPUI with_animation!) ----
            (FyreInputEvent::Activate { .. }, "btn-anim-toggle") => {
                let expanded = if let Ok(mut st) = self.state.lock() {
                    st.animation_expanded = !st.animation_expanded;
                    st.animation_expanded
                } else {
                    false
                };
                let mut ops = Vec::new();
                if let Some(target_id) = self.find_node_by_dom_id("anim-target") {
                    let next_style = if expanded {
                        ".w(360) .h(76) .bg(#ff5a1f) .rounded(16) .p(14) .shadow_lg()"
                    } else {
                        ".w(200) .h(52) .bg(#38bdf8) .rounded(8) .p(10) .shadow_sm()"
                    };
                    ops.push(RenderOp::SetAttribute {
                        node_id: target_id,
                        name: "style".to_owned(),
                        value: next_style.to_owned(),
                    });
                }
                if let Some(lbl_id) = self.find_text_target_node("anim-target-label") {
                    ops.push(RenderOp::SetText {
                        node_id: lbl_id,
                        text: if expanded {
                            "Expanded GPU Surface (360×76)".to_owned()
                        } else {
                            "Compact Surface (200×52)".to_owned()
                        },
                    });
                }
                if !ops.is_empty() {
                    self.emit_incremental_ops(ops);
                }
            }
            (FyreInputEvent::Activate { .. }, "btn-toggle-reduced-motion") => {
                let next_rm = !self.engine.host().client_profile().reduced_motion;
                self.engine.set_reduced_motion(next_rm);
                if let Some(rm_id) = self.find_text_target_node("anim-rm-label") {
                    let txt = if next_rm {
                        "Reduced Motion ACTIVE (instant snap, 0ms transition)"
                    } else {
                        "Full Motion enabled (smooth GPUI transitions)"
                    };
                    self.emit_incremental_ops(vec![RenderOp::SetText {
                        node_id: rm_id,
                        text: txt.to_owned(),
                    }]);
                }
            }

            // ---- Route 13: /navigation ----
            (FyreInputEvent::Activate { .. }, "nav-push-detail1") => {
                self.navigate("/navigation/detail-1");
            }
            (FyreInputEvent::Activate { .. }, "nav-push-detail2") => {
                self.navigate("/navigation/detail-2");
            }
            (FyreInputEvent::Activate { .. }, "nav-go-back") => {
                let _ = self.go_back();
            }
            (FyreInputEvent::Activate { .. }, "nav-pop-root") => {
                let _ = self.engine.pop_to_root(self.tab_id);
                if let Some(url) = self.session().and_then(|s| s.navigation.current_url()) {
                    self.current_path = url.to_owned();
                }
            }
            (FyreInputEvent::Activate { .. }, "nav-open-sheet") => {
                let vml = route_navigation_detail(1);
                self.engine.load_vml_with_hint(
                    self.tab_id,
                    "/navigation/sheet",
                    &vml,
                    FyrePresentationHint::Sheet,
                );
                self.sync_current_path();
            }
            (FyreInputEvent::Activate { .. }, "nav-open-cover") => {
                let vml = route_navigation_detail(2);
                self.engine.load_vml_with_hint(
                    self.tab_id,
                    "/navigation/cover",
                    &vml,
                    FyrePresentationHint::FullScreenCover,
                );
                self.sync_current_path();
            }
            (FyreInputEvent::Activate { .. }, "dlg-alert") => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Alert("Fyre GPUI alert queued cleanly in FIFO order.".to_owned()),
                );
                self.engine.pump_events();
            }
            (FyreInputEvent::Activate { .. }, "dlg-confirm") => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Confirm("Confirm applying GPU compositor settings?".to_owned()),
                );
                self.engine.pump_events();
            }
            (FyreInputEvent::Activate { .. }, "dlg-prompt") => {
                self.engine.host_mut().request_dialog(
                    self.tab_id,
                    FyreDialogKind::Prompt {
                        message: "Enter a custom Fyre session label:".to_owned(),
                        default_text: "metal-session-1".to_owned(),
                    },
                );
                self.engine.pump_events();
            }

            // ---- Route 14: /lifecycle ----
            (FyreInputEvent::Activate { .. }, "lc-disconnect") => {
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status = "Simulated Disconnected (Overlay template active)".to_owned();
                }
                self.engine.host_mut().simulate_connection_state(
                    self.tab_id,
                    FyreConnectionState::Disconnected {
                        reason: Some("Simulated WebSocket drop (Tier 1 overlay)".to_owned()),
                    },
                );
                self.engine.pump_events();
            }
            (FyreInputEvent::Activate { .. }, "lc-error-503") => {
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status = "Simulated HTTP 503 (Replace template active)".to_owned();
                }
                self.engine.host_mut().simulate_connection_state(
                    self.tab_id,
                    FyreConnectionState::Error {
                        status_code: Some(503),
                        message: "Upstream gateway returned 503 Service Unavailable".to_owned(),
                        failed_url: Some("/lifecycle".to_owned()),
                    },
                );
                self.engine.pump_events();
            }
            (FyreInputEvent::Activate { .. }, "lc-online") => {
                if let Ok(mut st) = self.state.lock() {
                    st.lifecycle_status = "Online · Connected".to_owned();
                }
                self.engine
                    .host_mut()
                    .simulate_connection_state(self.tab_id, FyreConnectionState::Connected);
                self.engine.pump_events();
            }

            // ---- Route 16: /benchmark (200-op incremental RenderOp burst) ----
            (FyreInputEvent::Activate { .. }, "btn-run-bench") => {
                self.run_benchmark_burst();
            }

            _ => {}
        }
    }

    /// Responds to a FIFO dialog and updates the `/navigation` status readout.
    pub fn respond_dialog(&mut self, request_id: u64, response: FyreDialogResponse) {
        let summary = match &response {
            FyreDialogResponse::Accepted(Some(txt)) => format!("Dialog #{request_id} accepted: \"{txt}\""),
            FyreDialogResponse::Accepted(None) => format!("Dialog #{request_id} accepted (OK)"),
            FyreDialogResponse::Dismissed => format!("Dialog #{request_id} cancelled/dismissed"),
        };
        let _ = self.engine.respond_dialog(self.tab_id, request_id, response);
        if let Ok(mut st) = self.state.lock() {
            st.dialog_status.clone_from(&summary);
        }
        if self.current_path == "/navigation"
            && let Some(st_id) = self.find_text_target_node("dlg-status")
        {
            self.emit_incremental_ops(vec![RenderOp::SetText { node_id: st_id, text: summary }]);
        }
    }

    /// Executes a live 200-operation incremental `RenderOp` diff burst on `/benchmark`.
    pub fn run_benchmark_burst(&mut self) -> (f64, usize) {
        let cell_ids: Vec<(usize, FyreNodeId, FyreNodeId)> = (0..8)
            .filter_map(|i| {
                let dom_id = format!("bench-cell-{i}");
                let el_id = self.find_node_by_dom_id(&dom_id)?;
                let txt_id = self.find_text_target_node(&dom_id).unwrap_or(el_id);
                Some((i, el_id, txt_id))
            })
            .collect();
        if cell_ids.is_empty() {
            return (0.0, 0);
        }

        let mut ops = Vec::with_capacity(200);
        for step in 0..200usize {
            let (cell_idx, el_id, txt_id) = cell_ids[step % cell_ids.len()];
            if step % 2 == 0 {
                ops.push(RenderOp::SetText {
                    node_id: txt_id,
                    text: format!("Cell {cell_idx:02} · op #{:03}", step + 1),
                });
            } else {
                ops.push(RenderOp::SetAttribute {
                    node_id: el_id,
                    name: "data-op".to_owned(),
                    value: (step + 1).to_string(),
                });
            }
        }
        let op_count = ops.len();
        let t0 = Instant::now();
        self.emit_incremental_ops(ops);
        let elapsed_us = t0.elapsed().as_secs_f64() * 1_000_000.0;

        if let Ok(mut st) = self.state.lock() {
            st.bench_last_us = elapsed_us;
            st.bench_ops_applied += op_count;
        }
        if let Some(lat_id) = self.find_text_target_node("bench-latency") {
            let total = self.state.lock().map(|s| s.bench_ops_applied).unwrap_or(op_count);
            let mut update_ops = vec![RenderOp::SetText {
                node_id: lat_id,
                text: format!("{elapsed_us:.1} µs"),
            }];
            if let Some(ops_id) = self.find_text_target_node("bench-ops") {
                update_ops.push(RenderOp::SetText {
                    node_id: ops_id,
                    text: format!("Total benchmark ops applied: {total}"),
                });
            }
            self.emit_incremental_ops(update_ops);
        }
        (elapsed_us, op_count)
    }

    fn emit_indicator_diff(&mut self, value: f64) {
        let pct = (value * 100.0).round() as i64;
        let val_str = format!("{value:.2}");
        let mut ops = Vec::new();
        if let Some(p_id) = self.find_node_by_dom_id("indicator-progress") {
            ops.push(RenderOp::SetAttribute {
                node_id: p_id,
                name: "value".to_owned(),
                value: val_str.clone(),
            });
            ops.push(RenderOp::SetAttribute {
                node_id: p_id,
                name: "aria-valuenow".to_owned(),
                value: pct.to_string(),
            });
        }
        if let Some(g_id) = self.find_node_by_dom_id("indicator-gauge") {
            ops.push(RenderOp::SetAttribute {
                node_id: g_id,
                name: "value".to_owned(),
                value: val_str,
            });
        }
        if let Some(h_id) = self.find_text_target_node("indicator-heading") {
            ops.push(RenderOp::SetText {
                node_id: h_id,
                text: format!("Shader Pipeline Warmup ({pct}%)"),
            });
        }
        if let Some(s_id) = self.find_text_target_node("indicator-live-status") {
            ops.push(RenderOp::SetText {
                node_id: s_id,
                text: format!("Live status: {pct}% compiled (hover for tooltip)"),
            });
        }
        if !ops.is_empty() {
            self.emit_incremental_ops(ops);
        }
    }

    fn bump_counter(&mut self, delta: i64, reason: &str) {
        if let Ok(mut st) = self.state.lock() {
            st.counter += delta;
            st.last_action = reason.to_owned();
        }
        self.emit_counter_diff();
    }

    fn emit_counter_diff(&mut self) {
        let (count, status) = self
            .state
            .lock()
            .map(|s| (s.counter, s.last_action.clone()))
            .unwrap_or((0, String::new()));
        let mut ops = Vec::new();
        if let Some(val_id) = self.find_text_target_node("counter-value") {
            ops.push(RenderOp::SetText { node_id: val_id, text: count.to_string() });
        }
        if let Some(st_id) = self.find_text_target_node("counter-status") {
            ops.push(RenderOp::SetText { node_id: st_id, text: status });
        }
        if !ops.is_empty() {
            self.emit_incremental_ops(ops);
        }
    }

    fn emit_incremental_ops(&mut self, ops: Vec<RenderOp>) {
        let _ = self.engine.host_mut().emit_ops(self.tab_id, ops);
        self.engine.pump_events();
    }

    fn find_node_by_dom_id(&self, dom_id: &str) -> Option<FyreNodeId> {
        let store = &self.engine.session(self.tab_id)?.store;
        store
            .nodes()
            .values()
            .find(|n| n.attr("id") == Some(dom_id))
            .map(|n| n.id)
    }

    /// Resolves the target node ID for `RenderOp::SetText` on an element `id="..."` — returning
    /// its first `FyreNodeKind::Text` child if present so both `crane-mock` and `FyreNodeStore`
    /// update the exact rendered text node in place.
    fn find_text_target_node(&self, dom_id: &str) -> Option<FyreNodeId> {
        let store = &self.engine.session(self.tab_id)?.store;
        let el = store.nodes().values().find(|n| n.attr("id") == Some(dom_id))?;
        for &cid in &el.child_ids {
            if let Some(child) = store.get(cid)
                && child.kind == fyre_bridge::FyreNodeKind::Text
            {
                return Some(cid);
            }
        }
        Some(el.id)
    }

    /// Returns the raw source text for the active Source Inspector tab (`VML`, `gpui.vss`, `tokens.vss`).
    #[must_use]
    pub fn active_inspector_source(&self) -> String {
        match self.inspector_tab {
            InspectorTab::Vml => self.current_vml_source(),
            InspectorTab::GpuiVss => GPUI_VSS.to_owned(),
            InspectorTab::TokensVss => TOKENS_VSS.to_owned(),
        }
    }

    /// Returns the live VML source document for `self.current_path`.
    #[must_use]
    pub fn current_vml_source(&self) -> String {
        let st = self.state.lock().map(|s| s.clone()).unwrap_or_default();
        let profile = self.engine.host().client_profile().clone();
        let accept = self
            .engine
            .host()
            .query_last_accept_header()
            .unwrap_or_else(|| profile.accept_header());
        render_route_vml(&self.current_path, &st, &profile, &accept)
    }

    /// Copies the active Source Inspector tab text into `fyre.clipboard` capability.
    pub fn copy_active_source_via_capability(&mut self) -> Result<String, String> {
        let src = self.active_inspector_source();
        let mut payload = String::from("{\"text\":");
        write_json_string(&mut payload, &src);
        payload.push('}');
        let res = self.engine.invoke_capability(CAP_CLIPBOARD, "write", &payload);
        if res.is_ok() {
            self.status_banner = Some(format!(
                "Copied {} ({} bytes) via {CAP_CLIPBOARD}",
                self.inspector_tab.label(),
                src.len()
            ));
        }
        res
    }

    /// Sweeps all 16 canonical showcase routes headlessly, asserting 0 unexpected diagnostics on
    /// routes 1..14 & 16 and non-empty rendered node trees on every route (`SPEC.md` §12.2).
    pub fn verify_all_16_routes(&mut self) -> ShowcaseVerificationReport {
        let mut results = Vec::with_capacity(SHOWCASE_ROUTES.len());
        for route in &SHOWCASE_ROUTES {
            self.engine.diagnostics_mut().clear();
            self.navigate(route.path);

            // Also run modifier resolution over every node in the committed store to validate
            // all VSS + inline modifiers and attribute sanitization headlessly!
            struct NodeCheckItem {
                id: FyreNodeId,
                tag: String,
                styles: Vec<String>,
                inline: Option<String>,
                attrs: std::collections::BTreeMap<String, String>,
            }
            let node_data: Vec<NodeCheckItem> = self
                .session()
                .map(|s| {
                    s.store
                        .nodes()
                        .values()
                        .filter(|n| {
                            n.kind == fyre_bridge::FyreNodeKind::Element
                                && !fyre_bridge::is_reserved_envelope_tag(&n.tag)
                                && n.tag != "html"
                                && n.tag != "vml"
                        })
                        .map(|n| NodeCheckItem {
                            id: n.id,
                            tag: n.tag.clone(),
                            styles: n.resolved_styles.clone(),
                            inline: n.inline_style.clone(),
                            attrs: n.attributes.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default();

            let node_count = self.session().map(|s| s.store.len()).unwrap_or(0);
            for item in node_data {
                let _ = self.engine.resolve_node_style(
                    item.id,
                    &item.tag,
                    &item.styles,
                    item.inline.as_deref(),
                    &item.attrs,
                );
                let reg = self.engine.registry();
                let lookup = reg
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .lookup(&item.tag);
                match lookup {
                    fyre_gpui::TagLookupResult::Unknown => {
                        self.engine.diagnostics_mut().record(
                            fyre_bridge::FyreDiagnostic::warning(
                                fyre_bridge::diag_codes::TAG_UNKNOWN,
                                format!("Unknown tag <{}>", item.tag),
                            )
                            .with_node(item.id),
                        );
                    }
                    fyre_gpui::TagLookupResult::CasingMismatch { suggestion } => {
                        self.engine.diagnostics_mut().record(
                            fyre_bridge::FyreDiagnostic::warning(
                                fyre_bridge::diag_codes::TAG_CASING,
                                format!("Casing mismatch <{}> -> <{suggestion}>", item.tag),
                            )
                            .with_node(item.id),
                        );
                    }
                    fyre_gpui::TagLookupResult::Found => {}
                }
            }

            let diags = self.engine.diagnostics().len();
            let passed = if route.intentional_diagnostics {
                node_count > 0 && diags > 0
            } else {
                node_count > 0 && diags == 0
            };
            results.push(RouteCheckResult {
                path: route.path,
                title: route.title,
                node_count,
                diagnostics_count: diags,
                intentional_diagnostics: route.intentional_diagnostics,
                passed,
            });
        }
        ShowcaseVerificationReport { results }
    }
}

fn register_all_showcase_routes(host: &mut LocalVmlMockHost, state: &Arc<Mutex<ShowcaseState>>) {
    let paths = [
        "/counter",
        "/desktop-native",
        "/device-native",
        "/vss",
        "/typography",
        "/buttons",
        "/forms",
        "/indicators",
        "/layout",
        "/collections",
        "/graphics",
        "/animations",
        "/media",
        "/navigation",
        "/navigation/detail-1",
        "/navigation/detail-2",
        "/lifecycle",
        "/resiliency",
        "/benchmark",
    ];
    for path in paths {
        let state_arc = Arc::clone(state);
        let route_key = path.to_owned();
        host.register_route(path, move |profile: &FyreClientProfile, accept_header: &str| {
            let st = state_arc.lock().map(|s| s.clone()).unwrap_or_default();
            let effective_accept = if accept_header.is_empty() {
                profile.accept_header()
            } else {
                accept_header.to_owned()
            };
            let vml = render_route_vml(&route_key, &st, profile, &effective_accept);
            FyreRouteResponse::vml_for_dialect(FYRE_DIALECT, vml)
        });
    }
}

fn render_route_vml(
    path: &str,
    state: &ShowcaseState,
    profile: &FyreClientProfile,
    accept_header: &str,
) -> String {
    match path {
        "/counter" => route_counter(state),
        "/desktop-native" | "/device-native" => route_desktop_native(profile, accept_header),
        "/vss" => route_vss(),
        "/typography" => route_typography(),
        "/buttons" => route_buttons(state),
        "/forms" => route_forms(state),
        "/indicators" => route_indicators(state),
        "/layout" => route_layout(),
        "/collections" => route_collections(state),
        "/graphics" => route_graphics(),
        "/animations" => route_animations(state, profile.reduced_motion),
        "/media" => route_media(),
        "/navigation" => route_navigation(state),
        "/navigation/detail-1" => route_navigation_detail(1),
        "/navigation/detail-2" => route_navigation_detail(2),
        "/lifecycle" => route_lifecycle(state),
        "/resiliency" => route_resiliency(),
        "/benchmark" => route_benchmark(state),
        _ => fixtures::route_counter(state),
    }
}

/// Tokenizes a single line of VML or VSS source into highlighted spans for the Source Inspector.
#[must_use]
pub fn highlight_source_line(line: &str, tab: InspectorTab) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("/*") || trimmed.starts_with('*') || trimmed.starts_with("<!--") {
        return vec![HighlightSpan { kind: HighlightTokenKind::Comment, text: line.to_owned() }];
    }
    match tab {
        InspectorTab::Vml => highlight_vml_line(line),
        InspectorTab::GpuiVss | InspectorTab::TokensVss => highlight_vss_line(line),
    }
}

fn highlight_vml_line(line: &str) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut plain_start = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if i > plain_start {
                out.push(HighlightSpan {
                    kind: HighlightTokenKind::Plain,
                    text: line[plain_start..i].to_owned(),
                });
            }
            let tag_start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != b'>' && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push(HighlightSpan {
                kind: HighlightTokenKind::Tag,
                text: line[tag_start..i].to_owned(),
            });
            while i < bytes.len() && bytes[i] != b'>' {
                if bytes[i] == b'"' {
                    let s0 = i;
                    i += 1;
                    while i < bytes.len() && bytes[i] != b'"' {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    out.push(HighlightSpan {
                        kind: HighlightTokenKind::StringLit,
                        text: line[s0..i].to_owned(),
                    });
                } else if bytes[i].is_ascii_alphabetic() || bytes[i] == b'-' {
                    let a0 = i;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-')
                    {
                        i += 1;
                    }
                    out.push(HighlightSpan {
                        kind: HighlightTokenKind::Attribute,
                        text: line[a0..i].to_owned(),
                    });
                } else {
                    let p0 = i;
                    let step = line[p0..].chars().next().map_or(1, char::len_utf8);
                    i += step;
                    out.push(HighlightSpan {
                        kind: HighlightTokenKind::Plain,
                        text: line[p0..i].to_owned(),
                    });
                }
            }
            if i < bytes.len() && bytes[i] == b'>' {
                out.push(HighlightSpan { kind: HighlightTokenKind::Tag, text: ">".to_owned() });
                i += 1;
            }
            plain_start = i;
        } else {
            i += 1;
        }
    }
    if plain_start < bytes.len() {
        out.push(HighlightSpan {
            kind: HighlightTokenKind::Plain,
            text: line[plain_start..].to_owned(),
        });
    }
    if out.is_empty() {
        out.push(HighlightSpan { kind: HighlightTokenKind::Plain, text: " ".to_owned() });
    }
    out
}

fn highlight_vss_line(line: &str) -> Vec<HighlightSpan> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('@') || trimmed.starts_with("reset;") {
        return vec![HighlightSpan { kind: HighlightTokenKind::Keyword, text: line.to_owned() }];
    }
    if trimmed.starts_with('.') && trimmed.contains('(') {
        return vec![HighlightSpan { kind: HighlightTokenKind::Modifier, text: line.to_owned() }];
    }
    if trimmed.starts_with("--")
        && let Some(colon) = line.find(':')
    {
        return vec![
            HighlightSpan {
                kind: HighlightTokenKind::Attribute,
                text: line[..colon].to_owned(),
            },
            HighlightSpan {
                kind: HighlightTokenKind::StringLit,
                text: line[colon..].to_owned(),
            },
        ];
    }
    if trimmed.is_empty() {
        return vec![HighlightSpan { kind: HighlightTokenKind::Plain, text: " ".to_owned() }];
    }
    vec![HighlightSpan { kind: HighlightTokenKind::Plain, text: line.to_owned() }]
}

/// Returns the canonical dialect identifier (`gpui`) for UI display.
#[must_use]
pub const fn showcase_dialect() -> &'static str {
    FYRE_DIALECT
}
