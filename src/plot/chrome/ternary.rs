//! Ternary axis renderer. Per-axis entry point called from
//! `draw_frame_into` for each `Axis` whose placement is
//! [`AxisPlacement::Ternary`]; the triangle outline and the per-channel
//! grid live in [`crate::plot::chrome::panel`].
//!
//! A ternary rail runs along the edge that leads into its channel's
//! vertex, increasing toward the vertex, clockwise around the
//! triangle: the apex channel reads up the left edge, the bottom-left
//! channel along the base toward the left, the bottom-right channel
//! down the right edge. Ticks run **parallel to the channel's grid
//! lines** — the edge opposite its vertex — signed outward, so the
//! tick at a break is collinear with the grid line through it and the
//! tick geometry itself says which grid family the rail measures.
//! Labels and the title follow the same angled direction, and the
//! space they paint into is reserved at wire time —
//! [`compute_ternary_bleed`] measures every label and title and its
//! result feeds per-side
//! [`PolarBleedMeasure`](crate::plot::chrome::polar::PolarBleedMeasure)s
//! in the four axis slots, so the layout shrinks the panel (and with
//! it the inscribed triangle) to make room, exactly as polar's bleed
//! does. The rail itself is the shared linear-axis helper
//! (`draw_linear_axis_at`), so ticks, labels, culling and filters
//! match the cartesian and polar rails pixel-for-pixel. The title
//! runs parallel to the edge, past the label rail, upright-corrected
//! so the left edge reads uphill and the right edge downhill.
//!
//! Each rail resolves its own theme channel (apex = 0, bottom-left =
//! 1, bottom-right = 2) at side 0, so a theme can style one ternary
//! channel's axis and grid independently of the other two.

use std::sync::Arc;

use crate::brush::Brush;
use crate::geometry::{Affine, Point, Rect, Vec2};
use crate::image_registry::ImageRegistry;
use crate::pick::PickId;
use crate::plot::chrome::axis::TernaryChannel;
use crate::plot::chrome::linear_axis::{
    axis_minor_ticks, axis_ticks, draw_linear_axis_at, px_to_pt, AxisChromeStyle,
};
use crate::plot::chrome::text::{draw_text_outline_pass, ChromeRun};
use crate::plot::pick::{part_scope, PlotPart};
use crate::plot::projection::TernaryProjection;
use crate::plot::scale::Scale;
use crate::plot::theme::{HAlign, ResolvedAxis, Theme};
use crate::scene::SceneBuilder;
use crate::text::TextRun;

/// The rail's edge geometry: the segment from the weight-0 vertex to
/// the channel's own vertex, plus the unit normal pointing **away
/// from** the triangle's centroid (the side ticks, labels and the
/// title draw on).
fn edge_rail(
    ternary: &TernaryProjection,
    panel: Rect,
    channel: TernaryChannel,
) -> (Point, Point, (f64, f64)) {
    let [va, vb, vc] = ternary.vertices(panel);
    let (start, end) = match channel {
        TernaryChannel::Apex => (vb, va),
        TernaryChannel::BottomLeft => (vc, vb),
        TernaryChannel::BottomRight => (va, vc),
    };
    let centroid = Point::new((va.x + vb.x + vc.x) / 3.0, (va.y + vb.y + vc.y) / 3.0);
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = dx.hypot(dy);
    if len <= 0.0 {
        return (start, end, (0.0, 0.0));
    }
    // Either perpendicular; keep the one that faces away from the
    // centroid.
    let (mut nx, mut ny) = (-dy / len, dx / len);
    let mid = Point::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
    if (centroid.x - mid.x) * nx + (centroid.y - mid.y) * ny > 0.0 {
        nx = -nx;
        ny = -ny;
    }
    (start, end, (nx, ny))
}

/// The tick direction for a channel's rail: parallel to the channel's
/// grid lines — which run parallel to the edge *opposite* the
/// channel's vertex — signed to point away from the triangle, so the
/// tick at a break is collinear with the grid line through it and the
/// tick geometry itself says which grid family the rail measures.
/// Labels and the title follow the same direction.
fn tick_direction(ternary: &TernaryProjection, panel: Rect, channel: TernaryChannel) -> (f64, f64) {
    let [va, vb, vc] = ternary.vertices(panel);
    let (_, _, outward) = edge_rail(ternary, panel, channel);
    // The grid lines are parallel to the edge opposite the vertex.
    let (oa, ob) = match channel {
        TernaryChannel::Apex => (vb, vc),
        TernaryChannel::BottomLeft => (va, vc),
        TernaryChannel::BottomRight => (va, vb),
    };
    let dx = ob.x - oa.x;
    let dy = ob.y - oa.y;
    let len = dx.hypot(dy);
    if len <= 0.0 {
        return outward;
    }
    let (mut gx, mut gy) = (dx / len, dy / len);
    // Sign the grid direction so it points out of the triangle.
    if gx * outward.0 + gy * outward.1 < 0.0 {
        gx = -gx;
        gy = -gy;
    }
    (gx, gy)
}

/// [`tick_direction`] on a canonical panel. Panel-independent — the
/// triangle's shape is fixed — so the bleed measure and the draw pass
/// agree without sharing a panel rect.
fn tick_direction_unit(channel: TernaryChannel) -> (f64, f64) {
    let ternary = TernaryProjection::new();
    let reference = Rect::new(0.0, 0.0, 200.0, 200.0);
    tick_direction(&ternary, reference, channel)
}

/// Resolve the axis theme for a ternary channel. Each channel
/// resolves its own layer of the theme's three-channel axis cascade
/// at side 0 — a ternary channel has a single rail.
fn resolved_for_channel(theme: &Theme, channel: TernaryChannel) -> ResolvedAxis {
    match channel {
        TernaryChannel::Apex => theme.resolved_axis(0, 0),
        TernaryChannel::BottomLeft => theme.resolved_axis(1, 0),
        TernaryChannel::BottomRight => theme.resolved_axis(2, 0),
    }
}

/// Draw a ternary edge axis: the rail (baseline, minor + major ticks,
/// labels) when `scale` is present, then the title parallel to the
/// edge when `title` is present. Both sit **outside** the triangle,
/// in the space [`compute_ternary_bleed`] reserved at wire time;
/// labels the culler drops are simply not drawn, like every other
/// rail.
#[allow(clippy::too_many_arguments)]
pub fn draw_edge_axis(
    scene: &mut dyn SceneBuilder,
    panel: Rect,
    ternary: &TernaryProjection,
    scale: Option<&Scale>,
    channel: TernaryChannel,
    dpi: f64,
    title: Option<&str>,
    theme: &Theme,
    images: &Arc<ImageRegistry>,
) {
    let (start, end, _) = edge_rail(ternary, panel, channel);
    let edge_len_px = start.distance(end);
    if edge_len_px <= 0.0 {
        return;
    }
    let tick_dir = tick_direction(ternary, panel, channel);
    let resolved = resolved_for_channel(theme, channel);
    let style = AxisChromeStyle::from_resolved(
        &resolved,
        theme,
        dpi,
        crate::plot::chrome::root_text_pt(theme),
        images,
    );

    let axis_len_pt = px_to_pt(edge_len_px, dpi);
    let mut label_extent_px = 0.0_f64;
    let mut rail_standoff_px = 0.0_f64;
    if let Some(scale) = scale {
        let majors = axis_ticks(&scale.breaks_for_extent(axis_len_pt), scale);
        let minors = axis_minor_ticks(&scale.minor_breaks_for_extent(axis_len_pt), scale);
        draw_linear_axis_at(scene, start, end, tick_dir, &majors, &minors, &style, dpi);

        // The title clears the label rail only when the labels draw on
        // the outward side (the default); `TitleLocation::Inside` sends
        // them inside the triangle where the title never goes.
        if style.draw_labels
            && matches!(
                style.label_location,
                crate::plot::theme::TitleLocation::Outside
            )
        {
            label_extent_px = majors.iter().fold(0.0_f64, |acc, tick| {
                let run =
                    ChromeRun::shape(&tick.label, &style.text_style, dpi, style.rich.as_ref());
                acc.max(run.width() * tick_dir.0.abs() + run.line_box_height() * tick_dir.1.abs())
            });
        }
        rail_standoff_px =
            crate::plot::chrome::linear_axis::label_rail_standoff_px(&style).max(0.0);
    }

    if let Some(title_text) = title {
        if let Some(title_el) = resolved.title.as_ref() {
            scene.push_pick_scope(&part_scope(PlotPart::AxisTitle));
            draw_edge_title(
                scene,
                start,
                end,
                tick_dir,
                rail_standoff_px + label_extent_px,
                title_text,
                title_el,
                &theme.palette,
                style.title_gap_px,
                dpi,
                crate::plot::chrome::root_text_pt(theme),
                crate::plot::theme::LengthAnchors::from_theme(theme),
            );
            scene.pop_pick_scope();
        }
    }
}

/// Render the axis title parallel to the rail, centred on the edge's
/// midpoint and offset along the tick direction past the label rail
/// (`labels_extent_px` = rail standoff + the labels' extent along the
/// tick direction). Rotates to align with the edge and flips when the
/// natural orientation would read upside-down (keeps the baseline's
/// x-component positive, so the left edge reads uphill and the right
/// edge downhill).
#[allow(clippy::too_many_arguments)]
fn draw_edge_title(
    scene: &mut dyn SceneBuilder,
    start: Point,
    end: Point,
    tick_dir: (f64, f64),
    labels_extent_px: f64,
    title: &str,
    title_el: &crate::plot::theme::TextElement,
    palette: &crate::plot::theme::Palette,
    title_gap_px: f64,
    dpi: f64,
    root_pt: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    let style = crate::plot::chrome::text::text_style_from(title_el, root_pt, anchors);
    let run = TextRun::new(title, &style, dpi);
    let title_w = run.natural_width();
    let title_h = run.set_max_width(f32::INFINITY, HAlign::Start) as f64;
    if title_w <= 0.0 || title_h <= 0.0 {
        return;
    }
    let ascender_offset = run.first_line_ascender_offset();

    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let mut theta = dy.atan2(dx);
    // Upright correction: keep the baseline's x-component positive, so
    // a shallow edge reads left-to-right and the diagonal edges read
    // *along their natural direction* — the left edge uphill toward
    // the apex, the right edge downhill toward its corner, the base
    // left-to-right. (Polar's spoke titles use the stricter
    // never-read-downward rule; on a triangle that would turn the
    // right edge's title bottom-up.) The box is centred either way,
    // so the π flip keeps the title at the same spot.
    if theta.cos() < 0.0 {
        theta += std::f64::consts::PI;
    }

    let perp = labels_extent_px + title_gap_px + title_h * 0.5;
    let cx = (start.x + end.x) * 0.5 + tick_dir.0 * perp;
    let cy = (start.y + end.y) * 0.5 + tick_dir.1 * perp;
    let transform = Affine::translate(Vec2::new(cx, cy))
        * Affine::rotate(theta)
        * Affine::translate(Vec2::new(-title_w * 0.5, -title_h * 0.5 - ascender_offset));

    let title_color = title_el
        .color
        .clone()
        .or_else(|| crate::plot::theme::text_concrete_defaults().color)
        .expect("text_concrete_defaults sets color")
        .resolve(palette);
    let brush = Brush::Solid(title_color);
    let outline = crate::plot::chrome::text::text_outline_from(title_el, palette, dpi, anchors);
    draw_text_outline_pass(scene, outline.as_ref(), &run, 0.0, 0.0, transform);
    crate::text::draw_text(scene, &run, 0.0, 0.0, &brush, transform, PickId::Skip);
}

// ─── Bleed reservation ──────────────────────────────────────────────────────

/// One ternary axis's contribution to the bleed measure: its channel
/// (which picks the edge, and with it the sides the chrome can
/// overflow) plus the text it will draw. Built at wire time; see
/// [`compute_ternary_bleed`].
pub(crate) struct TernaryBleedAxis {
    /// Which edge the rail runs along.
    pub channel: TernaryChannel,
    /// Formatted break labels (`scale.format` over the scale's
    /// breaks). Empty for a title-only axis.
    pub labels: Vec<String>,
    /// The axis title, if any.
    pub title: Option<String>,
}

/// Compute the per-side bleed a plot's ternary axes need past the
/// panel rect, as a [`PolarBleed`](crate::plot::chrome::polar::PolarBleed)
/// — the reservation type polar uses, reused here unchanged: it is a
/// generic four-side measure, nothing polar-specific.
///
/// The model mirrors `compute_polar_bleed`: every label's anchor sits
/// `tick + gap` along the rail's tick direction (grid-parallel,
/// outward — see [`tick_direction`]), and its box spans the
/// quadrant-aligned extents the draw pass computes. The reservation is
/// panel-independent and conservative in the same way: the triangle
/// touches each panel edge at a vertex or along the base, so a label's
/// worst-case anchor distance to the panel edge it overflows is zero.
/// Each rail feeds exactly the sides its tick direction has components
/// toward — the apex rail bleeds left (plus half a label height above
/// the apex and below the bottom-left vertex), the base rail bleeds
/// down-right, the bottom-right rail bleeds up-right.
///
/// Titles contribute their far edge along the tick direction (rail
/// standoff + label extent + title gap + title height, distributed by
/// the direction's components). The title's *tangential* reach past
/// the vertices is not reserved: it depends on the solved panel size,
/// which the bleed deliberately cannot see — a title longer than its
/// edge overflows into the margin instead.
pub(crate) fn compute_ternary_bleed(
    axes: &[TernaryBleedAxis],
    dpi: f64,
    theme: &Theme,
    images: &Arc<ImageRegistry>,
) -> crate::plot::chrome::polar::PolarBleed {
    use crate::plot::chrome::polar::PolarBleed;
    let root_pt = crate::plot::chrome::root_text_pt(theme);
    let mut bleed = PolarBleed {
        top_px: 0.0,
        right_px: 0.0,
        bottom_px: 0.0,
        left_px: 0.0,
    };
    const CARDINAL_EPS: f64 = 0.05;
    for axis in axes {
        // Labels, ticks and titles all offset along the grid-parallel
        // tick direction — the same vector the draw pass uses.
        let (nx, ny) = tick_direction_unit(axis.channel);
        let style = AxisChromeStyle::from_resolved(
            &resolved_for_channel(theme, axis.channel),
            theme,
            dpi,
            root_pt,
            images,
        );
        // Ticks point outward whether or not labels draw.
        let tick_px = style.tick_length_px.max(style.minor_tick_length_px);
        if tick_px > 0.0 && (style.tick_brush.is_some() || style.minor_brush.is_some()) {
            if nx < 0.0 {
                bleed.left_px = bleed.left_px.max(-nx * tick_px);
            }
            if nx > 0.0 {
                bleed.right_px = bleed.right_px.max(nx * tick_px);
            }
            if ny < 0.0 {
                bleed.top_px = bleed.top_px.max(-ny * tick_px);
            }
            if ny > 0.0 {
                bleed.bottom_px = bleed.bottom_px.max(ny * tick_px);
            }
        }

        // Labels — skipped entirely when the theme blanks them or
        // places them inside the triangle, where they bleed nothing.
        let labels_outward = style.draw_labels
            && matches!(
                style.label_location,
                crate::plot::theme::TitleLocation::Outside
            );
        let mut max_label_w = 0.0_f64;
        let mut max_label_h = 0.0_f64;
        if labels_outward {
            let anchor_offset =
                crate::plot::chrome::linear_axis::label_rail_standoff_px(&style).max(0.0);
            let nx_q = if nx > CARDINAL_EPS {
                1.0
            } else if nx < -CARDINAL_EPS {
                -1.0
            } else {
                0.0
            };
            let ny_q = if ny > CARDINAL_EPS {
                1.0
            } else if ny < -CARDINAL_EPS {
                -1.0
            } else {
                0.0
            };
            for text in &axis.labels {
                let run = ChromeRun::shape(text, &style.text_style, dpi, style.rich.as_ref());
                let w = run.width();
                let h = run.line_box_height();
                max_label_w = max_label_w.max(w);
                max_label_h = max_label_h.max(h);
                let b_right = nx * anchor_offset + (nx_q + 1.0) * w * 0.5;
                if b_right > 0.0 {
                    bleed.right_px = bleed.right_px.max(b_right);
                }
                let b_left = -nx * anchor_offset + (1.0 - nx_q) * w * 0.5;
                if b_left > 0.0 {
                    bleed.left_px = bleed.left_px.max(b_left);
                }
                let b_bottom = ny * anchor_offset + (ny_q + 1.0) * h * 0.5;
                if b_bottom > 0.0 {
                    bleed.bottom_px = bleed.bottom_px.max(b_bottom);
                }
                let b_top = -ny * anchor_offset + (1.0 - ny_q) * h * 0.5;
                if b_top > 0.0 {
                    bleed.top_px = bleed.top_px.max(b_top);
                }
            }
        }

        // Title: perpendicular far edge only (see the doc comment for
        // the unreserved tangential reach).
        if let Some(title_text) = &axis.title {
            let resolved = resolved_for_channel(theme, axis.channel);
            if let Some(title_el) = resolved.title.as_ref() {
                let title_style = crate::plot::chrome::text::text_style_from(
                    title_el,
                    root_pt,
                    crate::plot::theme::LengthAnchors::from_theme(theme),
                );
                let run = TextRun::new(title_text, &title_style, dpi);
                let title_h = run.set_max_width(f32::INFINITY, HAlign::Start) as f64;
                let standoff =
                    crate::plot::chrome::linear_axis::label_rail_standoff_px(&style).max(0.0);
                let label_extent = if labels_outward {
                    max_label_w * nx.abs() + max_label_h * ny.abs()
                } else {
                    0.0
                };
                let perp_far = standoff + label_extent + style.title_gap_px + title_h;
                if nx < 0.0 {
                    bleed.left_px = bleed.left_px.max(-nx * perp_far);
                }
                if nx > 0.0 {
                    bleed.right_px = bleed.right_px.max(nx * perp_far);
                }
                if ny < 0.0 {
                    bleed.top_px = bleed.top_px.max(-ny * perp_far);
                }
                if ny > 0.0 {
                    bleed.bottom_px = bleed.bottom_px.max(ny * perp_far);
                }
            }
        }
    }
    bleed
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPI: f64 = 96.0;

    fn labels_axis(channel: TernaryChannel) -> TernaryBleedAxis {
        TernaryBleedAxis {
            channel,
            labels: vec!["0".into(), "50".into(), "100".into()],
            title: None,
        }
    }

    #[test]
    fn tick_direction_is_parallel_to_the_channels_grid_lines() {
        // Each channel's grid lines run parallel to the edge opposite
        // its vertex; the tick direction must match, signed outward.
        let (gx, gy) = tick_direction_unit(TernaryChannel::Apex);
        // Apex grid lines are horizontal (parallel to the base);
        // outward from the left edge is leftward.
        assert!(
            (gx + 1.0).abs() < 1e-9 && gy.abs() < 1e-9,
            "apex: ({gx}, {gy})"
        );
        let (gx, gy) = tick_direction_unit(TernaryChannel::BottomLeft);
        // Base grid lines parallel the right edge (±60°); outward is
        // down-right.
        assert!(
            (gx - 0.5).abs() < 1e-9 && (gy - 0.866_025_403_784_438_6).abs() < 1e-9,
            "base: ({gx}, {gy})"
        );
        let (gx, gy) = tick_direction_unit(TernaryChannel::BottomRight);
        // Right-edge grid lines parallel the left edge; outward is
        // up-right.
        assert!(
            (gx - 0.5).abs() < 1e-9 && (gy + 0.866_025_403_784_438_6).abs() < 1e-9,
            "right: ({gx}, {gy})"
        );
    }

    #[test]
    fn each_rail_resolves_its_own_theme_channel() {
        // The third channel has its own axis layer: an override
        // stated on `by_channel[2]` reaches the bottom-right rail
        // only, and channel 0 / 1 layers reach the apex / bottom-left
        // rails.
        let mut theme = Theme::default();
        theme.plot.axis.by_channel[2].tick_length = Some(crate::plot::theme::Length::Abs(42.0));
        theme.plot.axis.by_channel[0].tick_length = Some(crate::plot::theme::Length::Abs(7.0));
        let right = resolved_for_channel(&theme, TernaryChannel::BottomRight);
        let apex = resolved_for_channel(&theme, TernaryChannel::Apex);
        let left = resolved_for_channel(&theme, TernaryChannel::BottomLeft);
        assert_eq!(right.tick_length, crate::plot::theme::Length::Abs(42.0));
        assert_eq!(apex.tick_length, crate::plot::theme::Length::Abs(7.0));
        assert_ne!(left.tick_length, crate::plot::theme::Length::Abs(42.0));
        assert_ne!(left.tick_length, crate::plot::theme::Length::Abs(7.0));
    }

    #[test]
    fn each_rail_bleeds_only_toward_its_own_sides() {
        let theme = Theme::default();
        let images = crate::image_registry::no_images();
        // Apex rail (tick direction horizontal, pointing left): left,
        // plus half a label height above the apex and below the
        // bottom-left vertex.
        let apex =
            compute_ternary_bleed(&[labels_axis(TernaryChannel::Apex)], DPI, &theme, &images);
        assert!(apex.left_px > 0.0, "{apex:?}");
        assert!(apex.top_px > 0.0 && apex.bottom_px > 0.0, "{apex:?}");
        assert_eq!(apex.right_px, 0.0);
        // Base rail (tick direction down-right): bottom + right only.
        let base = compute_ternary_bleed(
            &[labels_axis(TernaryChannel::BottomLeft)],
            DPI,
            &theme,
            &images,
        );
        assert!(base.bottom_px > 0.0 && base.right_px > 0.0, "{base:?}");
        assert_eq!(base.top_px, 0.0);
        assert_eq!(base.left_px, 0.0);
        // Right rail (tick direction up-right): right + top only.
        let right = compute_ternary_bleed(
            &[labels_axis(TernaryChannel::BottomRight)],
            DPI,
            &theme,
            &images,
        );
        assert!(right.right_px > 0.0 && right.top_px > 0.0, "{right:?}");
        assert_eq!(right.left_px, 0.0);
        assert_eq!(right.bottom_px, 0.0);
    }

    #[test]
    fn a_title_pushes_the_bleed_past_the_labels() {
        let theme = Theme::default();
        let images = crate::image_registry::no_images();
        let without = compute_ternary_bleed(
            &[labels_axis(TernaryChannel::BottomLeft)],
            DPI,
            &theme,
            &images,
        );
        let with = compute_ternary_bleed(
            &[TernaryBleedAxis {
                title: Some("silt".into()),
                ..labels_axis(TernaryChannel::BottomLeft)
            }],
            DPI,
            &theme,
            &images,
        );
        assert!(
            with.bottom_px > without.bottom_px,
            "title should extend the bottom bleed ({} vs {})",
            with.bottom_px,
            without.bottom_px
        );
    }

    #[test]
    fn no_axes_reserves_nothing() {
        let theme = Theme::default();
        let bleed = compute_ternary_bleed(&[], DPI, &theme, &crate::image_registry::no_images());
        assert_eq!(bleed.top_px, 0.0);
        assert_eq!(bleed.right_px, 0.0);
        assert_eq!(bleed.bottom_px, 0.0);
        assert_eq!(bleed.left_px, 0.0);
    }

    #[test]
    fn rails_point_outward_away_from_the_centroid() {
        let ternary = TernaryProjection::new();
        let panel = Rect::new(0.0, 0.0, 400.0, 400.0);
        for channel in [
            TernaryChannel::Apex,
            TernaryChannel::BottomLeft,
            TernaryChannel::BottomRight,
        ] {
            let (start, end, (nx, ny)) = edge_rail(&ternary, panel, channel);
            let mid = Point::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);
            let stepped = Point::new(mid.x + nx * 10.0, mid.y + ny * 10.0);
            let centroid = Point::new(200.0, 250.0_f64); // below-centre: apex-up triangle
            assert!(
                stepped.distance(centroid) > mid.distance(centroid),
                "{channel:?} rail normal points at the centroid"
            );
            // The rail itself spans the full edge.
            let [va, vb, vc] = ternary.vertices(panel);
            let (want_a, want_b) = match channel {
                TernaryChannel::Apex => (vb, va),
                TernaryChannel::BottomLeft => (vc, vb),
                TernaryChannel::BottomRight => (va, vc),
            };
            assert_eq!(start, want_a);
            assert_eq!(end, want_b);
        }
    }
}
