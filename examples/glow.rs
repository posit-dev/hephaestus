//! A glow as emphasis: the focus series is drawn twice — once blurred
//! through `DropShadowOnly` at zero offset (a halo of the series'
//! alpha, with no source), once crisp on top — over grey context
//! points. Writes `examples/glow.png` in the project root.

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::theme::ThemeColor;
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom};
use hephaestus::Renderer;

fn wobble(i: usize, salt: f64) -> f64 {
    ((i as f64 + salt) * 2.399_963).sin()
}

/// Context series: the background structure every panel member shares.
fn context_data() -> (Vec<f64>, Vec<f64>) {
    let n = 300;
    let mut x = Vec::with_capacity(n);
    let mut y = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / n as f64 * 10.0;
        x.push(t);
        y.push(5.0 + 2.5 * (t * 0.9).sin() + 1.1 * wobble(i, 1.7));
    }
    (x, y)
}

/// Focus series: the one being emphasized.
fn focus_data() -> (Vec<f64>, Vec<f64>) {
    let m = 28;
    let mut x = Vec::with_capacity(m);
    let mut y = Vec::with_capacity(m);
    for i in 0..m {
        let t = 1.0 + i as f64 / m as f64 * 8.0;
        x.push(t);
        y.push(5.0 + 2.5 * (t * 0.9).sin() + 0.3 * wobble(i, 4.2));
    }
    (x, y)
}

fn main() {
    let comp = || grid(1, 1, vec![Patch::new("p").into()]);
    let mut plot = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");

    // Context: grey, unfiltered.
    let (cx, cy) = context_data();
    let mut context = PointGeom::builder();
    context
        .set("x", cx)
        .set("y", cy)
        .set("size", 3.0_f64)
        .set("fill", rgb8(170, 170, 170));
    plot.add_geom(context.build());

    let (fx, fy) = focus_data();

    // The halo: the focus series' alpha, blurred and flooded with the
    // glow color, no source — drawn *larger* than the marks, so the
    // halo is a loose ring of light rather than the marks' own
    // silhouette (the one thing a single DropShadow layer cannot do).
    let mut halo = PointGeom::builder();
    halo.set("x", fx.clone())
        .set("y", fy.clone())
        .set("size", 9.0_f64)
        .set("fill", rgb8(30, 100, 180))
        .filter(agalma::filter::Filter::glow(
            agalma::pt(4.0),
            ThemeColor::Fixed(rgb8(60, 140, 230)),
        ));
    plot.add_geom(halo.build());

    // The marks themselves, crisp on top of their halo.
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
    view.render(renderer.scene(), Size::new(w as f64, h as f64), 96.0);

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let bg: Color = rgb8(255, 255, 255);
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");

    let path = std::env::current_dir().unwrap().join("examples/glow.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, None)
        .expect("write png");
    println!("wrote {}", path.display());
}
