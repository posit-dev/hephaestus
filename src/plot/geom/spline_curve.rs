//! Spline curve geoms — `BSplineGeom`, `S9Geom`, `CatmullRomGeom`,
//! one curve per mark.
//!
//! Per-mark like [`LineGeom`](super::LineGeom): rows sharing a key
//! value form one curve. The rows' `(x, y)` positions are the control
//! polygon (in source order). The three families differ in how the
//! curve treats that polygon:
//!
//! - **B-spline** — clamped uniform knot vector; *approximates* the
//!   control polygon. The first and last control points sit exactly on
//!   the curve; interior control points pull the curve toward
//!   themselves without forcing it through. A 4-point degree-3 group
//!   collapses to a cubic Bezier. Carries a per-mark `"degree"`
//!   channel (default 3); a group with fewer than `degree + 1`
//!   control points degrades to a straight polyline.
//! - **S9** — *interpolates* every control point and is
//!   curvature-continuous (G2) at each one. The trade-off is a global
//!   solve: one knot's move ripples through the whole mark, and a
//!   failed solve degrades the mark to a straight polyline.
//! - **Catmull-Rom** — *interpolates* every control point, C1 at each
//!   one. The local option: each segment's tangents come from the
//!   immediate neighbours, so a knot's move fades after two segments.
//!   Carries a per-mark `"alpha"` channel (knot spacing: `0.0`
//!   uniform, `0.5` centripetal = default, `1.0` chordal).
//!
//! Channels consumed:
//!
//! - `"x"` — control-point x (required; data; numeric).
//! - `"y"` — control-point y (required; data; numeric).
//! - `"z"` — control-point third spatial position (optional; data;
//!   numeric; default `0.0`). Read only by 3-channel projections
//!   (Ternary, as the third barycentric weight); ignored elsewhere.
//!   Before the spline is built, each control triple passes through
//!   [`Projection::normalize_domain`](crate::plot::projection::Projection::normalize_domain),
//!   which under Ternary rescales it to barycentric weights — so the
//!   affine combinations spline evaluation performs stay inside the
//!   simplex, and a row whose weights don't sum to a positive finite
//!   value drops out.
//! - `"degree"` — B-spline family only: curve degree (per-mark;
//!   default 3).
//! - `"alpha"` — Catmull-Rom family only: knot-spacing parameter
//!   (per-mark; default `0.5`). Values outside `[0, 1]` are clamped.
//! - `"x_offset"` / `"y_offset"` — per-row absolute pt offsets applied
//!   to the projected spline samples, lerped between bracketing
//!   control points by the spline parameter. Positive `y_offset`
//!   shifts the sample up (decrements pixel y).
//! - `"x_band"` / `"y_band"` — per-row band-fraction offset folded
//!   into the scale's `map_with_offset` for each control point. No
//!   effect on continuous scales.
//! - `"interpolation"` — `"domain"` (default) or `"panel"`. Under
//!   non-Cartesian projections selects whether the spline is built in
//!   channel-fraction space and then projected sample-by-sample
//!   (`"domain"` — faithful in data space), or whether control points
//!   are projected first and the spline is built in pixel space
//!   (`"panel"` — smoothed polyline through the projected vertices).
//!   Cartesian projections collapse the two modes to the same result
//!   — for S9 and for Catmull-Rom with `alpha > 0` only when the
//!   panel's x/y scaling is uniform (curvature and
//!   distance-dependent knot spacing are not affine invariants).
//! - `"stroke"` — outline color (per-mark). Also used as the marker
//!   stroke color for any markers in the linetype.
//! - `"stroke_opacity"` — overrides alpha of `"stroke"` (per-mark).
//! - `"fill"` — marker interior color for linetype markers (per-mark;
//!   defaults to the resolved stroke color when unset). The curve
//!   itself is stroked, not filled — `"fill"` only affects marker
//!   interiors and endpoint markers.
//! - `"linewidth"` — stroke width in pt (per-mark; default 1.0 pt).
//! - `"linetype"` — [`crate::plot::value::LinetypeStep`] pattern
//!   (per-mark; default solid). A pure-dash pattern renders via the
//!   kurbo stroke fast path. A pattern containing markers walks the
//!   flattened curve in arc length and stamps each marker rotated to
//!   the local tangent.
//! - `"dash_offset"` — phase shift along the dash pattern in pt
//!   (per-mark). No effect on solid lines.
//! - `"cap"` / `"join"` — cap and join style (per-mark; defaults
//!   `"butt"` / `"miter"`).
//! - `"clip_start_radius"` / `"clip_end_radius"` — circle clip radius
//!   in pt at the spline's first / last sample (per-mark; default
//!   `0.0` — no clip). When non-zero, the flattened curve is trimmed
//!   where it exits a circle of that radius centred on the first /
//!   last sample. Use to make room for an arrowhead at the endpoint
//!   so the arrow tip lands at the original endpoint rather than
//!   extending past it.
//! - `"start_marker"` / `"end_marker"` — registered shape name stamped
//!   at the post-clip endpoint (per-mark). Outward direction follows
//!   `endpoint_outward`: when the
//!   endpoint was clipped, the chord from the clipped endpoint toward
//!   the *original* endpoint (the direction the curve would have
//!   continued in); otherwise the terminal edge of the flattened
//!   polyline. Same convention as LineGeom.
//! - `"start_marker_size"` / `"end_marker_size"` — marker size in pt
//!   (per-mark; default `3 × linewidth`).
//! - `"start_marker_fill"` / `"end_marker_fill"` — marker interior
//!   colour (per-mark; defaults to the linetype-marker fill which
//!   itself defaults to the stroke colour).
//! - `"start_marker_invert"` / `"end_marker_invert"` — flip the
//!   outward direction (per-mark; default `false`).
//! - `"angle"` — rotation in **radians** around the curve's centroid
//!   (mean of the flattened sample positions in panel space),
//!   mathematical CCW. Per-mark; default `0.0`. Applied after the
//!   spline is flattened, so clipping and endpoint markers are
//!   resolved in the unrotated frame and the whole curve then turns as
//!   a rigid body. Same convention as LineGeom.
//! - `"pick_id"` — per-mark pick id (resolved at the mark's first row).
//!
//! Per-mark channels resolve once per curve (first-row-of-mark, like
//! every other multi-row-per-mark geom). When `"stroke"` or
//! `"linewidth"` varies across the rows of a mark and the linetype is
//! solid, the geom upgrades to a per-vertex tessellated mesh via
//! [`polyline_ribbon_full`](crate::primitives::polyline_ribbon_full).
//! Per-sample colour and half-width are linearly interpolated between
//! adjacent control points' values, indexed by the spline parameter
//! rescaled to a row position — same convention LineGeom uses for its
//! per-segment lerp, generalised to the spline parameter space.
//!
//! The three structs share one draw core below; only their channel
//! catalogs, family parameters, theme entries and `kind` tags differ.

use crate::color::{lerp_color, Color};
use crate::geometry::{Affine, Point, Rect};
use crate::plot::scale::Scale;
use crate::plot::value::DataColumn;
use crate::scene::SceneBuilder;

use super::bspline_eval::{build_polyline_fallback, InterpolationSpace};
use super::marks::{build_marks_from_column, MarkSlot};
use super::outline::{
    draw_curve_outline, draw_dashed_ribbon_curve, draw_ribbon_mode_curve, resolve_outline_spec,
    OutlineChannels, OutlineScales,
};
use super::resolve::{
    apply_per_row_offsets, channel_color_space, channel_varies_across, override_alpha, pt_to_px,
    resolve_angle_channel, resolve_color_channel, resolve_number_channel,
    resolve_number_channel_or, resolve_pick_id, resolve_str_channel_or, ChannelBind, PositionMap,
};
use super::spline_family::{resolve_family_param, SolveKey, SolveSlot, SolvedCurve, SplineFamily};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext, Keys};

// ─── Draw-time channel/scale bundle ──────────────────────────────────────────

/// Channel + scale references for one draw call. Built once at the
/// top of `draw`, then threaded into [`draw_one_mark`]. The family
/// channels are looked up unconditionally; each family reads only its
/// own.
#[derive(Clone, Copy)]
struct SplineDrawCtx<'a> {
    x_col: &'a DataColumn,
    y_col: &'a DataColumn,
    x_scale: Option<&'a Scale>,
    y_scale: Option<&'a Scale>,
    z: ChannelBind<'a>,
    degree: ChannelBind<'a>,
    alpha: ChannelBind<'a>,
    x_offset: ChannelBind<'a>,
    y_offset: ChannelBind<'a>,
    x_band: ChannelBind<'a>,
    y_band: ChannelBind<'a>,
    interpolation: ChannelBind<'a>,
    /// Marker interior colour override, handed to
    /// [`resolve_outline_spec`] as the outline's marker fill.
    fill: ChannelBind<'a>,
    stroke: ChannelBind<'a>,
    stroke_opacity: ChannelBind<'a>,
    linewidth: ChannelBind<'a>,
    angle: ChannelBind<'a>,
    pick_id: ChannelBind<'a>,
    /// The stroke / linetype / cap / clip / endpoint-marker surface,
    /// resolved as one outline spec per mark.
    outline_ch: OutlineChannels<'a>,
    outline_sc: OutlineScales<'a>,
}

impl<'a> SplineDrawCtx<'a> {
    /// Resolve `x`/`y` columns + scales and look up every per-mark
    /// channel by name. Returns `None` when `x` or `y` is missing or
    /// non-positional.
    fn build(
        channels: &'a std::collections::HashMap<String, Channel>,
        ctx: &'a GeomContext<'a>,
    ) -> Option<Self> {
        let (x_col, x_scale) = match channels.get("x")? {
            Channel::Data(c) => (c, ctx.scale_for("x")),
            Channel::RawData(c) => (c, None),
            _ => return None,
        };
        let (y_col, y_scale) = match channels.get("y")? {
            Channel::Data(c) => (c, ctx.scale_for("y")),
            Channel::RawData(c) => (c, None),
            _ => return None,
        };
        let b = |name: &str| ChannelBind::from_ctx(channels, ctx, name);
        Some(Self {
            x_col,
            y_col,
            x_scale,
            y_scale,
            z: b("z"),
            degree: b("degree"),
            alpha: b("alpha"),
            x_offset: b("x_offset"),
            y_offset: b("y_offset"),
            x_band: b("x_band"),
            y_band: b("y_band"),
            interpolation: b("interpolation"),
            fill: b("fill"),
            stroke: b("stroke"),
            stroke_opacity: b("stroke_opacity"),
            linewidth: b("linewidth"),
            angle: b("angle"),
            pick_id: b("pick_id"),
            outline_ch: OutlineChannels::from_map(channels, ""),
            outline_sc: OutlineScales::from_ctx(ctx, ""),
        })
    }
}

// ─── Shared draw core ────────────────────────────────────────────────────────

/// Render a single spline mark — channel resolution, control-point
/// projection, spline solve + flattening (faithful in domain space or
/// smoothed in pixel space), clip + ribbon-mode dispatch, stroke +
/// endpoint markers. Each mark is independent; the caller iterates.
fn draw_one_mark(
    scene: &mut dyn SceneBuilder,
    ctx: &GeomContext<'_>,
    panel: Rect,
    dc: SplineDrawCtx<'_>,
    family: SplineFamily,
    mark: &MarkSlot,
    cache_slot: &mut SolveSlot,
) {
    let SplineDrawCtx {
        x_col,
        y_col,
        x_scale,
        y_scale,
        z: ChannelBind {
            ch: z_ch,
            scale: z_scale,
        },
        degree,
        alpha,
        x_offset:
            ChannelBind {
                ch: x_offset_ch,
                scale: x_offset_scale,
            },
        y_offset:
            ChannelBind {
                ch: y_offset_ch,
                scale: y_offset_scale,
            },
        x_band: ChannelBind {
            ch: x_band_ch,
            scale: x_band_scale,
        },
        y_band: ChannelBind {
            ch: y_band_ch,
            scale: y_band_scale,
        },
        interpolation:
            ChannelBind {
                ch: interpolation_ch,
                scale: interpolation_scale,
            },
        fill,
        stroke: ChannelBind {
            ch: stroke_ch,
            scale: stroke_scale,
        },
        stroke_opacity:
            ChannelBind {
                ch: stroke_opacity_ch,
                scale: stroke_opacity_scale,
            },
        linewidth:
            ChannelBind {
                ch: linewidth_ch,
                scale: linewidth_scale,
            },
        angle: ChannelBind {
            ch: angle_ch,
            scale: angle_scale,
        },
        pick_id:
            ChannelBind {
                ch: pick_id_ch,
                scale: pick_id_scale,
            },
        outline_ch,
        outline_sc,
    } = dc;

    // Prepared position scales: transform constants resolved once per
    // mark rather than once per row.
    let x_pos = PositionMap::new(x_scale);
    let y_pos = PositionMap::new(y_scale);

    // ── Per-mark channel resolution (first row of mark). ──
    //
    // The whole stroke / linetype / cap / endpoint-clip /
    // endpoint-marker surface resolves in one go; `xform` lands on the
    // spec further down, once the flattened curve it pivots around
    // exists.
    let i0 = mark.first_row;
    let pick = resolve_pick_id(pick_id_ch, pick_id_scale, i0);
    let Some(mut spec) = resolve_outline_spec(
        ctx,
        super::spline_family::curve_theme(ctx.theme).into(),
        &outline_ch,
        &outline_sc,
        fill,
        i0,
        pick,
    ) else {
        return;
    };
    let stroke_color = spec.stroke_color;
    let linewidth_pt = spec.linewidth_pt;
    let linewidth_px = pt_to_px(linewidth_pt, ctx.dpi);

    let family_param = resolve_family_param(family, degree, alpha, i0);

    let interpolation_mode = match resolve_str_channel_or(
        interpolation_ch,
        interpolation_scale,
        i0,
        "domain",
    )
    .as_ref()
    {
        "panel" => InterpolationSpace::Panel,
        _ => InterpolationSpace::Domain,
    };

    // ── Control polygon in channel-fraction space. ──
    //
    // Non-finite rows are dropped silently (matches PolygonGeom, and
    // unlike LineGeom, which splits the mark): the spline is fitted to
    // what's left rather than breaking at the gap.
    let mut ctrl_frac: Vec<Point> = Vec::with_capacity(mark.rows.len());
    let mut ctrl_z: Vec<f64> = Vec::with_capacity(mark.rows.len());
    let mut ctrl_rows: Vec<usize> = Vec::with_capacity(mark.rows.len());
    for &i in &mark.rows {
        let x_band = resolve_number_channel_or(x_band_ch, x_band_scale, i, 0.0);
        let y_band = resolve_number_channel_or(y_band_ch, y_band_scale, i, 0.0);
        let xf = x_pos.map(&x_col.get(i), x_band);
        let yf = y_pos.map(&y_col.get(i), y_band);
        if !xf.is_finite() || !yf.is_finite() {
            continue;
        }
        // Ternary's third weight; 0.0 when `"z"` is unbound. The
        // normalisation hook rescales the triple to barycentric
        // weights under a 3-channel projection (and turns a bad
        // weight sum NaN, dropping the row); it is a no-op elsewhere.
        let zf = resolve_number_channel_or(z_ch, z_scale, i, 0.0);
        let mut frac = [xf, yf, zf];
        ctx.projection.normalize_domain(&mut frac);
        if !frac.iter().all(|f| f.is_finite()) {
            continue;
        }
        ctrl_frac.push(Point::new(frac[0], frac[1]));
        ctrl_z.push(frac[2]);
        ctrl_rows.push(i);
    }
    if ctrl_frac.len() < 2 {
        return;
    }

    // ── Solve and flatten the spline in pixel space. ──
    //
    // Row position is the spline parameter `u ∈ [0, n − 1]`, so
    // downstream lerp lookups read it unchanged. A family that cannot
    // fit the control polygon (too few points for the requested
    // degree, or a failed S9 solve) degrades to a straight polyline
    // through the control points.
    let panel_key = match interpolation_mode {
        InterpolationSpace::Panel => Some(panel),
        InterpolationSpace::Domain => None,
    };
    let (key, solved) = match cache_slot.take() {
        Some((key, solved))
            if key.param == family_param
                && key.mode == interpolation_mode
                && key.panel == panel_key
                && key.ctrl == ctrl_frac =>
        {
            (key, solved)
        }
        _ => (
            SolveKey {
                ctrl: ctrl_frac.clone(),
                param: family_param,
                mode: interpolation_mode,
                panel: panel_key,
            },
            SolvedCurve::solve(
                family,
                &ctrl_frac,
                &ctrl_z,
                family_param,
                panel,
                ctx,
                interpolation_mode,
            ),
        ),
    };
    let samples: Vec<(f64, Point)> = match &solved {
        Some(solved) => solved.flatten(panel, ctx),
        None => build_polyline_fallback(&ctrl_frac, &ctrl_z, panel, ctx),
    };
    *cache_slot = Some((key, solved));
    if samples.len() < 2 {
        return;
    }

    // ── Ribbon-mode decision. ──
    //
    // Same dispatch as LineGeom: per-vertex tessellated mesh when
    // stroke or linewidth varies within the mark. A non-solid
    // linetype is walked dash-by-dash, each dash its own mesh.
    let linewidth_varies = channel_varies_across(linewidth_ch, linewidth_scale, &mark.rows);
    let stroke_varies = channel_varies_across(stroke_ch, stroke_scale, &mark.rows)
        || channel_varies_across(stroke_opacity_ch, stroke_opacity_scale, &mark.rows);
    let ribbon_mode = linewidth_varies || stroke_varies;

    // A non-positive width means "nothing to stroke" only when a
    // single width governs the whole mark. In ribbon mode each sample
    // carries its own width, so a zero at the first control point is a
    // pinch point on an otherwise visible ribbon.
    if !ribbon_mode && (!linewidth_px.is_finite() || linewidth_px <= 0.0) {
        return;
    }

    let mut sample_points: Vec<Point> = samples.iter().map(|(_, p)| *p).collect();
    let sample_us: Vec<f64> = samples.iter().map(|(u, _)| *u).collect();
    apply_per_row_offsets(
        &mut sample_points,
        &sample_us,
        &ctrl_rows,
        x_offset_ch,
        x_offset_scale,
        y_offset_ch,
        y_offset_scale,
        ctx.dpi,
    );

    // Per-mark rotation about the flattened curve's centroid. Resolved
    // after flattening and offsets so clipping and endpoint markers are
    // computed in the unrotated frame; the whole curve then turns as a
    // rigid body, matching LineGeom.
    let angle = resolve_angle_channel(angle_ch, angle_scale, i0);
    spec.xform = if angle == 0.0 || sample_points.is_empty() {
        Affine::IDENTITY
    } else {
        let n = sample_points.len() as f64;
        let cx = sample_points.iter().map(|p| p.x).sum::<f64>() / n;
        let cy = sample_points.iter().map(|p| p.y).sum::<f64>() / n;
        Affine::rotate_about(-angle, Point::new(cx, cy))
    };

    if ribbon_mode {
        // ── Ribbon-mode path: per-vertex tessellated mesh. The shared
        // helper threads the per-sample widths / colours through the
        // endpoint clip so the post-clip mesh stays attr-aligned.
        let (ribbon_colors, ribbon_half_widths) = build_ribbon_attrs(
            &samples,
            &ctrl_rows,
            stroke_color,
            linewidth_pt,
            ctx.dpi,
            stroke_ch,
            stroke_scale,
            stroke_opacity_ch,
            stroke_opacity_scale,
            linewidth_ch,
            linewidth_scale,
        );
        if spec.dash_pattern.is_empty() {
            draw_ribbon_mode_curve(
                scene,
                ctx.shapes,
                ctx.dpi,
                &sample_points,
                &ribbon_half_widths,
                &ribbon_colors,
                channel_color_space(stroke_scale),
                &spec,
                spec.xform,
            );
        } else {
            draw_dashed_ribbon_curve(
                scene,
                ctx.shapes,
                ctx.dpi,
                &sample_points,
                &ribbon_half_widths,
                &ribbon_colors,
                channel_color_space(stroke_scale),
                &spec,
                spec.xform,
                ctx.theme
                    .plot
                    .geom
                    .point
                    .marker_outline_pt
                    .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
            );
        }
        return;
    }

    // ── Non-ribbon path: delegate to the shared `draw_curve_outline`
    // helper, which handles endpoint clip, polyline path construction,
    // start marker, stroke (fast path or dashed-with-markers walker),
    // and end marker.
    draw_curve_outline(
        scene,
        ctx.shapes,
        ctx.dpi,
        ctx.theme
            .plot
            .geom
            .point
            .marker_outline_pt
            .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
        &sample_points,
        &spec,
    );
}

// ─── Ribbon-mode per-sample attributes ───────────────────────────────────────

/// Build per-sample (color, half-width) for ribbon-mode dispatch.
/// Each sample carries a row position `u` in `[0, n_ctrl − 1]`;
/// per-row stroke / linewidth / stroke-opacity values lerp linearly
/// between `ctrl_rows[⌊u⌋]` and `ctrl_rows[⌈u⌉]`. This matches
/// LineGeom's per-segment lerp convention, generalised to spline
/// parameter space.
#[allow(clippy::too_many_arguments)]
fn build_ribbon_attrs(
    samples: &[(f64, Point)],
    ctrl_rows: &[usize],
    fallback_stroke: Color,
    linewidth_pt: f64,
    dpi: f64,
    stroke_ch: Option<&Channel>,
    stroke_scale: Option<&crate::plot::scale::Scale>,
    stroke_opacity_ch: Option<&Channel>,
    stroke_opacity_scale: Option<&crate::plot::scale::Scale>,
    linewidth_ch: Option<&Channel>,
    linewidth_scale: Option<&crate::plot::scale::Scale>,
) -> (Vec<Color>, Vec<f64>) {
    let n_rows = ctrl_rows.len();
    let row_color = |i: usize| -> Color {
        override_alpha(
            resolve_color_channel(stroke_ch, stroke_scale, ctrl_rows[i]),
            resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, ctrl_rows[i]),
        )
        .unwrap_or(fallback_stroke)
    };
    let row_half_width_px = |i: usize| -> f64 {
        let w_pt =
            resolve_number_channel_or(linewidth_ch, linewidth_scale, ctrl_rows[i], linewidth_pt);
        // Clamp so a scale range reaching below zero pinches the ribbon
        // shut instead of flipping its shoulders.
        (pt_to_px(w_pt, dpi) * 0.5).max(0.0)
    };
    let stroke_space = channel_color_space(stroke_scale);
    let last = n_rows - 1;
    let mut colors = Vec::with_capacity(samples.len());
    let mut half_widths = Vec::with_capacity(samples.len());
    for (u, _) in samples {
        let u_clamped = u.clamp(0.0, last as f64);
        let i_a = u_clamped.floor() as usize;
        let i_b = (i_a + 1).min(last);
        let frac = u_clamped - i_a as f64;
        let c_a = row_color(i_a);
        let c_b = row_color(i_b);
        let w_a = row_half_width_px(i_a);
        let w_b = row_half_width_px(i_b);
        colors.push(lerp_color(c_a, c_b, frac, stroke_space));
        half_widths.push(w_a + frac * (w_b - w_a));
    }
    (colors, half_widths)
}

// ─── The three geoms ─────────────────────────────────────────────────────────

/// Generate one spline curve geom struct with its `BuildableGeom` and
/// `Geom` impls, delegating to the shared draw core.
macro_rules! spline_curve_geom {
    ($name:ident, $family:expr, $kind:literal, $channels:ident, $doc:literal) => {
        #[doc = $doc]
        pub struct $name {
            pub(crate) state: GeomState,
            /// Cached mark layout — rebuilt at the start of each `draw` /
            /// `rebuild_diff_against_previous`. One entry per unique key
            /// value in first-appearance order.
            pub(crate) marks: Vec<MarkSlot>,
            /// Per-mark solved-spline memo, indexed like `marks`: a
            /// redraw whose solve inputs are unchanged reuses the
            /// solved curve. Cleared on any data diff.
            pub(crate) solve_cache: std::cell::RefCell<Vec<SolveSlot>>,
        }

        crate::impl_geom_inherents_grouped!($name);

        impl $name {
            /// Build the mark layout from the current keys column.
            pub(crate) fn build_marks(&self) -> Vec<MarkSlot> {
                super::marks::build_marks(&self.state.keys)
            }
        }

        impl BuildableGeom for $name {
            fn build_from(builder: GeomBuilder<Self>) -> Self {
                let (keys_opt, channels) = builder.into_parts();
                let n = require_x_and_siblings(&channels, &["y"], stringify!($name));
                let state = finalize_state(
                    keys_opt,
                    channels,
                    n,
                    KeysStrategy::OneMark,
                    $channels,
                    stringify!($name),
                );
                $name {
                    state,
                    marks: Vec::new(),
                    solve_cache: std::cell::RefCell::new(Vec::new()),
                }
            }
        }

        impl Geom for $name {
            fn state(&self) -> &GeomState {
                &self.state
            }

            fn state_mut(&mut self) -> &mut GeomState {
                &mut self.state
            }

            fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
                self
            }

            fn kind(&self) -> Option<&'static str> {
                Some($kind)
            }

            fn mark_count(&self) -> usize {
                if self.marks.is_empty() && !self.is_empty() {
                    return self.build_marks().len();
                }
                self.marks.len()
            }

            fn invalidate_caches(&mut self) {
                self.marks.clear();
                self.solve_cache.borrow_mut().clear();
            }

            fn rebuild_diff_against_previous(&mut self) {
                if !self.state.dirty {
                    return;
                }
                self.solve_cache.borrow_mut().clear();
                let next_marks = self.build_marks();
                let prev_marks = match &self.state.prev_keys {
                    Keys::Explicit(col) if !col.is_empty() => build_marks_from_column(col),
                    _ => Vec::new(),
                };
                let first_rows =
                    |ms: &[MarkSlot]| -> Vec<usize> { ms.iter().map(|m| m.first_row).collect() };
                self.state.rebuild_grouped_diff(
                    &first_rows(&prev_marks),
                    &first_rows(&next_marks),
                    stringify!($name),
                );
                self.marks = next_marks;
            }

            fn draw(&self, scene: &mut dyn SceneBuilder, ctx: &GeomContext<'_>) {
                let panel = ctx.panel_rect;
                if panel.x1 - panel.x0 <= 0.0 || panel.y1 - panel.y0 <= 0.0 {
                    return;
                }

                let owned_marks;
                let marks: &[MarkSlot] = if self.marks.is_empty() && !self.is_empty() {
                    owned_marks = self.build_marks();
                    &owned_marks
                } else {
                    &self.marks
                };
                if marks.is_empty() {
                    return;
                }

                let dc = match SplineDrawCtx::build(&self.state.channels, ctx) {
                    Some(dc) => dc,
                    None => return,
                };

                let mut cache = self.solve_cache.borrow_mut();
                cache.resize_with(marks.len(), || None);
                for (slot, mark) in cache.iter_mut().zip(marks.iter()) {
                    draw_one_mark(scene, ctx, panel, dc, $family, mark, slot);
                }
            }
        }
    };
}

/// Channel entries shared by all three curve geoms, in catalog order.
macro_rules! common_channels {
    () => {
        [
            ("x", ExpectedOutput::Numbers),
            ("y", ExpectedOutput::Numbers),
            ("z", ExpectedOutput::Numbers),
            ("x_offset", ExpectedOutput::Numbers),
            ("y_offset", ExpectedOutput::Numbers),
            ("x_band", ExpectedOutput::Numbers),
            ("y_band", ExpectedOutput::Numbers),
            ("interpolation", ExpectedOutput::Strings),
            ("fill", ExpectedOutput::Colors),
            ("stroke", ExpectedOutput::Colors),
            ("stroke_opacity", ExpectedOutput::Numbers),
            ("linewidth", ExpectedOutput::Numbers),
            ("linetype", ExpectedOutput::Linetypes),
            ("dash_offset", ExpectedOutput::Numbers),
            ("cap", ExpectedOutput::Strings),
            ("join", ExpectedOutput::Strings),
            ("clip_start_radius", ExpectedOutput::Numbers),
            ("clip_end_radius", ExpectedOutput::Numbers),
            ("angle", ExpectedOutput::Numbers),
            ("pick_id", ExpectedOutput::Numbers),
            ("start_marker", ExpectedOutput::Strings),
            ("end_marker", ExpectedOutput::Strings),
            ("start_marker_size", ExpectedOutput::Numbers),
            ("end_marker_size", ExpectedOutput::Numbers),
            ("start_marker_fill", ExpectedOutput::Colors),
            ("end_marker_fill", ExpectedOutput::Colors),
            ("start_marker_invert", ExpectedOutput::Any),
            ("end_marker_invert", ExpectedOutput::Any),
        ]
    };
}

/// Catalog of channels `BSplineGeom` recognises: the common surface
/// plus the per-mark `degree`.
const BSPLINE_CHANNELS: &[(&str, ExpectedOutput)] = &{
    const COMMON: &[(&str, ExpectedOutput)] = &common_channels!();
    let mut out = [("x", ExpectedOutput::Any); COMMON.len() + 1];
    let mut i = 0;
    while i < COMMON.len() {
        out[i] = COMMON[i];
        i += 1;
    }
    out[COMMON.len()] = ("degree", ExpectedOutput::Numbers);
    out
};

/// Catalog of channels `S9Geom` recognises: the common surface.
const S9_CHANNELS: &[(&str, ExpectedOutput)] = &common_channels!();

/// Catalog of channels `CatmullRomGeom` recognises: the common
/// surface plus the per-mark `alpha`.
const CATMULL_ROM_CHANNELS: &[(&str, ExpectedOutput)] = &{
    const COMMON: &[(&str, ExpectedOutput)] = &common_channels!();
    let mut out = [("x", ExpectedOutput::Any); COMMON.len() + 1];
    let mut i = 0;
    while i < COMMON.len() {
        out[i] = COMMON[i];
        i += 1;
    }
    out[COMMON.len()] = ("alpha", ExpectedOutput::Numbers);
    out
};

spline_curve_geom!(
    BSplineGeom,
    SplineFamily::BSpline,
    "bspline",
    BSPLINE_CHANNELS,
    "Clamped uniform-knot B-spline curves, one curve per mark. \
     Approximates the control polygon; carries a per-mark `\"degree\"` \
     channel. See the module docs for the full channel surface."
);

spline_curve_geom!(
    S9Geom,
    SplineFamily::S9,
    "s9",
    S9_CHANNELS,
    "Interpolating S9 spline curves, one curve per mark — the curve \
     passes through every control point, G2 at each one. See the \
     module docs for the full channel surface."
);

spline_curve_geom!(
    CatmullRomGeom,
    SplineFamily::CatmullRom,
    "catmull-rom",
    CATMULL_ROM_CHANNELS,
    "Interpolating Catmull-Rom spline curves, one curve per mark — the \
     local interpolating option (C1 at each knot), with a per-mark \
     `\"alpha\"` knot-spacing channel. See the module docs for the \
     full channel surface."
);

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;
    use crate::plot::geom::{DirectScaleResolver, Raw};
    use crate::scene::recording::{Op, RecordingScene};

    fn shapes() -> crate::shape::ShapeRegistry {
        crate::shape::ShapeRegistry::with_builtins()
    }

    fn ctx<'a>(
        panel: Rect,
        registry: &'a crate::shape::ShapeRegistry,
        scales: &'a DirectScaleResolver<'a>,
    ) -> GeomContext<'a> {
        GeomContext::new(panel, 96.0, registry, scales)
    }

    fn red() -> Color {
        Color::new([1.0, 0.0, 0.0, 1.0])
    }

    fn draw_and_record(mut g: impl Geom) -> RecordingScene {
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 200.0, 200.0), &shapes, &scales),
        );
        scene
    }

    fn count(scene: &RecordingScene, pred: impl Fn(&Op) -> bool) -> usize {
        scene.ops.iter().filter(|op| pred(op)).count()
    }

    fn wave_xs() -> Vec<f64> {
        vec![0.1, 0.3, 0.7, 0.9]
    }

    fn wave_ys() -> Vec<f64> {
        vec![0.5, 0.8, 0.2, 0.5]
    }

    /// Build one curve geom of the requested family over the wave
    /// control points, with a red stroke and optional stroke opacity.
    fn build_family(family: SplineFamily, stroke_opacity: Option<f64>) -> Box<dyn Geom> {
        let xs = Raw(wave_xs());
        let ys = Raw(wave_ys());
        macro_rules! build {
            ($geom:ty) => {{
                let mut b = <$geom>::builder();
                b.set("x", xs).set("y", ys).set("stroke", red());
                if let Some(a) = stroke_opacity {
                    b.set("stroke_opacity", a);
                }
                Box::new(b.build()) as Box<dyn Geom>
            }};
        }
        match family {
            SplineFamily::BSpline => build!(BSplineGeom),
            SplineFamily::S9 => build!(S9Geom),
            SplineFamily::CatmullRom => build!(CatmullRomGeom),
        }
    }

    const FAMILIES: [SplineFamily; 3] = [
        SplineFamily::BSpline,
        SplineFamily::S9,
        SplineFamily::CatmullRom,
    ];

    // ── Solve memoization ──

    use crate::plot::geom::spline_family::SOLVE_COUNTER;

    /// Solve count on this thread, for memoization assertions.
    fn solve_count() -> usize {
        SOLVE_COUNTER.with(|c| c.get())
    }

    /// Reset the thread-local solve count.
    fn reset_solve_count() {
        SOLVE_COUNTER.with(|c| c.set(0));
    }

    fn draw_at(g: &mut Box<dyn Geom>, panel: Rect) -> RecordingScene {
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(&mut scene, &ctx(panel, &shapes, &scales));
        scene
    }

    #[test]
    fn solved_curve_is_memoized_across_draws() {
        for family in FAMILIES {
            let mut g = build_family(family, None);
            g.rebuild_diff_against_previous();
            reset_solve_count();
            let first = draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));
            let after_first = solve_count();
            let second = draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));
            let after_second = solve_count();

            assert!(after_first >= 1, "{family:?}: the first draw solves");
            assert_eq!(
                after_first, after_second,
                "{family:?}: the second draw reuses the solve"
            );
            assert_eq!(
                format!("{:?}", first.ops),
                format!("{:?}", second.ops),
                "{family:?}: a memoized redraw draws identically"
            );
        }
    }

    #[test]
    fn domain_mode_survives_a_resize_but_panel_mode_resolves() {
        // Domain mode solves in channel-fraction space: a resize
        // changes the sampling, not the solve.
        let mut g = build_family(SplineFamily::S9, None);
        g.rebuild_diff_against_previous();
        draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));
        reset_solve_count();
        draw_at(&mut g, Rect::new(0.0, 0.0, 300.0, 150.0));
        assert_eq!(solve_count(), 0, "domain mode does not re-solve on resize");

        // Panel mode solves in pixel space: a resize re-solves.
        let g = S9Geom::builder()
            .set("x", Raw(wave_xs()))
            .set("y", Raw(wave_ys()))
            .set("stroke", red())
            .set("interpolation", "panel")
            .build();
        let mut g: Box<dyn Geom> = Box::new(g);
        g.rebuild_diff_against_previous();
        draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));
        reset_solve_count();
        draw_at(&mut g, Rect::new(0.0, 0.0, 300.0, 150.0));
        assert!(solve_count() >= 1, "panel mode re-solves on resize");
    }

    #[test]
    fn a_data_diff_invalidates_the_memo() {
        let mut g = build_family(SplineFamily::S9, None);
        g.rebuild_diff_against_previous();
        draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));

        {
            let state = g.state_mut();
            state
                .channels
                .insert("y".to_string(), Raw(vec![0.4_f64, 0.6, 0.3, 0.7]).into());
            state.dirty = true;
        }
        g.rebuild_diff_against_previous();

        reset_solve_count();
        draw_at(&mut g, Rect::new(0.0, 0.0, 200.0, 200.0));
        assert!(solve_count() >= 1, "a data diff re-solves");
    }

    // ── Builder validation ──

    #[test]
    #[should_panic(expected = "missing required channel")]
    fn builder_missing_x_panics() {
        BSplineGeom::builder()
            .set("y", vec![1.0_f64, 2.0, 3.0])
            .build();
    }

    #[test]
    #[should_panic(expected = "must be data, not constant")]
    fn builder_x_constant_panics() {
        CatmullRomGeom::builder()
            .set("x", 5.0)
            .set("y", vec![1.0_f64])
            .build();
    }

    #[test]
    #[should_panic(expected = "does not match")]
    fn builder_mismatched_lengths_panic() {
        S9Geom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0])
            .build();
    }

    #[test]
    fn builder_no_keys_synthesises_single_mark() {
        let g = BSplineGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0, 3.0])
            .set("y", vec![0.0_f64, 1.0, -1.0, 0.0])
            .build();
        assert_eq!(g.len(), 4);
        assert_eq!(g.mark_count(), 1);
    }

    #[test]
    fn builder_explicit_keys_define_marks() {
        let g = CatmullRomGeom::builder()
            .keys(vec!["A", "A", "A", "A", "B", "B", "B", "B"])
            .set("x", vec![0.0_f64, 1.0, 2.0, 3.0, 0.0, 1.0, 2.0, 3.0])
            .set("y", vec![0.0_f64, 1.0, -1.0, 0.0, 1.0, 2.0, 0.0, 1.0])
            .build();
        assert_eq!(g.len(), 8);
        assert_eq!(g.mark_count(), 2);
    }

    #[test]
    fn kind_tags() {
        assert_eq!(
            build_family(SplineFamily::BSpline, None).kind(),
            Some("bspline")
        );
        assert_eq!(build_family(SplineFamily::S9, None).kind(), Some("s9"));
        assert_eq!(
            build_family(SplineFamily::CatmullRom, None).kind(),
            Some("catmull-rom")
        );
    }

    // ── Draw output, all families ──

    #[test]
    fn draw_emits_one_stroke_op() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_family(family, None));
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Stroke { .. })),
                1,
                "{family:?}"
            );
        }
    }

    fn draw_and_record_boxed(mut g: Box<dyn Geom>) -> RecordingScene {
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &ctx(Rect::new(0.0, 0.0, 200.0, 200.0), &shapes, &scales),
        );
        scene
    }

    #[test]
    fn stroke_opacity_overrides_the_stroke_alpha() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_family(family, Some(0.4)));
            let alphas: Vec<f32> = scene
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Stroke {
                        brush: crate::brush::Brush::Solid(c),
                        ..
                    } => Some(c.components[3]),
                    _ => None,
                })
                .collect();
            assert!(!alphas.is_empty(), "{family:?}: expected a stroked curve");
            for a in alphas {
                assert!((a - 0.4).abs() < 1e-6, "{family:?}: stroke alpha {a}");
            }
        }
    }

    /// The stroke path's vertices, collected from the recording scene.
    fn stroke_points(scene: &RecordingScene) -> Vec<Point> {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { path, .. } => Some(path.clone()),
                _ => None,
            })
            .flat_map(|p| {
                p.elements()
                    .iter()
                    .filter_map(|el| match el {
                        crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => Some(*p),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn interpolating_families_pass_through_every_control_point() {
        // S9 and Catmull-Rom interpolate: every control point appears
        // as a vertex of the stroked path, in pixel space.
        for family in [SplineFamily::S9, SplineFamily::CatmullRom] {
            let scene = draw_and_record_boxed(build_family(family, None));
            let pts = stroke_points(&scene);
            for (x, y) in wave_xs().iter().zip(wave_ys().iter()) {
                let expected = Point::new(x * 200.0, 200.0 - y * 200.0);
                assert!(
                    pts.iter()
                        .any(|p| (p.x - expected.x).abs() < 1e-6 && (p.y - expected.y).abs() < 1e-6),
                    "{family:?}: control point ({x}, {y}) not on the curve"
                );
            }
        }
    }

    #[test]
    fn bspline_passes_through_clamped_endpoints() {
        // The B-spline approximates, but its clamped knots pin the
        // first and last control points onto the curve.
        let scene = draw_and_record_boxed(build_family(SplineFamily::BSpline, None));
        let pts = stroke_points(&scene);
        let first = pts.first().expect("stroke vertices");
        let last = pts.last().expect("stroke vertices");
        let exp_first = Point::new(0.1 * 200.0, 200.0 - 0.5 * 200.0);
        let exp_last = Point::new(0.9 * 200.0, 200.0 - 0.5 * 200.0);
        assert!(
            (first.x - exp_first.x).abs() < 1e-6 && (first.y - exp_first.y).abs() < 1e-6,
            "first sample {first:?} != P_0 {exp_first:?}"
        );
        assert!(
            (last.x - exp_last.x).abs() < 1e-6 && (last.y - exp_last.y).abs() < 1e-6,
            "last sample {last:?} != P_n {exp_last:?}"
        );
    }

    #[test]
    fn alpha_channel_moves_the_curve() {
        // Two Catmull-Rom marks identical but for `alpha` produce
        // different paths.
        let build = |alpha: f64| {
            let scene = draw_and_record(
                CatmullRomGeom::builder()
                    .set("x", Raw(wave_xs()))
                    .set("y", Raw(wave_ys()))
                    .set("alpha", alpha)
                    .set("stroke", red())
                    .build(),
            );
            scene
                .ops
                .iter()
                .find_map(|op| match op {
                    Op::Stroke { path, .. } => Some(format!("{:?}", path.elements())),
                    _ => None,
                })
                .expect("stroke op")
        };
        assert_ne!(build(0.0), build(1.0), "alpha should reshape the path");
    }

    #[test]
    fn degree_one_bspline_is_the_control_polygon() {
        // Degree 1 has no smoothing: the stroke's vertices pass
        // through every control point.
        let scene = draw_and_record(
            BSplineGeom::builder()
                .set("x", Raw(wave_xs()))
                .set("y", Raw(wave_ys()))
                .set("degree", 1.0_f64)
                .set("stroke", red())
                .build(),
        );
        let pts = stroke_points(&scene);
        for (x, y) in wave_xs().iter().zip(wave_ys().iter()) {
            let expected = Point::new(x * 200.0, 200.0 - y * 200.0);
            assert!(
                pts.iter()
                    .any(|p| (p.x - expected.x).abs() < 1e-6 && (p.y - expected.y).abs() < 1e-6),
                "control point ({x}, {y}) not on the degree-1 curve"
            );
        }
    }

    #[test]
    fn draw_two_control_points_renders_as_segment() {
        for family in FAMILIES {
            let xs = Raw(vec![0.1_f64, 0.9]);
            let ys = Raw(vec![0.5_f64, 0.5]);
            let scene = match family {
                SplineFamily::BSpline => draw_and_record(
                    BSplineGeom::builder()
                        .set("x", xs)
                        .set("y", ys)
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::S9 => draw_and_record(
                    S9Geom::builder()
                        .set("x", xs)
                        .set("y", ys)
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::CatmullRom => draw_and_record(
                    CatmullRomGeom::builder()
                        .set("x", xs)
                        .set("y", ys)
                        .set("stroke", red())
                        .build(),
                ),
            };
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Stroke { .. })),
                1,
                "{family:?}"
            );
        }
    }

    #[test]
    fn draw_single_control_point_skips() {
        let scene = draw_and_record(
            S9Geom::builder()
                .set("x", Raw(vec![0.5_f64]))
                .set("y", Raw(vec![0.5_f64]))
                .set("stroke", red())
                .build(),
        );
        assert_eq!(count(&scene, |op| matches!(op, Op::Stroke { .. })), 0);
    }

    #[test]
    fn draw_per_vertex_linewidth_upgrades_to_mesh() {
        for family in FAMILIES {
            let xs = Raw(wave_xs());
            let ys = Raw(wave_ys());
            let scene = match family {
                SplineFamily::BSpline => draw_and_record(
                    BSplineGeom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![4.0_f64, 8.0, 12.0, 6.0])
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::S9 => draw_and_record(
                    S9Geom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![4.0_f64, 8.0, 12.0, 6.0])
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::CatmullRom => draw_and_record(
                    CatmullRomGeom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![4.0_f64, 8.0, 12.0, 6.0])
                        .set("stroke", red())
                        .build(),
                ),
            };
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Stroke { .. })),
                0,
                "{family:?}: ribbon-mode upgrade bypasses Op::Stroke"
            );
            assert_eq!(
                count(&scene, |op| matches!(op, Op::DrawMesh { .. })),
                1,
                "{family:?}: expected one mesh op"
            );
        }
    }

    #[test]
    fn zero_linewidth_at_first_row_still_renders_ribbon() {
        // A zero width on the first control point of an otherwise wide
        // mark is a pinch at the start of the ribbon, not an invisible
        // stroke.
        for family in FAMILIES {
            let xs = Raw(wave_xs());
            let ys = Raw(wave_ys());
            let scene = match family {
                SplineFamily::BSpline => draw_and_record(
                    BSplineGeom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![0.0_f64, 10.0, 20.0, 30.0])
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::S9 => draw_and_record(
                    S9Geom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![0.0_f64, 10.0, 20.0, 30.0])
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::CatmullRom => draw_and_record(
                    CatmullRomGeom::builder()
                        .keys(vec!["A"; 4])
                        .set("x", xs)
                        .set("y", ys)
                        .set("linewidth", vec![0.0_f64, 10.0, 20.0, 30.0])
                        .set("stroke", red())
                        .build(),
                ),
            };
            assert_eq!(
                count(&scene, |op| matches!(op, Op::DrawMesh { .. })),
                1,
                "{family:?}: expected one mesh op"
            );
        }
    }

    #[test]
    fn all_zero_linewidth_draws_nothing() {
        let scene = draw_and_record(
            CatmullRomGeom::builder()
                .keys(vec!["A"; 4])
                .set("x", Raw(wave_xs()))
                .set("y", Raw(wave_ys()))
                .set("linewidth", 0.0_f64)
                .set("stroke", red())
                .build(),
        );
        assert!(scene.ops.is_empty(), "expected no ops, got {:?}", scene.ops);
    }

    #[test]
    fn dashed_linetype_upgrades_to_per_dash_meshes() {
        // A non-solid linetype with varying linewidth: one ribbon mesh
        // per dash along the flattened curve, no uniform stroke.
        let scene = draw_and_record(
            S9Geom::builder()
                .keys(vec!["A"; 4])
                .set("x", Raw(wave_xs()))
                .set("y", Raw(wave_ys()))
                .set("linewidth", vec![4.0_f64, 8.0, 12.0, 6.0])
                .set("stroke", red())
                .set(
                    "linetype",
                    crate::plot::value::Value::Linetype(crate::linetype::dashed()),
                )
                .build(),
        );
        assert_eq!(count(&scene, |op| matches!(op, Op::Stroke { .. })), 0);
        assert!(
            count(&scene, |op| matches!(op, Op::DrawMesh { .. })) >= 2,
            "several dashes along the curve"
        );
    }

    #[test]
    fn ribbon_mode_endpoint_markers_turn_with_the_curve() {
        // `angle` rotates the mark as a rigid body, so a marker stamped
        // at a terminal has to carry the same transform the mesh does.
        let build = |angle: f64| {
            let scene = draw_and_record(
                BSplineGeom::builder()
                    .keys(vec!["A"; 4])
                    .set("x", Raw(wave_xs()))
                    .set("y", Raw(wave_ys()))
                    // Varying linewidth is what selects the mesh path.
                    .set("linewidth", vec![4.0_f64, 8.0, 12.0, 6.0])
                    .set("stroke", red())
                    .set("start_marker", "circle")
                    .set("angle", angle)
                    .build(),
            );
            scene
                .ops
                .iter()
                .find_map(|op| match op {
                    Op::Fill { transform, .. } => Some(transform.translation()),
                    _ => None,
                })
                .expect("the start marker is filled")
        };
        let upright = build(0.0);
        let turned = build(std::f64::consts::FRAC_PI_2);
        let moved = (turned.x - upright.x).hypot(turned.y - upright.y);
        assert!(
            moved > 1.0,
            "a quarter-turn should move the start marker; it sat at {upright:?} either way"
        );
    }

    // ── Ternary projection: the `"z"` channel and domain normalisation ──

    use crate::plot::projection::Projection;

    fn draw_ternary(mut g: impl Geom, proj: &Projection, panel: Rect) -> RecordingScene {
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &GeomContext::with_projection(panel, 96.0, &shapes, &scales, proj),
        );
        scene
    }

    /// Soil-style percentage triples (summing to 100, not 1) plus the
    /// panel they draw into.
    fn ternary_ctrl() -> (Vec<f64>, Vec<f64>, Vec<f64>, Rect) {
        (
            vec![10.0, 20.0, 30.0, 25.0],
            vec![20.0, 50.0, 20.0, 25.0],
            vec![70.0, 30.0, 50.0, 50.0],
            Rect::new(0.0, 0.0, 300.0, 260.0),
        )
    }

    #[test]
    fn ternary_interpolating_splines_pass_through_normalized_control_points() {
        // The control triples are percentages: the domain
        // normalisation must rescale them to barycentric weights
        // before the spline is built, and the interpolating families
        // then pass through the projected normalized points.
        let proj = Projection::ternary();
        let (xs, ys, zs, panel) = ternary_ctrl();
        for family in [SplineFamily::S9, SplineFamily::CatmullRom] {
            let mut b: Box<dyn Geom> = match family {
                SplineFamily::S9 => Box::new(
                    S9Geom::builder()
                        .set("x", Raw(xs.clone()))
                        .set("y", Raw(ys.clone()))
                        .set("z", Raw(zs.clone()))
                        .set("stroke", red())
                        .build(),
                ),
                SplineFamily::CatmullRom => Box::new(
                    CatmullRomGeom::builder()
                        .set("x", Raw(xs.clone()))
                        .set("y", Raw(ys.clone()))
                        .set("z", Raw(zs.clone()))
                        .set("stroke", red())
                        .build(),
                ),
                _ => unreachable!(),
            };
            let scene = draw_ternary_boxed(&mut b, &proj, panel);
            let pts = stroke_points(&scene);
            assert!(!pts.is_empty(), "{family:?}: expected a stroked curve");
            for ((&x, &y), &z) in xs.iter().zip(&ys).zip(&zs) {
                let (ex, ey) = proj.project_to_panel_px(panel, &[x, y, z]);
                assert!(
                    pts.iter()
                        .any(|p| (p.x - ex).abs() < 1e-6 && (p.y - ey).abs() < 1e-6),
                    "{family:?}: control point ({x}, {y}, {z}) not on the curve"
                );
            }
        }
    }

    fn draw_ternary_boxed(g: &mut Box<dyn Geom>, proj: &Projection, panel: Rect) -> RecordingScene {
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        g.draw(
            &mut scene,
            &GeomContext::with_projection(panel, 96.0, &shapes, &scales, proj),
        );
        scene
    }

    /// Barycentric coordinates of a pixel point against the panel's
    /// ternary triangle.
    fn barycentric(proj: &Projection, panel: Rect, p: Point) -> [f64; 3] {
        let t = proj.as_ternary().expect("ternary projection");
        let [va, vb, vc] = t.vertices(panel);
        let d = (vb.y - vc.y) * (va.x - vc.x) + (vc.x - vb.x) * (va.y - vc.y);
        let a = ((vb.y - vc.y) * (p.x - vc.x) + (vc.x - vb.x) * (p.y - vc.y)) / d;
        let b = ((vc.y - va.y) * (p.x - vc.x) + (va.x - vc.x) * (p.y - vc.y)) / d;
        [a, b, 1.0 - a - b]
    }

    #[test]
    fn ternary_bspline_stays_inside_the_triangle() {
        // De Boor combines the normalized control points with affine
        // weights, so the curve can never leave the simplex — every
        // stroked vertex must have non-negative barycentric weights.
        let proj = Projection::ternary();
        let (xs, ys, zs, panel) = ternary_ctrl();
        let scene = draw_ternary(
            BSplineGeom::builder()
                .set("x", Raw(xs))
                .set("y", Raw(ys))
                .set("z", Raw(zs))
                .set("stroke", red())
                .build(),
            &proj,
            panel,
        );
        let pts = stroke_points(&scene);
        assert!(!pts.is_empty(), "expected a stroked curve");
        for p in pts {
            let w = barycentric(&proj, panel, p);
            for (k, wk) in w.iter().enumerate() {
                assert!(
                    *wk >= -1e-9,
                    "vertex {p:?} escaped the simplex: weight {k} = {wk}"
                );
            }
        }
    }

    #[test]
    fn ternary_spline_drops_a_zero_sum_row() {
        // A row whose three weights sum to zero has no barycentric
        // position: it drops out of the control polygon (spline
        // convention), and the curve fits what remains.
        let proj = Projection::ternary();
        let (_, _, _, panel) = ternary_ctrl();
        let scene = draw_ternary(
            S9Geom::builder()
                .set("x", Raw(vec![10.0_f64, 0.0, 30.0]))
                .set("y", Raw(vec![20.0, 0.0, 20.0]))
                .set("z", Raw(vec![70.0, 0.0, 50.0]))
                .set("stroke", red())
                .build(),
            &proj,
            panel,
        );
        let pts = stroke_points(&scene);
        // Two surviving control points draw a straight segment
        // between their projected positions.
        assert!(!pts.is_empty(), "the surviving rows still draw");
        for (x, y, z) in [(10.0, 20.0, 70.0), (30.0, 20.0, 50.0)] {
            let (ex, ey) = proj.project_to_panel_px(panel, &[x, y, z]);
            assert!(
                pts.iter()
                    .any(|p| (p.x - ex).abs() < 1e-6 && (p.y - ey).abs() < 1e-6),
                "surviving point ({x}, {y}, {z}) not on the curve"
            );
        }
    }

    #[test]
    fn ternary_spline_without_z_draws_on_the_ab_edge() {
        // An unbound `"z"` defaults to 0.0 per row: every control
        // point lands on the edge opposite the third vertex, and the
        // curve follows it there.
        let proj = Projection::ternary();
        let panel = Rect::new(0.0, 0.0, 300.0, 260.0);
        let scene = draw_ternary(
            CatmullRomGeom::builder()
                .set("x", Raw(vec![0.2_f64, 0.5, 0.8]))
                .set("y", Raw(vec![0.8, 0.5, 0.2]))
                .set("stroke", red())
                .build(),
            &proj,
            panel,
        );
        let pts = stroke_points(&scene);
        assert!(!pts.is_empty(), "expected a stroked curve");
        for p in pts {
            let w = barycentric(&proj, panel, p);
            assert!(w[2].abs() < 1e-9, "vertex {p:?} lifted off the a–b edge");
        }
    }

    #[test]
    fn draw_emits_end_marker_after_stroke() {
        let scene = draw_and_record(
            S9Geom::builder()
                .set("x", Raw(wave_xs()))
                .set("y", Raw(vec![0.5_f64, 0.5, 0.5, 0.5]))
                .set("stroke", red())
                .set("start_marker", "circle")
                .set("end_marker", "circle")
                .build(),
        );
        let stroke_idx = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::Stroke { .. }))
            .expect("stroke op");
        let first_fill_idx = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::Fill { .. }))
            .expect("first marker fill");
        let last_fill_idx = scene
            .ops
            .iter()
            .rposition(|op| matches!(op, Op::Fill { .. }))
            .expect("last marker fill");
        assert!(first_fill_idx < stroke_idx, "start marker precedes stroke");
        assert!(last_fill_idx > stroke_idx, "end marker follows stroke");
    }
}
