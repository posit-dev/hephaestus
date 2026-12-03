//! Side-by-side visual review of `S9Geom` against `BSplineGeom`: the
//! same control points through both spline geoms. The B-spline
//! approximates its control polygon; the S9 spline interpolates it
//! (every control point lies on the curve, G2 at each one). Point
//! markers over both make the difference readable at a glance.
//!
//! Renders, both 1200×500 with full chrome:
//!
//! - `s9_1_vs_bspline.png` — a gentle control polygon. The two curves
//!   are close; the interior control points show the B-spline pulling
//!   toward them while the S9 curve passes through.
//! - `s9_2_zigzag.png` — an alternating control polygon, where
//!   approximating and interpolating differ the most: the B-spline
//!   smooths the peaks away, the S9 curve threads every one.

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::{scale, BSplineGeom, Plot, PlotComposition, PointGeom, S9Geom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn comp() -> hephaestus::composition::Composition {
    beside(Patch::new("bspline"), Patch::new("s9"))
}

/// Render target parameters shared by every panel of the example.
struct Canvas<'a> {
    renderer: &'a mut VelloRenderer,
    w: u32,
    h: u32,
    dpi: f64,
    bg: Color,
}

fn main() {
    let (w, h) = (1200u32, 500u32);
    let dpi = 96.0;

    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    let bg: Color = rgb8(248, 248, 252);
    let mut canvas = Canvas {
        renderer: &mut renderer,
        w,
        h,
        dpi,
        bg,
    };

    gentle(&mut canvas);
    zigzag(&mut canvas);
}

/// One panel of the comparison: both geoms plus the control points,
/// in matching colours across the pair.
fn panel(plot_id: &str, title: &str, xs: &[f64], ys: &[f64], s9: bool) -> Plot {
    let mut plot = Plot::new(&comp(), plot_id)
        .title(title)
        .bind("x", "x")
        .bind("y", "y");
    if s9 {
        plot.add_geom(
            S9Geom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("stroke", rgb8(40, 60, 140))
                .set("linewidth", 3.0_f64)
                .build(),
        );
    } else {
        plot.add_geom(
            BSplineGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("stroke", rgb8(40, 60, 140))
                .set("linewidth", 3.0_f64)
                .build(),
        );
    }
    plot.add_geom(
        PointGeom::builder()
            .set("x", xs.to_vec())
            .set("y", ys.to_vec())
            .set("shape", "circle")
            .set("size", 6.0_f64)
            .set("fill", rgb8(220, 60, 90))
            .set("stroke", rgb8(40, 40, 40))
            .build(),
    );
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("x"));
    plot.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)).title("y"));
    plot
}

/// One comparison render: both panels share the scales so the curves
/// overlay the same data space.
fn compare(
    canvas: &mut Canvas<'_>,
    xs: Vec<f64>,
    ys: Vec<f64>,
    domain: std::ops::RangeInclusive<f64>,
    range: std::ops::RangeInclusive<f64>,
    out: &str,
) {
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(domain))
        .add_scale("y", scale::continuous(range))
        .with_plot(panel(
            "bspline",
            "B-spline (approximating)",
            &xs,
            &ys,
            false,
        ))
        .with_plot(panel("s9", "S9 (interpolating)", &xs, &ys, true));
    panic_on_issues(view.validate());
    render_to(canvas, &mut view, out);
}

// ── Render 1: gentle control polygon ──
//
// The everyday case. The curves shadow each other; the interior
// control points are where they part — the B-spline's curve hangs
// off them, the S9 curve threads them.
fn gentle(canvas: &mut Canvas<'_>) {
    let xs = vec![0.5_f64, 2.0, 4.0, 5.5, 7.0, 9.0];
    let ys = vec![2.0_f64, 7.5, 3.0, 6.0, 2.5, 8.0];
    compare(
        canvas,
        xs,
        ys,
        0.0..=10.0,
        0.0..=10.0,
        "examples/s9_1_vs_bspline.png",
    );
}

// ── Render 2: zigzag ──
//
// Alternating heights: the sharpest contrast between the two
// families. The B-spline cuts every peak; the S9 curve passes
// through each one and stays curvature-continuous doing it.
fn zigzag(canvas: &mut Canvas<'_>) {
    let xs = vec![0.5_f64, 1.8, 3.1, 4.4, 5.7, 7.0, 8.3, 9.5];
    let ys = vec![2.0_f64, 8.0, 1.5, 8.5, 1.5, 8.5, 2.0, 7.0];
    compare(
        canvas,
        xs,
        ys,
        0.0..=10.0,
        0.0..=10.0,
        "examples/s9_2_zigzag.png",
    );
}

// ── Helpers ──

fn panic_on_issues<T: std::fmt::Debug>(issues: Vec<T>) {
    if !issues.is_empty() {
        panic!("validate() reported issues: {issues:?}");
    }
}

fn render_to(canvas: &mut Canvas<'_>, view: &mut PlotComposition, out_relative: &str) {
    let (w, h, dpi) = (canvas.w, canvas.h, canvas.dpi);
    {
        let scene = canvas.renderer.scene();
        scene.clear();
        view.render(scene, Size::new(w as f64, h as f64), dpi);
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    canvas
        .renderer
        .render_to_buffer(w, h, canvas.bg, &mut pixels)
        .expect("render");
    let path = std::env::current_dir().unwrap().join(out_relative);
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, Some(dpi))
        .expect("write png");
    println!("wrote {}", path.display());
}
