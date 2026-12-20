//! Writes the `table` example's composition — a table beside a plot —
//! to `examples/table_document.hep`, so a reader (the wasm clients,
//! the desktop viewer) can re-solve it at whatever size it has.
//!
//! Run with `--features document-write`.

use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, stack, Patch};
use hephaestus::document::{unsupported_items, write_composition, WriteOptions};
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::theme::{Element, RectElement, TableCellTheme, Theme, ThemeColor};
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom, Table, TableCell, TableCellKind};
use hephaestus::scales::chrome::AxisSide;

fn main() {
    // A nested composition: the table and plot live under a named group,
    // with a small second table as a top-level sibling, so scope pickers
    // have a hierarchy to show.
    let inner = || beside(Patch::new("summary"), Patch::new("price")).id("figures");
    let comp = || stack(inner(), Patch::new("notes"));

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
    let mut cells = vec![
        cell(Title, 0, 0, "Ticker summary").span(1, 4),
        cell(Subtitle, 1, 0, "Four sessions, latest close").span(1, 4),
        cell(Spanner, 2, 1, "Session").span(1, 2),
        cell(StubHead, 3, 0, "Ticker"),
        cell(ColumnLabel, 3, 1, "Close"),
        cell(ColumnLabel, 3, 2, "Δ day"),
        cell(ColumnLabel, 3, 3, "Volume"),
    ];
    let mut grid_row = 4u16;
    let mut body_row = 0usize;
    let accent = ThemeColor::Accent.resolve(&hephaestus::plot::theme::Palette::default());
    for (label, rows) in &groups {
        cells.push(cell(RowGroup, grid_row, 0, label).span(1, 4));
        grid_row += 1;
        for row in rows {
            cells.push(cell(Stub { row: body_row }, grid_row, 0, row[0]));
            for (c, value) in row[1..].iter().enumerate() {
                let body_cell = cell(Body { row: body_row }, grid_row, 1 + c as u16, value);
                // One highlighted cell: fixed accent text, above every
                // theme layer — body row 2, grid column 2.
                let body_cell = if body_row == 2 && c == 1 {
                    body_cell.fixed(hephaestus::plot::TableCellAesthetic::Color, accent)
                } else {
                    body_cell
                };
                cells.push(body_cell);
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
    // Anatomy chrome wants the caption trailing the table; footnotes
    // stay with the body, so the footnote sits above it.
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

    // Anatomy chrome: the table's title, subtitle and caption occupy the
    // patch's shared anatomy bands, so they align with the plot's chrome
    // beside it rather than sitting in the table's own grid.
    let table = Table::new(&comp(), "summary")
        .cells(cells)
        .stub_column(0)
        .anatomy_chrome(true);

    // A small second table at the top level, so the document holds two
    // table patches at different nesting depths.
    let notes = Table::new(&comp(), "notes").cells(vec![
        cell(Title, 0, 0, "Session notes").span(1, 2),
        cell(ColumnLabel, 1, 0, "Day"),
        cell(ColumnLabel, 1, 1, "Close"),
        cell(Body { row: 0 }, 2, 0, "Thu"),
        cell(Body { row: 0 }, 2, 1, "71.20"),
        cell(Body { row: 1 }, 3, 0, "Fri"),
        cell(Body { row: 1 }, 3, 1, "72.41"),
    ]);

    let xs: Vec<f64> = (0..40).map(|i| i as f64 * 2.5).collect();
    let ys: Vec<f64> = xs
        .iter()
        .map(|x| 50.0 + 20.0 * (x * 0.06).sin() + 0.1 * x)
        .collect();
    let mut plot = Plot::new(&comp(), "price")
        .bind("x", "time")
        .bind("y", "price")
        .subtitle("ACME over time");
    plot.add_geom(
        PointGeom::builder()
            .set("x", xs)
            .set("y", ys)
            .set("fill", rgb8(70, 120, 220))
            .set("size", 5.0_f64)
            .build(),
    );
    plot.add_axis(Axis::rail(
        "time",
        AxisPlacement::Cartesian(AxisSide::Bottom),
    ));
    plot.add_axis(Axis::rail(
        "price",
        AxisPlacement::Cartesian(AxisSide::Left),
    ));

    // A themed stripe: every even body row picks up a faint ink wash
    // over the body's panel-grey fill, everything else stays at the
    // default. Mixing from `panel` rather than paper keeps the stripe
    // a shade darker than the rows between, and moves it with the
    // body when the palette re-levels the ramp.
    let mut theme = Theme::default();
    theme.table.body.even = TableCellTheme {
        background: Element::Set(RectElement {
            fill: Some(ThemeColor::mix(
                ThemeColor::named("panel"),
                ThemeColor::Ink,
                0.05,
            )),
            ..RectElement::default()
        }),
        ..TableCellTheme::default()
    };

    let view = PlotComposition::new(&comp())
        .theme(theme)
        .add_scale("time", scale::continuous(0.0..=100.0))
        .add_scale("price", scale::continuous(20.0..=90.0))
        .with_table(table)
        .with_table(notes)
        .with_plot(plot);

    for issue in view.validate() {
        eprintln!("validate: {issue:?}");
    }

    // Worth checking before writing: anything a document can't carry is
    // named here rather than discovered as a surprise later.
    let problems = unsupported_items(&view);
    if !problems.is_empty() {
        for p in &problems {
            eprintln!("warning: {p}");
        }
    }

    let opts = WriteOptions::new()
        .background(Color::WHITE)
        .size_hint(900.0, 420.0)
        .dpi_hint(96.0);
    let bytes = write_composition(&view, &opts).expect("this composition is writable");

    let path = "examples/table_document.hep";
    std::fs::write(path, &bytes).expect("write the document");
    println!("wrote {path} ({} bytes)", bytes.len());
}
