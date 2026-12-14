//! A markdown-shaped table with a rowspanned cell, sized to its content:
//! with `theme.text.markdown = true`, the composition's natural size
//! fits every column — the rowspanned cell's included — to the text it
//! holds rather than stretching any of them to fill the patch.
use hephaestus::backend::svg::{encode_svg, write_svg, SvgConfig, SvgScene};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::plot::theme::Theme;
use hephaestus::plot::{PlotComposition, Table, TableCell, TableCellKind};

fn table(composition: &hephaestus::composition::Composition, patch: &str) -> Table {
    use TableCellKind::*;
    let cell = |kind, row, col, text: &str| TableCell::new(kind, row, col, text);
    Table::new(composition, patch)
        .cells(vec![
            cell(ColumnLabel, 0, 0, ""),
            cell(ColumnLabel, 0, 1, "y"),
            cell(Stub { row: 0 }, 1, 0, "a").span(2, 1),
            cell(Body { row: 0 }, 1, 1, "10.5"),
            cell(Body { row: 1 }, 2, 1, "20.25"),
            cell(Stub { row: 2 }, 3, 0, "b").span(2, 1),
            cell(Body { row: 2 }, 3, 1, "30"),
            cell(Body { row: 3 }, 4, 1, "41.75"),
        ])
        .stub_column(0)
}

fn second_column_x(svg: &str) -> f64 {
    let el = svg
        .split("<text")
        .find(|el| el.contains(">y<"))
        .expect("no y header");
    for needle in ["transform=\"translate(", "<tspan x=\""] {
        if let Some(rest) = el.split(needle).nth(1) {
            return rest
                .split([' ', '"'])
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(f64::NAN);
        }
    }
    f64::NAN
}

fn main() {
    let comp = || beside(Patch::new("plain"), Patch::new("markdown"));
    let mut plain = PlotComposition::new(&comp()).with_table(table(&comp(), "plain"));
    let mut theme = Theme::default();
    theme.text.markdown = Some(true);
    let mut markdown = PlotComposition::new(&comp())
        .theme(theme)
        .with_table(table(&comp(), "markdown"));
    let size = Size::new(800.0, 200.0);
    for (name, view) in [("plain", &mut plain), ("markdown", &mut markdown)] {
        let mut svg = SvgScene::with_config(size, 96.0, SvgConfig::new());
        view.render(&mut svg, size, 96.0);
        let out = encode_svg(&svg);
        println!(
            "{name}: the second column starts at x = {:.0} (its patch starts at 400)",
            second_column_x(&out)
        );
        write_svg(format!("examples/markdown_measure_{name}.svg"), &svg).unwrap();
    }

    // A drop-shadowed code block: a fenced block in a body cell, with
    // the sheet's `code_block` styled to a background plus a shadow.
    // The SVG keeps the shadow as a native `feDropShadow`; the PNG
    // rasterises it, for a look at the rendered effect.
    let mut theme = Theme::default();
    theme.text.markdown = Some(true);
    let sheet = std::sync::Arc::make_mut(&mut theme.rich_text);
    sheet.set(
        "code_block",
        hephaestus::text::rich::style::StyleDelta {
            background: Some(hephaestus::plot::theme::ThemeColor::named("panel")),
            filter: Some(agalma::filter::Filter::drop_shadow(
                agalma::pt(3.0),
                agalma::pt(4.0),
                agalma::pt(2.5),
                hephaestus::plot::theme::ThemeColor::alpha(
                    hephaestus::plot::theme::ThemeColor::Ink,
                    0.35,
                ),
            )),
            ..hephaestus::text::rich::style::StyleDelta::empty()
        },
    );
    // Inline spans, same field: `.censored` blurs a word away;
    // `.emph` glows its letters (a zero-offset drop shadow — the halo
    // beneath, the letters composited on top).
    sheet.set(
        "censored",
        hephaestus::text::rich::style::StyleDelta {
            filter: Some(agalma::filter::Filter::blur(agalma::pt(1.2))),
            ..hephaestus::text::rich::style::StyleDelta::empty()
        },
    );
    sheet.set(
        "emph",
        hephaestus::text::rich::style::StyleDelta {
            color: Some(hephaestus::plot::theme::ThemeColor::Accent),
            filter: Some(agalma::filter::Filter::drop_shadow(
                agalma::pt(0.0),
                agalma::pt(0.0),
                agalma::pt(1.5),
                hephaestus::plot::theme::ThemeColor::alpha(
                    hephaestus::plot::theme::ThemeColor::Accent,
                    0.6,
                ),
            )),
            ..hephaestus::text::rich::style::StyleDelta::empty()
        },
    );
    let shadowed_table = |composition: &hephaestus::composition::Composition, patch: &str| {
        use TableCellKind::*;
        let cell = |kind, row, col, text: &str| TableCell::new(kind, row, col, text);
        Table::new(composition, patch)
            .cells(vec![
                cell(ColumnLabel, 0, 0, "part"),
                cell(ColumnLabel, 0, 1, "note"),
                cell(Body { row: 0 }, 1, 0, "build"),
                cell(Body { row: 0 }, 1, 1, "run `cargo build` first"),
                cell(Body { row: 1 }, 2, 0, "check"),
                cell(
                    Body { row: 1 },
                    2,
                    1,
                    "then\n\n```\ncargo test --all\ncargo check --all-targets\n```",
                ),
                cell(Body { row: 2 }, 3, 0, "review"),
                cell(
                    Body { row: 2 },
                    3,
                    1,
                    "the {.censored secret} step is {.emph critical}",
                ),
            ])
            .stub_column(0)
    };
    let mut shadowed = PlotComposition::new(&comp())
        .theme(theme)
        .with_table(shadowed_table(&comp(), "markdown"));
    let mut svg = SvgScene::with_config(size, 96.0, SvgConfig::new());
    shadowed.render(&mut svg, size, 96.0);
    let out = encode_svg(&svg);
    println!(
        "shadowed: the SVG carries {} feDropShadow def(s)",
        out.matches("feDropShadow").count()
    );
    write_svg("examples/markdown_measure_shadowed.svg", &svg).unwrap();

    #[cfg(feature = "vello-hybrid")]
    {
        use hephaestus::Renderer;
        let mut renderer =
            hephaestus::backend::hybrid::HybridRenderer::new().expect("hybrid renderer init");
        shadowed.render(renderer.scene(), size, 96.0);
        let (w, h) = (size.width as u32, size.height as u32);
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        renderer
            .render_to_buffer(w, h, hephaestus::color::rgb8(255, 255, 255), &mut pixels)
            .expect("render");
        hephaestus::image::write_png(
            "examples/markdown_measure_shadowed.png",
            w,
            h,
            &pixels,
            hephaestus::image::PngCompression::Balanced,
            None,
        )
        .expect("write png");
        println!("shadowed: wrote examples/markdown_measure_shadowed.png");
    }
}
