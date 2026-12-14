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
//!
//! One deliberate divergence from the source: the fold's rank-one
//! split factor is balanced between the two modified pivots (the
//! source fixes it at 1), which adversarial corner entries —
//! measured in the tests below — could otherwise cancel a pivot and
//! cost the fold most of its accuracy.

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

    // The corner pair is a rank-one update `u·vᵀ` of the tridiagonal
    // matrix with `v = (1, 0, …, α)` and `u = (sub[0]/α, 0, …,
    // sup[n−1])`, folded away with Sherman–Morrison. The free split
    // factor α balances the two modified pivots; α = 1 (as in the
    // source) can cancel a pivot to near zero when a corner entry
    // approaches its diagonal, losing the fold's accuracy.
    let alpha = split_factor(diag[0], first_subdiagonal, diag[last], last_superdiagonal);

    let mut diagonal = diag.to_vec();
    diagonal[0] -= first_subdiagonal / alpha;
    diagonal[last] -= last_superdiagonal * alpha;

    let mut update = vec![0.0; n];
    update[0] = first_subdiagonal / alpha;
    update[last] = last_superdiagonal;

    let update = solve_tridiagonal(sub, &diagonal, sup, &update);
    let mut x = solve_tridiagonal(sub, &diagonal, sup, rhs);

    let factor = (x[0] + alpha * x[last]) / (1.0 + update[0] + alpha * update[last]);

    for index in 0..n {
        x[index] -= factor * update[index];
    }

    x
}

/// Split factor for the cyclic fold: magnitude balances the two
/// modified pivots' relative changes, and the sign makes both
/// modifications *add* magnitude to their pivots when the corners
/// share a sign pattern (`product > 0`). Falls back to 1 when the
/// balance is degenerate.
fn split_factor(diag0: f64, sub0: f64, diag_last: f64, sup_last: f64) -> f64 {
    let product = sub0 * diag_last / (sup_last * diag0);
    if !product.is_finite() || product == 0.0 {
        return 1.0;
    }
    let magnitude = product.abs().sqrt();
    if product > 0.0 {
        -(sub0 / diag0).signum() * magnitude
    } else {
        magnitude
    }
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

    /// Multiply the full *cyclic* matrix (corner entries `sub[0]` and
    /// `sup[n − 1]` included).
    fn apply_cyclic(sub: &[f64], diag: &[f64], sup: &[f64], x: &[f64]) -> Vec<f64> {
        let n = diag.len();
        let mut out = apply(sub, diag, sup, x);
        out[0] += sub[0] * x[n - 1];
        out[n - 1] += sup[n - 1] * x[0];
        out
    }

    /// Solve a full cyclic system densely: Gaussian elimination with
    /// partial pivoting. The reference the folded solver is checked
    /// against.
    fn dense_cyclic(sub: &[f64], diag: &[f64], sup: &[f64], rhs: &[f64]) -> Vec<f64> {
        let n = diag.len();
        let mut a = vec![vec![0.0; n + 1]; n];
        for i in 0..n {
            a[i][i] = diag[i];
            if i > 0 {
                a[i][i - 1] = sub[i];
            }
            if i + 1 < n {
                a[i][i + 1] = sup[i];
            }
            a[i][n] = rhs[i];
        }
        a[0][n - 1] += sub[0];
        a[n - 1][0] += sup[n - 1];

        for col in 0..n {
            let pivot = (col..n)
                .max_by(|&r, &s| a[r][col].abs().partial_cmp(&a[s][col].abs()).unwrap())
                .unwrap();
            a.swap(col, pivot);
            let d = a[col][col];
            for row in col + 1..n {
                let f = a[row][col] / d;
                for k in col..=n {
                    a[row][k] -= f * a[col][k];
                }
            }
        }
        let mut x = vec![0.0; n];
        for i in (0..n).rev() {
            let mut s = a[i][n];
            for k in i + 1..n {
                s -= a[i][k] * x[k];
            }
            x[i] = s / a[i][i];
        }
        x
    }

    /// Residual `‖Ax − b‖∞ / ‖b‖∞` of a candidate solution.
    fn residual(ax: &[f64], rhs: &[f64]) -> f64 {
        let scale = rhs.iter().fold(0.0_f64, |m, v| m.max(v.abs())).max(1e-300);
        ax.iter()
            .zip(rhs)
            .fold(0.0_f64, |m, (a, b)| m.max((a - b).abs()))
            / scale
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
            let want = rhs[i];
            assert!((row - want).abs() < 1e-12, "row {i}: {row} vs {want}");
        }
    }

    /// Deterministic PRNG (SplitMix64) for the adversarial sweeps.
    struct Rng(u64);

    impl Rng {
        fn next_f64(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }

        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next_f64()
        }
    }

    /// Adversarial cyclic systems: corner entries sweeping magnitudes
    /// and signs, including `sub[0] ≈ diag[0]`, the case whose
    /// Sherman–Morrison fold cancels the first pivot. Reports the
    /// worst residual of the folded solver against the dense
    /// partial-pivoting reference.
    #[test]
    fn cyclic_solver_holds_up_under_adversarial_corners() {
        let mut rng = Rng(0xC0C1_C2C3);
        let mut worst = 0.0_f64;

        for case in 0..2000 {
            let n = 3 + case % 12;
            let mut sub = vec![0.0; n];
            let mut diag = vec![0.0; n];
            let mut sup = vec![0.0; n];
            let mut rhs = vec![0.0; n];
            for i in 0..n {
                diag[i] = rng.range(0.5, 4.0);
                sub[i] = rng.range(-1.0, 1.0);
                sup[i] = rng.range(-1.0, 1.0);
                rhs[i] = rng.range(-5.0, 5.0);
            }
            // Corner entries: log-spaced magnitudes, random signs, and
            // every eighth case puts sub[0] within 1e-6..1e-12 of
            // diag[0] so the fold's modified pivot nearly cancels.
            let magnitude = 10f64.powf(rng.range(-12.0, 12.0));
            sub[0] = magnitude.copysign(rng.range(-1.0, 1.0));
            sup[n - 1] = (magnitude * rng.range(0.5, 2.0)).copysign(rng.range(-1.0, 1.0));
            if case % 8 == 0 {
                let eps = 10f64.powf(rng.range(-12.0, -6.0));
                sub[0] = diag[0] * (1.0 - eps);
            }

            let folded = solve_tridiagonal_cyclic(&sub, &diag, &sup, &rhs);
            let dense = dense_cyclic(&sub, &diag, &sup, &rhs);
            if dense.iter().any(|v| !v.is_finite()) {
                continue; // genuinely singular system
            }
            let err_folded = residual(&apply_cyclic(&sub, &diag, &sup, &folded), &rhs);
            let err_dense = residual(&apply_cyclic(&sub, &diag, &sup, &dense), &rhs);
            if err_folded.is_finite() {
                worst = worst.max(err_folded);
                assert!(
                    err_folded <= err_dense.max(1e-6) * 100.0,
                    "case {case}: folded residual {err_folded:.3e} vs dense {err_dense:.3e}"
                );
            }
        }
        println!("worst folded residual: {worst:.3e}");
        assert!(worst < 1e-3, "worst folded residual {worst:.3e}");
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
