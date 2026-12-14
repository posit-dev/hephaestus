//! Gauss–Legendre quadrature for the S9 curve solve.
//!
//! The curve solve evaluates `P = ∫₀¹ (cos θ, sin θ) dt` and its
//! derivative many times; both are integrated numerically on a
//! composite grid. Grids are graded: a corner with λ > 0 carries a
//! curvature pole about `1/λ` wide at its end of the chord, so extra
//! panel edges are inserted at distance `0.125/λ` from the corner,
//! doubling toward the middle.

use super::curve::{
    unit_corner_scale, unit_corner_turn_from_end, unit_corner_turn_to_far_end, unit_corner_value,
    S9Curve,
};

/// Uniform panels per curve in the coarse grid (used by the share
/// scan).
pub(super) const COARSE_PANELS: usize = 4;

/// Uniform panels per curve in the fine grid (used by refinement and
/// root selection).
pub(super) const FINE_PANELS: usize = 8;

/// Greatest graded edges one corner may add to a grid.
const GREATEST_GRADED_EDGES: usize = 30;

// The tables are transcribed at the source's full precision; the
// extra digits are inert but keep the port auditable against it.
#[allow(clippy::excessive_precision)]
/// Nodes of the 8-point Gauss–Legendre rule on `[0, 1]`.
pub(super) const GL8_X: [f64; 8] = [
    0.0198550717512319119251,
    0.1016667612931866360171,
    0.2372337950418355045912,
    0.4082826787521750544485,
    0.5917173212478249455515,
    0.7627662049581644954088,
    0.8983332387068133639829,
    0.9801449282487680880749,
];

/// Weights of the 8-point Gauss–Legendre rule on `[0, 1]`, summing
/// to one.
#[allow(clippy::excessive_precision)]
pub(super) const GL8_W: [f64; 8] = [
    0.0506142681451880876997,
    0.1111905172266874491926,
    0.1568533229389436067791,
    0.1813418916891808563285,
    0.1813418916891808563285,
    0.1568533229389436067791,
    0.1111905172266874491926,
    0.0506142681451880876997,
];

/// Nodes of the 16-point Gauss–Legendre rule on `[0, 1]`.
#[allow(clippy::excessive_precision)]
pub(super) const GL16_X: [f64; 16] = [
    0.0052995325041750307449,
    0.0277124884633836998660,
    0.0671843988060840668908,
    0.1222977958224985006730,
    0.1910618777986781147149,
    0.2709916111713863151600,
    0.3591982246103705422868,
    0.4524937450811812866824,
    0.5475062549188187688287,
    0.6408017753896294577132,
    0.7290083888286136293289,
    0.8089381222013218852851,
    0.8777022041775015548382,
    0.9328156011939159331092,
    0.9722875115366163001340,
    0.9947004674958249692551,
];

/// Weights of the 16-point Gauss–Legendre rule on `[0, 1]`, summing
/// to one.
#[allow(clippy::excessive_precision)]
pub(super) const GL16_W: [f64; 16] = [
    0.0135762297058778080155,
    0.0311267619693236866074,
    0.0475792558412461707995,
    0.0623144856277668551803,
    0.0747979944082883402290,
    0.0845782596975012124219,
    0.0913017075224617363771,
    0.0947253052275341816957,
    0.0947253052275341816957,
    0.0913017075224617363771,
    0.0845782596975012124219,
    0.0747979944082883402290,
    0.0623144856277668551803,
    0.0475792558412461707995,
    0.0311267619693236866074,
    0.0135762297058778080155,
];

/// One quadrature node with everything a measurement needs at it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct GridNode {
    /// Quadrature weight, panel-width scaled.
    pub weight: f64,
    /// Start basis integral `G0` at the node.
    pub g0: f64,
    /// End basis integral `G1` at the node.
    pub g1: f64,
    /// Share derivative `G0/J0 − G1/J1` at the node.
    pub share_rate: f64,
    /// Start basis `g0` at the node; valid only on a grid built
    /// `with_rates`.
    pub basis0: f64,
    /// End basis `g1` at the node; valid only on a grid built
    /// `with_rates`.
    pub basis1: f64,
}

/// A composite quadrature grid over `t ∈ [0, 1]` for one curve's
/// corner configuration.
pub(super) struct Grid {
    /// Nodes in panel order.
    pub nodes: Vec<GridNode>,
    /// Whether `basis0` / `basis1` are populated.
    pub has_rates: bool,
}

/// Append one corner's graded edges: `0.125/λ` from the corner,
/// doubling while below 0.5. `from_end` mirrors the distances onto
/// the end of the chord.
fn add_graded_edges(lambda: f64, from_end: bool, edges: &mut Vec<f64>) {
    if lambda <= 0.0 {
        return;
    }
    let mut distance = 0.125 / lambda;
    let mut added = 0;
    while distance < 0.5 && added < GREATEST_GRADED_EDGES {
        let edge = if from_end { 1.0 - distance } else { distance };
        edges.push(edge);
        added += 1;
        distance *= 2.0;
    }
}

/// Build a grid for the curve's corner configuration. `panels`
/// uniform panels are graded with extra edges near each corner whose
/// λ is positive. `with_rates` additionally fills the per-node basis
/// values a turning measurement needs. `nodes_per_panel` selects the
/// 8- or 16-point rule.
pub(super) fn build_grid(
    curve: &S9Curve,
    panels: usize,
    nodes_per_panel: usize,
    with_rates: bool,
) -> Grid {
    debug_assert!(panels >= 1);
    debug_assert!(nodes_per_panel == 8 || nodes_per_panel == 16);

    let mut edges: Vec<f64> = (0..=panels).map(|i| i as f64 / panels as f64).collect();
    add_graded_edges(curve.start_lambda(), false, &mut edges);
    add_graded_edges(curve.end_lambda(), true, &mut edges);
    edges.sort_by(f64::total_cmp);

    let (node_x, node_w): (&[f64], &[f64]) = if nodes_per_panel == 8 {
        (&GL8_X, &GL8_W)
    } else {
        (&GL16_X, &GL16_W)
    };

    let start_lambda = curve.start_lambda();
    let end_lambda = curve.end_lambda();
    let start_eta = curve.start_eta();
    let end_eta = curve.end_eta();
    let start_scale = unit_corner_scale(start_lambda, start_eta);
    let end_scale = unit_corner_scale(end_lambda, end_eta);
    let start_basis_turn = curve.start_basis_turn();
    let end_basis_turn = curve.end_basis_turn();

    let mut nodes = Vec::with_capacity(edges.len() * nodes_per_panel);
    for panel in edges.windows(2) {
        let (begin, end) = (panel[0], panel[1]);
        let width = end - begin;
        // A duplicate edge gives an empty panel, which adds nothing.
        if width <= 0.0 {
            continue;
        }
        for (&x, &w) in node_x.iter().zip(node_w.iter()) {
            let t = begin + width * x;
            let start_corner = unit_corner_turn_from_end(start_lambda, start_eta, start_scale, t);
            let end_corner = unit_corner_turn_to_far_end(end_lambda, end_eta, end_scale, t);
            let g0 = t - 0.5 * t * t + start_corner;
            let g1 = 0.5 * t * t + end_corner;
            nodes.push(GridNode {
                weight: width * w,
                g0,
                g1,
                share_rate: g0 / start_basis_turn - g1 / end_basis_turn,
                basis0: 0.0,
                basis1: 0.0,
            });
        }
    }

    debug_assert!(!nodes.is_empty());

    if with_rates {
        let mut slot = 0;
        for panel in edges.windows(2) {
            let (begin, end) = (panel[0], panel[1]);
            let width = end - begin;
            if width <= 0.0 {
                continue;
            }
            for &x in node_x.iter() {
                let t = begin + width * x;
                let start_corner = unit_corner_value(start_lambda, start_eta, start_scale, t);
                let end_corner = unit_corner_value(end_lambda, end_eta, end_scale, 1.0 - t);
                nodes[slot].basis0 = (1.0 - t) + start_corner;
                nodes[slot].basis1 = t + end_corner;
                slot += 1;
            }
        }
        debug_assert_eq!(slot, nodes.len());
    }

    Grid {
        nodes,
        has_rates: with_rates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weights_sum_to_one() {
        let sum8: f64 = GL8_W.iter().sum();
        let sum16: f64 = GL16_W.iter().sum();
        assert!((sum8 - 1.0).abs() < 1e-15, "{sum8}");
        assert!((sum16 - 1.0).abs() < 1e-15, "{sum16}");
    }
}
