//! The declarative interaction layer, end to end against a scene with no
//! renderer behind it: events plus a pick index in, domain changes out.
//! Needs no cargo features; the round-trip case adds `document`.

use hephaestus::composition::{Composition, Patch, Span};
use hephaestus::event::{DragPhase, Event, Key, KeyPhase, Modifiers, MouseButton, ScrollDelta};
use hephaestus::geometry::{Point, Rect, Size, Vec2};
use hephaestus::pick::PickIndexScene;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement, PolarRing};
use hephaestus::plot::interact::{InteractionEffect, PanZoom, Surfaces};
use hephaestus::plot::pick::{PlotPart, PlotPath};
use hephaestus::plot::projection::{PolarProjection, Projection};
use hephaestus::plot::{scale, Plot, PlotComposition, PointGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scales::InputRange;
use hephaestus::scene::recording::RecordingScene;

const X_HOME: (f64, f64) = (0.0, 100.0);
const Y_HOME: (f64, f64) = (40.0, 90.0);

/// A one-panel composition with x and y rails and one point row, so the
/// pick index holds a panel, two rails and a mark.
fn view_with(plot: Plot) -> PlotComposition {
    let comp = || Composition::empty(1, 1).place(1, 1, Span::cell(), Patch::new("panel"));
    PlotComposition::new(&comp())
        .add_scale("time", scale::continuous(X_HOME.0..=X_HOME.1))
        .add_scale("price", scale::continuous(Y_HOME.0..=Y_HOME.1))
        .with_plot(plot)
}

fn base_plot() -> Plot {
    let comp = || Composition::empty(1, 1).place(1, 1, Span::cell(), Patch::new("panel"));
    let mut plot = Plot::new(&comp(), "panel")
        .bind("x", "time")
        .bind("y", "price");
    plot.add_axis(Axis::rail(
        "time",
        AxisPlacement::Cartesian(AxisSide::Bottom),
    ));
    plot.add_axis(Axis::rail(
        "price",
        AxisPlacement::Cartesian(AxisSide::Left),
    ));
    plot.add_geom(
        PointGeom::builder()
            .set("x", vec![50.0])
            .set("y", vec![60.0])
            .build(),
    );
    plot
}

/// The rendered frame's index, plus the panel and rail rects found in it.
struct Fixture {
    view: PlotComposition,
    scene: PickIndexScene<RecordingScene>,
}

impl Fixture {
    fn new(mut view: PlotComposition) -> Self {
        let mut scene = PickIndexScene::new(RecordingScene::new(), true);
        view.render(&mut scene, Size::new(900.0, 560.0), 96.0);
        Self { view, scene }
    }

    /// Centre of the panel.
    fn panel_point(&self) -> Point {
        self.rect_of(PlotPart::PanelBackground).center()
    }

    /// Middle of the bottom rail's band, in the gap between ticks.
    fn bottom_rail_point(&self) -> Point {
        let rail = self.rect_of_in(PlotPart::AxisRail, Some("axis_bottom"));
        Point::new((rail.x0 + rail.x1) / 2.0, rail.y0 + 4.0)
    }

    /// Middle of the left rail's band.
    fn left_rail_point(&self) -> Point {
        let rail = self.rect_of_in(PlotPart::AxisRail, Some("axis_left"));
        Point::new(rail.x0 + 4.0, (rail.y0 + rail.y1) / 2.0)
    }

    /// Union of every recorded part's bounds of the given kind.
    fn rect_of(&self, part: PlotPart) -> Rect {
        self.rect_of_in(part, None)
    }

    /// Union within one region, or across regions when `None`.
    fn rect_of_in(&self, part: PlotPart, region: Option<&str>) -> Rect {
        self.scene
            .index()
            .scan()
            .filter_map(|(path, rect)| {
                let path = PlotPath::new(path);
                let matches = path.part() == Some(part)
                    && region.is_none_or(|r| path.region_name() == Some(r));
                matches.then_some(rect)
            })
            .reduce(|a, b| a.union(b))
            .expect("a rect for the part")
    }

    fn domain(&self, name: &str) -> (f64, f64) {
        match self.view.scale(name).and_then(|s| s.input_range()) {
            Some(InputRange::Continuous { min, max }) => (*min, *max),
            _ => panic!("{name} has a continuous domain"),
        }
    }
}

fn scroll_up(position: Point) -> Event {
    Event::Scroll {
        delta: ScrollDelta::Lines(Vec2::new(0.0, 1.0)),
        position,
    }
}

fn drag(origin: Point, to: Point) -> [Event; 3] {
    [
        Event::Drag {
            phase: DragPhase::Started,
            button: MouseButton::Left,
            position: origin,
            origin,
        },
        Event::Drag {
            phase: DragPhase::Moved,
            button: MouseButton::Left,
            position: to,
            origin,
        },
        Event::Drag {
            phase: DragPhase::Ended,
            button: MouseButton::Left,
            position: to,
            origin,
        },
    ]
}

fn double_click(position: Point) -> Event {
    Event::DoubleClick {
        button: MouseButton::Left,
        position,
    }
}

fn key_press(key: Key) -> Event {
    Event::Key {
        phase: KeyPhase::Down,
        key,
        modifiers: Modifiers::NONE,
        repeat: false,
    }
}

#[test]
fn a_scroll_on_the_panel_zooms_both_scales() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let at = f.panel_point();
    let outcome = f.view.handle_event(&scroll_up(at), f.scene.index());
    assert!(outcome.needs_redraw());
    let (x0, x1) = f.domain("time");
    let (y0, y1) = f.domain("price");
    assert!(x1 - x0 < X_HOME.1 - X_HOME.0, "x span shrank: {x0}..{x1}");
    assert!(y1 - y0 < Y_HOME.1 - Y_HOME.0, "y span shrank: {y0}..{y1}");
    match &outcome.effects()[0] {
        InteractionEffect::Zoomed(changes) => assert_eq!(changes.len(), 2),
        other => panic!("expected a zoom effect, got {other:?}"),
    }
}

#[test]
fn a_scroll_on_a_rail_zooms_only_its_scale() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let at = f.bottom_rail_point();
    f.view.handle_event(&scroll_up(at), f.scene.index());
    let (x0, x1) = f.domain("time");
    assert!(x1 - x0 < X_HOME.1 - X_HOME.0, "x span shrank");
    assert_eq!(f.domain("price"), Y_HOME, "y untouched");
}

#[test]
fn a_drag_on_a_rail_pans_only_its_scale() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let from = f.left_rail_point();
    for event in drag(from, Point::new(from.x, from.y + 40.0)) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (y0, _) = f.domain("price");
    assert!(y0 > Y_HOME.0, "dragging down pans to higher values: {y0}");
    assert_eq!(f.domain("time"), X_HOME, "x untouched");
}

#[test]
fn a_double_click_resets_to_the_home_domain() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let panel = f.panel_point();
    f.view.handle_event(&scroll_up(panel), f.scene.index());
    assert_ne!(f.domain("time"), X_HOME);
    let outcome = f.view.handle_event(&double_click(panel), f.scene.index());
    assert_eq!(f.domain("time"), X_HOME);
    assert_eq!(f.domain("price"), Y_HOME);
    assert!(matches!(outcome.effects()[0], InteractionEffect::Reset(_)));
}

#[test]
fn a_double_click_at_home_still_claims_the_gesture() {
    // Nothing has been gestured, so a reset changes no domain — but the
    // press read as a double-click starts no drag either, and the host
    // suppresses the platform's native drag on the strength of the
    // claim. An unclaimed press over the panel would drag the page's
    // image overlay instead of the plot.
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let at = f.panel_point();
    let outcome = f.view.handle_event(&double_click(at), f.scene.index());
    assert!(outcome.was_consumed());
    assert!(!outcome.needs_redraw());
    assert_eq!(f.domain("time"), X_HOME);
}

#[test]
fn rails_only_leaves_the_panel_inert() {
    let mut f = Fixture::new(view_with(
        base_plot().interact(PanZoom::new().surfaces(Surfaces::RailsOnly)),
    ));
    let at = f.panel_point();
    let outcome = f.view.handle_event(&scroll_up(at), f.scene.index());
    assert!(!outcome.needs_redraw());
    assert_eq!(f.domain("time"), X_HOME);
    // …while a rail still steers its scale.
    let at = f.bottom_rail_point();
    f.view.handle_event(&scroll_up(at), f.scene.index());
    assert_ne!(f.domain("time"), X_HOME);
}

#[test]
fn no_declaration_means_no_interaction() {
    let mut f = Fixture::new(view_with(base_plot()));
    let at = f.panel_point();
    let outcome = f.view.handle_event(&scroll_up(at), f.scene.index());
    assert!(!outcome.needs_redraw());
    assert_eq!(f.domain("time"), X_HOME);
}

#[test]
fn a_colorbar_steers_its_color_scale() {
    use hephaestus::color::rgb8;
    use hephaestus::plot::chrome::legend::Legend;

    let mut plot = base_plot().interact(PanZoom::new());
    plot.add_legend(Legend::colorbar("reading").interact(PanZoom::new()));
    let view = view_with(plot).add_scale(
        "reading",
        scale::continuous(0.0..=10.0).range_colors([rgb8(40, 60, 120), rgb8(220, 90, 70)]),
    );
    let mut f = Fixture::new(view);
    let at = f.rect_of(PlotPart::ColorbarBar).center();

    // Scroll zooms the color scale's domain, leaving position scales alone.
    f.view.handle_event(&scroll_up(at), f.scene.index());
    let (lo, hi) = f.domain("reading");
    assert!(hi - lo < 10.0, "color span shrank: {lo}..{hi}");
    assert_eq!(f.domain("time"), X_HOME);
    assert_eq!(f.domain("price"), Y_HOME);

    // A drag pans it, and a double-click brings the home domain back.
    for event in drag(at, Point::new(at.x, at.y + 12.0)) {
        f.view.handle_event(&event, f.scene.index());
    }
    let panned = f.domain("reading");
    assert!(
        (panned.1 - panned.0 - (hi - lo)).abs() < 1e-9,
        "the span is preserved: {panned:?}"
    );
    f.view.handle_event(&double_click(at), f.scene.index());
    assert_eq!(f.domain("reading"), (0.0, 10.0));
}

#[test]
fn arrow_keys_pan_around_the_cursor() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let at = f.panel_point();
    f.view
        .handle_event(&Event::CursorMoved { position: at }, f.scene.index());
    let outcome = f
        .view
        .handle_event(&key_press(Key::ArrowRight), f.scene.index());
    assert!(outcome.needs_redraw());
    let (x0, x1) = f.domain("time");
    assert_eq!((x0, x1), (X_HOME.0 + 25.0, X_HOME.1 + 25.0), "view right");
    assert_eq!(f.domain("price"), Y_HOME, "y untouched");
    f.view
        .handle_event(&key_press(Key::ArrowDown), f.scene.index());
    let (y0, y1) = f.domain("price");
    assert_eq!((y0, y1), (Y_HOME.0 - 12.5, Y_HOME.1 - 12.5), "view down");
}

#[test]
fn arrow_keys_without_a_cursor_fall_back_to_a_panel() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let outcome = f
        .view
        .handle_event(&key_press(Key::ArrowLeft), f.scene.index());
    assert!(outcome.needs_redraw());
    assert_ne!(f.domain("time"), X_HOME);
}

#[test]
fn plus_and_minus_zoom_and_zero_resets() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let at = f.panel_point();
    f.view
        .handle_event(&Event::CursorMoved { position: at }, f.scene.index());
    f.view
        .handle_event(&key_press(Key::Character('+')), f.scene.index());
    let (x0, x1) = f.domain("time");
    assert_eq!(x1 - x0, 80.0, "one + press takes 20% off the span");
    f.view
        .handle_event(&key_press(Key::Character('-')), f.scene.index());
    let (x0, x1) = f.domain("time");
    assert!((x1 - x0 - 100.0).abs() < 1e-9, "- returns the span");
    f.view
        .handle_event(&key_press(Key::Character('+')), f.scene.index());
    let outcome = f
        .view
        .handle_event(&key_press(Key::Character('0')), f.scene.index());
    assert_eq!(f.domain("time"), X_HOME);
    assert_eq!(f.domain("price"), Y_HOME);
    assert!(matches!(outcome.effects()[0], InteractionEffect::Reset(_)));
}

#[test]
fn escape_cancels_a_drag() {
    let mut f = Fixture::new(view_with(base_plot().interact(PanZoom::new())));
    let from = f.panel_point();
    let [start, _, _] = drag(from, from);
    let outcome = f.view.handle_event(&start, f.scene.index());
    assert!(outcome.was_consumed(), "the drag engaged");
    let outcome = f
        .view
        .handle_event(&key_press(Key::Escape), f.scene.index());
    assert!(outcome.was_consumed(), "escape cancelled it");
    // A move that would have panned mid-drag now does nothing.
    let moved = Event::Drag {
        phase: DragPhase::Moved,
        button: MouseButton::Left,
        position: Point::new(from.x + 60.0, from.y),
        origin: from,
    };
    let outcome = f.view.handle_event(&moved, f.scene.index());
    assert!(!outcome.needs_redraw());
    assert_eq!(f.domain("time"), X_HOME);
}

#[test]
fn max_span_bounds_zooming_out() {
    let mut f = Fixture::new(view_with(
        base_plot().interact(PanZoom::new().max_span(200.0)),
    ));
    let at = f.panel_point();
    // One long scroll down would take the 100-wide x span past 900.
    f.view.handle_event(
        &Event::Scroll {
            delta: ScrollDelta::Lines(Vec2::new(0.0, -10.0)),
            position: at,
        },
        f.scene.index(),
    );
    let (x0, x1) = f.domain("time");
    assert_eq!(x1 - x0, 200.0, "zoom-out clamps at max_span");
    let (y0, y1) = f.domain("price");
    assert_eq!(y1 - y0, 200.0, "y clamps the same way");
}

#[test]
fn a_pan_scroll_behavior_pans_instead_of_zooming() {
    use hephaestus::plot::interact::ScrollBehavior;

    let mut f = Fixture::new(view_with(
        base_plot().interact(PanZoom::new().scroll(ScrollBehavior::Pan)),
    ));
    let at = f.panel_point();
    let panel = f.rect_of(PlotPart::PanelBackground);
    f.view.handle_event(
        &Event::Scroll {
            delta: ScrollDelta::Pixels(Vec2::new(panel.width() / 4.0, 0.0)),
            position: at,
        },
        f.scene.index(),
    );
    let (x0, x1) = f.domain("time");
    assert_eq!(x1 - x0, 100.0, "the span is untouched");
    assert_eq!(x0, X_HOME.0 - 25.0, "content followed the fingers right");
    assert_eq!(f.domain("price"), Y_HOME, "no vertical delta, no pan");
    // …and pinch still zooms in this mode.
    f.view.handle_event(
        &Event::Pinch {
            delta: 0.25,
            position: at,
        },
        f.scene.index(),
    );
    let (x0, x1) = f.domain("time");
    assert!(x1 - x0 < 100.0, "pinch zoomed");
}

#[cfg(feature = "document")]
#[test]
fn interactions_round_trip_through_a_document() {
    use hephaestus::plot::interact::{Dims, Interaction, Reset, ScrollBehavior};

    let plot = base_plot().interact(
        PanZoom::new()
            .dims(Dims::X)
            .surfaces(Surfaces::RailsOnly)
            .pan(false)
            .min_span(2.0)
            .max_span(500.0)
            .x_bounds(-10.0, 110.0)
            .y_bounds(30.0, 95.0)
            .scroll(ScrollBehavior::Pan)
            .reset(Reset::Never),
    );
    let view = view_with(plot);
    let bytes =
        hephaestus::document::write_composition(&view, &hephaestus::document::WriteOptions::new())
            .expect("write");
    let loaded =
        hephaestus::document::read_document(&bytes, hephaestus::document::ReadContext::builtin())
            .expect("read")
            .composition;
    let plot = loaded.plot("panel").expect("plot");
    let [Interaction::PanZoom(spec)] = plot.interactions() else {
        panic!("one PanZoom survives the round trip");
    };
    assert_eq!(spec.dims, Dims::X);
    assert_eq!(spec.surfaces, Surfaces::RailsOnly);
    assert!(!spec.pan);
    assert_eq!(spec.min_span, Some(2.0));
    assert_eq!(spec.max_span, Some(500.0));
    assert_eq!(spec.x_bounds, Some((-10.0, 110.0)));
    assert_eq!(spec.y_bounds, Some((30.0, 95.0)));
    assert_eq!(spec.scroll, ScrollBehavior::Pan);
    assert_eq!(spec.reset, Reset::Never);
}

// ─── Polar panels ─────────────────────────────────────────────────────

/// A polar variant of the base plot: x is theta over the full circle,
/// y is radius. No rails — polar chrome draws inside the panel.
fn polar_plot_projected(projection: Projection) -> Plot {
    let comp = || Composition::empty(1, 1).place(1, 1, Span::cell(), Patch::new("panel"));
    let mut plot = Plot::new(&comp(), "panel")
        .projection(projection)
        .bind("x", "time")
        .bind("y", "price")
        .interact(PanZoom::new());
    plot.add_geom(
        PointGeom::builder()
            .set("x", vec![50.0])
            .set("y", vec![60.0])
            .build(),
    );
    plot
}

fn polar_plot() -> Plot {
    polar_plot_projected(Projection::polar())
}

/// The polar plot with a radius axis on the 12 o'clock spoke and an
/// angular axis on the outer ring.
fn polar_plot_with_axes() -> Plot {
    let mut plot = polar_plot();
    plot.add_axis(Axis::rail(
        "price",
        AxisPlacement::PolarRadius { theta_frac: 0.0 },
    ));
    plot.add_axis(Axis::rail(
        "time",
        AxisPlacement::PolarAngular(PolarRing::Outer),
    ));
    plot
}

impl Fixture {
    /// The inscribed disk's centre and outer radius.
    fn disk(&self) -> (Point, f64) {
        let rect = self.rect_of(PlotPart::PanelBackground);
        (rect.center(), rect.width().min(rect.height()) / 2.0)
    }

    /// The panel pixel at theta fraction `f` and radius fraction `r`
    /// on a full clockwise circle from 12 o'clock.
    fn polar_point(&self, f: f64, r: f64) -> Point {
        self.polar_point_outer(f, r, 1.0)
    }

    /// [`Self::polar_point`] against a projection whose outer radius
    /// is `outer` of the natural maximum.
    fn polar_point_outer(&self, f: f64, r: f64, outer: f64) -> Point {
        let (centre, r_outer) = self.disk();
        let theta = std::f64::consts::FRAC_PI_2 - f * std::f64::consts::TAU;
        let r = r * r_outer * outer;
        Point::new(centre.x + r * theta.cos(), centre.y - r * theta.sin())
    }
}

fn approx(a: f64, b: f64, msg: &str) {
    assert!((a - b).abs() < 1e-6, "{msg}: {a} ≠ {b}");
}

#[test]
fn a_tangential_drag_on_a_polar_panel_rotates_the_theta_scale() {
    let mut f = Fixture::new(view_with(polar_plot()));
    // Grab at 3 o'clock, drag to 12 o'clock: a quarter turn, which the
    // theta domain follows.
    let origin = f.polar_point(0.25, 0.5);
    let to = f.polar_point(0.0, 0.5);
    for event in drag(origin, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (t0, t1) = f.domain("time");
    approx(t0, 25.0, "theta low follows the turn");
    approx(t1, 125.0, "theta span preserved");
    assert_eq!(f.domain("price"), Y_HOME, "radius untouched");
}

#[test]
fn a_radial_drag_on_a_polar_panel_pans_the_radius_scale() {
    let mut f = Fixture::new(view_with(polar_plot()));
    // Drag outward along one spoke, from half the rim to the rim.
    let origin = f.polar_point(0.25, 0.5);
    let to = f.polar_point(0.25, 1.0);
    for event in drag(origin, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (r0, r1) = f.domain("price");
    approx(r0, Y_HOME.0 - 0.5 * 50.0, "radius low follows outward");
    approx(r1, Y_HOME.1 - 0.5 * 50.0, "radius span preserved");
    assert_eq!(f.domain("time"), X_HOME, "theta untouched");
}

#[test]
fn a_drag_across_the_polar_seam_nudges_rather_than_spins() {
    let mut f = Fixture::new(view_with(polar_plot()));
    // Drag through 12 o'clock, from just before the seam to just past
    // it: a 4 %-of-a-turn move, not a 96 % spin the other way.
    let origin = f.polar_point(0.98, 0.5);
    let to = f.polar_point(0.02, 0.5);
    for event in drag(origin, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (t0, t1) = f.domain("time");
    approx(t0, -4.0, "theta shift wraps across the seam");
    approx(t1, 96.0, "theta span preserved");
}

#[test]
fn a_scroll_on_a_polar_panel_zooms_around_the_cursor_fraction() {
    let mut f = Fixture::new(view_with(polar_plot()));
    // Zoom in at 3 o'clock: theta anchors at frac 0.25, radius at
    // frac 0.75 (the rim itself rounds to the panel's edge in the
    // index, so the point stays just inside it).
    let at = f.polar_point(0.25, 0.75);
    f.view.handle_event(&scroll_up(at), f.scene.index());
    let (t0, t1) = f.domain("time");
    approx(t0, 5.0, "theta zooms around the cursor");
    approx(t1, 85.0, "theta span shrinks");
    let (r0, r1) = f.domain("price");
    approx(r0, 47.5, "radius zooms around the cursor");
    approx(r1, 87.5, "radius span shrinks");
}

#[test]
fn a_drag_along_the_radial_axis_pans_only_the_radius_scale() {
    let mut f = Fixture::new(view_with(polar_plot_with_axes()));
    // Out along the 12 o'clock spoke, from half the rim to 80 %.
    let origin = f.polar_point(0.0, 0.5);
    let to = f.polar_point(0.0, 0.8);
    for event in drag(origin, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (r0, r1) = f.domain("price");
    approx(r0, Y_HOME.0 - 0.3 * 50.0, "radius low follows outward");
    approx(r1, Y_HOME.1 - 0.3 * 50.0, "radius span preserved");
    assert_eq!(f.domain("time"), X_HOME, "theta untouched");
}

#[test]
fn a_scroll_on_the_radial_axis_zooms_only_the_radius_scale() {
    let mut f = Fixture::new(view_with(polar_plot_with_axes()));
    // Scroll on the spoke halfway out: radius zooms anchored there.
    let at = f.polar_point(0.0, 0.5);
    f.view.handle_event(&scroll_up(at), f.scene.index());
    let (r0, r1) = f.domain("price");
    approx(r0, 45.0, "radius zooms around the cursor");
    approx(r1, 85.0, "radius span shrinks");
    assert_eq!(f.domain("time"), X_HOME, "theta untouched");
}

#[test]
fn a_drag_along_the_angular_axis_rotates_only_the_theta_scale() {
    // Outer radius at 90 % so the ring and its ticks sit inside the
    // panel's edge in the index.
    let projection = Projection::Polar(PolarProjection::full_circle().outer_radius(0.9));
    let mut plot = polar_plot_projected(projection);
    // No radial axis here: its spoke tip would sit on the ring's seam
    // tick at 12 o'clock and claim the grab point.
    plot.add_axis(Axis::rail(
        "time",
        AxisPlacement::PolarAngular(PolarRing::Outer),
    ));
    let mut f = Fixture::new(view_with(plot));
    // Grab a tick on the ring — its centre from the index, since a
    // computed on-ring point can round off the thin tick rect — and
    // drag it a tenth of a turn clockwise, the direction the frac
    // axis runs.
    let origin = f
        .scene
        .index()
        .scan()
        .find_map(|(path, rect)| {
            (PlotPath::new(path).part() == Some(PlotPart::AxisTick)).then_some(rect.center())
        })
        .expect("an angular tick");
    let (centre, _) = f.disk();
    let beta = -0.1 * std::f64::consts::TAU;
    let (sin, cos) = beta.sin_cos();
    // Math convention (y up), so the screen-space dy flips signs.
    let (dx, dy) = (origin.x - centre.x, centre.y - origin.y);
    let to = Point::new(
        centre.x + dx * cos - dy * sin,
        centre.y - (dx * sin + dy * cos),
    );
    for event in drag(origin, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    let (t0, t1) = f.domain("time");
    approx(t0, -10.0, "theta low follows the turn");
    approx(t1, 90.0, "theta span preserved");
    assert_eq!(f.domain("price"), Y_HOME, "radius untouched");
}

#[test]
fn a_long_polar_drag_accumulates_past_half_a_turn() {
    let mut f = Fixture::new(view_with(polar_plot()));
    // Three quarters of a turn in steps: no single step wraps, and the
    // total must be the sum — resolving each event against the grab
    // point would flip the delta to the far side past half a turn.
    let origin = f.polar_point(0.0, 0.5);
    let mut events = vec![Event::Drag {
        phase: DragPhase::Started,
        button: MouseButton::Left,
        position: origin,
        origin,
    }];
    for step in [0.2, 0.4, 0.6, 0.75] {
        let position = f.polar_point(step, 0.5);
        events.push(Event::Drag {
            phase: DragPhase::Moved,
            button: MouseButton::Left,
            position,
            origin,
        });
    }
    events.push(Event::Drag {
        phase: DragPhase::Ended,
        button: MouseButton::Left,
        position: f.polar_point(0.75, 0.5),
        origin,
    });
    for event in events {
        f.view.handle_event(&event, f.scene.index());
    }
    let (t0, t1) = f.domain("time");
    approx(t0, -75.0, "theta accumulates the whole drag");
    approx(t1, 25.0, "theta span preserved");
    assert_eq!(f.domain("price"), Y_HOME, "radius untouched");
}

// ─── Domain bounds ────────────────────────────────────────────────────

#[test]
fn a_drag_stalls_at_the_x_bounds_while_y_roams() {
    // x pinned to its authored window, y unbounded: a long diagonal
    // drag clamps x at the edge and pans y freely past its home.
    let mut f = Fixture::new(view_with(
        base_plot().interact(PanZoom::new().x_bounds(0.0, 100.0)),
    ));
    let from = f.panel_point();
    let panel = f.rect_of(PlotPart::PanelBackground);
    let to = Point::new(from.x + panel.width() * 3.0, from.y - panel.height());
    for event in drag(from, to) {
        f.view.handle_event(&event, f.scene.index());
    }
    assert_eq!(f.domain("time"), X_HOME, "x stalls at its bounds");
    let (y0, _) = f.domain("price");
    assert!(y0 < Y_HOME.0, "y has no bounds and pans past home: {y0}");
}

#[test]
fn a_zoom_out_stays_inside_the_bounds() {
    // Bounds alone — no max_span: zooming out past the authored window
    // pins the domain to it instead of roaming into empty space.
    let mut f = Fixture::new(view_with(
        base_plot().interact(PanZoom::new().x_bounds(0.0, 100.0)),
    ));
    let at = f.panel_point();
    let scroll_down = Event::Scroll {
        delta: ScrollDelta::Lines(Vec2::new(0.0, -1.0)),
        position: at,
    };
    f.view.handle_event(&scroll_up(at), f.scene.index());
    let (x0, _) = f.domain("time");
    assert!(x0 > X_HOME.0, "zoomed in first: {x0}");
    for _ in 0..10 {
        f.view.handle_event(&scroll_down, f.scene.index());
    }
    let (x0, x1) = f.domain("time");
    approx(x0, X_HOME.0, "zoom-out pins at the low bound");
    approx(x1, X_HOME.1, "and at the high bound");
}
