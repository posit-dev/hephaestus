//! Side-by-side visual review of `CatmullRomGeom` against the two
//! other spline geoms: the same control points through all three.
//! The B-spline approximates its control polygon; Catmull-Rom and S9
//! both interpolate it — Catmull-Rom with local tangents (C1 at each
//! knot), S9 with a global curvature solve (G2 at each one). Point
//! markers over all three make the differences readable at a glance.
//!
//! Renders, both 1600×500 with full chrome:
//!
//! - `catmull_rom_1_families.png` — the three spline families over a
//!   gentle control polygon. The interpolating pair threads every
//!   control point; the Catmull-Rom and S9 curves part where local
//!   and global tangents disagree.
//! - `catmull_rom_2_alpha.png` — the three `alpha` flavours
//!   (uniform 0.0, centripetal 0.5, chordal 1.0) **overlaid in one
//!   panel**, where the difference is directly visible: the uniform
//!   flavour gives every segment the same parameter length and bulges
//!   widest, chordal hugs the short edges tightest.

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch, Span};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::{
    scale, BSplineGeom, CatmullRomGeom, Plot, PlotComposition, PointGeom, S9Geom,
};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn comp() -> hephaestus::composition::Composition {
    beside(
        Patch::new("left"),
        beside(Patch::new("mid"), Patch::new("right")),
    )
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
    let (w, h) = (1600u32, 500u32);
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

    families(&mut canvas);
    alpha_flavours(&mut canvas);
}

/// Which spline geom a panel draws.
enum Kind {
    BSpline,
    CatmullRom(f64),
    S9,
}

/// One panel of the comparison: one spline geom plus the control
/// points, in matching colours across the panels.
fn panel(plot_id: &str, title: &str, xs: &[f64], ys: &[f64], kind: &Kind) -> Plot {
    let mut plot = Plot::new(&comp(), plot_id)
        .title(title)
        .bind("x", "x")
        .bind("y", "y");
    let stroke = rgb8(40, 60, 140);
    match kind {
        Kind::BSpline => plot.add_geom(
            BSplineGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("stroke", stroke)
                .set("linewidth", 3.0_f64)
                .build(),
        ),
        Kind::CatmullRom(alpha) => plot.add_geom(
            CatmullRomGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("alpha", *alpha)
                .set("stroke", stroke)
                .set("linewidth", 3.0_f64)
                .build(),
        ),
        Kind::S9 => plot.add_geom(
            S9Geom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("stroke", stroke)
                .set("linewidth", 3.0_f64)
                .build(),
        ),
    };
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

/// One comparison render: all panels share the scales so the curves
/// overlay the same data space.
fn compare(
    canvas: &mut Canvas<'_>,
    xs: Vec<f64>,
    ys: Vec<f64>,
    panels: [(&str, &str, Kind); 3],
    out: &str,
) {
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0));
    for (id, title, kind) in &panels {
        view = view.with_plot(panel(id, title, &xs, &ys, kind));
    }
    panic_on_issues(view.validate());
    render_to(canvas, &mut view, out);
}

// ── Render 1: the three spline families ──
//
// B-spline, Catmull-Rom and S9 over one gentle control polygon. The
// interpolating pair threads every control point where the B-spline
// hangs off them; between themselves, the Catmull-Rom curve's local
// tangents and the S9 curve's global ones disagree most right after a
// sharp direction change.
fn families(canvas: &mut Canvas<'_>) {
    let xs = vec![0.5_f64, 2.0, 4.0, 5.5, 7.0, 9.0];
    let ys = vec![2.0_f64, 7.5, 3.0, 6.0, 2.5, 8.0];
    compare(
        canvas,
        xs,
        ys,
        [
            ("left", "B-spline (approximating)", Kind::BSpline),
            (
                "mid",
                "Catmull-Rom (interpolating, C1)",
                Kind::CatmullRom(0.5),
            ),
            ("right", "S9 (interpolating, G2)", Kind::S9),
        ],
        "examples/catmull_rom_1_families.png",
    );
}

// ── Render 2: alpha flavours, overlaid ──
//
// The same control polygon through all three `alpha` values in one
// panel — the differences are a few percent of the panel and wash out
// in a side-by-side, so here they share one pair of axes. The uniform
// flavour (0.0) gives every segment the same parameter length and
// bulges widest across the short middle edge; chordal (1.0)
// apportions parameter by chord length and stays tightest.
fn alpha_flavours(canvas: &mut Canvas<'_>) {
    let xs = vec![0.5_f64, 3.0, 5.0, 5.6, 7.5, 9.5];
    let ys = vec![2.0_f64, 7.5, 2.0, 6.5, 2.5, 8.0];

    let comp_one = hephaestus::composition::Composition::empty(1, 1).place(
        1,
        1,
        Span::cell(),
        Patch::new("p"),
    );
    let mut plot = Plot::new(&comp_one, "p")
        .title("alpha: uniform 0.0 (blue) · centripetal 0.5 (orange) · chordal 1.0 (green)")
        .bind("x", "x")
        .bind("y", "y");
    for (alpha, stroke) in [
        (0.0_f64, rgb8(40, 60, 180)),
        (0.5, rgb8(220, 130, 30)),
        (1.0, rgb8(30, 140, 80)),
    ] {
        plot.add_geom(
            CatmullRomGeom::builder()
                .set("x", xs.clone())
                .set("y", ys.clone())
                .set("alpha", alpha)
                .set("stroke", stroke)
                .set("linewidth", 2.5_f64)
                .build(),
        );
    }
    plot.add_geom(
        PointGeom::builder()
            .set("x", xs.clone())
            .set("y", ys.clone())
            .set("shape", "circle")
            .set("size", 6.0_f64)
            .set("fill", rgb8(220, 60, 90))
            .set("stroke", rgb8(40, 40, 40))
            .build(),
    );
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("x"));
    plot.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)).title("y"));

    let mut view = PlotComposition::new(&comp_one)
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .with_plot(plot);
    panic_on_issues(view.validate());
    render_to(canvas, &mut view, "examples/catmull_rom_2_alpha.png");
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
