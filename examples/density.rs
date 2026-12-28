//! End-to-end visual sanity for `DensityGeom`: the same 400k-row scatter
//! drawn two ways, side by side.
//!
//! - `density_1_fraction.png` — left: `PointGeom` with translucent
//!   markers (what overplotting looks like when every row draws); right:
//!   `DensityGeom` binning the same rows to the panel's own pixel grid,
//!   log-compressed and mapped through a continuous colour ramp, with a
//!   colorbar in fractions of the densest bin.
//! - `density_2_counts.png` — the same figure after reading the geom's
//!   `last_aggregation()` and pinning the ramp's domain to the observed
//!   `max_count`: the geom feeds raw counts (`"value" = "count"`) and
//!   the colorbar reads in rows per bin.
//!
//! The density panel re-bins on every render at whatever size the solver
//! gave it, so the aggregation is always exactly the output resolution.
//!
//! Run with the sparse-strips backend — the point panel's 400k marks are
//! past the compute-shader backend's draw cap:
//!
//! ```sh
//! cargo run --release --example density --no-default-features --features vello-hybrid,png
//! ```

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::{scale, DensityGeom, Legend, Plot, PlotComposition, PointGeom};
use hephaestus::scales::chrome::{AxisSide, LegendSide};
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

/// Rows in the scatter. Past ~100k the point panel is a solid mass; the
/// density panel's cost is one O(n) binning pass regardless.
const N: usize = 400_000;

/// A deterministic PRNG (SplitMix64) — no external dependency for one
/// example's worth of noise.
struct Rng(u64);

impl Rng {
    /// The next uniform in `[0, 1)`.
    fn uniform(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A standard normal via Box-Muller.
    fn normal(&mut self) -> f64 {
        let u1 = self.uniform().max(1e-12);
        let u2 = self.uniform();
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// Two Gaussian clusters over a faint uniform background.
fn scatter(n: usize) -> (Vec<f64>, Vec<f64>) {
    let mut rng = Rng(42);
    let mut xs = Vec::with_capacity(n);
    let mut ys = Vec::with_capacity(n);
    for _ in 0..n {
        let (x, y) = match rng.uniform() {
            u if u < 0.45 => (3.0 + 0.9 * rng.normal(), 3.0 + 0.9 * rng.normal()),
            u if u < 0.85 => (6.5 + 1.3 * rng.normal(), 6.0 + 0.7 * rng.normal()),
            _ => (10.0 * rng.uniform(), 10.0 * rng.uniform()),
        };
        xs.push(x);
        ys.push(y);
    }
    (xs, ys)
}

fn main() {
    let (w, h) = (1200u32, 560u32);
    let dpi = 96.0;
    let comp = || beside(Patch::new("points"), Patch::new("density"));

    let (xs, ys) = scatter(N);

    // Left: one translucent marker per row. Alpha stacking makes the
    // dense core saturate and hides the distribution's shape.
    let mut plot_points = Plot::new(&comp(), "points").bind("x", "x").bind("y", "y");
    plot_points.add_geom(
        PointGeom::builder()
            .set("x", xs.clone())
            .set("y", ys.clone())
            .set("fill", rgb8(40, 90, 180))
            .set("fill_opacity", 0.05_f64)
            .set("size", 2.0_f64)
            .build(),
    );
    plot_points.set_title(format!("{N} points, one marker per row"));
    plot_points.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plot_points.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)));

    // Right: the same rows binned to the panel's pixel grid. The "fill"
    // binding maps normalised density t ∈ [0, 1] through a ramp; "log"
    // keeps the sparse background visible next to the dense cores.
    let mut plot_density = Plot::new(&comp(), "density")
        .bind("x", "x")
        .bind("y", "y")
        .bind("fill", "density_ramp");
    plot_density.add_geom(
        DensityGeom::builder()
            .set("x", xs)
            .set("y", ys)
            .set("transform", "log")
            .build(),
    );
    plot_density.set_title("The same rows, binned to the panel's pixels");
    plot_density.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plot_density.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)));
    // The ramp is a registered scale, so a colorbar needs nothing from
    // the geom: the labels read as fractions of the densest bin, which
    // is what t is.
    plot_density.add_legend(
        Legend::colorbar("density_ramp")
            .side(LegendSide::Right)
            .title("density\n(frac. of max)"),
    );
    let density_geom_id = plot_density.geom_ids().next().expect("one geom");

    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .add_scale(
            "density_ramp",
            scale::continuous(0.0..=1.0).range_colors([
                rgb8(248, 248, 252),
                rgb8(158, 202, 225),
                rgb8(49, 130, 189),
                rgb8(8, 48, 107),
            ]),
        )
        .with_plot(plot_points)
        .with_plot(plot_density);

    let issues = view.validate();
    if !issues.is_empty() {
        panic!("validate() reported issues: {issues:?}");
    }

    let mut renderer = HybridRenderer::new().expect("hybrid renderer init");
    let bg: Color = rgb8(248, 248, 252);

    // ── Render 1: normalised density, colorbar in fractions of the
    // densest bin. ──
    render_to(
        &mut renderer,
        &mut view,
        w,
        h,
        dpi,
        bg,
        "examples/density_1_fraction.png",
    );

    // ── Render 2: the same figure in counts. The geom's last
    // aggregation reports the observed range; pin the ramp's domain to
    // it and switch the geom to feed raw counts, so the colorbar reads
    // in rows per bin. ──
    let mut max_count = 0.0_f64;
    view.update_plot("density", |p| {
        p.update_geom::<DensityGeom>(density_geom_id, |g| {
            max_count = g.last_aggregation().expect("drawn once").max_count;
            g.set("value", "count");
        });
        p.clear_legends();
        p.add_legend(
            Legend::colorbar("density_ramp")
                .side(LegendSide::Right)
                .title("rows per bin"),
        );
    });
    view.update_scale("density_ramp", |s| s.set_domain_continuous(0.0, max_count));
    render_to(
        &mut renderer,
        &mut view,
        w,
        h,
        dpi,
        bg,
        "examples/density_2_counts.png",
    );
}

fn render_to(
    renderer: &mut HybridRenderer,
    view: &mut PlotComposition,
    w: u32,
    h: u32,
    dpi: f64,
    bg: Color,
    out_relative: &str,
) {
    {
        let scene = renderer.scene();
        scene.clear();
        view.render(scene, Size::new(w as f64, h as f64), dpi);
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");
    let path = std::env::current_dir().unwrap().join(out_relative);
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, Some(dpi))
        .expect("write png");
    println!("wrote {}", path.display());
}
