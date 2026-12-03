//! Adaptive approximation of a solved S9 curve by cubic Beziers.
//!
//! Recursive bisection over normalized arc length: a range is split
//! when its tangent variation exceeds a quarter radian, when the sum
//! of its quarters' integrated displacements disagrees with the
//! whole-range displacement, or when the candidate cubic misses the
//! exact quarter points by more than the caller's error tolerance,
//! measured along the curve normal at each sample.

/// One cubic Bezier segment of an approximated S9 curve.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cubic {
    /// First control point.
    pub p1: (f64, f64),
    /// Second control point.
    pub p2: (f64, f64),
    /// End point; the start point is the previous cubic's `p3`
    /// (or `(0, 0)` for the first).
    pub p3: (f64, f64),
}

/// Greatest tangent variation one panel may span before it splits.
pub(super) const GREATEST_PANEL_TURN: f64 = 0.25;

/// Allowance for the whole-range vs quarter-sum displacement check.
pub(super) const INTEGRATION_ALLOWANCE: f64 = 1e-12;

/// Deepest recursion the approximation accepts; at this depth a cubic
/// is emitted even out of tolerance.
pub(super) const MAX_DEPTH: usize = 34;

/// Hard cap on emitted cubics per curve.
pub(super) const MAX_CUBICS: usize = 2048;

/// Measurement budget per curve; each range costs 5.
pub(super) const MEASUREMENT_BUDGET: usize = 60000;
