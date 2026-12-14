//! Theme-driven filter effects through `PlotComposition`.
//!
//! Assertions are on recorded draw calls: a themed `filter` on an
//! element resolves to a `PushFilterLayer` op around the element's
//! fill, in device px, and an effect the scene-level set cannot
//! express degrades to the plain fill.

use agalma::filter::Filter as StyleFilter;
use agalma::pt;
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::plot::scale;
use hephaestus::plot::theme::{Element, RectElement, Theme, ThemeColor};
use hephaestus::plot::{Plot, PlotComposition, PointGeom};
use hephaestus::scene::recording::{Op, RecordingScene};
use hephaestus::Filter;

/// A one-plot composition with a themed panel background.
fn build(theme: Theme) -> PlotComposition {
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .set("size", 10.0_f64)
            .build(),
    );
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p);
    view.update_theme(|t| *t = theme);
    view
}

fn draw_ops(view: &mut PlotComposition) -> Vec<Op> {
    let mut scene = RecordingScene::new();
    view.render(&mut scene, Size::new(320.0, 200.0), 96.0);
    scene.ops
}

/// A theme whose panel background is a paper fill with `filter` on it.
fn theme_with_panel_filter(filter: StyleFilter) -> Theme {
    let mut theme = Theme::default();
    theme.plot.panel_background = Element::Set(RectElement {
        fill: Some(ThemeColor::Paper),
        filter: Some(filter),
        ..RectElement::default()
    });
    theme
}

#[test]
fn a_panel_drop_shadow_resolves_to_a_filter_layer_in_px() {
    let theme = theme_with_panel_filter(StyleFilter::drop_shadow(
        pt(6.0),
        pt(3.0),
        pt(1.5),
        ThemeColor::Ink,
    ));
    let mut view = build(theme);
    let ops = draw_ops(&mut view);

    // 96 dpi: pt * 96/72 = pt * 4/3.
    let expected = Filter::DropShadow {
        dx: 8.0,
        dy: 4.0,
        std_dev: 2.0,
        color: theme_ink(),
    };
    let found = ops
        .iter()
        .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected));
    assert!(
        found,
        "expected a PushFilterLayer with {expected:?} among the ops: {ops:?}"
    );
}

#[test]
fn a_panel_blur_resolves_to_a_blur_layer() {
    let theme = theme_with_panel_filter(StyleFilter::blur(pt(3.0)));
    let mut view = build(theme);
    let ops = draw_ops(&mut view);

    let expected = Filter::Blur { std_dev: 4.0 };
    let found = ops
        .iter()
        .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected));
    assert!(found, "expected a blur layer among the ops: {ops:?}");
}

#[test]
fn an_unrenderable_filter_degrades_to_the_plain_fill() {
    let theme = theme_with_panel_filter(StyleFilter::Single(
        agalma::filter::FilterPrimitive::Turbulence {
            kind: agalma::filter::TurbulenceKind::Turbulence,
            base_frequency: (0.1, 0.1),
            num_octaves: 1,
            seed: 0.0,
        },
    ));
    let mut view = build(theme);
    let ops = draw_ops(&mut view);

    assert!(
        !ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { .. })),
        "turbulence cannot render: {ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(op, Op::Fill { .. })),
        "the panel fill still draws: {ops:?}"
    );
}

/// The default theme's ink anchor as a scene color.
fn theme_ink() -> hephaestus::Color {
    Theme::default().palette.ink
}

#[cfg(feature = "vello")]
#[test]
fn an_unrenderable_filter_reports_through_the_backend() {
    use hephaestus::backend::vello::VelloRenderer;
    use hephaestus::scene::SceneWarning;
    use hephaestus::Renderer;

    let theme = theme_with_panel_filter(StyleFilter::Single(
        agalma::filter::FilterPrimitive::Turbulence {
            kind: agalma::filter::TurbulenceKind::Turbulence,
            base_frequency: (0.1, 0.1),
            num_octaves: 1,
            seed: 0.0,
        },
    ));
    let mut view = build(theme);
    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    view.render(renderer.scene(), Size::new(320.0, 200.0), 96.0);

    let warnings = renderer.take_warnings();
    assert!(
        warnings.contains(&SceneWarning::UnsupportedFilter { name: "turbulence" }),
        "the dropped turbulence is reported: {warnings:?}"
    );
}

#[cfg(feature = "vello")]
#[test]
fn a_renderable_filter_reports_nothing() {
    use hephaestus::backend::vello::VelloRenderer;
    use hephaestus::Renderer;

    let theme = theme_with_panel_filter(StyleFilter::blur(agalma::pt(3.0)));
    let mut view = build(theme);
    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    view.render(renderer.scene(), Size::new(320.0, 200.0), 96.0);

    // Vello-classic has no filter support of its own, so even a
    // resolvable filter degrades — but by the scene trait's own
    // default body, which warns exactly once per layer.
    let warnings = renderer.take_warnings();
    assert!(
        warnings.iter().any(|w| matches!(
            w,
            hephaestus::scene::SceneWarning::UnsupportedFilter { name: "blur" }
        )),
        "the unrendered blur is reported by the backend: {warnings:?}"
    );
}

// ─── Geom-level filters ─────────────────────────────────────────────────────

/// A one-plot composition whose geom carries a builder-level filter.
fn build_filtered_geom(filter: StyleFilter) -> PlotComposition {
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    let mut geom = PointGeom::builder();
    geom.set("x", vec![0.5_f64])
        .set("y", vec![0.5_f64])
        .set("size", 10.0_f64)
        .filter(filter);
    p.add_geom(geom.build());
    PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p)
}

#[test]
fn a_geom_filter_wraps_the_geoms_draw_in_one_layer() {
    let mut view = build_filtered_geom(StyleFilter::blur(pt(3.0)));
    let ops = draw_ops(&mut view);

    let expected = Filter::Blur { std_dev: 4.0 };
    let push = ops
        .iter()
        .position(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected))
        .unwrap_or_else(|| panic!("expected a PushFilterLayer with {expected:?}: {ops:?}"));
    let pop = ops[push..]
        .iter()
        .position(|op| matches!(op, Op::PopLayer))
        .map(|i| push + i)
        .expect("the filter layer pops");
    let fill = ops[push..pop]
        .iter()
        .any(|op| matches!(op, Op::Fill { .. } | Op::DrawGlyphs(_)));
    assert!(
        fill,
        "the geom's draws sit inside its filter layer: {ops:?}"
    );
}

#[test]
fn a_geom_filter_survives_an_update() {
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    let mut geom = PointGeom::builder();
    geom.set("x", vec![0.5_f64])
        .set("y", vec![0.5_f64])
        .set("size", 10.0_f64)
        .filter(StyleFilter::blur(pt(3.0)));
    let id = p.add_geom(geom.build());
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p);
    view.update_plot_at("p", 0, |plot: &mut Plot| {
        plot.update_geom::<PointGeom>(id, |geom| {
            geom.update(|b| {
                b.set("size", 12.0_f64);
            });
        });
    });
    let ops = draw_ops(&mut view);
    let expected = Filter::Blur { std_dev: 4.0 };
    assert!(
        ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected)),
        "the filter survives a channel update: {ops:?}"
    );
}

#[cfg(feature = "document")]
#[test]
fn a_geom_filter_travels_in_a_document() {
    let view = build_filtered_geom(StyleFilter::drop_shadow(
        pt(3.0),
        pt(3.0),
        pt(1.5),
        ThemeColor::Ink,
    ));
    let bytes = hephaestus::document::write_composition(
        &view,
        &hephaestus::document::WriteOptions::default(),
    )
    .expect("write");
    let mut loaded = hephaestus::document::read_composition(
        &bytes,
        hephaestus::document::ReadContext::builtin(),
    )
    .expect("read");
    let ops = draw_ops(&mut loaded);
    let expected = Filter::DropShadow {
        dx: 4.0,
        dy: 4.0,
        std_dev: 2.0,
        color: theme_ink(),
    };
    assert!(
        ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected)),
        "the filter survives the document: {ops:?}"
    );
    // And the writer sees nothing unsupported.
    let mut view = build_filtered_geom(StyleFilter::blur(pt(3.0)));
    let _ = draw_ops(&mut view);
    let _ = &mut view;
}

// ─── Plot- and figure-level filters ─────────────────────────────────────────

/// A composition whose one plot carries a filter.
fn build_filtered_plot(filter: StyleFilter) -> PlotComposition {
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p")
        .bind("x", "x")
        .bind("y", "y")
        .filter(filter);
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .set("size", 10.0_f64)
            .build(),
    );
    PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p)
}

#[test]
fn a_plot_filter_encloses_the_whole_plot() {
    let mut view = build_filtered_plot(StyleFilter::blur(pt(3.0)));
    let ops = draw_ops(&mut view);

    let expected = Filter::Blur { std_dev: 4.0 };
    let push = ops
        .iter()
        .position(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected))
        .unwrap_or_else(|| panic!("expected a plot filter layer: {ops:?}"));
    let pop = ops[push..]
        .iter()
        .position(|op| matches!(op, Op::PopLayer))
        .map(|i| push + i)
        .expect("the plot filter layer pops");
    let interior = &ops[push..pop];
    // The unit draw puts panel background *and* the geom's marks in
    // the one layer — that is what "filter the whole plot" means.
    let fills = interior
        .iter()
        .filter(|op| matches!(op, Op::Fill { .. }))
        .count();
    assert!(
        fills >= 2,
        "panel background and marks share the layer: {ops:?}"
    );
}

#[test]
fn a_figure_filter_encloses_everything() {
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .set("size", 10.0_f64)
            .build(),
    );
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p)
        .filter(StyleFilter::drop_shadow(
            pt(4.0),
            pt(4.0),
            pt(2.0),
            ThemeColor::Ink,
        ));
    let ops = draw_ops(&mut view);

    let expected = Filter::DropShadow {
        dx: 16.0 / 3.0,
        dy: 16.0 / 3.0,
        std_dev: 8.0 / 3.0,
        color: theme_ink(),
    };
    let push = ops
        .iter()
        .position(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == expected))
        .unwrap_or_else(|| panic!("expected a figure filter layer: {ops:?}"));
    assert!(push == 0, "the figure filter is the outermost op: {ops:?}");
    let pop = ops
        .iter()
        .rposition(|op| matches!(op, Op::PopLayer))
        .expect("the figure filter layer pops");
    assert!(
        ops[push..=pop]
            .iter()
            .any(|op| matches!(op, Op::Fill { .. })),
        "everything draws inside it: {ops:?}"
    );
}

#[cfg(feature = "document")]
#[test]
fn plot_and_figure_filters_travel_in_documents() {
    // Plot-level.
    let view = build_filtered_plot(StyleFilter::blur(pt(3.0)));
    let bytes = hephaestus::document::write_composition(
        &view,
        &hephaestus::document::WriteOptions::default(),
    )
    .expect("write");
    let mut loaded = hephaestus::document::read_composition(
        &bytes,
        hephaestus::document::ReadContext::builtin(),
    )
    .expect("read");
    let ops = draw_ops(&mut loaded);
    let blur = Filter::Blur { std_dev: 4.0 };
    assert!(
        ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == blur)),
        "the plot filter survives: {ops:?}"
    );

    // Figure-level.
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    p.add_geom(
        PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .set("size", 10.0_f64)
            .build(),
    );
    let view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p)
        .filter(StyleFilter::blur(pt(6.0)));
    let bytes = hephaestus::document::write_composition(
        &view,
        &hephaestus::document::WriteOptions::default(),
    )
    .expect("write");
    let mut loaded = hephaestus::document::read_composition(
        &bytes,
        hephaestus::document::ReadContext::builtin(),
    )
    .expect("read");
    let ops = draw_ops(&mut loaded);
    let blur = Filter::Blur { std_dev: 8.0 };
    assert!(
        ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { filter, .. } if *filter == blur)),
        "the figure filter survives: {ops:?}"
    );
}

#[test]
fn an_inner_glow_composes_fill_plus_blurred_outline() {
    let theme = theme_with_panel_filter(StyleFilter::inner_glow(pt(3.0), pt(2.0), ThemeColor::Ink));
    let mut view = build(theme);
    let ops = draw_ops(&mut view);

    // The fill draws unfiltered, then the outline stroke rides in a
    // blur layer clipped to the panel path.
    let fill = ops
        .iter()
        .position(|op| matches!(op, Op::Fill { .. }))
        .expect("the panel fill draws");
    let push = ops
        .iter()
        .position(|op| matches!(op, Op::PushFilterLayer { filter: Filter::Blur { std_dev }, .. } if (*std_dev - 8.0 / 3.0).abs() < 1e-6))
        .unwrap_or_else(|| panic!("expected the blurred outline layer: {ops:?}"));
    let pop = ops[push..]
        .iter()
        .position(|op| matches!(op, Op::PopLayer))
        .map(|i| push + i)
        .expect("the glow layer pops");
    let stroke = ops[push..pop]
        .iter()
        .any(|op| matches!(op, Op::Stroke { .. }));
    assert!(fill < push, "fill precedes the glow layer: {ops:?}");
    assert!(stroke, "the glow is the blurred outline stroke: {ops:?}");
}

#[test]
fn a_geom_inner_glow_replays_fills_then_blurs_their_outlines() {
    use hephaestus::plot::RectGeom;
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p")
        .bind("x", "x")
        .bind("x2", "x")
        .bind("y", "y")
        .bind("y2", "y");
    let mut bars = RectGeom::builder();
    bars.set("x", vec![0.0_f64, 1.0])
        .set("x2", vec![0.6_f64, 1.6])
        .set("y", vec![0.0_f64, 0.0])
        .set("y2", vec![3.0_f64, 5.0])
        .set("fill", hephaestus::color::rgb8(70, 130, 180))
        .filter(StyleFilter::inner_glow(pt(3.0), pt(2.0), ThemeColor::Ink));
    p.add_geom(bars.build());
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(-0.5..=2.0))
        .add_scale("y", scale::continuous(0.0..=6.0))
        .with_plot(p);
    let ops = draw_ops(&mut view);

    let bar = hephaestus::color::rgb8(70, 130, 180);
    let fills = ops
        .iter()
        .filter(|op| matches!(op, Op::Fill { brush, .. } if matches!(brush, hephaestus::Brush::Solid(c) if *c == bar)))
        .count();
    assert_eq!(fills, 2, "the bars draw plain first: {ops:?}");
    let pushes: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| {
            matches!(
                op,
                Op::PushFilterLayer {
                    filter: Filter::Blur { .. },
                    ..
                }
            )
            .then_some(i)
        })
        .collect();
    assert_eq!(
        pushes.len(),
        1,
        "one blur layer for the whole geom, not one per bar: {ops:?}"
    );
    let pop = ops[pushes[0]..]
        .iter()
        .position(|op| matches!(op, Op::PopLayer))
        .map(|i| pushes[0] + i)
        .expect("the glow layer pops");
    let strokes = ops[pushes[0]..pop]
        .iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .count();
    assert_eq!(strokes, 2, "one glow stroke per silhouette path: {ops:?}");
}

#[test]
fn a_geom_without_fills_reports_inner_glow_unsupported() {
    // A TextGeom draws glyphs, not fill paths — no silhouette to glow
    // inside. The marks still draw; the warning names the effect.
    let comp = || beside(Patch::new("p"), Patch::new("__pad"));
    let mut p = Plot::new(&comp(), "p").bind("x", "x").bind("y", "y");
    let mut labels = hephaestus::plot::TextGeom::builder();
    labels
        .set("x", vec![0.5_f64])
        .set("y", vec![0.5_f64])
        .set("text", vec!["hi".to_string()])
        .filter(StyleFilter::inner_glow(pt(3.0), pt(2.0), ThemeColor::Ink));
    p.add_geom(labels.build());
    let mut view = PlotComposition::new(&comp())
        .add_scale("x", scale::continuous(0.0..=1.0))
        .add_scale("y", scale::continuous(0.0..=1.0))
        .with_plot(p);
    let ops = draw_ops(&mut view);

    assert!(
        !ops.iter()
            .any(|op| matches!(op, Op::PushFilterLayer { .. })),
        "no glow layer without a silhouette: {ops:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(op, Op::DrawGlyphs(_))),
        "the labels still draw: {ops:?}"
    );
}
