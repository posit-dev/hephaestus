//! Reusable S9-spline evaluation for spline-based geoms.
//!
//! The S9 solver ([`super::s9`]) emits cubic Beziers through every
//! control point; this module samples that cubic chain adaptively in
//! pixel space and presents the same `Vec<(row_position, point)>`
//! surface as [`super::bspline_eval`], so downstream geom code
//! (offsets, ribbon-mode lerp, outline emission) is shared verbatim.
//!
//! The solver works in a Y-down frame. Pixel space already is one;
//! channel-fraction space is mirrored (`y → −y`) before the solve and
//! mirrored back at sampling, so under a Cartesian projection the
//! `"domain"` and `"panel"` interpolation modes are exact similarity
//! transforms of each other and produce identical curves, the same
//! guarantee `bspline_eval` makes.

use crate::geometry::{Point, Rect};

use super::bspline_eval::{
    build_polyline_fallback, project_ctrl_pts, refine_segment, InterpolationSpace,
    INITIAL_SUBS_PER_SPAN, MAX_SAMPLES_PER_MARK,
};
use super::s9::{solve_closed, solve_open, Cubic, EndControls};
use super::GeomContext;

/// Evaluate one segment's cubic chain at local parameter `t ∈ [0, 1]`
/// (uniform over the pieces). `start` is the segment's start point in
/// the chain's coordinate frame.
fn eval_chain(pieces: &[Cubic], start: (f64, f64), t: f64) -> (f64, f64) {
    let n = pieces.len();
    let k = (t.clamp(0.0, 1.0)) * n as f64;
    let index = (k as usize).min(n - 1);
    let local = k - index as f64;
    let p0 = if index == 0 {
        start
    } else {
        pieces[index - 1].p3
    };
    let piece = pieces[index];
    let s = 1.0 - local;
    let (b0, b1, b2, b3) = (
        s * s * s,
        3.0 * s * s * local,
        3.0 * s * local * local,
        local * local * local,
    );

    (
        b0 * p0.0 + b1 * piece.p1.0 + b2 * piece.p2.0 + b3 * piece.p3.0,
        b0 * p0.1 + b1 * piece.p1.1 + b2 * piece.p2.1 + b3 * piece.p3.1,
    )
}

/// A solved S9 spline: the knot polygon and the per-segment cubic
/// chains in the solve's frame, ready for repeated evaluation.
///
/// The global parameter `g ∈ [0, n − 1]` doubles as a row position:
/// segment `i` runs between control points `i` and `i + 1`.
pub(crate) struct SolvedS9 {
    /// Knot polygon in the solve's frame (pixel space for `Panel`,
    /// Y-mirrored channel-fraction space for `Domain`).
    knots: Vec<(f64, f64)>,
    /// Cubic chain of each segment, in the same frame.
    segments: Vec<Vec<Cubic>>,
}

impl SolvedS9 {
    /// Solve the S9 spline through the control points in the mode's
    /// frame. Returns `None` when the solver reports no curve.
    pub(crate) fn solve(
        ctrl_frac: &[Point],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 2);

        let knots: Vec<(f64, f64)> = match mode {
            InterpolationSpace::Panel => project_ctrl_pts(ctrl_frac, panel, ctx)
                .iter()
                .map(|p| (p.x, p.y))
                .collect(),
            InterpolationSpace::Domain => ctrl_frac.iter().map(|p| (p.x, -p.y)).collect(),
        };
        let segments = solve_open(&knots, EndControls::default())?;

        Some(Self { knots, segments })
    }

    /// Solve the **closed** S9 spline: the knot polygon wraps
    /// cyclically, the solver runs its cyclic variant, and the curve
    /// is G2 across the seam — there is no first or last control
    /// point. The global parameter runs one lap, `g ∈ [0, n]`, with
    /// `g = n` revisiting `g = 0`. Returns `None` when the solver
    /// reports no curve.
    pub(crate) fn solve_closed(
        ctrl_frac: &[Point],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 3);

        let knots: Vec<(f64, f64)> = match mode {
            InterpolationSpace::Panel => project_ctrl_pts(ctrl_frac, panel, ctx)
                .iter()
                .map(|p| (p.x, p.y))
                .collect(),
            InterpolationSpace::Domain => ctrl_frac.iter().map(|p| (p.x, -p.y)).collect(),
        };
        let segments = solve_closed(&knots)?;

        Some(Self { knots, segments })
    }

    /// Number of knots the spline was solved through.
    pub(crate) fn n_knots(&self) -> usize {
        self.knots.len()
    }

    /// Evaluate the spline at the global parameter `g`, in pixel
    /// space. Domain mode mirrors the chain point back into
    /// channel-fraction space and projects it.
    pub(crate) fn eval_px(
        &self,
        g: f64,
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Point {
        let n_segments = self.segments.len();
        let segment = (g.floor().max(0.0) as usize).min(n_segments - 1);
        let t = (g - segment as f64).clamp(0.0, 1.0);
        let p = eval_chain(&self.segments[segment], self.knots[segment], t);
        match mode {
            InterpolationSpace::Panel => Point::new(p.0, p.1),
            InterpolationSpace::Domain => {
                let (px, py) = ctx.projection.project_to_panel_px(panel, &[p.0, -p.1]);
                Point::new(px, py)
            }
        }
    }
}

/// Flatten a solved **closed** spline adaptively over its full lap
/// `g ∈ [0, n]`. The final sample at `g = n` revisits the first, so
/// the sample list closes on itself.
pub(crate) fn flatten_solved_closed(
    solved: &SolvedS9,
    n_ctrl: usize,
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
) -> Vec<(f64, Point)> {
    flatten_over(solved, n_ctrl as f64, panel, ctx, mode)
}

/// Build the samples of a closed S9 spline in pixel space. Row
/// positions run one lap, `u ∈ [0, n]`, with the wrap segment from
/// the last control row back to the first carrying `u ∈ [n − 1, n]`.
/// Falls back to a closed straight polygon through the control points
/// when the solver reports no curve.
pub(crate) fn build_s9_closed_flatten(
    ctrl_frac: &[Point],
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
) -> Vec<(f64, Point)> {
    let n = ctrl_frac.len();
    debug_assert!(n >= 3);

    let Some(solved) = SolvedS9::solve_closed(ctrl_frac, panel, ctx, mode) else {
        let mut ring = build_polyline_fallback(ctrl_frac, panel, ctx);
        let first = ring[0];
        ring.push((n as f64, first.1));
        return ring;
    };

    flatten_solved_closed(&solved, n, panel, ctx, mode)
}

/// Shared adaptive flatten: eight initial sub-intervals per unit of
/// the global parameter, then chord-error refinement up to `g_end`.
fn flatten_over(
    solved: &SolvedS9,
    g_end: f64,
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
) -> Vec<(f64, Point)> {
    let sample = |g: f64| -> Point { solved.eval_px(g, panel, ctx, mode) };

    // The row position is the global parameter itself.
    let to_u = |g: f64| -> f64 { g };

    let total_initial = INITIAL_SUBS_PER_SPAN * (g_end as usize).max(1);
    let mut samples: Vec<(f64, Point)> = Vec::with_capacity(total_initial * 2);
    samples.push((0.0, sample(0.0)));
    let mut g_prev = 0.0;
    for i in 1..=total_initial {
        let g_next = (i as f64 / total_initial as f64) * g_end;
        refine_segment(&sample, &to_u, g_prev, g_next, 0, &mut samples);
        g_prev = g_next;
        if samples.len() >= MAX_SAMPLES_PER_MARK {
            break;
        }
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::geom::DirectScaleResolver;

    fn ctx_for() -> (crate::shape::ShapeRegistry, DirectScaleResolver<'static>) {
        (
            crate::shape::ShapeRegistry::with_builtins(),
            DirectScaleResolver::new(),
        )
    }

    #[test]
    fn samples_pass_through_every_control_point() {
        // The defining property of an interpolating spline: every
        // control point is a sample, exact in pixel space.
        let ctrl_frac = [
            Point::new(0.1, 0.5),
            Point::new(0.3, 0.9),
            Point::new(0.6, 0.2),
            Point::new(0.9, 0.7),
        ];
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedS9::solve(&ctrl_frac, panel, &ctx, InterpolationSpace::Panel).unwrap();
        let samples = flatten_over(
            &solved,
            (ctrl_frac.len() - 1) as f64,
            panel,
            &ctx,
            InterpolationSpace::Panel,
        );

        for (i, ctrl) in ctrl_frac.iter().enumerate() {
            let (px, py) = ctx.projection.project_to_panel_px(panel, &[ctrl.x, ctrl.y]);
            let hit = samples
                .iter()
                .any(|(_, p)| (p.x - px).abs() < 1e-6 && (p.y - py).abs() < 1e-6);
            assert!(hit, "control point {i} not on the curve");
        }
    }

    #[test]
    fn row_positions_cover_the_rows() {
        // u = global parameter: integer u lands on control rows.
        let ctrl_frac = [
            Point::new(0.1, 0.5),
            Point::new(0.4, 0.8),
            Point::new(0.8, 0.3),
        ];
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedS9::solve(&ctrl_frac, panel, &ctx, InterpolationSpace::Domain).unwrap();
        let samples = flatten_over(
            &solved,
            (ctrl_frac.len() - 1) as f64,
            panel,
            &ctx,
            InterpolationSpace::Domain,
        );

        assert!((samples.first().unwrap().0 - 0.0).abs() < 1e-12);
        assert!((samples.last().unwrap().0 - 2.0).abs() < 1e-12);
        for i in 0..=2 {
            assert!(
                samples.iter().any(|(u, _)| (*u - i as f64).abs() < 1e-9),
                "no sample at row position {i}"
            );
        }
    }

    #[test]
    fn closed_spline_interpolates_and_closes() {
        // The closed variant passes through every control point and
        // its final sample revisits the first.
        let ctrl_frac = [
            Point::new(0.5, 0.9),
            Point::new(0.9, 0.5),
            Point::new(0.5, 0.1),
            Point::new(0.1, 0.5),
        ];
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let samples = build_s9_closed_flatten(&ctrl_frac, panel, &ctx, InterpolationSpace::Panel);

        assert!((samples.first().unwrap().0 - 0.0).abs() < 1e-12);
        assert!((samples.last().unwrap().0 - 4.0).abs() < 1e-12);
        let first = samples.first().unwrap().1;
        let last = samples.last().unwrap().1;
        assert!(
            (first.x - last.x).abs() < 1e-6 && (first.y - last.y).abs() < 1e-6,
            "lap should close: {first:?} vs {last:?}"
        );
        for (i, ctrl) in ctrl_frac.iter().enumerate() {
            let (px, py) = ctx.projection.project_to_panel_px(panel, &[ctrl.x, ctrl.y]);
            let hit = samples
                .iter()
                .any(|(_, p)| (p.x - px).abs() < 1e-6 && (p.y - py).abs() < 1e-6);
            assert!(hit, "control point {i} not on the closed curve");
        }
    }

    #[test]
    fn domain_and_panel_modes_agree_under_cartesian() {
        let ctrl_frac = [
            Point::new(0.1, 0.2),
            Point::new(0.3, 0.9),
            Point::new(0.7, 0.1),
            Point::new(0.9, 0.6),
        ];
        // A square panel: uniform scaling is a similarity transform,
        // under which the S9 solve is covariant. (An anisotropic
        // panel genuinely changes the curve — curvature is not an
        // affine invariant.)
        let panel = Rect::new(0.0, 0.0, 300.0, 300.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let n_end = (ctrl_frac.len() - 1) as f64;
        let domain = flatten_over(
            &SolvedS9::solve(&ctrl_frac, panel, &ctx, InterpolationSpace::Domain).unwrap(),
            n_end,
            panel,
            &ctx,
            InterpolationSpace::Domain,
        );
        let panel_mode = flatten_over(
            &SolvedS9::solve(&ctrl_frac, panel, &ctx, InterpolationSpace::Panel).unwrap(),
            n_end,
            panel,
            &ctx,
            InterpolationSpace::Panel,
        );

        // Same row positions; points within a loose pixel tolerance
        // (independent adaptive refinements need not split at the
        // same parameters).
        for (u, p) in &panel_mode {
            let nearest = domain
                .iter()
                .map(|(_, q)| (q.x - p.x).hypot(q.y - p.y))
                .fold(f64::INFINITY, f64::min);
            assert!(nearest < 0.5, "u = {u}: {nearest} px apart");
        }
    }
}
