//! Tables through `PlotComposition`: structure, theming, and — behind
//! the `document` feature — a document round trip at sizes the writer
//! never saw.
//!
//! Assertions are on recorded draw calls, not pixels: a table's draw
//! calls are deterministic, and they are everything downstream of the
//! theme and layout code is responsible for.

use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::plot::theme::{
    Element, LineElement, RectElement, TableCellTheme, TableTheme, ThemeColor,
};
use hephaestus::plot::{
    PlotComposition, Table, TableCell, TableCellAesthetic, TableCellKind, TableTextSlot,
};
use hephaestus::scene::recording::{Op, RecordingScene};

/// Render the composition and keep the recorded ops.
fn draw_calls(comp: &mut PlotComposition, w: u32, h: u32) -> Vec<Op> {
    let mut scene = RecordingScene::new();
    comp.render(&mut scene, Size::new(f64::from(w), f64::from(h)), 96.0);
    scene.ops
}

/// Shorthand for a single-track cell.
fn cell(kind: TableCellKind, row: u16, col: u16, text: &str) -> TableCell {
    TableCell::new(kind, row, col, text)
}

/// A table exercising the structural slice: a stub column, a spanner,
/// a title block and a caption — arranged by hand, as a producer
/// would: hephaestus owns no arrangement.
///
/// Grid (4 columns):
///   row 0: title (span 4)
///   row 1: subtitle (span 4)
///   row 2: spanner over cols 1–2
///   row 3: stub head + column labels
///   rows 4–7: stub + body cells
///   row 8: caption (span 4)
fn fixture() -> Vec<TableCell> {
    use TableCellKind::*;
    let mut cells = vec![
        cell(Title, 0, 0, "Ticker summary").span(1, 4),
        cell(Subtitle, 1, 0, "Four sessions").span(1, 4),
        cell(Spanner, 2, 1, "Session").span(1, 2),
        cell(StubHead, 3, 0, "Ticker"),
        cell(ColumnLabel, 3, 1, "Close"),
        cell(ColumnLabel, 3, 2, "Change"),
        cell(ColumnLabel, 3, 3, "Volume"),
    ];
    let rows = [
        ("ACME", "72.41", "+1.2%", "1.24M"),
        ("BRWN", "18.05", "-0.4%", "842K"),
        ("CRSN", "203.77", "+3.9%", "2.01M"),
        ("DLTA", "55.92", "+0.1%", "391K"),
    ];
    for (r, (ticker, close, change, volume)) in rows.iter().enumerate() {
        let grid_row = 4 + r as u16;
        cells.push(cell(Stub { row: r }, grid_row, 0, ticker));
        cells.push(cell(Body { row: r }, grid_row, 1, close));
        cells.push(cell(Body { row: r }, grid_row, 2, change));
        cells.push(cell(Body { row: r }, grid_row, 3, volume));
    }
    cells.push(cell(Caption, 8, 0, "Source: simulated").span(1, 4));
    cells
}

/// Pin the gt table look: the default theme's grey body fills would
/// add one fill per body cell to every fill-counting assertion, all
/// of which were written against the gt default.
fn gt_table(view: &mut PlotComposition) {
    view.update_theme(|theme| theme.table = TableTheme::gt());
}

fn build() -> PlotComposition {
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary")
        .cells(fixture())
        .stub_column(0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    view
}

/// One glyph run per cell: title, subtitle, spanner, four heading
/// labels, sixteen body cells, caption.
const EXPECTED_TEXT_RUNS: usize = 1 + 1 + 1 + 4 + 16 + 1;

#[test]
fn a_table_renders_every_cell_and_the_default_rules() {
    let ops = draw_calls(&mut build(), 700, 400);

    let text_runs = ops
        .iter()
        .filter(|op| matches!(op, Op::DrawGlyphs(_)))
        .count();
    assert_eq!(
        text_runs, EXPECTED_TEXT_RUNS,
        "expected one glyph run per cell"
    );

    // The default table theme draws the gt rule set: the table's top
    // edge, the header and labels frame bottoms, the spanner's bottom
    // border, three body interior rules, the stub's right border, and
    // the table's darker bottom edge below the caption. Body interior
    // rules split at the stub|body region boundary (two abutting
    // segments each); the body itself carries no frame.
    let rules = ops
        .iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .count();
    assert_eq!(rules, 12, "the gt rule set");
}

#[test]
fn the_default_theme_paints_the_body_grey_like_the_panel() {
    // `build()` pins the gt table; this one renders `Theme::default()`
    // itself, which fills every body-region cell grey92 like the plot
    // panel — body and stub cells alike.
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary")
        .cells(fixture())
        .stub_column(0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 700, 400);

    // Non-white solid fills: the patch backgrounds are white, so what
    // remains is one grey92 fill per body and stub cell (four rows of
    // one stub plus three body cells).
    let grey_fills = ops
        .iter()
        .filter(|op| matches!(op, Op::Fill { brush: hephaestus::brush::Brush::Solid(c), .. } if *c != hephaestus::color::Color::WHITE))
        .count();
    assert_eq!(grey_fills, 4 * 4, "one grey92 fill per body-region cell");
}

#[test]
fn a_themed_stripe_paints_one_background_per_even_row_cell() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.body.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.05)),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    let ops = draw_calls(&mut view, 700, 400);

    // Two even rows of four cells. (The patch background is a rect
    // fill too, but over `background`'s own path — distinguished
    // below by brush color.)
    let stripe_fills = ops
        .iter()
        .filter(|op| matches!(op, Op::Fill { brush: hephaestus::brush::Brush::Solid(c), .. } if *c != hephaestus::color::Color::WHITE))
        .count();
    assert_eq!(stripe_fills, 2 * 4, "one stripe fill per even-row cell");
}

/// Non-white solid fills, the stripe test's currency.
fn stripe_fills(ops: &[Op]) -> usize {
    ops.iter()
        .filter(|op| matches!(op, Op::Fill { brush: hephaestus::brush::Brush::Solid(c), .. } if *c != hephaestus::color::Color::WHITE))
        .count()
}

/// A table with the even parity layer themed to a visible stripe.
fn striped(parity: &[(usize, hephaestus::plot::Parity)]) -> PlotComposition {
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut table = Table::new(&comp(), "summary")
        .cells(fixture())
        .stub_column(0);
    for &(row, p) in parity {
        table = table.row_parity(row, p);
    }
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    view.update_theme(|theme| {
        theme.table.body.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.05)),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    view
}

#[test]
fn a_row_parity_override_moves_the_stripe() {
    use hephaestus::plot::Parity;
    // Body rows sit on grid rows 4–7 (ordinals 0–3); positionally the
    // even layer stripes ordinals 1 and 3 — grid rows 5 and 7.
    let positional = draw_calls(&mut striped(&[]), 700, 400);
    assert_eq!(stripe_fills(&positional), 2 * 4, "grid rows 5 and 7");

    // Pinning the first body row to Even stripes it too, without
    // touching its ordinal — and so without touching pick identity.
    let pinned = draw_calls(&mut striped(&[(4, Parity::Even)]), 700, 400);
    assert_eq!(stripe_fills(&pinned), 3 * 4, "grid rows 4, 5 and 7");

    // Pinning a row to the parity position already gives it changes
    // nothing.
    let restated = draw_calls(&mut striped(&[(5, Parity::Even)]), 700, 400);
    assert_eq!(stripe_fills(&restated), 2 * 4, "grid rows 5 and 7");

    // And pinning a striped row back to Odd unstripes it: every row's
    // parity is the consumer's to state.
    let flipped = draw_calls(
        &mut striped(&[(5, Parity::Odd), (6, Parity::Even)]),
        700,
        400,
    );
    assert_eq!(stripe_fills(&flipped), 2 * 4, "grid rows 6 and 7");
}

#[cfg(feature = "document")]
#[test]
fn row_parity_round_trips_through_a_document() {
    use hephaestus::document::{read_composition, write_composition, ReadContext, WriteOptions};
    use hephaestus::plot::Parity;
    let source = striped(&[(4, Parity::Even)]);
    assert_eq!(
        source.table("summary").expect("attached").rows()[4].parity,
        Some(Parity::Even),
    );
    let bytes = write_composition(&source, &WriteOptions::new()).expect("a writable composition");
    let mut reloaded = read_composition(&bytes, &ReadContext::new()).expect("a readable document");
    assert_eq!(
        reloaded.table("summary").expect("attached").rows()[4].parity,
        Some(Parity::Even),
        "the override travels"
    );
    let want = draw_calls(&mut striped(&[(4, Parity::Even)]), 700, 400);
    let got = draw_calls(&mut reloaded, 700, 400);
    assert_eq!(want.len(), got.len(), "same draw calls after a round trip");
}

/// Bounding box of the patch background — the one white fill in the
/// default theme.
fn patch_background_bounds(ops: &[Op]) -> hephaestus::geometry::Rect {
    ops.iter()
        .find_map(|op| match op {
            Op::Fill {
                brush: hephaestus::brush::Brush::Solid(c),
                path,
                ..
            } if *c == hephaestus::color::Color::WHITE => {
                Some(hephaestus::path::bounding_box(path))
            }
            _ => None,
        })
        .expect("a white patch background fill")
}

#[test]
fn the_shared_margin_applies_to_a_table_patch() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.margin =
            hephaestus::plot::theme::Margin::all(hephaestus::plot::theme::Length::Abs(24.0));
    });
    let ops = draw_calls(&mut view, 700, 400);
    let bg = patch_background_bounds(&ops);

    // 24pt at 96dpi is 32px; the background sits inside the margin band.
    let px = 24.0 * 96.0 / 72.0;
    assert!((bg.x0 - px).abs() < 1e-6, "left edge at the margin: {bg:?}");
    assert!((bg.y0 - px).abs() < 1e-6, "top edge at the margin: {bg:?}");
    assert!(
        (bg.y1 - (400.0 - px)).abs() < 1e-6,
        "bottom edge inside the margin: {bg:?}"
    );
}

#[test]
fn blanking_a_rule_removes_its_stroke() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.labels.frame = Element::Blank;
    });
    let ops = draw_calls(&mut view, 700, 400);
    let rules = ops
        .iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .count();
    assert_eq!(rules, 11, "the gt rule set minus the labels frame bottom");
}

#[test]
fn multi_level_spanners_render_without_overlap_panics() {
    use TableCellKind::*;
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table = Table::new(&comp(), "t").cells([
        cell(Spanner, 0, 1, "abc").span(1, 3),
        cell(Spanner, 1, 1, "ab").span(1, 2),
        cell(ColumnLabel, 2, 0, "Id"),
        cell(ColumnLabel, 2, 1, "A"),
        cell(ColumnLabel, 2, 2, "B"),
        cell(ColumnLabel, 2, 3, "C"),
        cell(Body { row: 0 }, 3, 0, "r1"),
        cell(Body { row: 0 }, 3, 1, "1"),
        cell(Body { row: 0 }, 3, 2, "2"),
        cell(Body { row: 0 }, 3, 3, "3"),
        cell(Body { row: 1 }, 4, 0, "r2"),
        cell(Body { row: 1 }, 4, 1, "4"),
        cell(Body { row: 1 }, 4, 2, "5"),
        cell(Body { row: 1 }, 4, 3, "6"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 400, 300);
    // Two spanners + four labels + eight body cells.
    let text_runs = ops
        .iter()
        .filter(|op| matches!(op, Op::DrawGlyphs(_)))
        .count();
    assert_eq!(text_runs, 2 + 4 + 8);
}

#[test]
fn overlapping_cells_are_refused() {
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table = Table::new(&comp(), "t").cells([
        cell(TableCellKind::Body { row: 0 }, 0, 0, "a"),
        cell(TableCellKind::Body { row: 0 }, 0, 0, "b"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        draw_calls(&mut view, 400, 300);
    }));
    assert!(result.is_err(), "overlapping cells must panic at wire time");
}

#[test]
fn a_fixed_fill_paints_exactly_one_background() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let accent = ThemeColor::Accent.resolve(&hephaestus::plot::theme::Palette::default());
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "Id"),
        cell(ColumnLabel, 0, 1, "Value"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(Body { row: 0 }, 1, 1, "1.0"),
        cell(Body { row: 1 }, 2, 0, "b"),
        cell(Body { row: 1 }, 2, 1, "2.5")
            .fixed(hephaestus::plot::TableCellAesthetic::Fill, accent),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    let fills = ops
        .iter()
        .filter(|op| matches!(op, Op::Fill { brush: hephaestus::brush::Brush::Solid(c), .. } if *c != hephaestus::color::Color::WHITE))
        .count();
    assert_eq!(fills, 1, "only the highlighted cell paints a fill");
}

#[test]
fn a_scaled_text_size_resizes_the_cells_text() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "small"),
        cell(Body { row: 1 }, 1, 0, "large").scaled(
            hephaestus::plot::TableCellAesthetic::TextSize,
            10.0_f64,
            "sizes",
        ),
    ]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "sizes",
            hephaestus::plot::scale::continuous(0.0..=10.0).range_numbers([8.0, 20.0]),
        )
        .with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let sizes: Vec<f32> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => Some(run.font_size),
            _ => None,
        })
        .collect();
    assert_eq!(sizes.len(), 2);
    assert!(
        sizes[1] > sizes[0] * 1.5,
        "the scaled cell's text is much larger: {sizes:?}"
    );
}

#[test]
fn a_string_scale_drives_the_font_axes() {
    use hephaestus::plot::TableCellAesthetic::FontStyle;
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "plain").scaled(FontStyle, "plain", "styles"),
        cell(Body { row: 1 }, 1, 0, "fancy").scaled(FontStyle, "fancy", "styles"),
    ]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "styles",
            hephaestus::plot::scale::discrete([
                hephaestus::scales::Value::from("plain"),
                hephaestus::scales::Value::from("fancy"),
            ])
            .range_strings(["normal", "italic"].map(std::sync::Arc::from)),
        )
        .with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let styles: Vec<String> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => Some(format!("{:?}", run.font)),
            _ => None,
        })
        .collect();
    assert_eq!(styles.len(), 2, "one run per cell");
    assert_ne!(
        styles[0], styles[1],
        "the two cells shape with different font styles"
    );
}

#[test]
fn a_string_alignment_shifts_the_text() {
    use hephaestus::plot::TableCellAesthetic::Align;
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let with_align = |align: &str| {
        let mut view = PlotComposition::new(&comp()).with_table(
            Table::new(&comp(), "summary")
                // A pinned track gives the alignment slack to distribute.
                .column_width(0, hephaestus::layout::Extent::px(200.0))
                .cells([cell(Body { row: 0 }, 0, 0, "cell").fixed(Align, align.to_string())]),
        );
        let ops = draw_calls(&mut view, 500, 300);
        ops.iter()
            .find_map(|op| match op {
                Op::DrawGlyphs(run) => run.glyphs.first().map(|g| g.x),
                _ => None,
            })
            .expect("a glyph run")
    };
    let start = with_align("start");
    let end = with_align("end");
    assert!(
        end > start,
        "end-aligned text sits further right: start {start}, end {end}"
    );
}

#[test]
fn an_align_binding_beats_the_align_field() {
    use hephaestus::plot::theme::HAlign;
    use hephaestus::plot::TableCellAesthetic::Align;
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let glyph_x = |c: TableCell| {
        let mut view = PlotComposition::new(&comp()).with_table(
            Table::new(&comp(), "summary")
                .column_width(0, hephaestus::layout::Extent::px(200.0))
                .cells([c]),
        );
        draw_calls(&mut view, 500, 300)
            .iter()
            .find_map(|op| match op {
                Op::DrawGlyphs(run) => run.glyphs.first().map(|g| g.x),
                _ => None,
            })
            .expect("a glyph run")
    };
    let field = glyph_x(cell(Body { row: 0 }, 0, 0, "cell").align(HAlign::Start));
    let bound = glyph_x(
        cell(Body { row: 0 }, 0, 0, "cell")
            .align(HAlign::Start)
            .fixed(Align, "end"),
    );
    assert!(
        bound > field + 50.0,
        "the binding end-aligns over the field's start: field {field}, bound {bound}"
    );
}

#[test]
fn a_nan_font_weight_keeps_the_inherited_weight() {
    use hephaestus::plot::TableCellAesthetic::FontWeight;
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view =
        PlotComposition::new(&comp()).with_table(Table::new(&comp(), "summary").cells([
            cell(Body { row: 0 }, 0, 0, "plain"),
            cell(Body { row: 1 }, 1, 0, "nan").fixed(FontWeight, f64::NAN),
        ]));
    let weights: Vec<_> = draw_calls(&mut view, 500, 300)
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => Some(run.source.as_ref()?.font.weight),
            _ => None,
        })
        .collect();
    assert_eq!(weights.len(), 2, "one run per cell");
    assert_eq!(
        weights[0], weights[1],
        "a NaN weight applies nothing: {weights:?}"
    );
}

#[test]
fn a_later_aesthetic_binding_wins() {
    use hephaestus::plot::TableCellAesthetic::Fill;
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    // Scaled first, then raw over it: the raw value wins.
    let table = Table::new(&comp(), "summary").cells([cell(Body { row: 0 }, 0, 0, "a")
        .scaled(TableCellAesthetic::Fill, 0.0_f64, "heat")
        .fixed(Fill, hephaestus::color::rgb8(0, 128, 0))]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "heat",
            hephaestus::plot::scale::continuous(0.0..=10.0).range_colors([
                hephaestus::color::rgb8(255, 0, 0),
                hephaestus::color::rgb8(0, 0, 255),
            ]),
        )
        .with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let fills = non_white_fills(&ops);
    assert_eq!(fills, vec![hephaestus::color::rgb8(0, 128, 0)]);
}

#[test]
fn row_groups_summaries_and_footnotes_render_in_order() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "Id"),
        cell(ColumnLabel, 0, 1, "Value"),
        cell(RowGroup, 1, 0, "first").span(1, 2),
        cell(Body { row: 0 }, 2, 0, "a"),
        cell(Body { row: 0 }, 2, 1, "1.0"),
        cell(Body { row: 1 }, 3, 0, "b"),
        cell(Body { row: 1 }, 3, 1, "2.0"),
        cell(RowGroup, 4, 0, "second").span(1, 2),
        cell(Body { row: 2 }, 5, 0, "c"),
        cell(Body { row: 2 }, 5, 1, "3.0"),
        cell(Summary { row: 0 }, 6, 0, "All"),
        cell(Summary { row: 0 }, 6, 1, "6.0"),
        cell(Footnote, 7, 0, "A note.").span(1, 2),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 400);
    // One label row (2) + two group headers + six body cells + two
    // summary cells + one footnote.
    let runs = ops
        .iter()
        .filter(|op| matches!(op, Op::DrawGlyphs(_)))
        .count();
    assert_eq!(runs, 2 + 2 + 6 + 2 + 1);
}

/// Glyph ys of runs drawn under any pick scope with the given part
/// name, sorted ascending.
fn glyph_ys(ops: &[Op], part: &str) -> Vec<f64> {
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut ys = Vec::new();
    for op in ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some(part)) => {
                ys.extend(run.glyphs.iter().map(|g| f64::from(g.y)));
            }
            _ => {}
        }
    }
    ys.sort_by(f64::total_cmp);
    ys
}

#[test]
fn summary_rows_draw_a_rule_above_the_run_and_none_between() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(Body { row: 1 }, 2, 0, "b"),
        cell(Summary { row: 0 }, 3, 0, "s1"),
        cell(Summary { row: 1 }, 4, 0, "s2"),
        cell(Footnote, 5, 0, "f"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // gt draws a 1.5pt rule (2px at 96dpi) above the first summary
    // row and nothing between the two. Below the run there is no
    // rule of its own: the run's bottom edge is the body box's outer
    // border, delegated to the body frame — which gt leaves sideless.
    let summary_ys = glyph_ys(&ops, "table_summary");
    let (s1, s2) = (
        summary_ys.first().copied().expect("s1 glyphs"),
        summary_ys.last().copied().expect("s2 glyphs"),
    );
    // Light 2px rules only: the table's darker outer edges are
    // excluded by color.
    let light = hephaestus::color::rgb8(0xd3, 0xd3, 0xd3);
    let wide_rules: Vec<f64> = stroke_segments(&ops)
        .iter()
        .filter(|(bb, w, c, part)| {
            part == "table_rule" && bb.height() == 0.0 && (*w - 2.0).abs() < 1e-6 && *c == light
        })
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    let any_between: Vec<(f64, f64)> = stroke_segments(&ops)
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, w, _, _)| (bb.y0, *w))
        .filter(|&(y, _)| y > s1 + 0.5 && y < s2 - 0.5)
        .collect();
    assert!(
        any_between.is_empty(),
        "no rule of any width between summary rows: {any_between:?}"
    );
    let rules = wide_rules;
    let nearest_above = rules
        .iter()
        .copied()
        .filter(|&y| y < s1)
        .fold(f64::NEG_INFINITY, f64::max);
    let nearest_below = rules
        .iter()
        .copied()
        .filter(|&y| y > s2)
        .fold(f64::INFINITY, f64::min);
    // The run's own top rule sits just above the first row's glyphs —
    // within one row height, unlike the labels separator, which the
    // width filter also catches.
    assert!(
        s1 - nearest_above < 30.0,
        "a rule immediately above the run: {rules:?}"
    );
    assert!(
        nearest_below.is_infinite(),
        "no rule below the run — the body's border is sideless: {rules:?}"
    );
}

#[test]
fn the_summary_frame_cascades_through_the_body() {
    use TableCellKind::*;
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "a"),
        cell(Summary { row: 0 }, 1, 0, "s"),
        cell(Footnote, 2, 0, "f"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    view.update_theme(|theme| {
        // Leave the summary frame unset so it falls through to the
        // body's, which is red — the summary is the body's child,
        // like the stub.
        theme.table.rules.summary.frame = Element::Inherit;
        theme.table.rules.body.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Fixed(red)),
            border_widths_pt: Some([
                None,
                None,
                Some(hephaestus::plot::theme::Length::Abs(2.25)),
                None,
            ]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let summary_ys = glyph_ys(&ops, "table_summary");
    let s = summary_ys.first().copied().expect("summary glyphs");
    // The rule below the summary row is the body's bottom, red at
    // 2.25pt = 3px at 96dpi.
    let red_below = stroke_segments(&ops)
        .into_iter()
        .filter(|(bb, w, c, part)| {
            *c == red
                && part == "table_rule"
                && bb.height() == 0.0
                && bb.y0 > s
                && (*w - 3.0).abs() < 1e-6
        })
        .count();
    assert_eq!(red_below, 1, "the body's bottom runs under the summary");
}

#[test]
fn the_stub_separator_runs_through_a_summary_run() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary")
        .cells([
            cell(ColumnLabel, 0, 0, "h"),
            cell(ColumnLabel, 0, 1, "v"),
            cell(Stub { row: 0 }, 1, 0, "a"),
            cell(Body { row: 0 }, 1, 1, "1"),
            cell(Summary { row: 0 }, 2, 0, "s1"),
            cell(Summary { row: 0 }, 2, 1, "2"),
            cell(Summary { row: 1 }, 3, 0, "s2"),
            cell(Summary { row: 1 }, 3, 1, "3"),
        ])
        .stub_column(0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // The stub | body edge is the stub frame's right side, gt's light
    // 1.5pt (2px at 96dpi). It runs from the labels separator through
    // the body row *and* the summary run: the last summary row's
    // glyphs sit above the rule's lower end.
    let light = hephaestus::color::rgb8(0xd3, 0xd3, 0xd3);
    let stub_verticals: Vec<_> = stroke_segments(&ops)
        .into_iter()
        .filter(|(bb, w, c, part)| {
            part == "table_rule"
                && bb.width() == 0.0
                && *c == light
                && (*w - 1.5 * 96.0 / 72.0).abs() < 1e-6
        })
        .collect();
    assert_eq!(stub_verticals.len(), 1, "one stub separator");
    let last_summary_y = glyph_ys(&ops, "table_summary")
        .last()
        .copied()
        .expect("summary glyphs");
    let (bb, _, _, _) = &stub_verticals[0];
    assert!(
        bb.y1 > last_summary_y,
        "the separator runs past the last summary row: {bb:?} vs glyph y {last_summary_y}"
    );
}

#[test]
fn a_role_layers_padding_resizes_its_rows() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(Body { row: 1 }, 2, 0, "b"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    // The first body row's glyph y: the label row's growth pushes
    // every row beneath it down.
    let body_y = |view: &mut PlotComposition| {
        let ops = draw_calls(view, 500, 300);
        glyph_ys(&ops, "table_cell")
            .first()
            .copied()
            .expect("body glyphs")
    };
    let y0 = body_y(&mut view);
    view.update_theme(|theme| {
        // Pad the column labels 12pt vertically: the label row grows
        // by (12 − 3.75)pt top and bottom = 22px at 96dpi.
        theme.table.heading.column_label.padding = Some(hephaestus::plot::theme::MarginPart::new(
            hephaestus::plot::theme::Length::Abs(12.0),
            hephaestus::plot::theme::Length::Abs(12.0),
            hephaestus::plot::theme::Length::Abs(12.0),
            hephaestus::plot::theme::Length::Abs(12.0),
        ));
    });
    let y1 = body_y(&mut view);
    let grew = (12.0 - 3.75) * 2.0 * 96.0 / 72.0;
    assert!(
        (y1 - y0 - grew).abs() < 0.5,
        "the label row's padding pushes the body down: {y0} → {y1}"
    );
}

#[test]
fn a_double_rule_strokes_twice_at_third_widths() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    // The summary frame's bottom faces a grand summary row: a sibling
    // region, the one arrangement where a special body region's frame
    // claims. Against a body row or the table's edge it would not
    // claim — those edges are the body's own frame.
    let table = Table::new(&comp(), "summary").cells([
        cell(Summary { row: 0 }, 0, 0, "s"),
        cell(GrandSummary { row: 0 }, 1, 0, "g"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    view.update_theme(|theme| {
        // Double the summary frame's bottom at a width that divides
        // cleanly and outweighs the grand summary's 6px double: 6pt
        // at 96dpi = 8px, two 8/3px strokes at ±8/3px.
        theme.table.rules.summary.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Ink),
            border_widths_pt: Some([
                None,
                None,
                Some(hephaestus::plot::theme::Length::Abs(6.0)),
                None,
            ]),
            border_styles: Some([
                None,
                None,
                Some(hephaestus::plot::theme::LineStyle::Double),
                None,
            ]),
            ..RectElement::default()
        });
        // Keep the body interior out of the count.
        theme.table.rules.body.horizontal = Element::Blank;
    });
    let ops = draw_calls(&mut view, 500, 300);
    let sub = 8.0 / 3.0;
    let doubles: Vec<f64> = stroke_segments(&ops)
        .into_iter()
        .filter(|(bb, w, _, part)| {
            part == "table_rule" && bb.height() == 0.0 && (*w - sub).abs() < 1e-6
        })
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    assert_eq!(doubles.len(), 2, "the double rule is two strokes");
    assert!(
        (doubles[1] - doubles[0] - 2.0 * sub).abs() < 1e-6,
        "the pair straddles the edge at ±⅓ of the width: {doubles:?}"
    );
}

#[test]
fn a_grand_summary_run_draws_its_double_rule_only_inside_the_body() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(Summary { row: 0 }, 2, 0, "s"),
        cell(GrandSummary { row: 0 }, 3, 0, "g1"),
        cell(GrandSummary { row: 1 }, 4, 0, "g2"),
        cell(Footnote, 5, 0, "f"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // The default grand summary frame is a double 4.5pt rule (6px at
    // 96dpi): two 2px strokes 4px apart — drawn only against the
    // summary run above. The run's bottom edge is the body box's
    // outer border, delegated to the body frame — which gt leaves
    // sideless, so no rule draws there either. (The light-color
    // filter excludes the table's darker outer edges.) Nothing draws
    // between the two grand summary rows.
    let light = hephaestus::color::rgb8(0xd3, 0xd3, 0xd3);
    let grand_ys = glyph_ys(&ops, "table_grand_summary");
    let (g1, g2) = (
        grand_ys.first().copied().expect("g1 glyphs"),
        grand_ys.last().copied().expect("g2 glyphs"),
    );
    let subs: Vec<f64> = stroke_segments(&ops)
        .into_iter()
        .filter(|(bb, w, c, part)| {
            part == "table_rule" && bb.height() == 0.0 && (*w - 2.0).abs() < 1e-6 && *c == light
        })
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    let pair_near = |y: f64, below: bool| {
        subs.iter()
            .copied()
            .filter(|&s| {
                if below {
                    s > y && s - y < 30.0
                } else {
                    s < y && y - s < 30.0
                }
            })
            .count()
    };
    assert_eq!(pair_near(g1, false), 2, "a double rule above the run");
    assert_eq!(
        pair_near(g2, true),
        0,
        "no rule below the run — the body's border is sideless"
    );
    let between: Vec<(f64, f64)> = stroke_segments(&ops)
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, w, _, _)| (bb.y0, *w))
        .filter(|&(y, _)| y > g1 + 0.5 && y < g2 - 0.5)
        .collect();
    assert!(
        between.is_empty(),
        "no rule of any width between grand summary rows: {between:?}"
    );
}

#[test]
fn a_double_rule_cuts_the_verticals_it_crosses() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary")
        .cells([
            cell(ColumnLabel, 0, 0, "h"),
            cell(ColumnLabel, 0, 1, "v"),
            cell(Stub { row: 0 }, 1, 0, "a"),
            cell(Body { row: 0 }, 1, 1, "1"),
            cell(Summary { row: 0 }, 2, 0, "s"),
            cell(Summary { row: 0 }, 2, 1, "2"),
            cell(GrandSummary { row: 0 }, 3, 0, "g"),
            cell(GrandSummary { row: 0 }, 3, 1, "3"),
        ])
        .stub_column(0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    let segments = stroke_segments(&ops);
    // The grand summary's double rule above the run: two horizontal
    // 2px strokes (1.5pt at 96dpi) 4px apart.
    let mut pair_ys: Vec<f64> = segments
        .iter()
        .filter(|(bb, w, _, part)| {
            part == "table_rule" && bb.height() == 0.0 && (*w - 2.0).abs() < 1e-6
        })
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    pair_ys.sort_by(f64::total_cmp);
    let pair = pair_ys
        .windows(2)
        .find(|w| (w[1] - w[0] - 4.0).abs() < 1e-6)
        .expect("the double rule's two strokes");
    let (top, bottom) = (pair[0], pair[1]);
    // The stub separator is clipped at the double rule's band rather
    // than painting through it — and resumes below it.
    let stub_verticals: Vec<_> = segments
        .iter()
        .filter(|(bb, w, _, part)| {
            part == "table_rule" && bb.width() == 0.0 && (*w - 2.0).abs() < 1e-6
        })
        .collect();
    assert!(
        !stub_verticals.is_empty(),
        "the stub separator draws somewhere"
    );
    for (bb, _, _, _) in &stub_verticals {
        assert!(
            bb.y1 <= top + 1e-6 || bb.y0 >= bottom - 1e-6,
            "a vertical crosses the double rule: {bb:?} vs pair at {top}/{bottom}"
        );
    }
    assert!(
        stub_verticals
            .iter()
            .any(|(bb, _, _, _)| bb.y0 >= bottom - 1e-6),
        "the separator resumes below the double rule"
    );
}

#[test]
fn a_grand_summary_abutting_body_rows_draws_its_divider_against_them() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(GrandSummary { row: 0 }, 2, 0, "g"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // The edge between the body row and the grand summary is internal
    // to the full body region: the grand summary's double 4.5pt
    // frame — two 2px strokes 4px apart — draws there. The run's
    // bottom edge is the body box's outer border, delegated to the
    // body frame — which gt leaves sideless, so nothing draws there.
    // (The light-color filter excludes the table's darker outer
    // edges.)
    let light = hephaestus::color::rgb8(0xd3, 0xd3, 0xd3);
    let grand_y = glyph_ys(&ops, "table_grand_summary")
        .first()
        .copied()
        .expect("grand summary glyphs");
    let subs: Vec<f64> = stroke_segments(&ops)
        .iter()
        .filter(|(bb, w, c, part)| {
            part == "table_rule" && bb.height() == 0.0 && (*w - 2.0).abs() < 1e-6 && *c == light
        })
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    let near = |below: bool| {
        subs.iter()
            .copied()
            .filter(|&y| {
                if below {
                    y > grand_y && y - grand_y < 30.0
                } else {
                    y < grand_y && grand_y - y < 30.0
                }
            })
            .count()
    };
    assert_eq!(near(false), 2, "the double rule above the run");
    assert_eq!(
        near(true),
        0,
        "no rule below the run — the body's border is sideless"
    );
}

/// Two body cells with a scale-driven fill: one at each end of a
/// continuous red→blue ramp.
fn scaled_fill_view() -> PlotComposition {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "Id"),
        cell(ColumnLabel, 0, 1, "Value"),
        cell(Body { row: 0 }, 1, 0, "a"),
        cell(Body { row: 0 }, 1, 1, "1.0").scaled(TableCellAesthetic::Fill, 0.0_f64, "heat"),
        cell(Body { row: 1 }, 2, 0, "b"),
        cell(Body { row: 1 }, 2, 1, "2.0").scaled(TableCellAesthetic::Fill, 10.0_f64, "heat"),
    ]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "heat",
            hephaestus::plot::scale::continuous(0.0..=10.0).range_colors([
                hephaestus::color::rgb8(255, 0, 0),
                hephaestus::color::rgb8(0, 0, 255),
            ]),
        )
        .with_table(table);
    gt_table(&mut view);
    view
}

/// Non-white solid fill colors, in draw order.
fn non_white_fills(ops: &[Op]) -> Vec<hephaestus::color::Color> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Fill {
                brush: hephaestus::brush::Brush::Solid(c),
                ..
            } if *c != hephaestus::color::Color::WHITE => Some(*c),
            _ => None,
        })
        .collect()
}

#[test]
fn a_scaled_fill_maps_the_value_through_the_registry() {
    let ops = draw_calls(&mut scaled_fill_view(), 500, 300);
    let fills = non_white_fills(&ops);
    assert_eq!(
        fills,
        vec![
            hephaestus::color::rgb8(255, 0, 0),
            hephaestus::color::rgb8(0, 0, 255)
        ],
        "the two cells paint the ramp's endpoints"
    );
}

#[test]
fn the_default_text_color_flips_with_the_cell_fill() {
    use TableCellKind::*;
    // No theme edit, no per-cell binding: the concrete default text
    // color is the ink/paper contrast, measured against the cell fill.
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "light").fixed(
            TableCellAesthetic::Fill,
            hephaestus::color::rgb(1.0, 1.0, 1.0),
        ),
        cell(Body { row: 1 }, 1, 0, "dark").fixed(
            TableCellAesthetic::Fill,
            hephaestus::color::rgb(0.0, 0.0, 0.0),
        ),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let colors: Vec<hephaestus::color::Color> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => match &run.brush {
                hephaestus::brush::Brush::Solid(c) => Some(*c),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        vec![
            hephaestus::color::rgb(0.0, 0.0, 0.0),
            hephaestus::color::rgb(1.0, 1.0, 1.0)
        ],
        "ink on the white cell, paper on the black one"
    );
}

#[test]
fn a_contrast_text_color_flips_with_the_scaled_fill() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "light").scaled(TableCellAesthetic::Fill, 0.0_f64, "shade"),
        cell(Body { row: 1 }, 1, 0, "dark").scaled(TableCellAesthetic::Fill, 10.0_f64, "shade"),
    ]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "shade",
            hephaestus::plot::scale::continuous(0.0..=10.0).range_colors([
                hephaestus::color::rgb(1.0, 1.0, 1.0),
                hephaestus::color::rgb(0.0, 0.0, 0.0),
            ]),
        )
        .with_table(table);
    view.update_theme(|theme| {
        theme.table.body.all.text = Element::Set(hephaestus::plot::theme::TextElement {
            color: Some(ThemeColor::contrast(ThemeColor::Ink, ThemeColor::Paper)),
            ..Default::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let colors: Vec<hephaestus::color::Color> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => match &run.brush {
                hephaestus::brush::Brush::Solid(c) => Some(*c),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        vec![
            hephaestus::color::rgb(0.0, 0.0, 0.0),
            hephaestus::color::rgb(1.0, 1.0, 1.0)
        ],
        "ink on the white cell, paper on the black one"
    );
}

#[test]
fn a_themed_binding_carries_a_contrast_color_per_cell() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "dark")
            .fixed(
                TableCellAesthetic::Fill,
                hephaestus::color::rgb(0.0, 0.0, 0.0),
            )
            .themed(
                TableCellAesthetic::Color,
                ThemeColor::contrast(ThemeColor::Ink, ThemeColor::Paper),
            ),
        cell(Body { row: 1 }, 1, 0, "light")
            .fixed(
                TableCellAesthetic::Fill,
                hephaestus::color::rgb(1.0, 1.0, 1.0),
            )
            .themed(
                TableCellAesthetic::Color,
                ThemeColor::contrast(ThemeColor::Ink, ThemeColor::Paper),
            ),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let colors: Vec<hephaestus::color::Color> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => match &run.brush {
                hephaestus::brush::Brush::Solid(c) => Some(*c),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        colors,
        vec![
            hephaestus::color::rgb(1.0, 1.0, 1.0),
            hephaestus::color::rgb(0.0, 0.0, 0.0)
        ],
        "paper text on the black cell, ink on the white one"
    );
}

#[test]
fn a_themed_binding_on_a_non_color_aesthetic_applies_nothing() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([cell(Body { row: 0 }, 0, 0, "plain")
        .themed(TableCellAesthetic::TextSize, ThemeColor::Accent)]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    // The cell still renders its text, at the theme's default size —
    // the misplaced binding contributes nothing rather than erroring.
    let runs = ops
        .iter()
        .filter(|op| matches!(op, Op::DrawGlyphs(_)))
        .count();
    assert_eq!(runs, 1);
}

#[test]
fn a_scaled_color_recolors_the_cells_text() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "plain"),
        cell(Body { row: 1 }, 1, 0, "scaled").scaled(TableCellAesthetic::Color, 10.0_f64, "heat"),
    ]);
    let mut view = PlotComposition::new(&comp())
        .add_scale(
            "heat",
            hephaestus::plot::scale::continuous(0.0..=10.0).range_colors([
                hephaestus::color::rgb8(255, 0, 0),
                hephaestus::color::rgb8(0, 0, 255),
            ]),
        )
        .with_table(table);
    let ops = draw_calls(&mut view, 500, 300);
    let brushes: Vec<&hephaestus::brush::Brush> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) => Some(&run.brush),
            _ => None,
        })
        .collect();
    assert_eq!(brushes.len(), 2);
    assert!(
        matches!(brushes[0], hephaestus::brush::Brush::Solid(c) if {
            let [r, g, b, _] = c.components;
            r == 0.0 && g == 0.0 && b == 0.0
        }),
        "the plain cell keeps the theme's ink"
    );
    assert!(
        matches!(brushes[1], hephaestus::brush::Brush::Solid(c) if *c == hephaestus::color::rgb8(0, 0, 255)),
        "the scaled cell draws in the ramp's end color"
    );
}

#[test]
fn a_raw_aesthetic_beats_the_theme_cascade() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let accent = ThemeColor::Accent.resolve(&hephaestus::plot::theme::Palette::default());
    // Body row ordinal 1 is even parity, so the themed stripe below
    // would paint this cell; the raw aesthetic wins over the cascade.
    let mut view = PlotComposition::new(&comp()).with_table(
        Table::new(&comp(), "summary").cells([cell(Body { row: 1 }, 0, 0, "a")
            .fixed(hephaestus::plot::TableCellAesthetic::Fill, accent)]),
    );
    view.update_theme(|theme| {
        theme.table.body.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.05)),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    let ops = draw_calls(&mut view, 500, 300);
    let fills = non_white_fills(&ops);
    assert_eq!(fills.len(), 1, "the raw aesthetic wins; only it paints");
    assert_eq!(
        fills[0], accent,
        "the fill is the raw accent, not the stripe"
    );
}

#[test]
fn an_unregistered_scaled_name_draws_nothing_and_validates() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([cell(Body { row: 0 }, 0, 0, "a").scaled(
        TableCellAesthetic::Fill,
        1.0_f64,
        "nope",
    )]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let issues = view.validate();
    assert!(
        issues.iter().any(|issue| matches!(
            issue,
            hephaestus::plot::composition::ValidationIssue::TableMissingScale { scale_name, .. }
                if scale_name == "nope"
        )),
        "validate reports the unknown scale: {issues:?}"
    );
    let ops = draw_calls(&mut view, 500, 300);
    assert!(
        non_white_fills(&ops).is_empty(),
        "an unresolvable binding paints nothing"
    );
}

#[test]
fn markdown_cells_size_to_content_not_the_container() {
    // Regression: an empty cell shaped through the rich pipeline
    // reported a 20 em natural width (the hr placeholder, applied
    // unconditionally), so a theme opting table text into markdown
    // ballooned the column to fill the patch.
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = |markdown: bool| {
        let mut theme = hephaestus::plot::theme::Theme::default();
        theme.text.markdown = Some(markdown);
        PlotComposition::new(&comp())
            .theme(theme)
            .with_table(Table::new(&comp(), "summary").cells([
                cell(ColumnLabel, 0, 0, ""),
                cell(ColumnLabel, 0, 1, "y"),
                cell(Stub { row: 0 }, 1, 0, "a").span(2, 1),
                cell(Body { row: 0 }, 1, 1, "10.5"),
                cell(Body { row: 1 }, 2, 1, "20.25"),
            ]))
    };
    // The x the "y" column label draws at, in each rendering.
    let label_x = |view: &mut PlotComposition| {
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(400.0, 200.0), 96.0);
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(run) => {
                    let c = run.transform.as_coeffs();
                    let source = run.source.as_ref()?;
                    (source.text == "y")
                        .then(|| c[4] + f64::from(run.glyphs.first().map(|g| g.x).unwrap_or(0.0)))
                }
                _ => None,
            })
            .next()
            .expect("the y label drew")
    };
    let plain = label_x(&mut table(false));
    let markdown = label_x(&mut table(true));
    assert!(
        (plain - markdown).abs() < 0.5,
        "markdown must not change the cell box: plain x = {plain}, markdown x = {markdown}"
    );
}

#[test]
fn a_bottom_valigned_label_draws_at_the_bottom_of_its_cell() {
    // A column label spanning two rows moves to the cell's bottom edge
    // under `valign: Bottom` (gt's column-label alignment); the default
    // `Middle` centers it.
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = |valign| {
        let mut theme = hephaestus::plot::theme::Theme::default();
        let Element::Set(text) = &mut theme.table.heading.column_label.text else {
            unreachable!("the default theme sets column-label text")
        };
        text.valign = Some(valign);
        PlotComposition::new(&comp())
            .theme(theme)
            .with_table(Table::new(&comp(), "summary").cells([
                cell(ColumnLabel, 0, 0, "lbl").span(2, 1),
                cell(Body { row: 0 }, 0, 1, "1"),
                cell(Body { row: 1 }, 1, 1, "2"),
            ]))
    };
    let label_y = |view: &mut PlotComposition| {
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(run) => {
                    let c = run.transform.as_coeffs();
                    let source = run.source.as_ref()?;
                    (source.text == "lbl")
                        .then(|| c[5] + f64::from(run.glyphs.first().map(|g| g.y).unwrap_or(0.0)))
                }
                _ => None,
            })
            .next()
            .expect("the label drew")
    };
    let middle = label_y(&mut table(hephaestus::plot::theme::VAlign::Middle));
    let bottom = label_y(&mut table(hephaestus::plot::theme::VAlign::Bottom));
    assert!(
        bottom > middle + 5.0,
        "bottom alignment moves the label down: middle y = {middle}, bottom y = {bottom}"
    );
}

#[test]
fn a_string_valign_aesthetic_moves_the_cells_text() {
    // The per-cell form of valign: a fixed string aesthetic on one
    // spanning label, matched against the same label themed Bottom.
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let label_y = |label: TableCell| {
        let mut view =
            PlotComposition::new(&comp()).with_table(Table::new(&comp(), "summary").cells([
                label,
                cell(Body { row: 0 }, 0, 1, "1"),
                cell(Body { row: 1 }, 1, 1, "2"),
            ]));
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(run) => {
                    let c = run.transform.as_coeffs();
                    let source = run.source.as_ref()?;
                    (source.text == "lbl")
                        .then(|| c[5] + f64::from(run.glyphs.first().map(|g| g.y).unwrap_or(0.0)))
                }
                _ => None,
            })
            .next()
            .expect("the label drew")
    };
    // A Body cell: the column label's default valign is Bottom in the
    // gt theme, so the aesthetic needs a middle-aligned cell to move.
    let plain = label_y(cell(Body { row: 0 }, 0, 0, "lbl").span(2, 1));
    let bottom = label_y(
        cell(Body { row: 0 }, 0, 0, "lbl")
            .span(2, 1)
            .fixed(hephaestus::plot::TableCellAesthetic::Valign, "bottom"),
    );
    assert!(
        bottom > plain + 5.0,
        "the valign aesthetic moves the label: default y = {plain}, bottom y = {bottom}"
    );
}

#[test]
fn whole_table_anchoring_centers_the_table_in_an_oversized_panel() {
    // With a fixed-size (Fr) patch larger than the table, the theme's
    // whole-table halign/valign anchor the solved grid in the panel;
    // the defaults (Start/Top) leave it at the top-left.
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = |anchor: Option<(
        hephaestus::plot::theme::HAlign,
        hephaestus::plot::theme::VAlign,
    )>| {
        let mut theme = hephaestus::plot::theme::Theme {
            table: TableTheme::gt(),
            ..hephaestus::plot::theme::Theme::default()
        };
        if let Some((h, v)) = anchor {
            theme.table.halign = h;
            theme.table.valign = v;
        }
        PlotComposition::new(&comp())
            .theme(theme)
            .with_table(Table::new(&comp(), "summary").cells([
                cell(ColumnLabel, 0, 0, "A"),
                cell(Body { row: 0 }, 1, 0, "1"),
            ]))
    };
    let table_bbox = |view: &mut PlotComposition| {
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(800.0, 400.0), 96.0);
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { path, .. } => Some(hephaestus::path::bounding_box(path)),
                _ => None,
            })
            .reduce(|a, b| a.union(b))
            .expect("the table drew rules")
    };
    let default = table_bbox(&mut table(None));
    let centered = table_bbox(&mut table(Some((
        hephaestus::plot::theme::HAlign::Center,
        hephaestus::plot::theme::VAlign::Middle,
    ))));
    // The patch is the left half of an 800×400 canvas: centered means
    // the bbox's center lands on the patch's center (within a few px
    // of padding asymmetry); default leaves it hard against the edge.
    assert!(
        (default.x0 - 12.0).abs() < 6.0,
        "default anchors top-left: x0 = {}",
        default.x0
    );
    let cx = (centered.x0 + centered.x1) / 2.0;
    let cy = (centered.y0 + centered.y1) / 2.0;
    assert!(
        (cx - 200.0).abs() < 6.0,
        "centered horizontally in the 400px patch: cx = {cx}"
    );
    assert!(
        (cy - 200.0).abs() < 6.0,
        "centered vertically in the 400px patch: cy = {cy}"
    );
}

#[test]
fn natural_size_matches_the_rendered_extent() {
    // The query answers through the same wiring render uses: rendering
    // at the returned size clips nothing and squeezes no track below
    // its content minimum — the table fills its patch exactly, and the
    // slack `Fr` semantics leaves sits in the empty spare patch.
    let mut view = build();
    let size = view.natural_size(96.0);
    let mut scene = RecordingScene::new();
    view.render(&mut scene, size, 96.0);
    let drawn = scene
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Stroke { path, .. } | Op::Fill { path, .. } => {
                Some(hephaestus::path::bounding_box(path))
            }
            _ => None,
        })
        .reduce(|a, b| a.union(b))
        .expect("the table drew");
    assert!(drawn.x1 <= size.width + 0.5, "no horizontal clipping");
    assert!(drawn.y1 <= size.height + 0.5, "no vertical clipping");
    // The table's patch gets exactly the table's footprint (both Fr
    // columns claim the wider one's minimum), and the table fills it.
    assert!(
        (drawn.x1 - size.width / 2.0).abs() < 1.0,
        "the table fills its own patch: drawn x1 {}, patch edge {}",
        drawn.x1,
        size.width / 2.0
    );
    assert!(
        (drawn.height() - size.height).abs() < 1.0,
        "no vertical slack: drawn {}, queried {}",
        drawn.height(),
        size.height
    );
}

#[test]
fn natural_size_sums_a_grid_of_tables() {
    // A 2×2 composition of tables on the stock (Fr) tracks reports the
    // sum of the four footprints.
    use TableCellKind::*;
    let one = |id: &str| {
        let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new(id).into()]);
        Table::new(&comp(), id).cells([
            cell(ColumnLabel, 0, 0, "A"),
            cell(Body { row: 0 }, 1, 0, "1"),
        ])
    };
    let comp = || {
        hephaestus::composition::grid(
            2,
            2,
            vec![
                Patch::new("a").into(),
                Patch::new("b").into(),
                Patch::new("c").into(),
                Patch::new("d").into(),
            ],
        )
    };
    let single_comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("a").into()]);
    let single = PlotComposition::new(&single_comp()).with_table(one("a"));
    let quad = PlotComposition::new(&comp())
        .with_table(one("a"))
        .with_table(one("b"))
        .with_table(one("c"))
        .with_table(one("d"));
    let s1 = single.natural_size(96.0);
    let s4 = quad.natural_size(96.0);
    assert!(
        (s4.width - 2.0 * s1.width).abs() < 1.0,
        "two columns of tables: {s1:?} vs {s4:?}"
    );
    assert!(
        (s4.height - 2.0 * s1.height).abs() < 1.0,
        "two rows of tables: {s1:?} vs {s4:?}"
    );
}

#[test]
fn natural_size_scales_with_dpi() {
    let lo = build().natural_size(96.0);
    let hi = build().natural_size(192.0);
    assert!((hi.width - 2.0 * lo.width).abs() < 1.0);
    assert!((hi.height - 2.0 * lo.height).abs() < 1.0);
}

#[test]
fn natural_size_floors_flexible_content() {
    use TableCellKind::*;
    // A plot panel expands from nothing: the composition reports its
    // chrome only. A percent table column contributes the absolute
    // part of its extent — here, nothing.
    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let percent_table = Table::new(&comp(), "t")
        .cells([
            cell(Body { row: 0 }, 0, 0, "x"),
            cell(Body { row: 0 }, 0, 1, "y"),
        ])
        .column_width(0, hephaestus::layout::Extent::percent(0.5));
    let with_plot = PlotComposition::new(&comp())
        .with_table(percent_table)
        .with_plot(hephaestus::plot::Plot::new(&comp(), "p"));
    let size = with_plot.natural_size(96.0);
    let bare = build().natural_size(96.0);
    assert!(
        size.width < bare.width,
        "percent column + zero panel floor below a real table: {size:?}"
    );
}

#[test]
fn a_patch_holding_both_a_plot_and_a_table_validates() {
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let view = PlotComposition::new(&comp())
        .with_plot(hephaestus::plot::Plot::new(&comp(), "summary"))
        .with_table(Table::new(&comp(), "summary").cells([cell(
            TableCellKind::Body { row: 0 },
            0,
            0,
            "a",
        )]));
    let issues = view.validate();
    assert!(
        issues.iter().any(|issue| matches!(
            issue,
            hephaestus::plot::composition::ValidationIssue::TableOverPlot { patch_id }
                if patch_id == "summary"
        )),
        "validate reports the overpainted patch: {issues:?}"
    );
}

#[test]
#[should_panic(expected = "share grid row 1 but name different row ordinals")]
fn disagreeing_row_ordinals_in_one_grid_row_are_refused() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view =
        PlotComposition::new(&comp()).with_table(Table::new(&comp(), "summary").cells([
            cell(Body { row: 0 }, 1, 0, "1"),
            cell(Body { row: 1 }, 1, 1, "2"),
        ]));
    draw_calls(&mut view, 800, 600);
}

#[test]
fn column_parity_stripes_columns() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view =
        PlotComposition::new(&comp()).with_table(Table::new(&comp(), "summary").cells([
            cell(ColumnLabel, 0, 0, "A"),
            cell(ColumnLabel, 0, 1, "B"),
            cell(ColumnLabel, 0, 2, "C"),
            cell(Body { row: 0 }, 1, 0, "1"),
            cell(Body { row: 0 }, 1, 1, "2"),
            cell(Body { row: 0 }, 1, 2, "3"),
            cell(Body { row: 1 }, 2, 0, "4"),
            cell(Body { row: 1 }, 2, 1, "5"),
            cell(Body { row: 1 }, 2, 2, "6"),
        ]));
    gt_table(&mut view);
    view.update_theme(|theme| {
        theme.table.columns.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::Accent),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    let ops = draw_calls(&mut view, 600, 300);
    // One even column (index 1) times two body rows.
    let fills = ops
        .iter()
        .filter(|op| matches!(op, Op::Fill { brush: hephaestus::brush::Brush::Solid(c), .. } if *c != hephaestus::color::Color::WHITE))
        .count();
    assert_eq!(fills, 2, "one fill per even-column body cell");
}

#[test]
fn column_parity_counts_from_the_first_body_column() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    // A stub column then three body columns: the even layer takes the
    // second body column (grid column 2), not grid columns 1 and 3.
    let mut cells = vec![
        cell(StubHead, 0, 0, ""),
        cell(ColumnLabel, 0, 1, "A"),
        cell(ColumnLabel, 0, 2, "B"),
        cell(ColumnLabel, 0, 3, "C"),
    ];
    for r in 0..2u16 {
        let row = r as usize;
        cells.push(cell(Stub { row }, r + 1, 0, "s"));
        for c in 1..4u16 {
            cells.push(cell(Body { row }, r + 1, c, "v"));
        }
    }
    let mut view = PlotComposition::new(&comp())
        .with_table(Table::new(&comp(), "summary").cells(cells).stub_column(0));
    gt_table(&mut view);
    let accent = ThemeColor::Accent.resolve(&hephaestus::plot::theme::Palette::default());
    view.update_theme(|theme| {
        theme.table.columns.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::Accent),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    let ops = draw_calls(&mut view, 600, 300);
    let fills: Vec<f64> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Fill {
                brush: hephaestus::brush::Brush::Solid(c),
                path,
                ..
            } if *c == accent => Some(hephaestus::path::bounding_box(path).x0),
            _ => None,
        })
        .collect();
    assert_eq!(fills.len(), 2, "one even body column times two rows");
    assert!(
        (fills[0] - fills[1]).abs() < 1e-6,
        "both fills sit in the same column: {fills:?}"
    );
}

/// The load-bearing document test: a composition mixing a plot and a
/// table round-trips, and the reloaded composition emits exactly the
/// same draw calls at sizes the writer never saw — the table's cells
/// re-solve at the new width like every other layout.
#[cfg(feature = "document")]
#[test]
fn a_mixed_composition_round_trips_through_a_document() {
    use hephaestus::document::{read_composition, write_composition, ReadContext, WriteOptions};
    use hephaestus::plot::{scale, Plot, PointGeom};
    use TableCellKind::*;

    let build_mixed = || {
        let comp = || beside(Patch::new("summary"), Patch::new("points"));
        let accent = ThemeColor::Accent.resolve(&hephaestus::plot::theme::Palette::default());
        let table = Table::new(&comp(), "summary").cells([
            cell(Title, 0, 0, "Summary").span(1, 2),
            cell(Spanner, 1, 0, "all").span(1, 2),
            cell(ColumnLabel, 2, 0, "Id"),
            cell(ColumnLabel, 2, 1, "Value"),
            cell(RowGroup, 3, 0, "grp").span(1, 2),
            cell(Body { row: 0 }, 4, 0, "a"),
            // Scaled and fixed aesthetics must travel too.
            cell(Body { row: 0 }, 4, 1, "1.0").scaled(TableCellAesthetic::Fill, 1.0_f64, "heat"),
            cell(Body { row: 1 }, 5, 0, "b"),
            cell(Body { row: 1 }, 5, 1, "2.5")
                .fixed(hephaestus::plot::TableCellAesthetic::Fill, accent)
                .scaled(TableCellAesthetic::Color, 2.0_f64, "heat"),
            cell(Summary { row: 0 }, 6, 0, "All"),
            cell(Summary { row: 0 }, 6, 1, "3.5"),
            cell(GrandSummary { row: 0 }, 7, 0, "Grand"),
            cell(GrandSummary { row: 0 }, 7, 1, "3.5"),
            cell(Footnote, 8, 0, "Note.").span(1, 2),
        ]);
        let mut plot = Plot::new(&comp(), "points").bind("x", "t").bind("y", "v");
        plot.add_geom(
            PointGeom::builder()
                .set("x", vec![0.0, 1.0, 2.0])
                .set("y", vec![1.0, 2.0, 0.5])
                .set("fill", hephaestus::color::rgb8(200, 30, 30))
                .set("size", 4.0_f64)
                .build(),
        );
        PlotComposition::new(&comp())
            .add_scale("t", scale::continuous(0.0..=2.0))
            .add_scale("v", scale::continuous(0.0..=3.0))
            .add_scale(
                "heat",
                scale::continuous(0.0..=2.0).range_colors([
                    hephaestus::color::rgb8(255, 255, 255),
                    hephaestus::color::rgb8(200, 30, 30),
                ]),
            )
            .with_table(table)
            .with_plot(plot)
    };

    let source = build_mixed();
    let bytes = write_composition(&source, &WriteOptions::new()).expect("a writable composition");
    for (w, h) in [(400u32, 300u32), (900, 500)] {
        let mut original = build_mixed();
        let mut reloaded =
            read_composition(&bytes, &ReadContext::new()).expect("a readable document");
        let want = draw_calls(&mut original, w, h);
        let got = draw_calls(&mut reloaded, w, h);
        assert_eq!(
            want.len(),
            got.len(),
            "at {w}x{h} the reloaded composition emitted the wrong number of draw calls"
        );
        for (i, (a, b)) in want.iter().zip(&got).enumerate() {
            assert!(
                a == b,
                "at {w}x{h} draw call {i} differs:\n  original: {a:?}\n  reloaded: {b:?}"
            );
        }
    }
}

#[test]
fn a_spanner_breaks_the_column_rules_beneath_it() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.body.vertical = Element::Set(LineElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);

    // Walk the ops tracking the part scope: collect the spanner
    // label's vertical position and every stroked rule's bounds.
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut spanner_y = f64::INFINITY;
    let mut rule_bounds = Vec::new();
    for op in &ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run) => {
                if parts.iter().any(|n| n.as_deref() == Some("table_spanner")) {
                    for g in &run.glyphs {
                        spanner_y = spanner_y.min(f64::from(g.y));
                    }
                }
            }
            Op::Stroke { path, .. } if parts.iter().any(|n| n.as_deref() == Some("table_rule")) => {
                rule_bounds.push(hephaestus::path::bounding_box(path));
            }
            _ => {}
        }
    }
    assert!(spanner_y.is_finite(), "a spanner label was drawn");

    // One vertical line per interior body-column boundary, plus
    // the stub frame's right border the default theme draws — the
    // stub|body edge is the stub's frame, not an interior rule — none
    // crossing the spanner row. The two column rules arrive in two
    // pieces: the wider body bottom border wins the intersection and
    // clips them where they cross it.
    let vertical: Vec<_> = rule_bounds.iter().filter(|b| b.width() == 0.0).collect();
    let xs: std::collections::HashSet<u64> = vertical.iter().map(|b| b.x0.to_bits()).collect();
    assert_eq!(
        xs.len(),
        3,
        "two column rules plus the stub's right border: {vertical:?}"
    );
    for b in &vertical {
        assert!(
            b.y0 > spanner_y,
            "a column rule crosses the spanner row: {b:?} vs spanner at y {spanner_y}"
        );
    }
}

#[test]
fn a_spanner_gap_trims_adjacent_spanners_borders_and_backgrounds() {
    use hephaestus::color::rgb8;
    use hephaestus::plot::theme::Length;

    let fill_color = rgb8(12, 34, 56);
    let border_color = rgb8(200, 100, 50);

    // Two spanners side by side over a four-column grid.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table = Table::new(&comp(), "t").cells({
        use TableCellKind::*;
        let mut cells = vec![
            cell(Spanner, 0, 0, "North").span(1, 2),
            cell(Spanner, 0, 2, "South").span(1, 2),
            cell(ColumnLabel, 1, 0, "a"),
            cell(ColumnLabel, 1, 1, "b"),
            cell(ColumnLabel, 1, 2, "c"),
            cell(ColumnLabel, 1, 3, "d"),
        ];
        for c in 0..4u16 {
            cells.push(cell(Body { row: 0 }, 2, c, "1.0"));
        }
        cells
    });
    let mut view = PlotComposition::new(&comp()).with_table(table);
    view.update_theme(|theme| {
        theme.table.heading.spanner.background = Element::Set(RectElement {
            fill: Some(ThemeColor::Fixed(fill_color)),
            color: Some(ThemeColor::Fixed(border_color)),
            linewidth_pt: Some(Length::Abs(0.0)),
            border_widths_pt: Some([None, None, Some(Length::Abs(1.5)), None]),
            ..RectElement::default()
        });
    });

    // The spanners' fills and bottom-border strokes, left to right.
    let geometry = |ops: &[Op]| {
        let mut fills: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill {
                    brush: hephaestus::brush::Brush::Solid(c),
                    path,
                    ..
                } if *c == fill_color => Some(hephaestus::path::bounding_box(path)),
                _ => None,
            })
            .collect();
        fills.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut borders: Vec<_> = ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke {
                    brush: hephaestus::brush::Brush::Solid(c),
                    path,
                    ..
                } if *c == border_color => Some(hephaestus::path::bounding_box(path)),
                _ => None,
            })
            .collect();
        borders.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        (fills, borders)
    };

    // Flush: the fills share an edge and the two bottom-border claims
    // merge into one continuous rule.
    view.update_theme(|theme| theme.table.spanner_gap = Length::Abs(0.0));
    let (fills, borders) = geometry(&draw_calls(&mut view, 600, 300));
    assert_eq!(fills.len(), 2, "one fill per spanner");
    assert_eq!(borders.len(), 1, "flush spanner borders merge: {borders:?}");
    assert!((fills[0].x1 - fills[1].x0).abs() < 1e-9, "fills touch");
    let flush = fills;

    // A 6pt gap is 8px at 96dpi, split 4px to each side.
    let gap_px = 6.0 * 96.0 / 72.0;
    view.update_theme(|theme| theme.table.spanner_gap = Length::Abs(6.0));
    let (fills, borders) = geometry(&draw_calls(&mut view, 600, 300));
    assert_eq!(fills.len(), 2);
    assert_eq!(borders.len(), 2, "the gap splits the rule: {borders:?}");
    assert!(
        (fills[1].x0 - fills[0].x1 - gap_px).abs() < 1e-6,
        "an 8px gap between the fills: {fills:?}"
    );
    assert!(
        (borders[1].x0 - borders[0].x1 - gap_px).abs() < 1e-6,
        "an 8px gap between the rules: {borders:?}"
    );
    // Each side insets by half the gap, outer edges included.
    for (gapped, flush) in fills.iter().zip(&flush) {
        assert!(
            (gapped.x0 - flush.x0 - gap_px / 2.0).abs() < 1e-6,
            "left edge insets by half the gap: {gapped:?} vs {flush:?}"
        );
        assert!(
            (gapped.x1 - flush.x1 + gap_px / 2.0).abs() < 1e-6,
            "right edge insets by half the gap: {gapped:?} vs {flush:?}"
        );
    }
    // A border traces its fill's trimmed extent exactly.
    for (border, fill) in borders.iter().zip(&fills) {
        assert!((border.x0 - fill.x0).abs() < 1e-6);
        assert!((border.x1 - fill.x1).abs() < 1e-6);
    }
}

/// Stroke segments recorded under a `table_rule` or cell-part scope,
/// as (bounding box, width, color, part name).
fn stroke_segments(
    ops: &[Op],
) -> Vec<(
    hephaestus::geometry::Rect,
    f64,
    hephaestus::color::Color,
    String,
)> {
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::Stroke {
                path,
                stroke,
                brush: hephaestus::brush::Brush::Solid(c),
                ..
            } => out.push((
                hephaestus::path::bounding_box(path),
                stroke.width,
                *c,
                parts.last().cloned().flatten().unwrap_or_default(),
            )),
            _ => {}
        }
    }
    out
}

/// Solid fills recorded, as (bounding box, color).
fn solid_fill_rects(ops: &[Op]) -> Vec<(hephaestus::geometry::Rect, hephaestus::color::Color)> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Fill {
                path,
                brush: hephaestus::brush::Brush::Solid(c),
                ..
            } => Some((hephaestus::path::bounding_box(path), *c)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_cell_border_claims_its_four_edges() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(Body { row: 0 }, 1, 0, "a")
            .fixed(hephaestus::plot::TableCellAesthetic::BorderColor, red)
            .fixed(hephaestus::plot::TableCellAesthetic::BorderWidth, 3.0),
        cell(Body { row: 1 }, 2, 0, "b"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 300);

    // Four red segments, one per edge of the bordered cell, drawn at
    // the scaled width (3pt at 96dpi = 4px) under the cell's part.
    let red_segments: Vec<_> = stroke_segments(&ops)
        .into_iter()
        .filter(|(_, _, c, _)| *c == red)
        .collect();
    assert_eq!(red_segments.len(), 4, "one segment per cell edge");
    for (_, w, _, part) in &red_segments {
        assert_eq!(*w, 4.0);
        assert_eq!(part, "table_cell");
    }
}

#[test]
fn a_per_side_theme_border_draws_only_that_side() {
    let mut view = build();
    view.update_theme(|theme| {
        // Blank the stub frame so the default right border doesn't
        // count among the verticals this test reasons about.
        theme.table.rules.stub.frame = Element::Blank;
        theme.table.body.all = TableCellTheme {
            background: Element::Set(RectElement {
                color: Some(ThemeColor::Ink),
                border_widths_pt: Some([
                    Some(hephaestus::plot::theme::Length::Abs(2.0)),
                    None,
                    None,
                    None,
                ]),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
    });
    let ops = draw_calls(&mut view, 700, 400);

    // Every rule stroke is horizontal: one merged segment per body
    // row top, including the first, whose 2pt claim outbids the
    // default heading separator on that edge.
    let segments = stroke_segments(&ops);
    let rule_segments: Vec<_> = segments
        .iter()
        .filter(|(_, _, _, part)| part == "table_rule")
        .collect();
    assert!(
        rule_segments.iter().all(|(bb, _, _, _)| bb.height() == 0.0),
        "no vertical rule strokes: {rule_segments:?}"
    );
    let top_borders: Vec<_> = segments
        .iter()
        .filter(|(_, w, _, part)| part == "table_cell" && *w > 2.0)
        .collect();
    assert_eq!(top_borders.len(), 4, "one merged top border per body row");
}

#[test]
fn a_narrower_cell_border_loses_the_edge_to_a_rule() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    // The first body row's top edge is the header rule's edge; a
    // 0.5pt cell border loses to the default 1pt header rule.
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "h"),
        cell(ColumnLabel, 0, 1, "i"),
        cell(Body { row: 0 }, 1, 0, "a")
            .fixed(hephaestus::plot::TableCellAesthetic::BorderColor, red)
            .fixed(hephaestus::plot::TableCellAesthetic::BorderWidth, 0.5),
        cell(Body { row: 0 }, 1, 1, "b"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);

    let segments = stroke_segments(&ops);
    // The cell keeps its left and right edges — neither carries a
    // default rule (the table's side rules are off by default, and
    // the interior column boundary has none). It loses the top to the
    // 1pt heading separator and the bottom to the 1pt body bottom —
    // the wider claim wins each contested edge.
    let red_segments: Vec<_> = segments.iter().filter(|(_, _, c, _)| *c == red).collect();
    assert_eq!(red_segments.len(), 2, "only the vertical edges won");
    assert!(red_segments.iter().all(|(bb, _, _, _)| bb.width() == 0.0));
    assert!(
        segments
            .iter()
            .any(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0),
        "the header rule still spans the contested edge"
    );
}

#[test]
fn the_frame_bounds_the_gridded_block() {
    let mut view = build();
    view.update_theme(|theme| {
        // Box the gridded regions to see the frame. `Some([None; 4])`
        // re-anchors every side to the scalar width — the default
        // `all.frame` carries per-side widths the boxes would
        // otherwise inherit. The `all` frame is zeroed (not blanked:
        // `Blank` would short-circuit the region frames cascading
        // through it) so the frame top is the gridded block's, not
        // the table box's.
        theme.table.rules.all.frame = Element::Set(RectElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(0.0)),
            border_widths_pt: Some([None; 4]),
            ..RectElement::default()
        });
        let side = || RectElement {
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            border_widths_pt: Some([None; 4]),
            ..RectElement::default()
        };
        theme.table.rules.labels.frame = Element::Set(side());
        theme.table.rules.stub.frame = Element::Set(side());
        theme.table.rules.body.frame = Element::Set(side());
    });
    let ops = draw_calls(&mut view, 700, 400);

    // Glyph y extents per part, and the rule segments.
    let glyph_y = |ops: &[Op], want: &str| {
        let mut parts: Vec<Option<String>> = Vec::new();
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for op in ops {
            match op {
                Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
                Op::PopPickScope => {
                    parts.pop();
                }
                Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some(want)) => {
                    for g in &run.glyphs {
                        lo = lo.min(f64::from(g.y));
                        hi = hi.max(f64::from(g.y));
                    }
                }
                _ => {}
            }
        }
        (lo, hi)
    };
    let subtitle = glyph_y(&ops, "table_subtitle");
    let spanner = glyph_y(&ops, "table_spanner");
    let body = glyph_y(&ops, "table_cell");
    let caption = glyph_y(&ops, "table_caption");

    let segments = stroke_segments(&ops);
    let rules: Vec<_> = segments
        .iter()
        .filter(|(_, _, _, part)| part == "table_rule")
        .collect();
    let horizontal: Vec<_> = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.height() == 0.0)
        .collect();
    let vertical: Vec<_> = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.width() == 0.0)
        .collect();
    let top_y = horizontal
        .iter()
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    let bottom_y = horizontal
        .iter()
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::NEG_INFINITY, f64::max);

    // The frame's top edge is the subtitle → heading edge; its bottom
    // edge bounds the last body row, leaving the caption outside.
    assert!(subtitle.1 < top_y, "subtitle above the frame");
    assert!(top_y < spanner.0, "spanner row inside the frame");
    assert!(body.1 < bottom_y, "body inside the frame");
    assert!(bottom_y < caption.0, "caption below the frame");

    // The box's sides are claimed per region — labels beside the
    // heading rows, stub and body beside theirs — and each side runs
    // the frame's full height.
    let (left_x, right_x) = (
        horizontal
            .iter()
            .map(|(bb, _, _, _)| bb.x0)
            .fold(f64::INFINITY, f64::min),
        horizontal
            .iter()
            .map(|(bb, _, _, _)| bb.x1)
            .fold(f64::NEG_INFINITY, f64::max),
    );
    for side_x in [left_x, right_x] {
        let mut segs: Vec<_> = vertical
            .iter()
            .filter(|(bb, _, _, _)| (bb.x0 - side_x).abs() < 0.5)
            .collect();
        assert!(!segs.is_empty(), "a frame side at x {side_x}");
        segs.sort_by(|a, b| f64::total_cmp(&a.0.y0, &b.0.y0));
        assert!(
            (segs[0].0.y0 - top_y).abs() < 0.5,
            "frame side starts at the top: {segs:?} vs top {top_y}"
        );
        assert!(
            (segs[segs.len() - 1].0.y1 - bottom_y).abs() < 0.5,
            "frame side ends at the bottom: {segs:?} vs bottom {bottom_y}"
        );
        for w in segs.windows(2) {
            assert!(
                (w[1].0.y0 - w[0].0.y1).abs() < 0.5,
                "frame side is contiguous: {segs:?}"
            );
        }
    }
}

#[test]
fn a_subtitle_border_claims_the_frame_top() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut cells = fixture();
    cells[1] = cell(TableCellKind::Subtitle, 1, 0, "Four sessions")
        .span(1, 4)
        .fixed(hephaestus::plot::TableCellAesthetic::BorderColor, red)
        .fixed(hephaestus::plot::TableCellAesthetic::BorderWidthBottom, 3.0);
    let table = Table::new(&comp(), "summary").cells(cells).stub_column(0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 700, 400);

    // The subtitle's 3pt bottom border outbids the 1pt outer rule on
    // the whole frame top, so the frame's top edge is the red claim.
    let segments = stroke_segments(&ops);
    let red_top: Vec<_> = segments
        .iter()
        .filter(|(bb, w, c, part)| {
            *c == red && bb.height() == 0.0 && *w == 4.0 && part == "table_subtitle"
        })
        .collect();
    assert_eq!(red_top.len(), 1, "one red segment across the frame top");
    let rule_tops: Vec<_> = segments
        .iter()
        .filter(|(bb, _, _, part)| {
            part == "table_rule" && bb.height() == 0.0 && (bb.y0 - red_top[0].0.y0).abs() < 0.5
        })
        .collect();
    assert!(rule_tops.is_empty(), "the outer rule lost the frame top");
}

#[test]
fn a_wide_title_grows_the_columns_it_spans() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let make = |title: &str| {
        let mut view =
            PlotComposition::new(&comp()).with_table(Table::new(&comp(), "summary").cells([
                cell(Title, 0, 0, title).span(1, 2),
                cell(ColumnLabel, 1, 0, "h"),
                cell(ColumnLabel, 1, 1, "i"),
                cell(Body { row: 0 }, 2, 0, "x"),
                cell(Body { row: 0 }, 2, 1, "y"),
            ]));
        gt_table(&mut view);
        view
    };
    let narrow = make("T").natural_size(96.0);
    let wide = make("A very long table title that must not be clipped").natural_size(96.0);
    assert!(
        wide.width > narrow.width + 100.0,
        "the title grows the natural width: {narrow:?} vs {wide:?}"
    );

    // Rendering at the natural size frames the whole title: the
    // frame's right edge lands past the title's rightmost glyph.
    let mut view = make("A very long table title that must not be clipped");
    let size = view.natural_size(96.0);
    let mut scene = RecordingScene::new();
    view.render(&mut scene, size, 96.0);
    let ops = scene.ops;
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut title_right = f64::NEG_INFINITY;
    for op in &ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some("table_title")) => {
                for g in &run.glyphs {
                    title_right = title_right.max(f64::from(g.x));
                }
            }
            _ => {}
        }
    }
    let frame_right = stroke_segments(&ops)
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.x1)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        frame_right > title_right,
        "the frame encloses the title: glyphs to {title_right}, frame to {frame_right}"
    );
}

#[test]
fn a_per_side_cell_border_draws_only_that_side_on_that_cell() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let table = Table::new(&comp(), "summary").cells([
        cell(Body { row: 0 }, 0, 0, "a")
            .fixed(hephaestus::plot::TableCellAesthetic::BorderColor, red)
            .fixed(hephaestus::plot::TableCellAesthetic::BorderWidthTop, 2.0),
        cell(Body { row: 1 }, 1, 0, "b"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 500, 300);

    let red_segments: Vec<_> = stroke_segments(&ops)
        .into_iter()
        .filter(|(_, _, c, _)| *c == red)
        .collect();
    assert_eq!(red_segments.len(), 1, "only the top edge claims");
    let (bb, _, _, _) = &red_segments[0];
    assert_eq!(bb.height(), 0.0, "the claimed edge is horizontal");
}

#[test]
fn a_body_frame_side_extends_under_the_stub() {
    // The stub's rules cascade through the body's: a bottom border
    // set on `body.frame` alone claims the bottom edge under the stub
    // column too — no stub setting needed. The two region claims come
    // out identical, so the tie rank (stub over body) decides, and the
    // two segments abut with the same style.
    let green = hephaestus::color::Color::from_rgb8(0, 128, 0);
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.body.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Fixed(green)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.5)),
            // The bottom side only.
            border_widths_pt: Some([
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
                None,
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
            ]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let segments = stroke_segments(&ops);
    let mut green_bottoms: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == green && bb.height() == 0.0 && part == "table_rule")
        .map(|(bb, w, _, _)| (bb.x0, bb.x1, bb.y0, *w))
        .collect();
    assert_eq!(green_bottoms.len(), 2, "stub and body segments abut");
    green_bottoms.sort_by(|a, b| f64::total_cmp(&a.0, &b.0));
    let [stub_seg, body_seg] = [green_bottoms[0], green_bottoms[1]];
    assert!(
        (body_seg.0 - stub_seg.1).abs() < 0.5,
        "the segments abut: {green_bottoms:?}"
    );
    assert!(
        (stub_seg.2 - body_seg.2).abs() < 1e-6,
        "same y: {green_bottoms:?}"
    );
    let px = 2.5 * 96.0 / 72.0;
    assert!(
        (stub_seg.3 - px).abs() < 1e-6 && (body_seg.3 - px).abs() < 1e-6,
        "both drawn at the body's 2.5pt: {green_bottoms:?}"
    );
}

#[test]
fn a_per_side_color_differs_from_the_inherited_frame_color() {
    // The stub inherits the body's red bottom frame through the
    // cascade; a per-side `border_colors` on the stub frame turns its
    // right border blue without recoloring the inherited bottom —
    // per-side fields fall back to their scalar, not to a sibling
    // side.
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let blue = hephaestus::color::Color::from_rgb8(0, 0, 255);
    let zero = hephaestus::plot::theme::Length::Abs(0.0);
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.body.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            border_widths_pt: Some([Some(zero), Some(zero), None, Some(zero)]),
            ..RectElement::default()
        });
        theme.table.rules.stub.frame = Element::Set(RectElement {
            // The scalar width re-anchors the `None` sides to 2pt —
            // the right border — while the bottom, left `None` on
            // every field, inherits the body's red 2pt rule.
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            border_widths_pt: Some([Some(zero), None, None, Some(zero)]),
            border_colors: Some([None, Some(ThemeColor::Fixed(blue)), None, None]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let segments = stroke_segments(&ops);
    // The bottom edge is red across its full width, stub segment
    // included — the stub's per-side color touched the right side
    // only.
    let mut red_bottoms: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == red && bb.height() == 0.0 && part == "table_rule")
        .collect();
    red_bottoms.sort_by(|a, b| f64::total_cmp(&a.0.y0, &b.0.y0));
    let bottom_y = red_bottoms
        .iter()
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::NEG_INFINITY, f64::max);
    let at_bottom: Vec<_> = red_bottoms
        .iter()
        .filter(|(bb, _, _, _)| (bb.y0 - bottom_y).abs() < 0.5)
        .collect();
    assert_eq!(at_bottom.len(), 2, "stub and body segments both red");
    // And the stub's right border is a blue vertical.
    let blue_verticals: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == blue && bb.width() == 0.0 && part == "table_rule")
        .collect();
    assert_eq!(blue_verticals.len(), 1, "one blue stub right border");
    assert!(
        (blue_verticals[0].0.y1 - bottom_y).abs() < 0.5,
        "the blue border meets the red bottom edge"
    );
}

#[test]
fn the_stub_carries_the_separator_as_its_right_border() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.stub.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            // The right side only.
            border_widths_pt: Some([
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
                None,
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
                Some(hephaestus::plot::theme::Length::Abs(0.0)),
            ]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let segments = stroke_segments(&ops);
    let red_verticals: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == red && bb.width() == 0.0 && part == "table_rule")
        .collect();
    assert_eq!(red_verticals.len(), 1, "one red stub right border");
    // It runs the body rows: from the heading separator to the last
    // body row's bottom edge. The separator is the labels frame
    // bottom — the lowest of the default light 2px rules; the body
    // interior rules are thinner, and the table's own edges are the
    // darker frame color, excluded by the light filter. The body
    // frame is sideless, so nothing rules the last row's bottom edge:
    // the separator's end sits between the last body row's glyphs and
    // the caption's.
    let light = hephaestus::color::rgb8(0xd3, 0xd3, 0xd3);
    let separator_y = segments
        .iter()
        .filter(|(bb, w, c, part)| {
            bb.height() == 0.0
                && part == "table_rule"
                && *c == light
                && (*w - 1.5 * 96.0 / 72.0).abs() < 1e-6
        })
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::NEG_INFINITY, f64::max);
    let last_body_y = glyph_ys(&ops, "table_cell")
        .last()
        .copied()
        .expect("body glyphs");
    let caption_y = glyph_ys(&ops, "table_caption")
        .first()
        .copied()
        .expect("caption glyphs");
    let (bb, w, _, _) = red_verticals[0];
    assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
    assert!((bb.y0 - separator_y).abs() < 0.5, "starts at the separator");
    assert!(
        bb.y1 > last_body_y && bb.y1 < caption_y,
        "ends at the last body row's bottom edge: {bb:?} vs glyphs at {last_body_y}/{caption_y}"
    );
}

#[test]
fn labels_vertical_rules_draw_inside_the_label_block() {
    let mut view = build();
    view.update_theme(|theme| {
        // Blank the default frames so the labels frame bottom is the
        // only horizontal frame rule, and the stub's right border
        // doesn't count among the verticals.
        theme.table.rules.all.frame = Element::Blank;
        theme.table.rules.header.frame = Element::Blank;
        theme.table.rules.stub.frame = Element::Blank;
        theme.table.rules.labels.vertical = Element::Set(LineElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let segments = stroke_segments(&ops);
    let rules: Vec<_> = segments
        .iter()
        .filter(|(_, _, _, part)| part == "table_rule")
        .collect();
    // The heading separator is the topmost horizontal rule: the
    // labels frame bottom, with the other frames blanked.
    let mut ys: Vec<f64> = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .collect();
    ys.sort_by(f64::total_cmp);
    let separator_y = ys[0];
    let vertical: Vec<_> = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.width() == 0.0)
        .collect();
    // Three interior column boundaries, none reaching past the
    // heading separator into the body.
    assert_eq!(vertical.len(), 3, "column rules inside the label block");
    for (bb, _, _, _) in &vertical {
        assert!(
            bb.y1 <= separator_y + 0.5,
            "a label column rule reaches the body: {bb:?}"
        );
    }
}

#[test]
fn header_horizontal_separates_title_and_subtitle() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.header.horizontal = Element::Set(LineElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let glyph_y = |want: &str| {
        let mut parts: Vec<Option<String>> = Vec::new();
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for op in &ops {
            match op {
                Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
                Op::PopPickScope => {
                    parts.pop();
                }
                Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some(want)) => {
                    for g in &run.glyphs {
                        lo = lo.min(f64::from(g.y));
                        hi = hi.max(f64::from(g.y));
                    }
                }
                _ => {}
            }
        }
        (lo, hi)
    };
    let title = glyph_y("table_title");
    let subtitle = glyph_y("table_subtitle");
    let segments = stroke_segments(&ops);
    let rules_between: Vec<_> = segments
        .iter()
        .filter(|(bb, _, _, part)| {
            part == "table_rule" && bb.height() == 0.0 && bb.y0 > title.1 && bb.y0 < subtitle.0
        })
        .collect();
    assert_eq!(
        rules_between.len(),
        1,
        "one rule between title and subtitle"
    );
}

#[test]
fn a_labels_row_interleaved_in_the_body_boxes_itself() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "A"),
        cell(ColumnLabel, 0, 1, "B"),
        cell(Body { row: 0 }, 1, 0, "1"),
        cell(Body { row: 0 }, 1, 1, "2"),
        // A second heading block in the middle of the body.
        cell(ColumnLabel, 2, 0, "C"),
        cell(ColumnLabel, 2, 1, "D"),
        cell(Body { row: 1 }, 3, 0, "3"),
        cell(Body { row: 1 }, 3, 1, "4"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // The default labels frame boxes each block: top and bottom for
    // the top labels row, top and bottom for the interleaved one.
    let segments = stroke_segments(&ops);
    let horizontal: Vec<f64> = {
        let mut ys: Vec<f64> = segments
            .iter()
            .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
            .map(|(bb, _, _, _)| bb.y0)
            .collect();
        ys.sort_by(f64::total_cmp);
        ys
    };
    assert_eq!(horizontal.len(), 4, "two labels boxes: {horizontal:?}");
}

#[test]
fn the_footer_frames_the_caption_block() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.footer.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(3.0)),
            // Re-anchor every side to the 3pt scalar — unset widths
            // would inherit the `all` frame's top-only sides.
            border_widths_pt: Some([None; 4]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let segments = stroke_segments(&ops);
    // The 3pt footer top outbids the 1pt body bottom at the
    // body → caption edge; the footer bottom draws under the caption.
    let red_horizontals: Vec<f64> = {
        let mut ys: Vec<f64> = segments
            .iter()
            .filter(|(bb, _, c, part)| *c == red && bb.height() == 0.0 && part == "table_rule")
            .map(|(bb, _, _, _)| bb.y0)
            .collect();
        ys.sort_by(f64::total_cmp);
        ys
    };
    assert_eq!(red_horizontals.len(), 2, "footer top and bottom");
    // No default-ink rule survives at the caption's top edge.
    let ink_at_top: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| {
            *c != red
                && bb.height() == 0.0
                && part == "table_rule"
                && (bb.y0 - red_horizontals[0]).abs() < 0.5
        })
        .collect();
    assert!(ink_at_top.is_empty(), "the body bottom lost the edge");
}

#[test]
fn footnotes_sit_inside_the_body_box() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary").cells([
        cell(ColumnLabel, 0, 0, "A"),
        cell(Body { row: 0 }, 1, 0, "1"),
        cell(Footnote, 2, 0, "* simulated"),
    ]);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut footnote_y = f64::NEG_INFINITY;
    for op in &ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some("table_footnote")) => {
                for g in &run.glyphs {
                    footnote_y = footnote_y.max(f64::from(g.y));
                }
            }
            _ => {}
        }
    }
    let bottom_y = stroke_segments(&ops)
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        footnote_y < bottom_y,
        "the body box encloses the footnote: glyph to {footnote_y}, box to {bottom_y}"
    );
}

#[test]
fn all_frame_boxes_the_whole_table() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.all.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let glyph_y = |want: &str| {
        let mut parts: Vec<Option<String>> = Vec::new();
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for op in &ops {
            match op {
                Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
                Op::PopPickScope => {
                    parts.pop();
                }
                Op::DrawGlyphs(run) if parts.iter().any(|n| n.as_deref() == Some(want)) => {
                    for g in &run.glyphs {
                        lo = lo.min(f64::from(g.y));
                        hi = hi.max(f64::from(g.y));
                    }
                }
                _ => {}
            }
        }
        (lo, hi)
    };
    let title = glyph_y("table_title");
    let caption = glyph_y("table_caption");
    let segments = stroke_segments(&ops);
    let rules: Vec<_> = segments
        .iter()
        .filter(|(_, _, _, part)| part == "table_rule")
        .collect();
    let top_y = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    let bottom_y = rules
        .iter()
        .filter(|(bb, _, _, _)| bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(top_y < title.0, "the box top sits above the title");
    assert!(
        caption.1 < bottom_y,
        "the box bottom sits below the caption"
    );
    // Each side runs title-to-caption. The region frames inherit
    // `all.frame`'s 1pt through the cascade and win their bands, so a
    // side comes out as contiguous per-region segments.
    let side_xs = [
        rules
            .iter()
            .filter(|(bb, _, _, _)| bb.height() == 0.0)
            .map(|(bb, _, _, _)| bb.x0)
            .fold(f64::INFINITY, f64::min),
        rules
            .iter()
            .filter(|(bb, _, _, _)| bb.height() == 0.0)
            .map(|(bb, _, _, _)| bb.x1)
            .fold(f64::NEG_INFINITY, f64::max),
    ];
    for side_x in side_xs {
        let mut segs: Vec<_> = rules
            .iter()
            .filter(|(bb, _, _, _)| bb.width() == 0.0 && (bb.x0 - side_x).abs() < 0.5)
            .collect();
        assert!(!segs.is_empty(), "a box side at x {side_x}");
        segs.sort_by(|a, b| f64::total_cmp(&a.0.y0, &b.0.y0));
        assert!((segs[0].0.y0 - top_y).abs() < 0.5, "side starts at the top");
        assert!(
            (segs[segs.len() - 1].0.y1 - bottom_y).abs() < 0.5,
            "side ends at the bottom"
        );
        for w in segs.windows(2) {
            assert!(
                (w[1].0.y0 - w[0].0.y1).abs() < 0.5,
                "the side is contiguous: {segs:?}"
            );
        }
    }
}

#[test]
fn a_region_frame_dashes_via_linetype() {
    let mut view = build();
    view.update_theme(|theme| {
        theme.table.rules.body.frame = Element::Set(RectElement {
            color: Some(ThemeColor::Ink),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            linetype: Some(hephaestus::linetype::dashed()),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 700, 400);
    let dashed = ops
        .iter()
        .filter(|op| matches!(op, Op::Stroke { stroke, .. } if !stroke.dash_pattern.is_empty()))
        .count();
    assert!(dashed > 0, "the body frame draws dashed");
}

/// A stub column, one body row, a full-width row group label, two
/// more body rows. The label row shares its group's tag, so the one
/// boundary is the label row's top edge.
fn row_group_table(comp: &hephaestus::composition::Composition) -> Table {
    use TableCellKind::*;
    Table::new(comp, "summary")
        .cells([
            cell(ColumnLabel, 0, 0, "g"),
            cell(ColumnLabel, 0, 1, "v"),
            cell(Stub { row: 0 }, 1, 0, "a"),
            cell(Body { row: 0 }, 1, 1, "1"),
            cell(RowGroup, 2, 0, "Group").span(1, 2),
            cell(Stub { row: 1 }, 3, 0, "b"),
            cell(Body { row: 1 }, 3, 1, "2"),
            cell(Stub { row: 2 }, 4, 0, "c"),
            cell(Body { row: 2 }, 4, 1, "3"),
        ])
        .stub_column(0)
        .row_group(1, 0)
        .row_group(2, 1)
        .row_group(3, 1)
        .row_group(4, 1)
}

#[test]
fn the_row_group_separator_spills_across_the_stub_column() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view = PlotComposition::new(&comp()).with_table(row_group_table(&comp()));
    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Set(LineElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let segments = stroke_segments(&ops);
    // The full table width, from the labels frame's top rule.
    let full_width = segments
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    let (fx0, fx1) = segments
        .iter()
        .find(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0 && bb.y0 == full_width)
        .map(|(bb, _, _, _)| (bb.x0, bb.x1))
        .expect("a labels top rule");
    let red: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, _)| *c == red && bb.height() == 0.0)
        .collect();
    // Three boundaries: the first group's top (at the heading
    // separator), and one above and below the untagged label row.
    assert_eq!(
        red.len(),
        1,
        "the one group transition, at the label row's top: {red:?}"
    );
    for (bb, w, _, _) in &red {
        assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
        assert!(
            (bb.x0 - fx0).abs() < 0.5 && (bb.x1 - fx1).abs() < 0.5,
            "the separator spans the stub column: {bb:?} vs {fx0}..{fx1}"
        );
    }
}

#[test]
fn a_stub_placed_row_group_labels_border_spans_the_gridded_width() {
    use TableCellKind::*;
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    // The label sits in the stub column alone — no span, no body
    // cells beside it: its border must still style the band's whole
    // edge, the reach the row-group rule has.
    let table = Table::new(&comp(), "summary")
        .cells([
            cell(ColumnLabel, 0, 0, "g"),
            cell(ColumnLabel, 0, 1, "v"),
            cell(Stub { row: 0 }, 1, 0, "a"),
            cell(Body { row: 0 }, 1, 1, "1"),
            cell(RowGroup, 2, 0, "Group"),
            cell(Stub { row: 1 }, 3, 0, "b"),
            cell(Body { row: 1 }, 3, 1, "2"),
        ])
        .stub_column(0)
        .row_group(1, 0)
        .row_group(2, 1)
        .row_group(3, 1);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Blank;
        theme.table.row_group.background = Element::Set(RectElement {
            border_widths_pt: Some([
                None,
                None,
                Some(hephaestus::plot::theme::Length::Abs(2.0)),
                None,
            ]),
            border_colors: Some([None, None, Some(ThemeColor::Fixed(red)), None]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let segments = stroke_segments(&ops);
    // The full gridded width, from the labels frame's top rule.
    let top_y = segments
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    let (fx0, fx1) = segments
        .iter()
        .find(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0 && bb.y0 == top_y)
        .map(|(bb, _, _, _)| (bb.x0, bb.x1))
        .expect("a labels top rule");
    let red: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == red && bb.height() == 0.0 && part == "table_row_group")
        .collect();
    assert_eq!(red.len(), 1, "the one labelled boundary: {red:?}");
    let (bb, w, _, _) = red[0];
    assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
    assert!(
        (bb.x0 - fx0).abs() < 0.5 && (bb.x1 - fx1).abs() < 0.5,
        "the stub-placed label's border spans the body too: {bb:?} vs {fx0}..{fx1}"
    );
}

#[test]
fn row_group_edges_preempt_the_body_interior_rule() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view = PlotComposition::new(&comp()).with_table(row_group_table(&comp()));
    view.update_theme(|theme| {
        theme.table.rules.body.horizontal = Element::Set(LineElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(1.0)),
            ..LineElement::default()
        });
        theme.table.rules.row_group.horizontal = Element::Set(LineElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let segments = stroke_segments(&ops);
    // The group transition carries the 2pt red one; the ordinary
    // body boundary (rows 3|4) keeps the 1pt ink interior rule.
    let red_edges: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, part)| *c == red && bb.height() == 0.0 && part == "table_rule")
        .collect();
    assert_eq!(red_edges.len(), 1, "the group transition is red");
    let ink_interior: Vec<_> = segments
        .iter()
        .filter(|(bb, w, c, part)| {
            *c != red
                && bb.height() == 0.0
                && part == "table_rule"
                && (*w - 96.0 / 72.0).abs() < 1e-6
        })
        .collect();
    assert!(
        ink_interior
            .iter()
            .any(|(bb, _, _, _)| bb.y0 > red_edges[0].0.y0
                && (bb.x0 - red_edges[0].0.x0).abs() > 1.0),
        "the 1pt interior rule continues between body rows: {ink_interior:?}"
    );
}

#[test]
fn row_group_cascades_over_all_horizontal() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view = PlotComposition::new(&comp()).with_table(row_group_table(&comp()));
    gt_table(&mut view);
    // Neutralize the default theme's own boundary rules: the
    // row-group slot and the body interior — its cascade parent —
    // back to fallback-only Inherits. The body frame's bottom stands
    // in for the stub frame's inherited bottom on the stub segment,
    // so the boundary starts with a narrow rule only.
    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Inherit;
        theme.table.rules.body.horizontal = Element::Inherit;
        theme.table.rules.body.frame = Element::Set(RectElement {
            border_widths_pt: Some([
                None,
                None,
                Some(hephaestus::plot::theme::Length::Abs(1.5)),
                None,
            ]),
            ..RectElement::default()
        });
    });

    // The boundary above the group label row: the closest rule y
    // above the label's glyphs.
    let boundary_y = |ops: &[Op]| {
        let mut parts: Vec<Option<String>> = Vec::new();
        let mut label_top = f64::INFINITY;
        for op in ops {
            match op {
                Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
                Op::PopPickScope => {
                    parts.pop();
                }
                Op::DrawGlyphs(run)
                    if parts
                        .iter()
                        .any(|n| n.as_deref() == Some("table_row_group")) =>
                {
                    for g in &run.glyphs {
                        label_top = label_top.min(f64::from(g.y));
                    }
                }
                _ => {}
            }
        }
        stroke_segments(ops)
            .iter()
            .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
            .map(|(bb, _, _, _)| bb.y0)
            .filter(|&y| y < label_top)
            .fold(f64::NEG_INFINITY, f64::max)
    };
    // Full gridded width, from the labels frame's top rule.
    let full_extent = |ops: &[Op]| {
        let top = stroke_segments(ops)
            .iter()
            .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
            .map(|(bb, _, _, _)| bb.y0)
            .fold(f64::INFINITY, f64::min);
        stroke_segments(ops)
            .iter()
            .find(|(bb, _, _, _)| bb.y0 == top)
            .map(|(bb, _, _, _)| (bb.x0, bb.x1))
            .expect("a labels top rule")
    };
    let spans_at = |ops: &[Op], y: f64| {
        stroke_segments(ops)
            .into_iter()
            .filter(|(bb, _, _, part)| {
                part == "table_rule" && bb.height() == 0.0 && (bb.y0 - y).abs() < 0.5
            })
            .map(|(bb, _, _, _)| (bb.x0, bb.x1))
            .collect::<Vec<_>>()
    };

    // Baseline: the label row's top edge carries only the stub
    // frame's bottom — nothing spans the full width.
    let ops = draw_calls(&mut view, 500, 300);
    let y = boundary_y(&ops);
    let (fx0, fx1) = full_extent(&ops);
    assert!(
        spans_at(&ops, y)
            .iter()
            .all(|&(x0, x1)| x1 - x0 < fx1 - fx0),
        "no full-width rule at the boundary yet: {spans_at:?}",
        spans_at = spans_at(&ops, y)
    );

    view.update_theme(|theme| {
        // The shared interior fallback feeds the group separator —
        // wide enough to out-claim the stub frame's inherited bottom
        // on the stub segment.
        theme.table.rules.all.horizontal = Element::Set(LineElement {
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    assert!(
        spans_at(&ops, y)
            .iter()
            .any(|&(x0, x1)| (x0 - fx0).abs() < 0.5 && (x1 - fx1).abs() < 0.5),
        "the fallback spills the separator full width"
    );

    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Set(LineElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    // The slot beats the fallback on its boundary.
    let red_here = stroke_segments(&ops)
        .into_iter()
        .filter(|(bb, w, c, part)| {
            *c == red
                && part == "table_rule"
                && bb.height() == 0.0
                && (bb.y0 - y).abs() < 0.5
                && (*w - 2.0 * 96.0 / 72.0).abs() < 1e-6
        })
        .count();
    assert_eq!(red_here, 1, "the slot wins its boundary");
}

#[test]
fn a_stub_placed_group_label_still_draws_the_separator() {
    use TableCellKind::*;
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let table = Table::new(&comp(), "summary")
        .cells([
            cell(ColumnLabel, 0, 0, "g"),
            cell(ColumnLabel, 0, 1, "v"),
            cell(Stub { row: 0 }, 1, 0, "a"),
            cell(Body { row: 0 }, 1, 1, "1"),
            // The group label lives in the stub column, rowspanned
            // over its rows — still a RowGroup cell.
            cell(RowGroup, 2, 0, "G").span(2, 1),
            cell(Body { row: 1 }, 2, 1, "2"),
            cell(Body { row: 2 }, 3, 1, "3"),
        ])
        .stub_column(0)
        .row_group(1, 0)
        .row_group(2, 1)
        .row_group(3, 1);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Set(LineElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 300);
    let segments = stroke_segments(&ops);
    // The full gridded width, from the labels frame's top rule.
    let labels_top_y = segments
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    let (fx0, fx1) = segments
        .iter()
        .find(|(bb, _, _, part)| {
            part == "table_rule" && bb.height() == 0.0 && bb.y0 == labels_top_y
        })
        .map(|(bb, _, _, _)| (bb.x0, bb.x1))
        .expect("a labels top rule");
    let red: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, _)| *c == red && bb.height() == 0.0)
        .collect();
    // The one group transition — spanning the stub column even
    // though the label lives only in it. The heading separator above
    // the first group is not a group transition and stays put.
    assert_eq!(red.len(), 1, "the group transition: {red:?}");
    for (bb, w, _, _) in &red {
        assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
        assert!(
            (bb.x0 - fx0).abs() < 0.5 && (bb.x1 - fx1).abs() < 0.5,
            "the separator spans the stub column: {bb:?} vs {fx0}..{fx1}"
        );
    }
}

/// Two nested levels of stub-placed group labels: an outer label
/// rowspanned over both inner groups, and one inner label per group.
/// The inner boundary is where the guards against cutting through a
/// spanning cell show: the separator must skip the outer label's
/// interior, and the inner label's own border must reach right
/// without crossing into the outer label's column.
///
/// Grid (3 columns, two stub columns):
///   row 0: column labels
///   rows 1–3: outer "Adelie" (rowspan 6) | inner "Torgersen" (rowspan 3) | body
///   rows 4–6: outer continues          | inner "Biscoe" (rowspan 3)    | body
fn nested_group_table(comp: &hephaestus::composition::Composition) -> Table {
    use TableCellKind::*;
    let green = hephaestus::color::Color::from_rgb8(0, 180, 0);
    let blue = hephaestus::color::Color::from_rgb8(0, 0, 255);
    let mut cells = vec![
        cell(ColumnLabel, 0, 0, "species"),
        cell(ColumnLabel, 0, 1, "island"),
        cell(ColumnLabel, 0, 2, "v"),
        // Distinctive fills locate the two label columns in the
        // recorded output.
        cell(StubRowGroup, 1, 0, "Adelie")
            .span(6, 1)
            .fixed(hephaestus::plot::TableCellAesthetic::Fill, green),
        cell(StubRowGroup, 1, 1, "Torgersen").span(3, 1),
        cell(StubRowGroup, 4, 1, "Biscoe")
            .span(3, 1)
            .fixed(hephaestus::plot::TableCellAesthetic::Fill, blue),
    ];
    for r in 0..6u16 {
        cells.push(cell(Body { row: r as usize }, 1 + r, 2, "x"));
    }
    let mut table = Table::new(comp, "summary")
        .cells(cells)
        .stub_column(0)
        .stub_column(1);
    for r in 1..=6usize {
        table = table.row_group(r, if r <= 3 { 1 } else { 2 });
    }
    table
}

/// The gridded extent, read off the gt labels frame's top rule.
fn gridded_x_extent(
    segments: &[(
        hephaestus::geometry::Rect,
        f64,
        hephaestus::color::Color,
        String,
    )],
) -> (f64, f64) {
    let top_y = segments
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0)
        .map(|(bb, _, _, _)| bb.y0)
        .fold(f64::INFINITY, f64::min);
    segments
        .iter()
        .find(|(bb, _, _, part)| part == "table_rule" && bb.height() == 0.0 && bb.y0 == top_y)
        .map(|(bb, _, _, _)| (bb.x0, bb.x1))
        .expect("a labels top rule")
}

#[test]
fn the_row_group_separator_skips_a_rowspanned_outer_label() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let green = hephaestus::color::Color::from_rgb8(0, 180, 0);
    let blue = hephaestus::color::Color::from_rgb8(0, 0, 255);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view = PlotComposition::new(&comp()).with_table(nested_group_table(&comp()));
    gt_table(&mut view);
    view.update_theme(|theme| {
        theme.table.rules.row_group.horizontal = Element::Set(LineElement {
            color: Some(ThemeColor::Fixed(red)),
            linewidth_pt: Some(hephaestus::plot::theme::Length::Abs(2.0)),
            ..LineElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 400);
    let fills = solid_fill_rects(&ops);
    let outer = fills
        .iter()
        .find(|(_, c)| *c == green)
        .expect("the outer label's fill")
        .0;
    let inner = fills
        .iter()
        .find(|(_, c)| *c == blue)
        .expect("the inner label's fill")
        .0;
    let segments = stroke_segments(&ops);
    let (_, fx1) = gridded_x_extent(&segments);
    // The one tag boundary is the second inner group's top edge.
    let boundary_y = inner.y0;
    let red_at: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, _)| *c == red && bb.height() == 0.0 && (bb.y0 - boundary_y).abs() < 0.5)
        .collect();
    assert_eq!(
        red_at.len(),
        1,
        "one segment: the outer label's interior is skipped: {red_at:?}"
    );
    let (bb, w, _, _) = red_at[0];
    assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
    assert!(
        (bb.x0 - inner.x0).abs() < 1.0 && (bb.x1 - fx1).abs() < 1.0,
        "the separator starts at the inner label's column: {bb:?} vs {}..{fx1}",
        inner.x0
    );
    assert!(
        bb.x0 >= outer.x1 - 1.0,
        "no rule through the outer label: {bb:?} vs outer ending at {}",
        outer.x1
    );
}

#[test]
fn a_nested_group_labels_border_reaches_right_only() {
    let red = hephaestus::color::Color::from_rgb8(255, 0, 0);
    let green = hephaestus::color::Color::from_rgb8(0, 180, 0);
    let blue = hephaestus::color::Color::from_rgb8(0, 0, 255);
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut view = PlotComposition::new(&comp()).with_table(nested_group_table(&comp()));
    gt_table(&mut view);
    view.update_theme(|theme| {
        // The labels' own borders carry the assertion; the rule is
        // blanked so it can't mask a reach regression.
        theme.table.rules.row_group.horizontal = Element::Blank;
        theme.table.row_group.background = Element::Set(RectElement {
            border_widths_pt: Some([
                None,
                None,
                Some(hephaestus::plot::theme::Length::Abs(2.0)),
                None,
            ]),
            border_colors: Some([None, None, Some(ThemeColor::Fixed(red)), None]),
            ..RectElement::default()
        });
    });
    let ops = draw_calls(&mut view, 500, 400);
    let fills = solid_fill_rects(&ops);
    let outer = fills
        .iter()
        .find(|(_, c)| *c == green)
        .expect("the outer label's fill")
        .0;
    let inner = fills
        .iter()
        .find(|(_, c)| *c == blue)
        .expect("the inner label's fill")
        .0;
    let segments = stroke_segments(&ops);
    let (_, fx1) = gridded_x_extent(&segments);
    // The inner label's bottom border runs from its own left edge to
    // the gridded right edge — and no further left, where the outer
    // label continues.
    let boundary_y = inner.y0;
    let red_at: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, _)| *c == red && bb.height() == 0.0 && (bb.y0 - boundary_y).abs() < 0.5)
        .collect();
    assert_eq!(red_at.len(), 1, "the one inner border: {red_at:?}");
    let (bb, w, _, _) = red_at[0];
    assert!((w - 2.0 * 96.0 / 72.0).abs() < 1e-6, "drawn at 2pt");
    assert!(
        (bb.x0 - inner.x0).abs() < 1.0 && (bb.x1 - fx1).abs() < 1.0,
        "from the label's left edge to the gridded right: {bb:?} vs {}..{fx1}",
        inner.x0
    );
    assert!(
        bb.x0 >= outer.x1 - 1.0,
        "the border does not reach into the outer label: {bb:?} vs outer ending at {}",
        outer.x1
    );
    // The outer label's own bottom keeps the full reach: from its
    // left edge across the gridded width.
    let bottom_y = outer.y1;
    let red_bottom: Vec<_> = segments
        .iter()
        .filter(|(bb, _, c, _)| *c == red && bb.height() == 0.0 && (bb.y0 - bottom_y).abs() < 1.0)
        .collect();
    let min_x0 = red_bottom
        .iter()
        .map(|(bb, _, _, _)| bb.x0)
        .fold(f64::INFINITY, f64::min);
    let max_x1 = red_bottom
        .iter()
        .map(|(bb, _, _, _)| bb.x1)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        (min_x0 - outer.x0).abs() < 1.0 && (max_x1 - fx1).abs() < 1.0,
        "the outer label's border spans the gridded width: {min_x0}..{max_x1} vs {}..{fx1}",
        outer.x0
    );
}

// ─── Anatomy chrome ──────────────────────────────────────────────

/// Glyph ys of every run drawn under a pick scope whose part name
/// starts with `prefix`, sorted ascending.
fn glyph_ys_prefixed(ops: &[Op], prefix: &str) -> Vec<f64> {
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut ys = Vec::new();
    for op in ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run)
                if parts
                    .iter()
                    .any(|n| n.as_deref().is_some_and(|n| n.starts_with(prefix))) =>
            {
                ys.extend(run.glyphs.iter().map(|g| f64::from(g.y)));
            }
            _ => {}
        }
    }
    ys.sort_by(f64::total_cmp);
    ys
}

/// A scatter plot bound to `x`/`y` scales with a couple of points.
fn scatter(comp: &hephaestus::composition::Composition, id: &str) -> hephaestus::plot::Plot {
    use hephaestus::plot::{Plot, PointGeom};
    let mut plot = Plot::new(comp, id).bind("x", "t").bind("y", "v");
    plot.add_geom(
        PointGeom::builder()
            .set("x", vec![0.0, 1.0, 2.0])
            .set("y", vec![1.0, 0.5, 2.0])
            .set("size", 4.0_f64)
            .build(),
    );
    plot
}

/// The scales the scatter plot binds.
macro_rules! scatter_scales {
    ($view:expr) => {
        $view
            .add_scale("t", hephaestus::plot::scale::continuous(0.0..=2.0))
            .add_scale("v", hephaestus::plot::scale::continuous(0.0..=2.0))
    };
}

#[test]
fn anatomy_chrome_bands_reserve_room_in_both_directions() {
    use TableCellKind::*;
    // The table carries a title only; the plot carries title,
    // subtitle and caption. The bands are shared anatomical tracks:
    // the plot's subtitle reserves room the table doesn't use, so the
    // table's body starts below the subtitle band, and the plot's
    // caption reserves room below the table's body.
    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let table = Table::new(&comp(), "t")
        .cells([
            cell(Title, 0, 0, "Summary").span(1, 2),
            cell(ColumnLabel, 1, 0, "Id"),
            cell(ColumnLabel, 1, 1, "Value"),
            cell(Body { row: 0 }, 2, 0, "a"),
            cell(Body { row: 0 }, 2, 1, "1"),
        ])
        .anatomy_chrome(true);
    let plot = scatter(&comp(), "p")
        .title("Plot title")
        .subtitle("plot subtitle")
        .caption("plot caption");
    let mut view = scatter_scales!(PlotComposition::new(&comp()))
        .with_table(table)
        .with_plot(plot);
    let ops = draw_calls(&mut view, 800, 500);

    let table_title = glyph_ys(&ops, "table_title");
    let plot_subtitle = glyph_ys(&ops, "subtitle");
    let plot_caption = glyph_ys(&ops, "caption");
    let table_body = glyph_ys_prefixed(&ops, "table_c"); // labels + cells + caption
    assert!(!table_title.is_empty(), "the table title drew");
    assert!(
        !plot_subtitle.is_empty() && !plot_caption.is_empty(),
        "the plot chrome drew"
    );
    assert!(
        table_title[0] < plot_subtitle[0],
        "title band above subtitle band: {} vs {}",
        table_title[0],
        plot_subtitle[0]
    );
    let body_top = table_body[0];
    let subtitle_bottom = plot_subtitle[plot_subtitle.len() - 1];
    assert!(
        body_top > subtitle_bottom,
        "the neighbor's subtitle reserves room in the table: body top {body_top} below subtitle {subtitle_bottom}"
    );
    let body_bottom = table_body[table_body.len() - 1];
    assert!(
        body_bottom < plot_caption[0],
        "the neighbor's caption reserves room below the table body: {body_bottom} vs {}",
        plot_caption[0]
    );
}

#[test]
fn a_neighbors_top_strip_cannot_wedge_the_table_apart() {
    use hephaestus::plot::scale::AxisSide;
    use TableCellKind::*;
    // With a strip on the plot's top edge, rows between the Subtitle
    // band and the panel gain height. The table top-packs off the
    // Subtitle band, so its stack is byte-identical either way.
    let build_with = |strip: bool| {
        let comp = || beside(Patch::new("t"), Patch::new("p"));
        let table = Table::new(&comp(), "t")
            .cells([
                cell(Title, 0, 0, "Summary").span(1, 2),
                cell(ColumnLabel, 1, 0, "Id"),
                cell(ColumnLabel, 1, 1, "Value"),
                cell(Body { row: 0 }, 2, 0, "a"),
                cell(Body { row: 0 }, 2, 1, "1"),
                cell(Body { row: 1 }, 3, 0, "b"),
                cell(Body { row: 1 }, 3, 1, "2"),
            ])
            .anatomy_chrome(true);
        let plot = if strip {
            scatter(&comp(), "p").strip(AxisSide::Top, "top strip")
        } else {
            scatter(&comp(), "p")
        };
        scatter_scales!(PlotComposition::new(&comp()))
            .with_table(table)
            .with_plot(plot)
    };
    let bare = glyph_ys_prefixed(&draw_calls(&mut build_with(false), 800, 500), "table_");
    let stripped = glyph_ys_prefixed(&draw_calls(&mut build_with(true), 800, 500), "table_");
    assert_eq!(
        bare.len(),
        stripped.len(),
        "the same table cells drew either way"
    );
    for (a, b) in bare.iter().zip(&stripped) {
        assert!(
            (a - b).abs() < 1e-6,
            "a top strip moved table text: {a} vs {b}"
        );
    }
}

#[test]
fn natural_size_of_a_mixed_row_is_the_tables_stack_height() {
    use hephaestus::plot::scale::AxisSide;
    use TableCellKind::*;
    // The headline case: a table beside a plot with top and bottom
    // chrome (strip, bottom axis) sizes the composition row to the
    // table's own stack height — the plot's chrome rows are the
    // subtracted part, not an addition.
    let table_cells = || {
        vec![
            cell(Title, 0, 0, "Summary").span(1, 2),
            cell(Subtitle, 1, 0, "sub").span(1, 2),
            cell(ColumnLabel, 2, 0, "Id"),
            cell(ColumnLabel, 2, 1, "Value"),
            cell(Body { row: 0 }, 3, 0, "a"),
            cell(Body { row: 0 }, 3, 1, "1"),
            cell(Caption, 4, 0, "Source").span(1, 2),
        ]
    };
    let alone_comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let alone = PlotComposition::new(&alone_comp()).with_table(
        Table::new(&alone_comp(), "t")
            .cells(table_cells())
            .anatomy_chrome(true),
    );
    let alone_h = alone.natural_size(96.0).height;

    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let table = Table::new(&comp(), "t")
        .cells(table_cells())
        .anatomy_chrome(true);
    let plot = scatter(&comp(), "p").strip(AxisSide::Top, "top strip");
    let mut mixed = scatter_scales!(PlotComposition::new(&comp()))
        .with_table(table)
        .with_plot(plot);
    let size = mixed.natural_size(96.0);
    assert!(
        (size.height - alone_h).abs() < 1.0,
        "the plot's chrome is subtracted, not added: row {} vs table stack {alone_h}",
        size.height
    );

    // Rendering at that size clips nothing.
    let mut scene = RecordingScene::new();
    mixed.render(&mut scene, size, 96.0);
    let drawn = scene
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Stroke { path, .. } | Op::Fill { path, .. } => {
                Some(hephaestus::path::bounding_box(path))
            }
            _ => None,
        })
        .reduce(|a, b| a.union(b))
        .expect("the composition drew");
    assert!(
        drawn.y1 <= size.height + 0.5,
        "no vertical clipping at the natural size: {} vs {}",
        drawn.y1,
        size.height
    );
}

#[test]
fn natural_size_gives_a_2x2_top_row_exactly_the_table_height() {
    use TableCellKind::*;
    // A 2×2 grid with the table top-left renders its top row at the
    // table's stack height at natural size: the table's glyphs sit at
    // the same ys as in the table-only composition.
    let table_cells = || {
        vec![
            cell(Title, 0, 0, "Summary").span(1, 2),
            cell(ColumnLabel, 1, 0, "Id"),
            cell(ColumnLabel, 1, 1, "Value"),
            cell(Body { row: 0 }, 2, 0, "a"),
            cell(Body { row: 0 }, 2, 1, "1"),
            cell(Caption, 3, 0, "Source").span(1, 2),
        ]
    };
    let alone_comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let mut alone = PlotComposition::new(&alone_comp()).with_table(
        Table::new(&alone_comp(), "t")
            .cells(table_cells())
            .anatomy_chrome(true),
    );
    let alone_size = alone.natural_size(96.0);
    let alone_ys = glyph_ys_prefixed(&draw_calls_at(&mut alone, alone_size), "table_");

    let comp = || {
        hephaestus::composition::grid(
            2,
            2,
            vec![
                Patch::new("t").into(),
                Patch::new("p1").into(),
                Patch::new("p2").into(),
                Patch::new("p3").into(),
            ],
        )
    };
    let quad = scatter_scales!(PlotComposition::new(&comp()))
        .with_table(
            Table::new(&comp(), "t")
                .cells(table_cells())
                .anatomy_chrome(true),
        )
        .with_plot(scatter(&comp(), "p1"))
        .with_plot(scatter(&comp(), "p2"))
        .with_plot(scatter(&comp(), "p3"));
    let mut quad = quad;
    let quad_size = quad.natural_size(96.0);
    let quad_ys = glyph_ys_prefixed(&draw_calls_at(&mut quad, quad_size), "table_");
    assert_eq!(alone_ys.len(), quad_ys.len());
    for (a, b) in alone_ys.iter().zip(&quad_ys) {
        assert!(
            (a - b).abs() < 0.5,
            "the top row is exactly the table's height: {a} vs {b}"
        );
    }
}

/// Render at an explicit size and keep the recorded ops.
fn draw_calls_at(comp: &mut PlotComposition, size: Size) -> Vec<Op> {
    let mut scene = RecordingScene::new();
    comp.render(&mut scene, size, 96.0);
    scene.ops
}

#[test]
#[should_panic(expected = "must lead and caption cells trail")]
fn anatomy_chrome_refuses_a_title_below_the_body() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let mut view = PlotComposition::new(&comp()).with_table(
        Table::new(&comp(), "t")
            .cells([cell(Body { row: 0 }, 0, 0, "a"), cell(Title, 1, 0, "late")])
            .anatomy_chrome(true),
    );
    draw_calls(&mut view, 800, 500);
}

#[test]
#[should_panic(expected = "must lead and caption cells trail")]
fn anatomy_chrome_refuses_a_span_crossing_the_heading_boundary() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let mut view = PlotComposition::new(&comp()).with_table(
        Table::new(&comp(), "t")
            .cells([
                cell(Title, 0, 0, "wide"),
                cell(Stub { row: 0 }, 0, 1, "ticker").span(2, 1),
                cell(Body { row: 0 }, 2, 0, "a"),
            ])
            .anatomy_chrome(true),
    );
    draw_calls(&mut view, 800, 500);
}

#[cfg(feature = "document")]
#[test]
fn anatomy_chrome_round_trips_through_a_document() {
    use hephaestus::document::{read_composition, write_composition, ReadContext, WriteOptions};
    use TableCellKind::*;
    let build_mixed = || {
        let comp = || beside(Patch::new("t"), Patch::new("p"));
        let table = Table::new(&comp(), "t")
            .cells([
                cell(Title, 0, 0, "Summary").span(1, 2),
                cell(ColumnLabel, 1, 0, "Id"),
                cell(ColumnLabel, 1, 1, "Value"),
                cell(Body { row: 0 }, 2, 0, "a"),
                cell(Body { row: 0 }, 2, 1, "1"),
                cell(Caption, 3, 0, "Source").span(1, 2),
            ])
            .anatomy_chrome(true)
            .align_to(hephaestus::plot::theme::AlignTo::Edge);
        let plot = scatter(&comp(), "p")
            .title("Plot title")
            .caption("plot caption");
        scatter_scales!(PlotComposition::new(&comp()))
            .with_table(table)
            .with_plot(plot)
    };
    let source = build_mixed();
    assert!(source.table("t").expect("attached").has_anatomy_chrome());
    let bytes = write_composition(&source, &WriteOptions::new()).expect("a writable composition");
    let mut original = build_mixed();
    let mut reloaded = read_composition(&bytes, &ReadContext::new()).expect("a readable document");
    let table = reloaded.table("t").expect("table survived");
    assert!(table.has_anatomy_chrome(), "the flag travels");
    assert_eq!(
        table.aligned_to(),
        Some(hephaestus::plot::theme::AlignTo::Edge),
        "the alignment travels"
    );
    let want = draw_calls(&mut original, 800, 500);
    let got = draw_calls(&mut reloaded, 800, 500);
    assert_eq!(want.len(), got.len(), "same draw calls after a round trip");
}

/// Glyph xs of every run drawn under a pick scope whose part name
/// starts with `prefix`.
fn glyph_xs_prefixed(ops: &[Op], prefix: &str) -> Vec<f64> {
    let mut parts: Vec<Option<String>> = Vec::new();
    let mut xs = Vec::new();
    for op in ops {
        match op {
            Op::PushPickScope { scope } => parts.push(scope.name().map(str::to_owned)),
            Op::PopPickScope => {
                parts.pop();
            }
            Op::DrawGlyphs(run)
                if parts
                    .iter()
                    .any(|n| n.as_deref().is_some_and(|n| n.starts_with(prefix))) =>
            {
                xs.extend(run.glyphs.iter().map(|g| f64::from(g.x)));
            }
            _ => {}
        }
    }
    xs
}

#[test]
fn a_table_aligns_to_the_panel_column_or_the_plot_interior() {
    use hephaestus::plot::theme::{AlignTo, HAlign};
    use TableCellKind::*;
    // A table stacked over a plot with a wide left axis: the plot's
    // gutter sizes the block column's chrome tracks, so aligning the
    // (centered) table to the plot interior centers it over panel +
    // gutter — left of the panel-column center.
    let table_cells = || {
        vec![
            cell(Title, 0, 0, "Summary").span(1, 2),
            cell(ColumnLabel, 1, 0, "Id"),
            cell(ColumnLabel, 1, 1, "Value"),
            cell(Body { row: 0 }, 2, 0, "a"),
            cell(Body { row: 0 }, 2, 1, "1"),
        ]
    };
    let build_with = |align: Option<AlignTo>, theme_align: AlignTo| {
        let comp = || hephaestus::composition::stack(Patch::new("t"), Patch::new("p"));
        let mut table = Table::new(&comp(), "t")
            .cells(table_cells())
            .anatomy_chrome(true);
        if let Some(a) = align {
            table = table.align_to(a);
        }
        let mut plot = scatter(&comp(), "p").bind("y", "fat");
        plot.add_axis(hephaestus::plot::chrome::axis::Axis::rail(
            "fat",
            hephaestus::plot::chrome::axis::AxisPlacement::Cartesian(
                hephaestus::scales::chrome::AxisSide::Left,
            ),
        ));
        let mut view = scatter_scales!(PlotComposition::new(&comp()))
            .add_scale(
                "fat",
                hephaestus::plot::scale::continuous(0.0..=1_000_000_000.0),
            )
            .with_table(table)
            .with_plot(plot);
        view.update_theme(|theme| {
            theme.table.halign = HAlign::Center;
            theme.text_align_to = theme_align;
        });
        view
    };
    let center = |ops: &[Op]| {
        let xs = glyph_xs_prefixed(ops, "table_");
        (xs.iter().copied().reduce(f64::min).unwrap()
            + xs.iter().copied().reduce(f64::max).unwrap())
            / 2.0
    };
    let panel_center = center(&draw_calls(&mut build_with(None, AlignTo::Panel), 600, 700));
    let plot_center = center(&draw_calls(
        &mut build_with(Some(AlignTo::Edge), AlignTo::Panel),
        600,
        700,
    ));
    assert!(
        plot_center < panel_center - 2.0,
        "aligning to the plot interior shifts the centered table left over the gutter: {panel_center} vs {plot_center}"
    );
    // Unset, the table follows the theme's `text_align_to`.
    let theme_plot_center = center(&draw_calls(&mut build_with(None, AlignTo::Edge), 600, 700));
    assert!(
        (theme_plot_center - plot_center).abs() < 1e-6,
        "the theme carries the table: {theme_plot_center} vs {plot_center}"
    );
}

// ─── Softwrap and fr columns ─────────────────────────────

/// Glyph positions (transform applied) of every run drawing (a piece
/// of) `text`. A wrapped cell draws one run per line, each carrying
/// its line's substring as the source, so a run belongs to `text`
/// when its source is a non-trivial substring of it.
fn glyph_xy_for(ops: &[Op], text: &str) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for op in ops {
        let Op::DrawGlyphs(run) = op else {
            continue;
        };
        if run
            .source
            .as_ref()
            .is_none_or(|s| s.text != text && (s.text.len() < 2 || !text.contains(s.text.as_str())))
        {
            continue;
        }
        let c = run.transform.as_coeffs();
        out.extend(
            run.glyphs
                .iter()
                .map(|g| (c[4] + f64::from(g.x), c[5] + f64::from(g.y))),
        );
    }
    out
}

/// Distinct baseline ys in a glyph set, clustered to 2px.
fn line_ys(glyphs: &[(f64, f64)]) -> Vec<f64> {
    let mut ys: Vec<f64> = glyphs.iter().map(|g| g.1).collect();
    ys.sort_by(f64::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() < 2.0);
    ys
}

const LONG: &str = "a value long enough to need several lines at this width";

/// A two-column body table with `text` in the second column.
fn two_col_table(
    comp: &hephaestus::composition::Composition,
    text: &str,
) -> hephaestus::plot::Table {
    use TableCellKind::*;
    Table::new(comp, "t").cells([
        cell(Body { row: 0 }, 0, 0, "a"),
        cell(Body { row: 0 }, 0, 1, text),
        cell(Body { row: 1 }, 1, 0, "b"),
        cell(Body { row: 1 }, 1, 1, "short"),
    ])
}

#[test]
fn body_cells_wrap_at_a_pinned_column_width() {
    // A fixed 80px second column wraps the long value onto several
    // lines, the row grows, and the wrapped text stays inside the
    // track; the same table unpinned draws one long line.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let pinned = two_col_table(&comp(), LONG).column_width(1, hephaestus::layout::Extent::px(80.0));
    let mut wrapped = PlotComposition::new(&comp()).with_table(pinned);
    let mut plain = PlotComposition::new(&comp()).with_table(two_col_table(&comp(), LONG));
    let wops = draw_calls(&mut wrapped, 400, 300);
    let pops = draw_calls(&mut plain, 400, 300);

    let wglyphs = glyph_xy_for(&wops, LONG);
    let pglyphs = glyph_xy_for(&pops, LONG);
    let wlines = line_ys(&wglyphs).len();
    assert!(
        wlines >= 2 && line_ys(&pglyphs).len() == 1,
        "the pinned cell wraps, the unpinned one doesn't: {wlines} lines"
    );
    let spread = |glyphs: &[(f64, f64)]| {
        glyphs.iter().map(|g| g.0).fold(f64::NAN, f64::max)
            - glyphs.iter().map(|g| g.0).fold(f64::NAN, f64::min)
    };
    assert!(
        spread(&wglyphs) <= 80.0,
        "the wrapped text stays inside its 80px track: {}",
        spread(&wglyphs)
    );
    // The row below follows the grown row: the second body row's
    // glyphs draw lower than in the unwrapped table.
    let low_y = |ops: &[Op], text: &str| {
        glyph_xy_for(ops, text)
            .iter()
            .map(|g| g.1)
            .fold(f64::NAN, f64::min)
    };
    assert!(
        low_y(&wops, "b") > low_y(&pops, "b") + 5.0,
        "the next row moved down: {} vs {}",
        low_y(&wops, "b"),
        low_y(&pops, "b")
    );
}

#[test]
fn a_percent_column_wraps_at_the_solved_panel_width() {
    // 25% of a 400px panel pins the second column to 100px.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table =
        two_col_table(&comp(), LONG).column_width(1, hephaestus::layout::Extent::percent(0.25));
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 400, 300);
    assert!(
        line_ys(&glyph_xy_for(&ops, LONG)).len() >= 2,
        "the percent column wraps its content"
    );
}

#[test]
fn a_grown_row_carries_its_stripe_and_the_rules_move_with_it() {
    use TableCellKind::*;
    // The long value sits in row ordinal 1 — even parity, so the
    // themed stripe paints it — and its wrap grows the row: the
    // stripe fill grows with it, and the rules below move down.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let build = |text: &str| {
        let mut theme = hephaestus::plot::theme::Theme::default();
        theme.table.body.even = TableCellTheme {
            background: Element::Set(RectElement {
                fill: Some(ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.05)),
                ..RectElement::default()
            }),
            ..TableCellTheme::default()
        };
        PlotComposition::new(&comp()).theme(theme).with_table(
            Table::new(&comp(), "t")
                .cells([
                    cell(ColumnLabel, 0, 0, "k"),
                    cell(ColumnLabel, 0, 1, "v"),
                    cell(Body { row: 0 }, 1, 0, "a"),
                    cell(Body { row: 0 }, 1, 1, "1"),
                    cell(Body { row: 1 }, 2, 0, "b"),
                    cell(Body { row: 1 }, 2, 1, text),
                    // A row after the grown one: the interior rule
                    // between them sits below the grown row and moves
                    // with it. (The default theme draws no frame
                    // around the body.)
                    cell(Body { row: 2 }, 3, 0, "c"),
                    cell(Body { row: 2 }, 3, 1, "3"),
                ])
                .column_width(1, hephaestus::layout::Extent::px(80.0)),
        )
    };
    let stripe_h = |view: &mut PlotComposition| {
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let rule_bottom = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { path, .. } => Some(hephaestus::path::bounding_box(path).y1),
                _ => None,
            })
            .fold(f64::NAN, f64::max);
        let stripe = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill {
                    brush: hephaestus::brush::Brush::Solid(c),
                    path,
                    ..
                } if *c != hephaestus::color::Color::WHITE => {
                    Some(hephaestus::path::bounding_box(path))
                }
                _ => None,
            })
            .map(|r| r.y1 - r.y0)
            .fold(f64::NAN, f64::max);
        (stripe, rule_bottom)
    };
    let (wrapped_stripe, wrapped_rules) = stripe_h(&mut build(LONG));
    let (plain_stripe, plain_rules) = stripe_h(&mut build("2"));
    assert!(
        wrapped_stripe > plain_stripe + 5.0,
        "the stripe covers the grown row: {wrapped_stripe} vs {plain_stripe}"
    );
    assert!(
        wrapped_rules > plain_rules + 5.0,
        "the rules below moved with it: {wrapped_rules} vs {plain_rules}"
    );
}

#[test]
fn an_auto_composition_row_sizes_to_the_wrapped_table_height() {
    // The composition row is Auto: it takes the table's height at the
    // solved width — wrapped — not the canvas height and not the
    // natural single-line height.
    let comp = || {
        hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()])
            .heights(vec![hephaestus::layout::Track::Auto])
    };
    let mut wrapped = PlotComposition::new(&comp()).with_table(
        two_col_table(&comp(), LONG).column_width(1, hephaestus::layout::Extent::px(80.0)),
    );
    let mut plain = PlotComposition::new(&comp()).with_table(two_col_table(&comp(), "short"));
    let mut wscene = RecordingScene::new();
    wrapped.render(&mut wscene, Size::new(400.0, 600.0), 96.0);
    let mut pscene = RecordingScene::new();
    plain.render(&mut pscene, Size::new(400.0, 600.0), 96.0);
    let w_h = patch_background_bounds(&wscene.ops).height();
    let p_h = patch_background_bounds(&pscene.ops).height();
    assert!(w_h < 600.0, "the Auto row shrank to the table: {w_h}");
    assert!(
        w_h > p_h + 5.0,
        "the wrapped table claims the taller row: {w_h} vs {p_h}"
    );
}

#[test]
fn a_wrapped_cell_aligns_its_lines_within_the_column() {
    use TableCellKind::*;
    // Centered wrapped lines center within the wrap box (their centers
    // agree); an end-aligned cell's lines share a right edge.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let build = |align: hephaestus::plot::theme::HAlign| {
        PlotComposition::new(&comp()).with_table(
            Table::new(&comp(), "t")
                .cells([cell(Body { row: 0 }, 0, 0, LONG).align(align)])
                .column_width(0, hephaestus::layout::Extent::px(120.0)),
        )
    };
    // Per line: (min x, max x).
    let lines = |view: &mut PlotComposition| {
        let mut scene = RecordingScene::new();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let glyphs = glyph_xy_for(&scene.ops, LONG);
        let mut lines: Vec<Vec<(f64, f64)>> = Vec::new();
        for g in glyphs {
            match lines.iter_mut().find(|l| (l[0].1 - g.1).abs() < 2.0) {
                Some(l) => l.push(g),
                None => lines.push(vec![g]),
            }
        }
        lines
            .iter()
            .map(|l| {
                (
                    l.iter().map(|g| g.0).fold(f64::NAN, f64::min),
                    l.iter().map(|g| g.0).fold(f64::NAN, f64::max),
                )
            })
            .collect::<Vec<_>>()
    };
    let centered = lines(&mut build(hephaestus::plot::theme::HAlign::Center));
    assert!(centered.len() >= 2, "the centered cell wrapped");
    let centers: Vec<f64> = centered.iter().map(|(lo, hi)| (lo + hi) / 2.0).collect();
    // The last glyph's advance isn't in the glyph positions, so a
    // line's measured right edge undershoots by up to a glyph width.
    assert!(
        centers.windows(2).all(|w| (w[0] - w[1]).abs() < 6.0),
        "every line centers on the same point: {centers:?}"
    );
    let ended = lines(&mut build(hephaestus::plot::theme::HAlign::End));
    let rights: Vec<f64> = ended.iter().map(|(_, hi)| *hi).collect();
    let (last, full) = rights.split_last().expect("the cell drew");
    assert!(
        full.windows(2).all(|w| (w[0] - w[1]).abs() < 2.0),
        "full lines share the right edge: {rights:?}"
    );
    // The ragged last line can only be shorter, by up to its final
    // glyph's advance (not in the glyph positions).
    assert!(
        *last <= full[0] + 1.0 && *last > full[0] - 12.0,
        "the last line reaches the right edge too: {rights:?}"
    );
}

#[test]
fn markdown_cells_wrap_through_width_keyed_cache_entries() {
    // The same markdown string in a pinned column (wraps) and an
    // unpinned one (doesn't): both draw correctly through the shared
    // cache — the natural entry is never re-broken.
    use TableCellKind::*;
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let mut theme = hephaestus::plot::theme::Theme::default();
    theme.text.markdown = Some(true);
    let mut view = PlotComposition::new(&comp()).theme(theme).with_table(
        Table::new(&comp(), "t")
            .cells([
                cell(Body { row: 0 }, 0, 0, LONG),
                cell(Body { row: 0 }, 0, 1, LONG),
            ])
            .column_width(1, hephaestus::layout::Extent::px(90.0)),
    );
    let ops = draw_calls(&mut view, 500, 300);
    let glyphs = glyph_xy_for(&ops, LONG);
    let mid = {
        let xs: Vec<f64> = glyphs.iter().map(|g| g.0).collect();
        // The unpinned cell is the wider one; split at the midpoint of
        // the whole set's extent.
        let (lo, hi) = (
            xs.iter().copied().fold(f64::NAN, f64::min),
            xs.iter().copied().fold(f64::NAN, f64::max),
        );
        (lo + hi) / 2.0
    };
    let left: Vec<(f64, f64)> = glyphs.iter().copied().filter(|g| g.0 < mid).collect();
    let right: Vec<(f64, f64)> = glyphs.iter().copied().filter(|g| g.0 >= mid).collect();
    assert!(
        line_ys(&left).len() == 1 && line_ys(&right).len() >= 2,
        "the unpinned cell draws one line, the pinned one wraps: {} vs {}",
        line_ys(&left).len(),
        line_ys(&right).len()
    );
}

#[test]
fn an_anatomy_chrome_title_wraps_and_grows_the_shared_band() {
    use hephaestus::plot::scale::AxisSide;
    use TableCellKind::*;
    // The title spans both columns; a pinned-narrow second column
    // wraps it, and the shared Title band grows in both directions —
    // the neighboring plot's top strip moves down with it.
    let comp = || beside(Patch::new("t"), Patch::new("p"));
    let table = |text: &str| {
        Table::new(&comp(), "t")
            .cells([
                cell(Title, 0, 0, text).span(1, 2),
                cell(ColumnLabel, 1, 0, "Id"),
                cell(ColumnLabel, 1, 1, "Value"),
                cell(Body { row: 0 }, 2, 0, "a"),
                cell(Body { row: 0 }, 2, 1, "1"),
            ])
            .column_width(0, hephaestus::layout::Extent::px(40.0))
            .column_width(1, hephaestus::layout::Extent::px(60.0))
            .anatomy_chrome(true)
    };
    let build = |text: &str| {
        let plot = scatter(&comp(), "p").strip(AxisSide::Top, "top strip");
        scatter_scales!(PlotComposition::new(&comp()))
            .with_table(table(text))
            .with_plot(plot)
    };
    let mut wrapped = build("A title long enough to wrap inside a narrow table");
    let mut plain = build("A title");
    let wops = draw_calls(&mut wrapped, 800, 500);
    let pops = draw_calls(&mut plain, 800, 500);
    let strip_y = |ops: &[Op]| {
        glyph_ys_prefixed(ops, "strip")
            .into_iter()
            .fold(f64::NAN, f64::min)
    };
    assert!(
        strip_y(&wops) > strip_y(&pops) + 5.0,
        "the wrapped table title pushed the plot's strip down: {} vs {}",
        strip_y(&wops),
        strip_y(&pops)
    );
}

#[test]
fn an_fr_column_takes_the_leftover_and_wraps_into_it() {
    use TableCellKind::*;
    // Two content-sized value columns and an fr text column: the fr
    // column solves to whatever the panel leaves, wrapping when the
    // leftover is narrow, and the table claims the panel's full width.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table = || {
        Table::new(&comp(), "t")
            .cells([
                cell(Body { row: 0 }, 0, 0, "x"),
                cell(Body { row: 0 }, 0, 1, "1"),
                cell(Body { row: 0 }, 0, 2, LONG),
            ])
            .column_fr(2, 1.0)
    };
    let mut narrow = PlotComposition::new(&comp()).with_table(table());
    let mut wide = PlotComposition::new(&comp()).with_table(table());
    let nops = draw_calls(&mut narrow, 300, 200);
    let wops = draw_calls(&mut wide, 1200, 200);
    assert!(
        line_ys(&glyph_xy_for(&nops, LONG)).len() >= 2,
        "a narrow leftover wraps the fr column"
    );
    assert_eq!(
        line_ys(&glyph_xy_for(&wops, LONG)).len(),
        1,
        "a wide leftover doesn't"
    );
    // The table fills the panel: with short content everywhere, the fr
    // table's right edge reaches well past the unpinned table's.
    let short = |fr: bool| {
        let t = Table::new(&comp(), "t").cells([
            cell(Body { row: 0 }, 0, 0, "x"),
            cell(Body { row: 0 }, 0, 1, "1"),
            cell(Body { row: 0 }, 0, 2, "end"),
        ]);
        if fr {
            t.column_fr(2, 1.0)
        } else {
            t
        }
    };
    let right = |ops: &[Op]| {
        ops.iter()
            .filter_map(|op| match op {
                Op::Fill {
                    brush: hephaestus::brush::Brush::Solid(c),
                    path,
                    ..
                } if *c != hephaestus::color::Color::WHITE => {
                    Some(hephaestus::path::bounding_box(path).x1)
                }
                _ => None,
            })
            .fold(f64::NAN, f64::max)
    };
    let mut fr_view = PlotComposition::new(&comp()).with_table(short(true));
    let mut auto_view = PlotComposition::new(&comp()).with_table(short(false));
    let fr_right = right(&draw_calls(&mut fr_view, 300, 200));
    let auto_right = right(&draw_calls(&mut auto_view, 300, 200));
    assert!(
        fr_right > auto_right + 100.0,
        "the fr column claims the leftover: {fr_right} vs {auto_right}"
    );
}

#[test]
fn fr_weights_split_the_leftover_proportionally() {
    use TableCellKind::*;
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let table = Table::new(&comp(), "t")
        .cells([
            cell(Body { row: 0 }, 0, 0, "x"),
            cell(Body { row: 0 }, 0, 1, "a"),
            cell(Body { row: 0 }, 0, 2, "b"),
        ])
        .column_fr(1, 2.0)
        .column_fr(2, 1.0);
    let mut view = PlotComposition::new(&comp()).with_table(table);
    let ops = draw_calls(&mut view, 620, 200);
    // The body cells paint grey92 fills, one per cell, in column
    // order: measure the fr tracks by their fill widths.
    let mut fills: Vec<f64> = ops
        .iter()
        .filter_map(|op| match op {
            Op::Fill {
                brush: hephaestus::brush::Brush::Solid(c),
                path,
                ..
            } if *c != hephaestus::color::Color::WHITE => {
                let r = hephaestus::path::bounding_box(path);
                Some(r.x1 - r.x0)
            }
            _ => None,
        })
        .collect();
    fills.sort_by(f64::total_cmp);
    // Narrowest is the content-sized "x" column; then fr(1), fr(2).
    let (one, two) = (fills[1], fills[2]);
    assert!(
        (two / one - 2.0).abs() < 0.1,
        "fr(2) takes twice fr(1): {two} vs {one}"
    );
}

#[test]
fn natural_size_floors_an_fr_column_at_its_unwrapped_width() {
    // natural_size reports the width at which nothing wraps: the fr
    // column floors at its content's natural width, so the natural
    // size matches the same table left unpinned.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let pinned =
        PlotComposition::new(&comp()).with_table(two_col_table(&comp(), LONG).column_fr(1, 1.0));
    let plain = PlotComposition::new(&comp()).with_table(two_col_table(&comp(), LONG));
    let (p, u) = (pinned.natural_size(96.0), plain.natural_size(96.0));
    assert!(
        (p.width - u.width).abs() < 1.0 && (p.height - u.height).abs() < 1.0,
        "the fr floor is the no-wrap size: {p:?} vs {u:?}"
    );
}

#[test]
#[should_panic(expected = "fr weight")]
fn a_non_positive_fr_weight_is_refused() {
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let mut view =
        PlotComposition::new(&comp()).with_table(two_col_table(&comp(), "x").column_fr(1, 0.0));
    draw_calls(&mut view, 400, 300);
}

#[test]
#[should_panic(expected = "fr weight")]
fn a_non_finite_fr_weight_is_refused() {
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let mut view = PlotComposition::new(&comp())
        .with_table(two_col_table(&comp(), "x").column_fr(1, f64::INFINITY));
    draw_calls(&mut view, 400, 300);
}

#[test]
fn an_fr_column_wide_enough_for_its_text_draws_one_line() {
    // The solver probes the cell's height at widths that wrap before
    // settling on one that doesn't; the draw must still lay the text
    // out on its natural single line.
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let mut view =
        PlotComposition::new(&comp()).with_table(two_col_table(&comp(), LONG).column_fr(1, 1.0));
    let ops = draw_calls(&mut view, 2000, 300);
    let ys: Vec<f32> = ops
        .iter()
        .filter_map(|op| match op {
            Op::DrawGlyphs(run) if run.glyphs.len() > 20 => {
                Some(run.glyphs.iter().map(|g| g.y).collect::<Vec<_>>())
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert!(!ys.is_empty(), "the long cell draws");
    assert!(
        ys.iter().all(|&y| (y - ys[0]).abs() < 1e-3),
        "every glyph sits on one baseline: {ys:?}"
    );
}

#[cfg(feature = "document")]
#[test]
fn an_fr_column_width_round_trips_through_a_document() {
    use hephaestus::document::{read_composition, write_composition, ReadContext, WriteOptions};
    use hephaestus::plot::table::ColumnWidth;
    let comp = || hephaestus::composition::grid(1, 1, vec![Patch::new("t").into()]);
    let source =
        PlotComposition::new(&comp()).with_table(two_col_table(&comp(), LONG).column_fr(1, 2.0));
    let bytes = write_composition(&source, &WriteOptions::new()).expect("a writable composition");
    let reloaded = read_composition(&bytes, &ReadContext::new()).expect("a readable document");
    let table = reloaded.table("t").expect("table survived");
    assert_eq!(
        table.columns()[1].width,
        Some(ColumnWidth::Fr(2.0)),
        "the fr weight travels"
    );
}

#[test]
fn no_vertical_rule_crosses_a_group_label_band() {
    use TableCellKind::*;
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut cells = vec![
        cell(StubHead, 0, 0, "Ticker"),
        cell(ColumnLabel, 0, 1, "Close"),
        cell(ColumnLabel, 0, 2, "Chg"),
    ];
    let groups = [
        ("Large cap", ["ACME", "BRWN"]),
        ("Mid cap", ["CRSN", "DLTA"]),
    ];
    let mut grid_row = 1u16;
    let mut body_row = 0usize;
    let mut tags = Vec::new();
    for (g, (label, rows)) in groups.iter().enumerate() {
        cells.push(cell(RowGroup, grid_row, 0, label).span(1, 3));
        tags.push((grid_row, 2 * g as u32 + 1));
        grid_row += 1;
        for r in rows {
            tags.push((grid_row, 2 * g as u32 + 2));
            cells.push(cell(Stub { row: body_row }, grid_row, 0, r));
            cells.push(cell(Body { row: body_row }, grid_row, 1, "1.0"));
            cells.push(cell(Body { row: body_row }, grid_row, 2, "2.0"));
            grid_row += 1;
            body_row += 1;
        }
    }
    // A summary and grand summary run: their rules cross the stub
    // separator below the group labels, which must not extend the
    // separator into the label bands above.
    cells.push(cell(Summary { row: 0 }, grid_row, 0, "All"));
    cells.push(cell(Summary { row: 0 }, grid_row, 1, "3"));
    cells.push(cell(Summary { row: 0 }, grid_row, 2, "4"));
    grid_row += 1;
    cells.push(cell(GrandSummary { row: 0 }, grid_row, 0, "Overall"));
    cells.push(cell(GrandSummary { row: 0 }, grid_row, 1, "5"));
    cells.push(cell(GrandSummary { row: 0 }, grid_row, 2, "6"));
    let mut table = Table::new(&comp(), "summary").cells(cells).stub_column(0);
    for (row, tag) in tags {
        table = table.row_group(row as usize, tag);
    }
    let mut view = PlotComposition::new(&comp()).with_table(table);
    gt_table(&mut view);
    let ops = draw_calls(&mut view, 500, 300);
    // No vertical rule spans a group label's row: the stub separator
    // stops at the band's edges.
    let mut label_ys = glyph_ys(&ops, "table_row_group");
    label_ys.dedup();
    assert_eq!(label_ys.len(), 2, "two group labels");
    let segments = stroke_segments(&ops);
    let verticals: Vec<_> = segments
        .iter()
        .filter(|(bb, _, _, part)| part == "table_rule" && bb.width() == 0.0)
        .collect();
    assert!(!verticals.is_empty(), "the stub separator draws");
    for y in &label_ys {
        for (bb, _, _, _) in &verticals {
            assert!(
                bb.y1 <= y + 1.0 || bb.y0 >= y - 1.0,
                "a vertical rule crosses a group label band: {bb:?} vs label at y {y}"
            );
        }
    }
}

#[test]
fn text_slots_and_column_labels_read_and_write() {
    let comp = || beside(Patch::new("summary"), Patch::new("spare"));
    let mut table = Table::new(&comp(), "summary")
        .cells(fixture())
        .stub_column(0);

    assert_eq!(
        table.slot_text(TableTextSlot::Title),
        Some("Ticker summary")
    );
    assert_eq!(
        table.slot_text(TableTextSlot::Caption),
        Some("Source: simulated")
    );
    assert_eq!(table.slot_text(TableTextSlot::Footnote), None);
    assert_eq!(table.slot_text(TableTextSlot::StubHead), Some("Ticker"));
    assert_eq!(
        table.column_labels(),
        vec![(1, "Close"), (2, "Change"), (3, "Volume")]
    );
    assert_eq!(table.spanner_labels(), vec![(1, "Session")]);

    assert!(table.set_slot_text(TableTextSlot::Title, "Edited"));
    assert!(table.set_slot_text(TableTextSlot::StubHead, "Symbol"));
    assert!(!table.set_slot_text(TableTextSlot::Footnote, "n/a"));
    assert!(table.set_column_label(2, "Δ day"));
    assert!(!table.set_column_label(9, "n/a"));
    assert!(table.set_spanner(1, "Trading session"));
    assert!(!table.set_spanner(9, "n/a"));

    assert_eq!(table.slot_text(TableTextSlot::Title), Some("Edited"));
    assert_eq!(table.slot_text(TableTextSlot::StubHead), Some("Symbol"));
    assert_eq!(
        table.column_labels(),
        vec![(1, "Close"), (2, "Δ day"), (3, "Volume")]
    );
    assert_eq!(table.spanner_labels(), vec![(1, "Trading session")]);
}

#[test]
fn column_labels_carry_their_grid_column_as_pick_item() {
    let mut comp = build();
    let mut scene = RecordingScene::new();
    comp.render(&mut scene, Size::new(700.0, 400.0), 96.0);

    // Every glyph run drawn inside a column-label part scope carries an
    // item scope with the cell's grid column — the address an in-place
    // label editor edits by.
    let mut seen = Vec::new();
    for (i, op) in scene.ops.iter().enumerate() {
        if !matches!(op, Op::DrawGlyphs(_)) {
            continue;
        }
        let stack = scene.scope_at(i);
        let is_label = stack.iter().any(|s| {
            s.kind() == "part"
                && matches!(s.name(), Some("table_column_label") | Some("table_spanner"))
        });
        if is_label {
            let part = stack
                .iter()
                .find(|s| s.kind() == "part")
                .and_then(|s| s.name());
            let item = stack
                .iter()
                .find(|s| s.kind() == "item")
                .and_then(|s| s.index());
            seen.push((part, item));
        }
    }
    // Draw order: the spanner (col 1), then the three column labels.
    assert_eq!(
        seen,
        vec![
            (Some("table_spanner"), Some(1)),
            (Some("table_column_label"), Some(1)),
            (Some("table_column_label"), Some(2)),
            (Some("table_column_label"), Some(3)),
        ]
    );
}

#[test]
fn a_cell_text_element_angle_rotates_the_cell_text() {
    use hephaestus::plot::theme::{Rotation, TextElement};

    // Flat baseline: no glyph run carries a transform.
    let flat = {
        let mut comp = build();
        let mut scene = RecordingScene::new();
        comp.render(&mut scene, Size::new(700.0, 400.0), 96.0);
        let flat_h = comp.natural_size(96.0).height;
        let transformed = scene
            .ops
            .iter()
            .filter(|op| matches!(op, Op::DrawGlyphs(run) if run.transform != hephaestus::geometry::Affine::IDENTITY))
            .count();
        (flat_h, transformed)
    };

    let mut comp = build();
    comp.update_theme(|theme| {
        theme.table.heading.column_label.text = Element::Set(TextElement {
            angle: Some(Rotation::Degrees(90.0)),
            ..TextElement::default()
        });
    });
    let mut scene = RecordingScene::new();
    comp.render(&mut scene, Size::new(700.0, 400.0), 96.0);

    // Exactly the three column labels draw rotated; everything else
    // stays flat.
    let mut rotated_labels = 0;
    let mut rotated_other = 0;
    for (i, op) in scene.ops.iter().enumerate() {
        let Op::DrawGlyphs(run) = op else {
            continue;
        };
        if run.transform == hephaestus::geometry::Affine::IDENTITY {
            continue;
        }
        let is_label = scene
            .scope_at(i)
            .iter()
            .any(|s| s.kind() == "part" && s.name() == Some("table_column_label"));
        if is_label {
            rotated_labels += 1;
        } else {
            rotated_other += 1;
        }
    }
    assert_eq!(rotated_labels, 3, "the three column labels draw rotated");
    assert_eq!(rotated_other, 0, "nothing else picks up the angle");
    assert_eq!(flat.1, 0, "flat cells draw untransformed");

    // A quarter-turned label reserves the rotated bounding box: the
    // header band grows from the font's line height to the labels'
    // natural width, and the table's natural height grows with it.
    let rotated_h = comp.natural_size(96.0).height;
    assert!(
        rotated_h > flat.0 + 20.0,
        "rotated labels reserve their rotated extent (flat {:.1} → rotated {:.1})",
        flat.0,
        rotated_h
    );
}
