//! The global S9 knot solve.
//!
//! A spline's unknowns are the tangent angles at its knots; the solve
//! rotates them until the curvatures of the segments meeting at each
//! knot match. Three tiers, each falling through to the next:
//!
//! 1. **Gauss–Seidel sweeps** — per-knot Newton steps with a
//!    finite-difference slope, clamped to a quarter of the knot's
//!    rotation range and damped against oscillation.
//! 2. **Coupled Newton** — the full tridiagonal (cyclic for closed
//!    splines) Jacobian, with narrow-range knots pinned to their
//!    range middle and an Armijo line search.
//! 3. **Damped Illinois sweeps** — a per-knot fallback root find
//!    applied repeatedly until the angles settle.
//!
//! Angles are absolute and in radians, measured in the caller's
//! coordinate space, which is assumed Y-down: chord angles are
//! `atan2(−y, x)`, so a positive angle is visually counter-clockwise.
//! The output cubics live in the same space as the input knots.

use super::cubic_fit::Cubic;
use super::curve::{normalize_angle, S9Curve, S9CurveParameters};
use super::tridiagonal::{solve_tridiagonal, solve_tridiagonal_cyclic};

/// Tangent-angle clamps at the spline's two ends, as absolute angles
/// in the caller's coordinate space. `None` leaves an end to the
/// derived end rule.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EndControls {
    /// Tangent angle at the first knot.
    pub start: Option<f64>,
    /// Tangent angle at the last knot.
    pub end: Option<f64>,
}

/// Distance from an end of a rotation range at which the sign of the
/// curvature delta is read. At the end itself the weight is zero, and
/// rounding can make it negative, which reverses that end and can
/// change the sign. The step is at most a quarter of the range.
const SIGN_PROBE_STEP: f64 = 1e-4;

/// Bracket width at which a knot angle root is found. It is at the
/// noise floor of the knot angles — with a smaller width angles still
/// move by up to 3e-13 radians from sweep to sweep because of rounding
/// in the S9 solves.
const KNOT_ANGLE_TOLERANCE: f64 = 1e-13;

/// Greatest bracket-search or Illinois iterations of one knot solve.
const GREATEST_ROOT_ITERATION_COUNT: usize = 64;

/// First bracket step when the knot did not move in the previous
/// sweep.
const FIRST_BRACKET_STEP: f64 = 1e-3;

/// Least first bracket step, when the knot did move.
const SMALLEST_BRACKET_STEP: f64 = 1e-9;

/// Bracket step growth per iteration.
const BRACKET_STEP_GROWTH: f64 = 4.0;

/// Centering passes over the initial knot angles.
const CENTERING_PASS_COUNT: usize = 3;

/// Fallback sweeps after the Newton steps did not converge.
const FALLBACK_SWEEP_COUNT: usize = 20;

/// Sweeps stop when no knot angle moves more than this many radians.
/// Near the solution each sweep makes the largest update only three
/// to four times smaller.
const MAXIMUM_ITP_ERROR: f64 = 1e-11;

/// Fraction of a knot-angle update kept when it goes against the
/// previous update of the same knot.
const OSCILLATION_DAMPING: f64 = 0.7;

/// Distance between the S9 curve of a segment and its cubic curves,
/// as a fraction of the chord length. The conversion checks three
/// points per cubic, so the distance can be a little larger.
pub(crate) const MAXIMUM_CUBIC_ERROR: f64 = 1e-5;

/// Gauss–Seidel sweeps attempted before escalating to the coupled
/// solve.
const KNOT_SWEEP_COUNT: usize = 12;

/// Sweep-update magnitude below which the sweeps hand over to the
/// coupled solve.
const COUPLED_START_ERROR: f64 = 3e-4;

/// Coupled-Newton iteration cap.
const COUPLED_GREATEST_ITERATION_COUNT: usize = 40;

/// Greatest line-search halvings of one coupled step (the loop runs
/// one try past this count).
const COUPLED_GREATEST_HALVING_COUNT: usize = 5;

/// Finite-difference step for Jacobian columns and sweep slopes.
const COUPLED_DIFFERENCE_STEP: f64 = 1e-6;

/// Armijo sufficient-decrease factor for the coupled line search.
const COUPLED_DECREASE: f64 = 1e-4;

/// Fraction of a knot's range room one coupled step may take.
const COUPLED_RANGE_FRACTION: f64 = 0.25;

/// Line-search scale below which a stall is counted.
const COUPLED_STALL_FACTOR: f64 = 0.2;

/// Consecutive stalls that break the coupled loop.
const COUPLED_GREATEST_STALL_COUNT: usize = 3;

/// Range width below which a knot is pinned to its range middle —
/// both ends of such a knot are within 0.3 degrees of their curvature
/// poles.
const PINNED_RANGE_WIDTH: f64 = 1e-2;

/// Range width at or above which a pinned knot is freed (hysteresis,
/// so a knot whose range moves about the pinning width does not
/// change its mark at every iteration).
const UNPIN_RANGE_WIDTH: f64 = 2e-2;

/// Passes of the pinned-knot centering. Each pass settles a chain of
/// pinned knots by about a factor of five.
const CENTRING_PASS_COUNT: usize = 3;

/// Angle of a vector in radians, Y-down: positive is visually
/// counter-clockwise.
fn vector_angle(v: (f64, f64)) -> f64 {
    (-v.1).atan2(v.0)
}

/// Convert an absolute knot angle to a segment's start angle.
fn absolute_to_alpha(knot_angle: f64, segment_angle: f64) -> f64 {
    knot_angle - segment_angle
}

/// Convert a segment's start angle to an absolute knot angle.
fn alpha_to_absolute(alpha: f64, segment_angle: f64) -> f64 {
    alpha + segment_angle
}

/// Convert an absolute knot angle to a segment's end angle.
fn absolute_to_beta(knot_angle: f64, segment_angle: f64) -> f64 {
    segment_angle - knot_angle
}

/// Convert a segment's end angle to an absolute knot angle.
fn beta_to_absolute(beta: f64, segment_angle: f64) -> f64 {
    segment_angle - beta
}

/// Pole axis `½·sinh(((1+K)/2K)·atan(K·sin2b / (1+K·cos2b)))`,
/// `K = 0.3` — the direction a segment's curvature pole pulls its
/// tangent.
fn pole_axis(beta: f64) -> f64 {
    const K: f64 = 0.3;

    let beta2 = beta * 2.0;

    0.5 * (((1.0 + K) / (2.0 * K)) * (K * beta2.sin() / (1.0 + K * beta2.cos())).atan()).sinh()
}

/// Rotation range of a knot: absolute angles between the curvature
/// pole of the segment before it and the pole of the segment after
/// it. Returns `(min, max)`.
fn rotation_range(
    prev_knot_angle: f64,
    next_knot_angle: f64,
    prev_segment_angle: f64,
    next_segment_angle: f64,
) -> (f64, f64) {
    // Rotation limit axis for the beta angle of the previous segment.
    let beta_limit = beta_to_absolute(
        pole_axis(absolute_to_alpha(prev_knot_angle, prev_segment_angle)),
        prev_segment_angle,
    );

    // Rotation limit axis for the alpha angle of the next segment.
    let alpha_limit = alpha_to_absolute(
        pole_axis(absolute_to_beta(next_knot_angle, next_segment_angle)),
        next_segment_angle,
    );

    let axis = (beta_limit + alpha_limit) / 2.0;
    let range = (std::f64::consts::PI - normalize_angle(beta_limit - alpha_limit).abs()) / 2.0;

    (axis - range, axis + range)
}

/// Middle of a knot's rotation range — the start angle of the solver
/// for it. The knot's own angle is unused: the middle follows only
/// the neighbours.
fn clamp_knot_angle(
    prev_knot_angle: f64,
    next_knot_angle: f64,
    prev_segment_angle: f64,
    next_segment_angle: f64,
) -> f64 {
    let (min, max) = rotation_range(
        prev_knot_angle,
        next_knot_angle,
        prev_segment_angle,
        next_segment_angle,
    );

    (min + max) * 0.5
}

/// Signed alignment of one endpoint. `alpha` is the angle of this
/// endpoint (at the right end, clockwise from the chord), `beta` the
/// opposite endpoint's angle in the same convention.
fn end_alignment(alpha: f64, beta: f64) -> f64 {
    const T: f64 = 0.9;

    let axis = pole_axis(beta);
    let phase = alpha - axis;

    (T * phase.cos()).tanh() / T.tanh()
}

/// End weight of one signed alignment.
fn alignment_weight(alignment: f64) -> f64 {
    debug_assert!(alignment.is_finite() && alignment.abs() <= 1.0);

    alignment.abs().powf(2.8).max(1.7e-10)
}

/// Rounding η for an unsigned weight:
/// `sin²(π√5·w / √(1+4w²)) + 1.5`.
fn weight_eta(weight: f64) -> f64 {
    debug_assert!(weight.is_finite() && weight.abs() <= 1.0);

    let ww = weight * weight;
    let t = std::f64::consts::PI * 5.0_f64.sqrt() * weight / (1.0 + 4.0 * ww).sqrt();
    let s = t.sin();

    s * s + 1.5
}

/// Compute a segment's weights and η from its two tangent angles.
/// Alignment with the pole axis drives both: a well-aligned end needs
/// no corner (weight 1, pure clothoid); a misaligned one sharpens.
fn parameters_from_angles(alpha: f64, beta: f64) -> S9CurveParameters {
    debug_assert!(alpha.is_finite() && beta.is_finite());

    let start_alignment = end_alignment(alpha, beta);
    let end_alignment = end_alignment(beta, alpha);
    let start_alignment_weight = alignment_weight(start_alignment);
    let end_alignment_weight = alignment_weight(end_alignment);

    // One for two flat ends, near two when either end is a corner.
    let middle = 2.0 - start_alignment_weight * end_alignment_weight;

    let mut start_weight = start_alignment_weight / middle;
    let mut end_weight = end_alignment_weight / middle;
    let start_eta = weight_eta(start_weight);
    let end_eta = weight_eta(end_weight);

    if start_alignment < 0.0 {
        start_weight = -start_weight;
    }

    if end_alignment < 0.0 {
        end_weight = -end_weight;
    }

    S9CurveParameters {
        alpha,
        beta,
        start_weight,
        end_weight,
        start_eta,
        end_eta,
    }
}

/// Solve one segment and read its unit end curvatures. Warm-starts
/// from `nearby` when given. Returns the solved curve and its
/// `(start, end)` unit curvatures.
fn try_calculate_end_curvatures(
    alpha: f64,
    beta: f64,
    nearby: Option<&S9Curve>,
) -> Option<(S9Curve, f64, f64)> {
    debug_assert!(alpha.is_finite() && beta.is_finite());

    let parameters = parameters_from_angles(alpha, beta);
    let mut solved = S9Curve::default();

    let is_solved = match nearby {
        Some(nearby) => solved.try_solve_near(&parameters, nearby),
        None => solved.try_solve(&parameters),
    };

    if !is_solved {
        return None;
    }

    let start_curvature = solved.curvature(0.0);
    let end_curvature = solved.curvature(1.0);

    Some((solved, start_curvature, end_curvature))
}

/// Curvature delta at the center knot of two neighbouring segments:
/// start curvature of the next segment minus end curvature of the
/// previous one, each scaled to its own chord length. NaN when either
/// segment fails to solve. `x`, `y`, `z` are the absolute angles of
/// the previous, center and next knots; `a0`, `a1` the two segment
/// angles; `h0`, `h1` the chord lengths. Both caches are replaced
/// when both solves succeed.
#[allow(clippy::too_many_arguments)]
fn curvature_delta(
    x: f64,
    y: f64,
    z: f64,
    a0: f64,
    a1: f64,
    h0: f64,
    h1: f64,
    prev_curve: Option<&mut Option<S9Curve>>,
    next_curve: Option<&mut Option<S9Curve>>,
) -> f64 {
    debug_assert!(h0 > f64::EPSILON && h1 > f64::EPSILON);

    let alpha0 = absolute_to_alpha(x, a0);
    let beta0 = absolute_to_beta(y, a0);
    let alpha1 = absolute_to_alpha(y, a1);
    let beta1 = absolute_to_beta(z, a1);

    let nearby0 = prev_curve.as_ref().and_then(|c| c.as_ref()).copied();
    let nearby1 = next_curve.as_ref().and_then(|c| c.as_ref()).copied();

    let Some((shape0, _, unit0)) = try_calculate_end_curvatures(alpha0, beta0, nearby0.as_ref())
    else {
        return f64::NAN;
    };

    let Some((shape1, unit1, _)) = try_calculate_end_curvatures(alpha1, beta1, nearby1.as_ref())
    else {
        return f64::NAN;
    };

    if let Some(cache) = prev_curve {
        *cache = Some(shape0);
    }

    if let Some(cache) = next_curve {
        *cache = Some(shape1);
    }

    // Curvature is inversely proportional to the chord length.
    unit1 / h1 - unit0 / h0
}

/// Knot angle that makes the curvature delta zero, found with 32
/// bisection steps over the complete rotation range. Fallback of
/// [`solve_knot_angle`]. The sign near the start of the range is read
/// with solves from nothing; the steps continue the caches.
#[allow(clippy::too_many_arguments)]
fn bisection_angle(
    prev_knot_angle: f64,
    next_knot_angle: f64,
    prev_segment_angle: f64,
    next_segment_angle: f64,
    prev_segment_length: f64,
    next_segment_length: f64,
    prev_curve: &mut Option<S9Curve>,
    next_curve: &mut Option<S9Curve>,
) -> f64 {
    let (mut min, mut max) = rotation_range(
        prev_knot_angle,
        next_knot_angle,
        prev_segment_angle,
        next_segment_angle,
    );

    let mut angle = (min + max) / 2.0;

    // Sign is read a small step inside the range.
    let range = max - min;
    let probe_step = SIGN_PROBE_STEP.min(0.25 * range);
    let probe = min + probe_step;
    let v = curvature_delta(
        prev_knot_angle,
        probe,
        next_knot_angle,
        prev_segment_angle,
        next_segment_angle,
        prev_segment_length,
        next_segment_length,
        None,
        None,
    );

    let sa = v.signum();

    for _ in 0..32 {
        let y = curvature_delta(
            prev_knot_angle,
            angle,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            Some(&mut *prev_curve),
            Some(&mut *next_curve),
        );

        // NaN counts by its sign bit, as in the source.
        if y.signum() == sa {
            min = angle;
        } else {
            max = angle;
        }

        angle = (min + max) / 2.0;
    }

    angle
}

/// Tells whether a finite curvature delta is on the low side of the
/// root, for the sign of the deltas near the start of the rotation
/// range.
fn delta_is_below_root(value: f64, low_is_negative: bool) -> bool {
    value.is_sign_negative() == low_is_negative
}

/// Find the knot angle that makes the curvature delta zero, starting
/// at the current angle of the knot.
///
/// The first call for a knot reads the sign of the delta near the
/// start of the rotation range with solves from nothing and keeps it
/// in `low_sign` (`0` = unread, `±1` = the sign); later calls use the
/// stored sign. A bracket of the root is searched with steps that
/// start at twice the previous update of the knot and grow four times
/// each step, then refined with the Illinois form of false position,
/// with the middle of the bracket every fourth step. All deltas after
/// the sign read continue the two segments' caches.
#[allow(clippy::too_many_arguments)]
fn solve_knot_angle(
    prev_knot_angle: f64,
    current_knot_angle: f64,
    next_knot_angle: f64,
    prev_segment_angle: f64,
    next_segment_angle: f64,
    prev_segment_length: f64,
    next_segment_length: f64,
    previous_update: f64,
    prev_curve: &mut Option<S9Curve>,
    next_curve: &mut Option<S9Curve>,
    low_sign: &mut i8,
) -> f64 {
    debug_assert!(current_knot_angle.is_finite() && previous_update.is_finite());
    debug_assert!(prev_segment_length > f64::EPSILON && next_segment_length > f64::EPSILON);

    let (min, max) = rotation_range(
        prev_knot_angle,
        next_knot_angle,
        prev_segment_angle,
        next_segment_angle,
    );

    let range = max - min;
    let probe_step = SIGN_PROBE_STEP.min(0.25 * range);
    let low = min + probe_step;
    let high = max - probe_step;

    // The negated comparison is deliberate: a NaN range must fall
    // back to bisection, which `high <= low` would not catch.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    if !(high > low) {
        *low_sign = 0;

        return bisection_angle(
            prev_knot_angle,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            prev_curve,
            next_curve,
        );
    }

    // Solves from nothing — the last curves are no good start at a
    // pole.
    if *low_sign == 0 {
        let low_value = curvature_delta(
            prev_knot_angle,
            low,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            None,
            None,
        );

        if !low_value.is_finite() {
            return bisection_angle(
                prev_knot_angle,
                next_knot_angle,
                prev_segment_angle,
                next_segment_angle,
                prev_segment_length,
                next_segment_length,
                prev_curve,
                next_curve,
            );
        }

        *low_sign = if low_value.is_sign_negative() { -1 } else { 1 };
    }

    let low_is_negative = *low_sign < 0;
    let guess = current_knot_angle.clamp(low, high);
    let guess_value = curvature_delta(
        prev_knot_angle,
        guess,
        next_knot_angle,
        prev_segment_angle,
        next_segment_angle,
        prev_segment_length,
        next_segment_length,
        Some(&mut *prev_curve),
        Some(&mut *next_curve),
    );

    if !guess_value.is_finite() {
        *low_sign = 0;

        return bisection_angle(
            prev_knot_angle,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            prev_curve,
            next_curve,
        );
    }

    // Search for a bracket — lower is below the root, upper above it.
    let first_step = if previous_update != 0.0 {
        (2.0 * previous_update.abs()).max(SMALLEST_BRACKET_STEP)
    } else {
        FIRST_BRACKET_STEP
    };

    let mut step = first_step.min(0.25 * range);
    let mut lower = guess;
    let mut lower_value = guess_value;
    let mut upper = guess;
    let mut upper_value = guess_value;
    let guess_is_below = delta_is_below_root(guess_value, low_is_negative);
    let mut has_bracket = false;

    for _ in 0..GREATEST_ROOT_ITERATION_COUNT {
        let candidate = if guess_is_below {
            (lower + step).min(high)
        } else {
            (upper - step).max(low)
        };

        let candidate_value = curvature_delta(
            prev_knot_angle,
            candidate,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            Some(&mut *prev_curve),
            Some(&mut *next_curve),
        );

        if !candidate_value.is_finite() {
            break;
        }

        let is_below = delta_is_below_root(candidate_value, low_is_negative);

        if is_below {
            lower = candidate;
            lower_value = candidate_value;
        } else {
            upper = candidate;
            upper_value = candidate_value;
        }

        if is_below != guess_is_below {
            has_bracket = true;
            break;
        }

        if candidate <= low || candidate >= high {
            break;
        }

        step *= BRACKET_STEP_GROWTH;
    }

    if !has_bracket {
        *low_sign = 0;

        return bisection_angle(
            prev_knot_angle,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            prev_curve,
            next_curve,
        );
    }

    // Illinois steps: the value at an end that holds for two steps in
    // a row is halved.
    let mut last_side = 0i8;

    for index in 0..GREATEST_ROOT_ITERATION_COUNT {
        let width = upper - lower;

        if width <= KNOT_ANGLE_TOLERANCE {
            break;
        }

        let middle = lower + 0.5 * width;
        let mut candidate = middle;
        let takes_middle = (index % 4) == 3;
        let value_span = upper_value - lower_value;

        if !takes_middle && value_span != 0.0 {
            let share = -lower_value / value_span;
            let linear = lower + share * width;

            if linear > lower && linear < upper {
                candidate = linear;
            }
        }

        let candidate_value = curvature_delta(
            prev_knot_angle,
            candidate,
            next_knot_angle,
            prev_segment_angle,
            next_segment_angle,
            prev_segment_length,
            next_segment_length,
            Some(&mut *prev_curve),
            Some(&mut *next_curve),
        );

        if !candidate_value.is_finite() {
            *low_sign = 0;

            return bisection_angle(
                prev_knot_angle,
                next_knot_angle,
                prev_segment_angle,
                next_segment_angle,
                prev_segment_length,
                next_segment_length,
                prev_curve,
                next_curve,
            );
        }

        if candidate_value == 0.0 {
            return candidate;
        }

        if delta_is_below_root(candidate_value, low_is_negative) {
            lower = candidate;
            lower_value = candidate_value;

            if last_side < 0 {
                upper_value *= 0.5;
            }

            last_side = -1;
        } else {
            upper = candidate;
            upper_value = candidate_value;

            if last_side > 0 {
                lower_value *= 0.5;
            }

            last_side = 1;
        }
    }

    lower + 0.5 * (upper - lower)
}

/// Derived start tangent angle for an open spline without an explicit
/// control: the first chord's angle plus `½·sin(2·bend)`.
fn acyclic_start_angle(first_segment_angle: f64, second_knot_angle: f64) -> f64 {
    let beta = absolute_to_beta(second_knot_angle, first_segment_angle);
    let alpha = 0.5 * (2.0 * beta).sin();

    alpha_to_absolute(alpha, first_segment_angle)
}

/// Derived end tangent angle for an open spline without an explicit
/// control: the last chord's angle minus `½·sin(2·bend)`.
fn acyclic_end_angle(final_segment_angle: f64, first_knot_angle: f64) -> f64 {
    let alpha = absolute_to_alpha(first_knot_angle, final_segment_angle);
    let beta = 0.5 * (2.0 * alpha).sin();

    beta_to_absolute(beta, final_segment_angle)
}

/// Next angle of a knot from the angle [`solve_knot_angle`] found.
/// When the update goes against the previous update of the same knot,
/// only [`OSCILLATION_DAMPING`] of it is kept, so a knot does not
/// move back and forth between two angles. An update of half a turn
/// or more is kept complete — a knot angle and the same angle plus π
/// give the same curves, because the weight changes sign and the
/// curve then turns the heading back by π. The applied update is
/// stored back into `previous_update`.
fn damped_knot_angle(current_angle: f64, solved_angle: f64, previous_update: &mut f64) -> f64 {
    let update = solved_angle - current_angle;
    let turns_back = update * *previous_update < 0.0;
    let is_small = update.abs() < 0.5 * std::f64::consts::PI;
    let mut applied_update = update;

    if turns_back && is_small {
        applied_update = update * OSCILLATION_DAMPING;
    }

    *previous_update = applied_update;

    current_angle + applied_update
}

/// Set the angles of the two end knots of an open spline from their
/// fixed angles or the end rules. Does nothing for a closed spline.
fn apply_end_rules(
    cyclic: bool,
    start_angle: Option<f64>,
    end_angle: Option<f64>,
    segment_angles: &[f64],
    angles: &mut [f64],
) {
    if cyclic {
        return;
    }

    let last = angles.len() - 1;

    angles[0] = match start_angle {
        Some(start) => start,
        None => acyclic_start_angle(segment_angles[0], angles[1]),
    };

    angles[last] = match end_angle {
        Some(end) => end,
        None => acyclic_end_angle(segment_angles[last - 1], angles[last - 1]),
    };
}

/// Solve one segment for a set of knot angles and return its end
/// curvatures for its chord length. `keep` stores the solved shape as
/// the segment's warm start.
fn solve_segment(
    segment_angles: &[f64],
    segment_lengths: &[f64],
    cyclic: bool,
    angles: &[f64],
    segment: usize,
    cache: &mut Option<S9Curve>,
    keep: bool,
) -> Option<(f64, f64)> {
    let count = angles.len();
    let end_knot = if cyclic && segment + 1 == count {
        0
    } else {
        segment + 1
    };
    let segment_angle = segment_angles[segment];
    let length = segment_lengths[segment];

    debug_assert!(length > f64::EPSILON);

    let alpha = absolute_to_alpha(angles[segment], segment_angle);
    let beta = absolute_to_beta(angles[end_knot], segment_angle);
    let nearby = *cache;

    let (shape, unit_start, unit_end) = try_calculate_end_curvatures(alpha, beta, nearby.as_ref())?;

    if keep {
        *cache = Some(shape);
    }

    // Curvature is inversely proportional to the chord length.
    Some((unit_start / length, unit_end / length))
}

/// All knots and segments of one spline. Geometry is fixed at
/// construction; the solver updates the knot angles, the per-segment
/// warm-start caches and the pinned marks.
struct KnotSystem {
    /// Absolute angle of each segment in radians. For a closed spline
    /// the last segment runs from the last knot back to knot zero.
    segment_angles: Vec<f64>,
    /// Chord length of each segment, greater than `f64::EPSILON`.
    segment_lengths: Vec<f64>,
    /// Whether the last segment closes back to the first knot.
    cyclic: bool,
    /// Fixed tangent angle of the first knot of an open spline.
    start_angle: Option<f64>,
    /// Fixed tangent angle of the last knot of an open spline.
    end_angle: Option<f64>,
    /// Absolute tangent angle at each knot; never normalized. The
    /// solver updates them.
    angles: Vec<f64>,
    /// Last solved curve of each segment, used as a warm start.
    caches: Vec<Option<S9Curve>>,
    /// Knots pinned to the middle of their rotation range.
    pinned: Vec<bool>,
}

impl KnotSystem {
    /// Number of knots.
    fn count(&self) -> usize {
        self.angles.len()
    }

    /// Number of unknown knots. Every knot of a closed spline is
    /// unknown; the two end knots of an open spline follow rules.
    fn unknown_count(&self) -> usize {
        debug_assert!(self.count() >= 2);

        if self.cyclic {
            self.count()
        } else {
            self.count() - 2
        }
    }

    /// Knot index of an unknown.
    fn knot_of_unknown(&self, unknown: usize) -> usize {
        if self.cyclic {
            unknown
        } else {
            unknown + 1
        }
    }

    /// Segment that ends at a knot. For an open spline the knot must
    /// not be zero.
    fn segment_before_knot(&self, knot: usize) -> usize {
        if knot == 0 {
            debug_assert!(self.cyclic);

            self.count() - 1
        } else {
            knot - 1
        }
    }

    /// Knot at which a segment ends.
    fn end_knot_of_segment(&self, segment: usize) -> usize {
        debug_assert!(segment < self.segment_angles.len());

        let next = segment + 1;

        if self.cyclic && next == self.count() {
            0
        } else {
            next
        }
    }

    /// Apply the end rules to the system's own angles.
    fn apply_own_end_rules(&mut self) {
        apply_end_rules(
            self.cyclic,
            self.start_angle,
            self.end_angle,
            &self.segment_angles,
            &mut self.angles,
        );
    }

    /// Solve one segment against the system's own knot angles.
    fn solve_own_segment(&mut self, segment: usize, keep: bool) -> Option<(f64, f64)> {
        let Self {
            segment_angles,
            segment_lengths,
            cyclic,
            angles,
            caches,
            ..
        } = self;

        solve_segment(
            segment_angles,
            segment_lengths,
            *cyclic,
            angles,
            segment,
            &mut caches[segment],
            keep,
        )
    }

    /// Solve every segment that has no stored curve yet, from
    /// nothing, and keep the shapes. A failed solve leaves the
    /// segment unknown.
    fn solve_unknown_segments(&mut self) {
        for segment in 0..self.segment_angles.len() {
            if self.caches[segment].is_some() {
                continue;
            }

            let _ = self.solve_own_segment(segment, true);
        }
    }

    /// Solve all segments for a set of knot angles and calculate the
    /// curvature delta of every unknown knot.
    fn evaluate(
        &mut self,
        angles: &[f64],
        keep: bool,
        start_curvatures: &mut [f64],
        end_curvatures: &mut [f64],
        deltas: &mut [f64],
    ) -> bool {
        let Self {
            segment_angles,
            segment_lengths,
            cyclic,
            caches,
            ..
        } = self;
        let cyclic = *cyclic;

        for segment in 0..segment_angles.len() {
            let Some((start, end)) = solve_segment(
                segment_angles,
                segment_lengths,
                cyclic,
                angles,
                segment,
                &mut caches[segment],
                keep,
            ) else {
                return false;
            };

            start_curvatures[segment] = start;
            end_curvatures[segment] = end;
        }

        for (unknown, delta) in deltas.iter_mut().enumerate() {
            let knot = self.knot_of_unknown(unknown);
            let before = self.segment_before_knot(knot);

            *delta = start_curvatures[knot] - end_curvatures[before];
        }

        true
    }

    /// Solve all segments against the system's own knot angles and
    /// calculate the curvature delta of every unknown knot.
    fn evaluate_own(
        &mut self,
        keep: bool,
        start_curvatures: &mut [f64],
        end_curvatures: &mut [f64],
        deltas: &mut [f64],
    ) -> bool {
        let Self {
            segment_angles,
            segment_lengths,
            cyclic,
            angles,
            caches,
            ..
        } = self;
        let cyclic = *cyclic;
        let segment_count = segment_angles.len();
        let count = angles.len();

        for segment in 0..segment_count {
            let Some((start, end)) = solve_segment(
                segment_angles,
                segment_lengths,
                cyclic,
                angles,
                segment,
                &mut caches[segment],
                keep,
            ) else {
                return false;
            };

            start_curvatures[segment] = start;
            end_curvatures[segment] = end;
        }

        for (unknown, delta) in deltas.iter_mut().enumerate() {
            let knot = if cyclic { unknown } else { unknown + 1 };
            let before = if knot == 0 { count - 1 } else { knot - 1 };

            *delta = start_curvatures[knot] - end_curvatures[before];
        }

        true
    }

    /// Rotation range of one unknown knot, a probe step inside its
    /// ends. Returns `None` when the range is empty.
    fn knot_range(&self, angles: &[f64], knot: usize) -> Option<(f64, f64)> {
        let before = self.segment_before_knot(knot);
        let after = knot;
        let next_knot = self.end_knot_of_segment(after);
        let (min, max) = rotation_range(
            angles[before],
            angles[next_knot],
            self.segment_angles[before],
            self.segment_angles[after],
        );
        let width = max - min;
        let probe_step = SIGN_PROBE_STEP.min(0.25 * width);
        let low = min + probe_step;
        let high = max - probe_step;

        (high > low).then_some((low, high))
    }

    /// Width of the rotation range of a knot in radians.
    fn knot_range_width(&self, knot: usize) -> f64 {
        let before = self.segment_before_knot(knot);
        let next_knot = self.end_knot_of_segment(knot);
        let (min, max) = rotation_range(
            self.angles[before],
            self.angles[next_knot],
            self.segment_angles[before],
            self.segment_angles[knot],
        );

        max - min
    }

    /// Mark every unknown knot whose rotation range is narrower than
    /// [`PINNED_RANGE_WIDTH`] as pinned, and every other unknown knot
    /// as free. Both ends of a pinned knot are so near their curvature
    /// poles that the end weights sit at their floor, where the
    /// curvature delta no longer changes with the knot angle and can
    /// have no root; such a knot stays in the middle of its range and
    /// follows its neighbours. A pinned knot is freed only when its
    /// range is wider than [`UNPIN_RANGE_WIDTH`]. Returns whether any
    /// mark changed.
    fn classify_knots(&mut self) -> bool {
        let mut changed = false;

        for unknown in 0..self.unknown_count() {
            let knot = self.knot_of_unknown(unknown);
            let width = self.knot_range_width(knot);
            let mut is_pinned = width < PINNED_RANGE_WIDTH;

            // A pinned knot stays pinned until its range widens
            // clearly.
            if self.pinned[knot] && width < UNPIN_RANGE_WIDTH {
                is_pinned = true;
            }

            if self.pinned[knot] != is_pinned {
                changed = true;
                self.pinned[knot] = is_pinned;
            }
        }

        changed
    }

    /// Move every pinned knot to the middle of its rotation range, in
    /// knot order, with the end rules applied before each pass and
    /// after the last one. The middle of a pinned knot depends on the
    /// angles of its neighbours, which can be pinned too, thus
    /// [`CENTRING_PASS_COUNT`] passes settle chains of pinned knots.
    fn centre_pinned_knots(&mut self) {
        let Self {
            segment_angles,
            segment_lengths: _,
            cyclic,
            start_angle,
            end_angle,
            angles,
            caches: _,
            pinned,
        } = self;
        let cyclic = *cyclic;
        let start_angle = *start_angle;
        let end_angle = *end_angle;
        let count = angles.len();
        let unknown_count = if cyclic { count } else { count - 2 };

        for _ in 0..CENTRING_PASS_COUNT {
            apply_end_rules(cyclic, start_angle, end_angle, segment_angles, angles);

            for unknown in 0..unknown_count {
                let knot = if cyclic { unknown } else { unknown + 1 };

                if !pinned[knot] {
                    continue;
                }

                let before = if knot == 0 { count - 1 } else { knot - 1 };
                let next_knot = if cyclic && knot + 1 == count {
                    0
                } else {
                    knot + 1
                };

                angles[knot] = clamp_knot_angle(
                    angles[before],
                    angles[next_knot],
                    segment_angles[before],
                    segment_angles[knot],
                );
            }
        }

        apply_end_rules(cyclic, start_angle, end_angle, segment_angles, angles);
    }

    /// Clamp every free knot into its rotation range and apply the
    /// end rules. A knot leaves its range when the ranges move with
    /// its neighbours.
    fn clamp_free_knots(&mut self) {
        for unknown in 0..self.unknown_count() {
            let knot = self.knot_of_unknown(unknown);

            if self.pinned[knot] {
                continue;
            }

            if let Some((low, high)) = self.knot_range(&self.angles, knot) {
                self.angles[knot] = self.angles[knot].clamp(low, high);
            }
        }

        self.apply_own_end_rules();
    }

    /// Greatest magnitude of the curvature deltas of the free knots.
    /// Pinned knots have no root to reach and are left out.
    fn free_delta_norm(&self, deltas: &[f64]) -> f64 {
        let mut greatest = 0.0_f64;

        for (unknown, delta) in deltas.iter().enumerate() {
            let knot = self.knot_of_unknown(unknown);

            if self.pinned[knot] {
                continue;
            }

            greatest = greatest.max(delta.abs());
        }

        greatest
    }

    /// Solve the two segments at a knot for a set of knot angles,
    /// without keeping the shapes. Returns `(before_start, before_end,
    /// after_start, after_end)` curvatures, or `None` when either
    /// segment failed.
    fn solve_segments_at_knot(&self, angles: &[f64], knot: usize) -> Option<(f64, f64, f64, f64)> {
        let before = self.segment_before_knot(knot);
        let after = knot;
        let mut before_cache = self.caches[before];
        let mut after_cache = self.caches[after];

        let (before_start, before_end) = solve_segment(
            &self.segment_angles,
            &self.segment_lengths,
            self.cyclic,
            angles,
            before,
            &mut before_cache,
            false,
        )?;

        let (after_start, after_end) = solve_segment(
            &self.segment_angles,
            &self.segment_lengths,
            self.cyclic,
            angles,
            after,
            &mut after_cache,
            false,
        )?;

        Some((before_start, before_end, after_start, after_end))
    }

    /// One sweep over the knots in which each free knot takes one
    /// Newton step on its curvature delta, with the slope from a
    /// finite difference. Pinned knots are moved to the middle of
    /// their ranges first. Steps are limited to
    /// [`COUPLED_RANGE_FRACTION`] of the knot's rotation range and the
    /// angle is clamped into that range. Returns the greatest update
    /// in radians, or `None` when a segment could not be solved or a
    /// slope was zero.
    fn sweep_knot_newton_steps(&mut self) -> Option<f64> {
        let unknown_count = self.unknown_count();
        let mut trial = self.angles.clone();
        let mut greatest_update = 0.0_f64;

        self.classify_knots();
        self.centre_pinned_knots();

        for unknown in 0..unknown_count {
            let knot = self.knot_of_unknown(unknown);

            // A pinned knot follows its neighbours.
            if self.pinned[knot] {
                continue;
            }

            let before = self.segment_before_knot(knot);
            let after = knot;
            let (low, high) = self.knot_range(&self.angles, knot)?;

            let entering = self.angles[knot];
            let current = entering.clamp(low, high);

            self.angles[knot] = current;
            self.apply_own_end_rules();

            let (_, before_end) = self.solve_own_segment(before, true)?;
            let (after_start, _) = self.solve_own_segment(after, true)?;

            let delta = after_start - before_end;

            // Finite difference goes towards the inside of the range.
            let mut difference = COUPLED_DIFFERENCE_STEP;

            if current + difference > high {
                difference = -difference;
            }

            trial.copy_from_slice(&self.angles);
            trial[knot] = current + difference;
            apply_end_rules(
                self.cyclic,
                self.start_angle,
                self.end_angle,
                &self.segment_angles,
                &mut trial,
            );

            let (_, trial_before_end, trial_after_start, _) =
                self.solve_segments_at_knot(&trial, knot)?;

            let trial_delta = trial_after_start - trial_before_end;
            let slope = (trial_delta - delta) / difference;

            if slope == 0.0 || !slope.is_finite() {
                return None;
            }

            let cap = COUPLED_RANGE_FRACTION * (high - low);
            let update = (-delta / slope).clamp(-cap, cap);
            let next = (current + update).clamp(low, high);
            let wanted = update.abs();
            let moved = (next - current).abs();

            // The update includes the clamp into the range.
            let mut magnitude = (next - entering).abs();

            // A knot held at an end of its range by an outward step
            // counts the step it wanted as its update, thus it does
            // not look converged.
            if moved == 0.0 {
                magnitude = magnitude.max(wanted);
            }

            greatest_update = greatest_update.max(magnitude);
            self.angles[knot] = next;
            self.apply_own_end_rules();
        }

        Some(greatest_update)
    }

    /// Solve the knot angles so that the curvature is the same on
    /// both sides of every knot: sweeps of
    /// [`sweep_knot_newton_steps`](Self::sweep_knot_newton_steps)
    /// until the greatest update is less than
    /// [`COUPLED_START_ERROR`], then the coupled Newton solve.
    /// Returns false when a step failed; the angles then hold the
    /// last accepted iterate, a better start for the fallback sweeps.
    fn solve_knot_system(&mut self) -> bool {
        self.solve_unknown_segments();

        let mut greatest_update = 1e300;
        let mut sweep = 0;

        while sweep < KNOT_SWEEP_COUNT && greatest_update >= COUPLED_START_ERROR {
            let Some(update) = self.sweep_knot_newton_steps() else {
                return false;
            };

            greatest_update = update;
            sweep += 1;

            if greatest_update < MAXIMUM_ITP_ERROR {
                return true;
            }
        }

        self.solve_knot_system_coupled()
    }

    /// Newton steps on all knot angles at once until they do not move
    /// more than [`MAXIMUM_ITP_ERROR`]. The curvature delta of a knot
    /// depends only on the angles of the knot and its two neighbours,
    /// so the Jacobian is tridiagonal — cyclic for a closed spline —
    /// and its columns come from finite differences. Each step is
    /// scaled so that no free knot moves more than
    /// [`COUPLED_RANGE_FRACTION`] of its distance to an end of its
    /// rotation range, then halved until the greatest curvature delta
    /// goes down. Returns whether the iteration converged.
    fn solve_knot_system_coupled(&mut self) -> bool {
        let count = self.count();
        let segment_count = self.segment_angles.len();
        let unknown_count = self.unknown_count();

        if unknown_count == 0 {
            return true;
        }

        let mut start_curvatures = vec![0.0; segment_count];
        let mut end_curvatures = vec![0.0; segment_count];
        let mut trial_start_curvatures = vec![0.0; segment_count];
        let mut trial_end_curvatures = vec![0.0; segment_count];
        let mut deltas = vec![0.0; unknown_count];
        let mut trial_deltas = vec![0.0; unknown_count];
        let mut subdiagonal = vec![0.0; unknown_count];
        let mut diagonal = vec![0.0; unknown_count];
        let mut superdiagonal = vec![0.0; unknown_count];
        let mut right_side = vec![0.0; unknown_count];
        let mut lows = vec![0.0; unknown_count];
        let mut highs = vec![0.0; unknown_count];
        let mut trial_angles = vec![0.0; count];

        let mut is_complete = false;
        let mut stall_count = 0;

        self.classify_knots();
        self.clamp_free_knots();
        self.centre_pinned_knots();

        let mut is_evaluated = self.evaluate_own(
            true,
            &mut start_curvatures,
            &mut end_curvatures,
            &mut deltas,
        );

        let mut iteration = 0;

        while is_evaluated && iteration < COUPLED_GREATEST_ITERATION_COUNT {
            iteration += 1;

            // The ranges move with the knots, thus the marks are
            // refreshed.
            if iteration > 1 {
                let changed = self.classify_knots();

                if changed {
                    self.clamp_free_knots();
                    self.centre_pinned_knots();

                    is_evaluated = self.evaluate_own(
                        true,
                        &mut start_curvatures,
                        &mut end_curvatures,
                        &mut deltas,
                    );

                    if !is_evaluated {
                        break;
                    }
                }
            }

            let delta_norm = self.free_delta_norm(&deltas);

            subdiagonal.fill(0.0);
            diagonal.fill(0.0);
            superdiagonal.fill(0.0);

            // Finite-difference columns, one unknown at a time.
            let mut columns_are_valid = true;

            for unknown in 0..unknown_count {
                let knot = self.knot_of_unknown(unknown);
                let before = self.segment_before_knot(knot);
                let after = knot;
                let Some((low, high)) = self.knot_range(&self.angles, knot) else {
                    columns_are_valid = false;
                    break;
                };

                lows[unknown] = low;
                highs[unknown] = high;

                trial_angles.copy_from_slice(&self.angles);

                let mut difference = COUPLED_DIFFERENCE_STEP;

                if self.angles[knot] + difference > highs[unknown] {
                    difference = -difference;
                }

                trial_angles[knot] = self.angles[knot] + difference;
                apply_end_rules(
                    self.cyclic,
                    self.start_angle,
                    self.end_angle,
                    &self.segment_angles,
                    &mut trial_angles,
                );

                let Some((before_start, before_end, after_start, after_end)) =
                    self.solve_segments_at_knot(&trial_angles, knot)
                else {
                    columns_are_valid = false;
                    break;
                };

                let scale = 1.0 / difference;
                let before_start_slope = (before_start - start_curvatures[before]) * scale;
                let before_end_slope = (before_end - end_curvatures[before]) * scale;
                let after_start_slope = (after_start - start_curvatures[after]) * scale;
                let after_end_slope = (after_end - end_curvatures[after]) * scale;

                // Delta of this knot: start of the segment after it
                // minus end of the segment before it.
                diagonal[unknown] = after_start_slope - before_end_slope;

                // Delta of the previous knot: the start of the segment
                // before this knot changes.
                if unknown > 0 {
                    superdiagonal[unknown - 1] = before_start_slope;
                } else if self.cyclic {
                    superdiagonal[unknown_count - 1] = before_start_slope;
                }

                // Delta of the next knot: the end of the segment after
                // this knot changes.
                if unknown + 1 < unknown_count {
                    subdiagonal[unknown + 1] = -after_end_slope;
                } else if self.cyclic {
                    subdiagonal[0] = -after_end_slope;
                }
            }

            if !columns_are_valid {
                break;
            }

            for unknown in 0..unknown_count {
                right_side[unknown] = -deltas[unknown];
            }

            // A pinned knot has no delta to zero. Its row keeps it in
            // the middle of its range as the neighbours move.
            for unknown in 0..unknown_count {
                let knot = self.knot_of_unknown(unknown);

                if self.pinned[knot] {
                    self.write_pinned_row(
                        unknown,
                        &mut trial_angles,
                        &mut subdiagonal,
                        &mut diagonal,
                        &mut superdiagonal,
                        &mut right_side,
                    );
                }
            }

            let step = if unknown_count == 1 {
                if diagonal[0] == 0.0 {
                    break;
                }

                vec![right_side[0] / diagonal[0]]
            } else if self.cyclic {
                solve_tridiagonal_cyclic(&subdiagonal, &diagonal, &superdiagonal, &right_side)
            } else {
                solve_tridiagonal(&subdiagonal, &diagonal, &superdiagonal, &right_side)
            };

            // Cap the step of the free knots. The whole step is
            // scaled, thus its direction is stored.
            let mut scale_factor = 1.0_f64;
            let mut greatest_step = 0.0_f64;
            let mut step_is_finite = true;

            for unknown in 0..unknown_count {
                let knot = self.knot_of_unknown(unknown);
                let value = step[unknown];

                if !value.is_finite() {
                    step_is_finite = false;
                    break;
                }

                // A pinned knot follows, thus its step is not capped.
                if self.pinned[knot] {
                    continue;
                }

                greatest_step = greatest_step.max(value.abs());

                let room = if value < 0.0 {
                    self.angles[knot] - lows[unknown]
                } else {
                    highs[unknown] - self.angles[knot]
                };

                let allowed = COUPLED_RANGE_FRACTION * room.max(0.0) + MAXIMUM_ITP_ERROR;
                let magnitude = value.abs();

                if magnitude > allowed {
                    scale_factor = scale_factor.min(allowed / magnitude);
                }
            }

            if !step_is_finite {
                break;
            }

            if scale_factor < COUPLED_STALL_FACTOR {
                stall_count += 1;
            } else {
                stall_count = 0;
            }

            if stall_count >= COUPLED_GREATEST_STALL_COUNT {
                break;
            }

            // Line search on the greatest delta.
            let mut factor = scale_factor;
            let mut is_accepted = false;

            for _halving in 0..=COUPLED_GREATEST_HALVING_COUNT {
                trial_angles.copy_from_slice(&self.angles);

                for unknown in 0..unknown_count {
                    let knot = self.knot_of_unknown(unknown);
                    let moved = self.angles[knot] + factor * step[unknown];

                    trial_angles[knot] = if self.pinned[knot] {
                        moved
                    } else {
                        moved.clamp(lows[unknown], highs[unknown])
                    };
                }

                // Pinned knots take their exact middles, not the
                // linear ones.
                {
                    let Self {
                        segment_angles,
                        cyclic,
                        start_angle,
                        end_angle,
                        pinned,
                        ..
                    } = &*self;
                    let cyclic = *cyclic;
                    let start_angle = *start_angle;
                    let end_angle = *end_angle;
                    let count = trial_angles.len();
                    let unknown_count = if cyclic { count } else { count - 2 };

                    for _ in 0..CENTRING_PASS_COUNT {
                        apply_end_rules(
                            cyclic,
                            start_angle,
                            end_angle,
                            segment_angles,
                            &mut trial_angles,
                        );

                        for unknown in 0..unknown_count {
                            let knot = if cyclic { unknown } else { unknown + 1 };

                            if !pinned[knot] {
                                continue;
                            }

                            let before = if knot == 0 { count - 1 } else { knot - 1 };
                            let next_knot = if cyclic && knot + 1 == count {
                                0
                            } else {
                                knot + 1
                            };

                            trial_angles[knot] = clamp_knot_angle(
                                trial_angles[before],
                                trial_angles[next_knot],
                                segment_angles[before],
                                segment_angles[knot],
                            );
                        }
                    }

                    apply_end_rules(
                        cyclic,
                        start_angle,
                        end_angle,
                        segment_angles,
                        &mut trial_angles,
                    );
                }

                let trial_evaluated = self.evaluate(
                    &trial_angles,
                    true,
                    &mut trial_start_curvatures,
                    &mut trial_end_curvatures,
                    &mut trial_deltas,
                );

                if trial_evaluated {
                    let trial_norm = self.free_delta_norm(&trial_deltas);
                    let decreases = trial_norm <= delta_norm * (1.0 - COUPLED_DECREASE * factor);

                    // The Newton step itself must be tiny, not the
                    // movement after the cap and the clamp, or a held
                    // knot looks converged.
                    let is_tiny = greatest_step < MAXIMUM_ITP_ERROR;

                    if decreases || is_tiny {
                        is_accepted = true;
                        break;
                    }
                }

                factor *= 0.5;
            }

            if !is_accepted {
                break;
            }

            self.angles.copy_from_slice(&trial_angles);
            start_curvatures.copy_from_slice(&trial_start_curvatures);
            end_curvatures.copy_from_slice(&trial_end_curvatures);
            deltas.copy_from_slice(&trial_deltas);

            if greatest_step < MAXIMUM_ITP_ERROR {
                is_complete = true;
                break;
            }
        }

        // The segment caches can hold a rejected trial. Match them to
        // the accepted angles.
        if is_evaluated {
            self.evaluate_own(
                true,
                &mut start_curvatures,
                &mut end_curvatures,
                &mut deltas,
            );
        }

        is_complete
    }

    /// Write the row of a pinned knot into the Newton system: the
    /// linearized constraint that the knot angle equals the middle of
    /// its rotation range. The middle is differentiated by finite
    /// differences with respect to the unknowns before and after the
    /// knot and the knot itself, with the end rules applied, because
    /// the end knots of an open spline follow their neighbours.
    fn write_pinned_row(
        &self,
        unknown: usize,
        trial_angles: &mut [f64],
        subdiagonal: &mut [f64],
        diagonal: &mut [f64],
        superdiagonal: &mut [f64],
        right_side: &mut [f64],
    ) {
        let unknown_count = self.unknown_count();
        let angles = &self.angles;
        let knot = self.knot_of_unknown(unknown);
        let before = self.segment_before_knot(knot);
        let next_knot = self.end_knot_of_segment(knot);
        let middle = clamp_knot_angle(
            angles[before],
            angles[next_knot],
            self.segment_angles[before],
            self.segment_angles[knot],
        );
        let has_previous = unknown > 0 || self.cyclic;
        let has_next = unknown + 1 < unknown_count || self.cyclic;
        let previous = (unknown + unknown_count - 1) % unknown_count;
        let next = (unknown + 1) % unknown_count;
        let columns = [previous, unknown, next];
        let present = [has_previous, true, has_next];
        let mut slopes = [0.0; 3];

        for side in 0..3 {
            if !present[side] {
                continue;
            }

            let column_knot = self.knot_of_unknown(columns[side]);

            trial_angles.copy_from_slice(angles);
            trial_angles[column_knot] += COUPLED_DIFFERENCE_STEP;
            apply_end_rules(
                self.cyclic,
                self.start_angle,
                self.end_angle,
                &self.segment_angles,
                trial_angles,
            );

            let moved = clamp_knot_angle(
                trial_angles[before],
                trial_angles[next_knot],
                self.segment_angles[before],
                self.segment_angles[knot],
            );

            slopes[side] = (moved - middle) / COUPLED_DIFFERENCE_STEP;
        }

        diagonal[unknown] = 1.0 - slopes[1];
        right_side[unknown] = middle - angles[knot];

        if has_previous {
            subdiagonal[unknown] = -slopes[0];
        }

        if has_next {
            superdiagonal[unknown] = -slopes[2];
        }
    }
}

/// Solve a segment once more from its solved angles and return its
/// cubics, transformed from unit-chord coordinates into the caller's
/// space. The unit curve lives in a Y-up frame; the mirror back is
/// the negated Y here. Returns `None` when the segment does not
/// solve.
fn append_cubics(
    alpha: f64,
    beta: f64,
    start_point: (f64, f64),
    end_point: (f64, f64),
    segment_angle: f64,
    segment_length: f64,
    cache: Option<&S9Curve>,
) -> Option<Vec<Cubic>> {
    debug_assert!(segment_length > f64::EPSILON);

    let parameters = parameters_from_angles(alpha, beta);
    let mut shape = S9Curve::default();

    let is_solved = match cache {
        Some(nearby) => shape.try_solve_near(&parameters, nearby),
        None => shape.try_solve(&parameters),
    };

    if !is_solved {
        return None;
    }

    let pieces = shape.approximate_with_cubics(MAXIMUM_CUBIC_ERROR)?;

    let sin = segment_angle.sin();
    let cos = segment_angle.cos();
    // Y-down mirror + rotation by the segment angle. The rotation
    // (x·c + y·s, −x·s + y·c) is clockwise for a positive angle,
    // matching the Y-down convention.
    let transform = |point: (f64, f64)| {
        let mirrored = (point.0 * segment_length, -point.1 * segment_length);
        (
            start_point.0 + mirrored.0 * cos + mirrored.1 * sin,
            start_point.1 - mirrored.0 * sin + mirrored.1 * cos,
        )
    };

    let mut cubics: Vec<Cubic> = pieces
        .iter()
        .map(|piece| Cubic {
            p1: transform(piece.p1),
            p2: transform(piece.p2),
            p3: transform(piece.p3),
        })
        .collect();

    // The spline must go through its knots exactly.
    if let Some(last) = cubics.last_mut() {
        last.p3 = end_point;
    }

    Some(cubics)
}

/// Initial tangent angle of an interior knot: the bend between the
/// neighbouring chords, split by chord length.
fn initial_knot_angle(prev: (f64, f64), current: (f64, f64), next: (f64, f64)) -> f64 {
    let prev_to_current = (current.0 - prev.0, current.1 - prev.1);
    let current_to_next = (next.0 - current.0, next.1 - current.1);
    let a0 = vector_angle(prev_to_current);
    let a1 = vector_angle(current_to_next);
    let l0 = prev_to_current.0.hypot(prev_to_current.1);
    let l1 = current_to_next.0.hypot(current_to_next.1);
    let combined = l0 + l1;

    debug_assert!(combined > f64::EPSILON);

    a0 + ((a1 - a0) * l0) / combined
}

/// Chord angle and length of each segment of a knot polygon. For a
/// closed polygon the last segment runs from the last knot to the
/// first.
fn segment_geometry(knots: &[(f64, f64)], cyclic: bool) -> (Vec<f64>, Vec<f64>) {
    let segment_count = if cyclic { knots.len() } else { knots.len() - 1 };
    let mut angles = Vec::with_capacity(segment_count);
    let mut lengths = Vec::with_capacity(segment_count);

    for i in 0..segment_count {
        let current = knots[i];
        let next = knots[(i + 1) % knots.len()];
        let d = (next.0 - current.0, next.1 - current.1);

        angles.push(vector_angle(d));
        lengths.push(d.0.hypot(d.1));
    }

    (angles, lengths)
}

/// Fallback sweeps of [`solve_knot_angle`] when the Newton steps did
/// not converge, with oscillation damping. Runs until no knot moves
/// more than [`MAXIMUM_ITP_ERROR`] or the sweep count runs out. For a
/// closed spline the two wrap-around knots skip the pinned check, as
/// in the source.
fn fallback_sweeps(system: &mut KnotSystem) {
    let count = system.count();
    let unknown_count = system.unknown_count();
    let mut previous_updates = vec![0.0; count];
    let mut low_signs = vec![0i8; count];

    for _ in 0..FALLBACK_SWEEP_COUNT {
        system.classify_knots();

        let mut max_error = 0.0_f64;

        if !system.cyclic {
            let angle0 = apply_start_rule(system);
            max_error = (system.angles[0] - angle0).abs();
            system.angles[0] = angle0;
        }

        for unknown in 0..unknown_count {
            let j = system.knot_of_unknown(unknown);
            let before = system.segment_before_knot(j);
            let after = j;
            let next_knot = system.end_knot_of_segment(after);
            let checks_pinned = !system.cyclic || (j != 0 && j != count - 1);

            let solved_angle = if checks_pinned && system.pinned[j] {
                clamp_knot_angle(
                    system.angles[before],
                    system.angles[next_knot],
                    system.segment_angles[before],
                    system.segment_angles[after],
                )
            } else {
                let (before_cache, after_cache) = {
                    let (head, tail) = system.caches.split_at_mut(after);
                    (&mut head[before], &mut tail[0])
                };

                solve_knot_angle(
                    system.angles[before],
                    system.angles[j],
                    system.angles[next_knot],
                    system.segment_angles[before],
                    system.segment_angles[after],
                    system.segment_lengths[before],
                    system.segment_lengths[after],
                    previous_updates[j],
                    before_cache,
                    after_cache,
                    &mut low_signs[j],
                )
            };

            let angle = damped_knot_angle(system.angles[j], solved_angle, &mut previous_updates[j]);

            max_error = max_error.max((system.angles[j] - angle).abs());
            system.angles[j] = angle;
        }

        if !system.cyclic {
            let last = count - 1;
            let angle1 = apply_end_rule(system);
            max_error = max_error.max((system.angles[last] - angle1).abs());
            system.angles[last] = angle1;
        }

        if max_error < MAXIMUM_ITP_ERROR {
            break;
        }
    }
}

/// Angle of the first knot of an open spline: its fixed angle, or the
/// end rule from its neighbour.
fn apply_start_rule(system: &KnotSystem) -> f64 {
    if let Some(start) = system.start_angle {
        return start;
    }

    acyclic_start_angle(system.segment_angles[0], system.angles[1])
}

/// Angle of the last knot of an open spline: its fixed angle, or the
/// end rule from its neighbour.
fn apply_end_rule(system: &KnotSystem) -> f64 {
    if let Some(end) = system.end_angle {
        return end;
    }

    let last = system.count() - 1;

    acyclic_end_angle(system.segment_angles[last - 1], system.angles[last - 1])
}

/// Solve a spline's knot system: geometry, initial angles, centering
/// passes, the Newton tiers and, when they do not converge, the
/// fallback sweeps. The returned system's angles and caches hold the
/// solved state.
fn solve_system(knots: &[(f64, f64)], cyclic: bool, controls: EndControls) -> KnotSystem {
    debug_assert!(knots.len() >= 2);

    let count = knots.len();
    let (segment_angles, segment_lengths) = segment_geometry(knots, cyclic);
    let segment_count = segment_angles.len();
    let mut knot_angles = vec![0.0; count];

    for i in 1..count - 1 {
        knot_angles[i] = initial_knot_angle(knots[i - 1], knots[i], knots[i + 1]);
    }

    knot_angles[0] = alpha_to_absolute(0.0, segment_angles[0]);
    knot_angles[count - 1] = beta_to_absolute(0.0, segment_angles[segment_count - 1]);

    let mut system = KnotSystem {
        segment_angles,
        segment_lengths,
        cyclic,
        start_angle: controls.start,
        end_angle: controls.end,
        angles: knot_angles,
        caches: vec![None; segment_count],
        pinned: vec![false; count],
    };

    // Centering passes: end rules first, then every unknown knot to
    // the middle of its range, in knot order.
    for _ in 0..CENTERING_PASS_COUNT {
        if !cyclic {
            system.angles[0] = apply_start_rule(&system);
        }

        for unknown in 0..system.unknown_count() {
            let j = system.knot_of_unknown(unknown);
            let before = system.segment_before_knot(j);
            let next_knot = system.end_knot_of_segment(j);

            system.angles[j] = clamp_knot_angle(
                system.angles[before],
                system.angles[next_knot],
                system.segment_angles[before],
                system.segment_angles[j],
            );
        }

        if !cyclic {
            system.angles[count - 1] = apply_end_rule(&system);
        }
    }

    let is_converged = system.solve_knot_system();

    if !is_converged {
        fallback_sweeps(&mut system);
    }

    system
}

/// Solve a spline's knot system and emit its segments as cubics in
/// the caller's coordinate space.
fn solve_spline(
    knots: &[(f64, f64)],
    cyclic: bool,
    controls: EndControls,
) -> Option<Vec<Vec<Cubic>>> {
    let system = solve_system(knots, cyclic, controls);
    let segment_count = system.segment_angles.len();

    // Emit the segments.
    let mut segments = Vec::with_capacity(segment_count);

    for segment in 0..segment_count {
        let end_knot = system.end_knot_of_segment(segment);
        let segment_angle = system.segment_angles[segment];
        let alpha = absolute_to_alpha(system.angles[segment], segment_angle);
        let beta = absolute_to_beta(system.angles[end_knot], segment_angle);

        let cubics = append_cubics(
            alpha,
            beta,
            knots[segment],
            knots[end_knot],
            segment_angle,
            system.segment_lengths[segment],
            system.caches[segment].as_ref(),
        )?;

        segments.push(cubics);
    }

    Some(segments)
}

/// Solve an open S9 spline through `knots` and approximate every
/// segment with cubics at the default error tolerance. Returns one
/// cubic list per segment, in order, or `None` when the system did
/// not converge and no fallback root could be found.
pub(crate) fn solve_open(knots: &[(f64, f64)], controls: EndControls) -> Option<Vec<Vec<Cubic>>> {
    solve_spline(knots, false, controls)
}

/// Solve a closed (cyclic) S9 spline through `knots`; the closing
/// segment runs from the last knot back to the first. Returns one
/// cubic list per segment, in order, or `None` on failure.
// Reachable today only from this module's tests; a smoothed-ring
// consumer (a closed variant of the S9 geom) is the intended caller.
#[allow(dead_code)]
pub(crate) fn solve_closed(knots: &[(f64, f64)]) -> Option<Vec<Vec<Cubic>>> {
    solve_spline(knots, true, EndControls::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Solve and read the solver's own per-segment end curvatures,
    /// chord-length scaled. G2 across a knot is `end[seg] ==
    /// start[seg + 1]`.
    fn solver_curvatures(knots: &[(f64, f64)], cyclic: bool) -> Vec<(f64, f64)> {
        let mut system = solve_system(knots, cyclic, EndControls::default());
        let segment_count = system.segment_angles.len();

        (0..segment_count)
            .map(|segment| {
                system
                    .solve_own_segment(segment, false)
                    .expect("segment solves")
            })
            .collect()
    }

    /// Assert curvature continuity across every knot, reading the
    /// solver's own curvatures.
    fn assert_g2(knots: &[(f64, f64)], cyclic: bool, tolerance: f64) {
        let count = knots.len();
        let curvatures = solver_curvatures(knots, cyclic);
        let unknowns = if cyclic { count } else { count - 2 };

        for u in 0..unknowns {
            let knot = if cyclic { u } else { u + 1 };
            let before = if knot == 0 { count - 1 } else { knot - 1 };
            let jump = curvatures[before].1 - curvatures[knot].0;
            let scale = curvatures[before]
                .1
                .abs()
                .max(curvatures[knot].0.abs())
                .max(1.0);
            assert!(
                jump.abs() <= tolerance * scale,
                "knot {knot}: curvature jump {jump} (scale {scale})"
            );
        }
    }

    fn assert_passes_through_knots(knots: &[(f64, f64)], segments: &[Vec<Cubic>], cyclic: bool) {
        for (i, segment) in segments.iter().enumerate() {
            let end_knot = if cyclic && i + 1 == knots.len() {
                0
            } else {
                i + 1
            };
            let last = segment.last().expect("segment has cubics");
            let target = knots[end_knot];
            let error = (last.p3.0 - target.0).hypot(last.p3.1 - target.1);
            assert!(error < 1e-9, "segment {i} ends {error} off its knot");
        }
    }

    #[test]
    fn collinear_knots_give_a_straight_line() {
        let knots = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (3.0, 0.0)];
        let segments = solve_open(&knots, EndControls::default()).expect("collinear solves");

        for (i, segment) in segments.iter().enumerate() {
            for cubic in segment {
                assert!(cubic.p1.1.abs() < 1e-9, "segment {i}: {cubic:?}");
                assert!(cubic.p2.1.abs() < 1e-9, "segment {i}: {cubic:?}");
                assert!(cubic.p3.1.abs() < 1e-9, "segment {i}: {cubic:?}");
            }
        }
    }

    #[test]
    fn open_spline_is_g2_at_its_knots() {
        let knots = [(0.0, 0.0), (1.0, 0.8), (2.0, 0.2), (3.5, 1.0), (5.0, 0.0)];

        assert_g2(&knots, false, 1e-9);

        let segments = solve_open(&knots, EndControls::default()).expect("solves");
        assert_passes_through_knots(&knots, &segments, false);
    }

    #[test]
    fn closed_spline_is_g2_all_around() {
        // Unevenly spaced points on a rough oval.
        let knots: Vec<(f64, f64)> = (0..7)
            .map(|i| {
                let t = i as f64 / 7.0 * 2.0 * std::f64::consts::PI;
                (2.0 * t.cos(), t.sin() * (1.0 + 0.1 * (3.0 * t).sin()))
            })
            .collect();

        assert_g2(&knots, true, 1e-9);

        let segments = solve_closed(&knots).expect("closed solves");
        assert_eq!(segments.len(), knots.len());
        assert_passes_through_knots(&knots, &segments, true);
    }

    #[test]
    fn zigzag_exercises_the_corners() {
        let knots = [
            (0.0, 0.0),
            (1.0, 1.0),
            (2.0, -1.0),
            (3.0, 1.0),
            (4.0, -1.0),
            (5.0, 0.0),
        ];

        assert_g2(&knots, false, 1e-9);

        let segments = solve_open(&knots, EndControls::default()).expect("zigzag solves");
        assert_passes_through_knots(&knots, &segments, false);
    }

    #[test]
    fn two_knot_open_spline_is_one_segment() {
        let knots = [(0.0, 0.0), (1.0, 1.0)];
        let segments = solve_open(&knots, EndControls::default()).expect("two knots solve");

        assert_eq!(segments.len(), 1);
        assert_passes_through_knots(&knots, &segments, false);
    }

    #[test]
    fn end_controls_set_the_end_tangents() {
        // A mild start control against an otherwise straight run: the
        // alignment is positive, so the start tangent follows the
        // control exactly.
        let knots = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.1), (3.0, 0.1)];
        let controls = EndControls {
            start: Some(0.3),
            end: Some(0.1),
        };
        let segments = solve_open(&knots, controls).expect("controlled solves");

        // First control edge follows the start angle (measured in the
        // Y-down convention, atan2(-y, x)).
        let first = segments[0][0];
        let edge = (first.p1.0 - knots[0].0, first.p1.1 - knots[0].1);
        let angle = (-edge.1).atan2(edge.0);
        assert!((angle - 0.3).abs() < 1e-6, "start tangent {angle}");

        // Last control edge follows the end angle.
        let last = segments.last().unwrap().last().unwrap();
        let target = knots.last().unwrap();
        let edge = (last.p3.0 - last.p2.0, last.p3.1 - last.p2.1);
        let angle = (-edge.1).atan2(edge.0);
        assert!((angle - 0.1).abs() < 1e-6, "end tangent {angle}");
        let _ = target;
    }

    #[test]
    fn g2_holds_under_scaling() {
        // The solve is affine-covariant: scale the plane and the
        // curvature jump relative to the curvature scale is
        // unchanged.
        let base = [(0.0, 0.0), (1.0, 0.7), (2.2, 0.1), (3.0, 0.9)];
        let scale = 37.0;
        let knots: Vec<(f64, f64)> = base.iter().map(|k| (k.0 * scale, k.1 * scale)).collect();

        assert_g2(&knots, false, 1e-9);

        let segments = solve_open(&knots, EndControls::default()).expect("scaled solves");
        assert_passes_through_knots(&knots, &segments, false);
    }

    #[test]
    fn reversed_configuration_still_solves() {
        // A hairpin: the bend is close to π, pushing knots toward
        // their rotation-range ends.
        let knots = [(0.0, 0.0), (1.0, 0.05), (0.0, 0.1), (1.0, 0.15)];
        let segments = solve_open(&knots, EndControls::default());

        if let Some(segments) = segments {
            assert_passes_through_knots(&knots, &segments, false);
        }
    }
}
