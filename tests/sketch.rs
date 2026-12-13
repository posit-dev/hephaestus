//! The scene-mutation hook and the rough.js-style sketch mutator:
//! forwarding identity, determinism, dpi invariance, hachure structure,
//! and per-plot / per-geom scoping through `PlotComposition`.
//!
//! Everything asserts on recorded draw calls — the mutation happens on
//! the CPU, before any backend sees the scene.

use hephaestus::brush::Brush;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{beside, Patch};
use hephaestus::geometry::{Affine, Point, Size};
use hephaestus::path::{FillRule, Path, PathEl};
use hephaestus::pick::{PickId, PickIndexScene};
use hephaestus::plot::mutator::{MutatorScope, Sketch, SketchFill};
use hephaestus::plot::scale::AxisSide;
use hephaestus::plot::{scale, Axis, AxisPlacement, LineGeom, Plot, PlotComposition};
use hephaestus::scene::mutate::{MutatedScene, SceneMutator};
use hephaestus::scene::recording::{Op, RecordingScene};
use hephaestus::scene::SceneBuilder;
use hephaestus::stroke::Stroke;

// ─── Low-level probe ─────────────────────────────────────────────────────────

/// A closed 90×70 rectangle, stroked and filled — the input every
/// low-level test mutates.
fn rect_path() -> Path {
    let mut p = Path::new();
    p.extend([
        PathEl::MoveTo(Point::new(10.0, 10.0)),
        PathEl::LineTo(Point::new(100.0, 10.0)),
        PathEl::LineTo(Point::new(100.0, 80.0)),
        PathEl::LineTo(Point::new(10.0, 80.0)),
        PathEl::ClosePath,
    ]);
    p
}

fn probe(scene: &mut dyn SceneBuilder) {
    let brush = Brush::Solid(rgb8(30, 30, 30));
    scene.stroke(
        &Stroke::new(2.0),
        Affine::IDENTITY,
        &brush,
        None,
        &rect_path(),
        PickId::Skip,
    );
    scene.fill(
        FillRule::NonZero,
        Affine::IDENTITY,
        &brush,
        None,
        &rect_path(),
        PickId::Skip,
    );
}

/// Draw the probe through `mutator` into a fresh recording scene, at the
/// given px-per-point scale.
fn record(mutator: &mut dyn SceneMutator, pt_to_px: f64) -> Vec<Op> {
    let mut rec = RecordingScene::new();
    {
        let mut wrapped = MutatedScene::new(&mut rec, mutator, pt_to_px);
        probe(&mut wrapped);
    }
    rec.ops
}

struct Noop;
impl SceneMutator for Noop {}

#[test]
fn a_default_mutator_forwards_ops_unchanged() {
    let mut direct = RecordingScene::new();
    probe(&mut direct);
    assert_eq!(direct.ops, record(&mut Noop, 96.0 / 72.0));
}

#[test]
fn sketch_is_deterministic_per_seed_and_per_frame() {
    let a = record(&mut Sketch::new().with_seed(42), 96.0 / 72.0);
    let b = record(&mut Sketch::new().with_seed(42), 96.0 / 72.0);
    assert_eq!(a, b, "same seed, same drawing: identical ops");

    let c = record(&mut Sketch::new().with_seed(7), 96.0 / 72.0);
    assert_ne!(a, c, "a different seed is a different hand");

    // Reusing one mutator across frames resets its op counter, so an
    // interactive redraw of an unchanged scene does not shimmer.
    let mut sketch = Sketch::new().with_seed(42);
    let first = record(&mut sketch, 96.0 / 72.0);
    let second = record(&mut sketch, 96.0 / 72.0);
    assert_eq!(first, second);
}

#[test]
fn strokes_are_duplicated_and_jittered() {
    let ops = record(&mut Sketch::new().with_stroke_passes(3), 96.0 / 72.0);
    let strokes: Vec<&Op> = ops
        .iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .collect();
    assert_eq!(strokes.len(), 3, "one stroke in, one per pass out");
    let paths: Vec<&Path> = strokes
        .iter()
        .map(|op| match op {
            Op::Stroke { path, pick_id, .. } => {
                assert_eq!(*pick_id, PickId::Skip, "the id rides every pass");
                path
            }
            _ => unreachable!(),
        })
        .collect();
    assert_ne!(paths[0], &rect_path(), "the outline is jittered");
    assert_ne!(paths[0], paths[1], "each pass has its own hand");
}

/// Every point a path element carries, in order.
fn el_points(el: &PathEl) -> Vec<Point> {
    match *el {
        PathEl::MoveTo(p) | PathEl::LineTo(p) => vec![p],
        PathEl::QuadTo(c, p) => vec![c, p],
        PathEl::CurveTo(c1, c2, p) => vec![c1, c2, p],
        PathEl::ClosePath => vec![],
    }
}

#[test]
fn jitter_scales_with_points_not_pixels() {
    // Same drawing at 96 and 192 dpi, bowing off so every point is pure
    // vertex noise: the displacement of every vertex doubles exactly,
    // because roughness is configured in pt.
    let stroke_path = |ops: &[Op]| match &ops[0] {
        Op::Stroke { path, .. } => path.clone(),
        other => panic!("expected a stroke first, got {other:?}"),
    };
    let straight = || Sketch::new().with_bowing(0.0);
    let at_96 = stroke_path(&record(&mut straight(), 96.0 / 72.0));
    let at_192 = stroke_path(&record(&mut straight(), 192.0 / 72.0));
    let base: Vec<Point> = rect_path().iter().flat_map(|el| el_points(&el)).collect();
    let lo: Vec<Point> = at_96.iter().flat_map(|el| el_points(&el)).collect();
    let hi: Vec<Point> = at_192.iter().flat_map(|el| el_points(&el)).collect();
    assert_eq!(base.len(), lo.len());
    assert_eq!(lo.len(), hi.len());
    for ((b, a96), a192) in base.iter().zip(&lo).zip(&hi) {
        let d96 = *a96 - *b;
        let d192 = *a192 - *b;
        assert!(
            (d192 - d96 * 2.0).hypot() < 1e-9,
            "displacement should scale with dpi: {d96:?} vs {d192:?}"
        );
    }
}

/// Draw one fill of `rect_path` through a sketch with the given fill
/// style and return the recorded ops.
fn record_fill(fill: SketchFill) -> Vec<Op> {
    let brush = Brush::Solid(rgb8(30, 30, 30));
    let mut rec = RecordingScene::new();
    {
        let mut sketch = Sketch::new().with_fill(fill);
        let mut wrapped = MutatedScene::new(&mut rec, &mut sketch, 96.0 / 72.0);
        wrapped.fill(
            FillRule::NonZero,
            Affine::IDENTITY,
            &brush,
            None,
            &rect_path(),
            PickId::Id(9),
        );
    }
    rec.ops
}

fn strokes_of(ops: &[Op]) -> Vec<&Path> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Stroke { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

fn move_count(path: &Path) -> usize {
    path.iter()
        .filter(|el| matches!(el, PathEl::MoveTo(_)))
        .count()
}

#[test]
fn hachure_fill_is_separate_jittered_lines() {
    let ops = record_fill(SketchFill::hachure());
    // Transparent fill (the hit region), then the hatch lines. Separate
    // lines need no clip layer: each is trimmed against the outline.
    match &ops[0] {
        Op::Fill {
            brush: b, pick_id, ..
        } => {
            assert!(b.key_eq(&Brush::Solid(Color::TRANSPARENT)));
            assert_eq!(*pick_id, PickId::Id(9));
        }
        other => panic!("expected the hit-region fill first, got {other:?}"),
    }
    assert!(
        !ops.iter().any(|op| matches!(op, Op::PushLayer { .. })),
        "separate hatch lines are trimmed, not clipped"
    );
    let strokes = strokes_of(&ops);
    assert_eq!(strokes.len(), 1, "one stroke op holds all the lines");
    let moves = move_count(strokes[0]);
    assert!(
        moves > 10,
        "a 90×70 rect at 4pt spacing is many separate lines, got {moves}"
    );
}

#[test]
fn zigzag_hachure_is_one_continuous_pen_path() {
    let ops = record_fill(SketchFill::hachure().connected(true));
    assert!(
        !ops.iter().any(|op| matches!(op, Op::PushLayer { .. })),
        "return strokes are trimmed against the outline, not clipped"
    );
    let strokes = strokes_of(&ops);
    assert_eq!(strokes.len(), 1);
    let moves = move_count(strokes[0]);
    assert!(
        (1..15).contains(&moves),
        "most connectors survive; only a strayed end lifts the pen, got {moves}"
    );
    assert!(
        strokes[0].iter().count() > 20,
        "a 90×70 rect at 4pt spacing is one long zigzag, got {}",
        strokes[0].iter().count()
    );
}

#[test]
fn cross_hatch_draws_two_layers() {
    let cross = record_fill(SketchFill::cross_hatch());
    let strokes = strokes_of(&cross);
    assert_eq!(strokes.len(), 2, "one stroke per layer");
    assert!(
        move_count(strokes[0]) > 10 && move_count(strokes[1]) > 10,
        "each layer hatches the whole rect"
    );
    assert_ne!(
        strokes[0], strokes[1],
        "the second layer runs perpendicular to the first"
    );
    // Deterministic across frames.
    assert_eq!(cross, record_fill(SketchFill::cross_hatch()));
}

#[test]
fn simplification_decimates_dense_polylines() {
    // A 400-point wiggly line: with a simplification tolerance the
    // jittered output keeps far fewer vertices than without one.
    let mut dense = Path::new();
    for i in 0..=400 {
        let x = i as f64;
        let y = 50.0 + (i as f64 * 0.7).sin() * 0.05;
        let el = if i == 0 {
            PathEl::MoveTo(Point::new(x, y))
        } else {
            PathEl::LineTo(Point::new(x, y))
        };
        dense.extend([el]);
    }
    let count_vertices = |sketch: &mut Sketch| {
        let mut rec = RecordingScene::new();
        {
            let mut wrapped = MutatedScene::new(&mut rec, sketch, 96.0 / 72.0);
            wrapped.stroke(
                &Stroke::new(1.0),
                Affine::IDENTITY,
                &Brush::Solid(rgb8(30, 30, 30)),
                None,
                &dense,
                PickId::Skip,
            );
        }
        strokes_of(&rec.ops)[0].iter().count()
    };
    let full = count_vertices(&mut Sketch::new());
    let simplified = count_vertices(&mut Sketch::new().with_simplification(1.0));
    assert!(
        simplified < full / 4,
        "simplification should collapse the near-collinear run: {full} vs {simplified}"
    );
    // Zero tolerance keeps every vertex.
    let mut exact = Sketch::new().with_simplification(0.0);
    assert_eq!(count_vertices(&mut exact), full);
}

/// Stroke `path` through a simplifying sketch and return the emitted
/// path's elements.
fn simplified_stroke(path: &Path) -> Vec<PathEl> {
    let mut rec = RecordingScene::new();
    {
        let mut sketch = Sketch::new().with_simplification(1.0);
        let mut wrapped = MutatedScene::new(&mut rec, &mut sketch, 96.0 / 72.0);
        wrapped.stroke(
            &Stroke::new(1.0),
            Affine::IDENTITY,
            &Brush::Solid(rgb8(30, 30, 30)),
            None,
            path,
            PickId::Skip,
        );
    }
    match &rec.ops[0] {
        Op::Stroke { path, .. } => path.iter().collect(),
        other => panic!("expected a stroke first, got {other:?}"),
    }
}

#[test]
fn simplification_smooths_curves_but_preserves_corners() {
    // A shallow sine: no turn exceeds the corner threshold, so the
    // decimated vertices interpolate as a spline.
    let mut curve = Path::new();
    for i in 0..=8 {
        let x = i as f64 * 10.0;
        let y = (i as f64 / 8.0 * std::f64::consts::TAU).sin() * 10.0;
        curve.extend([if i == 0 {
            PathEl::MoveTo(Point::new(x, y))
        } else {
            PathEl::LineTo(Point::new(x, y))
        }]);
    }
    assert!(
        simplified_stroke(&curve)
            .iter()
            .any(|el| matches!(el, PathEl::CurveTo(..))),
        "a gentle curve smooths into cubics"
    );

    // A triangle wave: every peak is a true corner, so nothing rounds —
    // the output is straight chords through the (jittered) vertices.
    let mut zigzag = Path::new();
    for i in 0..=8 {
        let x = i as f64 * 10.0;
        let y = if i % 2 == 0 { 0.0 } else { 10.0 };
        zigzag.extend([if i == 0 {
            PathEl::MoveTo(Point::new(x, y))
        } else {
            PathEl::LineTo(Point::new(x, y))
        }]);
    }
    let els = simplified_stroke(&zigzag);
    assert!(
        els.iter().all(|el| !matches!(el, PathEl::CurveTo(..))),
        "true corners stay sharp: {els:?}"
    );
}

#[test]
fn hachure_keeps_the_shape_hittable() {
    let mut scene = PickIndexScene::new(RecordingScene::new(), true);
    {
        let mut sketch = Sketch::new().with_fill(SketchFill::hachure());
        let mut wrapped = MutatedScene::new(&mut scene, &mut sketch, 96.0 / 72.0);
        wrapped.fill(
            FillRule::NonZero,
            Affine::IDENTITY,
            &Brush::Solid(rgb8(30, 30, 30)),
            None,
            &rect_path(),
            PickId::Id(9),
        );
    }
    assert_eq!(scene.pick_at(Point::new(50.0, 50.0)), Some(9));
}

// ─── Per-plot and per-geom scoping ───────────────────────────────────────────

fn stroke_count(ops: &[Op]) -> usize {
    ops.iter()
        .filter(|op| matches!(op, Op::Stroke { .. }))
        .count()
}

/// A two-plot composition, both plots drawing one stroked line. `a` gets
/// the mutators the test asks for; `b` stays plain.
fn fixture(scope: Option<MutatorScope>, geom_mutator: bool) -> Vec<Op> {
    let c = beside(Patch::new("a"), Patch::new("b"));
    let xs = vec![0.0_f64, 3.0, 6.0, 10.0];
    let ys = vec![1.0_f64, 8.0, 2.0, 9.0];

    let mut a = Plot::new(&c, "a")
        .bind("x", "sx")
        .bind("y", "sy")
        .title("A");
    let line = a.add_geom(
        LineGeom::builder()
            .set("x", xs.clone())
            .set("y", ys.clone())
            .set("stroke", rgb8(40, 40, 40))
            .set("linewidth", 1.5_f64)
            .build(),
    );
    a.add_axis(Axis::rail("sx", AxisPlacement::Cartesian(AxisSide::Bottom)));
    if let Some(scope) = scope {
        a.set_scene_mutator(scope, Sketch::new().with_seed(1));
    }
    if geom_mutator {
        assert!(a.set_geom_mutator(line, Sketch::new().with_seed(1)));
    }

    let mut b = Plot::new(&c, "b").bind("x", "sx").bind("y", "sy");
    b.add_geom(
        LineGeom::builder()
            .set("x", xs)
            .set("y", ys)
            .set("stroke", rgb8(40, 40, 40))
            .set("linewidth", 1.5_f64)
            .build(),
    );

    let mut view = PlotComposition::new(&c)
        .add_scale("sx", scale::continuous(0.0..=10.0))
        .add_scale("sy", scale::continuous(0.0..=10.0))
        .with_plot(a)
        .with_plot(b);
    let mut scene = RecordingScene::new();
    view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
    scene.ops
}

#[test]
fn mutation_is_a_per_plot_switch() {
    let base = stroke_count(&fixture(None, false));
    let geoms = stroke_count(&fixture(Some(MutatorScope::Geoms), false));
    let everything = stroke_count(&fixture(Some(MutatorScope::Everything), false));

    assert!(geoms > base, "a sketched plot doubles its line strokes");
    assert!(
        everything > geoms,
        "whole-plot scope also sketches axes, grids and the panel"
    );

    // Deterministic through the full pipeline.
    assert_eq!(
        fixture(Some(MutatorScope::Everything), false),
        fixture(Some(MutatorScope::Everything), false),
    );
}

#[test]
fn a_geom_mutator_matches_plot_scope_when_it_covers_every_geom() {
    // Plot `a` carries one geom, so sketching the geom and sketching the
    // plot's geoms produce the same scene, op for op — the per-geom slot
    // is what differs (it can address one geom among several).
    assert_eq!(
        fixture(Some(MutatorScope::Geoms), false),
        fixture(None, true),
    );
}
