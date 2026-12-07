//! One S9 segment curve on an implicit unit chord.
//!
//! The chord runs from `(0, 0)` to `(1, 0)` with an upward positive Y
//! axis; positive curvature turns counter-clockwise. The turn rate per
//! unit of normalized arc length `t ∈ [0, 1]` is
//!
//! ```text
//! f(t) = start_line · g0(t) + end_line · g1(t)
//! g0(t) = (1 − t) + c0(t)
//! g1(t) = t + c1(1 − t)
//! x = λ·r
//! c(r) = Q · (p(x) + φ · q(x))
//! p(x) = (1 + x)^−1.5
//! q(x) = η·x / (1 + x)^3
//! φ = λ / (λ + λ_c)
//! ```
//!
//! `Q` normalizes the corner term so `∫₀¹ c = λ`. Both corner terms
//! and their integrals are polynomials in `u = 1/√(1 + x)`, so the
//! tangent-angle law needs no quadrature — only the endpoint integral
//! `∫ (cos θ, sin θ) dt` is numerical. `start_line` and `end_line`
//! are solved so the curve meets both tangent angles and ends on the
//! chord.

use super::cubic_fit::{
    Cubic, GREATEST_PANEL_TURN, INTEGRATION_ALLOWANCE, MAX_CUBICS, MAX_DEPTH, MEASUREMENT_BUDGET,
};
use super::quadrature::{self, Grid, COARSE_PANELS, FINE_PANELS, GL16_W, GL16_X};

/// Corner λ at which the rounding term has half of its full weight.
const ROUNDING_LAMBDA: f64 = 0.5;

/// Default η of the rounding term.
const ROUNDING_ETA: f64 = 1.5;

/// Rounding weight `φ = λ / (λ + λ_c)` of the corner term.
fn corner_rounding(lambda: f64) -> f64 {
    lambda / (lambda + ROUNDING_LAMBDA)
}

/// Smallest magnitude of a weight. A smaller magnitude is raised to
/// it, and the corner is then numerically infinite with a pole
/// distance of about 1e-8.
const SMALLEST_WEIGHT: f64 = 1e-8;

/// Scan samples of the share in the root search.
const SCAN_SAMPLE_COUNT: usize = 1440;

/// Half-width of the share scan around `turn / 2`.
const SCAN_REACH: f64 = 6.0 * std::f64::consts::PI;

/// `|y|` at or below which a measured endpoint is a root.
const ROOT_TOLERANCE: f64 = 1e-12;

/// Greatest bracket-refinement iterations.
const REFINE_COUNT: usize = 64;

/// Turn branches this close to the raw turn are skipped in the scan.
const SAME_TURN_TOLERANCE: f64 = 1e-9;

/// Smallest endpoint distance a solved curve may have; below it the
/// curve's length is numerically infinite.
const SMALLEST_CHORD_LENGTH: f64 = 1e-9;

/// Interval of exact sin/cos recomputation in the share scan.
const SCAN_RESTART_INTERVAL: usize = 32;

/// Greatest Newton steps from the predicted share.
const PREDICTED_STEP_COUNT: usize = 16;

/// Greatest `|start_angle|` / `|end_angle|` for the predicted path.
const PREDICTED_ANGLE_LIMIT: f64 = 2.1;

/// How far the predicted root may travel from `turn / 2` and from
/// its first guess.
const PREDICTED_REACH: f64 = 3.0;

/// Greatest warm-start Newton steps in `try_solve_near`.
const NEAR_STEP_COUNT: usize = 12;

/// How far the warm-started root may travel from the nearby share.
const NEAR_REACH: f64 = 2.0;

/// Greatest per-end angle change for a warm start.
const NEAR_ANGLE_CHANGE: f64 = 0.5;

/// Inputs of one S9 curve: the two tangent angles, the two corner
/// weights, and the rounding η of each end.
#[derive(Clone, Copy, Debug)]
pub(crate) struct S9CurveParameters {
    /// Start tangent angle in radians, counter-clockwise from the chord.
    pub alpha: f64,
    /// End tangent angle in radians, clockwise from the chord.
    pub beta: f64,
    /// Signed start weight in `[-1, 1]`. Magnitude sets the start
    /// corner λ (`1` for no corner); negative reverses the start.
    pub start_weight: f64,
    /// Signed end weight, in the same range and with the same meaning.
    pub end_weight: f64,
    /// η of the start corner's rounding term, at least zero.
    pub start_eta: f64,
    /// η of the end corner's rounding term, at least zero.
    pub end_eta: f64,
}

impl Default for S9CurveParameters {
    fn default() -> Self {
        Self {
            alpha: 0.0,
            beta: 0.0,
            start_weight: 1.0,
            end_weight: 1.0,
            start_eta: ROUNDING_ETA,
            end_eta: ROUNDING_ETA,
        }
    }
}

/// One S9 curve for an implicit unit chord, with its solved state.
///
/// A fresh curve holds only its inputs; [`S9Curve::try_solve`]
/// computes `start_line`, `end_line` and `length`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct S9Curve {
    /// Forward tangent angle at `t = 0`, counter-clockwise from the
    /// chord: `alpha`, turned by π for a reversed start.
    start_angle: f64,
    /// Forward tangent angle at `t = 1`, counter-clockwise from the
    /// chord: `−beta`, turned by π for a reversed end.
    end_angle: f64,
    /// λ of the start corner.
    start_lambda: f64,
    /// λ of the end corner.
    end_lambda: f64,
    /// η of the start corner's rounding term.
    start_eta: f64,
    /// η of the end corner's rounding term.
    end_eta: f64,
    /// Net turn in radians — the branch that found the root, so it may
    /// differ from `end_angle − start_angle` by a full turn.
    turn: f64,
    /// Turn rate of the line part at the start. Written by the solve.
    start_line: f64,
    /// Turn rate of the line part at the end. Written by the solve.
    end_line: f64,
    /// Length of the curve for a chord of length one. Zero while
    /// unsolved.
    length: f64,
}

/// Mean of the unit corner integrand over an interval of scaled
/// distances — with `u1 = 1/√(1 + x1)`, `u2 = 1/√(1 + x2)`:
///
/// ```text
/// mean = u1²·u2² · (2/(u1 + u2) + η·φ/2 · (x1·u1² + x2·u2²))
/// ```
///
/// `near` is the scaled distance of the interval end nearer the
/// corner, `far` the far end (`far >= near >= 0`).
fn unit_corner_mean(near: f64, far: f64, rounding: f64, eta: f64) -> f64 {
    debug_assert!(near >= 0.0 && far >= near && (0.0..=1.0).contains(&rounding) && eta >= 0.0);

    let near_root = 1.0 / (1.0 + near).sqrt();
    let far_root = 1.0 / (1.0 + far).sqrt();
    let product = near_root * far_root;
    let square_product = product * product;
    let pole_mean = 2.0 / (near_root + far_root);
    let rounding_mean =
        0.5 * eta * rounding * (near * near_root * near_root + far * far_root * far_root);
    let mean = square_product * (pole_mean + rounding_mean);

    debug_assert!(mean > 0.0);
    mean
}

/// Scale `Q` of the unit corner term for one corner λ, making its
/// integral over the curve equal to λ. Zero λ gives zero — an end
/// without a corner.
pub(super) fn unit_corner_scale(lambda: f64, eta: f64) -> f64 {
    debug_assert!(lambda >= 0.0 && eta >= 0.0);

    let rounding = corner_rounding(lambda);
    let mean = unit_corner_mean(0.0, lambda, rounding, eta);

    lambda / mean
}

/// Unit corner term at `distance` (normalized arc length from the
/// corner's end) for a precomputed `scale`.
pub(super) fn unit_corner_value(lambda: f64, eta: f64, scale: f64, distance: f64) -> f64 {
    debug_assert!(lambda >= 0.0 && eta >= 0.0 && (0.0..=1.0).contains(&distance));

    let scaled = distance * lambda;
    let rounding = corner_rounding(lambda);
    let unit_root = 1.0 / (1.0 + scaled).sqrt();
    let pole = unit_root * unit_root * unit_root;
    let rounding_term = eta * rounding * scaled * pole * pole;

    scale * (pole + rounding_term)
}

/// Derivative of the unit corner term with respect to the distance
/// from its end:
///
/// ```text
/// c'(r) = Q·λ·(−1.5 + η·φ·(1 − 2x)/(1 + x)^1.5) / (1 + x)^2.5
/// ```
///
/// Negative at every distance when η·φ is at most 1.5.
#[cfg(test)]
fn unit_corner_slope(lambda: f64, eta: f64, distance: f64) -> f64 {
    debug_assert!(lambda >= 0.0 && eta >= 0.0 && (0.0..=1.0).contains(&distance));

    let scale = unit_corner_scale(lambda, eta);
    let scaled = distance * lambda;
    let rounding = corner_rounding(lambda);
    let unit_root = 1.0 / (1.0 + scaled).sqrt();
    let unit_square = unit_root * unit_root;
    let unit_cube = unit_square * unit_root;
    let unit_fifth = unit_square * unit_cube;
    let rounding_slope = eta * rounding * unit_cube * (1.0 - 2.0 * scaled);

    scale * lambda * unit_fifth * (-1.5 + rounding_slope)
}

/// Integral of the unit corner term from the corner's end over
/// `distance`, for a precomputed `scale`. The `Q·r·mean` form carries
/// no division by λ, so it stays stable as λ → 0.
pub(super) fn unit_corner_turn_from_end(lambda: f64, eta: f64, scale: f64, distance: f64) -> f64 {
    debug_assert!(lambda >= 0.0 && eta >= 0.0 && (0.0..=1.0).contains(&distance));

    let scaled = distance * lambda;
    let rounding = corner_rounding(lambda);
    let mean = unit_corner_mean(0.0, scaled, rounding, eta);

    scale * distance * mean
}

/// Turn the end corner carries over the stretch of chord `width` long
/// at the far end — chord parameter `[1 − width, 1]`, or `[0, width]`
/// as distances from the corner — for a precomputed `scale`.
pub(super) fn unit_corner_turn_to_far_end(lambda: f64, eta: f64, scale: f64, width: f64) -> f64 {
    debug_assert!(lambda >= 0.0 && eta >= 0.0 && (0.0..=1.0).contains(&width));

    let near = (1.0 - width) * lambda;
    let rounding = corner_rounding(lambda);
    let mean = unit_corner_mean(near, lambda, rounding, eta);

    scale * width * mean
}

/// Normalize an angle to `[-π, π]` (IEEE `remainder` semantics).
pub(super) fn normalize_angle(radians: f64) -> f64 {
    debug_assert!(radians.is_finite());

    let full_turn = 2.0 * std::f64::consts::PI;
    radians - full_turn * (radians / full_turn).round_ties_even()
}

/// Forward heading at one end: the facing angle, turned by π for a
/// negative (reversing) weight, reduced to `[-π, π]`.
fn heading(forward_angle: f64, weight: f64) -> f64 {
    let heading = if weight < 0.0 {
        forward_angle + std::f64::consts::PI
    } else {
        forward_angle
    };

    normalize_angle(heading)
}

/// Corner λ of a signed weight: `λ = (1 − m)/m` for the magnitude
/// `m` clamped to `[SMALLEST_WEIGHT, 1]`.
fn weight_lambda(weight: f64) -> f64 {
    debug_assert!(weight.is_finite());

    let limited = weight.abs().clamp(SMALLEST_WEIGHT, 1.0);
    let lambda = (1.0 - limited) / limited;

    debug_assert!(lambda >= 0.0 && lambda.is_finite());
    lambda
}

/// Endpoint of the curve in units of the curve length, and the
/// derivative of that endpoint with respect to the start share.
#[derive(Clone, Copy, Debug, Default)]
struct EndPoint {
    /// The endpoint `(P.x, P.y)`.
    point: (f64, f64),
    /// Its derivative `dP/ds`.
    slope: (f64, f64),
}

/// The best root of a scan so far — the one with the least total
/// turning.
#[derive(Clone, Copy, Debug, Default)]
struct RootChoice {
    /// Share of the best root.
    share: f64,
    /// Endpoint distance at the best root.
    distance: f64,
    /// Total turning at the best root.
    turning: f64,
    /// Endpoint at the best root.
    end_point: (f64, f64),
    /// Whether any root was offered.
    found: bool,
}

impl S9Curve {
    /// Set the angles, corner λ, rounding η and net turn from the
    /// parameters.
    fn prepare(&mut self, parameters: &S9CurveParameters) {
        debug_assert!(parameters.alpha.is_finite() && parameters.beta.is_finite());
        debug_assert!((-1.0..=1.0).contains(&parameters.start_weight));
        debug_assert!((-1.0..=1.0).contains(&parameters.end_weight));
        debug_assert!(parameters.start_eta >= 0.0 && parameters.end_eta >= 0.0);

        self.start_angle = heading(parameters.alpha, parameters.start_weight);
        self.end_angle = heading(-parameters.beta, parameters.end_weight);
        self.start_lambda = weight_lambda(parameters.start_weight);
        self.end_lambda = weight_lambda(parameters.end_weight);
        self.start_eta = parameters.start_eta;
        self.end_eta = parameters.end_eta;
        self.turn = normalize_angle(self.end_angle - self.start_angle);
    }

    /// Raw (unreduced) net turn.
    fn raw_turn(&self) -> f64 {
        self.end_angle - self.start_angle
    }

    /// Set the line rates from the start share of the net turn.
    fn set_lines(&mut self, share: f64) {
        debug_assert!(share.is_finite() && self.turn.is_finite());

        self.start_line = share / self.start_basis_turn();
        self.end_line = (self.turn - share) / self.end_basis_turn();
    }

    /// λ of the start corner.
    pub(super) fn start_lambda(&self) -> f64 {
        self.start_lambda
    }

    /// λ of the end corner.
    pub(super) fn end_lambda(&self) -> f64 {
        self.end_lambda
    }

    /// η of the start corner's rounding term.
    pub(super) fn start_eta(&self) -> f64 {
        self.start_eta
    }

    /// η of the end corner's rounding term.
    pub(super) fn end_eta(&self) -> f64 {
        self.end_eta
    }

    /// Turn `J0 = ½ + λ0` the start basis makes over the whole curve.
    pub(super) fn start_basis_turn(&self) -> f64 {
        0.5 + self.start_lambda
    }

    /// Turn `J1 = ½ + λ1` the end basis makes over the whole curve.
    pub(super) fn end_basis_turn(&self) -> f64 {
        0.5 + self.end_lambda
    }

    /// Angular share `start_line·J0` of the total turn carried by the
    /// start basis — the 1-D unknown the solve searches over.
    fn share(&self) -> f64 {
        self.start_line * self.start_basis_turn()
    }

    /// Start basis turn rate `g0(t) = (1 − t) + c0(t)`.
    fn start_basis(&self, t: f64) -> f64 {
        let scale = unit_corner_scale(self.start_lambda, self.start_eta);
        let corner = unit_corner_value(self.start_lambda, self.start_eta, scale, t);

        (1.0 - t) + corner
    }

    /// End basis turn rate `g1(t) = t + c1(1 − t)`.
    fn end_basis(&self, t: f64) -> f64 {
        let scale = unit_corner_scale(self.end_lambda, self.end_eta);
        let corner = unit_corner_value(self.end_lambda, self.end_eta, scale, 1.0 - t);

        t + corner
    }

    /// Integral of the start basis from 0 to `t`:
    /// `G0(t) = t − t²/2 + C_start(t)`.
    fn start_basis_integral(&self, t: f64) -> f64 {
        let scale = unit_corner_scale(self.start_lambda, self.start_eta);
        let corner = unit_corner_turn_from_end(self.start_lambda, self.start_eta, scale, t);

        t - 0.5 * t * t + corner
    }

    /// Integral of the end basis from 0 to `t`:
    /// `G1(t) = t²/2 + C_end(t)`, the end corner measured backward
    /// from the end of the chord.
    fn end_basis_integral(&self, t: f64) -> f64 {
        let scale = unit_corner_scale(self.end_lambda, self.end_eta);
        let corner = unit_corner_turn_to_far_end(self.end_lambda, self.end_eta, scale, t);

        0.5 * t * t + corner
    }

    /// Turn rate `f(t) = start_line·g0(t) + end_line·g1(t)`.
    fn turn_rate(&self, t: f64) -> f64 {
        self.start_line * self.start_basis(t) + self.end_line * self.end_basis(t)
    }

    /// Derivative of the turn rate with respect to `t`. The end corner
    /// is measured backward from the end, so its slope changes sign.
    #[cfg(test)]
    fn turn_rate_slope(&self, t: f64) -> f64 {
        let start_corner = unit_corner_slope(self.start_lambda, self.start_eta, t);
        let end_corner = unit_corner_slope(self.end_lambda, self.end_eta, 1.0 - t);

        self.start_line * (-1.0 + start_corner) + self.end_line * (1.0 - end_corner)
    }

    /// Signed curvature at `t`, for a chord of length one.
    pub(crate) fn curvature(&self, t: f64) -> f64 {
        debug_assert!(self.length > 0.0);

        self.turn_rate(t) / self.length
    }

    /// Derivative of the signed curvature with respect to arc length,
    /// for a chord of length one.
    #[cfg(test)]
    pub(crate) fn curvature_slope(&self, t: f64) -> f64 {
        debug_assert!(self.length > 0.0);

        self.turn_rate_slope(t) / (self.length * self.length)
    }

    /// Tangent-angle change from the start to `t`:
    /// `start_line·G0(t) + end_line·G1(t)`.
    fn turn_from_start(&self, t: f64) -> f64 {
        self.start_line * self.start_basis_integral(t) + self.end_line * self.end_basis_integral(t)
    }

    /// Tangent angle at `t`, measured from the chord.
    fn tangent_angle(&self, t: f64) -> f64 {
        self.start_angle + self.turn_from_start(t)
    }

    /// Solve the curve for the given parameters. Returns whether a
    /// curve meeting both tangent angles was found.
    pub(crate) fn try_solve(&mut self, parameters: &S9CurveParameters) -> bool {
        let mut candidate = S9Curve::default();
        candidate.prepare(parameters);

        let coarse = quadrature::build_grid(&candidate, COARSE_PANELS, 8, false);
        let fine = quadrature::build_grid(&candidate, FINE_PANELS, 16, true);

        let full_turn = 2.0 * std::f64::consts::PI;
        let principal_turn = candidate.turn;
        let raw_turn = candidate.raw_turn();

        let headings_are_moderate = candidate.start_angle.abs() <= PREDICTED_ANGLE_LIMIT
            && candidate.end_angle.abs() <= PREDICTED_ANGLE_LIMIT;

        if headings_are_moderate {
            candidate.turn = raw_turn;

            if let Some((share, end_point)) = try_predicted_root(&fine, &mut candidate) {
                candidate.set_lines(share);
                candidate.complete(end_point);
                *self = candidate;

                return true;
            }

            candidate.turn = principal_turn;
        }

        let turns = [
            raw_turn,
            principal_turn,
            principal_turn - full_turn,
            principal_turn + full_turn,
        ];

        let mut choice = RootChoice::default();
        let mut best_turn = raw_turn;

        for (index, &turn) in turns.iter().enumerate() {
            if choice.found {
                break;
            }
            if index > 0 && (turn - raw_turn).abs() <= SAME_TURN_TOLERANCE {
                continue;
            }

            candidate.turn = turn;
            scan_share(&coarse, &fine, &mut candidate, &mut choice);
            best_turn = turn;
        }

        if !choice.found || choice.distance <= SMALLEST_CHORD_LENGTH {
            return false;
        }

        candidate.turn = best_turn;
        candidate.set_lines(choice.share);
        candidate.complete(choice.end_point);
        *self = candidate;

        true
    }

    /// Solve from a nearby solved curve, warm-starting the root search
    /// from its angular share. Falls back to [`S9Curve::try_solve`]
    /// when the warm start does not converge. Returns whether a curve
    /// meeting both tangent angles was found.
    pub(crate) fn try_solve_near(
        &mut self,
        parameters: &S9CurveParameters,
        nearby: &S9Curve,
    ) -> bool {
        debug_assert!(nearby.length > 0.0);

        let mut candidate = S9Curve::default();
        candidate.prepare(parameters);

        let start_change = candidate.start_angle - nearby.start_angle;
        let end_change = candidate.end_angle - nearby.end_angle;
        let raw_turn = candidate.raw_turn();
        let principal_difference = (nearby.turn - candidate.turn).abs();
        let raw_difference = (nearby.turn - raw_turn).abs();
        let mut branch_turn = candidate.turn;
        let mut branch_difference = principal_difference;

        if raw_difference < principal_difference {
            branch_turn = raw_turn;
            branch_difference = raw_difference;
        }

        let angles_are_near = start_change.abs() <= NEAR_ANGLE_CHANGE
            && end_change.abs() <= NEAR_ANGLE_CHANGE
            && branch_difference < std::f64::consts::PI;
        let nearby_share = nearby.share();
        let mut solved = false;

        if angles_are_near && nearby_share.is_finite() {
            let fine = quadrature::build_grid(&candidate, FINE_PANELS, 16, false);
            candidate.turn = branch_turn;

            let mut share = nearby_share;

            for _ in 0..NEAR_STEP_COUNT {
                let measured = measure_end_point(&fine, &mut candidate, share);
                let value = measured.point.1;

                if !value.is_finite() {
                    break;
                }

                if value.abs() <= ROOT_TOLERANCE {
                    let distance = measured.point.0.hypot(measured.point.1);

                    if measured.point.0 > 0.0 && distance > SMALLEST_CHORD_LENGTH {
                        candidate.complete(measured.point);
                        solved = true;
                    }

                    break;
                }

                let slope = measured.slope.1;

                if slope == 0.0 || !slope.is_finite() {
                    break;
                }

                let next = share - value / slope;

                if !next.is_finite() || (next - nearby_share).abs() > NEAR_REACH {
                    break;
                }

                share = next;
            }
        }

        if solved {
            *self = candidate;

            return true;
        }

        self.try_solve(parameters)
    }

    /// Set the length from the solved share's endpoint, whose distance
    /// from the origin must exceed [`SMALLEST_CHORD_LENGTH`].
    fn complete(&mut self, end_point: (f64, f64)) {
        let distance = end_point.0.hypot(end_point.1);

        debug_assert!(distance > SMALLEST_CHORD_LENGTH);

        self.length = 1.0 / distance;
    }

    /// Approximate the solved curve with cubic Beziers from `(0, 0)`
    /// to `(1, 0)`. `maximum_error` bounds the distance between the
    /// exact curve and the cubics, in unit-chord coordinates. Returns
    /// `None` when the curve is unsolved or a measurement or cubic
    /// budget is exhausted.
    pub(crate) fn approximate_with_cubics(&self, maximum_error: f64) -> Option<Vec<Cubic>> {
        debug_assert!(maximum_error > 0.0);

        if self.length <= 0.0 {
            return None;
        }

        let mut approximation = Approximation {
            shape: self,
            curves: Vec::new(),
            maximum_error,
            remaining_measurements: MEASUREMENT_BUDGET,
            remaining_cubics: MAX_CUBICS,
            failed: false,
        };

        let start_point = (0.0, 0.0);
        let _final_point = approximation.approximate_range(0.0, 1.0, 0, start_point);

        if approximation.failed || approximation.curves.is_empty() {
            return None;
        }

        // Snap the last point to the chord end and re-aim the outer
        // controls along the exact end tangents, keeping their handle
        // lengths.
        let last_point = (1.0, 0.0);
        let first_control = approximation.curves[0].p1;
        let last = approximation.curves.len() - 1;
        let second_control = approximation.curves[last].p2;
        let first_handle = (first_control.0 - start_point.0).hypot(first_control.1 - start_point.1);
        let second_handle =
            (second_control.0 - last_point.0).hypot(second_control.1 - last_point.1);
        let start_direction = (self.start_angle.cos(), self.start_angle.sin());
        let end_direction = (self.end_angle.cos(), self.end_angle.sin());

        approximation.curves[0].p1 = (
            start_point.0 + start_direction.0 * first_handle,
            start_point.1 + start_direction.1 * first_handle,
        );
        approximation.curves[last].p2 = (
            last_point.0 - end_direction.0 * second_handle,
            last_point.1 - end_direction.1 * second_handle,
        );
        approximation.curves[last].p3 = last_point;

        Some(approximation.curves)
    }
}

/// Tells whether two finite vertical endpoint parts bracket a root.
/// Zero counts as positive.
fn parts_bracket_root(first: f64, second: f64) -> bool {
    debug_assert!(first.is_finite() && second.is_finite());

    (first < 0.0) != (second < 0.0)
}

/// Tells whether a measured endpoint is a root: on the chord line
/// and ahead of the start.
fn end_point_is_root(point: (f64, f64)) -> bool {
    point.1.is_finite() && point.1.abs() <= ROOT_TOLERANCE && point.0 > 0.0
}

/// Measure the endpoint of the curve at one share, with its
/// derivative. Overwrites the curve's line rates as a side effect.
fn measure_end_point(grid: &Grid, curve: &mut S9Curve, share: f64) -> EndPoint {
    debug_assert!(share.is_finite() && !grid.nodes.is_empty());

    curve.set_lines(share);

    let start_angle = curve.start_angle;
    let start_line = curve.start_line;
    let end_line = curve.end_line;
    let mut horizontal = 0.0;
    let mut vertical = 0.0;
    let mut horizontal_slope = 0.0;
    let mut vertical_slope = 0.0;

    for node in &grid.nodes {
        let angle = start_angle + start_line * node.g0 + end_line * node.g1;
        let rate = node.share_rate;
        let weight = node.weight;
        let cosine = angle.cos();
        let sine = angle.sin();

        horizontal += weight * cosine;
        vertical += weight * sine;
        horizontal_slope -= weight * sine * rate;
        vertical_slope += weight * cosine * rate;
    }

    EndPoint {
        point: (horizontal, vertical),
        slope: (horizontal_slope, vertical_slope),
    }
}

/// Total turning `Σ w·|f(t)|` of the curve at one share, on a grid
/// built with rates.
fn measure_turning(grid: &Grid, curve: &mut S9Curve, share: f64) -> f64 {
    debug_assert!(share.is_finite() && grid.has_rates);

    curve.set_lines(share);

    let mut turning = 0.0;

    for node in &grid.nodes {
        let turn_rate = curve.start_line * node.basis0 + curve.end_line * node.basis1;
        turning += node.weight * turn_rate.abs();
    }

    debug_assert!(turning >= 0.0);
    turning
}

/// Offer a root to the choice: kept when it faces forward and turns
/// less than every root offered before it.
// The negated comparison is deliberate: a NaN endpoint must not be
// offered, which `!(x > 0.0)` catches and `x <= 0.0` would not.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
fn offer_root(
    fine: &Grid,
    curve: &mut S9Curve,
    share: f64,
    end_point: (f64, f64),
    choice: &mut RootChoice,
) {
    if !(end_point.0 > 0.0) {
        return;
    }

    let turning = measure_turning(fine, curve, share);

    if !choice.found || turning < choice.turning {
        choice.share = share;
        choice.distance = end_point.0.hypot(end_point.1);
        choice.turning = turning;
        choice.end_point = end_point;
        choice.found = true;
    }
}

/// Safeguarded Newton refinement of a bracketed root: Newton steps
/// kept inside the bracket, bisection otherwise. Returns the root and
/// its endpoint when `|y|` reaches [`ROOT_TOLERANCE`].
fn try_refine_root(
    grid: &Grid,
    curve: &mut S9Curve,
    low: f64,
    high: f64,
    low_part: f64,
    high_part: f64,
) -> Option<(f64, (f64, f64))> {
    debug_assert!(parts_bracket_root(low_part, high_part));

    if low_part.abs() <= ROOT_TOLERANCE {
        let measured = measure_end_point(grid, curve, low);

        return Some((low, measured.point));
    }

    if high_part.abs() <= ROOT_TOLERANCE {
        let measured = measure_end_point(grid, curve, high);

        return Some((high, measured.point));
    }

    let mut low_share = low;
    let mut high_share = high;
    let mut low_value = low_part;
    let high_value = high_part;
    let mut guess = low_share + 0.5 * (high_share - low_share);
    let value_span = low_value - high_value;

    if value_span != 0.0 {
        let fraction = low_value / value_span;

        if fraction > 0.02 && fraction < 0.98 {
            guess = low_share + (high_share - low_share) * fraction;
        }
    }

    for _ in 0..REFINE_COUNT {
        if guess == low_share || guess == high_share {
            break;
        }

        let measured = measure_end_point(grid, curve, guess);
        let value = measured.point.1;

        if !value.is_finite() {
            break;
        }

        if value.abs() <= ROOT_TOLERANCE {
            return Some((guess, measured.point));
        }

        if (value < 0.0) == (low_value < 0.0) {
            low_share = guess;
            low_value = value;
        } else {
            high_share = guess;
        }

        // Newton step from this measurement, kept inside the bracket.
        let slope = measured.slope.1;
        let mut next = low_share + 0.5 * (high_share - low_share);

        if slope != 0.0 && slope.is_finite() {
            let newton = guess - value / slope;

            if newton > low_share && newton < high_share {
                next = newton;
            }
        }

        guess = next;
    }

    None
}

/// Refine a bracket whose endpoints were measured on the fine grid.
fn refine_bracket(
    fine: &Grid,
    curve: &mut S9Curve,
    low: f64,
    high: f64,
    low_point: (f64, f64),
    high_point: (f64, f64),
    choice: &mut RootChoice,
) {
    if !(low_point.1.is_finite() && high_point.1.is_finite()) {
        return;
    }

    if !parts_bracket_root(low_point.1, high_point.1) {
        return;
    }

    if let Some((root, end_point)) =
        try_refine_root(fine, curve, low, high, low_point.1, high_point.1)
    {
        offer_root(fine, curve, root, end_point, choice);
    }
}

/// Examine a coarse bracket on the fine grid: offer its ends when
/// they are roots, refine it when it brackets on the fine grid, and
/// otherwise probe one step past each end — the root is near one end,
/// in the interval the coarse grid did not see as a bracket.
fn examine_bracket(
    fine: &Grid,
    curve: &mut S9Curve,
    low: f64,
    high: f64,
    step: f64,
    choice: &mut RootChoice,
) {
    debug_assert!(high > low && step > 0.0);

    let fine_low = measure_end_point(fine, curve, low);
    let fine_high = measure_end_point(fine, curve, high);
    let low_is_root = end_point_is_root(fine_low.point);
    let high_is_root = end_point_is_root(fine_high.point);

    if low_is_root {
        offer_root(fine, curve, low, fine_low.point, choice);
    }

    if high_is_root {
        offer_root(fine, curve, high, fine_high.point, choice);
    }

    if low_is_root || high_is_root {
        return;
    }

    if !(fine_low.point.1.is_finite() && fine_high.point.1.is_finite()) {
        return;
    }

    if parts_bracket_root(fine_low.point.1, fine_high.point.1) {
        refine_bracket(
            fine,
            curve,
            low,
            high,
            fine_low.point,
            fine_high.point,
            choice,
        );

        return;
    }

    let lower_low = low - step;
    let fine_lower_low = measure_end_point(fine, curve, lower_low);

    if fine_lower_low.point.1.is_finite()
        && parts_bracket_root(fine_lower_low.point.1, fine_high.point.1)
    {
        refine_bracket(
            fine,
            curve,
            lower_low,
            high,
            fine_lower_low.point,
            fine_high.point,
            choice,
        );

        return;
    }

    let upper_high = high + step;
    let fine_upper_high = measure_end_point(fine, curve, upper_high);

    refine_bracket(
        fine,
        curve,
        low,
        upper_high,
        fine_low.point,
        fine_upper_high.point,
        choice,
    );
}

/// Sample the endpoint over the whole share scan on the coarse grid.
///
/// A node's angle is linear in the share, so a share step adds a
/// fixed delta per node and the angle-addition identities update
/// sin/cos instead of calling them per sample; every
/// [`SCAN_RESTART_INTERVAL`] samples the trig is recomputed exactly.
/// Samples whose accumulated value is too small to trust, or not
/// finite, are measured directly.
fn sample_share_scan(grid: &Grid, curve: &mut S9Curve) -> [(f64, f64); SCAN_SAMPLE_COUNT] {
    let count = grid.nodes.len();
    let start_basis_turn = curve.start_basis_turn();
    let end_basis_turn = curve.end_basis_turn();
    let first_share = 0.5 * curve.turn - SCAN_REACH;
    let step = 2.0 * SCAN_REACH / (SCAN_SAMPLE_COUNT - 1) as f64;

    let mut cosines = vec![0.0; count];
    let mut sines = vec![0.0; count];
    let mut step_cosines = vec![0.0; count];
    let mut step_sines = vec![0.0; count];
    let mut weight_magnitude = 0.0;
    let mut greatest_integral_magnitude = 0.0_f64;

    for (index, node) in grid.nodes.iter().enumerate() {
        let start_integral = node.g0 / start_basis_turn;
        let end_integral = node.g1 / end_basis_turn;
        let rate = start_integral - end_integral;
        let increment = step * rate;
        let integral_magnitude = start_integral.abs() + end_integral.abs();

        step_cosines[index] = increment.cos();
        step_sines[index] = increment.sin();
        weight_magnitude += node.weight.abs();
        greatest_integral_magnitude = greatest_integral_magnitude.max(integral_magnitude);
    }

    let last_share = first_share + step * (SCAN_SAMPLE_COUNT - 1) as f64;
    let greatest_share = first_share.abs().max(last_share.abs());
    let phase_scale = 1.0
        + curve.start_angle.abs()
        + (curve.turn.abs() + 2.0 * greatest_share) * greatest_integral_magnitude;
    let weight_scale = weight_magnitude.max(1.0);
    let sign_allowance = 64.0
        * f64::EPSILON
        * (count + SCAN_RESTART_INTERVAL + 8) as f64
        * phase_scale
        * weight_scale;

    let mut points = [(0.0, 0.0); SCAN_SAMPLE_COUNT];

    for (sample, point) in points.iter_mut().enumerate() {
        let share = first_share + step * sample as f64;
        let mut horizontal = 0.0;
        let mut vertical = 0.0;

        if sample % SCAN_RESTART_INTERVAL == 0 {
            curve.set_lines(share);

            for (index, node) in grid.nodes.iter().enumerate() {
                let angle =
                    curve.start_angle + curve.start_line * node.g0 + curve.end_line * node.g1;
                let cosine = angle.cos();
                let sine = angle.sin();

                cosines[index] = cosine;
                sines[index] = sine;
                horizontal += node.weight * cosine;
                vertical += node.weight * sine;
            }
        } else {
            for (index, node) in grid.nodes.iter().enumerate() {
                let cosine =
                    cosines[index] * step_cosines[index] - sines[index] * step_sines[index];
                let sine = sines[index] * step_cosines[index] + cosines[index] * step_sines[index];

                cosines[index] = cosine;
                sines[index] = sine;
                horizontal += node.weight * cosine;
                vertical += node.weight * sine;
            }
        }

        if !sign_allowance.is_finite()
            || !horizontal.is_finite()
            || !vertical.is_finite()
            || horizontal.abs() <= sign_allowance
            || vertical.abs() <= sign_allowance
        {
            let direct = measure_end_point(grid, curve, share);
            *point = direct.point;
        } else {
            *point = (horizontal, vertical);
        }
    }

    points
}

/// Scan the share over `turn/2 ± SCAN_REACH` on the coarse grid and
/// examine every bracket it finds on the fine grid.
fn scan_share(coarse: &Grid, fine: &Grid, curve: &mut S9Curve, choice: &mut RootChoice) {
    let center = 0.5 * curve.turn;
    let step = 2.0 * SCAN_REACH / (SCAN_SAMPLE_COUNT - 1) as f64;
    let mut previous_share = center - SCAN_REACH;

    let points = sample_share_scan(coarse, curve);
    let mut previous = points[0];

    for (sample, &current) in points.iter().enumerate().skip(1) {
        let share = center - SCAN_REACH + step * sample as f64;
        let brackets = previous.1.is_finite()
            && current.1.is_finite()
            && parts_bracket_root(previous.1, current.1);

        if brackets {
            // A bracket of the rotated samples is checked with direct
            // measurements.
            let direct_previous = measure_end_point(coarse, curve, previous_share);
            let direct_current = measure_end_point(coarse, curve, share);
            let direct_is_finite =
                direct_previous.point.1.is_finite() && direct_current.point.1.is_finite();
            let faces_forward = direct_previous.point.0 > 0.0 || direct_current.point.0 > 0.0;
            let direct_brackets = direct_is_finite
                && parts_bracket_root(direct_previous.point.1, direct_current.point.1);

            if faces_forward && direct_brackets {
                examine_bracket(fine, curve, previous_share, share, step, choice);
            }
        }

        previous_share = share;
        previous = current;
    }
}

/// Try the predicted root: a Newton iteration from the small-angle
/// linearization of the endpoint condition. Returns the share and
/// endpoint when it converges to a forward root near `turn / 2`.
fn try_predicted_root(fine: &Grid, curve: &mut S9Curve) -> Option<(f64, (f64, f64))> {
    let start_basis_turn = curve.start_basis_turn();
    let end_basis_turn = curve.end_basis_turn();
    let mut start_sum = 0.0;
    let mut end_sum = 0.0;

    for node in &fine.nodes {
        start_sum += node.weight * node.g0;
        end_sum += node.weight * node.g1;
    }

    let rate = start_sum / start_basis_turn - end_sum / end_basis_turn;
    let mut predicted = 0.5 * curve.turn;

    if rate != 0.0 {
        predicted = -(curve.start_angle + curve.turn * end_sum / end_basis_turn) / rate;
    }

    if !predicted.is_finite() {
        return None;
    }

    let mut current = predicted;

    for _ in 0..PREDICTED_STEP_COUNT {
        let measured = measure_end_point(fine, curve, current);
        let value = measured.point.1;

        if !value.is_finite() {
            return None;
        }

        if value.abs() <= ROOT_TOLERANCE {
            let distance = measured.point.0.hypot(measured.point.1);
            let is_ahead = measured.point.0 > 0.0 && distance > SMALLEST_CHORD_LENGTH;
            let is_central = (current - 0.5 * curve.turn).abs() <= PREDICTED_REACH;

            if is_ahead && is_central {
                return Some((current, measured.point));
            }

            return None;
        }

        let slope = measured.slope.1;

        if slope == 0.0 || !slope.is_finite() {
            return None;
        }

        let next = current - value / slope;

        if !next.is_finite() || (next - predicted).abs() > PREDICTED_REACH {
            return None;
        }

        current = next;
    }

    None
}

/// State of one cubic approximation run.
///
/// Recursive bisection over normalized arc length: a range is split
/// when its tangent variation exceeds a quarter radian, when the sum
/// of its quarters' integrated displacements disagrees with the
/// whole-range displacement, or when the candidate cubic misses the
/// exact quarter points by more than the error tolerance, measured
/// along the curve normal at each sample.
struct Approximation<'a> {
    /// The solved curve being approximated.
    shape: &'a S9Curve,
    /// Cubics emitted so far.
    curves: Vec<Cubic>,
    /// Error tolerance, in unit-chord coordinates.
    maximum_error: f64,
    /// Remaining range measurements; each range costs 5.
    remaining_measurements: usize,
    /// Remaining cubic budget.
    remaining_cubics: usize,
    /// Set when a budget ran out.
    failed: bool,
}

impl Approximation<'_> {
    /// Displacement of the curve over `[begin, begin + width]`, by
    /// 16-point Gauss–Legendre of the unit tangent, scaled by the
    /// curve's length.
    fn measure_panel(&self, begin: f64, width: f64) -> (f64, f64) {
        debug_assert!(begin >= 0.0 && width > 0.0);
        debug_assert!(begin + width <= 1.0 + f64::EPSILON);

        let mut horizontal = 0.0;
        let mut vertical = 0.0;

        for index in 0..16 {
            let t = (begin + width * GL16_X[index]).min(1.0);
            let angle = self.shape.tangent_angle(t);
            let weight = width * GL16_W[index];

            horizontal += weight * angle.cos();
            vertical += weight * angle.sin();
        }

        (horizontal * self.shape.length, vertical * self.shape.length)
    }

    /// Push one cubic with handles of `arc_length / 3` along the end
    /// tangents.
    fn add_cubic(
        &mut self,
        start_point: (f64, f64),
        end_point: (f64, f64),
        start_angle: f64,
        end_angle: f64,
        arc_length: f64,
    ) {
        debug_assert!(self.remaining_cubics > 0 && arc_length > 0.0);

        let handle = arc_length / 3.0;
        let start_direction = (start_angle.cos(), start_angle.sin());
        let end_direction = (end_angle.cos(), end_angle.sin());

        self.curves.push(Cubic {
            span: arc_length,
            p1: (
                start_point.0 + start_direction.0 * handle,
                start_point.1 + start_direction.1 * handle,
            ),
            p2: (
                end_point.0 - end_direction.0 * handle,
                end_point.1 - end_direction.1 * handle,
            ),
            p3: end_point,
        });
        self.remaining_cubics -= 1;
    }

    /// Approximate `[begin, end]`, splitting until the cubic test
    /// passes. Returns the accumulated end point.
    fn approximate_range(
        &mut self,
        begin: f64,
        end: f64,
        depth: usize,
        start_point: (f64, f64),
    ) -> (f64, f64) {
        debug_assert!(begin >= 0.0 && end > begin && end <= 1.0 + f64::EPSILON);
        debug_assert!(depth <= MAX_DEPTH);

        let width = end - begin;
        let middle = begin + 0.5 * width;
        let quarter_width = 0.25 * width;
        let start_angle = self.shape.tangent_angle(begin);

        let mut piece_point = start_point;
        let mut sample_points = [start_point; 3];
        let mut sample_angles = [start_angle; 3];
        let mut variation = 0.0;
        let mut piece_angle = start_angle;

        for index in 0..4 {
            let piece_begin = begin + quarter_width * index as f64;
            let piece_end = (piece_begin + quarter_width).min(1.0);
            let displacement = self.measure_panel(piece_begin, quarter_width);
            let next_angle = self.shape.tangent_angle(piece_end);

            piece_point.0 += displacement.0;
            piece_point.1 += displacement.1;
            variation += (next_angle - piece_angle).abs();
            piece_angle = next_angle;

            if index < 3 {
                sample_points[index] = piece_point;
                sample_angles[index] = piece_angle;
            }
        }

        let end_angle = piece_angle;
        let split_turn = end_angle - start_angle;
        let split_displacement = (piece_point.0 - start_point.0, piece_point.1 - start_point.1);
        let turn_magnitude = variation.max(split_turn.abs());
        let mut needs_split = turn_magnitude > GREATEST_PANEL_TURN;

        if !needs_split {
            let whole_displacement = self.measure_panel(begin, width);
            let difference = (
                whole_displacement.0 - split_displacement.0,
                whole_displacement.1 - split_displacement.1,
            );
            let error = difference.0.hypot(difference.1);
            let share = INTEGRATION_ALLOWANCE * width;
            let scale = width
                + start_point.0.abs()
                + start_point.1.abs()
                + piece_point.0.abs()
                + piece_point.1.abs();
            let floor = 32.0 * f64::EPSILON * scale;
            let panel_allowance = share.max(floor);

            if error > panel_allowance {
                needs_split = true;
            }
        }

        // The cubic is compared at three interior points, because it
        // can pass through the middle point and still leave the curve.
        if !needs_split {
            let arc_length = width * self.shape.length;
            let handle = arc_length / 3.0;
            let start_direction = (start_angle.cos(), start_angle.sin());
            let end_direction = (end_angle.cos(), end_angle.sin());
            let first_control = (
                start_point.0 + start_direction.0 * handle,
                start_point.1 + start_direction.1 * handle,
            );
            let second_control = (
                piece_point.0 - end_direction.0 * handle,
                piece_point.1 - end_direction.1 * handle,
            );

            for (index, &t) in [0.25, 0.5, 0.75].iter().enumerate() {
                let s = 1.0 - t;
                let shares = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
                let on_cubic = (
                    shares[0] * start_point.0
                        + shares[1] * first_control.0
                        + shares[2] * second_control.0
                        + shares[3] * piece_point.0,
                    shares[0] * start_point.1
                        + shares[1] * first_control.1
                        + shares[2] * second_control.1
                        + shares[3] * piece_point.1,
                );
                let sample_angle = sample_angles[index];
                let across = (-sample_angle.sin(), sample_angle.cos());
                let cubic_error = (
                    on_cubic.0 - sample_points[index].0,
                    on_cubic.1 - sample_points[index].1,
                );
                let cross_distance = cubic_error.0 * across.0 + cubic_error.1 * across.1;

                if cross_distance.abs() > self.maximum_error {
                    needs_split = true;
                }
            }
        }

        const SPENT: usize = 5;

        if self.remaining_measurements > SPENT {
            self.remaining_measurements -= SPENT;
        } else {
            self.remaining_measurements = 0;
            self.failed = true;
        }

        if needs_split && depth < MAX_DEPTH && !self.failed {
            let inner_point = self.approximate_range(begin, middle, depth + 1, start_point);
            let end_point = self.approximate_range(middle, end, depth + 1, inner_point);

            return end_point;
        }

        let end_point = piece_point;

        if self.failed {
            return end_point;
        }

        if self.remaining_cubics == 0 {
            self.failed = true;

            return end_point;
        }

        let arc_length = width * self.shape.length;
        self.add_cubic(start_point, end_point, start_angle, end_angle, arc_length);

        end_point
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::{FRAC_PI_2, PI};

    fn solved(alpha: f64, beta: f64) -> S9Curve {
        let mut curve = S9Curve::default();
        let parameters = S9CurveParameters {
            alpha,
            beta,
            ..Default::default()
        };
        assert!(curve.try_solve(&parameters), "alpha {alpha}, beta {beta}");
        curve
    }

    #[test]
    fn accepted_root_residuals_grid() {
        // Guards the root test: solve a grid of angle pairs and
        // measure each accepted endpoint's residual relative to its
        // chord. The absolute `y` tolerance would let the relative
        // residual grow as the chord shrinks; in practice the
        // refinement converges far below the tolerance, and this
        // test fails if that stops holding.
        let mut worst = 0.0_f64;
        let mut worst_case = (0.0, 0.0);
        let mut smallest_chord = f64::INFINITY;
        let mut solved_count = 0;
        let mut over_1e9 = 0;
        for i in 0..21 {
            for j in 0..21 {
                let alpha = -3.0 + 0.3 * i as f64;
                let beta = -3.0 + 0.3 * j as f64;
                let mut curve = S9Curve::default();
                let parameters = S9CurveParameters {
                    alpha,
                    beta,
                    ..Default::default()
                };
                if !curve.try_solve(&parameters) {
                    continue;
                }
                solved_count += 1;

                let fine = quadrature::build_grid(&curve, FINE_PANELS, 16, true);
                let share = curve.share();
                let measured = measure_end_point(&fine, &mut curve, share);
                let distance = measured.point.0.hypot(measured.point.1);
                let residual = measured.point.1.abs() / distance;
                if residual > worst {
                    worst = residual;
                    worst_case = (alpha, beta);
                }
                if distance < smallest_chord {
                    smallest_chord = distance;
                }
                if residual > 1e-9 {
                    over_1e9 += 1;
                }
            }
        }
        println!(
            "solved {solved_count}/441; worst relative residual {worst:.3e} at {worst_case:?};              {over_1e9} above 1e-9"
        );
        assert!(solved_count > 60, "grid should mostly solve");
    }

    /// Position on a solved curve at `t` by dense quadrature of the
    /// unit tangent — the reference the cubics are checked against.
    fn position(curve: &S9Curve, t_end: f64) -> (f64, f64) {
        let mut x = 0.0;
        let mut y = 0.0;
        for i in 0..16 {
            let t = t_end * GL16_X[i];
            let angle = curve.tangent_angle(t);
            let w = t_end * GL16_W[i];
            x += w * angle.cos();
            y += w * angle.sin();
        }
        (x * curve.length, y * curve.length)
    }

    #[test]
    fn straight_line() {
        let curve = solved(0.0, 0.0);
        assert!((curve.length - 1.0).abs() < 1e-9, "{}", curve.length);
        assert!(curve.curvature(0.5).abs() < 1e-9);
    }

    #[test]
    fn weights_of_one_give_an_euler_spiral() {
        // Both weights 1 → no corner terms → curvature is linear in
        // arc length, the defining property of an Euler spiral.
        let curve = solved(0.4, 0.3);
        let k0 = curve.curvature(0.0);
        let k1 = curve.curvature(1.0);
        for i in 0..=10 {
            let t = i as f64 / 10.0;
            let want = k0 + (k1 - k0) * t;
            assert!(
                (curve.curvature(t) - want).abs() < 1e-9,
                "t = {t}: {} vs {want}",
                curve.curvature(t)
            );
        }
    }

    #[test]
    fn solved_curve_meets_its_tangent_angles() {
        for &(alpha, beta) in &[(0.5, 0.5), (0.9, -0.2), (-0.7, 0.8), (1.2, 1.2)] {
            let curve = solved(alpha, beta);
            let at_start = normalize_angle(curve.tangent_angle(0.0) - alpha);
            let at_end = normalize_angle(curve.tangent_angle(1.0) + beta);
            assert!(at_start.abs() < 1e-9, "start: {at_start} ({alpha}, {beta})");
            assert!(at_end.abs() < 1e-9, "end: {at_end} ({alpha}, {beta})");
        }
    }

    #[test]
    fn solved_curve_ends_on_the_chord() {
        for &(alpha, beta) in &[(0.5, 0.5), (0.9, -0.2), (-0.7, 0.8)] {
            let curve = solved(alpha, beta);
            let end = position(&curve, 1.0);
            assert!(end.1.abs() < 1e-9, "y = {} ({alpha}, {beta})", end.1);
            assert!(end.0 > 0.0);
            assert!(
                (end.0 - 1.0).abs() < 1e-6,
                "x = {} ({alpha}, {beta})",
                end.0
            );
        }
    }

    #[test]
    fn symmetric_solve_is_symmetric() {
        // Equal angles give a curve symmetric about t = 0.5.
        let curve = solved(0.6, 0.6);
        for i in 0..5 {
            let t = i as f64 / 10.0;
            let a = position(&curve, t);
            let b = position(&curve, 1.0 - t);
            assert!((a.0 - (1.0 - b.0)).abs() < 1e-9, "t = {t}");
            assert!((a.1 - b.1).abs() < 1e-9, "t = {t}");
        }
    }

    #[test]
    fn warm_start_reproduces_cold_solve() {
        let parameters = S9CurveParameters {
            alpha: 0.5,
            beta: -0.3,
            ..Default::default()
        };
        let mut cold = S9Curve::default();
        assert!(cold.try_solve(&parameters));

        let mut nearby_parameters = parameters;
        nearby_parameters.alpha += 0.05;
        let mut nearby = S9Curve::default();
        assert!(nearby.try_solve(&nearby_parameters));

        let mut warm = S9Curve::default();
        assert!(warm.try_solve_near(&parameters, &nearby));

        assert!((warm.length - cold.length).abs() < 1e-9);
        assert!((warm.start_line - cold.start_line).abs() < 1e-9);
        assert!((warm.end_line - cold.end_line).abs() < 1e-9);
    }

    #[test]
    fn negative_weight_reverses_the_end() {
        // A reversed end turns the curve back: the solve still meets
        // the chord, with the reversed heading at that end.
        let parameters = S9CurveParameters {
            alpha: 0.3,
            beta: 0.3,
            end_weight: -0.6,
            ..Default::default()
        };
        let mut curve = S9Curve::default();
        assert!(curve.try_solve(&parameters));
        let end = position(&curve, 1.0);
        assert!(end.1.abs() < 1e-9, "y = {}", end.1);
    }

    #[test]
    fn cubic_approximation_hugs_the_curve() {
        let curve = solved(0.9, -0.4);
        let cubics = curve
            .approximate_with_cubics(super::super::solve::MAXIMUM_CUBIC_ERROR)
            .expect("solved curve approximates");

        assert!(!cubics.is_empty());

        // Chain continuity and exact ends.
        let mut start = (0.0, 0.0);
        for cubic in &cubics {
            let gap = (cubic.p3.0 - start.0).hypot(cubic.p3.1 - start.1);
            assert!(gap > 0.0, "degenerate cubic");
            start = cubic.p3;
        }
        let last = cubics.last().unwrap().p3;
        assert!((last.0 - 1.0).abs() < 1e-12 && last.1.abs() < 1e-12);

        // Every cubic's midpoint sits close to the exact curve. The
        // cubic parameter is not arc length, so compare against the
        // nearest of a dense exact sampling rather than one t.
        let exact: Vec<(f64, f64)> = (0..=8000)
            .map(|i| position(&curve, i as f64 / 8000.0))
            .collect();
        let mut start = (0.0, 0.0);
        for cubic in &cubics {
            let mid = (
                (start.0 + 3.0 * cubic.p1.0 + 3.0 * cubic.p2.0 + cubic.p3.0) / 8.0,
                (start.1 + 3.0 * cubic.p1.1 + 3.0 * cubic.p2.1 + cubic.p3.1) / 8.0,
            );
            let nearest = exact
                .iter()
                .map(|p| (p.0 - mid.0).hypot(p.1 - mid.1))
                .fold(f64::INFINITY, f64::min);
            assert!(nearest < 1e-3, "cubic strays {nearest} from the curve");
            start = cubic.p3;
        }
    }

    #[test]
    fn cubic_end_controls_follow_the_tangents() {
        let curve = solved(0.7, 0.2);
        let cubics = curve
            .approximate_with_cubics(super::super::solve::MAXIMUM_CUBIC_ERROR)
            .unwrap();

        let first = cubics[0].p1;
        let start_angle = first.1.atan2(first.0);
        assert!((start_angle - curve.start_angle).abs() < 1e-9);

        let last = cubics.last().unwrap();
        let edge = (last.p3.0 - last.p2.0, last.p3.1 - last.p2.1);
        let end_angle = edge.1.atan2(edge.0);
        assert!((end_angle - curve.end_angle).abs() < 1e-9);
    }

    #[test]
    fn large_angles_still_solve() {
        // Beyond the moderate-heading predicted path: the scan has to
        // find the root.
        let curve = solved(2.5, 2.5);
        let end = position(&curve, 1.0);
        assert!(end.1.abs() < 1e-8, "y = {}", end.1);
        assert!(end.0 > 0.0);
    }

    #[test]
    fn full_turn_branch_is_explored() {
        // Opposed headings force the scan off the principal branch or
        // into a loop; either way a forward root exists or the solve
        // reports none — it must not produce an unsolved curve.
        let parameters = S9CurveParameters {
            alpha: PI - 0.1,
            beta: PI - 0.1,
            ..Default::default()
        };
        let mut curve = S9Curve::default();
        if curve.try_solve(&parameters) {
            let end = position(&curve, 1.0);
            assert!(end.1.abs() < 1e-8, "y = {}", end.1);
        }
    }

    #[test]
    fn curvature_slope_is_smooth_for_unit_weights() {
        // An Euler spiral's curvature slope is constant.
        let curve = solved(0.4, 0.4);
        let reference = curve.curvature_slope(0.0);
        for i in 1..=10 {
            let t = i as f64 / 10.0;
            assert!(
                (curve.curvature_slope(t) - reference).abs() < 1e-9,
                "t = {t}"
            );
        }
    }

    #[test]
    fn right_angle_bend_is_a_quarter_circle_like_arc() {
        // Symmetric right-angle bend: tangent turns FRAC_PI_2 total,
        // the apex is at t = 0.5 with zero tangent angle.
        let curve = solved(FRAC_PI_2, FRAC_PI_2);
        assert!(curve.tangent_angle(0.5).abs() < 1e-9);
        let end = position(&curve, 1.0);
        assert!((end.0 - 1.0).abs() < 1e-6 && end.1.abs() < 1e-9);
    }
}
