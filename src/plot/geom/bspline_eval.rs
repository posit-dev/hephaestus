//! Evaluation primitives shared by the spline-based geoms: the de
//! Boor evaluators (clamped and periodic uniform-knot), the adaptive
//! flattener every family samples through, the projection-mode
//! switch, and small shared helpers (control-point projection,
//! duplicate-knot dropping, the polyline fallback). The per-family
//! evaluation math that doesn't share this machinery lives in
//! `s9_eval.rs` and `catmull_rom_eval.rs`.

use crate::geometry::{Point, Rect};

use super::GeomContext;

/// Maximum chord error in panel pixels for adaptive flattening of the
/// projected curve. Sub-pixel so the chord-approximation deviation
/// from the true curve stays below the pixel grid even at sub-pixel
/// AA precision — splines are smooth to the eye at any zoom level
/// the panel itself supports.
pub(crate) const CHORD_ERROR_PX: f64 = 0.25;

/// Maximum recursion depth in the adaptive flattener. Caps work on
/// pathological inputs (extremely tight curvature in projected space).
pub(crate) const MAX_REFINE_DEPTH: usize = 10;

/// Hard upper bound on samples per mark. Defensive cap against
/// degenerate flattening blow-ups; 4096 samples is generous for any
/// reasonable curve.
pub(crate) const MAX_SAMPLES_PER_MARK: usize = 4096;

/// Initial number of equal-parameter sub-intervals per knot span before
/// adaptive refinement kicks in. Higher values trade a flatter
/// recursion tree for more upfront samples *and* a finer-grained
/// initial chord check — which matters because the chord-error test
/// only sees curvature within the interval it's looking at. With a
/// too-coarse initial pass, an interval that wraps around a curve
/// peak can read as "flat" if the curve happens to bulge symmetrically
/// across the chord midpoint. Eight per knot span gives enough
/// resolution that the recursive refinement reliably catches the rest.
pub(crate) const INITIAL_SUBS_PER_SPAN: usize = 8;

/// Whether the spline is built in channel-fraction space and then
/// projected sample-by-sample (`Domain`), or in pixel space after
/// projecting the control points first (`Panel`). The split only
/// matters under non-Cartesian projections — under Cartesian both
/// modes produce identical curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InterpolationSpace {
    Domain,
    Panel,
}

/// Drop consecutive duplicate control points, and — for a `closed`
/// ring — a trailing point that repeats the first (the GeoJSON ring
/// convention). A repeated point is a zero-length segment: it divides
/// by zero in the S9 solve's segment geometry, and gives the
/// nonuniform knot spacings of Catmull-Rom a degenerate interval.
pub(crate) fn dedup_knots<T: PartialEq>(knots: &mut Vec<T>, closed: bool) {
    if closed && knots.len() > 1 && knots.first() == knots.last() {
        knots.pop();
    }
    knots.dedup();
}

/// The polyline a mark degrades to when its spline family cannot fit
/// the control polygon. Returns sample tuples
/// `(row_position, pixel_point)` ready to feed the same downstream
/// emission code the spline path uses.
pub(crate) fn build_polyline_fallback(
    ctrl_frac: &[Point],
    ctrl_z: &[f64],
    panel: Rect,
    ctx: &GeomContext<'_>,
) -> Vec<(f64, Point)> {
    let ctrl_px = project_ctrl_pts(ctrl_frac, ctrl_z, panel, ctx);
    (0..ctrl_px.len()).map(|i| (i as f64, ctrl_px[i])).collect()
}

/// Flatten a spline curve whose evaluator takes a row-position
/// parameter `g ∈ [0, g_end]` directly:
/// [`INITIAL_SUBS_PER_SPAN`] initial sub-intervals per unit of the
/// parameter, then chord-error refinement. Row positions in the
/// output are the parameter itself.
pub(crate) fn flatten_curve(sample: &impl Fn(f64) -> Point, g_end: f64) -> Vec<(f64, Point)> {
    let to_u = |g: f64| -> f64 { g };

    let total_initial = INITIAL_SUBS_PER_SPAN * (g_end as usize).max(1);
    let mut samples: Vec<(f64, Point)> = Vec::with_capacity(total_initial * 2);
    samples.push((0.0, sample(0.0)));
    let mut g_prev = 0.0;
    for i in 1..=total_initial {
        let g_next = (i as f64 / total_initial as f64) * g_end;
        refine_segment(sample, &to_u, g_prev, g_next, 0, &mut samples);
        g_prev = g_next;
        if samples.len() >= MAX_SAMPLES_PER_MARK {
            break;
        }
    }
    samples
}

/// Recursive adaptive flatten. Subdivides `[t0, t1]` until the
/// projected curve stays within [`CHORD_ERROR_PX`] panel pixels of
/// the straight chord from `p0` to `p1`. Appends accepted samples
/// to `out`. `t0`'s sample is assumed to already sit in `out`;
/// `t1`'s sample is what we're producing.
///
/// We probe three interior points (at parameter fractions 1/4, 1/2,
/// 3/4) rather than the midpoint alone. A single-midpoint check can
/// silently accept an interval whose curve bulges asymmetrically:
/// the midpoint sits near the chord while the quarter points pull
/// away. Sampling three points along the interval catches those
/// cases — at the cost of two extra `sample` calls per accepted
/// leaf, which is well worth it for visibly smooth curves.
pub(crate) fn refine_segment(
    sample: &impl Fn(f64) -> Point,
    to_u: &impl Fn(f64) -> f64,
    t0: f64,
    t1: f64,
    depth: usize,
    out: &mut Vec<(f64, Point)>,
) {
    if out.len() >= MAX_SAMPLES_PER_MARK {
        return;
    }
    let p0 = out.last().unwrap().1;
    let p1 = sample(t1);
    if depth >= MAX_REFINE_DEPTH {
        out.push((to_u(t1), p1));
        return;
    }
    let chord = p1 - p0;
    let chord_len_sq = chord.length_squared();
    let span = t1 - t0;
    let probe_t = [t0 + 0.25 * span, t0 + 0.5 * span, t0 + 0.75 * span];
    let mut max_err: f64 = 0.0;
    for &t in &probe_t {
        let p = sample(t);
        let off = p - p0;
        let err = if chord_len_sq > 1e-12 {
            // Perpendicular distance from `p` to the chord p0 → p1.
            let cross = off.x * chord.y - off.y * chord.x;
            cross.abs() / chord_len_sq.sqrt()
        } else {
            off.length()
        };
        if err > max_err {
            max_err = err;
        }
    }
    if max_err < CHORD_ERROR_PX {
        out.push((to_u(t1), p1));
    } else {
        let tm = 0.5 * (t0 + t1);
        refine_segment(sample, to_u, t0, tm, depth + 1, out);
        refine_segment(sample, to_u, tm, t1, depth + 1, out);
    }
}

/// Project one channel-fraction spline sample to pixel space,
/// recovering the third fraction slot from the first two via
/// [`Projection::complete_domain`](crate::plot::projection::Projection::complete_domain).
/// Every spline family combines its control points with affine
/// weights, so the recovered slot is exact for a normalising
/// projection and `0.0` (ignored) elsewhere.
pub(crate) fn project_domain_sample(x: f64, y: f64, panel: Rect, ctx: &GeomContext<'_>) -> Point {
    let (px, py) = ctx
        .projection
        .project_to_panel_px(panel, &[x, y, ctx.projection.complete_domain(x, y)]);
    Point::new(px, py)
}

/// Evaluate a periodic uniform-knot B-spline at `t ∈ [0, n]` via de
/// Boor's algorithm. Control points index cyclically, so the curve is
/// closed and C2 across the seam. Caller guarantees
/// `ctrl.len() >= degree + 1`. The parameter is anchored so that
/// integer `t` evaluates nearest control point `t`: the spans are
/// symmetric about the control points, so the anchor shifts by half a
/// span for odd degrees.
pub(crate) fn de_boor_periodic(ctrl: &[Point], degree: usize, t: f64) -> Point {
    let n = ctrl.len();
    // Anchor integer parameters to control points, then shift into
    // the evaluable domain: with integer knots the span indices run
    // `[d, n + d − 1]`, and control point `j` is `ctrl[j mod n]`.
    let shift = (degree as f64 - 1.0) / 2.0;
    let t = (t.clamp(0.0, n as f64) - shift).rem_euclid(n as f64);
    let s = t + degree as f64;
    let k = (s.floor() as usize).clamp(degree, n + degree - 1);
    let mut working: Vec<Point> = (0..=degree).map(|i| ctrl[(k - degree + i) % n]).collect();
    for r in 1..=degree {
        for i in (r..=degree).rev() {
            // Integer knots: `U[j] = j`, so the de Boor denominator is
            // simply the support width `d − r + 1`.
            let j = k - degree + i;
            let lo = j as f64;
            let hi = lo + (degree - r + 1) as f64;
            let alpha = (s - lo) / (hi - lo);
            let p_im1 = working[i - 1];
            let p_i = working[i];
            working[i] = Point::new(
                (1.0 - alpha) * p_im1.x + alpha * p_i.x,
                (1.0 - alpha) * p_im1.y + alpha * p_i.y,
            );
        }
    }
    working[degree]
}

/// Project every channel-fraction control point to pixel space via
/// `ctx.projection`, passing all three fraction slots so a 3-channel
/// projection reads its third weight. Used by
/// `InterpolationSpace::Panel`, which builds the spline in pixel
/// space.
pub(crate) fn project_ctrl_pts(
    ctrl_frac: &[Point],
    ctrl_z: &[f64],
    panel: Rect,
    ctx: &GeomContext<'_>,
) -> Vec<Point> {
    debug_assert_eq!(ctrl_frac.len(), ctrl_z.len());
    ctrl_frac
        .iter()
        .zip(ctrl_z)
        .map(|(p, &z)| {
            let (px, py) = ctx.projection.project_to_panel_px(panel, &[p.x, p.y, z]);
            Point::new(px, py)
        })
        .collect()
}

/// Knot value at index `j` for the clamped uniform knot vector with
/// `n` control points and degree `d`.
///
/// Knot vector layout (length `n + d + 1`):
///
/// ```text
///   [0]*(d+1) ++ [1, 2, ..., n−d−1] ++ [n−d]*(d+1)
/// ```
///
/// so `U[0..=d] = 0`, `U[n..=n+d] = n − d`, and the interior knots
/// `U[d+i]` for `i in 1..=n−d−1` are simply `i`.
#[inline]
pub(crate) fn knot(j: usize, d: usize, n_ctrl: usize) -> f64 {
    let domain_max = (n_ctrl - d) as f64;
    if j <= d {
        0.0
    } else if j >= n_ctrl {
        domain_max
    } else {
        (j - d) as f64
    }
}

/// Find the knot span `k` such that `U[k] <= t <= U[k+1]`, clamped to
/// the valid B-spline range `[d, n_ctrl - 1]`. `t == domain_max` maps
/// to the last interior span so endpoint clamping evaluates `S(t_end)
/// = P_{n−1}`.
#[inline]
pub(crate) fn find_span(t: f64, d: usize, n_ctrl: usize) -> usize {
    let domain_max = (n_ctrl - d) as f64;
    if t >= domain_max {
        return n_ctrl - 1;
    }
    if t <= 0.0 {
        return d;
    }
    let interior = t.floor() as usize;
    (interior + d).min(n_ctrl - 1)
}

/// Evaluate the clamped uniform-knot B-spline at parameter `t` via
/// de Boor's algorithm. Caller guarantees `ctrl.len() >= degree + 1`.
pub(crate) fn de_boor(ctrl: &[Point], degree: usize, t: f64) -> Point {
    let n = ctrl.len();
    let k = find_span(t, degree, n);
    let mut working: Vec<Point> = (0..=degree).map(|i| ctrl[k - degree + i]).collect();
    for r in 1..=degree {
        for i in (r..=degree).rev() {
            // Knot indices for the de Boor recursion (NURBS Book
            // §2.3): denominator is `U[j + d − r + 1] − U[j]`, where
            // `j = k − d + i`. The `d − r + 1` offset shrinks as the
            // recursion level `r` grows — at level `r` we're
            // combining degree-(d − r) basis pieces, so the support
            // interval is `d − r + 1` knots wide.
            let j = k - degree + i;
            let kn_lo = knot(j, degree, n);
            let kn_hi = knot(j + degree - r + 1, degree, n);
            let denom = kn_hi - kn_lo;
            let alpha = if denom > 0.0 {
                (t - kn_lo) / denom
            } else {
                0.0
            };
            let p_im1 = working[i - 1];
            let p_i = working[i];
            working[i] = Point::new(
                (1.0 - alpha) * p_im1.x + alpha * p_i.x,
                (1.0 - alpha) * p_im1.y + alpha * p_i.y,
            );
        }
    }
    working[degree]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }

    fn approx(a: Point, b: Point, tol: f64) -> bool {
        (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
    }

    /// The cubic Bezier `de Casteljau` result, computed independently of
    /// the de Boor path under test.
    fn bezier3(p: [Point; 4], t: f64) -> Point {
        let u = 1.0 - t;
        let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        Point::new(
            b0 * p[0].x + b1 * p[1].x + b2 * p[2].x + b3 * p[3].x,
            b0 * p[0].y + b1 * p[1].y + b2 * p[2].y + b3 * p[3].y,
        )
    }

    #[test]
    fn de_boor_reproduces_a_cubic_bezier() {
        // A clamped uniform B-spline with exactly `degree + 1` control
        // points has no interior knots, so it *is* the Bezier over the
        // same points. Any error in the recursion's knot indices shows
        // up as a divergence away from the endpoints.
        let ctrl = [pt(0.0, 0.0), pt(1.0, 3.0), pt(4.0, 3.0), pt(5.0, 0.0)];
        for i in 0..=20 {
            let t = i as f64 / 20.0;
            let got = de_boor(&ctrl, 3, t);
            let want = bezier3(ctrl, t);
            assert!(
                approx(got, want, 1e-9),
                "t = {t}: de Boor {got:?} vs Bezier {want:?}"
            );
        }
    }

    #[test]
    fn periodic_spline_anchors_integer_parameters_to_control_points() {
        // Row positions double as lerp indices downstream, so integer
        // `t` must evaluate nearest control point `t`. An asymmetric
        // polygon makes a shifted anchor visible: the nearest control
        // point to the sample at `t = j` is `ctrl[j]`.
        let ctrl = [
            pt(0.0, 0.0),
            pt(10.0, 0.0),
            pt(12.0, 3.0),
            pt(10.0, 10.0),
            pt(0.0, 8.0),
        ];
        for degree in 1..=3 {
            for j in 0..ctrl.len() {
                let p = de_boor_periodic(&ctrl, degree, j as f64);
                let nearest = (0..ctrl.len())
                    .min_by(|&a, &b| {
                        let da = (ctrl[a].x - p.x).hypot(ctrl[a].y - p.y);
                        let db = (ctrl[b].x - p.x).hypot(ctrl[b].y - p.y);
                        da.partial_cmp(&db).unwrap()
                    })
                    .unwrap();
                assert_eq!(nearest, j, "degree {degree}, t = {j}: {p:?}");
            }
        }
    }

    #[test]
    fn clamped_spline_interpolates_its_end_control_points() {
        // The clamping is the whole reason the first and last control
        // points sit on the curve; interior ones only pull toward it.
        let ctrl = [
            pt(0.0, 0.0),
            pt(1.0, 5.0),
            pt(2.0, -5.0),
            pt(3.0, 5.0),
            pt(4.0, 0.0),
        ];
        for degree in 1..=3 {
            let domain_max = (ctrl.len() - degree) as f64;
            assert!(
                approx(de_boor(&ctrl, degree, 0.0), ctrl[0], 1e-12),
                "degree {degree} start"
            );
            assert!(
                approx(
                    de_boor(&ctrl, degree, domain_max),
                    ctrl[ctrl.len() - 1],
                    1e-12
                ),
                "degree {degree} end"
            );
        }
    }

    #[test]
    fn degree_one_spline_is_the_control_polygon() {
        // Degree 1 has no smoothing to do, so every sample must land on
        // the straight segment between two control points.
        let ctrl = [pt(0.0, 0.0), pt(10.0, 0.0), pt(10.0, 10.0)];
        let mid_first = de_boor(&ctrl, 1, 0.5);
        assert!(approx(mid_first, pt(5.0, 0.0), 1e-12), "{mid_first:?}");
        let mid_second = de_boor(&ctrl, 1, 1.5);
        assert!(approx(mid_second, pt(10.0, 5.0), 1e-12), "{mid_second:?}");
    }

    #[test]
    fn knot_vector_is_clamped_uniform() {
        // `[0]*(d+1) ++ [1 .. n-d-1] ++ [n-d]*(d+1)`.
        let (d, n) = (3usize, 7usize);
        let domain_max = (n - d) as f64;
        for j in 0..=d {
            assert_eq!(knot(j, d, n), 0.0, "leading knot {j}");
        }
        for j in n..=n + d {
            assert_eq!(knot(j, d, n), domain_max, "trailing knot {j}");
        }
        // Interior knots step by one.
        for i in 1..=(n - d - 1) {
            assert_eq!(knot(d + i, d, n), i as f64, "interior knot {i}");
        }
    }

    #[test]
    fn find_span_stays_inside_the_valid_range() {
        let (d, n) = (3usize, 7usize);
        let domain_max = (n - d) as f64;
        // Below and at the start clamp to the first evaluable span.
        assert_eq!(find_span(-1.0, d, n), d);
        assert_eq!(find_span(0.0, d, n), d);
        // At and beyond the end clamp to the last, so endpoint
        // evaluation returns the final control point.
        assert_eq!(find_span(domain_max, d, n), n - 1);
        assert_eq!(find_span(domain_max + 5.0, d, n), n - 1);
        // Interior parameters land in a span containing them.
        for i in 0..(n - d) {
            let t = i as f64 + 0.5;
            let k = find_span(t, d, n);
            assert!(
                (d..=n - 1).contains(&k),
                "t = {t} gave span {k}, outside {d}..={}",
                n - 1
            );
            assert!(
                knot(k, d, n) <= t && t <= knot(k + 1, d, n),
                "span {k} does not bracket t = {t}"
            );
        }
    }

    #[test]
    fn periodic_spline_closes_on_itself() {
        // The lap ends where it begins: t = n revisits t = 0.
        let ctrl = [pt(0.0, 0.0), pt(4.0, 3.0), pt(8.0, 0.0), pt(4.0, -3.0)];
        for degree in 1..=3 {
            let start = de_boor_periodic(&ctrl, degree, 0.0);
            let end = de_boor_periodic(&ctrl, degree, ctrl.len() as f64);
            assert!(
                approx(start, end, 1e-9),
                "degree {degree}: {start:?} vs {end:?}"
            );
        }
    }

    #[test]
    fn periodic_degree_one_is_the_closed_control_polygon() {
        // Degree 1 connects control points straight, wrapping around:
        // the midpoints of the wrap edge and a regular edge are exact.
        let ctrl = [pt(0.0, 0.0), pt(4.0, 0.0), pt(2.0, 4.0)];
        // t ∈ [0, 1] spans ctrl[0] → ctrl[1]; t ∈ [2, 3] wraps
        // ctrl[2] → ctrl[0].
        assert!(approx(de_boor_periodic(&ctrl, 1, 0.5), pt(2.0, 0.0), 1e-12));
        assert!(approx(de_boor_periodic(&ctrl, 1, 2.5), pt(1.0, 2.0), 1e-12));
    }

    #[test]
    fn degree_is_capped_by_the_control_point_count() {
        // Fewer control points than `degree + 1` would index past the
        // knot vector; callers clamp, and the clamped result still has
        // to interpolate both ends.
        let ctrl = [pt(0.0, 0.0), pt(2.0, 4.0)];
        let effective = 1usize;
        assert!(approx(de_boor(&ctrl, effective, 0.0), ctrl[0], 1e-12));
        assert!(approx(de_boor(&ctrl, effective, 1.0), ctrl[1], 1e-12));
    }
}
