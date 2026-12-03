//! Shared spline-family machinery for the nine spline geoms.
//!
//! The crate ships three spline families — B-spline (approximating),
//! S9 (interpolating, G2), and Catmull-Rom (interpolating, C1) — each
//! in three geom shapes: curve ([`super::spline_curve`]), ribbon
//! ([`super::ribbon_spline`]), and smoothed polygon
//! ([`super::polygon_spline`]). The geom shapes share one draw core
//! per shape; this module is the family axis: the per-family
//! parameter (`degree` / `alpha` / none), the theme entries, and
//! [`SolvedCurve`], a family-tagged solved spline the draw cores
//! flatten and re-evaluate without naming the family again.
//!
//! All solved curves share one evaluation contract: the parameter is
//! the **row position** `u ∈ [0, n − 1]`, so downstream lerp lookups
//! (offsets, per-vertex ribbon attributes, merged-`u` grids) are
//! family-independent. The B-spline's `t → u` remap lives inside its
//! `eval_px`, as does the Y-mirror the interpolating families solve
//! in.

use crate::geometry::{Point, Rect};
use crate::plot::theme::geom::{LineDefaults, ShapeDefaults};
use crate::plot::theme::Theme;

use super::bspline_eval::{
    build_bspline_closed_flatten, de_boor, flatten_curve, project_ctrl_pts, InterpolationSpace,
};
use super::catmull_rom_eval::{build_catmull_rom_closed_flatten, SolvedCatmullRom, DEFAULT_ALPHA};
use super::resolve::{resolve_number_channel_or, ChannelBind};
use super::s9_eval::{build_s9_closed_flatten, SolvedS9};
use super::GeomContext;

/// Default B-spline degree when no `"degree"` channel is bound, and
/// the fallback when the bound value is not a finite number ≥ 1. A
/// semantic default — the curve's order — so it stays a per-geom
/// constant rather than a theme field.
pub(crate) const DEFAULT_DEGREE: usize = 3;

/// Which spline family smooths a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplineFamily {
    BSpline,
    S9,
    CatmullRom,
}

impl SplineFamily {
    /// The per-geom theme entry carrying this family's style defaults
    /// for the curve geoms.
    pub(crate) fn curve_theme<'a>(&self, theme: &'a Theme) -> &'a LineDefaults {
        let g = &theme.plot.geom;
        match self {
            SplineFamily::BSpline => &g.bspline,
            SplineFamily::S9 => &g.s9,
            SplineFamily::CatmullRom => &g.catmull_rom,
        }
    }

    /// The per-geom theme entry carrying this family's style defaults
    /// for the ribbon geoms.
    pub(crate) fn ribbon_theme<'a>(&self, theme: &'a Theme) -> &'a ShapeDefaults {
        let g = &theme.plot.geom;
        match self {
            SplineFamily::BSpline => &g.ribbon_bspline,
            SplineFamily::S9 => &g.ribbon_s9,
            SplineFamily::CatmullRom => &g.ribbon_catmull_rom,
        }
    }

    /// The per-geom theme entry carrying this family's style defaults
    /// for the smoothed-polygon geoms.
    pub(crate) fn polygon_theme<'a>(&self, theme: &'a Theme) -> &'a ShapeDefaults {
        let g = &theme.plot.geom;
        match self {
            SplineFamily::BSpline => &g.polygon_bspline,
            SplineFamily::S9 => &g.polygon_s9,
            SplineFamily::CatmullRom => &g.polygon_catmull_rom,
        }
    }
}

/// Resolve the per-mark family parameter. `BSpline` reads `degree`
/// (default 3; a non-finite or sub-1 value falls back to the
/// default), `CatmullRom` reads `alpha` (default 0.5), `S9` has no
/// parameter and ignores both binds.
pub(crate) fn resolve_family_param(
    family: SplineFamily,
    degree: ChannelBind<'_>,
    alpha: ChannelBind<'_>,
    i0: usize,
) -> f64 {
    match family {
        SplineFamily::BSpline => {
            let raw = resolve_number_channel_or(degree.ch, degree.scale, i0, DEFAULT_DEGREE as f64);
            if raw.is_finite() && raw >= 1.0 {
                raw.round()
            } else {
                DEFAULT_DEGREE as f64
            }
        }
        SplineFamily::CatmullRom => {
            resolve_number_channel_or(alpha.ch, alpha.scale, i0, DEFAULT_ALPHA)
        }
        SplineFamily::S9 => 0.0,
    }
}

/// A solved open spline in the family's evaluation frame, ready for
/// repeated evaluation at row positions. `solve` returns `None` when
/// the family cannot fit the control polygon: a B-spline whose
/// control polygon is shorter than `degree + 1` (the degenerate case
/// the geoms degrade to a polyline), or an S9 solver failure.
pub(crate) enum SolvedCurve {
    /// B-spline: the control polygon in the mode's frame plus the
    /// effective degree. Evaluation is de Boor with the `u → t`
    /// remap; there is nothing to precompute.
    BSpline {
        /// Control polygon in the mode's frame (pixel space for
        /// `Panel`, channel-fraction space for `Domain`).
        ctrl_frame: Vec<Point>,
        /// Effective degree, already validated `>= 1`.
        degree: usize,
    },
    /// S9: the solver's cubic chain per segment.
    S9(SolvedS9),
    /// Catmull-Rom: the knot polygon plus knot spacing.
    CatmullRom(SolvedCatmullRom),
}

impl SolvedCurve {
    /// Solve the family's spline through the control points in the
    /// mode's frame. `param` is the per-mark family setting from
    /// [`resolve_family_param`]. Returns `None` for the B-spline
    /// degenerate case and S9 solver failure.
    pub(crate) fn solve(
        family: SplineFamily,
        ctrl_frac: &[Point],
        param: f64,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        match family {
            SplineFamily::BSpline => {
                let degree = (param.round() as usize).max(1);
                if ctrl_frac.len() < degree + 1 {
                    return None;
                }
                let ctrl_frame = match mode {
                    InterpolationSpace::Panel => project_ctrl_pts(ctrl_frac, panel, ctx),
                    InterpolationSpace::Domain => ctrl_frac.to_vec(),
                };
                Some(Self::BSpline { ctrl_frame, degree })
            }
            SplineFamily::S9 => SolvedS9::solve(ctrl_frac, panel, ctx, mode).map(Self::S9),
            SplineFamily::CatmullRom => Some(Self::CatmullRom(SolvedCatmullRom::solve(
                ctrl_frac, panel, ctx, mode, param,
            ))),
        }
    }

    /// Number of control points the spline was solved through.
    pub(crate) fn n_ctrl(&self) -> usize {
        match self {
            SolvedCurve::BSpline { ctrl_frame, .. } => ctrl_frame.len(),
            SolvedCurve::S9(s) => s.n_knots(),
            SolvedCurve::CatmullRom(s) => s.n_knots(),
        }
    }

    /// Evaluate the spline at the row position `u ∈ [0, n − 1]`, in
    /// pixel space.
    pub(crate) fn eval_px(
        &self,
        u: f64,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Point {
        match self {
            SolvedCurve::BSpline { ctrl_frame, degree } => {
                let n = ctrl_frame.len();
                let n_minus_1 = (n - 1) as f64;
                let t_end = (n - degree) as f64;
                let t = if n_minus_1 > 0.0 {
                    u.clamp(0.0, n_minus_1) * t_end / n_minus_1
                } else {
                    0.0
                };
                match mode {
                    InterpolationSpace::Panel => de_boor(ctrl_frame, *degree, t),
                    InterpolationSpace::Domain => {
                        let p = de_boor(ctrl_frame, *degree, t);
                        let (px, py) = ctx.projection.project_to_panel_px(panel, &[p.x, p.y]);
                        Point::new(px, py)
                    }
                }
            }
            SolvedCurve::S9(s) => s.eval_px(u, panel, ctx, mode),
            SolvedCurve::CatmullRom(s) => s.eval_px(u, panel, ctx, mode),
        }
    }

    /// Flatten the spline adaptively in pixel space over its full row
    /// range `u ∈ [0, n − 1]`.
    pub(crate) fn flatten(
        &self,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Vec<(f64, Point)> {
        let sample = |u: f64| -> Point { self.eval_px(u, panel, ctx, mode) };
        flatten_curve(&sample, (self.n_ctrl() - 1) as f64)
    }
}

/// Flatten one **closed** ring's control polygon through the family's
/// spline. `param` is the per-mark family setting. Row positions run
/// one lap, `u ∈ [0, n]`; the final sample revisits the first.
pub(crate) fn flatten_closed_ring(
    family: SplineFamily,
    ctrl_frac: &[Point],
    param: f64,
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
) -> Vec<(f64, Point)> {
    match family {
        SplineFamily::BSpline => {
            let degree = (param.round() as usize).max(1);
            build_bspline_closed_flatten(ctrl_frac, degree, panel, ctx, mode)
        }
        SplineFamily::S9 => build_s9_closed_flatten(ctrl_frac, panel, ctx, mode),
        SplineFamily::CatmullRom => {
            build_catmull_rom_closed_flatten(ctrl_frac, panel, ctx, mode, param)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::geom::bspline_eval::CHORD_ERROR_PX;
    use crate::plot::geom::DirectScaleResolver;

    fn ctx_for(panel: Rect) -> (crate::shape::ShapeRegistry, DirectScaleResolver<'static>) {
        let _ = panel;
        (
            crate::shape::ShapeRegistry::with_builtins(),
            DirectScaleResolver::new(),
        )
    }

    #[test]
    fn bspline_flatten_chord_error_stays_within_tolerance() {
        // A 6-control-point cubic that bends through high-curvature
        // regions in pixel space. After adaptive flatten every
        // interior point of the true curve between produced samples
        // must sit near the polyline approximation.
        let ctrl_frac = [
            Point::new(0.05, 0.10),
            Point::new(0.20, 0.95),
            Point::new(0.40, 0.05),
            Point::new(0.60, 0.95),
            Point::new(0.80, 0.05),
            Point::new(0.95, 0.90),
        ];
        let panel = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let (shapes, resolver) = ctx_for(panel);
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedCurve::solve(
            SplineFamily::BSpline,
            &ctrl_frac,
            3.0,
            panel,
            &ctx,
            InterpolationSpace::Domain,
        )
        .expect("6 points fit a cubic");
        let samples = solved.flatten(panel, &ctx, InterpolationSpace::Domain);
        assert!(
            samples.len() >= 16,
            "expected adaptive flatten to produce >= 16 samples for a wiggly cubic, got {}",
            samples.len()
        );

        let sample = |u: f64| solved.eval_px(u, panel, &ctx, InterpolationSpace::Domain);
        let mut max_err: f64 = 0.0;
        for window in samples.windows(2) {
            let (u0, p0) = window[0];
            let (u1, p1) = window[1];
            let chord = p1 - p0;
            let chord_len = chord.hypot();
            if chord_len < 1e-9 {
                continue;
            }
            for k in 1..5 {
                let u = u0 + (k as f64 / 5.0) * (u1 - u0);
                let p = sample(u);
                let off = p - p0;
                let cross = off.x * chord.y - off.y * chord.x;
                let err = cross.abs() / chord_len;
                if err > max_err {
                    max_err = err;
                }
            }
        }
        assert!(
            max_err < CHORD_ERROR_PX * 2.0,
            "max chord error {max_err} exceeds 2× tolerance ({})",
            CHORD_ERROR_PX * 2.0
        );
    }

    #[test]
    fn bspline_solve_rejects_a_short_control_polygon() {
        // Fewer than `degree + 1` control points is the degenerate
        // case the geoms degrade to a polyline.
        let ctrl_frac = [Point::new(0.1, 0.5), Point::new(0.9, 0.5)];
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (shapes, resolver) = ctx_for(panel);
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        assert!(SolvedCurve::solve(
            SplineFamily::BSpline,
            &ctrl_frac,
            3.0,
            panel,
            &ctx,
            InterpolationSpace::Panel,
        )
        .is_none());
        // Degree 1 fits any two points.
        assert!(SolvedCurve::solve(
            SplineFamily::BSpline,
            &ctrl_frac,
            1.0,
            panel,
            &ctx,
            InterpolationSpace::Panel,
        )
        .is_some());
    }
}
