//! Render-path integration tests for theme consumption.
//!
//! These exercise the full orchestrator → chrome → scene pipeline,
//! capturing draw ops into [`RecordingScene`] and asserting the
//! theme's resolved values end up in the emitted brushes / strokes
//! / shapes. Differ from the per-module unit tests under
//! `src/plot/chrome/` in that the *orchestrator* drives the render —
//! so the theme cascade, per-plot override merge, palette resolution,
//! and `Element::Blank` short-circuits are all in scope.

use hephaestus::brush::Brush;
use hephaestus::color::{rgb, Color};
use hephaestus::composition::{beside, Composition, Patch};
use hephaestus::geometry::Size;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::theme::{
    Element, Length, Palette, PlotTheme, PlotThemePart, RectElement, RectElementPart, Theme,
    ThemeColor, ThemePart,
};
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::recording::{Op, RecordingScene};

// ─── Helpers ────────────────────────────────────────────────────────────────

const W: f64 = 400.0;
const H: f64 = 300.0;
const DPI: f64 = 96.0;

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn solid_color(brush: &Brush) -> Option<Color> {
    match brush {
        Brush::Solid(c) => Some(*c),
        _ => None,
    }
}

fn color_eq(actual: Color, expected: Color, eps: f32) -> bool {
    let [r1, g1, b1, a1] = actual.components;
    let [r2, g2, b2, a2] = expected.components;
    approx_eq(r1, r2, eps)
        && approx_eq(g1, g2, eps)
        && approx_eq(b1, b2, eps)
        && approx_eq(a1, a2, eps)
}

fn any_fill_with_color(ops: &[Op], target: Color, eps: f32) -> bool {
    ops.iter().any(|op| match op {
        Op::Fill { brush, .. } => solid_color(brush)
            .map(|c| color_eq(c, target, eps))
            .unwrap_or(false),
        _ => false,
    })
}

fn any_stroke_with_color(ops: &[Op], target: Color, eps: f32) -> bool {
    ops.iter().any(|op| match op {
        Op::Stroke { brush, .. } => solid_color(brush)
            .map(|c| color_eq(c, target, eps))
            .unwrap_or(false),
        _ => false,
    })
}

/// Build a single-plot composition with a point geom bound to x / y,
/// scales 0..1 on both, and a bottom + left axis. Returns the
/// orchestrator ready for `render`. Caller installs the theme.
fn single_plot_view(theme: Theme) -> (PlotComposition, RecordingScene) {
    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0));
    let dummy_template: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy_template, "p")
        .bind("x", "x")
        .bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.25_f64, 0.5, 0.75])
            .set("y", vec![0.25_f64, 0.5, 0.75])
            .build(),
    );
    p.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    p.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)));
    view.attach_plot(p);
    let scene = RecordingScene::default();
    (view, scene)
}

fn render_view(view: &mut PlotComposition, scene: &mut RecordingScene) {
    view.render(scene, Size::new(W, H), DPI);
}

fn solid_red_panel_theme() -> Theme {
    Theme {
        plot: PlotTheme {
            panel_background: Element::Set(RectElement {
                fill: Some(ThemeColor::Fixed(rgb(1.0, 0.0, 0.0))),
                color: None,
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            ..PlotTheme::default()
        },
        ..Theme::default()
    }
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[test]
fn default_theme_background_uses_paper() {
    // Default theme's background is `Paper` (white at the new
    // ggplot2-style defaults). The orchestrator's phase-1 patch
    // background pass must emit a white fill.
    let theme = Theme::default();
    let paper = theme.palette.paper;
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_fill_with_color(&scene.ops, paper, 1e-4),
        "expected a fill in palette.paper (white) for the plot background"
    );
}

#[test]
fn default_theme_panel_background_uses_grey92() {
    // Panel background = mix(Paper, Ink, 0.08) = grey92 at the
    // light palette default. The phase-2 panel chrome pass must
    // emit this fill.
    let theme = Theme::default();
    let expected =
        ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08).resolve(&theme.palette);
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_fill_with_color(&scene.ops, expected, 1e-4),
        "expected the panel background to be drawn in grey92"
    );
}

#[test]
fn default_theme_draws_no_panel_outline_stroke() {
    // The default `panel_background` states `linewidth_pt = Abs(0)` —
    // no panel-outline stroke.
    // Any strokes present must come from grids / ticks / axis
    // chrome, not from the panel rect's edge. The test asserts no
    // black 1pt stroke is emitted (the prior pre-theme look).
    let theme = Theme::default();
    let ink = theme.palette.ink;
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    let any_ink_1pt = scene.ops.iter().any(|op| match op {
        Op::Stroke { brush, stroke, .. } => {
            let one_px = (DPI / 72.0) as f32;
            solid_color(brush)
                .map(|c| color_eq(c, ink, 1e-4))
                .unwrap_or(false)
                && approx_eq(stroke.width as f32, one_px, 0.5)
        }
        _ => false,
    });
    assert!(
        !any_ink_1pt,
        "a zero-width panel background must not emit an ink 1pt stroke around the panel"
    );
}

#[test]
fn default_theme_grids_stroke_in_paper() {
    // Major + minor grids both default to `Paper` (white on the
    // light theme). The grid pass must emit at least one stroke in
    // that colour.
    let theme = Theme::default();
    let paper = theme.palette.paper;
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_stroke_with_color(&scene.ops, paper, 1e-4),
        "expected grid lines drawn in palette.paper (white)"
    );
}

#[test]
fn root_line_color_reaches_grids() {
    // `theme.line` is the terminal parent of every line cascade: a
    // root line colour set on a theme whose grid slot leaves `color`
    // unset recolours the grid lines.
    let mut theme = Theme::default();
    let red = Color::from_rgba8(0xff, 0, 0, 255);
    theme.line.color = Some(ThemeColor::Fixed(red));
    theme.plot.panel_grid_major.all = Element::Set(hephaestus::plot::theme::LineElement {
        // Width set, colour deliberately unset — the root supplies it.
        linewidth_pt: Some(Length::Abs(1.0)),
        ..hephaestus::plot::theme::LineElement::default()
    });
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_stroke_with_color(&scene.ops, red, 1e-4),
        "expected grid lines drawn in the root line colour"
    );
}

#[test]
fn default_axis_baseline_blank_emits_no_baseline_stroke() {
    // `axis_concrete_defaults().line = Element::Blank` — the axis
    // baseline must not be stroked. With the panel border also
    // Blank, the only ink-coloured strokes left in the scene would
    // be tick marks (grey20). A grey20 stroke is fine; a baseline
    // would be ink (grey0).
    let theme = Theme::default();
    let ink = theme.palette.ink;
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    let ink_strokes = scene
        .ops
        .iter()
        .filter(|op| match op {
            Op::Stroke { brush, .. } => solid_color(brush)
                .map(|c| color_eq(c, ink, 1e-4))
                .unwrap_or(false),
            _ => false,
        })
        .count();
    assert_eq!(
        ink_strokes, 0,
        "expected zero pure-ink strokes — axis baseline + panel border are both Blank"
    );
}

#[test]
fn default_axis_ticks_stroke_in_grey20() {
    // axis_concrete_defaults().ticks = grey20 = mix(Paper, Ink, 0.8).
    let theme = Theme::default();
    let grey20 = ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.8).resolve(&theme.palette);
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_stroke_with_color(&scene.ops, grey20, 1e-4),
        "expected axis ticks drawn in grey20"
    );
}

#[test]
fn theme_override_replaces_panel_background_fill() {
    // A per-plot ThemePart override on panel_background must win
    // over the composition's theme. Render with a red override and
    // assert a red fill is emitted.
    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(Theme::default())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0));
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let red = rgb(1.0, 0.0, 0.0);
    let mut p = Plot::new(&dummy, "p")
        .bind("x", "x")
        .bind("y", "y")
        .theme_override(ThemePart {
            plot: Some(PlotThemePart {
                panel_background: Some(Element::Set(RectElementPart {
                    value: RectElement {
                        fill: Some(ThemeColor::Fixed(red)),
                        color: None,
                        linewidth_pt: Some(Length::Abs(0.0)),
                        ..RectElement::default()
                    },
                    clears: Vec::new(),
                })),
                ..PlotThemePart::default()
            }),
            ..ThemePart::default()
        });
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .build(),
    );
    view.attach_plot(p);

    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);

    assert!(
        any_fill_with_color(&scene.ops, red, 1e-4),
        "theme_override on panel_background must override the composition theme"
    );
}

#[test]
fn theme_invert_swaps_paper_and_ink_in_render() {
    // `Theme::default().invert()` swaps paper ↔ ink. The plot
    // background, which references `Paper`, must render in what
    // *was* ink (black) after inversion.
    let theme = Theme::default().invert();
    let inverted_paper = theme.palette.paper; // = was-ink = black
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_fill_with_color(&scene.ops, inverted_paper, 1e-4),
        "plot background must follow the inverted palette anchor"
    );
}

#[test]
fn custom_palette_propagates_through_theme_anchors() {
    // Swap the palette wholesale via `with_palette`. Every
    // ThemeColor reference (Paper / Ink / Mix) resolves against
    // the new anchors at draw time — no theme element gets stuck
    // on a stale resolved colour.
    let palette = Palette::new(
        rgb(0.10, 0.20, 0.40), // paper — deep blue
        rgb(0.95, 0.95, 0.90), // ink — bone white
        rgb(0.95, 0.65, 0.20), // accent — amber
    );
    let theme = Theme::default().with_palette(palette);
    let paper = theme.palette.paper;
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        any_fill_with_color(&scene.ops, paper, 1e-4),
        "plot background must use the swapped paper colour"
    );
}

#[test]
fn solid_panel_override_renders_as_one_fill() {
    // Verifies the panel rect actually receives the fill and the
    // border is suppressed (linewidth = 0) — sanity check on the
    // helper used by other tests.
    let theme = solid_red_panel_theme();
    let red = rgb(1.0, 0.0, 0.0);
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);

    let red_fills = scene
        .ops
        .iter()
        .filter(|op| match op {
            Op::Fill { brush, .. } => solid_color(brush)
                .map(|c| color_eq(c, red, 1e-4))
                .unwrap_or(false),
            _ => false,
        })
        .count();
    assert!(
        red_fills >= 1,
        "expected at least one red panel fill, found {red_fills}"
    );
    // No red strokes since linewidth_pt = 0.
    assert!(
        !any_stroke_with_color(&scene.ops, red, 1e-4),
        "linewidth_pt = 0 must suppress the red border stroke"
    );
}

#[test]
fn strip_text_blank_suppresses_whole_strip() {
    // `theme.plot.strip_text = Sided::all_blank` → no strip emission
    // even when `Plot::strip` installs a label. The theme is the
    // gate; an installed label without resolved text element is a
    // no-op.
    // Pick a contrasting fixed colour for the strip background so
    // we can spot it cleanly if it leaks through.
    let strip_bg_color = rgb(0.9, 0.2, 0.2);
    let theme = Theme {
        plot: PlotTheme {
            strip_text: hephaestus::plot::theme::Sided {
                all: Element::Blank,
                by_channel: [Element::Inherit, Element::Inherit],
                by_channel_side: [
                    [Element::Inherit, Element::Inherit],
                    [Element::Inherit, Element::Inherit],
                ],
            },
            strip_background: hephaestus::plot::theme::Sided::new(RectElement {
                fill: Some(ThemeColor::Fixed(strip_bg_color)),
                color: None,
                linewidth_pt: Some(Length::Abs(0.0)),
                ..RectElement::default()
            }),
            ..PlotTheme::default()
        },
        ..Theme::default()
    };

    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0));
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy, "p")
        .bind("x", "x")
        .bind("y", "y")
        .strip(AxisSide::Top, "Facet")
        .strip(AxisSide::Right, "Group");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .build(),
    );
    view.attach_plot(p);

    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);

    assert!(
        !any_fill_with_color(&scene.ops, strip_bg_color, 1e-4),
        "strip_text = Blank must suppress the strip background even when a label is installed"
    );
}

#[test]
fn legend_key_frame_uses_theme_swatch_color() {
    // theme.plot.legend.key.frame defaults to a grey92 swatch — a
    // legend with a discrete key body must emit one fill per row
    // in that colour. Use `Theme::default()` and inspect.
    use hephaestus::plot::chrome::legend::{Legend, LegendKeySpec};
    use hephaestus::scales::value::Value;
    use std::sync::Arc;

    let theme = Theme::default();
    let grey92 = ThemeColor::mix(ThemeColor::Paper, ThemeColor::Ink, 0.08).resolve(&theme.palette);

    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .add_scale(
            "cat",
            scale::discrete([Value::String(Arc::from("a")), Value::String(Arc::from("b"))])
                .range_colors([rgb(1.0, 0.0, 0.0), rgb(0.0, 1.0, 0.0)]),
        );
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy, "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .build(),
    );
    p.add_legend(Legend::new("cat").key(LegendKeySpec::rect().scaled("fill", "cat")));
    view.attach_plot(p);

    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);

    // Two breaks → at least two swatch-background fills.
    let swatch_fills = scene
        .ops
        .iter()
        .filter(|op| match op {
            Op::Fill { brush, .. } => solid_color(brush)
                .map(|c| color_eq(c, grey92, 1e-4))
                .unwrap_or(false),
            _ => false,
        })
        .count();
    assert!(
        swatch_fills >= 2,
        "expected at least 2 grey92 swatch fills (one per legend key), found {swatch_fills}"
    );
}

#[test]
fn locale_default_renders_decimal_point() {
    // Default locale is `Locale::EN_US` → decimal point.
    let s = scale::continuous(0.0..=1.0);
    let breaks = s.breaks(hephaestus::scales::DEFAULT_BREAK_COUNT);
    let labels: Vec<String> = breaks.iter().map(|v| s.format(v)).collect();
    assert!(
        !labels.iter().any(|l| l.contains(',')),
        "EN_US labels must not contain decimal commas; got {labels:?}"
    );
}

#[test]
fn a_label_spec_template_formats_axis_labels() {
    // Custom tick labels are a `LabelSpec`: plain data, re-rendered
    // against whatever break set the scale currently produces.
    let mut spec = hephaestus::plot::LabelSpec::new();
    spec.set_template("{:num %.1f}");
    let s = scale::continuous(0.0..=1.0).with_labels(spec);
    assert_eq!(s.format(&hephaestus::scales::Value::Number(0.5)), "0.5");
}

// ─── Chrome text outlines ───────────────────────────────────────────────────

/// Count glyph runs emitted as a stroke pass (`style: Some(_)`) whose
/// brush is `target` — i.e. themed text outlines actually reaching the
/// scene.
fn stroked_glyph_runs_with_color(ops: &[Op], target: Color, eps: f32) -> usize {
    ops.iter()
        .filter(|op| match op {
            Op::DrawGlyphs(g) => {
                g.style.is_some()
                    && solid_color(&g.brush)
                        .map(|c| color_eq(c, target, eps))
                        .unwrap_or(false)
            }
            _ => false,
        })
        .count()
}

fn any_stroked_glyph_run(ops: &[Op]) -> bool {
    ops.iter()
        .any(|op| matches!(op, Op::DrawGlyphs(g) if g.style.is_some()))
}

/// A `TextElement` carrying a blue outline, for asserting the themed
/// stroke reaches the scene.
fn outlined_text(color: Color) -> hephaestus::plot::theme::TextElement {
    hephaestus::plot::theme::TextElement {
        text_stroke: Some(ThemeColor::Fixed(color)),
        text_linewidth_pt: Some(Length::Abs(1.5)),
        ..hephaestus::plot::theme::TextElement::default()
    }
}

#[test]
fn default_theme_emits_no_stroked_glyph_runs() {
    // Guards the `text_concrete_defaults().text_stroke == None`
    // decision: no theme field set means no halo anywhere.
    let (mut view, mut scene) = single_plot_view(Theme::default());
    render_view(&mut view, &mut scene);
    assert!(
        !any_stroked_glyph_run(&scene.ops),
        "default theme must not outline any chrome text"
    );
}

#[test]
fn axis_text_outline_reaches_the_scene() {
    let blue = rgb(0.0, 0.0, 1.0);
    let mut theme = Theme::default();
    theme.plot.axis.all.text = Element::Set(outlined_text(blue));
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);
    assert!(
        stroked_glyph_runs_with_color(&scene.ops, blue, 1e-4) > 0,
        "themed axis tick-label outline should emit stroked glyph runs"
    );
}

#[test]
fn axis_title_outline_reaches_the_scene() {
    let blue = rgb(0.0, 0.0, 1.0);
    let mut theme = Theme::default();
    theme.plot.axis.all.title = Element::Set(outlined_text(blue));
    // Titles only draw when set; the left title also exercises the
    // rotated branch of `draw_axis_title`.
    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0));
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy, "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .build(),
    );
    p.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("X"));
    p.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)).title("Y"));
    view.attach_plot(p);
    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);
    assert!(
        stroked_glyph_runs_with_color(&scene.ops, blue, 1e-4) > 0,
        "themed axis-title outline should emit stroked glyph runs"
    );
}

#[test]
fn plot_title_outline_reaches_the_scene() {
    let blue = rgb(0.0, 0.0, 1.0);
    let theme = Theme {
        title: Element::Set(outlined_text(blue)),
        ..Theme::default()
    };
    let (mut view, mut scene) = single_plot_view(theme);
    view.update_plot("p", |p| p.set_title("Outlined title"));
    render_view(&mut view, &mut scene);
    assert!(
        stroked_glyph_runs_with_color(&scene.ops, blue, 1e-4) > 0,
        "themed plot-title outline should emit stroked glyph runs"
    );
}

#[test]
fn legend_title_outline_reaches_the_scene() {
    use hephaestus::plot::chrome::legend::{Legend, LegendKeySpec};
    use hephaestus::scales::value::Value;
    use std::sync::Arc;

    let blue = rgb(0.0, 0.0, 1.0);
    let mut theme = Theme::default();
    theme.plot.legend.title = Element::Set(outlined_text(blue));

    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .add_scale(
            "cat",
            scale::discrete([Value::String(Arc::from("a")), Value::String(Arc::from("b"))])
                .range_colors([rgb(1.0, 0.0, 0.0), rgb(0.0, 1.0, 0.0)]),
        );
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy, "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .build(),
    );
    p.add_legend(
        Legend::new("cat")
            .title("Category")
            .key(LegendKeySpec::rect().scaled("fill", "cat")),
    );
    view.attach_plot(p);
    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);
    assert!(
        stroked_glyph_runs_with_color(&scene.ops, blue, 1e-4) > 0,
        "themed legend-title outline should emit stroked glyph runs"
    );
}

#[test]
fn polar_axis_title_outline_reaches_the_scene() {
    // The polar titles build their glyph runs by hand (text-on-path,
    // one run per glyph), so they are the only outline path that does
    // not go through `draw_text_outline`.
    use hephaestus::plot::chrome::axis::PolarRing;
    use hephaestus::plot::projection::{PolarProjection, Projection};

    let blue = rgb(0.0, 0.0, 1.0);
    let mut theme = Theme::default();
    theme.plot.axis.all.title = Element::Set(outlined_text(blue));

    let template = beside(Patch::new("p"), Patch::new("__pad"));
    let mut view = PlotComposition::new(&template)
        .theme(theme)
        .add_scale("theta", scale::continuous(0.0..=1.0))
        .add_scale("r", scale::continuous(0.0..=1.0));
    let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&dummy, "p")
        .bind("x", "theta")
        .bind("y", "r")
        .projection(Projection::Polar(PolarProjection::full_circle()));
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.25_f64, 0.75])
            .set("y", vec![0.5_f64, 0.9])
            .build(),
    );
    p.add_axis(Axis::rail("theta", AxisPlacement::PolarAngular(PolarRing::Outer)).title("Theta"));
    p.add_axis(Axis::rail("r", AxisPlacement::PolarRadius { theta_frac: 0.0 }).title("Radius"));
    view.attach_plot(p);
    let mut scene = RecordingScene::default();
    render_view(&mut view, &mut scene);
    assert!(
        stroked_glyph_runs_with_color(&scene.ops, blue, 1e-4) > 0,
        "themed polar axis-title outline should emit stroked glyph runs"
    );
}

/// Blanked polar angular text must draw no tick labels — and must
/// not fall back to an unstyled ink. Counts glyph runs recorded
/// inside `axis_tick_label` scopes.
#[test]
fn blanked_polar_angular_text_draws_no_tick_labels() {
    use hephaestus::plot::chrome::axis::PolarRing;
    use hephaestus::plot::projection::{PolarProjection, Projection};

    let build = |blank: bool| {
        let mut theme = Theme::default();
        if blank {
            theme.plot.axis.all.text = Element::Blank;
        }
        let template = beside(Patch::new("p"), Patch::new("__pad"));
        let mut view = PlotComposition::new(&template)
            .theme(theme)
            .add_scale("theta", scale::continuous(0.0..=1.0))
            .add_scale("r", scale::continuous(0.0..=1.0));
        let dummy: Composition = beside(Patch::new("p"), Patch::new("__pad"));
        let mut p = Plot::new(&dummy, "p")
            .bind("x", "theta")
            .bind("y", "r")
            .projection(Projection::Polar(PolarProjection::full_circle()));
        p.add_geom(
            PointGeom::builder()
                .set("x", vec![0.25_f64, 0.75])
                .set("y", vec![0.5_f64, 0.9])
                .build(),
        );
        p.add_axis(Axis::rail(
            "theta",
            AxisPlacement::PolarAngular(PolarRing::Outer),
        ));
        p.add_axis(Axis::rail(
            "r",
            AxisPlacement::PolarRadius { theta_frac: 0.0 },
        ));
        view.attach_plot(p);
        let mut scene = RecordingScene::default();
        render_view(&mut view, &mut scene);
        // Glyph runs whose scope stack names the tick-label part.
        let mut runs = 0usize;
        for (i, op) in scene.ops.iter().enumerate() {
            if matches!(op, Op::DrawGlyphs(_))
                && scene
                    .scope_at(i)
                    .iter()
                    .any(|s| s.kind() == "part" && s.name() == Some("axis_tick_label"))
            {
                runs += 1;
            }
        }
        runs
    };
    assert!(build(false) > 0, "the default theme draws angular labels");
    assert_eq!(build(true), 0, "blanked angular text draws no labels");
}

#[test]
fn per_side_panel_border_draws_only_the_set_sides() {
    // A panel border with only top (2pt) and bottom (4pt) set draws
    // exactly two horizontal chains at those widths.
    let theme = Theme {
        plot: PlotTheme {
            panel_border: Element::Set(RectElement {
                color: Some(ThemeColor::Ink),
                border_widths_pt: Some([
                    Some(Length::Abs(2.0)),
                    None,
                    Some(Length::Abs(4.0)),
                    None,
                ]),
                ..RectElement::default()
            }),
            ..PlotTheme::default()
        },
        ..Theme::default()
    };
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);

    let panel_strokes: Vec<f64> = scene
        .ops
        .iter()
        .enumerate()
        .filter(|(i, op)| {
            matches!(op, Op::Stroke { .. })
                && scene
                    .scope_at(*i)
                    .iter()
                    .any(|s| s.name() == Some("panel_outline"))
        })
        .filter_map(|(_, op)| match op {
            Op::Stroke { stroke, path, .. } => {
                let bb = hephaestus::path::bounding_box(path);
                (bb.height() == 0.0).then_some(stroke.width)
            }
            _ => None,
        })
        .collect();
    let pt = DPI / 72.0;
    assert_eq!(panel_strokes.len(), 2, "top and bottom chains only");
    assert!(panel_strokes.iter().any(|&w| (w - 2.0 * pt).abs() < 1e-9));
    assert!(panel_strokes.iter().any(|&w| (w - 4.0 * pt).abs() < 1e-9));
}

#[test]
fn per_side_panel_border_colors_group_into_same_style_chains() {
    // Top red, right and bottom blue, left unset: two strokes — one
    // red top chain and one blue chain running right → bottom, with
    // the styles differing only in color.
    let red = rgb(1.0, 0.0, 0.0);
    let blue = rgb(0.0, 0.0, 1.0);
    let theme = Theme {
        plot: PlotTheme {
            panel_border: Element::Set(RectElement {
                linewidth_pt: Some(Length::Abs(1.5)),
                border_widths_pt: Some([None, None, None, Some(Length::Abs(0.0))]),
                border_colors: Some([
                    Some(ThemeColor::Fixed(red)),
                    Some(ThemeColor::Fixed(blue)),
                    Some(ThemeColor::Fixed(blue)),
                    None,
                ]),
                ..RectElement::default()
            }),
            ..PlotTheme::default()
        },
        ..Theme::default()
    };
    let (mut view, mut scene) = single_plot_view(theme);
    render_view(&mut view, &mut scene);

    let mut colors: Vec<hephaestus::color::Color> = scene
        .ops
        .iter()
        .enumerate()
        .filter(|(i, op)| {
            matches!(op, Op::Stroke { .. })
                && scene
                    .scope_at(*i)
                    .iter()
                    .any(|s| s.name() == Some("panel_outline"))
        })
        .filter_map(|(_, op)| match op {
            Op::Stroke {
                brush: hephaestus::brush::Brush::Solid(c),
                ..
            } => Some(*c),
            _ => None,
        })
        .collect();
    colors.sort_by_key(|c| c.to_rgba8().to_u32());
    assert_eq!(colors, vec![red, blue], "one chain per style");
}
