//! Micro-benchmark of `DensityGeom::draw` — the per-redraw aggregation
//! cost the geom pays instead of rasterising one mark per row. Draws
//! against a no-op `SceneBuilder`, so the measurement is channel
//! resolution + binning + the colormap pass, not rasterisation.
//!
//! Sizes: 100k, 1M, 10M and 50M rows, each at a 1000×800 panel (800k
//! bins). Reports ns/row and ms/draw, best of 5 runs. A flat ns/row
//! across three orders of magnitude is the claim: redraw cost is O(n)
//! with no hidden per-mark work.
//!
//! Run with:
//!
//! ```sh
//! cargo run --release --example density_perf
//! ```

use std::hint::black_box;
use std::time::Instant;

use hephaestus::blend::BlendMode;
use hephaestus::brush::{Brush, Image, Sampling};
use hephaestus::geometry::{Affine, Rect};
use hephaestus::mesh::Mesh;
use hephaestus::path::{FillRule, Path};
use hephaestus::pick::PickId;
use hephaestus::plot::geom::DirectScaleResolver;
use hephaestus::plot::{DensityGeom, Geom, GeomContext};
use hephaestus::scene::{GlyphRun, SceneBuilder};
use hephaestus::shape::ShapeRegistry;
use hephaestus::stroke::Stroke;

/// A `SceneBuilder` that discards everything. The `black_box` on the
/// pick id keeps the draw calls themselves from being optimised away.
struct NullScene;

impl SceneBuilder for NullScene {
    fn clear(&mut self) {}

    fn fill(
        &mut self,
        _rule: FillRule,
        _transform: Affine,
        _brush: &Brush,
        _brush_transform: Option<Affine>,
        _path: &Path,
        pick_id: PickId,
    ) {
        black_box(pick_id);
    }

    fn stroke(
        &mut self,
        _stroke: &Stroke,
        _transform: Affine,
        _brush: &Brush,
        _brush_transform: Option<Affine>,
        _path: &Path,
        pick_id: PickId,
    ) {
        black_box(pick_id);
    }

    fn draw_image(
        &mut self,
        _image: &Image,
        _transform: Affine,
        _sampling: Sampling,
        _alpha: f32,
        pick_id: PickId,
    ) {
        black_box(pick_id);
    }

    fn draw_glyphs(&mut self, _run: &GlyphRun<'_>, pick_id: PickId) {
        black_box(pick_id);
    }

    fn draw_mesh(&mut self, _mesh: &Mesh, _transform: Affine, pick_id: PickId) {
        black_box(pick_id);
    }

    fn push_layer(&mut self, _blend: BlendMode, _alpha: f32, _transform: Affine, _clip: &Path) {}

    fn pop_layer(&mut self) {}
}

const RUNS: usize = 5;

/// Uniform-ish points over the unit square without a RNG dependency —
/// two coprime sawtooths, the same trick `geom_perf` uses.
fn scatter(n: usize) -> (Vec<f64>, Vec<f64>) {
    let x: Vec<f64> = (0..n).map(|i| (i % 1000) as f64 / 1000.0).collect();
    let y: Vec<f64> = (0..n)
        .map(|i| ((i * 7919) % 1000) as f64 / 1000.0)
        .collect();
    (x, y)
}

fn bench(n: usize, ctx: &GeomContext<'_>, fill_bound_ctx: &GeomContext<'_>) {
    let (x, y) = scatter(n);
    // A fresh geom per timed draw: a long-lived geom's memo turns every
    // repeat into a hit, so cold aggregation is only measurable on a
    // geom that has never drawn. The build itself is channel moves, no
    // per-row work, and stays outside the timer.
    let build = || {
        DensityGeom::builder()
            .set("x", x.clone())
            .set("y", y.clone())
            .set("fill", hephaestus::color::rgb8(40, 90, 180))
            .build()
    };
    let mut scene = NullScene;

    let mut best = f64::INFINITY;
    for _ in 0..RUNS {
        let geom = build();
        let t = Instant::now();
        geom.draw(&mut scene, ctx);
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "n = {n:>9}  alpha ramp   {:>7.2} ns/row   {:>8.2} ms/draw",
        best * 1e9 / n as f64,
        best * 1e3,
    );

    // The same cold draw with a continuous ramp bound to "fill", so the
    // per-bin scale lookup is priced too.
    let mut best = f64::INFINITY;
    for _ in 0..RUNS {
        let geom = build();
        let t = Instant::now();
        geom.draw(&mut scene, fill_bound_ctx);
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "n = {n:>9}  colour scale {:>7.2} ns/row   {:>8.2} ms/draw",
        best * 1e9 / n as f64,
        best * 1e3,
    );

    // Warm redraw: nothing the aggregation reads has changed, so the
    // memo hits and the draw is a key build + compare. This is the floor
    // a host pays to repaint a static frame.
    let geom = build();
    geom.draw(&mut scene, ctx);
    let mut best = f64::INFINITY;
    for _ in 0..RUNS {
        let t = Instant::now();
        geom.draw(&mut scene, ctx);
        best = best.min(t.elapsed().as_secs_f64());
    }
    println!(
        "n = {n:>9}  warm redraw  {:>7.4} ns/row   {:>8.4} ms/draw",
        best * 1e9 / n as f64,
        best * 1e3,
    );
}

fn main() {
    use hephaestus::color::rgb8;
    use hephaestus::plot::scale;

    let shapes = ShapeRegistry::with_builtins();
    let panel = Rect::new(0.0, 0.0, 1000.0, 800.0);

    // Raw fractions, no position scales: isolates the binning pass from
    // scale mapping (which `geom_perf` already prices per row).
    let plain = DirectScaleResolver::new();
    let ctx = GeomContext::new(panel, 96.0, &shapes, &plain);

    let ramp = scale::continuous(0.0..=1.0).range_colors([rgb8(248, 248, 252), rgb8(8, 48, 107)]);
    let with_fill = DirectScaleResolver::new().with("fill", &ramp);
    let fill_bound_ctx = GeomContext::new(panel, 96.0, &shapes, &with_fill);

    for n in [100_000usize, 1_000_000, 10_000_000, 50_000_000] {
        bench(n, &ctx, &fill_bound_ctx);
    }
}
