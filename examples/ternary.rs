//! Ternary projection: compositional (a + b + c) data on an inscribed
//! equilateral triangle. A scatter of soil samples (sand / silt / clay
//! proportions), plus a line walking a mixing path across the simplex.
//! Exercises `Projection::ternary()`, the third (`"z"`) spatial
//! channel on `PointGeom` / `LineGeom`, and the per-channel triangular
//! grid. Writes `examples/ternary.png`.
//!
//! ```sh
//! cargo run --example ternary
//! ```

use hephaestus::backend::vello::VelloRenderer;
use hephaestus::color::rgb8;
use hephaestus::composition::{grid, Patch};
use hephaestus::geometry::Size;
use hephaestus::image::PngCompression;
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement, TernaryChannel};
use hephaestus::plot::projection::Projection;
use hephaestus::plot::{
    scale, LineGeom, Plot, PlotComposition, PointGeom, PolygonGeom, Raw, S9Geom, TextGeom,
};
use hephaestus::scene::SceneBuilder;
use hephaestus::Renderer;

fn main() {
    let comp = grid(1, 1, vec![Patch::new("soil").into()]);

    // Soil texture samples as (sand, silt, clay) percentages. They sum
    // to 100; the [0, 100] scales map each to a [0, 1] fraction whose
    // sum is 1, and the projection normalises regardless — a sample
    // that sums short still lands on the simplex.
    let sand = [
        10.0, 20.0, 45.0, 65.0, 85.0, 30.0, 50.0, 15.0, 70.0, 40.0, 25.0, 55.0,
    ];
    let silt = [
        10.0, 60.0, 35.0, 20.0, 5.0, 55.0, 30.0, 70.0, 15.0, 40.0, 55.0, 25.0,
    ];
    let clay = [
        80.0, 20.0, 20.0, 15.0, 10.0, 15.0, 20.0, 15.0, 15.0, 20.0, 20.0, 20.0,
    ];

    // A mixing path: pure clay → an even blend → pure sand, bowed
    // toward the silt vertex on the way so the smoothed variant has
    // something to smooth. Weights in fractions, summing to one.
    let path_a = [0.0, 0.25, 0.5, 0.75, 1.0];
    let path_b: Vec<f64> = path_a
        .iter()
        .map(|&t| (1.0 - t) * (0.5 + 0.35 * (t * std::f64::consts::PI).sin()))
        .collect();
    let path_c: Vec<f64> = path_a
        .iter()
        .zip(&path_b)
        .map(|(&t, &b)| 1.0 - t - b)
        .collect();

    let mut view = PlotComposition::new(&comp)
        .add_scale("sand", scale::continuous(0.0..=100.0))
        .add_scale("silt", scale::continuous(0.0..=100.0))
        .add_scale("clay", scale::continuous(0.0..=100.0))
        .add_scale("unit", scale::continuous(0.0..=1.0));

    let mut plot = Plot::new(&comp, "soil")
        .projection(Projection::ternary())
        .bind("x", "sand")
        .bind("y", "silt")
        .bind("z", "clay")
        .title("Soil texture")
        .subtitle("sand (apex) · silt (left) · clay (right)");

    plot.add_geom(
        PointGeom::builder()
            .set("x", sand.to_vec())
            .set("y", silt.to_vec())
            .set("z", clay.to_vec())
            .set("fill", rgb8(60, 120, 200))
            .set("size", 6.0_f64)
            .build(),
    );

    // The mixing path binds its own unit-interval scale on all three
    // channels — two plots (or two geoms) sharing one channel name
    // would share the scale, so this line is a second tiny plot on the
    // same patch is not needed: channel bindings are per-plot, and
    // both geoms here read the plot's "sand"/"silt"/"clay" scales.
    // Percentages and unit fractions don't mix on one scale, so the
    // path goes in as Raw fractions, bypassing the scales.
    plot.add_geom(
        LineGeom::builder()
            .keys(vec!["mix"; 5])
            .set("x", Raw(path_a.to_vec()))
            .set("y", Raw(path_b.clone()))
            .set("z", Raw(path_c.clone()))
            .set("stroke", rgb8(200, 90, 40))
            .set("linewidth", 2.0_f64)
            .build(),
    );

    // The same path smoothed by an S9 spline. The control triples are
    // normalised to barycentric weights before the spline is built,
    // so the interpolating curve passes through the path's vertices
    // and can never leave the simplex.
    plot.add_geom(
        S9Geom::builder()
            .keys(vec!["mix-smooth"; 5])
            .set("x", Raw(path_a.to_vec()))
            .set("y", Raw(path_b))
            .set("z", Raw(path_c))
            .set("stroke", rgb8(60, 100, 200))
            .set("linewidth", 1.5_f64)
            .set("linetype", "dashed")
            .build(),
    );

    // A region of the simplex outlined as a polygon — the third
    // channel on `PolygonGeom` places its vertices off the a–b edge.
    plot.add_geom(
        PolygonGeom::builder()
            .keys(vec!["loam"; 4])
            .set("x", Raw(vec![0.4_f64, 0.55, 0.45, 0.2]))
            .set("y", Raw(vec![0.4_f64, 0.15, 0.0, 0.3]))
            .set("z", Raw(vec![0.2_f64, 0.3, 0.55, 0.5]))
            .set("fill", rgb8(60, 160, 90))
            .set("fill_opacity", 0.15_f64)
            .set("stroke", rgb8(60, 160, 90))
            .set("linewidth", 1.5_f64)
            .build(),
    );

    // Vertex labels. The clay corner sits at z = 1 — reachable only
    // through the third spatial channel.
    plot.add_geom(
        TextGeom::builder()
            .set("x", Raw(vec![1.0_f64, 0.0, 0.0]))
            .set("y", Raw(vec![0.0_f64, 1.0, 0.0]))
            .set("z", Raw(vec![0.0_f64, 0.0, 1.0]))
            .set("text", vec!["sand", "silt", "clay"])
            .set("size", 11.0_f64)
            .set("fill", rgb8(90, 90, 100))
            // Nudged inside the triangle: geoms clip to the outline,
            // so labels placed outside the vertices would be cut.
            .set("x_offset", vec![0.0_f64, 22.0, -22.0])
            .set("y_offset", vec![-26.0_f64, 24.0, 24.0])
            .build(),
    );

    // One edge rail per channel: the placement picks the edge, the
    // named scale supplies the breaks.
    plot.add_axis(Axis::rail("sand", AxisPlacement::Ternary(TernaryChannel::Apex)).title("sand"));
    plot.add_axis(
        Axis::rail("silt", AxisPlacement::Ternary(TernaryChannel::BottomLeft)).title("silt"),
    );
    plot.add_axis(
        Axis::rail("clay", AxisPlacement::Ternary(TernaryChannel::BottomRight)).title("clay"),
    );

    view.attach_plot(plot);

    let issues = view.validate();
    if !issues.is_empty() {
        panic!("validate() reported issues: {issues:?}");
    }

    let mut renderer = VelloRenderer::new().expect("vello renderer init");
    let (w, h, dpi) = (640u32, 560u32, 96.0);
    let bg: hephaestus::color::Color = rgb8(255, 255, 255);
    {
        let scene = renderer.scene();
        scene.clear();
        view.render(scene, Size::new(w as f64, h as f64), dpi);
    }
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    renderer
        .render_to_buffer(w, h, bg, &mut pixels)
        .expect("render");
    let path = std::env::current_dir()
        .unwrap()
        .join("examples/ternary.png");
    hephaestus::image::write_png(&path, w, h, &pixels, PngCompression::Balanced, Some(dpi))
        .expect("write png");
    println!("wrote {}", path.display());
}
