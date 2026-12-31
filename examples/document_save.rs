//! Writes a plot to `examples/document.hep`.
//!
//! The point of the pairing with `document_load` is that this binary
//! needs the data, the fonts and the plot code, while the loader needs
//! none of them — it only needs the file. That is the split a website
//! wants: run the plot once wherever the data lives, serve the document,
//! and let a wasm build re-solve the layout for whatever viewport it
//! finds.
//!
//! Run with `--features document-write`, then run `document_load`.

use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::document::{unsupported_items, write_composition, WriteOptions};
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::chrome::legend::Legend;
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{scale, LineGeom, PanZoom, Plot, PlotComposition, PointGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scales::value::Value;
use hephaestus::text::rich::{rem, RichMargin, RichTextStyleSheet, StyleDelta};
use hephaestus::ThemeColor;

fn main() {
    let comp = || beside(Patch::new("scatter"), Patch::new("trend"));

    // Three contiguous runs of 60 rows. `LineGeom` groups *consecutive*
    // rows sharing a key into one mark, so the runs have to be blocked
    // rather than interleaved.
    let bands = ["low", "mid", "high"];
    let mut xs: Vec<f64> = Vec::new();
    let mut ys: Vec<f64> = Vec::new();
    let mut groups: Vec<&str> = Vec::new();
    for (k, band) in bands.iter().enumerate() {
        for i in 0..60 {
            let x = f64::from(i) * 0.53;
            xs.push(x);
            ys.push(45.0 + (8.0 + 4.0 * k as f64) * (x * 0.25 + k as f64 * 0.9).sin() + 0.5 * x);
            groups.push(band);
        }
    }

    let mut scatter = Plot::new(&comp(), "scatter")
        .bind("x", "t")
        .bind("y", "value")
        .bind("fill", "reading")
        .interact(PanZoom::new())
        .title("Observations")
        .caption("one mark per reading");
    scatter.add_geom(
        PointGeom::builder()
            .set("x", xs.clone())
            .set("y", ys.clone())
            .set("fill", ys.clone())
            .set("size", 5.0_f64)
            .build(),
    );
    scatter.add_axis(Axis::rail("t", AxisPlacement::Cartesian(AxisSide::Bottom)).title("hours"));
    scatter
        .add_axis(Axis::rail("value", AxisPlacement::Cartesian(AxisSide::Left)).title("reading"));
    // The colorbar steers the fill scale: scroll over it to zoom the
    // gradient's domain, drag to pan it, double-click to reset.
    scatter.add_legend(
        Legend::colorbar("reading")
            .title("reading")
            .interact(PanZoom::new()),
    );

    // Both captions sit at patch level, so each wraps inside its own panel's
    // band. A caption on the *composition* spans the full drawing width
    // instead — correct for a figure-wide note, but it would then share the
    // bottom band with this one and the two would overlap as the figure
    // narrows.
    let mut trend = Plot::new(&comp(), "trend")
        .bind("x", "t")
        .bind("y", "value")
        .interact(PanZoom::new())
        .title("Trend")
        .caption("laid out per size by document_load");
    trend.add_geom(
        LineGeom::builder()
            .keys(groups)
            .set("x", xs)
            .set("y", ys)
            .set("stroke", rgb8(70, 90, 160))
            .set("linewidth", 1.75_f64)
            .set("linetype", Value::Linetype(hephaestus::linetype::dashed()))
            .build(),
    );
    trend.add_axis(Axis::rail("t", AxisPlacement::Cartesian(AxisSide::Bottom)).title("hours"));

    // A few custom style-sheet classes alongside the defaults, so a
    // consumer editing labels has both inline treatments and a block
    // callout to apply: `shiny` and `intro` are glyph-level, `warning`
    // is a padded, rounded chip.
    let mut sheet = RichTextStyleSheet::new();
    sheet
        .set(
            "shiny",
            StyleDelta {
                weight: Some(700),
                color: Some(ThemeColor::Fixed(rgb8(180, 120, 20))),
                ..StyleDelta::empty()
            },
        )
        .set(
            "intro",
            StyleDelta {
                italic: Some(true),
                color: Some(ThemeColor::Fixed(rgb8(70, 90, 160))),
                ..StyleDelta::empty()
            },
        )
        .set(
            "warning",
            StyleDelta {
                weight: Some(700),
                background: Some(ThemeColor::Fixed(rgb8(250, 236, 210))),
                padding: Some(RichMargin::all(rem(0.35))),
                border_radius: Some(rem(0.15)),
                ..StyleDelta::empty()
            },
        );
    let mut theme = Theme::minimal();
    theme.rich_text = std::sync::Arc::new(sheet);

    let view = PlotComposition::new(&comp())
        .theme(theme)
        .with_plot(scatter)
        .with_plot(trend)
        .add_scale("t", scale::continuous(0.0..=32.0))
        .add_scale("value", scale::continuous(30.0..=80.0))
        .add_scale(
            "reading",
            scale::continuous(30.0..=80.0).range_colors([
                rgb8(50, 70, 140),
                rgb8(80, 130, 210),
                rgb8(90, 175, 120),
                rgb8(215, 95, 85),
            ]),
        );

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
    let bytes = write_composition(&view, &opts).expect("this plot is writable");

    let path = "examples/document.hep";
    std::fs::write(path, &bytes).expect("write the document");
    println!("wrote {path} ({} bytes)", bytes.len());
    println!("now run: cargo run --example document_load --features document-read,png");
}
