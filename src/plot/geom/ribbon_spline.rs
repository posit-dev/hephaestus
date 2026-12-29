//! Spline ribbon geoms — `RibbonBSplineGeom`, `RibbonS9Geom`,
//! `RibbonCatmullRomGeom`: a filled band between two spline boundary
//! curves.
//!
//! The spline counterparts of [`RibbonGeom`](super::RibbonGeom), in
//! the three families ([`super::spline_curve`] has the family
//! descriptions): B-spline *approximates* its control polygons, S9
//! *interpolates* them (G2), Catmull-Rom *interpolates* them (C1).
//! Per-mark like the other ribbon geoms: rows sharing a key value
//! form one band. The band's two curves share the same rows; curve A
//! is `(x, y)`, curve B is `(x, y2)` (horizontal band), `(x2, y)`
//! (vertical), or `(x2, y2)` (free).
//!
//! Channels consumed:
//!
//! - `"x"` / `"y"` — curve A control-point positions (required; data;
//!   numeric).
//! - `"x2"` / `"y2"` — curve B positions. Only `y2` → horizontal band
//!   (curve B shares `x`); only `x2` → vertical; both → free. At least
//!   one is required.
//! - `"z"` — curve A's third spatial position (optional; data;
//!   numeric; default `0.0`), and `"z2"` — curve B's, defaulting
//!   per-row to A's value and falling back to `"z"`'s scale, the way
//!   the shared-axis orientation modes work. Read only by 3-channel
//!   projections (Ternary). Each control triple passes through
//!   [`Projection::normalize_domain`](crate::plot::projection::Projection::normalize_domain)
//!   before the spline is built, so under Ternary the curves are
//!   splined in barycentric weights and stay inside the simplex.
//! - `"degree"` — B-spline family only: curve degree (per-mark;
//!   default 3), shared by both boundary curves so their parameter
//!   spaces stay row-aligned.
//! - `"alpha"` — Catmull-Rom family only: knot-spacing parameter
//!   (per-mark; default `0.5`), shared by both boundary curves.
//! - `"x_offset"` / `"y_offset"` / `"x2_offset"` / `"y2_offset"` —
//!   per-row absolute pt offsets applied to the projected spline
//!   samples, lerped between bracketing control points by the spline
//!   parameter. Positive `y_offset` shifts the sample up.
//! - `"x_band"` / `"y_band"` / `"x2_band"` / `"y2_band"` — per-row
//!   band-fraction offsets folded into the scale's `map_with_offset`.
//! - `"interpolation"` — `"domain"` (default) or `"panel"`. Same
//!   contract as the curve geoms: build in channel-fraction space and
//!   project (`"domain"`), or project first and build in pixel space
//!   (`"panel"`). Cartesian projections collapse the two — for S9 and
//!   Catmull-Rom with `alpha > 0` only under uniform x/y scaling.
//! - `"fill"` — band fill (per-row or per-mark; colour or any brush
//!   value a scale can produce). A varying fill routes through a
//!   per-vertex mesh on a merged-`u` grid (no gradient-brush fast
//!   path — the brush needs row-aligned stops, which doesn't map onto
//!   interpolated spline samples).
//! - `"fill_opacity"` — overrides alpha of `"fill"` (per-mark).
//! - `"pick_id"` — per-mark pick id (resolved at the mark's first row).
//! - Per-curve outline channels, doubled as `<name>` (curve A) and
//!   `<name>2` (curve B): `"stroke"`, `"stroke_opacity"`,
//!   `"linewidth"`, `"linetype"`, `"dash_offset"`, `"cap"`, `"join"`,
//!   `"clip_start_radius"`, `"clip_end_radius"`, `"start_marker"`,
//!   `"end_marker"`, `"start_marker_size"`, `"end_marker_size"`,
//!   `"start_marker_fill"`, `"end_marker_fill"`,
//!   `"start_marker_invert"`, `"end_marker_invert"`. Same semantics as
//!   the curve geoms' outline surface.
//!
//! Rows where either curve's control point does not resolve to a
//! finite position drop out together, so the two control polygons
//! stay length-aligned. When either curve cannot be fitted — too few
//! points for the requested degree, or a failed S9 solve — **both**
//! curves degrade to straight polylines together, so the merged grid
//! stays length-aligned.
//!
//! The three structs share one draw core below; only their channel
//! catalogs, family parameters, theme entries and `kind` tags differ.

use std::cmp::Ordering;

use crate::brush::Brush;
use crate::color::Color;
use crate::geometry::{Affine, Point, Rect};
use crate::path::{FillRule, Path};
use crate::plot::scale::Scale;
use crate::plot::value::DataColumn;
use crate::scene::SceneBuilder;

use super::bspline_eval::{build_polyline_fallback, InterpolationSpace};
use super::marks::{build_marks_from_column, MarkSlot};
use super::outline::{draw_curve_outline, resolve_outline_spec, OutlineChannels, OutlineScales};
use super::resolve::{
    apply_per_row_offsets, brush_override_alpha, resolve_brush_channel_or_theme,
    resolve_number_channel, resolve_number_channel_or, resolve_pick_id, resolve_str_channel_or,
    ChannelBind, PositionMap,
};
use super::ribbon::{append_cap_fan_to_mesh, resolve_b_row, CapDirection, Orientation, RowFill};
use super::spline_family::{resolve_family_param, SolveKey, SolvedCurve, SplineFamily};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext, Keys};

// ─── Draw-time channel/scale bundle ──────────────────────────────────────────

/// Channel + scale references and orientation for one draw call.
/// Built once at the top of `draw`, then threaded into
/// [`draw_one_mark`]. The family channels are looked up
/// unconditionally; each family reads only its own.
#[derive(Clone, Copy)]
struct RibbonSplineDrawCtx<'a> {
    orientation: Orientation,
    x_col: &'a DataColumn,
    y_col: &'a DataColumn,
    x_scale: Option<&'a Scale>,
    y_scale: Option<&'a Scale>,
    x2: ChannelBind<'a>,
    y2: ChannelBind<'a>,
    z: ChannelBind<'a>,
    z2: ChannelBind<'a>,
    degree: ChannelBind<'a>,
    alpha: ChannelBind<'a>,
    x_offset: ChannelBind<'a>,
    y_offset: ChannelBind<'a>,
    x2_offset: ChannelBind<'a>,
    y2_offset: ChannelBind<'a>,
    x_band: ChannelBind<'a>,
    y_band: ChannelBind<'a>,
    x2_band: ChannelBind<'a>,
    y2_band: ChannelBind<'a>,
    fill: ChannelBind<'a>,
    fill_opacity: ChannelBind<'a>,
    interpolation: ChannelBind<'a>,
    pick_id: ChannelBind<'a>,
    outline_a_ch: OutlineChannels<'a>,
    outline_b_ch: OutlineChannels<'a>,
    outline_a_scales: OutlineScales<'a>,
    outline_b_scales: OutlineScales<'a>,
}

impl<'a> RibbonSplineDrawCtx<'a> {
    /// Resolve x/y columns + scales and look up every per-mark channel
    /// by name. Returns `None` when `x` or `y` is missing or
    /// non-positional.
    fn build(
        channels: &'a std::collections::HashMap<String, Channel>,
        ctx: &'a GeomContext<'a>,
        orientation: Orientation,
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
            orientation,
            x_col,
            y_col,
            x_scale,
            y_scale,
            x2: b("x2"),
            y2: b("y2"),
            z: b("z"),
            // `"z2"` falls back to `"z"`'s scale, the way `"x2"` and
            // `"y2"` fall back to `"x"`'s and `"y"`'s.
            z2: ChannelBind {
                ch: channels.get("z2"),
                scale: ctx.scale_for("z2").or_else(|| ctx.scale_for("z")),
            },
            degree: b("degree"),
            alpha: b("alpha"),
            x_offset: b("x_offset"),
            y_offset: b("y_offset"),
            x2_offset: b("x2_offset"),
            y2_offset: b("y2_offset"),
            x_band: b("x_band"),
            y_band: b("y_band"),
            x2_band: b("x2_band"),
            y2_band: b("y2_band"),
            fill: b("fill"),
            fill_opacity: b("fill_opacity"),
            interpolation: b("interpolation"),
            pick_id: b("pick_id"),
            outline_a_ch: OutlineChannels::from_map(channels, ""),
            outline_b_ch: OutlineChannels::from_map(channels, "2"),
            outline_a_scales: OutlineScales::from_ctx(ctx, ""),
            outline_b_scales: OutlineScales::from_ctx(ctx, "2"),
        })
    }
}

// ─── Shared draw core ────────────────────────────────────────────────────────

/// Render a single spline ribbon mark — both boundary curves solved
/// and flattened, fill contour built, optional per-vertex mesh,
/// per-curve outlines. Each mark is independent; the caller iterates.
/// One mark's memoized solve result: the key (holding curve A's
/// control polygon), curve B's control polygon beside it, and the two
/// solved curves.
type RibbonSolveSlot = Option<(
    SolveKey,
    Vec<Point>,
    Option<SolvedCurve>,
    Option<SolvedCurve>,
)>;

fn draw_one_mark(
    scene: &mut dyn SceneBuilder,
    ctx: &GeomContext<'_>,
    panel: Rect,
    dc: RibbonSplineDrawCtx<'_>,
    family: SplineFamily,
    mark: &MarkSlot,
    cache_slot: &mut RibbonSolveSlot,
) {
    let theme = super::spline_family::shape_theme(ctx.theme);
    let RibbonSplineDrawCtx {
        orientation,
        x_col,
        y_col,
        x_scale,
        y_scale,
        x2: ChannelBind {
            ch: x2_ch,
            scale: x2_scale_bound,
        },
        y2: ChannelBind {
            ch: y2_ch,
            scale: y2_scale_bound,
        },
        z: ChannelBind {
            ch: z_ch,
            scale: z_scale,
        },
        z2: ChannelBind {
            ch: z2_ch,
            scale: z2_scale,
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
        x2_offset:
            ChannelBind {
                ch: x2_offset_ch,
                scale: x2_offset_scale,
            },
        y2_offset:
            ChannelBind {
                ch: y2_offset_ch,
                scale: y2_offset_scale,
            },
        x_band: ChannelBind {
            ch: x_band_ch,
            scale: x_band_scale,
        },
        y_band: ChannelBind {
            ch: y_band_ch,
            scale: y_band_scale,
        },
        x2_band:
            ChannelBind {
                ch: x2_band_ch,
                scale: x2_band_scale,
            },
        y2_band:
            ChannelBind {
                ch: y2_band_ch,
                scale: y2_band_scale,
            },
        fill,
        fill_opacity,
        interpolation:
            ChannelBind {
                ch: interpolation_ch,
                scale: interpolation_scale,
            },
        pick_id:
            ChannelBind {
                ch: pick_id_ch,
                scale: pick_id_scale,
            },
        outline_a_ch,
        outline_b_ch,
        outline_a_scales,
        outline_b_scales,
    } = dc;

    // Prepared position scales: transform constants resolved once per
    // mark rather than once per row.
    let x_pos = PositionMap::new(x_scale);
    let y_pos = PositionMap::new(y_scale);

    let i0 = mark.first_row;

    // A solid colour feeds both the uniform path and the per-vertex
    // gradient machinery; a gradient or image pattern always takes the
    // uniform path — per-vertex colour stops come from colour scales,
    // and there is no per-vertex brush interpolation.
    let mark_fill = brush_override_alpha(
        resolve_brush_channel_or_theme(
            fill.ch,
            fill.scale,
            i0,
            theme.fill.as_ref().map(|tc| tc.resolve(&ctx.theme.palette)),
        ),
        resolve_number_channel(fill_opacity.ch, fill_opacity.scale, i0),
    );
    let pick = resolve_pick_id(pick_id_ch, pick_id_scale, i0);
    let outline_a_spec = resolve_outline_spec(
        ctx,
        theme.into(),
        &outline_a_ch,
        &outline_a_scales,
        ChannelBind::default(),
        i0,
        pick,
    );
    let outline_b_spec = resolve_outline_spec(
        ctx,
        theme.into(),
        &outline_b_ch,
        &outline_b_scales,
        ChannelBind::default(),
        i0,
        pick,
    );

    if mark_fill.is_none() && outline_a_spec.is_none() && outline_b_spec.is_none() {
        return;
    }

    // Resolve per-mark spline configuration.
    let interp_mode_str =
        resolve_str_channel_or(interpolation_ch, interpolation_scale, i0, "domain");
    let interpolation_mode = match interp_mode_str.as_ref() {
        "panel" => InterpolationSpace::Panel,
        _ => InterpolationSpace::Domain,
    };
    let family_param = resolve_family_param(family, degree, alpha, i0);

    // Build the two control polygons in channel-fraction space.
    // Rows where either curve has a non-finite control point
    // drop out together so the two polygons stay length-aligned.
    let mut ctrl_a: Vec<Point> = Vec::with_capacity(mark.rows.len());
    let mut ctrl_b: Vec<Point> = Vec::with_capacity(mark.rows.len());
    let mut ctrl_a_z: Vec<f64> = Vec::with_capacity(mark.rows.len());
    let mut ctrl_b_z: Vec<f64> = Vec::with_capacity(mark.rows.len());
    let mut row_for_ctrl: Vec<usize> = Vec::with_capacity(mark.rows.len());
    for &i in &mark.rows {
        let x_band = resolve_number_channel_or(x_band_ch, x_band_scale, i, 0.0);
        let y_band = resolve_number_channel_or(y_band_ch, y_band_scale, i, 0.0);
        let x2_band = resolve_number_channel_or(x2_band_ch, x2_band_scale, i, 0.0);
        let y2_band = resolve_number_channel_or(y2_band_ch, y2_band_scale, i, 0.0);
        let x_frac = x_pos.map(&x_col.get(i), x_band);
        let y_frac = y_pos.map(&y_col.get(i), y_band);
        if !x_frac.is_finite() || !y_frac.is_finite() {
            continue;
        }
        let (b_x_frac, b_y_frac) = match resolve_b_row(
            orientation,
            x2_ch,
            y2_ch,
            x2_scale_bound,
            y2_scale_bound,
            i,
            x_frac,
            y_frac,
            x2_band,
            y2_band,
        ) {
            Some(b) => b,
            None => continue,
        };
        // Ternary's third weights: curve A reads `"z"`, curve B reads
        // `"z2"` (defaulting to A's, the way the shared-axis
        // orientation modes share a position). Each curve's triple is
        // normalised on its own — a band between two barycentric
        // curves normalises each boundary separately.
        let z_frac = resolve_number_channel_or(z_ch, z_scale, i, 0.0);
        let z2_frac = resolve_number_channel_or(z2_ch, z2_scale, i, z_frac);
        let mut frac_a = [x_frac, y_frac, z_frac];
        let mut frac_b = [b_x_frac, b_y_frac, z2_frac];
        ctx.projection.normalize_domain(&mut frac_a);
        ctx.projection.normalize_domain(&mut frac_b);
        if !frac_a.iter().all(|f| f.is_finite()) || !frac_b.iter().all(|f| f.is_finite()) {
            continue;
        }
        ctrl_a.push(Point::new(frac_a[0], frac_a[1]));
        ctrl_b.push(Point::new(frac_b[0], frac_b[1]));
        ctrl_a_z.push(frac_a[2]);
        ctrl_b_z.push(frac_b[2]);
        row_for_ctrl.push(i);
    }

    let n_ctrl = ctrl_a.len();
    if n_ctrl < 2 {
        return;
    }

    // Solve both curves. When either cannot be fitted (too few points
    // for the requested degree, or a failed S9 solve), both curves
    // degrade to straight polylines together so the merged grid stays
    // length-aligned. The slot memoizes both solved curves across
    // frames under one key: `ctrl_a` inside the key, `ctrl_b` beside
    // it (both share the family parameter, mode and panel entry).
    let panel_key = match interpolation_mode {
        InterpolationSpace::Panel => Some(panel),
        InterpolationSpace::Domain => None,
    };
    let hit = matches!(
        cache_slot,
        Some((key_a, ctrl_b_key, ..))
            if key_a.param == family_param
                && key_a.mode == interpolation_mode
                && key_a.panel == panel_key
                && key_a.ctrl == ctrl_a
                && *ctrl_b_key == ctrl_b
    );
    if !hit {
        *cache_slot = Some((
            SolveKey {
                ctrl: ctrl_a.clone(),
                param: family_param,
                mode: interpolation_mode,
                panel: panel_key,
            },
            ctrl_b.clone(),
            SolvedCurve::solve(
                family,
                &ctrl_a,
                &ctrl_a_z,
                family_param,
                panel,
                ctx,
                interpolation_mode,
            ),
            SolvedCurve::solve(
                family,
                &ctrl_b,
                &ctrl_b_z,
                family_param,
                panel,
                ctx,
                interpolation_mode,
            ),
        ));
    }
    let Some((_, _, solved_a, solved_b)) = cache_slot else {
        unreachable!("the slot is always filled above")
    };
    let degenerate = solved_a.is_none() || solved_b.is_none();

    let (samples_a, samples_b) = if degenerate {
        (
            build_polyline_fallback(&ctrl_a, &ctrl_a_z, panel, ctx),
            build_polyline_fallback(&ctrl_b, &ctrl_b_z, panel, ctx),
        )
    } else {
        (
            solved_a.as_ref().unwrap().flatten(panel, ctx),
            solved_b.as_ref().unwrap().flatten(panel, ctx),
        )
    };
    if samples_a.len() < 2 || samples_b.len() < 2 {
        return;
    }
    let mut curve_a_pts: Vec<Point> = samples_a.iter().map(|(_, p)| *p).collect();
    let mut curve_b_pts: Vec<Point> = samples_b.iter().map(|(_, p)| *p).collect();
    let us_a: Vec<f64> = samples_a.iter().map(|(u, _)| *u).collect();
    let us_b: Vec<f64> = samples_b.iter().map(|(u, _)| *u).collect();
    apply_per_row_offsets(
        &mut curve_a_pts,
        &us_a,
        &row_for_ctrl,
        x_offset_ch,
        x_offset_scale,
        y_offset_ch,
        y_offset_scale,
        ctx.dpi,
    );
    apply_per_row_offsets(
        &mut curve_b_pts,
        &us_b,
        &row_for_ctrl,
        x2_offset_ch,
        x2_offset_scale,
        y2_offset_ch,
        y2_offset_scale,
        ctx.dpi,
    );

    // Densify the two terminal caps under non-linear projections.
    // Even in `"panel"` mode the closing edges run through
    // `interpolate_segment_with_t` so under polar the caps follow
    // the projection's geodesic, not a pixel-space chord. Under
    // Cartesian both calls return zero interior samples.
    let is_linear = ctx.projection.is_linear();
    let mut start_cap_samples: Vec<crate::plot::projection::InteriorSample> = Vec::new();
    let mut end_cap_samples: Vec<crate::plot::projection::InteriorSample> = Vec::new();
    if !is_linear {
        let first_a = [ctrl_a[0].x, ctrl_a[0].y];
        let first_b = [ctrl_b[0].x, ctrl_b[0].y];
        let last_a = [ctrl_a[n_ctrl - 1].x, ctrl_a[n_ctrl - 1].y];
        let last_b = [ctrl_b[n_ctrl - 1].x, ctrl_b[n_ctrl - 1].y];
        ctx.projection
            .interpolate_segment_with_t(panel, &last_a, &last_b, &mut end_cap_samples);
        ctx.projection.interpolate_segment_with_t(
            panel,
            &first_b,
            &first_a,
            &mut start_cap_samples,
        );
    }

    // Build the closed fill contour: forward along curve A, end
    // cap samples, reversed curve B, start cap samples, close.
    let mut path = Path::new();
    path.move_to(curve_a_pts[0]);
    for p in &curve_a_pts[1..] {
        path.line_to(*p);
    }
    for s in &end_cap_samples {
        path.line_to(Point::new(s.px, s.py));
    }
    for p in curve_b_pts.iter().rev() {
        path.line_to(*p);
    }
    for s in &start_cap_samples {
        path.line_to(Point::new(s.px, s.py));
    }
    path.close_path();

    // Fill dispatch: solid colour → single brush over the closed
    // contour; varying fill → per-vertex mesh on a merged-u grid
    // so paired (A, B) vertices align across the two curves.
    if let Some(mark_brush) = &mark_fill {
        let solid = match mark_brush {
            Brush::Solid(c) => Some(*c),
            _ => None,
        };
        let varies = solid.is_some()
            && (super::resolve::channel_varies_across(fill.ch, fill.scale, &row_for_ctrl)
                || super::resolve::channel_varies_across(
                    fill_opacity.ch,
                    fill_opacity.scale,
                    &row_for_ctrl,
                ));
        // The gradient-stops fallback colour. Consulted only on the
        // varying path, which `solid.is_some()` gates.
        let mark_color = solid.unwrap_or(crate::color::Color::BLACK);

        if varies {
            let (mut curve_a_merged, mut curve_b_merged, merged_u) = build_merged_grid(
                &samples_a,
                &samples_b,
                solved_a.as_ref(),
                solved_b.as_ref(),
                n_ctrl,
                panel,
                ctx,
            );
            apply_per_row_offsets(
                &mut curve_a_merged,
                &merged_u,
                &row_for_ctrl,
                x_offset_ch,
                x_offset_scale,
                y_offset_ch,
                y_offset_scale,
                ctx.dpi,
            );
            apply_per_row_offsets(
                &mut curve_b_merged,
                &merged_u,
                &row_for_ctrl,
                x2_offset_ch,
                x2_offset_scale,
                y2_offset_ch,
                y2_offset_scale,
                ctx.dpi,
            );
            if curve_a_merged.len() >= 2 {
                let colors = build_per_vertex_colors(
                    &merged_u,
                    &row_for_ctrl,
                    &RowFill::new(fill, fill_opacity, mark_color),
                );
                let mut mesh = crate::primitives::ribbon_band_mesh(
                    &curve_a_merged,
                    &curve_b_merged,
                    &colors,
                    &colors,
                );
                if !mesh.vertices.is_empty() {
                    // Cap-fan + clip together symmetrise the
                    // cap handling. The fan adds mesh
                    // triangles in outward crescents so the
                    // outer cap arc has fill behind it; the
                    // clip carves inward overshoots so the
                    // strip's straight cap chord doesn't
                    // extend past the inward-bulging arc.
                    let last = curve_a_merged.len() - 1;
                    let start_neighbor = Point::new(
                        (curve_a_merged[1].x + curve_b_merged[1].x) * 0.5,
                        (curve_a_merged[1].y + curve_b_merged[1].y) * 0.5,
                    );
                    let end_neighbor = Point::new(
                        (curve_a_merged[last - 1].x + curve_b_merged[last - 1].x) * 0.5,
                        (curve_a_merged[last - 1].y + curve_b_merged[last - 1].y) * 0.5,
                    );
                    append_cap_fan_to_mesh(
                        &mut mesh,
                        curve_a_merged[0],
                        curve_b_merged[0],
                        start_neighbor,
                        &start_cap_samples,
                        colors[0],
                        CapDirection::Start,
                    );
                    append_cap_fan_to_mesh(
                        &mut mesh,
                        curve_a_merged[last],
                        curve_b_merged[last],
                        end_neighbor,
                        &end_cap_samples,
                        *colors.last().unwrap(),
                        CapDirection::End,
                    );
                    scene.push_layer(
                        crate::blend::BlendMode::NORMAL,
                        1.0,
                        Affine::IDENTITY,
                        &path,
                    );
                    scene.draw_mesh(&mesh, Affine::IDENTITY, pick);
                    scene.pop_layer();
                }
            }
        } else {
            scene.fill(
                FillRule::NonZero,
                Affine::IDENTITY,
                mark_brush,
                None,
                &path,
                pick,
            );
        }
    }

    // Per-curve outlines.
    if let Some(ref spec) = outline_a_spec {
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
            &curve_a_pts,
            spec,
        );
    }
    if let Some(ref spec) = outline_b_spec {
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
            &curve_b_pts,
            spec,
        );
    }
}

/// Build a merged-`u` resampling of both splines so paired `(A, B)`
/// vertices share the same row-position fraction. The union of the two
/// independent flatten passes' `u` values is deduped and used to
/// re-evaluate both solved splines at each sample. The row position
/// `u` is the spline parameter on every family, so no parameter remap
/// is needed.
///
/// Returns `(curve_a_pixels, curve_b_pixels, merged_u_grid)`.
#[allow(clippy::too_many_arguments)]
fn build_merged_grid(
    samples_a: &[(f64, Point)],
    samples_b: &[(f64, Point)],
    solved_a: Option<&SolvedCurve>,
    solved_b: Option<&SolvedCurve>,
    n_ctrl: usize,
    panel: Rect,
    ctx: &GeomContext<'_>,
) -> (Vec<Point>, Vec<Point>, Vec<f64>) {
    // Polyline fallback (either curve unsolved): row positions are
    // integer indices 0..n_ctrl-1, shared between both curves.
    let (Some(solved_a), Some(solved_b)) = (solved_a, solved_b) else {
        let a_pts: Vec<Point> = samples_a.iter().map(|(_, p)| *p).collect();
        let b_pts: Vec<Point> = samples_b.iter().map(|(_, p)| *p).collect();
        let merged_u: Vec<f64> = (0..n_ctrl).map(|i| i as f64).collect();
        return (a_pts, b_pts, merged_u);
    };

    let mut merged_u: Vec<f64> = Vec::with_capacity(samples_a.len() + samples_b.len());
    merged_u.extend(samples_a.iter().map(|(u, _)| *u));
    merged_u.extend(samples_b.iter().map(|(u, _)| *u));
    merged_u.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    merged_u.dedup_by(|a, b| (*a - *b).abs() < 1e-9);

    let curve_a_merged = merged_u
        .iter()
        .map(|&u| solved_a.eval_px(u, panel, ctx))
        .collect();
    let curve_b_merged = merged_u
        .iter()
        .map(|&u| solved_b.eval_px(u, panel, ctx))
        .collect();

    (curve_a_merged, curve_b_merged, merged_u)
}

/// Build per-vertex colours for the mesh path. Each sample's `u`
/// position lerps the bracketing rows' resolved `(fill, fill_opacity)`.
fn build_per_vertex_colors(
    merged_u: &[f64],
    row_for_ctrl: &[usize],
    fill: &RowFill<'_>,
) -> Vec<Color> {
    let n_rows = row_for_ctrl.len();
    merged_u
        .iter()
        .map(|&u| {
            // u indexes into `row_for_ctrl`, which maps back to source
            // row indices. The bracketing source rows are
            // `row_for_ctrl[lo]` / `row_for_ctrl[hi]`.
            let u_clamped = u.clamp(0.0, (n_rows - 1) as f64);
            let lo = u_clamped.floor() as usize;
            let hi = (lo + 1).min(n_rows - 1);
            let t = u_clamped - lo as f64;
            if lo == hi || t.abs() < 1e-9 {
                fill.at(row_for_ctrl[lo])
            } else {
                fill.between(row_for_ctrl[lo], row_for_ctrl[hi], t)
            }
        })
        .collect()
}

// ─── The three geoms ─────────────────────────────────────────────────────────

/// Generate one spline ribbon geom struct with its `BuildableGeom`
/// and `Geom` impls, delegating to the shared draw core.
macro_rules! spline_ribbon_geom {
    ($name:ident, $family:expr, $kind:literal, $channels:ident, $doc:literal) => {
        #[doc = $doc]
        pub struct $name {
            pub(crate) state: GeomState,
            pub(crate) marks: Vec<MarkSlot>,
            pub(crate) orientation: Orientation,
            /// Per-mark solved-spline memo, indexed like `marks`: a
            /// redraw whose solve inputs are unchanged reuses both
            /// solved boundary curves. Cleared on any data diff.
            pub(crate) solve_cache: std::cell::RefCell<Vec<RibbonSolveSlot>>,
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

                let has_x2 = channels.contains_key("x2");
                let has_y2 = channels.contains_key("y2");
                let orientation = match (has_x2, has_y2) {
                    (false, false) => panic!(
                        "{}::build: needs at least one of \"x2\" or \"y2\" \
                         (use a constant baseline, e.g. y2 = 0.0, for an area-to-axis ribbon)",
                        stringify!($name)
                    ),
                    (true, false) => Orientation::Vertical,
                    (false, true) => Orientation::Horizontal,
                    (true, true) => Orientation::Free,
                };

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
                    orientation,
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

                let dc =
                    match RibbonSplineDrawCtx::build(&self.state.channels, ctx, self.orientation) {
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

/// Channel entries shared by all three ribbon geoms, in catalog order.
macro_rules! common_channels {
    () => {
        [
            ("x", ExpectedOutput::Numbers),
            ("y", ExpectedOutput::Numbers),
            ("x2", ExpectedOutput::Numbers),
            ("y2", ExpectedOutput::Numbers),
            ("z", ExpectedOutput::Numbers),
            ("z2", ExpectedOutput::Numbers),
            ("x_offset", ExpectedOutput::Numbers),
            ("y_offset", ExpectedOutput::Numbers),
            ("x2_offset", ExpectedOutput::Numbers),
            ("y2_offset", ExpectedOutput::Numbers),
            ("x_band", ExpectedOutput::Numbers),
            ("y_band", ExpectedOutput::Numbers),
            ("x2_band", ExpectedOutput::Numbers),
            ("y2_band", ExpectedOutput::Numbers),
            ("interpolation", ExpectedOutput::Strings),
            ("fill", ExpectedOutput::Fills),
            ("fill_opacity", ExpectedOutput::Numbers),
            ("pick_id", ExpectedOutput::Numbers),
            // Curve A outline.
            ("stroke", ExpectedOutput::Colors),
            ("stroke_opacity", ExpectedOutput::Numbers),
            ("linewidth", ExpectedOutput::Numbers),
            ("linetype", ExpectedOutput::Linetypes),
            ("dash_offset", ExpectedOutput::Numbers),
            ("cap", ExpectedOutput::Strings),
            ("join", ExpectedOutput::Strings),
            ("clip_start_radius", ExpectedOutput::Numbers),
            ("clip_end_radius", ExpectedOutput::Numbers),
            ("start_marker", ExpectedOutput::Strings),
            ("end_marker", ExpectedOutput::Strings),
            ("start_marker_size", ExpectedOutput::Numbers),
            ("end_marker_size", ExpectedOutput::Numbers),
            ("start_marker_fill", ExpectedOutput::Colors),
            ("end_marker_fill", ExpectedOutput::Colors),
            ("start_marker_invert", ExpectedOutput::Any),
            ("end_marker_invert", ExpectedOutput::Any),
            // Curve B outline.
            ("stroke2", ExpectedOutput::Colors),
            ("stroke_opacity2", ExpectedOutput::Numbers),
            ("linewidth2", ExpectedOutput::Numbers),
            ("linetype2", ExpectedOutput::Linetypes),
            ("dash_offset2", ExpectedOutput::Numbers),
            ("cap2", ExpectedOutput::Strings),
            ("join2", ExpectedOutput::Strings),
            ("clip_start_radius2", ExpectedOutput::Numbers),
            ("clip_end_radius2", ExpectedOutput::Numbers),
            ("start_marker2", ExpectedOutput::Strings),
            ("end_marker2", ExpectedOutput::Strings),
            ("start_marker_size2", ExpectedOutput::Numbers),
            ("end_marker_size2", ExpectedOutput::Numbers),
            ("start_marker_fill2", ExpectedOutput::Colors),
            ("end_marker_fill2", ExpectedOutput::Colors),
            ("start_marker_invert2", ExpectedOutput::Any),
            ("end_marker_invert2", ExpectedOutput::Any),
        ]
    };
}

/// Catalog of channels `RibbonBSplineGeom` recognises: the common
/// surface plus the per-mark `degree`.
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

/// Catalog of channels `RibbonS9Geom` recognises: the common surface.
const S9_CHANNELS: &[(&str, ExpectedOutput)] = &common_channels!();

/// Catalog of channels `RibbonCatmullRomGeom` recognises: the common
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

spline_ribbon_geom!(
    RibbonBSplineGeom,
    SplineFamily::BSpline,
    "ribbon-bspline",
    BSPLINE_CHANNELS,
    "Filled band between two B-spline boundary curves, driven by a \
     per-mark `\"degree\"`. See the module docs for the full channel \
     surface."
);

spline_ribbon_geom!(
    RibbonS9Geom,
    SplineFamily::S9,
    "ribbon-s9",
    S9_CHANNELS,
    "Filled band between two interpolating S9 boundary curves (G2 at \
     every control point). See the module docs for the full channel \
     surface."
);

spline_ribbon_geom!(
    RibbonCatmullRomGeom,
    SplineFamily::CatmullRom,
    "ribbon-catmull-rom",
    CATMULL_ROM_CHANNELS,
    "Filled band between two interpolating Catmull-Rom boundary curves \
     (C1 at every control point), driven by a per-mark `\"alpha\"`. \
     See the module docs for the full channel surface."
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

    fn blue() -> Color {
        Color::new([0.0, 0.0, 1.0, 1.0])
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

    fn count(scene: &RecordingScene, pred: impl Fn(&Op) -> bool) -> usize {
        scene.ops.iter().filter(|op| pred(op)).count()
    }

    fn top_ys() -> Vec<f64> {
        vec![0.8, 0.7, 0.9, 0.8]
    }

    fn bot_ys() -> Vec<f64> {
        vec![0.2, 0.3, 0.1, 0.2]
    }

    fn band_xs() -> Vec<f64> {
        vec![0.1, 0.4, 0.6, 0.9]
    }

    /// Build one ribbon geom of the requested family over the standard
    /// band, with a red fill.
    fn build_family(family: SplineFamily) -> Box<dyn Geom> {
        let x = Raw(band_xs());
        let y = Raw(top_ys());
        let y2 = Raw(bot_ys());
        macro_rules! build {
            ($geom:ty) => {
                Box::new(
                    <$geom>::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", red())
                        .build(),
                ) as Box<dyn Geom>
            };
        }
        match family {
            SplineFamily::BSpline => build!(RibbonBSplineGeom),
            SplineFamily::S9 => build!(RibbonS9Geom),
            SplineFamily::CatmullRom => build!(RibbonCatmullRomGeom),
        }
    }

    const FAMILIES: [SplineFamily; 3] = [
        SplineFamily::BSpline,
        SplineFamily::S9,
        SplineFamily::CatmullRom,
    ];

    /// Build a ribbon geom of the given family, running the same
    /// builder statements against whichever concrete type it selects.
    macro_rules! build_ribbon {
        ($family:expr, |$b:ident| $body:expr) => {
            match $family {
                SplineFamily::BSpline => {
                    let mut $b = RibbonBSplineGeom::builder();
                    $body;
                    Box::new($b.build()) as Box<dyn Geom>
                }
                SplineFamily::S9 => {
                    let mut $b = RibbonS9Geom::builder();
                    $body;
                    Box::new($b.build()) as Box<dyn Geom>
                }
                SplineFamily::CatmullRom => {
                    let mut $b = RibbonCatmullRomGeom::builder();
                    $body;
                    Box::new($b.build()) as Box<dyn Geom>
                }
            }
        };
    }

    /// Draw a geom onto a 200×200 panel under the polar projection.
    fn draw_and_record_polar(mut g: Box<dyn Geom>) -> RecordingScene {
        use crate::plot::projection::Projection;
        let polar = Projection::polar();
        g.rebuild_diff_against_previous();
        let shapes = shapes();
        let scales = DirectScaleResolver::new();
        let mut scene = RecordingScene::default();
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let ctx = GeomContext::with_projection(panel, 96.0, &shapes, &scales, &polar);
        g.draw(&mut scene, &ctx);
        scene
    }

    /// The vertices of the first fill path in the recording scene.
    fn fill_points(scene: &RecordingScene) -> Vec<Point> {
        scene
            .ops
            .iter()
            .find_map(|op| match op {
                Op::Fill { path, .. } => Some(path.clone()),
                _ => None,
            })
            .expect("no fill emitted")
            .elements()
            .iter()
            .filter_map(|el| match el {
                crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => Some(*p),
                _ => None,
            })
            .collect()
    }

    // ── Builder & orientation selection ──

    #[test]
    fn explicit_y2_selects_horizontal() {
        let g = RibbonBSplineGeom::builder()
            .set("x", vec![0.0_f64, 0.25, 0.5, 0.75, 1.0])
            .set("y", vec![0.8_f64, 0.7, 0.9, 0.6, 0.8])
            .set("y2", 0.2_f64)
            .build();
        assert_eq!(g.orientation, Orientation::Horizontal);
    }

    #[test]
    fn explicit_x2_selects_vertical() {
        let g = RibbonCatmullRomGeom::builder()
            .set("x", vec![0.2_f64, 0.3, 0.1, 0.4, 0.2])
            .set("y", vec![0.0_f64, 0.25, 0.5, 0.75, 1.0])
            .set("x2", 0.8_f64)
            .build();
        assert_eq!(g.orientation, Orientation::Vertical);
    }

    #[test]
    fn both_secondaries_select_free() {
        let g = RibbonS9Geom::builder()
            .set("x", vec![0.0_f64, 0.25, 0.5])
            .set("y", vec![0.8_f64, 0.7, 0.9])
            .set("x2", vec![0.1_f64, 0.35, 0.6])
            .set("y2", vec![0.2_f64, 0.1, 0.3])
            .build();
        assert_eq!(g.orientation, Orientation::Free);
    }

    #[test]
    #[should_panic(expected = "needs at least one")]
    fn neither_secondary_panics() {
        RibbonS9Geom::builder()
            .set("x", vec![0.0_f64, 0.5, 1.0])
            .set("y", vec![0.5_f64, 0.6, 0.5])
            .build();
    }

    #[test]
    fn kind_tags() {
        assert_eq!(
            build_family(SplineFamily::BSpline).kind(),
            Some("ribbon-bspline")
        );
        assert_eq!(build_family(SplineFamily::S9).kind(), Some("ribbon-s9"));
        assert_eq!(
            build_family(SplineFamily::CatmullRom).kind(),
            Some("ribbon-catmull-rom")
        );
    }

    // ── Draw output, all families ──

    #[test]
    fn band_fills() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_family(family));
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Fill { .. })),
                1,
                "{family:?}"
            );
        }
    }

    #[test]
    fn interpolating_families_pass_through_the_knots() {
        // S9 and Catmull-Rom interpolate: both boundary curves pass
        // through every control point — the fill contour contains
        // every knot in pixel space.
        for family in [SplineFamily::S9, SplineFamily::CatmullRom] {
            let scene = draw_and_record_boxed(build_family(family));
            let pts: Vec<Point> = scene
                .ops
                .iter()
                .filter_map(|op| match op {
                    Op::Fill { path, .. } => Some(path.clone()),
                    _ => None,
                })
                .flat_map(|p| {
                    p.elements()
                        .iter()
                        .filter_map(|el| match el {
                            crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => {
                                Some(*p)
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            for (x, y) in band_xs()
                .iter()
                .zip(top_ys().iter())
                .chain(band_xs().iter().zip(bot_ys().iter()))
            {
                let expected = Point::new(x * 200.0, 200.0 - y * 200.0);
                assert!(
                    pts.iter()
                        .any(|p| (p.x - expected.x).abs() < 1e-6 && (p.y - expected.y).abs() < 1e-6),
                    "{family:?}: knot ({x}, {y}) not on the band"
                );
            }
        }
    }

    #[test]
    fn varying_fill_upgrades_to_mesh() {
        for family in FAMILIES {
            let x = Raw(band_xs());
            let y = Raw(top_ys());
            let y2 = Raw(bot_ys());
            let scene = match family {
                SplineFamily::BSpline => draw_and_record_boxed(Box::new(
                    RibbonBSplineGeom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", vec![red(), blue(), red(), blue()])
                        .build(),
                )),
                SplineFamily::S9 => draw_and_record_boxed(Box::new(
                    RibbonS9Geom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", vec![red(), blue(), red(), blue()])
                        .build(),
                )),
                SplineFamily::CatmullRom => draw_and_record_boxed(Box::new(
                    RibbonCatmullRomGeom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", vec![red(), blue(), red(), blue()])
                        .build(),
                )),
            };
            assert_eq!(
                count(&scene, |op| matches!(op, Op::DrawMesh { .. })),
                1,
                "{family:?}: varying fill should emit one mesh"
            );
        }
    }

    #[test]
    fn two_knots_per_curve_still_renders() {
        for family in FAMILIES {
            let x = Raw(vec![0.1_f64, 0.9]);
            let y = Raw(vec![0.8_f64, 0.8]);
            let y2 = Raw(vec![0.2_f64, 0.2]);
            let scene = match family {
                SplineFamily::BSpline => draw_and_record_boxed(Box::new(
                    RibbonBSplineGeom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", red())
                        .build(),
                )),
                SplineFamily::S9 => draw_and_record_boxed(Box::new(
                    RibbonS9Geom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", red())
                        .build(),
                )),
                SplineFamily::CatmullRom => draw_and_record_boxed(Box::new(
                    RibbonCatmullRomGeom::builder()
                        .set("x", x)
                        .set("y", y)
                        .set("y2", y2)
                        .set("fill", red())
                        .build(),
                )),
            };
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Fill { .. })),
                1,
                "{family:?}"
            );
        }
    }

    #[test]
    fn single_knot_skips() {
        let scene = draw_and_record_boxed(Box::new(
            RibbonCatmullRomGeom::builder()
                .set("x", Raw(vec![0.5_f64]))
                .set("y", Raw(vec![0.8_f64]))
                .set("y2", Raw(vec![0.2_f64]))
                .set("fill", red())
                .build(),
        ));
        assert!(scene.ops.is_empty(), "expected no ops, got {:?}", scene.ops);
    }

    #[test]
    fn fill_opacity_and_per_curve_stroke_opacity_act_independently() {
        let scene = draw_and_record_boxed(Box::new(
            RibbonS9Geom::builder()
                .set("x", Raw(band_xs()))
                .set("y", Raw(top_ys()))
                .set("y2", Raw(bot_ys()))
                .set("fill", red())
                .set("fill_opacity", 0.3_f64)
                .set("stroke", blue())
                .set("stroke_opacity", 0.6_f64)
                .set("stroke2", blue())
                .set("stroke_opacity2", 0.9_f64)
                .build(),
        ));
        let mut strokes: Vec<f32> = Vec::new();
        for op in &scene.ops {
            match op {
                Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => assert!((c.components[3] - 0.3).abs() < 1e-6, "band fill {c:?}"),
                Op::Stroke {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => strokes.push(c.components[3]),
                _ => {}
            }
        }
        strokes.sort_by(f32::total_cmp);
        strokes.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        assert_eq!(strokes.len(), 2, "one alpha per outline: {strokes:?}");
        assert!((strokes[0] - 0.6).abs() < 1e-6, "curve A {:?}", strokes[0]);
        assert!((strokes[1] - 0.9).abs() < 1e-6, "curve B {:?}", strokes[1]);
    }

    #[test]
    fn solid_fill_emits_one_path_fill_and_no_mesh() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.3, 0.5, 0.7, 0.9]))
                .set("y", Raw(vec![0.6_f64, 0.8, 0.9, 0.7, 0.6]))
                .set("y2", Raw(0.2_f64))
                .set("fill", red())));
            assert_eq!(
                count(&scene, |op| matches!(
                    op,
                    Op::Fill {
                        brush: Brush::Solid(_),
                        ..
                    }
                )),
                1,
                "{family:?}"
            );
            assert_eq!(
                count(&scene, |op| matches!(op, Op::DrawMesh { .. })),
                0,
                "{family:?}"
            );
        }
    }

    #[test]
    fn bspline_passes_through_clamped_endpoints() {
        // The B-spline approximates, but its clamped knots pin the
        // first control point onto the curve: the fill contour starts
        // at curve A's first control point in pixel space.
        let scene = draw_and_record_boxed(Box::new(
            RibbonBSplineGeom::builder()
                .set("x", Raw(vec![0.1_f64, 0.3, 0.7, 0.9]))
                .set("y", Raw(vec![0.8_f64, 0.9, 0.9, 0.8]))
                .set("y2", Raw(vec![0.2_f64, 0.1, 0.1, 0.2]))
                .set("fill", red())
                .build(),
        ));
        let start = fill_points(&scene)[0];
        // (0.1, 0.8) on a 200×200 Cartesian panel → (20, 40) px.
        assert!((start.x - 20.0).abs() < 1.0, "start {start:?}");
        assert!((start.y - 40.0).abs() < 1.0, "start {start:?}");
    }

    #[test]
    fn two_control_points_per_curve_renders_as_quad() {
        // Two points per curve leave nothing to bend: each boundary is
        // a straight segment, so the fill contour turns at exactly four
        // corners — the two control points of each curve — however
        // finely the segments are sampled.
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.9]))
                .set("y", Raw(vec![0.8_f64, 0.7]))
                .set("y2", Raw(vec![0.2_f64, 0.3]))
                .set("fill", red())));
            let mut pts = fill_points(&scene);
            pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9);
            let n = pts.len();
            let corners: Vec<Point> = (0..n)
                .filter(|&i| {
                    let (a, b, c) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
                    ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs() > 1e-6
                })
                .map(|i| pts[i])
                .collect();
            assert_eq!(corners.len(), 4, "{family:?}: corners {corners:?}");
            for (x, y) in [(0.1, 0.8), (0.9, 0.7), (0.9, 0.3), (0.1, 0.2)] {
                let expected = Point::new(x * 200.0, 200.0 - y * 200.0);
                assert!(
                    corners
                        .iter()
                        .any(|p| (p.x - expected.x).abs() < 1e-6 && (p.y - expected.y).abs() < 1e-6),
                    "{family:?}: corner ({x}, {y}) missing from {corners:?}"
                );
            }
        }
    }

    #[test]
    fn no_fill_no_stroke_emits_nothing() {
        for family in FAMILIES {
            // Colour defaults cleared: the channel-or-nothing semantic.
            let mut theme = crate::plot::theme::Theme::default();
            theme.plot.geom.polygon.fill = None;
            theme.plot.geom.polygon.stroke = None;
            let mut g = build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.5, 0.9]))
                .set("y", Raw(vec![0.5_f64, 0.7, 0.5]))
                .set("y2", Raw(0.2_f64)));
            g.rebuild_diff_against_previous();
            let shapes = shapes();
            let scales = DirectScaleResolver::new();
            let mut scene = RecordingScene::default();
            g.draw(
                &mut scene,
                &ctx(Rect::new(0.0, 0.0, 200.0, 200.0), &shapes, &scales).with_theme(&theme),
            );
            assert!(scene.ops.is_empty(), "{family:?}: got {:?}", scene.ops);
        }
    }

    #[test]
    fn stroke_only_curve_a_emits_one_stroke() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.3, 0.7, 0.9]))
                .set("y", Raw(vec![0.6_f64, 0.8, 0.9, 0.7]))
                .set("y2", Raw(0.2_f64))
                .set("stroke", red())
                .set("linewidth", 2.0_f64)));
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Stroke { .. })),
                1,
                "{family:?}"
            );
        }
    }

    #[test]
    fn stroke_both_curves_emits_two_strokes() {
        for family in FAMILIES {
            let scene = draw_and_record_boxed(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.3, 0.7, 0.9]))
                .set("y", Raw(vec![0.6_f64, 0.8, 0.9, 0.7]))
                .set("y2", Raw(vec![0.2_f64, 0.3, 0.3, 0.2]))
                .set("stroke", red())
                .set("stroke2", blue())
                .set("linewidth", 2.0_f64)
                .set("linewidth2", 2.0_f64)));
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Stroke { .. })),
                2,
                "{family:?}"
            );
        }
    }

    // ── Polar caps, all families ──

    #[test]
    fn polar_band_caps_are_densified_in_panel_mode() {
        // Free orientation under polar in `"panel"` interpolation mode:
        // the spline portions are built between projected control
        // points, but the closing caps still curve along the polar arc,
        // leaving off-chord vertices in the fill contour.
        for family in FAMILIES {
            let scene = draw_and_record_polar(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.5, 0.9]))
                .set("y", Raw(vec![0.8_f64, 0.85, 0.8]))
                .set("x2", Raw(vec![0.2_f64, 0.5, 0.8]))
                .set("y2", Raw(vec![0.4_f64, 0.45, 0.4]))
                .set("interpolation", "panel")
                .set("fill", red())));
            let off_chord = fill_points(&scene)
                .windows(3)
                .filter(|w| {
                    let (a, b, c) = (w[0], w[1], w[2]);
                    ((b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)).abs() > 0.5
                })
                .count();
            assert!(
                off_chord > 0,
                "{family:?}: expected at least one off-chord vertex in the polar cap"
            );
        }
    }

    #[test]
    fn polar_mesh_path_appends_cap_fan_triangles_for_outward_bulge() {
        // Chord-diagram-style data: both curves' endpoints sit on the
        // outer ring and the middle control points dip to the polar
        // centre. Each cap joins two outer-ring points at constant high
        // r, so its arc bulges outward while the strip sweeps inward —
        // the cap fan adds triangles beyond the bare strip.
        for family in FAMILIES {
            let scene = draw_and_record_polar(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.1, 0.9, 0.9]))
                .set("y", Raw(vec![0.9_f64, 0.0, 0.0, 0.9]))
                .set("x2", Raw(vec![0.2_f64, 0.2, 0.8, 0.8]))
                .set("y2", Raw(vec![0.9_f64, 0.0, 0.0, 0.9]))
                .set("fill", vec![red(), red(), blue(), blue()])));
            let mesh = scene
                .ops
                .iter()
                .find_map(|op| match op {
                    Op::DrawMesh { mesh, .. } => Some(mesh),
                    _ => None,
                })
                .expect("no mesh emitted");
            // `ribbon_band_mesh` emits 4 vertices per quad; a strip of
            // N merged-u pairs has 2 * (N - 1) triangles.
            let strip_n_pairs = mesh.vertices.len() / 4;
            let strip_triangles = 2 * strip_n_pairs.saturating_sub(1);
            assert!(
                mesh.triangle_count() > strip_triangles,
                "{family:?}: expected cap fan triangles beyond the bare strip \
                 (got {} triangles, {} from strip)",
                mesh.triangle_count(),
                strip_triangles
            );
        }
    }

    #[test]
    fn polar_mesh_path_skips_cap_fan_when_cap_bulges_into_strip() {
        // Annular-band data: curve A at high r, curve B at low r, both
        // over the same angular range. Each cap arc bulges into the
        // strip, so a fan would double-fill it and is skipped: the mesh
        // holds only the strip's quads.
        for family in FAMILIES {
            let scene = draw_and_record_polar(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.5, 0.9]))
                .set("y", Raw(vec![0.8_f64, 0.85, 0.8]))
                .set("x2", Raw(vec![0.2_f64, 0.5, 0.8]))
                .set("y2", Raw(vec![0.4_f64, 0.45, 0.4]))
                .set("fill", vec![red(), blue(), red()])));
            let mesh = scene
                .ops
                .iter()
                .find_map(|op| match op {
                    Op::DrawMesh { mesh, .. } => Some(mesh),
                    _ => None,
                })
                .expect("no mesh emitted");
            // Every quad contributes 4 vertices and 6 indices.
            assert_eq!(
                mesh.vertices.len() % 4,
                0,
                "{family:?}: expected only quad vertices, got {}",
                mesh.vertices.len()
            );
            assert_eq!(
                mesh.indices.len() % 6,
                0,
                "{family:?}: expected only quad indices, got {}",
                mesh.indices.len()
            );
        }
    }

    #[test]
    fn ternary_band_stays_inside_the_triangle() {
        // Under Ternary both control triples are normalised before
        // the splines are built, so the fill contour — spline samples
        // plus the terminal caps — never leaves the simplex.
        use crate::plot::projection::Projection;
        let proj = Projection::ternary();
        let panel = Rect::new(0.0, 0.0, 300.0, 260.0);
        for family in FAMILIES {
            let mut g = build_ribbon!(family, |b| b
                .set("x", Raw(vec![10.0_f64, 20.0, 30.0, 25.0]))
                .set("y", Raw(vec![20.0, 50.0, 20.0, 25.0]))
                .set("z", Raw(vec![70.0, 30.0, 50.0, 50.0]))
                .set("y2", Raw(vec![40.0, 60.0, 40.0, 45.0]))
                .set("fill", red()));
            g.rebuild_diff_against_previous();
            let shapes = shapes();
            let scales = DirectScaleResolver::new();
            let mut scene = RecordingScene::default();
            let ctx = GeomContext::with_projection(panel, 96.0, &shapes, &scales, &proj);
            g.draw(&mut scene, &ctx);
            let tern = proj.as_ternary().unwrap();
            let [va, vb, vc] = tern.vertices(panel);
            let d = (vb.y - vc.y) * (va.x - vc.x) + (vc.x - vb.x) * (va.y - vc.y);
            for p in fill_points(&scene) {
                let a = ((vb.y - vc.y) * (p.x - vc.x) + (vc.x - vb.x) * (p.y - vc.y)) / d;
                let b = ((vc.y - va.y) * (p.x - vc.x) + (va.x - vc.x) * (p.y - vc.y)) / d;
                for (k, w) in [a, b, 1.0 - a - b].iter().enumerate() {
                    assert!(
                        *w >= -1e-9,
                        "{family:?}: fill vertex {p:?} escaped the simplex: weight {k} = {w}"
                    );
                }
            }
        }
    }

    #[test]
    fn polar_mesh_path_wraps_in_clip_layer() {
        // Under a non-linear projection the mesh draws inside a layer
        // clipped to the fill contour with its densified caps, which
        // carves inward cap overshoots off the strip.
        for family in FAMILIES {
            let scene = draw_and_record_polar(build_ribbon!(family, |b| b
                .set("x", Raw(vec![0.1_f64, 0.5, 0.9]))
                .set("y", Raw(vec![0.8_f64, 0.85, 0.8]))
                .set("x2", Raw(vec![0.2_f64, 0.5, 0.8]))
                .set("y2", Raw(vec![0.4_f64, 0.45, 0.4]))
                .set("fill", vec![red(), blue(), red()])));
            let mut saw_push = false;
            let mut saw_mesh_after_push = false;
            let mut saw_pop_after_mesh = false;
            for op in &scene.ops {
                match op {
                    Op::PushLayer { .. } => saw_push = true,
                    Op::DrawMesh { .. } if saw_push => saw_mesh_after_push = true,
                    Op::PopLayer if saw_mesh_after_push => saw_pop_after_mesh = true,
                    _ => {}
                }
            }
            assert!(
                saw_push && saw_mesh_after_push && saw_pop_after_mesh,
                "{family:?}: expected push_layer → draw_mesh → pop_layer under polar"
            );
        }
    }
}
