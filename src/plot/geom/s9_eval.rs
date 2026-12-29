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
//! mirrored back at sampling. The solve is covariant under similarity
//! transforms only — curvature is not affine-invariant — so under a
//! Cartesian projection the `"domain"` and `"panel"` interpolation
//! modes produce identical curves when the panel's x/y scaling is
//! uniform, and genuinely different curves when it is not.

use crate::geometry::{Point, Rect};

use super::bspline_eval::{
    dedup_knots, project_ctrl_pts, project_domain_sample, InterpolationSpace,
};
use super::s9::{solve_closed, solve_open, Cubic};
use super::GeomContext;

/// Evaluate one segment's cubic chain at local parameter `t ∈ [0, 1]`.
/// The chain's pieces cover unequal arc-length shares (the adaptive
/// approximation splits where the curve demands it), so `t` walks the
/// pieces by their shares, at the curve's natural pace. `start` is
/// the segment's start point in the chain's coordinate frame.
fn eval_chain(pieces: &[Cubic], start: (f64, f64), t: f64) -> (f64, f64) {
    let n = pieces.len();
    let total: f64 = pieces.iter().map(|piece| piece.span).sum();
    let mut remaining = t.clamp(0.0, 1.0) * total;
    let mut index = 0;
    while index + 1 < n && remaining > pieces[index].span {
        remaining -= pieces[index].span;
        index += 1;
    }
    let local = if pieces[index].span > 0.0 {
        (remaining / pieces[index].span).clamp(0.0, 1.0)
    } else {
        0.0
    };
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

/// The control points in the frame the interpolating solvers (S9,
/// Catmull-Rom) work in — pixel space for `Panel`, Y-mirrored
/// channel-fraction space for `Domain`, both Y-down — with duplicate
/// points dropped ([`dedup_knots`]). Returns `None` when fewer than
/// the family's minimum remain (2 for an open spline, 3 for a closed
/// ring).
fn ctrl_in_frame(
    ctrl_frac: &[Point],
    ctrl_z: &[f64],
    panel: Rect,
    ctx: &GeomContext<'_>,
    mode: InterpolationSpace,
    closed: bool,
) -> Option<Vec<(f64, f64)>> {
    let mut knots: Vec<(f64, f64)> = match mode {
        InterpolationSpace::Panel => project_ctrl_pts(ctrl_frac, ctrl_z, panel, ctx)
            .iter()
            .map(|p| (p.x, p.y))
            .collect(),
        InterpolationSpace::Domain => ctrl_frac.iter().map(|p| (p.x, -p.y)).collect(),
    };
    dedup_knots(&mut knots, closed);
    let minimum = if closed { 3 } else { 2 };
    if knots.len() < minimum {
        return None;
    }
    Some(knots)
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
    /// The frame the knots and cubics live in.
    mode: InterpolationSpace,
}

impl SolvedS9 {
    /// Solve the S9 spline through the control points in the mode's
    /// frame. Returns `None` when a segment's solve or cubic fit
    /// fails, or when fewer than two distinct control points remain.
    pub(crate) fn solve(
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 2);

        let knots = ctrl_in_frame(ctrl_frac, ctrl_z, panel, ctx, mode, false)?;
        let segments = solve_open(&knots)?;

        Some(Self {
            knots,
            segments,
            mode,
        })
    }

    /// Solve the **closed** S9 spline: the knot polygon wraps
    /// cyclically, the solver runs its cyclic variant, and the curve
    /// is G2 across the seam — there is no first or last control
    /// point. The global parameter runs one lap, `g ∈ [0, n]`, with
    /// `g = n` revisiting `g = 0`. Returns `None` when a segment's
    /// solve or cubic fit fails, or when fewer than three distinct
    /// control points remain.
    pub(crate) fn solve_closed(
        ctrl_frac: &[Point],
        ctrl_z: &[f64],
        panel: Rect,
        ctx: &GeomContext<'_>,
        mode: InterpolationSpace,
    ) -> Option<Self> {
        debug_assert!(ctrl_frac.len() >= 3);

        let knots = ctrl_in_frame(ctrl_frac, ctrl_z, panel, ctx, mode, true)?;
        let segments = solve_closed(&knots)?;

        Some(Self {
            knots,
            segments,
            mode,
        })
    }

    /// Number of knots the spline was solved through.
    pub(crate) fn n_knots(&self) -> usize {
        self.knots.len()
    }

    /// Whether the spline is a closed ring (a segment per knot).
    pub(crate) fn is_closed(&self) -> bool {
        self.segments.len() == self.knots.len()
    }

    /// Evaluate the spline at the global parameter `g`, in pixel
    /// space. Domain mode mirrors the chain point back into
    /// channel-fraction space and projects it.
    pub(crate) fn eval_px(&self, g: f64, panel: Rect, ctx: &GeomContext<'_>) -> Point {
        let n_segments = self.segments.len();
        let segment = (g.floor().max(0.0) as usize).min(n_segments - 1);
        let t = (g - segment as f64).clamp(0.0, 1.0);
        let p = eval_chain(&self.segments[segment], self.knots[segment], t);
        match self.mode {
            InterpolationSpace::Panel => Point::new(p.0, p.1),
            InterpolationSpace::Domain => project_domain_sample(p.0, -p.1, panel, ctx),
        }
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
    fn eval_chain_walks_pieces_by_arc_length_share() {
        // Two straight pieces along the x-axis: the first covers 90%
        // of the arc length, so uniform-in-`t` evaluation must stay
        // inside it proportionally rather than jump to the
        // piece-count midpoint.
        let pieces = [
            Cubic {
                p1: (0.3, 0.0),
                p2: (0.6, 0.0),
                p3: (0.9, 0.0),
                span: 0.9,
            },
            Cubic {
                p1: (0.93, 0.0),
                p2: (0.97, 0.0),
                p3: (1.0, 0.0),
                span: 0.1,
            },
        ];
        for k in 0..=20 {
            let t = k as f64 / 20.0;
            let (x, y) = eval_chain(&pieces, (0.0, 0.0), t);
            assert!((x - t).abs() < 1e-9, "t = {t}: x = {x}");
            assert_eq!(y, 0.0);
        }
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
        let solved = SolvedS9::solve(
            &ctrl_frac,
            &[0.0; 4],
            panel,
            &ctx,
            InterpolationSpace::Panel,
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
        let solved = SolvedS9::solve(
            &ctrl_frac,
            &[0.0; 3],
            panel,
            &ctx,
            InterpolationSpace::Domain,
        )
        .unwrap();
        let samples = flatten_curve(
            &|g| solved.eval_px(g, panel, &ctx),
            (ctrl_frac.len() - 1) as f64,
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
        let solved = SolvedS9::solve_closed(
            &ctrl_frac,
            &[0.0; 4],
            panel,
            &ctx,
            InterpolationSpace::Panel,
        )
        .expect("diamond solves");
        let samples = flatten_curve(&|g| solved.eval_px(g, panel, &ctx), 4.0);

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
        let domain = flatten_curve(
            &|g| {
                SolvedS9::solve(
                    &ctrl_frac,
                    &[0.0; 4],
                    panel,
                    &ctx,
                    InterpolationSpace::Domain,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
        );
        let panel_mode = flatten_curve(
            &|g| {
                SolvedS9::solve(
                    &ctrl_frac,
                    &[0.0; 4],
                    panel,
                    &ctx,
                    InterpolationSpace::Panel,
                )
                .unwrap()
                .eval_px(g, panel, &ctx)
            },
            n_end,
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
