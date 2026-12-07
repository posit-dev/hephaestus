//! S9 interpolating spline — a G2-continuous spline that passes through
//! every control point, ported from Aurimas Gasiulis's C++ implementation
//! (github.com/aurimasg/splines, MIT license).
//!
//! Unlike [`super::bspline_eval`]'s approximating B-spline, S9 is global:
//! a solver rotates per-knot tangent angles until the curvatures of
//! neighbouring segments match at each knot. Each segment is a
//! non-polynomial curve defined by its curvature law as a function of
//! arc length ([`curve::S9Curve`]), then approximated by cubic Beziers
//! ([`cubic_fit`]) that the evaluator flattens.
//!
//! The port layer is pure f64 math in a Y-down coordinate convention
//! matching the source; projection and pixel-space concerns belong to
//! the geom that calls it.

#[cfg(test)]
mod batch;
mod cubic_fit;
mod curve;
mod quadrature;
mod solve;
mod tridiagonal;

pub(crate) use cubic_fit::Cubic;

pub(crate) use solve::{solve_closed, solve_open};
