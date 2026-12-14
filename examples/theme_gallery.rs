//! Every built-in theme against one fixed composition: a plot with
//! the standard chrome (title, subtitle, caption, axis titles, both
//! axes, a discrete legend) beside a table that exercises every
//! region — title, subtitle, two adjacent spanners, column labels,
//! stub head, stub column, two row groups, body rows, two stacked
//! summary rows, a grand summary row, caption and a footnote.
//!
//! The table reserves the patch's shared anatomical bands for its
//! title, subtitle and caption, so they align with the plot's, and
//! its composition column sizes to the table's width.
//!
//! One PNG per theme: `examples/theme_gallery_<name>.png`, cleared
//! to the theme's own paper so `dark()` reads as intended.
//!
//! ```sh
//! cargo run --example theme_gallery
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Composition, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::layout::Track;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::chrome::legend::{Legend, LegendKeySpec};
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom, Table, TableCell, TableCellKind};
use hephaestus::scales::chrome::{AxisSide, LegendSide};
use hephaestus::scales::value::Value;
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

const CATS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

fn comp() -> Composition {
    // The table's column sizes to the table; the plot takes the rest.
    beside(Patch::new("summary"), Patch::new("price")).widths(vec![Track::Auto, Track::Fr(1.0)])
}

/// The table. Grid, 4 columns (0 = stub):
///   0 title · 1 subtitle · 2 spanners · 3 labels
///   4 group header · 5–6 body · 7 group header · 8–9 body
///   10–11 summaries · 12 grand summary · 13 caption · 14 footnote
fn make_table() -> Table {
    use TableCellKind::*;
    let cell = |kind, row, col, text: &str| TableCell::new(kind, row, col, text);
    let groups = [
        (
            "Large cap",
            [
                ["ACME", "72.41", "+1.2%", "1.24M"],
                ["BRWN", "18.05", "−0.4%", "842K"],
            ],
        ),
        (
            "Mid cap",
            [
                ["CRSN", "203.77", "+3.9%", "2.01M"],
                ["DLTA", "55.92", "+0.1%", "391K"],
            ],
        ),
    ];
    // Two adjacent spanners: their fills and border claims share a
    // grid edge, so they exercise the spanner-vs-spanner claim rules
    // (and `spanner_gap` when a theme sets one).
    let mut cells = vec![
        cell(Title, 0, 0, "Ticker summary").span(1, 4),
        cell(Subtitle, 1, 0, "Four sessions, latest close").span(1, 4),
        cell(Spanner, 2, 1, "Session").span(1, 2),
        cell(Spanner, 2, 3, "Volume"),
        cell(StubHead, 3, 0, "Ticker"),
        cell(ColumnLabel, 3, 1, "Close"),
        cell(ColumnLabel, 3, 2, "Δ day"),
        cell(ColumnLabel, 3, 3, "Traded"),
    ];
    let mut grid_row = 4u16;
    let mut body_row = 0usize;
    let mut group_tags: Vec<(usize, u32)> = Vec::new();
    for (group, (label, rows)) in groups.iter().enumerate() {
        cells.push(cell(RowGroup, grid_row, 0, label).span(1, 4));
        // The label row carries a tag of its own, distinct from the
        // group's: boundaries register above *and* below the band, so
        // the separator boxes it.
        group_tags.push((grid_row as usize, 2 * group as u32 + 1));
        grid_row += 1;
        for row in rows {
            group_tags.push((grid_row as usize, 2 * group as u32 + 2));
            cells.push(cell(Stub { row: body_row }, grid_row, 0, row[0]));
            for (c, value) in row[1..].iter().enumerate() {
                cells.push(cell(Body { row: body_row }, grid_row, 1 + c as u16, value));
            }
            grid_row += 1;
            body_row += 1;
        }
    }
    cells.push(cell(Summary { row: 0 }, grid_row, 0, "All"));
    for (c, value) in ["—", "+4.8%", "4.48M"].iter().enumerate() {
        cells.push(cell(Summary { row: 0 }, grid_row, 1 + c as u16, value));
    }
    grid_row += 1;
    // A second, stacked summary row: the run draws no rule between
    // the two.
    cells.push(cell(Summary { row: 1 }, grid_row, 0, "Median"));
    for (c, value) in ["64.17", "+1.2%", "1.11M"].iter().enumerate() {
        cells.push(cell(Summary { row: 1 }, grid_row, 1 + c as u16, value));
    }
    grid_row += 1;
    cells.push(cell(GrandSummary { row: 0 }, grid_row, 0, "Overall"));
    for (c, value) in ["—", "+4.9%", "4.87M"].iter().enumerate() {
        cells.push(cell(GrandSummary { row: 0 }, grid_row, 1 + c as u16, value));
    }
    grid_row += 1;
    // gt order: footnotes inside the body box, the source note
    // (caption) below the frame, last.
    cells.push(
        cell(
            Footnote,
            grid_row,
            0,
            "Change is against the previous close.",
        )
        .span(1, 4),
    );
    cells.push(cell(Caption, grid_row + 1, 0, "Source: simulated data").span(1, 4));

    let mut table = Table::new(&comp(), "summary")
        .cells(cells)
        .stub_column(0)
        .anatomy_chrome(true);
    for (row, group) in group_tags {
        table = table.row_group(row, group);
    }
    table
}

/// The plot: points colored by a discrete scale, every chrome slot
/// filled.
fn make_plot() -> Plot {
    let n = 40;
    let xs: Vec<f64> = (0..n).map(|i| i as f64 * 2.5).collect();
    let ys: Vec<f64> = xs
        .iter()
        .map(|x| 50.0 + 20.0 * (x * 0.06).sin() + 0.1 * x)
        .collect();
    let fill: Vec<&str> = (0..n).map(|i| CATS[i % 4]).collect();

    let mut plot = Plot::new(&comp(), "price")
        .bind("x", "time")
        .bind("y", "price")
        .bind("fill", "series")
        .title("Session price")
        .subtitle("Synthetic ticks, four series")
        .caption("Source: simulated data");
    plot.add_geom(
        PointGeom::builder()
            .set("x", xs)
            .set("y", ys)
            .set("fill", fill)
            .set("size", 5.0_f64)
            .build(),
    );
    plot.add_axis(Axis::rail("time", AxisPlacement::Cartesian(AxisSide::Bottom)).title("Session"));
    plot.add_axis(Axis::rail("price", AxisPlacement::Cartesian(AxisSide::Left)).title("Close"));
    plot.add_legend(
        Legend::new("series")
            .side(LegendSide::Right)
            .title("Series")
            .key(
                LegendKeySpec::point()
                    .scaled("fill", "series")
                    .fixed("size", 6.0_f64),
            ),
    );
    plot
}

fn main() {
    // Optional first argument: a resolution multiplier. `-- 2`
    // renders the same logical layout at twice the dpi, so hairline
    // rules and text read clearly when inspecting the PNGs.
    let res: f64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(1.0);
    let (w, h) = ((1100.0 * res) as u32, (480.0 * res) as u32);
    let dpi = 96.0 * res;
    let size = Size::new(1100.0, 480.0);

    let series_domain: Vec<Value> = CATS.iter().map(|c| Value::from(*c)).collect();
    let series_colors = vec![
        rgb8(70, 120, 220),
        rgb8(220, 90, 70),
        rgb8(70, 180, 120),
        rgb8(180, 130, 80),
    ];

    let themes: Vec<(&str, Theme)> = vec![
        ("gray", Theme::default()),
        ("dark", Theme::dark()),
        ("minimal", Theme::minimal()),
        ("classic", Theme::classic()),
        ("bw", Theme::bw()),
        ("void", Theme::void()),
    ];

    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    for (name, theme) in themes {
        let paper: Color = theme.palette.paper;
        let mut view = PlotComposition::new(&comp())
            .theme(theme)
            .add_scale("time", scale::continuous(0.0..=100.0))
            .add_scale("price", scale::continuous(20.0..=90.0))
            .add_scale(
                "series",
                scale::discrete(series_domain.clone()).range_colors(series_colors.clone()),
            )
            .with_table(make_table())
            .with_plot(make_plot());
        {
            let scene = renderer.scene();
            scene.clear();
            view.render(scene, size, dpi);
        }
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        renderer
            .render_to_buffer(w, h, paper, &mut pixels)
            .expect("render");
        let path = format!("examples/theme_gallery_{name}.png");
        hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, Some(dpi))
            .expect("png write");
        println!("wrote {path}");
    }
}
