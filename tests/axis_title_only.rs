//! Axis titles on sides with no axis: a rail-less axis holds the title
//! (an annotation), placeholders render there too, and clearing either
//! removes the husk.

use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::Size;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement};
use hephaestus::plot::{Plot, PlotComposition};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scene::recording::{Op, RecordingScene};

#[test]
fn a_title_lands_on_a_side_with_no_axis() {
    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only");
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    assert_eq!(plot.axes().len(), 1);
    assert_eq!(plot.axis_title_at(AxisSide::Top), None);

    // A title on an axis-less side grows a rail-less axis to hold it.
    plot.set_axis_title(AxisSide::Top, Some("annotated".to_string()));
    assert_eq!(plot.axis_title_at(AxisSide::Top), Some("annotated"));
    assert_eq!(plot.axes().len(), 2);

    // Clearing it removes the axis again — no husk occupying the slot.
    plot.set_axis_title(AxisSide::Top, None);
    assert_eq!(plot.axes().len(), 1);
    assert_eq!(plot.axis_title_at(AxisSide::Top), None);
}

#[test]
fn a_placeholder_renders_on_a_side_with_no_axis() {
    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only");
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plot.set_axis_title_placeholder(AxisSide::Top, Some("Axis title".to_string()));

    let mut view = PlotComposition::new(&layout);
    view.attach_plot(plot);

    let axis_title_in_top_slot = |ops: &RecordingScene| {
        ops.ops.iter().enumerate().any(|(i, op)| {
            if !matches!(op, Op::DrawGlyphs(_)) {
                return false;
            }
            let stack = ops.scope_at(i);
            stack
                .iter()
                .any(|s| s.kind() == "region" && s.name() == Some("axis_top_title"))
                && stack
                    .iter()
                    .any(|s| s.kind() == "part" && s.name() == Some("axis_title"))
        })
    };

    let mut scene = RecordingScene::new();
    view.render(&mut scene, Size::new(700.0, 400.0), 96.0);
    assert!(
        axis_title_in_top_slot(&scene),
        "the placeholder draws in the top axis-title band"
    );

    // Clearing it drops the title-only axis, and the band empties.
    view.update_plot("only", |plot| {
        plot.set_axis_title_placeholder(AxisSide::Top, None);
    });
    assert_eq!(view.plot("only").expect("plot").axes().len(), 1);
    let mut scene = RecordingScene::new();
    view.render(&mut scene, Size::new(700.0, 400.0), 96.0);
    assert!(!axis_title_in_top_slot(&scene));
}

#[cfg(feature = "document")]
#[test]
fn a_rail_less_axis_title_survives_the_document() {
    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only");
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plot.set_axis_title(AxisSide::Top, Some("annotated".to_string()));
    let mut view = PlotComposition::new(&layout);
    view.attach_plot(plot);

    let bytes =
        hephaestus::document::write_composition(&view, &hephaestus::document::WriteOptions::new())
            .expect("writes");
    let read =
        hephaestus::document::read_document(&bytes, hephaestus::document::ReadContext::builtin())
            .expect("reads back");
    let plot = read.composition.plot("only").expect("the plot");
    assert_eq!(plot.axis_title_at(AxisSide::Top), Some("annotated"));
}

#[cfg(feature = "document")]
fn round_trip(view: &PlotComposition) -> PlotComposition {
    let bytes =
        hephaestus::document::write_composition(view, &hephaestus::document::WriteOptions::new())
            .expect("writes");
    hephaestus::document::read_document(&bytes, hephaestus::document::ReadContext::builtin())
        .expect("reads back")
        .composition
}

/// A placeholder is editing chrome: the axis grown only to show one is
/// left out of the document, so the reloaded plot reserves no title band
/// for it and lays out exactly as the plot without the placeholder.
#[cfg(feature = "document")]
#[test]
fn a_placeholder_only_axis_stays_out_of_the_document() {
    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only");
    plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plot.set_axis_title_placeholder(AxisSide::Top, Some("Axis title".to_string()));
    assert_eq!(plot.axes().len(), 2);
    let mut view = PlotComposition::new(&layout);
    view.attach_plot(plot);

    let mut read = round_trip(&view);
    let plot = read.plot("only").expect("the plot");
    assert_eq!(plot.axes().len(), 1, "only the rail is written");
    assert_eq!(plot.axis_title_at(AxisSide::Top), None);

    let mut plain = PlotComposition::new(&layout);
    let mut bare = Plot::new(&layout, "only");
    bare.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
    plain.attach_plot(bare);
    let size = Size::new(700.0, 400.0);
    let mut reloaded = RecordingScene::new();
    read.render(&mut reloaded, size, 96.0);
    let mut expected = RecordingScene::new();
    plain.render(&mut expected, size, 96.0);
    assert_eq!(
        reloaded.ops.len(),
        expected.ops.len(),
        "the reloaded plot draws what the placeholder-free plot draws"
    );
}

/// A rail-less axis the caller built with no title round-trips
/// title-less — not with an empty title — and survives the side-addressed
/// setters, which only ever remove axes they grew themselves.
#[cfg(feature = "document")]
#[test]
fn a_caller_built_title_less_axis_round_trips_and_is_kept() {
    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only");
    let mut husk = Axis::title_only("", AxisPlacement::Cartesian(AxisSide::Left));
    husk.set_title(None);
    let id = plot.add_axis(husk);
    plot.set_axis_title(AxisSide::Top, Some("annotated".to_string()));
    plot.set_axis_title(AxisSide::Top, None);
    assert_eq!(plot.axes().len(), 1, "the caller's axis is kept");
    assert_eq!(plot.axes()[0].id(), Some(id));

    let mut view = PlotComposition::new(&layout);
    view.attach_plot(plot);
    let read = round_trip(&view);
    let plot = read.plot("only").expect("the plot");
    assert_eq!(plot.axes().len(), 1);
    assert_eq!(plot.axes()[0].title_ref(), None);
}

#[test]
fn a_ternary_rail_axis_retitles_by_id() {
    use hephaestus::plot::chrome::axis::{AxisId, TernaryChannel};
    use hephaestus::plot::projection::{Projection, TernaryProjection};

    let layout = beside(Patch::new("only"), Patch::new("spare"));
    let mut plot = Plot::new(&layout, "only").projection(Projection::Ternary(
        TernaryProjection::new().channels("a", "b", "c"),
    ));
    let rail = plot.add_axis(Axis::rail(
        "a",
        AxisPlacement::Ternary(TernaryChannel::Apex),
    ));

    // The side-keyed setter cannot reach a ternary rail, and grows no
    // husk: a cartesian title-only axis mismatches the projection.
    plot.set_axis_title(AxisSide::Left, Some("unreachable".to_string()));
    assert_eq!(plot.axes().len(), 1);
    assert_eq!(plot.axis_title_for(rail), None);

    // The id-keyed setter addresses the rail directly.
    plot.set_axis_title_by_id(rail, Some("apex".to_string()));
    assert_eq!(plot.axis_title_for(rail), Some("apex"));
    plot.set_axis_title_by_id(rail, None);
    assert_eq!(plot.axis_title_for(rail), None);

    // An id the plot never issued is a no-op.
    plot.set_axis_title_by_id(AxisId::new(999), Some("nobody".to_string()));
    assert_eq!(plot.axes().len(), 1);
}
