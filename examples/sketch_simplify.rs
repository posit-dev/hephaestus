//! Why the sketch mutator has a simplification tolerance: one densely
//! sampled curve (2000 points) sketched at increasing tolerances. With
//! none, every vertex takes its own noise and the line turns fuzzy;
//! decimated first, the same noise reads as a smooth hand-drawn wobble.
//!
//! ```sh
//! cargo run --example sketch_simplify
//! cargo run --example sketch_simplify --features svg   # also emits .svg
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Element, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::mutator::{MutatorScope, Sketch};
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{scale, LineGeom, Plot, PlotComposition};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn main() {
    let (w, h) = (1100u32, 320u32);
    let dpi = 96.0;
    let size = Size::new(w as f64, h as f64);

    // A dense, near-smooth curve: fine ripple on a slow sine.
    let n = 2000;
    let xs: Vec<f64> = (0..n).map(|i| i as f64 * 10.0 / (n - 1) as f64).collect();
    let ys: Vec<f64> = xs
        .iter()
        .map(|x| 5.0 + 3.0 * x.sin() + 0.05 * (x * 40.0).sin())
        .collect();

    let cols = [
        ("no simplification", 0.0),
        ("0.5 pt", 0.5),
        ("1.5 pt", 1.5),
        ("4 pt", 4.0),
    ];

    let names: Vec<String> = (0..cols.len()).map(|i| format!("p{i}")).collect();
    let cells: Vec<Element> = names.iter().map(|n| Patch::new(n.clone()).into()).collect();
    let comp = grid(1, cols.len(), cells);

    let mut view = PlotComposition::new(&comp)
        .theme(Theme::minimal())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .title("One dense curve, sketched: simplification tolerance grows left to right");

    for (i, (label, tolerance)) in cols.iter().enumerate() {
        let mut plot = Plot::new(&comp, &names[i])
            .bind("x", "x")
            .bind("y", "y")
            .subtitle(format!("simplification: {label}"));
        plot.add_geom(
            LineGeom::builder()
                .set("x", xs.clone())
                .set("y", ys.clone())
                .set("stroke", rgb8(40, 40, 40))
                .set("linewidth", 1.5_f64)
                .build(),
        );
        plot.set_scene_mutator(
            MutatorScope::Geoms,
            Sketch::new()
                .with_seed(11)
                .with_stroke_passes(1)
                .with_simplification(*tolerance),
        );
        plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
        view = view.with_plot(plot);
    }

    // Raster.
    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    {
        let scene = renderer.scene();
        scene.clear();
        view.render(scene, size, dpi);
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    renderer
        .render_to_buffer(w, h, Color::WHITE, &mut pixels)
        .expect("render");
    hephaestus::image::write_png(
        "examples/sketch_simplify.png",
        w,
        h,
        &pixels,
        PngCompression::Balanced,
        None,
    )
    .expect("write png");
    println!("examples/sketch_simplify.png");

    // Vector: the same mutation rides the SVG backend unchanged.
    #[cfg(feature = "svg")]
    {
        use hephaestus::backend::svg::{write_svg, SvgConfig, SvgScene};
        let mut svg =
            SvgScene::with_config(size, dpi, SvgConfig::new().background(Some(Color::WHITE)));
        view.render(&mut svg, size, dpi);
        write_svg("examples/sketch_simplify.svg", &svg).expect("write svg");
        println!("examples/sketch_simplify.svg");
    }
}
