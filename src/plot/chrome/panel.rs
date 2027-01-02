//! Panel chrome — the visuals **inside** the plotting area, shared
//! by every projection.
//!
//! Every projection's panel chrome has the same structure:
//!
//! 1. **Background** fill, bounded by the panel outline.
//! 2. **Minor grid lines**, one set per channel (x / y for Cartesian,
//!    theta / radius for Polar) at each `scale.minor_breaks()` position.
//! 3. **Major grid lines**, same shape at each `scale.breaks()` position.
//! 4. **Panel outline stroke**, the boundary of the plotting area.
//!
//! The first three are `draw_panel_chrome` and always sit under the
//! geoms. The outline is `draw_panel_outline`, drawn in its own pass
//! because which side of the geoms it belongs on depends on whether
//! they are clipped — see the draw-order convention in
//! `src/plot/AGENTS.md`.
//!
//! The projection contributes the geometry — what the outline path
//! looks like, what a "grid line" is for each channel — via the
//! `panel_outline_path` / `channel_grid_path` free functions
//! below. The drawing order, styling, and scale-break iteration are
//! shared across all projections.

use crate::brush::Brush;
use crate::geometry::Shape as _;
use crate::geometry::{Affine, Point, Rect};
use crate::path::{FillRule, Path};
use crate::pick::PickId;
use crate::plot::chrome::linear_axis::{stroke_from_line_element, stroke_from_rect_border};
use crate::plot::pick::{item_scope, part_scope, part_scope_for_channel, PlotPart};
use crate::plot::projection::{PolarEdgeStyle, PolarProjection, Projection};
use crate::plot::scale::Scale;
use crate::plot::theme::{LineElement, LineStyle, RectElement, Theme};
use crate::primitives::{
    annular_wedge, arc, circle, polygon, polyline, segment, wedge, PolygonOptions, PolylineOptions,
};
use crate::scales::value::Value;
use crate::scene::SceneBuilder;
use crate::stroke::Stroke;

// ─── Entry point ────────────────────────────────────────────────────────────

/// Channels the projection consumes, in order. Channel 0 is x for
/// Cartesian, theta for Polar; channel 1 is y / radius; channel 2 is
/// Ternary's third barycentric weight (`None` for every other
/// projection). Passed in as the scales bound to each channel — any
/// may be `None`, in which case the corresponding grid set is skipped.
pub(crate) struct PanelScales<'a> {
    pub channel_0: Option<&'a Scale>,
    pub channel_1: Option<&'a Scale>,
    pub channel_2: Option<&'a Scale>,
}

/// Draw the in-panel chrome that always sits under the geoms:
/// background fill, then minor + major grid lines for each channel.
/// The outline is [`draw_panel_outline`]. Every visual element is
/// sourced from `theme` — `Element::Blank` skips that piece of chrome
/// entirely.
pub(crate) fn draw_panel_chrome(
    scene: &mut dyn SceneBuilder,
    projection: &Projection,
    panel: Rect,
    scales: PanelScales<'_>,
    dpi: f64,
    theme: &Theme,
) {
    if panel.x1 <= panel.x0 || panel.y1 <= panel.y0 {
        return;
    }
    let bg = theme
        .plot
        .panel_background
        .as_set()
        .map(|bg| bg.cascade(&theme.rect));
    let corner_radius_px = bg.as_ref().map_or(0.0, |bg| {
        rect_element_corner_radius_px(
            bg,
            dpi,
            crate::plot::theme::LengthAnchors::from_theme(theme),
        )
    });
    let outline_path = panel_outline_path(
        projection,
        panel,
        corner_radius_px,
        scales.channel_0,
        scales.channel_1,
    );

    // Background fill — sourced from theme.plot.panel_background.
    // Custom projections may emit a multi-ring path (holes); EvenOdd
    // gives the right unfilled-interior behaviour regardless of ring
    // winding direction, where NonZero depends on clipper2's output
    // convention being preserved through the y-flip and would
    // sometimes fill the hole. Cartesian / Polar paths are
    // single-ring (or annular with opposite-wound inner ring) and
    // render the same under either rule, so EvenOdd is safe across
    // the board.
    let bg_fill_rule = match projection {
        Projection::Custom(_) => FillRule::EvenOdd,
        _ => FillRule::NonZero,
    };
    if let Some(bg) = &bg {
        scene.push_pick_scope(&part_scope(PlotPart::PanelBackground));
        fill_rect_element(
            scene,
            bg,
            &theme.palette,
            &outline_path,
            bg_fill_rule,
            panel,
            crate::plot::theme::LengthAnchors::from_theme(theme),
            dpi,
        );
        scene.pop_pick_scope();
    }

    // Grid lines, per channel. Wrapped in a `push_layer` clip so
    // gridlines whose natural extent overshoots the panel edge
    // (Cartesian: a vertical line spans the full panel height; the
    // rounded corner trims its top + bottom — polar: radial spokes
    // cross the corner rounding) get cropped to the panel's actual
    // boundary. Minors drawn first so majors layer on top at
    // coincident fractions.
    scene.push_layer(
        crate::blend::BlendMode::default(),
        1.0,
        crate::geometry::Affine::IDENTITY,
        &outline_path,
    );
    let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
    // Each grid element cascades over the theme's root line here, so
    // the root reaches the grid like it reaches every other line.
    let grid = |level: &crate::plot::theme::PerChannel<crate::plot::theme::LineElement>, ch| {
        level.resolve(ch).map(|el| el.cascade(&theme.line))
    };
    let major_0 = grid(&theme.plot.panel_grid_major, 0);
    let minor_0 = grid(&theme.plot.panel_grid_minor, 0);
    let major_1 = grid(&theme.plot.panel_grid_major, 1);
    let minor_1 = grid(&theme.plot.panel_grid_minor, 1);

    if let Some(c) = projection.as_custom() {
        // Custom projections supply graticules directly — skip the
        // per-break loop. Each bucket is pre-clipped against the
        // trimmed outline via clipper2 before stroking, so the
        // boundary is exact even if the user's polylines extend past
        // the polygon. Minors drawn first so majors layer on top.
        draw_custom_graticules(
            scene,
            c,
            panel,
            scales.channel_0,
            scales.channel_1,
            major_0.as_ref(),
            minor_0.as_ref(),
            major_1.as_ref(),
            minor_1.as_ref(),
            &theme.line,
            &theme.palette,
            dpi,
            anchors,
        );
    } else {
        if let Some(scale) = scales.channel_0 {
            draw_grid_lines(
                scene,
                scale,
                0,
                channel_extent_pt(projection, panel, 0, dpi),
                |frac| channel_grid_path(projection, panel, 0, frac),
                major_0.as_ref(),
                minor_0.as_ref(),
                &theme.line,
                &theme.palette,
                dpi,
                anchors,
            );
        }
        if let Some(scale) = scales.channel_1 {
            draw_grid_lines(
                scene,
                scale,
                1,
                channel_extent_pt(projection, panel, 1, dpi),
                |frac| channel_grid_path(projection, panel, 1, frac),
                major_1.as_ref(),
                minor_1.as_ref(),
                &theme.line,
                &theme.palette,
                dpi,
                anchors,
            );
        }
        if let Some(scale) = scales.channel_2 {
            let major_2 = grid(&theme.plot.panel_grid_major, 2);
            let minor_2 = grid(&theme.plot.panel_grid_minor, 2);
            draw_grid_lines(
                scene,
                scale,
                2,
                channel_extent_pt(projection, panel, 2, dpi),
                |frac| channel_grid_path(projection, panel, 2, frac),
                major_2.as_ref(),
                minor_2.as_ref(),
                &theme.line,
                &theme.palette,
                dpi,
                anchors,
            );
        }
    }
    scene.pop_layer();
}

/// Stroke the panel outline — the boundary of the plotting area, and
/// the same path the geoms are clipped against when they are clipped.
/// `theme.plot.panel_border` set to `Element::Blank` skips it. The
/// border takes its styling from `panel_border` but its corner radius
/// from `panel_background` (see [`panel_corner_radius_px`]), so the
/// stroke always traces the fill and the clip; `panel_border`'s own
/// `corner_radius` is ignored. A side draws only where the border
/// sets both a width and a color.
pub(crate) fn draw_panel_outline(
    scene: &mut dyn SceneBuilder,
    projection: &Projection,
    panel: Rect,
    scales: PanelScales<'_>,
    dpi: f64,
    theme: &Theme,
) {
    if panel.x1 <= panel.x0 || panel.y1 <= panel.y0 {
        return;
    }
    let Some(border) = theme.plot.panel_border.as_set() else {
        return;
    };
    let border = &border.cascade(&theme.rect);
    let radius_px = panel_corner_radius_px(theme, dpi);
    let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
    scene.push_pick_scope(&part_scope(PlotPart::PanelOutline));
    match projection {
        Projection::Cartesian => {
            stroke_rect_sides_with_radius(
                scene,
                &specified_border(border),
                &theme.rect,
                &theme.palette,
                panel,
                radius_px,
                dpi,
                anchors,
            );
        }
        // A non-rectangular outline has no axis-aligned sides;
        // per-side widths have no meaning on it, so it strokes
        // uniformly.
        Projection::Polar(_) | Projection::Custom(_) | Projection::Ternary(_) => {
            let outline_path = panel_outline_path(
                projection,
                panel,
                radius_px,
                scales.channel_0,
                scales.channel_1,
            );
            stroke_rect_element_border(
                scene,
                border,
                &theme.rect,
                &theme.palette,
                &outline_path,
                dpi,
                anchors,
            );
        }
    }
    scene.pop_pick_scope();
}

#[allow(clippy::too_many_arguments)]
fn fill_rect_element(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    palette: &crate::plot::theme::Palette,
    path: &Path,
    fill_rule: FillRule,
    bounds: Rect,
    anchors: crate::plot::theme::LengthAnchors,
    dpi: f64,
) {
    // `rect.fill` is `Option<ThemeColor>` — `None` after cascade
    // means an explicitly transparent interior (no fill drawn).
    let Some(fill) = rect.fill.clone() else {
        return;
    };
    let brush = Brush::Solid(fill.resolve(palette));
    super::fill_with_filter(
        scene,
        rect.filter.as_ref(),
        fill_rule,
        &brush,
        path,
        bounds,
        palette,
        anchors,
        dpi,
    );
}

/// Stroke a [`RectElement`]'s scalar border uniformly along `path`.
/// Draws nothing unless the element sets both `color` and
/// `linewidth_pt` — the theme's rule that a border exists only where
/// both are specified.
fn stroke_rect_element_border(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    root: &RectElement,
    palette: &crate::plot::theme::Palette,
    path: &Path,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    let (Some(lw), Some(color)) = (rect.linewidth_pt, rect.color.as_ref()) else {
        return;
    };
    if lw.resolve(anchors.line_width_pt, anchors) <= 0.0 {
        return;
    }
    let stroke = stroke_from_rect_border(rect, root, dpi, anchors);
    let brush = Brush::Solid(color.resolve(palette));
    let style = rect.style.unwrap_or(LineStyle::Single);
    stroke_path_styled(scene, &stroke, style, &brush, path);
}

/// Restrict a [`RectElement`]'s border to the sides that resolve both
/// a width and a color, zeroing every other side. The theme documents
/// that a border exists only where both are set; the per-side stroker
/// fills any gap from the concrete defaults (1pt ink), so a painter
/// honoring the rule passes its element through here first.
pub(crate) fn specified_border(rect: &RectElement) -> RectElement {
    let widths = rect.side_widths_pt();
    let colors = rect.side_colors();
    let zero = Some(crate::plot::theme::Length::Abs(0.0));
    RectElement {
        border_widths_pt: Some(std::array::from_fn(|i| match (widths[i], &colors[i]) {
            (Some(w), Some(_)) => Some(w),
            _ => zero,
        })),
        ..rect.clone()
    }
}

/// Scale a stroke's absolute dash pattern to a new width — kurbo
/// dashes are absolute units, and patterns built for the full width
/// shrink with a [`LineStyle::Double`] sub-stroke. A zero-width
/// source keeps its pattern unscaled, since there is no ratio to
/// apply.
fn stroke_at_width(stroke: &Stroke, width: f64) -> Stroke {
    let mut sub = stroke.clone();
    sub.width = width;
    if stroke.width > 0.0 && stroke.width.is_finite() {
        let ratio = width / stroke.width;
        sub.dash_pattern.iter_mut().for_each(|d| *d *= ratio);
        sub.dash_offset *= ratio;
    }
    sub
}

/// Stroke one straight segment from a themed line, decomposing a
/// [`LineStyle::Double`] into two parallel strokes at ±⅓ of the width
/// along the segment's normal.
pub(crate) fn stroke_segment_styled(
    scene: &mut dyn SceneBuilder,
    stroke: &Stroke,
    style: LineStyle,
    brush: &Brush,
    p0: Point,
    p1: Point,
) {
    if style == LineStyle::Single {
        let mut path = Path::new();
        path.move_to(p0);
        path.line_to(p1);
        scene.stroke(stroke, Affine::IDENTITY, brush, None, &path, PickId::Skip);
        return;
    }
    let (dx, dy) = (p1.x - p0.x, p1.y - p0.y);
    let len = dx.hypot(dy);
    for &(sub_w, off) in style.substrokes(stroke.width).iter().take(style.count()) {
        let (ox, oy) = if len > 0.0 {
            (-dy / len * off, dx / len * off)
        } else {
            (0.0, 0.0)
        };
        let mut path = Path::new();
        path.move_to(Point::new(p0.x + ox, p0.y + oy));
        path.line_to(Point::new(p1.x + ox, p1.y + oy));
        scene.stroke(
            &stroke_at_width(stroke, sub_w),
            Affine::IDENTITY,
            brush,
            None,
            &path,
            PickId::Skip,
        );
    }
}

/// Stroke a path from a themed line under its [`LineStyle`]. A path
/// lying on one straight line — a segment, a collinear polyline —
/// strokes twice translated along its normal, exactly as
/// [`stroke_segment_styled`] offsets a segment. Anything else — a
/// polar grid circle, the circular panel outline — strokes twice
/// scaled about its bounding-box center, which is exact for circles
/// and the only reading a `Double` has on a curved path. A path with
/// no extent to offset or scale against strokes once at full width.
pub(crate) fn stroke_path_styled(
    scene: &mut dyn SceneBuilder,
    stroke: &Stroke,
    style: LineStyle,
    brush: &Brush,
    path: &Path,
) {
    if style == LineStyle::Single {
        scene.stroke(stroke, Affine::IDENTITY, brush, None, path, PickId::Skip);
        return;
    }
    let subs = style.substrokes(stroke.width);
    let subs = &subs[..style.count()];
    if let Some(normal) = collinear_normal(path) {
        for &(sub_w, off) in subs {
            scene.stroke(
                &stroke_at_width(stroke, sub_w),
                Affine::translate(normal * off),
                brush,
                None,
                path,
                PickId::Skip,
            );
        }
        return;
    }
    let bbox = crate::path::bounding_box(path);
    let center = bbox.center();
    // Scale about whichever axis has extent; a path with none has
    // nothing a scaled copy could separate from.
    let half = if bbox.width() > DEGENERATE_EXTENT_PX {
        bbox.width() / 2.0
    } else {
        bbox.height() / 2.0
    };
    if half.is_nan() || half <= DEGENERATE_EXTENT_PX {
        scene.stroke(stroke, Affine::IDENTITY, brush, None, path, PickId::Skip);
        return;
    }
    for &(sub_w, off) in subs {
        // Scale the geometry about its center so a circle's
        // sub-strokes land at radius ± off. An inner sub-stroke that
        // would collapse through the center is skipped rather than
        // drawn as a point.
        let k = (half + off) / half;
        if k <= 0.0 {
            continue;
        }
        let transform = Affine::translate(center.to_vec2())
            * Affine::scale(k)
            * Affine::translate(-center.to_vec2());
        scene.stroke(
            &stroke_at_width(stroke, sub_w),
            transform,
            brush,
            None,
            path,
            PickId::Skip,
        );
    }
}

/// Below this extent (px) a path has no usable span along an axis.
const DEGENERATE_EXTENT_PX: f64 = 1e-6;

/// The unit normal of the straight line every point of `path` lies
/// on, oriented as [`stroke_segment_styled`] orients a segment's, or
/// `None` when the points are not collinear or all coincide.
fn collinear_normal(path: &Path) -> Option<crate::geometry::Vec2> {
    use crate::path::PathEl;
    let points = || {
        path.elements().iter().flat_map(|el| {
            let (pts, n) = match *el {
                PathEl::MoveTo(p) | PathEl::LineTo(p) => ([p, p, p], 1),
                PathEl::QuadTo(a, b) => ([a, b, b], 2),
                PathEl::CurveTo(a, b, c) => ([a, b, c], 3),
                PathEl::ClosePath => ([Point::ZERO; 3], 0),
            };
            pts.into_iter().take(n)
        })
    };
    let p0 = points().next()?;
    let far = points().max_by(|a, b| {
        (*a - p0)
            .hypot2()
            .partial_cmp(&(*b - p0).hypot2())
            .unwrap_or(std::cmp::Ordering::Equal)
    })?;
    let len = (far - p0).hypot();
    if len.is_nan() || len <= DEGENERATE_EXTENT_PX {
        return None;
    }
    let dir = (far - p0) / len;
    let tolerance = len * 1e-9 + DEGENERATE_EXTENT_PX;
    points()
        .all(|p| dir.cross(p - p0).abs() <= tolerance)
        .then(|| crate::geometry::Vec2::new(-dir.y, dir.x))
}

/// Resolve a [`RectElement`]'s corner radius to px, with the concrete
/// default as fallback. Shared by every paint site that wants the
/// fill path and the border chains to agree on the shape.
pub(crate) fn rect_element_corner_radius_px(
    rect: &RectElement,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> f64 {
    let defaults = crate::plot::theme::rect_concrete_defaults();
    let radius_pt = rect
        .corner_radius
        .or(defaults.corner_radius)
        .map(|l| l.resolve(0.0, anchors))
        .unwrap_or(0.0);
    (radius_pt * dpi / 72.0).max(0.0)
}

/// Stroke a [`RectElement`]'s border over an axis-aligned rect,
/// honoring the per-side `border_widths_pt` / `border_colors` /
/// `border_linetypes`. A border uniform in width, color and dash
/// strokes as one closed path so `corner_radius` cooperates; mixed
/// per-side styles group into contiguous same-style polyline chains
/// (T → R → B → L) with sharp corners, the markdown block border's
/// approach. A side whose width resolves to 0 is not drawn.
///
/// This is the border half of a frame whose fill the caller paints
/// through [`fill_with_filter`](super::fill_with_filter): when the
/// cascaded rect has a fill, that fill carries the rect's filter and
/// the border draws plain, so the effect lands once rather than once
/// per primitive. A rect with no fill filters its border.
pub(crate) fn stroke_rect_element_sides(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    root: &RectElement,
    palette: &crate::plot::theme::Palette,
    area: Rect,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    let rect = &rect.cascade(root);
    let radius_px = rect_element_corner_radius_px(rect, dpi, anchors);
    if rect.fill.is_some() {
        stroke_rect_sides_unfiltered(scene, rect, root, palette, area, radius_px, dpi, anchors);
    } else {
        stroke_rect_sides_with_radius(scene, rect, root, palette, area, radius_px, dpi, anchors);
    }
}

/// [`stroke_rect_element_sides`] with the corner radius supplied by
/// the caller rather than read from `rect` — for a border whose shape
/// another element owns, as the panel border's is owned by the panel
/// background. The border is the whole element here, so it always
/// carries the rect's filter; a border with no visible width pushes
/// no filter layer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_rect_sides_with_radius(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    root: &RectElement,
    palette: &crate::plot::theme::Palette,
    area: Rect,
    radius_px: f64,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    let rect = &rect.cascade(root);
    let max_w = side_widths_px(rect, dpi, anchors)
        .into_iter()
        .fold(0.0_f64, f64::max);
    if max_w <= 0.0 {
        return;
    }
    // The layer clip is the element's area plus the widest border's
    // outer half.
    super::with_element_filter(
        scene,
        rect.filter.as_ref(),
        area.inflate(max_w / 2.0, max_w / 2.0),
        palette,
        anchors,
        dpi,
        |scene| {
            stroke_rect_sides_unfiltered(scene, rect, root, palette, area, radius_px, dpi, anchors);
        },
    );
}

/// Paint a [`RectElement`] as one unit — the fill along `fill_path`,
/// then the per-side border over `area` (see
/// [`stroke_rect_element_sides`]) — with the rect's filter applied
/// once to the pair rather than to each primitive. An inner glow is a
/// fill effect, so it glows the fill and the border draws over it
/// plain.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_rect_element_with_sides(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    root: &RectElement,
    palette: &crate::plot::theme::Palette,
    fill_path: &Path,
    area: Rect,
    radius_px: f64,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    let rect = &rect.cascade(root);
    let brush = rect.fill.as_ref().map(|f| Brush::Solid(f.resolve(palette)));
    let max_w = side_widths_px(rect, dpi, anchors)
        .into_iter()
        .fold(0.0_f64, f64::max);
    let inner_glow = matches!(
        rect.filter,
        Some(agalma::filter::Filter::Single(
            agalma::filter::FilterPrimitive::InnerGlow { .. }
        ))
    );
    if inner_glow || rect.filter.is_none() {
        let Some(brush) = &brush else {
            // No fill means no silhouette to glow inside: the border
            // path draws it and reports the dropped effect.
            stroke_rect_sides_with_radius(
                scene, rect, root, palette, area, radius_px, dpi, anchors,
            );
            return;
        };
        super::fill_with_filter(
            scene,
            rect.filter.as_ref(),
            FillRule::NonZero,
            brush,
            fill_path,
            area,
            palette,
            anchors,
            dpi,
        );
        stroke_rect_sides_unfiltered(scene, rect, root, palette, area, radius_px, dpi, anchors);
        return;
    }
    if brush.is_none() && max_w <= 0.0 {
        return;
    }
    super::with_element_filter(
        scene,
        rect.filter.as_ref(),
        area.inflate(max_w / 2.0, max_w / 2.0),
        palette,
        anchors,
        dpi,
        |scene| {
            if let Some(brush) = &brush {
                scene.fill(
                    FillRule::NonZero,
                    Affine::IDENTITY,
                    brush,
                    None,
                    fill_path,
                    PickId::Skip,
                );
            }
            stroke_rect_sides_unfiltered(scene, rect, root, palette, area, radius_px, dpi, anchors);
        },
    );
}

/// A cascaded rect's four border widths in px (T, R, B, L), with the
/// concrete default covering a rect that sets none. A relative width
/// reads against the root line's width, like every other linewidth.
pub(crate) fn side_widths_px(
    rect: &RectElement,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) -> [f64; 4] {
    let defaults = crate::plot::theme::rect_concrete_defaults();
    let pt_to_px = dpi / 72.0;
    rect.side_widths_pt().map(|w| {
        w.or(defaults.linewidth_pt)
            .map(|l| l.resolve(anchors.line_width_pt, anchors) * pt_to_px)
            .unwrap_or(0.0)
    })
}

/// The per-side border stroke with no filter handling — the body the
/// filtered entry points wrap.
#[allow(clippy::too_many_arguments)]
fn stroke_rect_sides_unfiltered(
    scene: &mut dyn SceneBuilder,
    rect: &RectElement,
    root: &RectElement,
    palette: &crate::plot::theme::Palette,
    area: Rect,
    radius_px: f64,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    use crate::plot::theme::rect_concrete_defaults;
    let rect = &rect.cascade(root);
    let defaults = rect_concrete_defaults();
    // `side_widths_pt` already falls back to `linewidth_pt`.
    let widths_px = side_widths_px(rect, dpi, anchors);
    if widths_px.iter().all(|&w| w <= 0.0) {
        return;
    }
    let colors = rect.side_colors().map(|c| {
        c.or_else(|| defaults.color.clone())
            .expect("rect color default")
            .resolve(palette)
    });
    let linetypes = rect.side_linetypes().map(|l| {
        l.or_else(|| defaults.linetype.clone())
            .expect("rect linetype default")
    });
    let styles = rect
        .side_styles()
        .map(|s| s.or(defaults.style).expect("rect style default"));
    // The style one side strokes with; contiguous sides sharing one
    // draw as a single chain.
    let side_style = |i: usize| (widths_px[i], colors[i], linetypes[i].clone(), styles[i]);

    if (1..4).all(|i| side_style(i) == side_style(0)) {
        let stroke = crate::plot::geom::resolve::build_stroke_for_pattern(
            widths_px[0],
            crate::stroke::Cap::Butt,
            crate::stroke::Join::Miter,
            &linetypes[0],
            0.0,
            dpi,
        );
        if styles[0] == crate::plot::theme::LineStyle::Double {
            // Two outlines at ±⅓ of the width; each sub-stroke's own
            // joins miter the corners.
            for &(sub_w, off) in styles[0]
                .substrokes(widths_px[0])
                .iter()
                .take(styles[0].count())
            {
                let area = area.inset(-off);
                let radius_px = (radius_px + off).max(0.0);
                let path: Path = if radius_px > 0.0 {
                    crate::primitives::rounded_rect(area, radius_px)
                } else {
                    area.to_path(0.0)
                };
                scene.stroke(
                    &stroke_at_width(&stroke, sub_w),
                    Affine::IDENTITY,
                    &Brush::Solid(colors[0]),
                    None,
                    &path,
                    PickId::Skip,
                );
            }
        } else {
            let path: Path = if radius_px > 0.0 {
                crate::primitives::rounded_rect(area, radius_px)
            } else {
                area.to_path(0.0)
            };
            scene.stroke(
                &stroke,
                Affine::IDENTITY,
                &Brush::Solid(colors[0]),
                None,
                &path,
                PickId::Skip,
            );
        }
        return;
    }

    // Side i runs from corner i to corner i+1: T, R, B, L.
    let corners = [
        crate::geometry::Point::new(area.x0, area.y0),
        crate::geometry::Point::new(area.x1, area.y0),
        crate::geometry::Point::new(area.x1, area.y1),
        crate::geometry::Point::new(area.x0, area.y1),
    ];
    let mut i = 0;
    while i < 4 {
        let style = side_style(i);
        if style.0 <= 0.0 {
            i += 1;
            continue;
        }
        let stroke = crate::plot::geom::resolve::build_stroke_for_pattern(
            style.0,
            crate::stroke::Cap::Butt,
            crate::stroke::Join::Miter,
            &style.2,
            0.0,
            dpi,
        );
        // A double side strokes as two parallel segments rather than
        // chaining: offsetting a chain's corners is undefined, and a
        // double side's neighbors usually differ anyway.
        if style.3 == crate::plot::theme::LineStyle::Double {
            stroke_segment_styled(
                scene,
                &stroke,
                style.3,
                &Brush::Solid(style.1),
                corners[i],
                corners[(i + 1) % 4],
            );
            i += 1;
            continue;
        }
        let mut path = Path::new();
        path.move_to(corners[i]);
        let mut j = i;
        while j < 4 && side_style(j) == style {
            path.line_to(corners[(j + 1) % 4]);
            j += 1;
        }
        scene.stroke(
            &stroke,
            Affine::IDENTITY,
            &Brush::Solid(style.1),
            None,
            &path,
            PickId::Skip,
        );
        i = j;
    }
}

/// Stroke one channel's grid lines: the scale's minor breaks, then its
/// major breaks, so a major painted at the same frac wins on top.
/// `major` / `minor` are optional theme elements — `None` (Blank or
/// unresolved) suppresses that level entirely.
///
/// `channel` is the `PerChannel` coordinate the theme files these elements
/// under, and is what the part frame reports, so a hit on a gridline names
/// the theme slot that styled it.
#[allow(clippy::too_many_arguments)]
fn draw_grid_lines<F>(
    scene: &mut dyn SceneBuilder,
    scale: &Scale,
    channel: u8,
    axis_len_pt: f64,
    mut path_at: F,
    major: Option<&LineElement>,
    minor: Option<&LineElement>,
    root: &LineElement,
    palette: &crate::plot::theme::Palette,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) where
    F: FnMut(f64) -> Option<Path>,
{
    use crate::plot::theme::line_concrete_defaults;
    let line_defaults = line_concrete_defaults();
    let resolve_color = |el: &LineElement| {
        let c = el
            .color
            .clone()
            .or_else(|| line_defaults.color.clone())
            .expect("line color default");
        Brush::Solid(c.resolve(palette))
    };
    let style_of = |el: &LineElement| {
        el.style
            .or(line_defaults.style)
            .expect("line style default")
    };
    let minor_resolved = minor.map(|el| {
        (
            stroke_from_line_element(el, root, dpi, anchors),
            resolve_color(el),
            style_of(el),
            crate::plot::chrome::ElementFilterCtx::from_parts(
                el.filter.as_ref(),
                palette,
                anchors,
                dpi,
            ),
        )
    });
    let major_resolved = major.map(|el| {
        (
            stroke_from_line_element(el, root, dpi, anchors),
            resolve_color(el),
            style_of(el),
            crate::plot::chrome::ElementFilterCtx::from_parts(
                el.filter.as_ref(),
                palette,
                anchors,
                dpi,
            ),
        )
    });

    // The breaks a level draws, as (break index, path). `enumerate`
    // before the guards, so the ordinal addresses the scale's own break
    // list — see the note in `chrome::axis::draw`.
    let mut level_paths = |breaks: Vec<Value>| -> Vec<(usize, Path)> {
        breaks
            .into_iter()
            .enumerate()
            .filter_map(|(break_index, v)| {
                if matches!(v, Value::Null) {
                    return None;
                }
                let frac = scale
                    .map_break(&v)
                    .as_number()
                    .filter(|f| f.is_finite() && (0.0..=1.0).contains(f))?;
                Some((break_index, path_at(frac)?))
            })
            .collect()
    };

    // A level's filter wraps all its lines as one group layer, the way
    // the element styles them. Where lines cross — polar spokes meet
    // at the centre — the group reads as one element rather than as
    // lines stacking their effects over each other.
    let draw_level = |scene: &mut dyn SceneBuilder,
                      part: PlotPart,
                      paths: &[(usize, Path)],
                      (stroke, brush, style, filter): &(
        Stroke,
        Brush,
        crate::plot::theme::LineStyle,
        Option<crate::plot::chrome::ElementFilterCtx>,
    )| {
        let Some(bounds) = paths
            .iter()
            .map(|(_, path)| crate::path::bounding_box(path))
            .reduce(|a, b| a.union(b))
        else {
            return;
        };
        scene.push_pick_scope(&part_scope_for_channel(part, channel));
        let draw = |scene: &mut dyn SceneBuilder| {
            for (break_index, path) in paths {
                scene.push_pick_scope(&item_scope(*break_index as u32));
                stroke_path_styled(scene, stroke, *style, brush, path);
                scene.pop_pick_scope();
            }
        };
        match filter {
            Some(filter) => filter.wrap(
                scene,
                bounds.inflate(stroke.width / 2.0, stroke.width / 2.0),
                draw,
            ),
            None => draw(scene),
        }
        scene.pop_pick_scope();
    };

    if let Some(resolved) = &minor_resolved {
        let paths = level_paths(scale.minor_breaks_for_extent(axis_len_pt));
        draw_level(scene, PlotPart::GridMinor, &paths, resolved);
    }
    if let Some(resolved) = &major_resolved {
        let paths = level_paths(scale.breaks_for_extent(axis_len_pt));
        draw_level(scene, PlotPart::GridMajor, &paths, resolved);
    }
}

/// Draw the four user-supplied graticule buckets for a custom
/// projection. Each bucket is resolved through the bound scales,
/// clipped against the trimmed outline polygon via clipper2, and
/// stroked through the matching theme element. Minor first, major
/// after, so coincident lines layer correctly.
#[allow(clippy::too_many_arguments)]
fn draw_custom_graticules(
    scene: &mut dyn SceneBuilder,
    c: &crate::plot::projection::CustomProjection,
    panel: Rect,
    x_scale: Option<&Scale>,
    y_scale: Option<&Scale>,
    major_x: Option<&LineElement>,
    minor_x: Option<&LineElement>,
    major_y: Option<&LineElement>,
    minor_y: Option<&LineElement>,
    root: &LineElement,
    palette: &crate::plot::theme::Palette,
    dpi: f64,
    anchors: crate::plot::theme::LengthAnchors,
) {
    // Resolve the trimmed outline rings once — used as the clip
    // polygon for every graticule bucket below.
    let outline_rings_frac = c.resolved_outline_fracs(x_scale, y_scale);
    if outline_rings_frac.is_empty() {
        return;
    }
    let panel_w = panel.x1 - panel.x0;
    let panel_h = panel.y1 - panel.y0;
    let to_px = |xf: f64, yf: f64| Point::new(panel.x0 + xf * panel_w, panel.y1 - yf * panel_h);
    let outline_rings_px: Vec<Vec<Point>> = outline_rings_frac
        .iter()
        .map(|ring| ring.iter().map(|(xf, yf)| to_px(*xf, *yf)).collect())
        .collect();
    let outline_refs: Vec<&[Point]> = outline_rings_px.iter().map(|r| r.as_slice()).collect();

    use crate::plot::theme::line_concrete_defaults;
    let line_defaults = line_concrete_defaults();
    let resolve_color = |el: &LineElement| -> Brush {
        let c = el
            .color
            .clone()
            .or_else(|| line_defaults.color.clone())
            .expect("line color default");
        Brush::Solid(c.resolve(palette))
    };
    // Render a bucket: resolve every polyline through scales, convert
    // to panel-pixel space, clip against the outline, stroke.
    let mut render = |lines: &[Vec<crate::scales::geometry::Coord>], el: Option<&LineElement>| {
        let Some(el) = el else { return };
        let stroke = stroke_from_line_element(el, root, dpi, anchors);
        let style = el
            .style
            .or(crate::plot::theme::line_concrete_defaults().style)
            .expect("line style default");
        let brush = resolve_color(el);
        if lines.is_empty() {
            return;
        }
        let resolved_px: Vec<Vec<Point>> = lines
            .iter()
            .map(|line| {
                c.resolve_graticule(line, x_scale, y_scale)
                    .into_iter()
                    .map(|(xf, yf)| to_px(xf, yf))
                    .collect::<Vec<Point>>()
            })
            .collect();
        let line_refs: Vec<&[Point]> = resolved_px.iter().map(|l| l.as_slice()).collect();
        let clipped = crate::primitives::clip_polylines_to_polygon(&line_refs, &outline_refs);
        let draw = |scene: &mut dyn SceneBuilder| {
            for poly in &clipped {
                if poly.len() < 2 {
                    continue;
                }
                let mut path = Path::new();
                path.move_to(poly[0]);
                for p in &poly[1..] {
                    path.line_to(*p);
                }
                stroke_path_styled(scene, &stroke, style, &brush, &path);
            }
        };
        // A bucket's graticules blur or shadow as one group, clipped
        // against the panel they are drawn inside.
        match crate::plot::chrome::ElementFilterCtx::from_parts(
            el.filter.as_ref(),
            palette,
            anchors,
            dpi,
        ) {
            Some(filter) => filter.wrap(scene, panel, draw),
            None => draw(scene),
        }
    };

    // Minors first so coincident majors layer on top — matches
    // `draw_grid_lines`'s ordering.
    render(&c.x_minor, minor_x);
    render(&c.y_minor, minor_y);
    render(&c.x_major, major_x);
    render(&c.y_major, major_y);
}

// ─── Per-projection geometry ────────────────────────────────────────────────

/// Closed path tracing the boundary of the plotting area. Used for
/// background fill, panel outline stroke, and the geom clip mask.
/// `corner_radius_px` rounds the Cartesian panel's four corners; for
/// polar projections it rounds the line-to-arc joins of partial
/// wedges (and the vertex-to-vertex joins of chord-style polygons) —
/// full disks and full annuli have no corners and the radius is a
/// no-op there.
///
/// `x_scale` / `y_scale` are the resolved scales for the projection's
/// two channels (in `consume_channels` order). They are consulted only
/// by [`Projection::Custom`](crate::plot::projection::Projection::Custom),
/// which resolves its data-space outline through them and trims against
/// the visible panel rect. Other projections ignore them; passing
/// `None` for both is the right call when no resolver is available
/// (Cartesian / Polar fall back to their fixed-shape outlines).
pub(crate) fn panel_outline_path(
    projection: &Projection,
    panel: Rect,
    corner_radius_px: f64,
    x_scale: Option<&Scale>,
    y_scale: Option<&Scale>,
) -> Path {
    match projection {
        Projection::Cartesian => {
            if corner_radius_px > 0.0 {
                crate::primitives::rounded_rect(panel, corner_radius_px)
            } else {
                panel.to_path(0.0)
            }
        }
        Projection::Polar(p) => {
            let path = polar_panel_outline(p, panel);
            if corner_radius_px > 0.0 {
                crate::primitives::round_path_corners(
                    &path,
                    crate::primitives::CornerRounding {
                        max_cut: corner_radius_px,
                        ..crate::primitives::CornerRounding::default()
                    },
                )
            } else {
                path
            }
        }
        Projection::Custom(c) => custom_panel_outline(c, panel, x_scale, y_scale),
        Projection::Ternary(t) => {
            let [va, vb, vc] = t.vertices(panel);
            let mut path = Path::new();
            path.move_to(va);
            path.line_to(vb);
            path.line_to(vc);
            path.close_path();
            if corner_radius_px > 0.0 {
                crate::primitives::round_path_corners(
                    &path,
                    crate::primitives::CornerRounding {
                        max_cut: corner_radius_px,
                        ..crate::primitives::CornerRounding::default()
                    },
                )
            } else {
                path
            }
        }
    }
}

/// Build the panel-outline `Path` for a custom projection: resolve the
/// data-space outline through the bound scales, trim against the
/// visible panel rect, project each remaining ring to panel pixels,
/// emit one `MoveTo … ClosePath` subpath per ring. Returns an empty
/// path when the outline doesn't overlap the visible area (geoms get
/// clipped to nothing, which is the right visual outcome — there's no
/// drawing surface).
fn custom_panel_outline(
    c: &crate::plot::projection::CustomProjection,
    panel: Rect,
    x_scale: Option<&Scale>,
    y_scale: Option<&Scale>,
) -> Path {
    let rings = c.resolved_outline_fracs(x_scale, y_scale);
    let mut path = Path::new();
    let panel_w = panel.x1 - panel.x0;
    let panel_h = panel.y1 - panel.y0;
    for ring in &rings {
        if ring.len() < 3 {
            continue;
        }
        let mut first = true;
        for (xf, yf) in ring {
            let px = panel.x0 + xf * panel_w;
            let py = panel.y1 - yf * panel_h;
            if first {
                path.move_to(Point::new(px, py));
                first = false;
            } else {
                path.line_to(Point::new(px, py));
            }
        }
        path.close_path();
    }
    path
}

/// Resolve the panel's corner radius in px. `theme.plot.panel_background`
/// is the one source of it: the background fill, the panel border and
/// the geom clip all round their corners by this value, so the three
/// always trace the same outline. Returns 0 when the background is
/// `Element::Blank` or has sharp corners.
pub(crate) fn panel_corner_radius_px(theme: &Theme, dpi: f64) -> f64 {
    theme.plot.panel_background.as_set().map_or(0.0, |bg| {
        rect_element_corner_radius_px(
            &bg.cascade(&theme.rect),
            dpi,
            crate::plot::theme::LengthAnchors::from_theme(theme),
        )
    })
}

/// Grid line for `channel` (0 or 1) at fraction `frac` ∈ [0, 1].
/// Returns `None` when the grid line should be omitted (e.g., the
/// full-circle duplicate at `theta_frac == 1`, or a degenerate
/// zero-radius ring).
pub(crate) fn channel_grid_path(
    projection: &Projection,
    panel: Rect,
    channel: usize,
    frac: f64,
) -> Option<Path> {
    if !frac.is_finite() || !(0.0..=1.0).contains(&frac) {
        return None;
    }
    match projection {
        Projection::Cartesian => Some(cartesian_grid(panel, channel, frac)),
        Projection::Polar(p) => polar_grid(p, panel, channel, frac),
        // Custom projections supply their graticules directly; the
        // per-break grid path is unused.
        Projection::Custom(_) => None,
        Projection::Ternary(t) => ternary_grid(t, panel, channel, frac),
    }
}

// ─── Ternary ────────────────────────────────────────────────────────────────

/// Grid line for one ternary channel at fraction `frac`: the line of
/// constant weight `frac` for that channel's vertex, running parallel
/// to the opposite edge between the two edges adjacent to the vertex.
/// Returns `None` at the degenerate endpoints — `frac == 0` is the
/// opposite edge itself (already the outline) and `frac == 1`
/// collapses to the vertex.
fn ternary_grid(
    t: &crate::plot::projection::TernaryProjection,
    panel: Rect,
    channel: usize,
    frac: f64,
) -> Option<Path> {
    if frac <= 0.0 || frac >= 1.0 || channel > 2 {
        return None;
    }
    let rest = 1.0 - frac;
    // Weights (w_a, w_b, w_c) of the two endpoints: the channel's
    // weight fixed at `frac`, the other two split between 0 and the
    // remainder, which puts each endpoint on one edge adjacent to the
    // channel's vertex.
    let (u, v) = match channel {
        0 => ((frac, rest, 0.0), (frac, 0.0, rest)),
        1 => ((rest, frac, 0.0), (0.0, frac, rest)),
        _ => ((rest, 0.0, frac), (0.0, rest, frac)),
    };
    let (x0, y0) = t.barycentric_point(panel, u.0, u.1, u.2);
    let (x1, y1) = t.barycentric_point(panel, v.0, v.1, v.2);
    Some(segment(Point::new(x0, y0), Point::new(x1, y1)))
}

// The rendered extent a channel's break target resolves against — the
// same physical length the channel's axis draws into, so gridlines
// and ticks land on the same breaks. Cartesian: the panel edge along
// the channel. Polar: the swept arc at the outer ring for the angular
// channel, the radial span for the radius channel.
fn channel_extent_pt(projection: &Projection, panel: Rect, channel: u8, dpi: f64) -> f64 {
    let px = match projection {
        Projection::Polar(p) => {
            let g = p.geometry(panel);
            let angular = (channel == 0) == (p.angle_channel() != "y");
            if angular {
                (p.theta_end() - p.theta_start()).abs() * g.r_outer
            } else {
                g.r_outer - g.r_inner
            }
        }
        // Every ternary channel runs the full length of an edge, and
        // all three edges are the same length.
        Projection::Ternary(t) => {
            let [va, vb, _] = t.vertices(panel);
            va.distance(vb)
        }
        _ => {
            if channel == 0 {
                panel.x1 - panel.x0
            } else {
                panel.y1 - panel.y0
            }
        }
    };
    crate::plot::chrome::linear_axis::px_to_pt(px, dpi)
}

// ─── Cartesian ──────────────────────────────────────────────────────────────

fn cartesian_grid(panel: Rect, channel: usize, frac: f64) -> Path {
    let w = panel.x1 - panel.x0;
    let h = panel.y1 - panel.y0;
    if channel == 0 {
        let x = panel.x0 + frac * w;
        segment(Point::new(x, panel.y0), Point::new(x, panel.y1))
    } else {
        let y = panel.y1 - frac * h;
        segment(Point::new(panel.x0, y), Point::new(panel.x1, y))
    }
}

// ─── Polar ──────────────────────────────────────────────────────────────────

fn polar_grid(p: &PolarProjection, panel: Rect, channel: usize, frac: f64) -> Option<Path> {
    let g = p.geometry(panel);
    let span = p.theta_end() - p.theta_start();
    let is_full_circle = (span.abs() - std::f64::consts::TAU).abs() < 1e-6;
    let is_chord = matches!(p.edge_style(), PolarEdgeStyle::Chord);

    if channel == 0 {
        // Spoke at theta_for_frac(frac), from r_inner to r_outer. Skip
        // the full-circle duplicate at frac=1 (same physical spoke as 0).
        if is_full_circle && frac >= 1.0 - 1e-9 {
            return None;
        }
        let theta = p.theta_for_frac(frac);
        let centre = Point::new(g.cx, g.cy);
        let p_in = PolarProjection::polar_point(centre, g.r_inner, theta);
        let p_out = PolarProjection::polar_point(centre, g.r_outer, theta);
        Some(segment(p_in, p_out))
    } else {
        // Ring at radius r_inner + frac * (r_outer - r_inner).
        let r_px = g.r_inner + frac * (g.r_outer - g.r_inner);
        if r_px <= 0.0 {
            return None;
        }
        let centre = Point::new(g.cx, g.cy);
        Some(if is_chord && !p.theta_break_fracs().is_empty() {
            polar_polygon_ring(p, centre, r_px, is_full_circle)
        } else if is_full_circle {
            circle(centre, r_px)
        } else {
            // Negate so the math-convention CCW arc renders as the
            // visual sweep (consistent with how the projection maps
            // angles into screen y-down space).
            arc(centre, r_px, -p.theta_start(), -span)
        })
    }
}

/// Path for the chord-style "ring" at a given pixel radius — polygon
/// vertices at each `theta_break_frac` (extended to `theta_start` /
/// `theta_end` for partial arcs). Closed for full-circle radars,
/// open polyline for partial-arc radars.
fn polar_polygon_ring(
    p: &PolarProjection,
    centre: Point,
    radius: f64,
    is_full_circle: bool,
) -> Path {
    let mut thetas: Vec<f64> = Vec::with_capacity(p.theta_break_fracs().len() + 2);
    if !is_full_circle {
        thetas.push(p.theta_start());
    }
    for &frac in p.theta_break_fracs() {
        thetas.push(p.theta_for_frac(frac));
    }
    if !is_full_circle {
        thetas.push(p.theta_end());
    }
    let mut pts: Vec<Point> = thetas
        .iter()
        .map(|&t| Point::new(centre.x + radius * t.cos(), centre.y - radius * t.sin()))
        .collect();
    if is_full_circle && pts.len() >= 2 {
        let first = pts[0];
        pts.push(first);
    }
    polyline(&pts, PolylineOptions::default())
}

/// Closed boundary path for the polar plotting area: outer ring
/// (arc or polygon) + side caps + inner ring (if the projection has
/// a non-zero `inner_radius_frac`). Filled for the background and
/// stroked for the outline.
fn polar_panel_outline(p: &PolarProjection, panel: Rect) -> Path {
    let g = p.geometry(panel);
    let span = p.theta_end() - p.theta_start();
    let is_full_circle = (span.abs() - std::f64::consts::TAU).abs() < 1e-6;
    let is_chord = matches!(p.edge_style(), PolarEdgeStyle::Chord);
    let centre = Point::new(g.cx, g.cy);
    let has_inner = g.r_inner > 0.0;

    match (is_chord, is_full_circle, has_inner) {
        // Geodesic full disk.
        (false, true, false) => circle(centre, g.r_outer),
        // Geodesic full annulus — two subpaths, callers fill with
        // NonZero (the inner subpath's reversed winding cancels the
        // outer fill, leaving a true ring).
        (false, true, true) => {
            let mut path = circle(centre, g.r_outer);
            // Inner circle traced CW (opposite winding) to cancel the
            // outer's fill. `circle` returns CCW by default; we
            // reverse-construct manually here.
            let inner = reverse_circle(centre, g.r_inner);
            for el in inner.elements() {
                path.push(*el);
            }
            path
        }
        // Geodesic partial pie / annular wedge.
        (false, false, false) => wedge(centre, g.r_outer, -p.theta_start(), -span),
        (false, false, true) => {
            annular_wedge(centre, g.r_inner, g.r_outer, -p.theta_start(), -span)
        }
        // Chord-style full polygon / annular polygon.
        (true, true, false) => polygon_ring(p, centre, g.r_outer, false),
        (true, true, true) => {
            let mut path = polygon_ring(p, centre, g.r_outer, false);
            // Reverse-wound inner polygon so the annulus fills correctly.
            for el in polygon_ring(p, centre, g.r_inner, true).elements() {
                path.push(*el);
            }
            path
        }
        // Chord-style partial: trace outer polygon (theta_start →
        // breaks → theta_end), then inner polygon back (if any).
        (true, false, false) => chord_partial_filled(p, centre, g.r_outer, 0.0),
        (true, false, true) => chord_partial_filled(p, centre, g.r_outer, g.r_inner),
    }
}

/// The chord-style ring at `radius` — one vertex per theta break.
/// `reversed` flips the winding, which is how an annulus punches its
/// inner ring out of the outer one under the nonzero fill rule.
fn polygon_ring(p: &PolarProjection, centre: Point, radius: f64, reversed: bool) -> Path {
    let mut pts: Vec<Point> = p
        .theta_break_fracs()
        .iter()
        .map(|&frac| PolarProjection::polar_point(centre, radius, p.theta_for_frac(frac)))
        .collect();
    if reversed {
        pts.reverse();
    }
    polygon(&[&pts], PolygonOptions::default())
}

fn reverse_circle(centre: Point, radius: f64) -> Path {
    // kurbo's Arc with a negative sweep traces clockwise — reverse of
    // the default `circle` (CCW).
    arc(centre, radius, 0.0, -std::f64::consts::TAU)
}

/// Closed boundary for a chord-style partial arc: outer polygon from
/// `theta_start` through each break to `theta_end`, then either back
/// to centre (no inner) or back along the inner polygon (with inner).
fn chord_partial_filled(p: &PolarProjection, centre: Point, r_outer: f64, r_inner: f64) -> Path {
    let thetas: Vec<f64> = std::iter::once(p.theta_start())
        .chain(p.theta_break_fracs().iter().map(|&f| p.theta_for_frac(f)))
        .chain(std::iter::once(p.theta_end()))
        .collect();
    let outer: Vec<Point> = thetas
        .iter()
        .map(|&t| Point::new(centre.x + r_outer * t.cos(), centre.y - r_outer * t.sin()))
        .collect();
    let inner: Vec<Point> = if r_inner > 0.0 {
        thetas
            .iter()
            .rev()
            .map(|&t| Point::new(centre.x + r_inner * t.cos(), centre.y - r_inner * t.sin()))
            .collect()
    } else {
        // Pie slice: close back through the centre.
        vec![centre]
    };
    let mut pts = outer;
    pts.extend(inner);
    polygon(&[&pts], PolygonOptions::default())
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::recording::{Op, RecordingScene};

    /// Stroked widths and bounding boxes (transform applied), in
    /// draw order.
    fn strokes(scene: &RecordingScene) -> Vec<(f64, Rect)> {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke {
                    stroke,
                    transform,
                    path,
                    ..
                } => {
                    let bb = crate::path::bounding_box(path);
                    let corners = [
                        Point::new(bb.x0, bb.y0),
                        Point::new(bb.x1, bb.y0),
                        Point::new(bb.x1, bb.y1),
                        Point::new(bb.x0, bb.y1),
                    ]
                    .map(|p| *transform * p);
                    let (mut x0, mut y0, mut x1, mut y1) = (
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::NEG_INFINITY,
                        f64::NEG_INFINITY,
                    );
                    for p in corners {
                        x0 = x0.min(p.x);
                        y0 = y0.min(p.y);
                        x1 = x1.max(p.x);
                        y1 = y1.max(p.y);
                    }
                    Some((stroke.width, Rect::new(x0, y0, x1, y1)))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_double_segment_strokes_twice_at_third_widths() {
        let mut scene = RecordingScene::new();
        let stroke = Stroke::new(6.0);
        let brush = Brush::Solid(crate::color::Color::BLACK);
        stroke_segment_styled(
            &mut scene,
            &stroke,
            LineStyle::Double,
            &brush,
            Point::new(0.0, 10.0),
            Point::new(30.0, 10.0),
        );
        let got = strokes(&scene);
        assert_eq!(got.len(), 2);
        for (w, _) in &got {
            assert_eq!(*w, 2.0, "each sub-stroke is a third of the width");
        }
        assert_eq!(got[0].1.y0, 8.0, "the first sub-stroke sits a third up");
        assert_eq!(got[1].1.y0, 12.0, "the second a third down");
    }

    #[test]
    fn a_double_circle_strokes_two_concentric_circles() {
        let mut scene = RecordingScene::new();
        let stroke = Stroke::new(6.0);
        let brush = Brush::Solid(crate::color::Color::BLACK);
        let path = circle(Point::new(50.0, 50.0), 20.0);
        stroke_path_styled(&mut scene, &stroke, LineStyle::Double, &brush, &path);
        let got = strokes(&scene);
        assert_eq!(got.len(), 2);
        // The scaled pair reads as radii 18 and 22 about the same center.
        let radii: Vec<f64> = got.iter().map(|(_, bb)| bb.width() / 2.0).collect();
        assert!((radii[0] - 18.0).abs() < 1e-6, "{radii:?}");
        assert!((radii[1] - 22.0).abs() < 1e-6, "{radii:?}");
        for (_, bb) in &got {
            assert_eq!(bb.center(), Point::new(50.0, 50.0));
        }
    }

    /// A framed rect: filled, bordered, and carrying a blur filter.
    fn filtered_frame(border_pt: f64) -> RectElement {
        use crate::plot::theme::{Length, ThemeColor};
        RectElement {
            fill: Some(ThemeColor::Paper),
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(Length::Abs(border_pt)),
            filter: Some(agalma::filter::Filter::blur(Length::Abs(2.0))),
            ..Default::default()
        }
    }

    fn filter_layers(scene: &RecordingScene) -> usize {
        scene
            .draw_ops()
            .filter(|op| matches!(op, Op::PushFilterLayer { .. }))
            .count()
    }

    /// Fill and border of one element share one filter layer, so the
    /// effect lands on each pixel once.
    #[test]
    fn a_framed_rect_filters_fill_and_border_as_one_layer() {
        let theme = Theme::default();
        let area = Rect::new(10.0, 10.0, 110.0, 60.0);
        let mut scene = RecordingScene::new();
        paint_rect_element_with_sides(
            &mut scene,
            &filtered_frame(2.0),
            &theme.rect,
            &theme.palette,
            &area.to_path(0.0),
            area,
            0.0,
            96.0,
            crate::plot::theme::LengthAnchors::from_theme(&theme),
        );
        assert_eq!(filter_layers(&scene), 1);
        let fill_then_stroke: Vec<_> = scene
            .draw_ops()
            .filter_map(|op| match op {
                Op::PushFilterLayer { .. } => Some("push"),
                Op::Fill { .. } => Some("fill"),
                Op::Stroke { .. } => Some("stroke"),
                Op::PopLayer => Some("pop"),
                _ => None,
            })
            .collect();
        assert_eq!(fill_then_stroke, ["push", "fill", "stroke", "pop"]);
    }

    /// The border half of a frame whose filtered fill the caller painted
    /// draws plain, and a border of no width opens no layer at all.
    #[test]
    fn a_border_beside_a_filtered_fill_or_of_no_width_opens_no_layer() {
        let theme = Theme::default();
        let area = Rect::new(10.0, 10.0, 110.0, 60.0);
        let anchors = crate::plot::theme::LengthAnchors::from_theme(&theme);
        let mut scene = RecordingScene::new();
        stroke_rect_element_sides(
            &mut scene,
            &filtered_frame(2.0),
            &theme.rect,
            &theme.palette,
            area,
            96.0,
            anchors,
        );
        assert_eq!(filter_layers(&scene), 0, "the fill carries the filter");
        assert_eq!(strokes(&scene).len(), 1);

        let mut scene = RecordingScene::new();
        stroke_rect_sides_with_radius(
            &mut scene,
            &filtered_frame(0.0),
            &theme.rect,
            &theme.palette,
            area,
            0.0,
            96.0,
            anchors,
        );
        assert!(scene.draw_ops().next().is_none(), "nothing to filter");
    }
}
