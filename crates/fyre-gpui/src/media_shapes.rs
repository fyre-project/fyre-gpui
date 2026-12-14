//! GPU-painted indicators, vector graphics, radial gauges, GPUI-animated spinners,
//! real pixel `<Image>` / `<AsyncImage>` surfaces, and full-color polychrome `<Svg>` rendering.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;
use std::time::Duration;

use fyre_bridge::{FyreDiagnostic, GeometrySnapshot, UrlContext};
use gpui::{
    Animation, AnimationExt, AnyElement, Bounds, ElementId, FontWeight, Hsla, IntoElement,
    ObjectFit, ParentElement, PathBuilder, Pixels, Point, Rgba, SharedString, Styled, StyledImage,
    canvas, div, fill, img, point, px, relative, svg,
};

use crate::media::{AsyncImagePhase, FyreImageLoader};
use crate::modifiers::{GpuiResolvedStyle, parse_color_str};
use crate::renderer::{GpuiThemePalette, attach_geometry_probe_to, bounds_to_rect};
use crate::safe_attributes::SafeAttributes;
use crate::store::FyreNode;

/// Builds a circular arc stroke path centered at `(cx, cy)` with radius `r`, sweeping from
/// `start_angle` to `end_angle` (in radians, standard screen coords: 0 = right, +PI/2 = down).
fn build_arc_path(
    cx: f32,
    cy: f32,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    stroke_width: f32,
) -> Option<gpui::Path<Pixels>> {
    if radius <= 1.0 || sweep_rad.abs() < 0.01 {
        return None;
    }
    let segments = ((sweep_rad.abs() / 0.14).ceil() as usize).clamp(4, 64);
    let mut builder = PathBuilder::stroke(px(stroke_width));
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let angle = start_rad + sweep_rad * t;
        let pt = point(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()));
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.build().ok()
}

/// Renders indicators, graphics, vector shapes, `<Image>`, and `<Svg>` elements.
#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_media_and_shape_leaf(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    node_text: &str,
    my_z: i64,
    geometry: &Arc<GeometrySnapshot>,
    image_loader: &Arc<FyreImageLoader>,
    palette: GpuiThemePalette,
    reduced_motion: bool,
    attr_diags: &mut Vec<FyreDiagnostic>,
) -> AnyElement {
    match node.tag.as_str() {
        "ProgressView" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 100.0, attr_diags);
            let total = SafeAttributes::non_negative_f64(
                node.id,
                "total",
                node.attr("total"),
                max_v,
                attr_diags,
            )
            .max(min_v + 0.001);
            let value = SafeAttributes::finite_f64(
                node.id,
                "value",
                node.attr("value").or_else(|| node.attr("aria-valuenow")),
                0.0,
                attr_diags,
            )
            .clamp(min_v, total);
            let pct = ((value - min_v) / (total - min_v)).clamp(0.0, 1.0);
            #[allow(clippy::cast_possible_truncation)]
            let pct_f32 = pct as f32;
            let label = node
                .attr("label")
                .or(node.aria.label.as_deref())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{:.0}%", pct * 100.0));
            let value_display = node
                .aria
                .value_text
                .clone()
                .unwrap_or_else(|| format!("{:.0}%", pct * 100.0));
            let mut el = div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .w_full()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .justify_between()
                        .text_size(px(12.0))
                        .text_color(palette.text_muted)
                        .child(if node_text.is_empty() {
                            label.clone()
                        } else {
                            node_text.to_owned()
                        })
                        .child(value_display),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(8.0))
                        .bg(palette.surface_alt)
                        .rounded_full()
                        .overflow_hidden()
                        .child(div().h_full().w(relative(pct_f32)).bg(palette.accent)),
                );
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, node.id, my_z, Some(label), Arc::clone(geometry))
                .into_any_element()
        }
        "Gauge" => {
            let (min_v, max_v) =
                SafeAttributes::closed_range(node.id, &node.attributes, 0.0, 1.0, attr_diags);
            let total = SafeAttributes::non_negative_f64(
                node.id,
                "total",
                node.attr("total"),
                max_v,
                attr_diags,
            )
            .max(min_v + 0.001);
            let value = SafeAttributes::finite_f64(
                node.id,
                "value",
                node.attr("value").or_else(|| node.attr("aria-valuenow")),
                0.0,
                attr_diags,
            )
            .clamp(min_v, total);
            let pct = ((value - min_v) / (total - min_v)).clamp(0.0, 1.0);
            #[allow(clippy::cast_possible_truncation)]
            let pct_f32 = pct as f32;
            let label = node
                .attr("label")
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    if node_text.is_empty() {
                        "Gauge".to_owned()
                    } else {
                        node_text.to_owned()
                    }
                });
            let track_col = palette.border;
            let fill_col = palette.accent;
            let nid = node.id;
            let geo_arc = Arc::clone(geometry);
            let lbl_for_geo = label.clone();

            // Real radial 240° arc gauge painted via `gpui::canvas` + `PathBuilder::stroke`.
            let dial = div()
                .relative()
                .size(px(80.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    canvas(
                        move |bounds: Bounds<Pixels>, _w, _cx| {
                            geo_arc.update_node(
                                nid,
                                bounds_to_rect(bounds),
                                true,
                                my_z,
                                None,
                                Some(&lbl_for_geo),
                            );
                            bounds
                        },
                        move |bounds: Bounds<Pixels>, _pre, window, _cx| {
                            let w = f32::from(bounds.size.width);
                            let h = f32::from(bounds.size.height);
                            let cx = f32::from(bounds.origin.x) + w * 0.5;
                            let cy = f32::from(bounds.origin.y) + h * 0.5;
                            let r = (w.min(h) * 0.5 - 7.0).max(6.0);
                            // 240° arc from 150° (bottom-left) clockwise to 390° (bottom-right).
                            let start = 150.0_f32.to_radians();
                            let total_sweep = 240.0_f32.to_radians();
                            if let Some(bg_arc) = build_arc_path(cx, cy, r, start, total_sweep, 7.0)
                            {
                                window.paint_path(bg_arc, track_col);
                            }
                            if pct_f32 > 0.005
                                && let Some(fg_arc) =
                                    build_arc_path(cx, cy, r, start, total_sweep * pct_f32, 7.0)
                            {
                                window.paint_path(fg_arc, fill_col);
                            }
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(palette.text_primary)
                        .child(format!("{:.0}%", pct * 100.0)),
                );

            let mut el = div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .px(px(10.0))
                .py(px(6.0))
                .child(dial)
                .child(div().text_size(px(11.0)).text_color(palette.text_muted).child(label));
            el = style.apply_to_div(el);
            el.into_any_element()
        }
        "Spinner" => {
            let label = node.attr("label").unwrap_or("Loading...").to_owned();
            let active = SafeAttributes::explicit_bool(&node.attributes, "active", true);
            let spin_size = SafeAttributes::non_negative_f64(
                node.id,
                "size",
                node.attr("size"),
                18.0,
                attr_diags,
            )
            .clamp(12.0, 64.0) as f32;
            let accent = palette.accent;
            let track = palette.border;
            let nid = node.id;

            let paint_ring = move |angle_offset: f32| {
                canvas(
                    |bounds: Bounds<Pixels>, _w, _cx| bounds,
                    move |bounds: Bounds<Pixels>, _pre, window, _cx| {
                        let w = f32::from(bounds.size.width);
                        let h = f32::from(bounds.size.height);
                        let cx = f32::from(bounds.origin.x) + w * 0.5;
                        let cy = f32::from(bounds.origin.y) + h * 0.5;
                        let r = (w.min(h) * 0.5 - 2.5).max(3.0);
                        if let Some(bg_ring) = build_arc_path(cx, cy, r, 0.0, TAU - 0.02, 2.5) {
                            window.paint_path(bg_ring, track);
                        }
                        if let Some(arc) =
                            build_arc_path(cx, cy, r, angle_offset, PI * 1.35, 2.5)
                        {
                            window.paint_path(arc, accent);
                        }
                    },
                )
                .size(px(spin_size))
                .flex_shrink_0()
            };

            let spinner_ring: AnyElement = if !active || reduced_motion {
                // Static indicator when `reduced_motion == true` or `active="false"`.
                paint_ring(-PI * 0.5).into_any_element()
            } else {
                div()
                    .size(px(spin_size))
                    .flex_shrink_0()
                    .with_animation(
                        ElementId::Name(format!("fyre-spinner-{}", nid.0).into()),
                        Animation::new(Duration::from_millis(900)).repeat(),
                        move |el, delta| el.child(paint_ring(delta * TAU)),
                    )
                    .into_any_element()
            };

            let mut el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(spinner_ring)
                .child(div().text_size(px(12.0)).text_color(palette.text_muted).child(label.clone()));
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, nid, my_z, Some(label), Arc::clone(geometry))
                .into_any_element()
        }
        "Canvas" => {
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                320.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                140.0,
                attr_diags,
            );
            let kind = node.attr("kind").unwrap_or("bars").to_ascii_lowercase();
            let raw_fill = style
                .shape_fill
                .or_else(|| node.attr("fill").and_then(parse_color_str));
            let stroke_col = style
                .shape_stroke
                .or_else(|| node.attr("stroke").and_then(parse_color_str))
                .unwrap_or(palette.accent);
            let stroke_w = style
                .shape_stroke_width
                .unwrap_or_else(|| {
                    SafeAttributes::non_negative_f64(
                        node.id,
                        "strokeWidth",
                        node.attr("strokeWidth").or_else(|| node.attr("stroke-width")),
                        2.5,
                        attr_diags,
                    ) as f32
                })
                .clamp(1.0, 12.0);
            let geo_clone = Arc::clone(geometry);
            let nid = node.id;
            let bar_values: Vec<f32> = node
                .attr("data")
                .map(|s| {
                    s.split(',')
                        .filter_map(|v| v.trim().parse::<f32>().ok())
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        .collect()
                })
                .filter(|v: &Vec<f32>| !v.is_empty())
                .unwrap_or_else(|| vec![0.35, 0.72, 0.55, 0.90, 0.64, 0.82]);

            // Canvas backdrop uses `palette.surface_bg` (or explicit dark/light contrast),
            // NEVER painting identical foreground bars on an identical background!
            let canvas_bg = raw_fill.unwrap_or(palette.surface_bg);
            let grid_col = Hsla::from(Rgba {
                r: palette.border.to_rgb().r,
                g: palette.border.to_rgb().g,
                b: palette.border.to_rgb().b,
                a: 0.45,
            });
            let series_palette = [
                stroke_col,
                parse_color_str("#38bdf8").unwrap_or(palette.accent),
                parse_color_str("#10b981").unwrap_or(palette.success),
                parse_color_str("#f59e0b").unwrap_or(palette.warning),
                parse_color_str("#a855f7").unwrap_or(palette.accent),
                parse_color_str("#ec4899").unwrap_or(palette.accent),
            ];

            #[allow(clippy::cast_possible_truncation)]
            let mut el = div()
                .w(px(w_px as f32))
                .h(px(h_px as f32))
                .bg(canvas_bg)
                .border_1()
                .border_color(palette.border)
                .rounded(px(8.0))
                .overflow_hidden();
            el = style.apply_to_div(el).child(
                canvas(
                    move |bounds: Bounds<Pixels>, _w, _cx| {
                        geo_clone.update_node(
                            nid,
                            bounds_to_rect(bounds),
                            true,
                            my_z,
                            None,
                            None,
                        );
                        bounds
                    },
                    move |bounds: Bounds<Pixels>, _prepaint, window, _cx| {
                        let ox = f32::from(bounds.origin.x);
                        let oy = f32::from(bounds.origin.y);
                        let bw_total = f32::from(bounds.size.width);
                        let bh = f32::from(bounds.size.height);
                        let pad_x = 12.0_f32;
                        let pad_y = 12.0_f32;
                        let plot_w = (bw_total - pad_x * 2.0).max(8.0);
                        let plot_h = (bh - pad_y * 2.0).max(8.0);

                        // Subtle horizontal reference gridlines.
                        for step_i in 0..=3 {
                            let y = oy + pad_y + plot_h * (step_i as f32 / 3.0);
                            let mut grid = PathBuilder::stroke(px(1.0));
                            grid.move_to(point(px(ox + pad_x), px(y)));
                            grid.line_to(point(px(ox + pad_x + plot_w), px(y)));
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, grid_col);
                            }
                        }

                        match kind.as_str() {
                            "shapes" => {
                                // Contrasting vector primitives honoring fill, stroke & stroke_width.
                                let shape_fill = series_palette[1];
                                let r1 = Bounds::new(
                                    Point::new(px(ox + pad_x + 8.0), px(oy + pad_y + 12.0)),
                                    gpui::size(px(plot_w * 0.24), px(plot_h * 0.65)),
                                );
                                window.paint_quad(fill(r1, shape_fill));
                                let mut tri = PathBuilder::fill();
                                let tx0 = ox + pad_x + plot_w * 0.42;
                                let tx1 = ox + pad_x + plot_w * 0.64;
                                let txm = (tx0 + tx1) * 0.5;
                                tri.move_to(point(px(txm), px(oy + pad_y + 6.0)));
                                tri.line_to(point(px(tx1), px(oy + pad_y + plot_h - 6.0)));
                                tri.line_to(point(px(tx0), px(oy + pad_y + plot_h - 6.0)));
                                tri.close();
                                if let Ok(path) = tri.build() {
                                    window.paint_path(path, series_palette[2]);
                                }
                                let cx = ox + pad_x + plot_w * 0.82;
                                let cy = oy + pad_y + plot_h * 0.5;
                                let rad = (plot_h * 0.34).max(10.0);
                                if let Some(ring) =
                                    build_arc_path(cx, cy, rad, 0.0, TAU - 0.01, stroke_w)
                                {
                                    window.paint_path(ring, stroke_col);
                                }
                            }
                            "line" => {
                                let count = bar_values.len().max(2);
                                let mut line = PathBuilder::stroke(px(stroke_w));
                                for (i, &val) in bar_values.iter().enumerate() {
                                    let x = ox
                                        + pad_x
                                        + plot_w * (i as f32 / (count - 1).max(1) as f32);
                                    let y = oy + pad_y + plot_h * (1.0 - val.clamp(0.05, 1.0));
                                    if i == 0 {
                                        line.move_to(point(px(x), px(y)));
                                    } else {
                                        line.line_to(point(px(x), px(y)));
                                    }
                                    let dot = Bounds::new(
                                        Point::new(px(x - 3.5), px(y - 3.5)),
                                        gpui::size(px(7.0), px(7.0)),
                                    );
                                    window.paint_quad(fill(dot, series_palette[i % series_palette.len()]));
                                }
                                if let Ok(path) = line.build() {
                                    window.paint_path(path, stroke_col);
                                }
                            }
                            _ => {
                                // Multi-color contrasting bar series + stroked trend polyline.
                                let count = bar_values.len().max(1);
                                let slot_w = plot_w / (count as f32);
                                let bar_w = (slot_w - 10.0).max(6.0);
                                let mut trend = PathBuilder::stroke(px(stroke_w));
                                for (i, &val) in bar_values.iter().enumerate() {
                                    let clamped = val.clamp(0.06, 1.0);
                                    let h = (plot_h * clamped).max(4.0);
                                    let bx = ox + pad_x + (i as f32) * slot_w + (slot_w - bar_w) * 0.5;
                                    let by = oy + pad_y + plot_h - h;
                                    let rect = Bounds::new(
                                        Point::new(px(bx), px(by)),
                                        gpui::size(px(bar_w), px(h)),
                                    );
                                    let bar_col = series_palette[i % series_palette.len()];
                                    window.paint_quad(fill(rect, bar_col));
                                    let pt = point(px(bx + bar_w * 0.5), px(by));
                                    if i == 0 {
                                        trend.move_to(pt);
                                    } else {
                                        trend.line_to(pt);
                                    }
                                }
                                if count >= 2
                                    && let Ok(path) = trend.build()
                                {
                                    window.paint_path(path, stroke_col);
                                }
                            }
                        }
                    },
                )
                .size_full(),
            );
            el.into_any_element()
        }
        "Rectangle" | "RoundedRectangle" | "Circle" | "Capsule" => {
            let default_size = SafeAttributes::non_negative_f64(
                node.id,
                "size",
                node.attr("size"),
                56.0,
                attr_diags,
            );
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                default_size,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                default_size,
                attr_diags,
            );
            let radius = SafeAttributes::non_negative_f64(
                node.id,
                "cornerRadius",
                node.attr("cornerRadius"),
                10.0,
                attr_diags,
            );
            let fill_col = style
                .shape_fill
                .or_else(|| node.attr("fill").and_then(parse_color_str))
                .unwrap_or(palette.accent);
            let stroke_col = style
                .shape_stroke
                .or_else(|| node.attr("stroke").and_then(parse_color_str));
            let stroke_w = style.shape_stroke_width.unwrap_or(2.0).clamp(0.5, 24.0);
            #[allow(clippy::cast_possible_truncation)]
            let mut el = div().w(px(w_px as f32)).h(px(h_px as f32)).bg(fill_col);
            match node.tag.as_str() {
                "RoundedRectangle" => {
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        el = el.rounded(px(radius as f32));
                    }
                }
                "Circle" | "Capsule" => {
                    el = el.rounded_full();
                }
                _ => {}
            }
            if let Some(sc) = stroke_col {
                el = el.border(px(stroke_w)).border_color(sc);
            }
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "Image" => {
            let raw_src = node.attr("src");
            let mut url_diags = Vec::new();
            let safe_src = SafeAttributes::safe_url_for_context(
                node.id,
                "src",
                raw_src,
                UrlContext::Image,
                &mut url_diags,
            )
            .or_else(|| {
                let mut asset_diags = Vec::new();
                if let Some(asset_key) =
                    SafeAttributes::safe_bundled_asset_key(node.id, "src", raw_src, &mut asset_diags)
                {
                    Some(asset_key)
                } else {
                    attr_diags.extend(url_diags);
                    None
                }
            });
            let alt = node
                .attr("alt")
                .or(node.aria.label.as_deref())
                .unwrap_or("Image")
                .to_owned();
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                96.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                64.0,
                attr_diags,
            );
            let fit = style.object_fit.map_or(ObjectFit::Contain, |f| f.to_gpui());
            let mut el = div()
                .flex()
                .items_center()
                .justify_center()
                .bg(palette.surface_alt)
                .border_1()
                .border_color(palette.border)
                .rounded(px(8.0))
                .overflow_hidden();
            #[allow(clippy::cast_possible_truncation)]
            {
                el = el.w(px(w_px as f32)).h(px(h_px as f32));
            }
            if let Some(src) = safe_src {
                if src.starts_with("data:") {
                    let phase = image_loader.resolve_phase_nonblocking(
                        node.id,
                        &src,
                        attr_diags,
                        None,
                    );
                    if let AsyncImagePhase::Success(entry) = phase
                        && let Some(gpui_img) = entry.gpui_image
                    {
                        el = el.child(img(gpui_img).object_fit(fit).size_full());
                    } else {
                        el = el.text_size(px(12.0)).text_color(palette.text_muted).child(alt);
                    }
                } else {
                    el = el.child(img(SharedString::from(src)).object_fit(fit).size_full());
                }
            } else {
                el = el.text_size(px(12.0)).text_color(palette.text_muted).child(alt);
            }
            el = style.apply_to_div(el);
            attach_geometry_probe_to(el, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        "Svg" => {
            let raw_path = node.attr("path").or_else(|| node.attr("src"));
            let path = match raw_path {
                Some(p) => SafeAttributes::safe_bundled_asset_key(node.id, "path", Some(p), attr_diags)
                    .unwrap_or_else(|| "fyre-mark.svg".to_owned()),
                None => "fyre-mark.svg".to_owned(),
            };
            let w_px = SafeAttributes::non_negative_f64(
                node.id,
                "width",
                node.attr("width"),
                32.0,
                attr_diags,
            );
            let h_px = SafeAttributes::non_negative_f64(
                node.id,
                "height",
                node.attr("height"),
                32.0,
                attr_diags,
            );
            let explicit_tint = node.attr("color").and_then(parse_color_str).or(style.text_color);
            let force_monochrome = SafeAttributes::presence_bool(&node.attributes, "monochrome");

            // Render multi-color polychrome SVGs (like `fyre-mark.svg`) via `gpui::img()` so
            // resvg preserves gradients, shadows, and layered colors instead of a monochrome tint!
            #[allow(clippy::cast_possible_truncation)]
            let svg_child: AnyElement = if force_monochrome
                || (explicit_tint.is_some() && !path.ends_with("fyre-mark.svg"))
            {
                let mut s = svg()
                    .path(SharedString::from(path))
                    .w(px(w_px as f32))
                    .h(px(h_px as f32));
                if let Some(col) = explicit_tint {
                    s = s.text_color(col);
                }
                s.into_any_element()
            } else {
                img(SharedString::from(path))
                    .object_fit(ObjectFit::Contain)
                    .w(px(w_px as f32))
                    .h(px(h_px as f32))
                    .into_any_element()
            };

            let mut wrap = div().flex().items_center().justify_center();
            wrap = style.apply_to_div(wrap).child(svg_child);
            attach_geometry_probe_to(wrap, node.id, my_z, None, Arc::clone(geometry))
                .into_any_element()
        }
        _ => div().into_any_element(),
    }
}

/// Renders an `<AsyncImage>` when no `<template>` slot overrides it (or when real decoded pixel
/// bytes are available in `AsyncImagePhase::Success`).
#[inline(never)]
pub fn render_async_image_fallback(
    node: &FyreNode,
    style: &GpuiResolvedStyle,
    phase: AsyncImagePhase,
    palette: GpuiThemePalette,
) -> AnyElement {
    let fit = style.object_fit.map_or(ObjectFit::Contain, |f| f.to_gpui());
    if let AsyncImagePhase::Success(ref info) = phase
        && let Some(ref gpui_img) = info.gpui_image
    {
        let mut el = div()
            .flex()
            .items_center()
            .justify_center()
            .w(px((info.width.min(240)) as f32))
            .h(px((info.height.min(160)) as f32))
            .rounded(px(8.0))
            .overflow_hidden()
            .border_1()
            .border_color(palette.border)
            .child(img(Arc::clone(gpui_img)).object_fit(fit).size_full());
        el = style.apply_to_div(el);
        return el.into_any_element();
    }

    let summary = match phase {
        AsyncImagePhase::Empty => "Loading image...".to_owned(),
        AsyncImagePhase::Success(info) => {
            format!("{} ({}×{})", node.attr("alt").unwrap_or("Loaded"), info.width, info.height)
        }
        AsyncImagePhase::Failure(_) => node.attr("alt").unwrap_or("Image unavailable").to_owned(),
    };
    let mut el = div()
        .p(px(10.0))
        .bg(palette.surface_alt)
        .border_1()
        .border_color(palette.border)
        .rounded(px(8.0))
        .text_size(px(12.0))
        .text_color(palette.text_muted)
        .child(summary);
    el = style.apply_to_div(el);
    el.into_any_element()
}
