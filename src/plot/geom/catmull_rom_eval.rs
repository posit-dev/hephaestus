//! Reusable Catmull-Rom spline evaluation for spline-based geoms.
//!
//! A Catmull-Rom spline is the local counterpart of
//! [`super::s9_eval`]'s global solve: each segment is a cubic through
//! two control points, with tangents derived from the immediate
//! neighbours, so a knot's move fades after two segments instead of
//! rippling through the whole mark. The curve is C1 at every knot but
//! not curvature-continuous. The `alpha` parameter picks the knot
//! spacing: `0.0` uniform, `0.5` centripetal (the default — no cusps
//! or self-intersections within a segment), `1.0` chordal.
//!
//! Ends are clamped by repeating the terminal knot, so the curve runs
//! from the first control point to the last, the same end condition
//! the clamped B-spline uses.
//!
//! Under a Cartesian projection the two interpolation modes agree
//! whenever the panel's x/y scaling is uniform. With `alpha = 0` the
//! curve is fully affine-invariant and the two modes agree under any
//! Cartesian scaling; with `alpha > 0` the knot intervals depend on
//! Euclidean distances, which anisotropic scaling genuinely changes.

use crate::geometry::{Point, Rect};

use super::bspline_eval::{
    dedup_knots, project_ctrl_pts, project_domain_sample, InterpolationSpace,
};
use super::GeomContext;

/// Knot-spacing parameter when no `"alpha"` channel is bound:
/// centripetal, the flavour that cannot form cusps or loops within a
/// segment.
pub(crate) const DEFAULT_ALPHA: f64 = 0.5;

/// A solved Catmull-Rom spline: the knot polygon plus the knot-spacing
/// parameter, ready for repeated evaluation. Unlike the S9 solver
/// there is nothing to fail — the tangents are a closed-form function
/// of the knot polygon.
pub(crate) struct SolvedCatmullRom {
    /// Knot polygon in the evaluation frame (pixel space for `Panel`,
    /// Y-mirrored channel-fraction space for `Domain`).
    knots: Vec<(f64, f64)>,
    /// Knot-spacing parameter, clamped to `[0, 1]`.
    alpha: f64,
    /// Whether the knot polygon wraps cyclically. A closed spline has
    /// `n` segments and runs one lap, `g ∈ [0, n]`, C1 across the
    /// seam; an open one has `n − 1` segments and clamped ends.
    closed: bool,
    /// The frame the knots live in.
    mode: InterpolationSpace,
}

impl SolvedCatmullRom {
    /// Build the spline through the control points in the mode's
    /// frame. `alpha` selects the knot spacing and is clamped to
    /// `[0, 1]`. Returns `None` when fewer than two distinct control
    /// points remain.
    pub(crate) fn solve(
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
        alpha: f64,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 2);
        Self::new(ctrl_frac, ctrl_z, panel, ctx, mode, alpha, false)
    }

    /// Build the **closed** spline: the knot polygon wraps cyclically,
    /// so there is no first or last control point. `alpha` selects the
    /// knot spacing and is clamped to `[0, 1]`. Returns `None` when
    /// fewer than three distinct control points remain.
    pub(crate) fn solve_closed(
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
        alpha: f64,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 3);
        Self::new(ctrl_frac, ctrl_z, panel, ctx, mode, alpha, true)
    }

    /// Shared constructor: project the control points into the mode's
    /// frame, drop duplicate knots, and clamp `alpha`. The frame is
    /// pixel space for `Panel` and channel-fraction space for
    /// `Domain` — no Y-mirror, since distances and affine
    /// combinations are reflection-invariant, so mirroring would
    /// evaluate the same curve.
    fn new(
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
        alpha: f64,
        closed: bool,
    ) -> Option<Self> {
        let mut knots: Vec<(f64, f64)> = match mode {
            InterpolationSpace::Panel => project_ctrl_pts(ctrl_frac, ctrl_z, panel, ctx)
                .iter()
                .map(|p| (p.x, p.y))
                .collect(),
            InterpolationSpace::Domain => ctrl_frac.iter().map(|p| (p.x, p.y)).collect(),
        };
        dedup_knots(&mut knots, closed);
        let minimum = if closed { 3 } else { 2 };
        if knots.len() < minimum {
            return None;
        }
        Some(Self {
            knots,
            alpha: alpha.clamp(0.0, 1.0),
            closed,
            mode,
        })
    }

    /// Number of knots the spline was built through.
    pub(crate) fn n_knots(&self) -> usize {
        self.knots.len()
    }

    /// Whether the spline is a closed ring.
    pub(crate) fn is_closed(&self) -> bool {
        self.closed
    }

    /// Evaluate the spline at the global parameter `g`, in pixel
    /// space. Domain mode mirrors the point back into channel-fraction
    /// space and projects it.
    pub(crate) fn eval_px(&self, g: f64, panel: Rect, ctx: &GeomContext<'_>) -> Point {
        let n = self.knots.len();
        let last_segment = if self.closed { n - 1 } else { n - 2 };
        let segment = (g.floor().max(0.0) as usize).min(last_segment);
        let s = (g - segment as f64).clamp(0.0, 1.0);
        let p = self.eval_frame(segment, s);
        match self.mode {
            InterpolationSpace::Panel => Point::new(p.0, p.1),
            InterpolationSpace::Domain => project_domain_sample(p.0, p.1, panel, ctx),
        }
    }

    /// Evaluate segment `i` (between knots `i` and `i + 1`, wrapping
    /// to knot `0` for a closed spline's last segment) at local
    /// parameter `s ∈ [0, 1]`, in the evaluation frame, via the
    /// Barry–Goldman recursive interpolation.
    fn eval_frame(&self, i: usize, s: f64) -> (f64, f64) {
        let n = self.knots.len();
        let (p0, p1, p2, p3) = if self.closed {
            // Cyclic indices: the seam is a segment like any other.
            (
                self.knots[(i + n - 1) % n],
                self.knots[i],
                self.knots[(i + 1) % n],
                self.knots[(i + 2) % n],
            )
        } else {
            // Clamped ends: the terminal knot repeats as its own
            // phantom neighbour, so the end tangent comes from the
            // terminal edge alone and the curve starts at the first
            // control point.
            (
                self.knots[i.saturating_sub(1)],
                self.knots[i],
                self.knots[i + 1],
                self.knots[(i + 2).min(n - 1)],
            )
        };

        let iv = |a: (f64, f64), b: (f64, f64)| -> f64 {
            let d = (b.0 - a.0).hypot(b.1 - a.1);
            // The floor keeps a repeated knot's interval nonzero so
            // the interval ratios below never divide by zero.
            d.powf(self.alpha).max(1e-12)
        };

        let t0 = 0.0;
        let t1 = t0 + iv(p0, p1);
        let t2 = t1 + iv(p1, p2);
        let t3 = t2 + iv(p2, p3);
        let t = t1 + s * (t2 - t1);

        let lerp = |a: (f64, f64), b: (f64, f64), ta: f64, tb: f64| -> (f64, f64) {
            // A repeated knot (a clamped end's phantom neighbour)
            // gives a near-zero interval while `t` sits far outside
            // it, so the extrapolating weights would be enormous and
            // cancel catastrophically. The endpoints coincide, so the
            // point is exact without them.
            if a == b {
                return b;
            }
            let wa = (tb - t) / (tb - ta);
            let wb = (t - ta) / (tb - ta);
            (wa * a.0 + wb * b.0, wa * a.1 + wb * b.1)
        };

        let a1 = lerp(p0, p1, t0, t1);
        let a2 = lerp(p1, p2, t1, t2);
        let a3 = lerp(p2, p3, t2, t3);
        let b1 = lerp(a1, a2, t0, t2);
        let b2 = lerp(a2, a3, t1, t3);
        lerp(b1, b2, t1, t2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::geom::bspline_eval::flatten_curve;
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
        for alpha in [0.0, 0.5, 1.0] {
            let solved = SolvedCatmullRom::solve(
                &ctrl_frac,
                &vec![0.0; ctrl_frac.len()],
                panel,
                &ctx,
                InterpolationSpace::Panel,
                alpha,
            )
            .unwrap();
            let samples = flatten_curve(
                &|g| solved.eval_px(g, panel, &ctx),
                (ctrl_frac.len() - 1) as f64,
            );
            for (i, ctrl) in ctrl_frac.iter().enumerate() {
                let (px, py) = ctx.projection.project_to_panel_px(panel, &[ctrl.x, ctrl.y]);
                let hit = samples
                    .iter()
                    .any(|(_, p)| (p.x - px).abs() < 1e-6 && (p.y - py).abs() < 1e-6);
                assert!(hit, "alpha {alpha}: control point {i} not on the curve");
            }
        }
    }

    #[test]
    fn curve_starts_at_the_first_control_point() {
        // Clamped ends: no curve before the first knot or after the
        // last, and the terminals sit exactly on them.
        let ctrl_frac = [
            Point::new(0.1, 0.2),
            Point::new(0.5, 0.9),
            Point::new(0.9, 0.3),
        ];
        let panel = Rect::new(0.0, 0.0, 100.0, 100.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let solved = SolvedCatmullRom::solve(
            &ctrl_frac,
            &vec![0.0; ctrl_frac.len()],
            panel,
            &ctx,
            InterpolationSpace::Panel,
            0.5,
        )
        .unwrap();
        let first = solved.eval_px(0.0, panel, &ctx);
        let last = solved.eval_px(2.0, panel, &ctx);
        assert!((first.x - 10.0).abs() < 1e-9 && (first.y - 80.0).abs() < 1e-9);
        assert!((last.x - 90.0).abs() < 1e-9 && (last.y - 70.0).abs() < 1e-9);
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
        let solved = SolvedCatmullRom::solve(
            &ctrl_frac,
            &vec![0.0; ctrl_frac.len()],
            panel,
            &ctx,
            InterpolationSpace::Domain,
            0.5,
        )
        .unwrap();
        let samples = flatten_curve(&|g| solved.eval_px(g, panel, &ctx), 2.0);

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
    fn alpha_moves_the_curve_but_not_the_knots() {
        // Knot spacing is the only thing alpha changes: the curve still
        // interpolates, but mid-segment points differ between flavours.
        let ctrl_frac = [
            Point::new(0.1, 0.5),
            Point::new(0.2, 0.8),
            Point::new(0.85, 0.3),
            Point::new(0.9, 0.6),
        ];
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let uniform = SolvedCatmullRom::solve(
            &ctrl_frac,
            &vec![0.0; ctrl_frac.len()],
            panel,
            &ctx,
            InterpolationSpace::Panel,
            0.0,
        )
        .unwrap();
        let chordal = SolvedCatmullRom::solve(
            &ctrl_frac,
            &vec![0.0; ctrl_frac.len()],
            panel,
            &ctx,
            InterpolationSpace::Panel,
            1.0,
        )
        .unwrap();
        let p_uniform = uniform.eval_px(1.5, panel, &ctx);
        let p_chordal = chordal.eval_px(1.5, panel, &ctx);
        assert!(
            (p_uniform.x - p_chordal.x).hypot(p_uniform.y - p_chordal.y) > 0.5,
            "alpha should move the curve between knots"
        );
        for &g in &[0.0, 1.0, 2.0, 3.0] {
            let a = uniform.eval_px(g, panel, &ctx);
            let b = chordal.eval_px(g, panel, &ctx);
            assert!(
                (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9,
                "alpha must not move the knots at g = {g}"
            );
        }
    }

    #[test]
    fn duplicate_knots_do_not_blow_up() {
        // A repeated control point is dropped, so the curve through
        // the distinct points is unaffected: every sample is finite
        // and within chord tolerance of the curve the distinct points
        // alone produce.
        let ctrl_frac = [
            Point::new(0.1, 0.5),
            Point::new(0.1, 0.5),
            Point::new(0.6, 0.2),
            Point::new(0.9, 0.7),
        ];
        let distinct = [
            Point::new(0.1, 0.5),
            Point::new(0.6, 0.2),
            Point::new(0.9, 0.7),
        ];
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        for alpha in [0.0, 0.5, 1.0] {
            let solved = SolvedCatmullRom::solve(
                &ctrl_frac,
                &vec![0.0; ctrl_frac.len()],
                panel,
                &ctx,
                InterpolationSpace::Panel,
                alpha,
            )
            .unwrap();
            let reference = SolvedCatmullRom::solve(
                &distinct,
                &vec![0.0; distinct.len()],
                panel,
                &ctx,
                InterpolationSpace::Panel,
                alpha,
            )
            .unwrap();
            for k in 0..=40 {
                let g = k as f64 * 3.0 / 40.0;
                let p = solved.eval_px(g, panel, &ctx);
                assert!(p.x.is_finite() && p.y.is_finite(), "alpha {alpha}, g = {g}");
                let q = reference.eval_px(g, panel, &ctx);
                let error = (q.x - p.x).hypot(q.y - p.y);
                assert!(
                    error < 1e-9,
                    "alpha {alpha}, g = {g}: {error} px from the deduplicated curve"
                );
            }
        }
    }

    #[test]
    fn closed_spline_interpolates_and_closes() {
        // The closed variant passes through every control point and
        // its lap ends exactly where it began, for every alpha.
        let ctrl_frac = [
            Point::new(0.5, 0.9),
            Point::new(0.9, 0.5),
            Point::new(0.5, 0.1),
            Point::new(0.1, 0.5),
        ];
        let panel = Rect::new(0.0, 0.0, 200.0, 200.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        for alpha in [0.0, 0.5, 1.0] {
            let solved = SolvedCatmullRom::solve_closed(
                &ctrl_frac,
                &vec![0.0; ctrl_frac.len()],
                panel,
                &ctx,
                InterpolationSpace::Panel,
                alpha,
            )
            .unwrap();
            let samples = flatten_curve(&|g| solved.eval_px(g, panel, &ctx), 4.0);
            assert!((samples.first().unwrap().0 - 0.0).abs() < 1e-12);
            assert!((samples.last().unwrap().0 - 4.0).abs() < 1e-12);
            let first = samples.first().unwrap().1;
            let last = samples.last().unwrap().1;
            assert!(
                (first.x - last.x).abs() < 1e-6 && (first.y - last.y).abs() < 1e-6,
                "alpha {alpha}: lap should close"
            );
            for (i, ctrl) in ctrl_frac.iter().enumerate() {
                let (px, py) = ctx.projection.project_to_panel_px(panel, &[ctrl.x, ctrl.y]);
                let hit = samples
                    .iter()
                    .any(|(_, p)| (p.x - px).abs() < 1e-6 && (p.y - py).abs() < 1e-6);
                assert!(
                    hit,
                    "alpha {alpha}: control point {i} not on the closed curve"
                );
            }
        }
    }

    #[test]
    fn uniform_alpha_is_affine_invariant() {
        // alpha = 0 drops the distance dependence, so the curve is a
        // pure polynomial in the knot indices and domain/panel modes
        // agree under any Cartesian scaling — even anisotropic.
        let ctrl_frac = [
            Point::new(0.1, 0.2),
            Point::new(0.3, 0.9),
            Point::new(0.7, 0.1),
            Point::new(0.9, 0.6),
        ];
        let panel = Rect::new(0.0, 0.0, 300.0, 120.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let n_end = (ctrl_frac.len() - 1) as f64;
        let domain = flatten_curve(
            &|g| {
                SolvedCatmullRom::solve(
                    &ctrl_frac,
                    &vec![0.0; ctrl_frac.len()],
                    panel,
                    &ctx,
                    InterpolationSpace::Domain,
                    0.0,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
        );
        let panel_mode = flatten_curve(
            &|g| {
                SolvedCatmullRom::solve(
                    &ctrl_frac,
                    &vec![0.0; ctrl_frac.len()],
                    panel,
                    &ctx,
                    InterpolationSpace::Panel,
                    0.0,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
        );
        for (u, p) in &panel_mode {
            let nearest = domain
                .iter()
                .map(|(_, q)| (q.x - p.x).hypot(q.y - p.y))
                .fold(f64::INFINITY, f64::min);
            assert!(nearest < 0.5, "u = {u}: {nearest} px apart");
        }
    }

    #[test]
    fn domain_and_panel_modes_agree_under_uniform_cartesian() {
        // With distance-dependent knot spacing (alpha > 0) the modes
        // agree under a *uniform* scaling: interval ratios are
        // preserved, so the same curve comes out. An anisotropic panel
        // genuinely changes the curve.
        let ctrl_frac = [
            Point::new(0.1, 0.2),
            Point::new(0.3, 0.9),
            Point::new(0.7, 0.1),
            Point::new(0.9, 0.6),
        ];
        let panel = Rect::new(0.0, 0.0, 300.0, 300.0);
        let (shapes, resolver) = ctx_for();
        let ctx = GeomContext::new(panel, 96.0, &shapes, &resolver);
        let n_end = (ctrl_frac.len() - 1) as f64;
        let domain = flatten_curve(
            &|g| {
                SolvedCatmullRom::solve(
                    &ctrl_frac,
                    &vec![0.0; ctrl_frac.len()],
                    panel,
                    &ctx,
                    InterpolationSpace::Domain,
                    0.5,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
        );
        let panel_mode = flatten_curve(
            &|g| {
                SolvedCatmullRom::solve(
                    &ctrl_frac,
                    &vec![0.0; ctrl_frac.len()],
                    panel,
                    &ctx,
                    InterpolationSpace::Panel,
                    0.5,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
        );
        for (u, p) in &panel_mode {
            let nearest = domain
                .iter()
                .map(|(_, q)| (q.x - p.x).hypot(q.y - p.y))
                .fold(f64::INFINITY, f64::min);
            assert!(nearest < 0.5, "u = {u}: {nearest} px apart");
        }
    }
}
