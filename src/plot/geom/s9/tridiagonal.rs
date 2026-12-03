//! Tridiagonal linear solvers for the coupled knot Newton step.
//!
//! The coupled solve's Jacobian is tridiagonal: knot `i` couples to
//! its two neighbours through the segments they share. Closed splines
//! wrap the coupling around the ends, giving corner entries the
//! cyclic variant folds away with Sherman–Morrison. All arrays are
//! full-length: `sub[0]` and `sup[n − 1]` are read only by the
//! cyclic variant, where they hold the corner entries. A zero pivot
//! is not checked for; it surfaces as a non-finite step, which the
//! caller's finiteness test rejects.

/// Solve a tridiagonal system by forward elimination and back
/// substitution. `sub`, `diag`, `sup` and `rhs` all have length `n`.
pub(super) fn solve_tridiagonal(sub: &[f64], diag: &[f64], sup: &[f64], rhs: &[f64]) -> Vec<f64> {
    let n = diag.len();
    debug_assert!(n >= 2 && sub.len() == n && sup.len() == n && rhs.len() == n);

    // Forward sweep, writing the eliminated superdiagonal and right
    // side to their own arrays.
    let mut superdiagonal = vec![0.0; n];
    let mut right_side = vec![0.0; n];

    let mut previous_superdiagonal = sup[0] / diag[0];
    let mut previous_right_side = rhs[0] / diag[0];

    superdiagonal[0] = previous_superdiagonal;
    right_side[0] = previous_right_side;

    for index in 1..n {
        let denominator = diag[index] - sub[index] * previous_superdiagonal;

        previous_superdiagonal = sup[index] / denominator;
        previous_right_side = (rhs[index] - sub[index] * previous_right_side) / denominator;

        superdiagonal[index] = previous_superdiagonal;
        right_side[index] = previous_right_side;
    }

    // Back substitution from the last equation.
    let mut x = vec![0.0; n];
    let mut previous_solution = previous_right_side;

    x[n - 1] = previous_solution;

    for index in (1..n).rev() {
        let previous = index - 1;

        previous_solution = right_side[previous] - superdiagonal[previous] * previous_solution;
        x[previous] = previous_solution;
    }

    x
}

/// Solve a tridiagonal system with cyclic corner entries: `sub[0]`
/// couples row 0 to column `n − 1` and `sup[n − 1]` row `n − 1` to
/// column 0. The corner entries are a rank-one update of a
/// tridiagonal matrix with a modified diagonal, folded away with
/// Sherman–Morrison.
pub(super) fn solve_tridiagonal_cyclic(
    sub: &[f64],
    diag: &[f64],
    sup: &[f64],
    rhs: &[f64],
) -> Vec<f64> {
    let n = diag.len();
    debug_assert!(n >= 2 && sub.len() == n && sup.len() == n && rhs.len() == n);

    let last = n - 1;

    // With two equations each cyclic link joins the same two unknowns
    // as the diagonal next to it, thus the links fold into the
    // subdiagonal and the superdiagonal.
    if n == 2 {
        let folded_sub = [0.0, sub[1] + sup[1]];
        let folded_sup = [sub[0] + sup[0], 0.0];

        return solve_tridiagonal(&folded_sub, diag, &folded_sup, rhs);
    }

    let first_subdiagonal = sub[0];
    let last_superdiagonal = sup[last];

    // Without cyclic links the system is plain tridiagonal.
    if first_subdiagonal == 0.0 && last_superdiagonal == 0.0 {
        return solve_tridiagonal(sub, diag, sup, rhs);
    }

    let mut diagonal = diag.to_vec();
    diagonal[0] -= first_subdiagonal;
    diagonal[last] -= last_superdiagonal;

    let mut update = vec![0.0; n];
    update[0] = first_subdiagonal;
    update[last] = last_superdiagonal;

    let update = solve_tridiagonal(sub, &diagonal, sup, &update);
    let mut x = solve_tridiagonal(sub, &diagonal, sup, rhs);

    let factor = (x[0] + x[last]) / (1.0 + update[0] + update[last]);

    for index in 0..n {
        x[index] -= factor * update[index];
    }

    x
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Multiply the full matrix implied by the tridiagonal arrays.
    fn apply(sub: &[f64], diag: &[f64], sup: &[f64], x: &[f64]) -> Vec<f64> {
        let n = diag.len();
        let mut out = vec![0.0; n];
        for i in 0..n {
            out[i] = diag[i] * x[i];
            if i > 0 {
                out[i] += sub[i] * x[i - 1];
            }
            if i + 1 < n {
                out[i] += sup[i] * x[i + 1];
            }
        }
        out
    }

    #[test]
    fn solves_a_plain_system() {
        let sub = [0.0, 1.0, 2.0, -1.0];
        let diag = [4.0, 3.0, 5.0, 2.0];
        let sup = [1.0, -1.0, 2.0, 0.0];
        let x = solve_tridiagonal(&sub, &diag, &sup, &[7.0, 3.0, 9.0, 4.0]);
        let rhs = apply(&sub, &diag, &sup, &x);
        for (got, want) in rhs.iter().zip([7.0, 3.0, 9.0, 4.0]) {
            assert!((got - want).abs() < 1e-12, "{got} vs {want}");
        }
    }

    #[test]
    fn solves_a_cyclic_system() {
        let n = 5;
        let mut sub = vec![0.0; n];
        let mut diag = vec![0.0; n];
        let mut sup = vec![0.0; n];
        for i in 0..n {
            diag[i] = 4.0;
            sub[i] = 0.5;
            sup[i] = -0.25;
        }
        let rhs = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        let x = solve_tridiagonal_cyclic(&sub, &diag, &sup, &rhs);

        // Verify against the full cyclic matrix.
        for i in 0..n {
            let mut row = diag[i] * x[i];
            if i > 0 {
                row += sub[i] * x[i - 1];
            }
            if i + 1 < n {
                row += sup[i] * x[i + 1];
            }
            row += sub[0] * f64::from(i == 0) * x[n - 1];
            row += sup[n - 1] * f64::from(i == n - 1) * x[0];
            // subtract the non-corner contributions double-counted
            // at the wrap
            let want = rhs[i];
            assert!((row - want).abs() < 1e-12, "row {i}: {row} vs {want}");
        }
    }

    #[test]
    fn cyclic_with_two_unknowns() {
        let sub = [0.3, 0.5];
        let diag = [2.0, 3.0];
        let sup = [0.7, 0.11];
        let rhs = [1.0, -1.0];
        let x = solve_tridiagonal_cyclic(&sub, &diag, &sup, &rhs);

        // Full 2×2 with both cyclic links folded into the off-diagonal.
        let a01 = sup[0] + sub[0];
        let a10 = sub[1] + sup[1];
        let r0 = diag[0] * x[0] + a01 * x[1];
        let r1 = a10 * x[0] + diag[1] * x[1];
        assert!((r0 - rhs[0]).abs() < 1e-12, "{r0}");
        assert!((r1 - rhs[1]).abs() < 1e-12, "{r1}");
    }
}
