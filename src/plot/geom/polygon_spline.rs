//! Spline-smoothed polygon geoms — `PolygonBSplineGeom`,
//! `PolygonS9Geom`, `PolygonCatmullRomGeom`.
//!
//! The closed counterparts of the three spline curve geoms, in the
//! same relationship [`RibbonBSplineGeom`](super::RibbonBSplineGeom)
//! has to [`RibbonGeom`](super::RibbonGeom): the channel surface
//! follows [`PolygonGeom`](super::PolygonGeom)'s, but each ring's
//! vertex polygon is smoothed into a closed spline before it is
//! filled and stroked. The three families differ the way their curve
//! geoms do:
//!
//! - **B-spline** — *approximates* the ring's control polygon, C2
//!   across the seam, with a per-mark `degree` (default 3).
//! - **S9** — *interpolates* every vertex, G2 at each one (a global
//!   solve; a knot's move ripples through the whole ring).
//! - **Catmull-Rom** — *interpolates* every vertex, C1 at each one
//!   (local tangents; a knot's move fades after two segments), with a
//!   per-mark `alpha` knot spacing (`0.0` uniform, `0.5` centripetal =
//!   default, `1.0` chordal).
//!
//! Channels consumed (per family, plus the family channel noted
//! above):
//!
//! - `"x"`, `"y"` — control-point position (required; data; numeric).
//! - `"z"` — control-point third spatial position (optional; data;
//!   numeric; default `0.0`). Read only by 3-channel projections
//!   (Ternary, as the third barycentric weight). Each control triple
//!   passes through
//!   [`Projection::normalize_domain`](crate::plot::projection::Projection::normalize_domain)
//!   before the closed spline is built, so under Ternary the ring is
//!   smoothed in barycentric weights and stays inside the simplex.
//! - `"x_offset"`, `"y_offset"`, `"x_band"`, `"y_band"` — per-row
//!   offsets / band fractions, as on the curve geoms.
//! - `"ring"` — per-row ring identifier (any DataColumn variant),
//!   bucketing a mark's rows into separate rings — outer ring + 0+
//!   holes — combined under the EvenOdd fill rule, exactly as
//!   `PolygonGeom`.
//! - `"fill"`, `"fill_opacity"`, `"stroke"`, `"stroke_opacity"`,
//!   `"linewidth"`, `"linetype"`, `"dash_offset"`, `"cap"`, `"join"` —
//!   per-mark styling, resolved at the mark's first row. A varying
//!   `"stroke"` / `"linewidth"` upgrades the outline to a per-vertex
//!   tessellated mesh (the same ribbon upgrade `PolygonGeom` makes),
//!   gated to `"expand" = 0`.
//! - `"expand"` — signed pt offset applied to every flattened ring of
//!   the mark (per-mark; default `0.0`). Where `PolygonGeom` offsets
//!   the vertex polygon, these geoms offset the *flattened spline* —
//!   positive grows outward, negative contracts inward; holes are
//!   offset in the opposite direction automatically.
//! - `"interpolation"` — `"domain"` (default) or `"panel"`, with the
//!   same contract as the curve geoms: build the closed spline in
//!   channel-fraction space and project sample-by-sample, or project
//!   first and smooth in pixel space. The same similarity caveat as
//!   the curve geoms applies to S9 and to Catmull-Rom with
//!   `alpha > 0`.
//! - `"angle"` — rotation in **radians** around the outer ring's
//!   centroid, mathematical CCW (per-mark; default `0.0`), applied to
//!   the constructed path as a rigid body.
//! - `"pick_id"` — per-mark pick id (resolved at the mark's first row).
//!
//! Differences from `PolygonGeom`, beyond the smoothing itself:
//!
//! - No `"corner_radius"` / `"corner_max_angle"` — a spline ring has
//!   no corners to round.
//! - No `"vertex_marker"` family — stamps land on data vertices, and
//!   only the interpolating families' outlines pass through them, so
//!   the polygon's trim-around-vertex machinery has no uniform
//!   meaning here.
//! - Rings need three finite vertices: a closed spline through fewer
//!   is degenerate, so the ring drops out (a `PolygonGeom` ring drops
//!   at the same count).
//!
//! The three structs share one draw core below; only their channel
//! catalogs, family parameters and `kind` tags differ.

use crate::color::{lerp_color, Color};
use crate::geometry::{Affine, Point, Rect};
use crate::plot::scale::Scale;
use crate::plot::value::DataColumn;
use crate::primitives::{polygon_ribbon_full, RibbonOptions};
use crate::scene::SceneBuilder;

use super::bspline_eval::{build_polyline_fallback, InterpolationSpace};
use super::outline::{
    draw_polygon_fill_and_stroke, emit_dashed_ribbon, expand_polygons, PolygonSpec,
};
use super::polygon::{build_marks_from_columns, PolygonMarkSlot};
use super::resolve::{
    apply_per_row_offsets_wrapped, bracket_wrapped, brush_override_alpha, channel_color_space,
    channel_varies_across, override_alpha, pt_to_px, resolve_angle_channel,
    resolve_brush_channel_or_theme, resolve_cap_channel, resolve_color_channel,
    resolve_color_channel_or_theme, resolve_join_channel, resolve_linetype_channel,
    resolve_number_channel, resolve_number_channel_or, resolve_pick_id, resolve_str_channel_or,
    ChannelBind, PositionMap,
};
use super::spline_family::{resolve_family_param, SolveKey, SolveSlot, SolvedCurve, SplineFamily};
use super::state::{finalize_state, require_x_and_siblings, GeomState, KeysStrategy};
use super::{BuildableGeom, Channel, ExpectedOutput, Geom, GeomBuilder, GeomContext, Keys};

/// Miter clamp ratio passed to Clipper2 for `"expand"` offsets.
/// Matches `PolygonGeom`'s.
const MITER_LIMIT: f64 = 4.0;

// ─── Draw-time channel/scale bundle ──────────────────────────────────────────

/// Channel + scale references for one draw call. Built once at the top
/// of `draw`, then threaded into [`draw_one_mark`]. The family
/// channels are looked up unconditionally; each family reads only its
/// own.
#[derive(Clone, Copy)]
struct SplinePolygonDrawCtx<'a> {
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
    fill: ChannelBind<'a>,
    fill_opacity: ChannelBind<'a>,
    stroke: ChannelBind<'a>,
    stroke_opacity: ChannelBind<'a>,
    linewidth: ChannelBind<'a>,
    linetype: ChannelBind<'a>,
    dash_offset: ChannelBind<'a>,
    cap: ChannelBind<'a>,
    join: ChannelBind<'a>,
    expand: ChannelBind<'a>,
    interpolation: ChannelBind<'a>,
    angle: ChannelBind<'a>,
    pick_id: ChannelBind<'a>,
}

impl<'a> SplinePolygonDrawCtx<'a> {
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
            fill: b("fill"),
            fill_opacity: b("fill_opacity"),
            stroke: b("stroke"),
            stroke_opacity: b("stroke_opacity"),
            linewidth: b("linewidth"),
            linetype: b("linetype"),
            dash_offset: b("dash_offset"),
            cap: b("cap"),
            join: b("join"),
            expand: b("expand"),
            interpolation: b("interpolation"),
            angle: b("angle"),
            pick_id: b("pick_id"),
        })
    }
}

// ─── Shared mark builder ─────────────────────────────────────────────────────

/// Build the mark layout from the current keys + ring columns — the
/// same bucketing `PolygonGeom` uses.
fn build_spline_polygon_marks(state: &GeomState) -> Vec<PolygonMarkSlot> {
    let ring_ch = state.channels.get("ring");
    match &state.keys {
        Keys::Positional(n) => (0..*n)
            .map(|i| PolygonMarkSlot {
                first_row: i,
                rings: vec![vec![i]],
            })
            .collect(),
        Keys::Explicit(col) => build_marks_from_columns(col, ring_ch),
    }
}

/// Solve one ring's closed spline, memoized across frames in
/// `ring_slot`: a redraw whose solve inputs are unchanged reuses the
/// solved curve. Falls back to a closed straight polygon through the
/// control points when the family cannot fit the polygon. The
/// samples' row positions run one lap, `u ∈ [0, n]`, with the final
/// sample revisiting the first.
#[allow(clippy::too_many_arguments)]
fn solve_ring_cached(
    ring_slot: &mut SolveSlot,
    family: SplineFamily,
    ctrl_frac: Vec<Point>,
    ctrl_z: Vec<f64>,
    family_param: super::spline_family::FamilyParam,
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
) -> Vec<(f64, Point)> {
    let panel_key = match mode {
        InterpolationSpace::Panel => Some(panel),
        InterpolationSpace::Domain => None,
    };
    let hit = matches!(
        &*ring_slot,
        Some((key, _))
            if key.param == family_param
                && key.mode == mode
                && key.panel == panel_key
                && key.ctrl == ctrl_frac
    );
    if !hit {
        *ring_slot = Some((
            SolveKey {
                ctrl: ctrl_frac.clone(),
                param: family_param,
                mode,
                panel: panel_key,
            },
            SolvedCurve::solve_closed(family, &ctrl_frac, &ctrl_z, family_param, panel, ctx, mode),
        ));
    }
    let Some((_, solved)) = ring_slot else {
        unreachable!("the slot is always filled above")
    };
    match solved {
        Some(solved) => solved.flatten(panel, ctx),
        None => {
            let mut ring = build_polyline_fallback(&ctrl_frac, &ctrl_z, panel, ctx);
            if let Some(first) = ring.first().copied() {
                let u = ring.len() as f64;
                ring.push((u, first.1));
            }
            ring
        }
    }
}

// ─── Shared draw core ────────────────────────────────────────────────────────

/// Render a single smoothed-polygon mark — per-mark channel
/// resolution, per-ring closed-spline flattening, expand, fill +
/// closed stroke or per-vertex outline mesh. Each mark is
/// independent; the caller iterates.
#[allow(clippy::too_many_arguments)]
fn draw_one_mark(
    scene: &mut dyn SceneBuilder,
    ctx: &GeomContext<'_>,
    dc: SplinePolygonDrawCtx<'_>,
    family: SplineFamily,
    mark: &PolygonMarkSlot,
    cache_slots: &mut Vec<SolveSlot>,
) {
    let panel = ctx.panel_rect;
    let theme = super::spline_family::shape_theme(ctx.theme);
    let SplinePolygonDrawCtx {
        x_col,
        y_col,
        x_scale,
        y_scale,
        z: ChannelBind {
            ch: z_ch,
            scale: z_scale,
        },
        degree: ChannelBind {
            ch: degree_ch,
            scale: degree_scale,
        },
        alpha: ChannelBind {
            ch: alpha_ch,
            scale: alpha_scale,
        },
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
        fill: ChannelBind {
            ch: fill_ch,
            scale: fill_scale,
        },
        fill_opacity:
            ChannelBind {
                ch: fill_opacity_ch,
                scale: fill_opacity_scale,
            },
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
        linetype:
            ChannelBind {
                ch: linetype_ch,
                scale: linetype_scale,
            },
        dash_offset:
            ChannelBind {
                ch: dash_offset_ch,
                scale: dash_offset_scale,
            },
        cap: ChannelBind {
            ch: cap_ch,
            scale: cap_scale,
        },
        join: ChannelBind {
            ch: join_ch,
            scale: join_scale,
        },
        expand: ChannelBind {
            ch: expand_ch,
            scale: expand_scale,
        },
        interpolation:
            ChannelBind {
                ch: interpolation_ch,
                scale: interpolation_scale,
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
    } = dc;

    let x_pos = PositionMap::new(x_scale);
    let y_pos = PositionMap::new(y_scale);
    let i0 = mark.first_row;

    let fill_brush = brush_override_alpha(
        resolve_brush_channel_or_theme(
            fill_ch,
            fill_scale,
            i0,
            theme.fill.as_ref().map(|tc| tc.resolve(&ctx.theme.palette)),
        ),
        resolve_number_channel(fill_opacity_ch, fill_opacity_scale, i0),
    );
    let stroke_color = override_alpha(
        resolve_color_channel_or_theme(
            stroke_ch,
            stroke_scale,
            i0,
            theme
                .stroke
                .as_ref()
                .map(|tc| tc.resolve(&ctx.theme.palette)),
        ),
        resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, i0),
    );
    if fill_brush.is_none() && stroke_color.is_none() {
        return;
    }

    let expand_pt = resolve_number_channel_or(expand_ch, expand_scale, i0, 0.0);
    let expand_px = pt_to_px(expand_pt, ctx.dpi);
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
    let family_param = resolve_family_param(
        family,
        ChannelBind {
            ch: degree_ch,
            scale: degree_scale,
        },
        ChannelBind {
            ch: alpha_ch,
            scale: alpha_scale,
        },
        i0,
    );

    // ── Ribbon-mode decision. Upgrade the outline to a per-vertex
    // tessellated mesh per ring when `linewidth` or `stroke` varies
    // within the mark, gated to no `expand` — same rule PolygonGeom
    // applies. The fill emission is unaffected.
    let dash_pattern = resolve_linetype_channel(linetype_ch, linetype_scale, i0);
    let all_rows: Vec<usize> = mark.rings.iter().flatten().copied().collect();
    let linewidth_varies = channel_varies_across(linewidth_ch, linewidth_scale, &all_rows);
    let stroke_varies = channel_varies_across(stroke_ch, stroke_scale, &all_rows)
        || channel_varies_across(stroke_opacity_ch, stroke_opacity_scale, &all_rows);
    let ribbon_mode =
        stroke_color.is_some() && expand_pt == 0.0 && (linewidth_varies || stroke_varies);

    let fallback_stroke = stroke_color.unwrap_or_else(|| Color::new([0.0, 0.0, 0.0, 1.0]));
    let stroke_space = channel_color_space(stroke_scale);
    let linewidth_pt = resolve_number_channel_or(
        linewidth_ch,
        linewidth_scale,
        i0,
        theme
            .linewidth_pt
            .unwrap_or(crate::plot::theme::DEFAULT_LINEWIDTH_PT),
    );

    // ── Per-ring flattening. Each ring's control polygon is smoothed
    // into a closed spline and sampled in pixel space; the lap-closing
    // duplicate sample is dropped so the ring matches the polygon
    // helper's closed-ring convention.
    let mut rings_pts: Vec<Vec<Point>> = Vec::with_capacity(mark.rings.len());
    let mut rings_widths: Vec<Vec<f64>> = if ribbon_mode {
        Vec::with_capacity(mark.rings.len())
    } else {
        Vec::new()
    };
    let mut rings_colors: Vec<Vec<Color>> = if ribbon_mode {
        Vec::with_capacity(mark.rings.len())
    } else {
        Vec::new()
    };
    cache_slots.resize_with(mark.rings.len(), || None);
    for (ring_slot, ring) in cache_slots.iter_mut().zip(&mark.rings) {
        let mut ctrl_frac: Vec<Point> = Vec::with_capacity(ring.len());
        let mut ctrl_z: Vec<f64> = Vec::with_capacity(ring.len());
        let mut ctrl_rows: Vec<usize> = Vec::with_capacity(ring.len());
        for &i in ring {
            let x_band = resolve_number_channel_or(x_band_ch, x_band_scale, i, 0.0);
            let y_band = resolve_number_channel_or(y_band_ch, y_band_scale, i, 0.0);
            let xf = x_pos.map(&x_col.get(i), x_band);
            let yf = y_pos.map(&y_col.get(i), y_band);
            if !xf.is_finite() || !yf.is_finite() {
                continue;
            }
            // Ternary's third weight; 0.0 when `"z"` is unbound. The
            // normalisation hook rescales the triple to barycentric
            // weights under a 3-channel projection; it is a no-op
            // elsewhere.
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
        if ctrl_frac.len() < 3 {
            continue;
        }
        // The smoothing interpolates the angular coordinate, so a
        // ring crossing the polar seam must walk it the short way.
        if interpolation_mode == InterpolationSpace::Domain {
            ctx.projection.unwrap_closed_ring(&mut ctrl_frac);
        }
        let mut samples = solve_ring_cached(
            ring_slot,
            family,
            ctrl_frac,
            ctrl_z,
            family_param,
            panel,
            ctx,
            interpolation_mode,
        );
        // Drop the lap-closing sample: it revisits the first point,
        // and the closed-ring helpers close explicitly.
        if samples.len() >= 2 {
            let first = samples[0].1;
            let last = samples[samples.len() - 1].1;
            if (first.x - last.x).abs() < 1e-9 && (first.y - last.y).abs() < 1e-9 {
                samples.pop();
            }
        }
        if samples.len() < 3 {
            continue;
        }

        let mut ring_pts: Vec<Point> = samples.iter().map(|(_, p)| *p).collect();
        let ring_us: Vec<f64> = samples.iter().map(|(u, _)| *u).collect();
        apply_per_row_offsets_wrapped(
            &mut ring_pts,
            &ring_us,
            &ctrl_rows,
            x_offset_ch,
            x_offset_scale,
            y_offset_ch,
            y_offset_scale,
            ctx.dpi,
        );

        if ribbon_mode {
            let n_rows = ctrl_rows.len();
            let row_color = |i: usize| -> Color {
                override_alpha(
                    resolve_color_channel(stroke_ch, stroke_scale, ctrl_rows[i]),
                    resolve_number_channel(stroke_opacity_ch, stroke_opacity_scale, ctrl_rows[i]),
                )
                .unwrap_or(fallback_stroke)
            };
            let row_half_width_px = |i: usize| -> f64 {
                let w_pt = resolve_number_channel_or(
                    linewidth_ch,
                    linewidth_scale,
                    ctrl_rows[i],
                    linewidth_pt,
                );
                // Clamp so a scale range reaching below zero pinches the
                // ribbon shut instead of flipping its shoulders.
                (pt_to_px(w_pt, ctx.dpi) * 0.5).max(0.0)
            };
            let mut widths = Vec::with_capacity(ring_us.len());
            let mut colors = Vec::with_capacity(ring_us.len());
            for &u in &ring_us {
                let (lo, hi, t) = bracket_wrapped(u, n_rows);
                widths.push(
                    row_half_width_px(lo) + t * (row_half_width_px(hi) - row_half_width_px(lo)),
                );
                colors.push(lerp_color(row_color(lo), row_color(hi), t, stroke_space));
            }
            rings_widths.push(widths);
            rings_colors.push(colors);
        }
        rings_pts.push(ring_pts);
    }
    if rings_pts.is_empty() {
        return;
    }

    // Rotation pivot: outer-ring centroid in panel space, before
    // `expand` deforms the rings.
    let angle = resolve_angle_channel(angle_ch, angle_scale, i0);
    let xform = if angle == 0.0 {
        Affine::IDENTITY
    } else {
        let outer = &rings_pts[0];
        let n_pts = outer.len() as f64;
        let cx = outer.iter().map(|p| p.x).sum::<f64>() / n_pts;
        let cy = outer.iter().map(|p| p.y).sum::<f64>() / n_pts;
        Affine::rotate_about(-angle, Point::new(cx, cy))
    };

    let offset_rings = expand_polygons(rings_pts, None, expand_px, MITER_LIMIT);
    if offset_rings.iter().all(|r| r.len() < 3) {
        return;
    }

    let pick = resolve_pick_id(pick_id_ch, pick_id_scale, i0);
    let dash_offset_pt = resolve_number_channel_or(dash_offset_ch, dash_offset_scale, i0, 0.0);
    let cap = resolve_cap_channel(cap_ch, cap_scale, i0, theme.cap);
    let join = resolve_join_channel(join_ch, join_scale, i0, theme.join);

    // The shared helper emits the EvenOdd fill (when bound) and the
    // closed stroke (when bound). Ribbon mode replaces the closed
    // stroke with a per-ring mesh, so the helper's stroke is
    // suppressed in that case and the mesh emitted below.
    let spec = PolygonSpec {
        fill_brush,
        stroke_color: if ribbon_mode { None } else { stroke_color },
        linewidth_pt,
        dash_pattern: dash_pattern.clone(),
        dash_offset_pt,
        cap,
        join,
        corner_rounding: None,
        marker_fill: stroke_color.unwrap_or(Color::new([0.0, 0.0, 0.0, 1.0])),
        xform,
        pick,
    };
    draw_polygon_fill_and_stroke(scene, ctx, &offset_rings, &spec);

    // Per-ring outline meshes in ribbon mode. The per-vertex widths
    // carry the outline's thickness, so the per-mark `linewidth` value
    // has no say here.
    if ribbon_mode {
        let opts = RibbonOptions {
            half_width: 0.0,
            cap,
            join,
            miter_limit: MITER_LIMIT,
            ..Default::default()
        };
        for (r, ring) in offset_rings.iter().enumerate() {
            if ring.len() < 3 || r >= rings_widths.len() {
                continue;
            }
            let widths = &rings_widths[r];
            let colors = &rings_colors[r];
            if dash_pattern.is_empty() {
                let mesh = polygon_ribbon_full(ring, Some(colors), Some(widths), &opts);
                scene.draw_mesh(&mesh, xform, pick);
            } else {
                // Closed-ring dash walk: start at the thinnest vertex,
                // where the pattern's seam is least visible.
                let start = widths
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                let mut pts: Vec<Point> = ring[start..].to_vec();
                pts.extend_from_slice(&ring[..start]);
                let mut ws: Vec<f64> = widths[start..].to_vec();
                ws.extend_from_slice(&widths[..start]);
                let mut cs: Vec<Color> = colors[start..].to_vec();
                cs.extend_from_slice(&colors[..start]);
                pts.push(pts[0]);
                ws.push(ws[0]);
                cs.push(cs[0]);
                emit_dashed_ribbon(
                    scene,
                    ctx.shapes,
                    ctx.dpi,
                    ctx.theme
                        .plot
                        .geom
                        .point
                        .marker_outline_pt
                        .unwrap_or(crate::plot::theme::DEFAULT_MARKER_OUTLINE_PT),
                    &pts,
                    &ws,
                    &cs,
                    stroke_space,
                    &dash_pattern,
                    pt_to_px(dash_offset_pt, ctx.dpi),
                    cap,
                    join,
                    xform,
                    pick,
                );
            }
        }
    }
}

// ─── The three geoms ─────────────────────────────────────────────────────────

/// Generate one spline-polygon geom struct with its `BuildableGeom`
/// and `Geom` impls, delegating to the shared draw core.
macro_rules! spline_polygon_geom {
    ($name:ident, $family:expr, $kind:literal, $channels:ident, $doc:literal) => {
        #[doc = $doc]
        pub struct $name {
            pub(crate) state: GeomState,
            /// Cached mark layout — rebuilt by
            /// `rebuild_diff_against_previous` or lazily inside `draw`.
            pub(crate) marks: Vec<PolygonMarkSlot>,
            /// Per-mark, per-ring solved-spline memo, indexed like
            /// `marks` then the mark's rings: a redraw whose solve
            /// inputs are unchanged reuses the solved curve. Cleared
            /// on any data diff.
            pub(crate) solve_cache:
                std::cell::RefCell<Vec<Vec<Option<(SolveKey, Option<SolvedCurve>)>>>>,
        }

        crate::impl_geom_inherents_grouped!($name);

        impl $name {
            /// Build the mark layout from the current keys + ring
            /// columns.
            pub(crate) fn build_marks(&self) -> Vec<PolygonMarkSlot> {
                build_spline_polygon_marks(&self.state)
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
                    Keys::Explicit(col) if !col.is_empty() => {
                        let prev_ring = self.state.prev_channels.get("ring");
                        build_marks_from_columns(col, prev_ring)
                    }
                    _ => Vec::new(),
                };
                let first_rows = |ms: &[PolygonMarkSlot]| -> Vec<usize> {
                    ms.iter().map(|m| m.first_row).collect()
                };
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
                let marks: &[PolygonMarkSlot] = if self.marks.is_empty() && !self.is_empty() {
                    owned_marks = self.build_marks();
                    &owned_marks
                } else {
                    &self.marks
                };
                if marks.is_empty() {
                    return;
                }

                let dc = match SplinePolygonDrawCtx::build(&self.state.channels, ctx) {
                    Some(dc) => dc,
                    None => return,
                };

                let mut cache = self.solve_cache.borrow_mut();
                cache.resize_with(marks.len(), Vec::new);
                for (slots, mark) in cache.iter_mut().zip(marks.iter()) {
                    draw_one_mark(scene, ctx, dc, $family, mark, slots);
                }
            }
        }
    };
}

/// Channel entries shared by all three spline-polygon geoms, in
/// catalog order.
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
            ("ring", ExpectedOutput::Any),
            ("interpolation", ExpectedOutput::Strings),
            ("fill", ExpectedOutput::Fills),
            ("fill_opacity", ExpectedOutput::Numbers),
            ("stroke", ExpectedOutput::Colors),
            ("stroke_opacity", ExpectedOutput::Numbers),
            ("linewidth", ExpectedOutput::Numbers),
            ("linetype", ExpectedOutput::Linetypes),
            ("dash_offset", ExpectedOutput::Numbers),
            ("cap", ExpectedOutput::Strings),
            ("join", ExpectedOutput::Strings),
            ("expand", ExpectedOutput::Numbers),
            ("angle", ExpectedOutput::Numbers),
            ("pick_id", ExpectedOutput::Numbers),
        ]
    };
}

/// Catalog of channels `PolygonBSplineGeom` recognises: the common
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

/// Catalog of channels `PolygonS9Geom` recognises: the common surface.
const S9_CHANNELS: &[(&str, ExpectedOutput)] = &common_channels!();

/// Catalog of channels `PolygonCatmullRomGeom` recognises: the common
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

spline_polygon_geom!(
    PolygonBSplineGeom,
    SplineFamily::BSpline,
    "polygon-bspline",
    BSPLINE_CHANNELS,
    "Closed polygons whose rings are smoothed into periodic B-splines. \
     Multi-row-per-mark; supports holes via the `\"ring\"` channel. See \
     the module docs for the full channel surface."
);

spline_polygon_geom!(
    PolygonS9Geom,
    SplineFamily::S9,
    "polygon-s9",
    S9_CHANNELS,
    "Closed polygons whose rings are smoothed into closed S9 splines — \
     interpolating, G2 at every vertex. Multi-row-per-mark; supports \
     holes via the `\"ring\"` channel. See the module docs for the full \
     channel surface."
);

spline_polygon_geom!(
    PolygonCatmullRomGeom,
    SplineFamily::CatmullRom,
    "polygon-catmull-rom",
    CATMULL_ROM_CHANNELS,
    "Closed polygons whose rings are smoothed into closed Catmull-Rom \
     splines — interpolating, C1 at every vertex, with a per-mark \
     `\"alpha\"` knot spacing. Multi-row-per-mark; supports holes via \
     the `\"ring\"` channel. See the module docs for the full channel \
     surface."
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

    fn blob_xs() -> Vec<f64> {
        vec![0.5, 0.8, 0.5, 0.2]
    }

    fn blob_ys() -> Vec<f64> {
        vec![0.8, 0.5, 0.2, 0.5]
    }

    // ── Builder validation ──

    #[test]
    #[should_panic(expected = "missing required channel")]
    fn builder_missing_x_panics() {
        PolygonS9Geom::builder()
            .set("y", vec![1.0_f64, 2.0, 3.0])
            .build();
    }

    #[test]
    #[should_panic(expected = "must be data, not constant")]
    fn builder_x_constant_panics() {
        PolygonCatmullRomGeom::builder()
            .set("x", 5.0)
            .set("y", vec![1.0_f64])
            .build();
    }

    #[test]
    fn kind_tags() {
        let xs = || Raw(blob_xs());
        let ys = || Raw(blob_ys());
        assert_eq!(
            PolygonBSplineGeom::builder()
                .set("x", xs())
                .set("y", ys())
                .build()
                .kind(),
            Some("polygon-bspline")
        );
        assert_eq!(
            PolygonS9Geom::builder()
                .set("x", xs())
                .set("y", ys())
                .build()
                .kind(),
            Some("polygon-s9")
        );
        assert_eq!(
            PolygonCatmullRomGeom::builder()
                .set("x", xs())
                .set("y", ys())
                .build()
                .kind(),
            Some("polygon-catmull-rom")
        );
    }

    // ── Draw output ──

    #[test]
    fn draws_filled_and_stroked_closed_ring() {
        for scene in [
            draw_and_record(
                PolygonBSplineGeom::builder()
                    .set("x", Raw(blob_xs()))
                    .set("y", Raw(blob_ys()))
                    .set("fill", red())
                    .set("stroke", blue())
                    .build(),
            ),
            draw_and_record(
                PolygonS9Geom::builder()
                    .set("x", Raw(blob_xs()))
                    .set("y", Raw(blob_ys()))
                    .set("fill", red())
                    .set("stroke", blue())
                    .build(),
            ),
            draw_and_record(
                PolygonCatmullRomGeom::builder()
                    .set("x", Raw(blob_xs()))
                    .set("y", Raw(blob_ys()))
                    .set("fill", red())
                    .set("stroke", blue())
                    .build(),
            ),
        ] {
            assert_eq!(count(&scene, |op| matches!(op, Op::Fill { .. })), 1);
            assert_eq!(count(&scene, |op| matches!(op, Op::Stroke { .. })), 1);
        }
    }

    #[test]
    fn interpolating_families_pass_through_every_vertex() {
        // S9 and Catmull-Rom interpolate: every control point is on
        // the fill contour and the stroke path, in pixel space.
        let xs = blob_xs();
        let ys = blob_ys();
        let scene = draw_and_record(
            PolygonCatmullRomGeom::builder()
                .set("x", Raw(xs.clone()))
                .set("y", Raw(ys.clone()))
                .set("fill", red())
                .build(),
        );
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
                        crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => Some(*p),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        for (x, y) in xs.iter().zip(ys.iter()) {
            let expected = Point::new(x * 200.0, 200.0 - y * 200.0);
            assert!(
                pts.iter()
                    .any(|p| (p.x - expected.x).abs() < 1e-6 && (p.y - expected.y).abs() < 1e-6),
                "control point ({x}, {y}) not on the ring"
            );
        }
    }

    #[test]
    fn holes_combine_under_evenodd() {
        // Two rings in one mark: one fill op carrying both sub-paths.
        let mut xs = blob_xs();
        let mut ys = blob_ys();
        // Inner hole: a smaller diamond inside the outer one.
        xs.extend([0.5, 0.6, 0.5, 0.4]);
        ys.extend([0.6, 0.5, 0.4, 0.5]);
        let scene = draw_and_record(
            PolygonS9Geom::builder()
                .keys(vec!["A"; 8])
                .set("x", Raw(xs))
                .set("y", Raw(ys))
                .set(
                    "ring",
                    Raw(vec![0.0_f64; 4]
                        .into_iter()
                        .chain(vec![1.0; 4])
                        .collect::<Vec<_>>()),
                )
                .set("fill", red())
                .build(),
        );
        let fills: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { path, .. } => Some(path),
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), 1);
        let subpaths = fills[0]
            .elements()
            .iter()
            .filter(|el| matches!(el, crate::path::PathEl::MoveTo(_)))
            .count();
        assert_eq!(subpaths, 2, "outer ring + one hole");
    }

    #[test]
    fn ring_with_fewer_than_three_vertices_drops() {
        let scene = draw_and_record(
            PolygonS9Geom::builder()
                .set("x", Raw(vec![0.5_f64, 0.9]))
                .set("y", Raw(vec![0.5_f64, 0.5]))
                .set("fill", red())
                .build(),
        );
        assert!(scene.ops.is_empty(), "expected no ops, got {:?}", scene.ops);
    }

    #[test]
    fn varying_linewidth_upgrades_outline_to_mesh() {
        for scene in [
            draw_and_record(
                PolygonBSplineGeom::builder()
                    .keys(vec!["A"; 4])
                    .set("x", Raw(blob_xs()))
                    .set("y", Raw(blob_ys()))
                    .set("fill", red())
                    .set("stroke", blue())
                    .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
                    .build(),
            ),
            draw_and_record(
                PolygonCatmullRomGeom::builder()
                    .keys(vec!["A"; 4])
                    .set("x", Raw(blob_xs()))
                    .set("y", Raw(blob_ys()))
                    .set("fill", red())
                    .set("stroke", blue())
                    .set("linewidth", vec![2.0_f64, 6.0, 2.0, 6.0])
                    .build(),
            ),
        ] {
            assert_eq!(
                count(&scene, |op| matches!(op, Op::Fill { .. })),
                1,
                "fill stays a plain fill"
            );
            assert_eq!(count(&scene, |op| matches!(op, Op::Stroke { .. })), 0);
            assert_eq!(count(&scene, |op| matches!(op, Op::DrawMesh { .. })), 1);
        }
    }

    #[test]
    fn expand_keeps_the_mark_renderable() {
        let scene = draw_and_record(
            PolygonCatmullRomGeom::builder()
                .set("x", Raw(blob_xs()))
                .set("y", Raw(blob_ys()))
                .set("fill", red())
                .set("expand", 4.0_f64)
                .build(),
        );
        assert_eq!(count(&scene, |op| matches!(op, Op::Fill { .. })), 1);
    }

    #[test]
    fn degree_is_a_channel_on_the_bspline_family() {
        let g = PolygonBSplineGeom::builder()
            .set("x", Raw(blob_xs()))
            .set("y", Raw(blob_ys()))
            .set("degree", 2.0_f64)
            .set("fill", red())
            .build();
        assert_eq!(g.mark_count(), 1);
    }

    #[test]
    fn ternary_ring_stays_inside_the_triangle_and_interpolates() {
        // Under Ternary the ring's control triples are normalised to
        // barycentric weights before the closed spline is built: the
        // interpolating families pass through the projected normalized
        // vertices, and no flattened vertex leaves the simplex.
        use crate::plot::projection::Projection;
        let proj = Projection::ternary();
        let panel = Rect::new(0.0, 0.0, 300.0, 260.0);
        let xs = vec![40.0_f64, 60.0, 40.0, 20.0];
        let ys = vec![45.0, 25.0, 10.0, 25.0];
        let zs = vec![15.0, 15.0, 50.0, 55.0];
        for family in [SplineFamily::CatmullRom, SplineFamily::S9] {
            let mut g = PolygonCatmullRomGeom::builder();
            let mut b: Box<dyn Geom> = match family {
                SplineFamily::S9 => Box::new(
                    PolygonS9Geom::builder()
                        .set("x", Raw(xs.clone()))
                        .set("y", Raw(ys.clone()))
                        .set("z", Raw(zs.clone()))
                        .set("fill", red())
                        .build(),
                ),
                _ => {
                    g.set("x", Raw(xs.clone()))
                        .set("y", Raw(ys.clone()))
                        .set("z", Raw(zs.clone()))
                        .set("fill", red());
                    Box::new(g.build())
                }
            };
            b.rebuild_diff_against_previous();
            let shapes = shapes();
            let scales = DirectScaleResolver::new();
            let mut scene = RecordingScene::default();
            let ctx = GeomContext::with_projection(panel, 96.0, &shapes, &scales, &proj);
            b.draw(&mut scene, &ctx);
            let path = scene
                .ops
                .iter()
                .find_map(|op| match op {
                    Op::Fill { path, .. } => Some(path.clone()),
                    _ => None,
                })
                .expect("a filled ring");
            let pts: Vec<Point> = path
                .elements()
                .iter()
                .filter_map(|el| match el {
                    crate::path::PathEl::MoveTo(p) | crate::path::PathEl::LineTo(p) => Some(*p),
                    _ => None,
                })
                .collect();
            assert!(!pts.is_empty(), "{family:?}: expected ring vertices");
            let tern = proj.as_ternary().unwrap();
            let [va, vb, vc] = tern.vertices(panel);
            let d = (vb.y - vc.y) * (va.x - vc.x) + (vc.x - vb.x) * (va.y - vc.y);
            for p in &pts {
                let a = ((vb.y - vc.y) * (p.x - vc.x) + (vc.x - vb.x) * (p.y - vc.y)) / d;
                let bb = ((vc.y - va.y) * (p.x - vc.x) + (va.x - vc.x) * (p.y - vc.y)) / d;
                for (k, w) in [a, bb, 1.0 - a - bb].iter().enumerate() {
                    assert!(
                        *w >= -1e-9,
                        "{family:?}: vertex {p:?} escaped the simplex: weight {k} = {w}"
                    );
                }
            }
            for ((&x, &y), &z) in xs.iter().zip(&ys).zip(&zs) {
                let (ex, ey) = proj.project_to_panel_px(panel, &[x, y, z]);
                assert!(
                    pts.iter()
                        .any(|p| (p.x - ex).abs() < 1e-6 && (p.y - ey).abs() < 1e-6),
                    "{family:?}: control point ({x}, {y}, {z}) not on the ring"
                );
            }
        }
    }
}
