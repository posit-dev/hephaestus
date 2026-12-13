//! The hand-drawn look: one plot rendered plain beside the same plot
//! routed through the sketch scene mutator with `MutatorScope::Everything`,
//! so marks, grid, axes and panel all take the hand. The bars use the
//! hachure fill, the signature rough.js treatment.
//!
//! ```sh
//! cargo run --example sketch
//! cargo run --example sketch --features svg   # also emits sketch.svg
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::mutator::{MutatorScope, Sketch, SketchFill};
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{scale, LineGeom, Plot, PlotComposition, RectGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn main() {
    let (w, h) = (1000u32, 420u32);
    let dpi = 96.0;
    let size = Size::new(w as f64, h as f64);

    let comp = || beside(Patch::new("plain"), Patch::new("sketched"));
    let cats = ["alpha", "beta", "gamma", "delta"];
    let vals = [6.0, 12.0, 9.0, 14.0];

    let mut plain = Plot::new(&comp(), "plain")
        .bind("x", "cat")
        .bind("y", "value")
        .subtitle("as drawn");
    plain.add_geom(
        RectGeom::builder()
            .set("x", cats.to_vec())
            .set("y", vec![0.0; 4])
            .set("x2", cats.to_vec())
            .set("y2", vals.to_vec())
            .set("fill", rgb8(90, 130, 200))
            .build(),
    );
    plain.add_geom(
        LineGeom::builder()
            .set("x", cats.to_vec())
            .set("y", vec![5.0, 10.0, 8.0, 13.0])
            .set("stroke", rgb8(40, 40, 40))
            .set("linewidth", 2.0_f64)
            .build(),
    );

    let mut sketched = Plot::new(&comp(), "sketched")
        .bind("x", "cat")
        .bind("y", "value")
        .subtitle("through the sketch mutator");
    sketched.add_geom(
        RectGeom::builder()
            .set("x", cats.to_vec())
            .set("y", vec![0.0; 4])
            .set("x2", cats.to_vec())
            .set("y2", vals.to_vec())
            .set("fill", rgb8(90, 130, 200))
            .build(),
    );
    sketched.add_geom(
        LineGeom::builder()
            .set("x", cats.to_vec())
            .set("y", vec![5.0, 10.0, 8.0, 13.0])
            .set("stroke", rgb8(40, 40, 40))
            .set("linewidth", 2.0_f64)
            .build(),
    );
    sketched.set_scene_mutator(
        MutatorScope::Everything,
        Sketch::new()
            .with_seed(11)
            .with_fill(SketchFill::hachure().connected(true)),
    );

    for plot in [&mut plain, &mut sketched] {
        plot.add_axis(Axis::rail(
            "cat",
            AxisPlacement::Cartesian(AxisSide::Bottom),
        ));
        plot.add_axis(Axis::rail(
            "value",
            AxisPlacement::Cartesian(AxisSide::Left),
        ));
    }

    let mut view = PlotComposition::new(&comp())
        .theme(Theme::minimal())
        .add_scale(
            "cat",
            scale::discrete(cats.map(hephaestus::plot::Value::from)),
        )
        .add_scale("value", scale::continuous(0.0..=16.0))
        .title("One switch, one plot: `set_scene_mutator`")
        .with_plot(plain)
        .with_plot(sketched);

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
        "examples/sketch.png",
        w,
        h,
        &pixels,
        PngCompression::Balanced,
        None,
    )
    .expect("write png");
    println!("examples/sketch.png");

    // Vector: the same mutation rides the SVG backend unchanged.
    #[cfg(feature = "svg")]
    {
        use hephaestus::backend::svg::{write_svg, SvgConfig, SvgScene};
        let mut svg =
            SvgScene::with_config(size, dpi, SvgConfig::new().background(Some(Color::WHITE)));
        view.render(&mut svg, size, dpi);
        write_svg("examples/sketch.svg", &svg).expect("write svg");
        println!("examples/sketch.svg");
    }
}
