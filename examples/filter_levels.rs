//! The three filter levels side by side on the same data: a whole-plot
//! blur (chrome and marks soften together), a geom-level blur (marks
//! soften, chrome stays crisp), and no filter. Writes
//! `examples/filter_levels.png` in the project root.

use hephaestus::backend::hybrid::HybridRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom};
use hephaestus::Renderer;

/// A small deterministic dataset, shared by all three panels.
fn dataset() -> (Vec<f64>, Vec<f64>) {
    let n = 60;
    let mut x = Vec::with_capacity(n);
    let mut y = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 / n as f64 * 10.0;
        x.push(t);
        y.push(5.0 + 2.5 * (t * 0.9).sin() + 0.8 * ((i as f64 + 1.7) * 2.399_963).sin());
    }
    (x, y)
}

/// One scatter panel, optionally with a filter at plot or geom level.
fn panel(
    comp: &impl Fn() -> hephaestus::composition::Composition,
    id: &str,
    title: &str,
    plot_filter: Option<agalma::filter::Filter>,
    geom_filter: Option<agalma::filter::Filter>,
) -> Plot {
    let (x, y) = dataset();
    let mut plot = Plot::new(&comp(), id)
        .bind("x", "x")
        .bind("y", "y")
        .title(title);
    let mut geom = PointGeom::builder();
    geom.set("x", x)
        .set("y", y)
        .set("size", 5.0_f64)
        .set("fill", rgb8(30, 100, 180));
    if let Some(filter) = geom_filter {
        geom.filter(filter);
    }
    plot.add_geom(geom.build());
    if let Some(filter) = plot_filter {
        plot = plot.filter(filter);
    }
    plot
}

fn main() {
    let comp = || {
        grid(
            1,
            3,
            vec![
                Patch::new("blurred_plot").into(),
                Patch::new("blurred_geom").into(),
                Patch::new("crisp").into(),
            ],
        )
    };
    let blur = || agalma::filter::Filter::blur(agalma::pt(2.0));

    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=10.0))
        .add_scale("y", scale::continuous(0.0..=10.0))
        .with_plot(panel(
            &comp,
            "blurred_plot",
            "Plot::filter",
            Some(blur()),
            None,
        ))
        .with_plot(panel(
            &comp,
            "blurred_geom",
            "GeomBuilder::filter",
            None,
            Some(blur()),
        ))
        .with_plot(panel(&comp, "crisp", "no filter", None, None));

    let (w, h) = (1080u32, 400u32);
    let mut renderer = HybridRenderer::new().expect("hybrid renderer init");
    view.render(renderer.scene(), Size::new(w as f64, h as f64), 96.0);

    let mut pixels = vec![0u8; (w * h * 4) as usize];
    let bg: Color = rgb8(255, 255, 255);
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");

    let path = std::env::current_dir()
        .unwrap()
        .join("examples/filter_levels.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, None)
        .expect("write png");
    println!("wrote {}", path.display());
}
