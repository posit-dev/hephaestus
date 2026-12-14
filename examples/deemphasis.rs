//! Blur as de-emphasis: a context layer of soft grey points behind a
//! crisp focus series — the analytical use of a geom-level filter.
//! One blur layer wraps the whole context geom, so neighbouring glows
//! merge instead of reading as individual marks. Writes
//! `examples/deemphasis.png` in the project root.

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom};
use hephaestus::Renderer;

/// A deterministic wobble, so the two series land differently without
/// pulling in a random generator.
fn wobble(i: usize, salt: f64) -> f64 {
    ((i as f64 + salt) * 2.399_963).sin()
}

fn main() {
    let comp = || grid(1, 1, vec![Patch::new("p").into()]);
    let mut plot = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");

    // Context: 400 points of background structure, drawn grey and
    // blurred — visible as shape, gone as detail.
    let n = 400;
    let (mut cx, mut cy) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for i in 0..n {
        let t = i as f64 / n as f64 * 10.0;
        cx.push(t);
        cy.push(5.0 + 2.5 * (t * 0.9).sin() + 1.2 * wobble(i, 1.7));
    }
    let mut context = PointGeom::builder();
    context
        .set("x", cx)
        .set("y", cy)
        .set("size", 3.0_f64)
        .set("fill", rgb8(120, 120, 120))
        .filter(agalma::filter::Filter::blur(agalma::pt(2.0)));
    plot.add_geom(context.build());

    // Focus: 24 points of the series under discussion, crisp on top.
    let m = 24;
    let (mut fx, mut fy) = (Vec::with_capacity(m), Vec::with_capacity(m));
    for i in 0..m {
        let t = 1.0 + i as f64 / m as f64 * 8.0;
        fx.push(t);
        fy.push(5.0 + 2.5 * (t * 0.9).sin() + 0.35 * wobble(i, 4.2));
    }
    let mut focus = PointGeom::builder();
    focus
        .set("x", fx)
        .set("y", fy)
        .set("size", 5.0_f64)
        .set("fill", rgb8(30, 100, 180));
    plot.add_geom(focus.build());

    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .with_plot(plot);

    let (w, h) = (720u32, 420u32);
    let mut renderer = HybridRenderer::new().expect("hybrid renderer init");
    view.render(r_scene(&mut renderer), Size::new(w as f64, h as f64), 96.0);

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let bg: Color = rgb8(255, 255, 255);
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");

    let path = std::env::current_dir()
        .unwrap()
        .join("examples/deemphasis.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, None)
        .expect("write png");
    println!("wrote {}", path.display());
}

/// Borrow the renderer's scene for the composition render.
fn r_scene(renderer: &mut HybridRenderer) -> &mut dyn hephaestus::SceneBuilder {
    renderer.scene()
}
