//! An anatomy-chrome table beside a fully-chromed plot: the table's
//! title, subtitle and caption reserve the shared anatomical bands, so
//! they line up with the plot's, and the composition row sizes to the
//! table's own stack height — the plot's strip and axes are the
//! subtracted part, not an addition.
//!
//! ```sh
//! cargo run --example table_anatomy
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::rgb8;
use hephaestus::composition::{beside, Patch};
use hephaestus::image::PngCompression;
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom, Table, TableCell, TableCellKind};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn main() {
    let dpi = 96.0;
    let comp = || beside(Patch::new("summary"), Patch::new("price"));

    use TableCellKind::*;
    let cell = |kind, row, col, text: &str| TableCell::new(kind, row, col, text);
    let table = Table::new(&comp(), "summary")
        .cells([
            cell(Title, 0, 0, "Ticker summary").span(1, 3),
            cell(Subtitle, 1, 0, "Four sessions").span(1, 3),
            cell(StubHead, 2, 0, "Ticker"),
            cell(ColumnLabel, 2, 1, "Close"),
            cell(ColumnLabel, 2, 2, "Change"),
            cell(Stub { row: 0 }, 3, 0, "ACME"),
            cell(Body { row: 0 }, 3, 1, "72.41"),
            cell(Body { row: 0 }, 3, 2, "+1.2%"),
            cell(Stub { row: 1 }, 4, 0, "BRWN"),
            cell(Body { row: 1 }, 4, 1, "18.05"),
            cell(Body { row: 1 }, 4, 2, "-0.4%"),
            cell(Stub { row: 2 }, 5, 0, "CRSN"),
            cell(Body { row: 2 }, 5, 1, "203.77"),
            cell(Body { row: 2 }, 5, 2, "+3.9%"),
            cell(Caption, 6, 0, "Source: simulated").span(1, 3),
        ])
        .stub_column(0)
        .anatomy_chrome(true);

    let mut plot = Plot::new(&comp(), "price")
        .bind("x", "t")
        .bind("y", "close")
        .title("Close price")
        .subtitle("four sessions")
        .caption("simulated data")
        .strip(AxisSide::Top, "top strip");
    let xs: Vec<f64> = (0..40).map(|i| f64::from(i) / 10.0).collect();
    let ys: Vec<f64> = xs.iter().map(|x| 2.0 + (x * 1.7).sin()).collect();
    plot.add_geom(
        PointGeom::builder()
            .set("x", xs)
            .set("y", ys)
            .set("fill", rgb8(30, 90, 160))
            .set("size", 3.0_f64)
            .build(),
    );

    let mut view = PlotComposition::new(&comp())
        .add_scale("t", scale::continuous(0.0..=4.0))
        .add_scale("close", scale::continuous(0.0..=4.0))
        .with_table(table)
        .with_plot(plot);

    // Shrink-wrap: the row's height is the table's stack height.
    let size = view.natural_size(dpi);
    let (w, h) = (size.width as u32, size.height as u32);
    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    {
        let scene = renderer.scene();
        scene.clear();
        view.render(scene, size, dpi);
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    renderer
        .render_to_buffer(w, h, hephaestus::color::Color::WHITE, &mut pixels)
        .expect("render");
    hephaestus::image::write_png(
        "examples/table_anatomy.png",
        w,
        h,
        &pixels,
        PngCompression::Balanced,
        Some(dpi),
    )
    .expect("png write");
    println!("wrote examples/table_anatomy.png at {size:?}");
}
