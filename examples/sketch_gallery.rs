//! The sketch mutator's knobs, side by side: a grid of equal bar plots,
//! one fill style per row (solid, hachure, zigzag, cross-hatch) and one
//! setting per column. Every cell uses the same seed and data, so the
//! hand is comparable across the grid.
//!
//! ```sh
//! cargo run --example sketch_gallery
//! cargo run --example sketch_gallery --features svg   # also emits .svg
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{grid, Element, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::mutator::{Sketch, SketchFill};
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{scale, Plot, PlotComposition, RectGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

/// One row of the gallery: a fill style and its label.
struct Row {
    label: &'static str,
    fill: SketchFill,
}

/// One column of the gallery: a setting applied to the sketch mutator
/// and its label.
struct Col {
    label: &'static str,
    roughness: f64,
    bowing: f64,
    spacing: f64,
    weight: f64,
}

fn main() {
    let (w, h) = (1350u32, 900u32);
    let dpi = 96.0;
    let size = Size::new(w as f64, h as f64);

    let rows = [
        Row {
            label: "solid",
            fill: SketchFill::Solid,
        },
        Row {
            label: "hachure",
            fill: SketchFill::hachure(),
        },
        Row {
            label: "zigzag",
            fill: SketchFill::hachure().connected(true),
        },
        Row {
            label: "cross-hatch",
            fill: SketchFill::cross_hatch(),
        },
    ];
    let cols = [
        Col {
            label: "tight · calm",
            roughness: 0.8,
            bowing: 0.4,
            spacing: 2.5,
            weight: 1.0,
        },
        Col {
            label: "default-ish",
            roughness: 1.5,
            bowing: 0.75,
            spacing: 4.0,
            weight: 1.0,
        },
        Col {
            label: "wide hatch",
            roughness: 1.5,
            bowing: 0.75,
            spacing: 7.0,
            weight: 1.0,
        },
        Col {
            label: "thick hatch",
            roughness: 1.5,
            bowing: 0.75,
            spacing: 6.0,
            weight: 2.5,
        },
        Col {
            label: "heavy hand",
            roughness: 3.0,
            bowing: 1.5,
            spacing: 5.0,
            weight: 1.0,
        },
    ];

    let cats = ["alpha", "beta", "gamma", "delta"];
    let vals = [6.0, 12.0, 9.0, 14.0];

    let names: Vec<String> = (0..rows.len() * cols.len())
        .map(|i| format!("p{i}"))
        .collect();
    let cells: Vec<Element> = names.iter().map(|n| Patch::new(n.clone()).into()).collect();
    let comp = grid(rows.len(), cols.len(), cells);

    let mut view = PlotComposition::new(&comp)
        .theme(Theme::minimal())
        .add_scale(
            "cat",
            scale::discrete(cats.map(hephaestus::plot::Value::from)),
        )
        .add_scale("value", scale::continuous(0.0..=16.0))
        .title("The sketch mutator: fill style by row, setting by column");

    for (r, row) in rows.iter().enumerate() {
        for (c, col) in cols.iter().enumerate() {
            let name = &names[r * cols.len() + c];
            let mut plot = Plot::new(&comp, name)
                .bind("x", "cat")
                .bind("y", "value")
                .subtitle(format!("{} — {}", row.label, col.label));
            // The mutator attaches to the geom, so the axes and
            // subtitles stay crisp — per-geom attachment is the
            // mutator-side spelling of "marks only".
            let bars = plot.add_geom(
                RectGeom::builder()
                    .set("x", cats.to_vec())
                    .set("y", vec![0.0; 4])
                    .set("x2", cats.to_vec())
                    .set("y2", vals.to_vec())
                    .set("fill", rgb8(90, 130, 200))
                    .build(),
            );
            let fill = row.fill.spacing(col.spacing).weight(col.weight);
            plot.geom_mutator(
                bars,
                Sketch::new()
                    .with_seed(11)
                    .with_roughness(col.roughness)
                    .with_bowing(col.bowing)
                    .with_fill(fill),
            );
            plot.add_axis(Axis::rail(
                "cat",
                AxisPlacement::Cartesian(AxisSide::Bottom),
            ));
            view = view.with_plot(plot);
        }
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
        "examples/sketch_gallery.png",
        w,
        h,
        &pixels,
        PngCompression::Balanced,
        None,
    )
    .expect("write png");
    println!("examples/sketch_gallery.png");

    // Vector: the same mutation rides the SVG backend unchanged.
    #[cfg(feature = "svg")]
    {
        use hephaestus::backend::svg::{write_svg, SvgConfig, SvgScene};
        let mut svg =
            SvgScene::with_config(size, dpi, SvgConfig::new().background(Some(Color::WHITE)));
        view.render(&mut svg, size, dpi);
        write_svg("examples/sketch_gallery.svg", &svg).expect("write svg");
        println!("examples/sketch_gallery.svg");
    }
}
