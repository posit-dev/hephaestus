//! Randomized measurement harness for the S9 solver, test-only.
//!
//! Generates knot polygons across a spread of shapes — random walks,
//! near-collinear runs, tight clusters — and reports aggregate solve
//! statistics. The numbers characterize changes to the solver's root
//! tests and linear algebra: a change that sends more polygons into
//! failure is a regression, whatever it does for accuracy. Run with
//! `--nocapture` to see the statistics.

use super::solve::{solve_closed, solve_open};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Times the coupled Newton solve fell back to the sweeps.
static FALLBACK_ENTRIES: AtomicUsize = AtomicUsize::new(0);

/// Times a coupled Newton step came out non-finite.
static NONFINITE_STEPS: AtomicUsize = AtomicUsize::new(0);

/// Instrumentation hook for `solve.rs`: one fallback-sweep entry.
pub(crate) fn note_fallback_entry() {
    FALLBACK_ENTRIES.fetch_add(1, Ordering::Relaxed);
}

/// Instrumentation hook for `solve.rs`: one non-finite Newton step.
pub(crate) fn note_nonfinite_step() {
    NONFINITE_STEPS.fetch_add(1, Ordering::Relaxed);
}

/// Read and reset the counters.
fn take_counters() -> (usize, usize) {
    (
        FALLBACK_ENTRIES.swap(0, Ordering::Relaxed),
        NONFINITE_STEPS.swap(0, Ordering::Relaxed),
    )
}

/// Deterministic PRNG (SplitMix64) so the batch is reproducible.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[lo, hi)`.
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Knot-count range of the generated polygons.
const MIN_KNOTS: usize = 3;
const MAX_KNOTS: usize = 50;

/// One generated polygon per index, cycling through shape families:
/// random walk, near-collinear, tight cluster.
fn generate(count: usize, seed: u64) -> Vec<Vec<(f64, f64)>> {
    let mut rng = Rng(seed);
    let mut out = Vec::with_capacity(count);

    for i in 0..count {
        let n = MIN_KNOTS + (rng.next_u64() as usize) % (MAX_KNOTS - MIN_KNOTS + 1);
        let mut knots = Vec::with_capacity(n);

        match i % 3 {
            0 => {
                // Random walk in a unit box.
                let (mut x, mut y) = (rng.next_f64(), rng.next_f64());
                for _ in 0..n {
                    knots.push((x, y));
                    x += rng.range(-0.3, 0.3);
                    y += rng.range(-0.3, 0.3);
                }
            }
            1 => {
                // Near-collinear: monotone x, tiny y jitter.
                let mut x = rng.next_f64();
                let slope = rng.range(-0.05, 0.05);
                for _ in 0..n {
                    knots.push((x, slope * x + rng.range(-1e-3, 1e-3)));
                    x += rng.range(1e-3, 0.2);
                }
            }
            _ => {
                // Tight cluster: all knots within a small disk, so
                // chord lengths span several orders of magnitude.
                let (cx, cy) = (rng.next_f64(), rng.next_f64());
                for _ in 0..n {
                    let r = rng.range(1e-6, 1e-2);
                    let a = rng.range(0.0, std::f64::consts::TAU);
                    knots.push((cx + r * a.cos(), cy + r * a.sin()));
                }
            }
        }

        out.push(knots);
    }

    out
}

/// Solve statistics over a batch of polygons.
#[derive(Default, Debug)]
struct Batch {
    solved: usize,
    failed: usize,
}

impl Batch {
    fn rate(&self) -> f64 {
        self.failed as f64 / (self.solved + self.failed) as f64
    }
}

/// Solve every polygon open and closed; return the two tallies.
fn run(polygons: &[Vec<(f64, f64)>]) -> (Batch, Batch) {
    let mut open = Batch::default();
    let mut closed = Batch::default();

    for knots in polygons {
        match solve_open(knots) {
            Some(_) => open.solved += 1,
            None => open.failed += 1,
        }
        match solve_closed(knots) {
            Some(_) => closed.solved += 1,
            None => closed.failed += 1,
        }
    }

    (open, closed)
}

/// Solve a generated batch and assert a healthy failure rate. The
/// families are all solvable in principle; a healthy solver fails
/// essentially none of them.
fn check(count: usize, seed: u64) {
    let polygons = generate(count, seed);
    take_counters();
    let (open, closed) = run(&polygons);
    let (fallbacks, nonfinite) = take_counters();
    println!(
        "open:   {open:?} (failure rate {:.2}%)\nclosed: {closed:?} (failure rate {:.2}%)\n\
         fallback entries: {fallbacks}; non-finite Newton steps: {nonfinite}",
        open.rate() * 100.0,
        closed.rate() * 100.0,
    );

    assert!(
        open.rate() < 0.02,
        "open failure rate {:.2}% too high",
        open.rate() * 100.0
    );
    assert!(
        closed.rate() < 0.02,
        "closed failure rate {:.2}% too high",
        closed.rate() * 100.0
    );
}

#[test]
fn batch_solve_statistics() {
    check(30, 0x5EED_0001);
}

/// The measurement-sized run: slow in a debug build, so ignored by
/// default. `cargo test --lib s9::batch -- --ignored --nocapture`.
#[test]
#[ignore]
fn batch_solve_statistics_large() {
    check(600, 0x5EED_0002);
}
