//! Side-by-side visual review of the three spline-polygon geoms: the
//! same control polygon smoothed into a closed B-spline, a closed S9
//! spline, and a closed Catmull-Rom spline. The B-spline approximates
//! its control polygon; the other two interpolate every vertex. A
//! fourth panel shows the plain `PolygonGeom` for reference.
//!
//! Renders `polygon_spline.png` (1600×500): each panel fills and
//! strokes the smoothed ring, with the control polygon's vertices
//! marked.

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::{
    scale, Plot, PlotComposition, PointGeom, PolygonBSplineGeom, PolygonCatmullRomGeom,
    PolygonGeom, PolygonS9Geom,
};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn comp() -> hephaestus::composition::Composition {
    beside(
        Patch::new("a"),
        beside(Patch::new("b"), beside(Patch::new("c"), Patch::new("d"))),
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

/// Which geom a panel draws.
enum Kind {
    Polygon,
    BSpline,
    S9,
    CatmullRom,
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

    // A lopsided control polygon: sharp turns and uneven edge lengths
    // are where the families disagree.
    let xs = vec![1.0_f64, 3.5, 5.2, 6.0, 8.5, 6.5, 4.0, 1.5];
    let ys = vec![2.0_f64, 8.0, 3.0, 6.5, 7.5, 2.0, 1.5, 5.0];

    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .with_plot(panel("a", "Polygon (reference)", &xs, &ys, &Kind::Polygon))
        .with_plot(panel(
            "b",
            "B-spline (approximating)",
            &xs,
            &ys,
            &Kind::BSpline,
        ))
        .with_plot(panel("c", "S9 (interpolating, G2)", &xs, &ys, &Kind::S9))
        .with_plot(panel(
            "d",
            "Catmull-Rom (interpolating, C1)",
            &xs,
            &ys,
            &Kind::CatmullRom,
        ));
    panic_on_issues(view.validate());
    render_to(&mut canvas, &mut view, "examples/polygon_spline.png");
}

/// One panel of the comparison: one filled + stroked polygon geom
/// plus the control polygon's vertices.
fn panel(plot_id: &str, title: &str, xs: &[f64], ys: &[f64], kind: &Kind) -> Plot {
    let mut plot = Plot::new(&comp(), plot_id)
        .title(title)
        .bind("x", "x")
        .bind("y", "y");
    let fill = rgb8(150, 190, 235);
    let stroke = rgb8(40, 60, 140);
    match kind {
        Kind::Polygon => plot.add_geom(
            PolygonGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("fill", fill)
                .set("stroke", stroke)
                .set("linewidth", 2.0_f64)
                .build(),
        ),
        Kind::BSpline => plot.add_geom(
            PolygonBSplineGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("fill", fill)
                .set("stroke", stroke)
                .set("linewidth", 2.0_f64)
                .build(),
        ),
        Kind::S9 => plot.add_geom(
            PolygonS9Geom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("fill", fill)
                .set("stroke", stroke)
                .set("linewidth", 2.0_f64)
                .build(),
        ),
        Kind::CatmullRom => plot.add_geom(
            PolygonCatmullRomGeom::builder()
                .set("x", xs.to_vec())
                .set("y", ys.to_vec())
                .set("fill", fill)
                .set("stroke", stroke)
                .set("linewidth", 2.0_f64)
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
