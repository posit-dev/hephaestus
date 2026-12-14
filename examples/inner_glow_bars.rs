//! Inner glow on geom marks: a bar chart whose bars are chiseled —
//! each bar's edge carries the glow color, fading inward. One blur
//! layer wraps the whole geom: the silhouette is derived from the
//! geom's own recorded draw, so the effect is group-priced, not
//! per-bar. Writes `examples/inner_glow_bars.png` in the project root.

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::theme::ThemeColor;
use hephaestus::plot::{scale, Plot, PlotComposition, RectGeom};
use hephaestus::Renderer;

fn main() {
    let comp = || grid(1, 1, vec![Patch::new("p").into()]);
    let mut plot = Plot::new(&comp(), "p")
        .bind("x", "x")
        .bind("x2", "x")
        .bind("y", "y")
        .bind("y2", "y");

    let xs: Vec<f64> = (0..6).map(|i| i as f64).collect();
    let values = vec![3.2_f64, 5.6, 4.1, 6.8, 2.4, 4.9];
    let fills: Vec<Color> = vec![
        rgb8(70, 130, 180),
        rgb8(90, 160, 100),
        rgb8(200, 120, 60),
        rgb8(150, 90, 160),
        rgb8(210, 170, 60),
        rgb8(90, 160, 160),
    ];

    let mut bars = RectGeom::builder();
    bars.set("x", xs.clone())
        .set("x2", xs.iter().map(|x| x + 0.7).collect::<Vec<_>>())
        .set("y", vec![0.0_f64; 6])
        .set("y2", values)
        .set("fill", fills)
        .set("corner_radius", 4.0_f64)
        .filter(agalma::filter::Filter::inner_glow(
            agalma::pt(3.0),
            agalma::pt(2.5),
            ThemeColor::Fixed(rgb8(30, 35, 45)),
        ));
    plot.add_geom(bars.build());

    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(-0.5..=6.0))
        .add_scale("y", scale::continuous(0.0..=8.0))
        .with_plot(plot);

    let (w, h) = (720u32, 420u32);
    let mut renderer = HybridRenderer::new().expect("hybrid renderer init");
    view.render(renderer.scene(), Size::new(w as f64, h as f64), 96.0);

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let bg: Color = rgb8(255, 255, 255);
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");

    let path = std::env::current_dir()
        .unwrap()
        .join("examples/inner_glow_bars.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, None)
        .expect("write png");
    println!("wrote {}", path.display());
}
