//! Shared spline-family machinery for the spline geoms.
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
    de_boor, de_boor_periodic, dedup_knots, flatten_curve, project_ctrl_pts, project_domain_sample,
    InterpolationSpace,
};
use super::catmull_rom_eval::{SolvedCatmullRom, DEFAULT_ALPHA};
use super::resolve::{resolve_number_channel_or, ChannelBind};
use super::s9_eval::SolvedS9;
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

/// The theme entry the curve geoms read their style defaults from:
/// the stroke-only archetype, shared with `LineGeom` and `SegmentGeom`.
pub(crate) fn curve_theme(theme: &Theme) -> &LineDefaults {
    &theme.plot.geom.line
}

/// The theme entry the ribbon and smoothed-polygon geoms read their
/// style defaults from: the filled-shape archetype, shared with
/// `PolygonGeom` and `RibbonGeom`.
pub(crate) fn shape_theme(theme: &Theme) -> &ShapeDefaults {
    &theme.plot.geom.polygon
}

/// The per-mark setting of the family's parameter, resolved from the
/// mark's first row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FamilyParam {
    /// B-spline curve order, a finite number ≥ 1 (not yet clamped to
    /// the control polygon's length).
    Degree(f64),
    /// Catmull-Rom knot spacing, a finite number.
    Alpha(f64),
    /// S9 takes no parameter.
    None,
}

/// Resolve the per-mark family parameter. `BSpline` reads `degree`
/// (default 3; a non-finite or sub-1 value falls back to the
/// default), `CatmullRom` reads `alpha` (default 0.5; a non-finite
/// value falls back to the default), `S9` has no parameter and
/// ignores both binds.
pub(crate) fn resolve_family_param(
    family: SplineFamily,
    degree: ChannelBind<'_>,
    alpha: ChannelBind<'_>,
    i0: usize,
) -> FamilyParam {
    match family {
        SplineFamily::BSpline => {
            let raw = resolve_number_channel_or(degree.ch, degree.scale, i0, DEFAULT_DEGREE as f64);
            if raw.is_finite() && raw >= 1.0 {
                FamilyParam::Degree(raw.round())
            } else {
                FamilyParam::Degree(DEFAULT_DEGREE as f64)
            }
        }
        SplineFamily::CatmullRom => {
            let raw = resolve_number_channel_or(alpha.ch, alpha.scale, i0, DEFAULT_ALPHA);
            FamilyParam::Alpha(if raw.is_finite() { raw } else { DEFAULT_ALPHA })
        }
        SplineFamily::S9 => FamilyParam::None,
    }
}

/// Everything a spline solve depends on: the cache key under which a
/// draw core memoizes a mark's solved curve across frames. The panel
/// rect is part of the key only in `"panel"` mode — a `"domain"`-mode
/// solve runs in channel-fraction space and is panel-independent, so
/// a resize does not re-solve.
#[derive(Debug, PartialEq)]
pub(crate) struct SolveKey {
    /// Control polygon in channel-fraction space (post seam-unwrap).
    pub ctrl: Vec<Point>,
    /// The per-mark family setting.
    pub param: FamilyParam,
    /// The interpolation mode.
    pub mode: InterpolationSpace,
    /// The panel rect for `"panel"` mode; `None` for `"domain"`.
    pub panel: Option<Rect>,
}

/// One draw core's memoized solve result, keyed by [`SolveKey`].
pub(crate) type SolveSlot = Option<(SolveKey, Option<SolvedCurve>)>;

#[cfg(test)]
thread_local! {
    /// Times [`SolvedCurve::solve_impl`] ran the actual solve, for
    /// the draw cores' cache tests. Thread-local: the test harness
    /// runs tests on separate threads, and each test must count only
    /// its own solves.
    pub(crate) static SOLVE_COUNTER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A solved spline in the family's evaluation frame, ready for
/// repeated evaluation at row positions. `solve` builds the open
/// curve (row positions `u ∈ [0, n − 1]`), `solve_closed` the closed
/// ring (`u ∈ [0, n]`, `u = n` revisiting `u = 0`). Both return
/// `None` when the family cannot fit the control polygon: too few
/// distinct points, or an S9 solver failure. A B-spline degree the
/// polygon is too short for is clamped to `n − 1` rather than
/// rejected.
pub(crate) enum SolvedCurve {
    /// B-spline: the control polygon in the mode's frame plus the
    /// effective degree. Evaluation is de Boor with the `u → t`
    /// remap; there is nothing to precompute.
    BSpline {
        /// Control polygon in the mode's frame (pixel space for
        /// `Panel`, channel-fraction space for `Domain`).
        ctrl_frame: Vec<Point>,
        /// Effective degree, already validated `>= 1` and `< n`.
        degree: usize,
        /// Whether the control polygon wraps cyclically.
        closed: bool,
        /// The frame the control polygon lives in.
        mode: InterpolationSpace,
    },
    /// S9: the solver's cubic chain per segment.
    S9(SolvedS9),
    /// Catmull-Rom: the knot polygon plus knot spacing.
    CatmullRom(SolvedCatmullRom),
}

impl SolvedCurve {
    /// Solve the family's **open** spline through the control points
    /// in the mode's frame. `param` is the per-mark family setting
    /// from [`resolve_family_param`]. `ctrl_z` carries each control
    /// point's third fraction slot (post
    /// [`Projection::normalize_domain`](crate::plot::projection::Projection::normalize_domain),
    /// `0.0` when no `"z"` channel is bound); only `"panel"` mode
    /// reads it, projecting all three slots. Returns `None` for an S9
    /// solver failure and when fewer than two distinct control points
    /// remain.
    pub(crate) fn solve(
        family: SplineFamily,
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        param: FamilyParam,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        Self::solve_impl(family, ctrl_frac, ctrl_z, param, panel, ctx, mode, false)
    }

    /// Solve the family's **closed** spline: the control polygon
    /// wraps cyclically, so the curve is smooth across the seam and
    /// there is no first or last control point. Returns `None` for an
    /// S9 solver failure and when fewer than three distinct control
    /// points remain.
    pub(crate) fn solve_closed(
        family: SplineFamily,
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        param: FamilyParam,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        Self::solve_impl(family, ctrl_frac, ctrl_z, param, panel, ctx, mode, true)
    }

    /// Shared solve: `closed` selects the open curve or the closed
    /// ring.
    #[allow(clippy::too_many_arguments)]
    fn solve_impl(
        family: SplineFamily,
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        param: FamilyParam,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
        closed: bool,
    ) -> Option<Self> {
        #[cfg(test)]
        SOLVE_COUNTER.with(|c| c.set(c.get() + 1));
        debug_assert_eq!(ctrl_frac.len(), ctrl_z.len());
        match family {
            SplineFamily::BSpline => {
                // A ring closed by repeating its first vertex (the
                // GeoJSON convention) would weight that vertex twice.
                // The dedup runs on the (point, z) pairs so the third
                // slot stays row-aligned with its point.
                let mut ctrl: Vec<(Point, f64)> = ctrl_frac
                    .iter()
                    .copied()
                    .zip(ctrl_z.iter().copied())
                    .collect();
                dedup_knots(&mut ctrl, closed);
                let n = ctrl.len();
                let minimum = if closed { 3 } else { 2 };
                if n < minimum {
                    return None;
                }
                // A degree the control polygon is too short for
                // clamps down; degree 1 is a polyline through the
                // points.
                let raw = match param {
                    FamilyParam::Degree(d) => d,
                    _ => DEFAULT_DEGREE as f64,
                };
                let degree = (raw.round() as usize).clamp(1, n - 1);
                let ctrl_pts: Vec<Point> = ctrl.iter().map(|(p, _)| *p).collect();
                let ctrl_frame = match mode {
                    InterpolationSpace::Panel => {
                        let ctrl_zv: Vec<f64> = ctrl.iter().map(|(_, z)| *z).collect();
                        project_ctrl_pts(&ctrl_pts, &ctrl_zv, panel, ctx)
                    }
                    InterpolationSpace::Domain => ctrl_pts,
                };
                Some(Self::BSpline {
                    ctrl_frame,
                    degree,
                    closed,
                    mode,
                })
            }
            SplineFamily::S9 if closed => {
                SolvedS9::solve_closed(ctrl_frac, ctrl_z, panel, ctx, mode).map(Self::S9)
            }
            SplineFamily::S9 => SolvedS9::solve(ctrl_frac, ctrl_z, panel, ctx, mode).map(Self::S9),
            SplineFamily::CatmullRom => {
                let alpha = match param {
                    FamilyParam::Alpha(a) => a,
                    _ => DEFAULT_ALPHA,
                };
                let solved = if closed {
                    SolvedCatmullRom::solve_closed(ctrl_frac, ctrl_z, panel, ctx, mode, alpha)
                } else {
                    SolvedCatmullRom::solve(ctrl_frac, ctrl_z, panel, ctx, mode, alpha)
                };
                solved.map(Self::CatmullRom)
            }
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

    /// Evaluate the spline at a row position, in pixel space: `u ∈
    /// [0, n − 1]` for an open curve, `u ∈ [0, n]` for a closed ring.
    pub(crate) fn eval_px(&self, u: f64, panel: Rect, ctx: &GeomContext<'_>) -> Point {
        match self {
            SolvedCurve::BSpline {
                ctrl_frame,
                degree,
                closed,
                mode,
            } => {
                let p = if *closed {
                    de_boor_periodic(ctrl_frame, *degree, u)
                } else {
                    let n = ctrl_frame.len();
                    let n_minus_1 = (n - 1) as f64;
                    let t_end = (n - degree) as f64;
                    let t = if n_minus_1 > 0.0 {
                        u.clamp(0.0, n_minus_1) * t_end / n_minus_1
                    } else {
                        0.0
                    };
                    de_boor(ctrl_frame, *degree, t)
                };
                match mode {
                    InterpolationSpace::Panel => p,
                    InterpolationSpace::Domain => project_domain_sample(p.x, p.y, panel, ctx),
                }
            }
            SolvedCurve::S9(s) => s.eval_px(u, panel, ctx),
            SolvedCurve::CatmullRom(s) => s.eval_px(u, panel, ctx),
        }
    }

    /// Flatten the spline adaptively in pixel space over its full row
    /// range.
    pub(crate) fn flatten(&self, panel: Rect, ctx: &GeomContext<'_>) -> Vec<(f64, Point)> {
        let sample = |u: f64| -> Point { self.eval_px(u, panel, ctx) };
        flatten_curve(&sample, self.flatten_end())
    }

    /// End of the row-position range: `n − 1` for an open curve,
    /// `n` for a closed ring.
    fn flatten_end(&self) -> f64 {
        let n = self.n_ctrl();
        if self.is_closed() {
            n as f64
        } else {
            (n - 1) as f64
        }
    }

    /// Whether the spline is a closed ring.
    fn is_closed(&self) -> bool {
        match self {
            SolvedCurve::BSpline { closed, .. } => *closed,
            SolvedCurve::S9(s) => s.is_closed(),
            SolvedCurve::CatmullRom(s) => s.is_closed(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::geom::bspline_eval::CHORD_ERROR_PX;
    use crate::plot::geom::DirectScaleResolver;

    fn ctx_for() -> (crate::shape::ShapeRegistry, DirectScaleResolver<'static>) {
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
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedCurve::solve(
            SplineFamily::BSpline,
            &ctrl_frac,
            &[0.0; 6],
            FamilyParam::Degree(3.0),
            panel,
            &ctx,
            InterpolationSpace::Domain,
        )
        .expect("6 points fit a cubic");
        let samples = solved.flatten(panel, &ctx);
        assert!(
            samples.len() >= 16,
            "expected adaptive flatten to produce >= 16 samples for a wiggly cubic, got {}",
            samples.len()
        );

        let sample = |u: f64| solved.eval_px(u, panel, &ctx);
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
    fn bspline_solve_clamps_a_tall_degree() {
        // A degree the control polygon is too short for clamps to
        // `n − 1`; two points still fit a line.
        let ctrl_frac = [Point::new(0.1, 0.5), Point::new(0.9, 0.5)];
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedCurve::solve(
            SplineFamily::BSpline,
            &ctrl_frac,
            &[0.0; 2],
            FamilyParam::Degree(3.0),
            panel,
            &ctx,
            InterpolationSpace::Panel,
        )
        .expect("degree clamps, not rejects");
        match solved {
            SolvedCurve::BSpline { degree, .. } => assert_eq!(degree, 1),
            _ => panic!("expected a B-spline"),
        }
    }
}
