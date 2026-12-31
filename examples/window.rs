//! Live window: the same `PlotComposition` an export example builds, shown on
//! screen instead of written to a PNG.
//!
//! Four things worth watching:
//!
//! - **Resize.** Nothing in the app handles it. The composition is re-solved
//!   at whatever size the frame reports, so axes, ticks and titles re-lay-out
//!   rather than stretching.
//! - **Scale factor.** `frame.dpi()` tracks the window's scale factor, so
//!   dragging between displays of different densities keeps text crisp and
//!   physical sizes constant.
//! - **Picking.** Each point carries a `pick_id`; hovering reports the row
//!   under the cursor and redraws it enlarged. The scene records a spatial
//!   index as it draws, so a hover is a CPU query against the frame on
//!   screen — there is no second rasterisation and nothing to read back.
//! - **Zoom and pan.** The plot declares a [`PanZoom`] interaction, and the
//!   event handler is one call: [`PlotComposition::handle_event`] resolves
//!   the surface under the gesture (panel, axis rail, or neither), steers
//!   the scales behind it, and reports what changed. Scroll or pinch to
//!   zoom around the cursor, drag to pan, double-click to reset.
//!
//! The point count is the first CLI argument, so the same scene scales up for
//! a rough feel of how the pipeline copes:
//!
//! ```sh
//! cargo run --release --example window --features window -- 100000
//! ```
//!
//! Two things bound how far that goes. The compute-shader backend rasterises
//! at most [`MAX_DRAW_INFO_WORDS`] flat-coloured objects per scene, and a
//! per-row `"fill"` makes every point one of them — past that the render
//! returns `BackendError::SceneTooLarge` and `run` exits with it. Well before
//! that, hovering dominates: every crossing rebuilds all five channels for all
//! rows.
//!
//! A second argument names the backend, in a build that compiled both in. The
//! sparse-strip one has no draw cap at all:
//!
//! ```sh
//! cargo run --release --example window --features window,vello-hybrid -- 200000 hybrid
//! ```
//!
//! Pass `polar` anywhere in the arguments to project the same scatter onto a
//! full circle instead, beside a Cartesian twin bound to the same two scales:
//! a gesture on either panel moves both. On the disk, dragging round it
//! rotates the theta scale, dragging in or out pans the radius scale, and a
//! zoom anchors at the cursor's angle and radius:
//!
//! ```sh
//! cargo run --release --example window --features window -- 2000 polar
//! ```

use hephaestus::backend::vello::MAX_DRAW_INFO_WORDS;
use hephaestus::color::{rgb8, Color};
use hephaestus::composition::{Composition, Patch, Span};
use hephaestus::plot::chrome::axis::{Axis, AxisPlacement, PolarRing};
use hephaestus::plot::projection::Projection;
use hephaestus::plot::{scale, PanZoom, Plot, PlotComposition, PointGeom};
use hephaestus::scales::chrome::AxisSide;
use hephaestus::scales::OobPolicy;
use hephaestus::window::{run, Backend, Event, EventCtx, Frame, WindowApp, WindowConfig};

const BASE_SIZE: f64 = 1.0;
const HOVER_SIZE: f64 = 7.0;
/// Points drawn when no count is given on the command line.
const DEFAULT_POINTS: usize = 40;
/// Domain of the `"time"` scale; the scatter fills it edge to edge.
const X_RANGE: (f64, f64) = (0.0, 100.0);
/// Domain of the `"price"` scale.
const Y_RANGE: (f64, f64) = (40.0, 90.0);

/// Deterministic scatter source, so a given point count always lays out the
/// same way and repeat runs stay comparable.
struct Xorshift(u64);

impl Xorshift {
    fn new() -> Self {
        Self(0x2545_f491_4f6c_dd1d)
    }

    /// Next value in `0.0..1.0`.
    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

struct Demo {
    view: PlotComposition,
    xs: Vec<f64>,
    ys: Vec<f64>,
    /// Row currently under the cursor, as a `pick_id` (row index + 1).
    hovered: Option<u32>,
}

impl WindowApp for Demo {
    fn draw(&mut self, frame: &mut Frame<'_>) {
        let (scene, size, dpi) = frame.parts();
        self.view.render(scene, size, dpi);
    }

    fn event(&mut self, ctx: &mut EventCtx<'_>, event: Event) {
        match event {
            Event::CursorMoved { position } => {
                let hit = ctx.pick_at(position.x, position.y);
                if hit != self.hovered {
                    self.hovered = hit;
                    self.rebuild_geom();
                    ctx.request_redraw();
                }
            }
            Event::CursorLeft if self.hovered.take().is_some() => {
                self.rebuild_geom();
                ctx.request_redraw();
            }
            Event::CloseRequested => ctx.exit(),
            _ => {}
        }
        // The declared interactions — pan, zoom, reset — run after the
        // app's own logic; both see every event.
        if let Some(index) = ctx.pick_index() {
            let outcome = self.view.handle_event(&event, index);
            if outcome.needs_redraw() {
                ctx.request_redraw();
            }
        }
    }
}

impl Demo {
    /// Build the demo with `n` points scattered over the panel —
    /// Cartesian, or projected onto a full circle when `polar` (x is
    /// theta, y is radius). The polar variant adds a Cartesian twin
    /// bound to the same two scales, so a gesture on either panel
    /// moves both.
    fn new(n: usize, polar: bool) -> Self {
        let mut rng = Xorshift::new();
        let xs: Vec<f64> = (0..n)
            .map(|_| X_RANGE.0 + rng.unit() * (X_RANGE.1 - X_RANGE.0))
            .collect();
        let ys: Vec<f64> = (0..n)
            .map(|_| Y_RANGE.0 + rng.unit() * (Y_RANGE.1 - Y_RANGE.0))
            .collect();

        let view = if polar {
            let comp = || {
                Composition::empty(1, 2)
                    .place(1, 1, Span::cell(), Patch::new("polar"))
                    .place(1, 2, Span::cell(), Patch::new("cartesian"))
            };
            let mut polar_plot = Plot::new(&comp(), "polar")
                .projection(Projection::polar())
                .bind("x", "time")
                .bind("y", "price")
                .interact(PanZoom::new());
            polar_plot.set_title(
                "Drag round to rotate, in or out to pan the radius, \
                 scroll to zoom, double-click to reset",
            );
            // A radius axis along the 12 o'clock spoke and an angular
            // axis on the outer ring — both draggable: along the spoke
            // pans the radius, around the ring rotates theta.
            polar_plot.add_axis(
                Axis::rail("price", AxisPlacement::PolarRadius { theta_frac: 0.0 }).title("price"),
            );
            polar_plot.add_axis(
                Axis::rail("time", AxisPlacement::PolarAngular(PolarRing::Outer)).title("time"),
            );
            let mut twin = Plot::new(&comp(), "cartesian")
                .bind("x", "time")
                .bind("y", "price")
                .interact(PanZoom::new());
            twin.set_title("The same two scales, cartesian");
            twin.add_axis(
                Axis::rail("time", AxisPlacement::Cartesian(AxisSide::Bottom)).title("time"),
            );
            twin.add_axis(
                Axis::rail("price", AxisPlacement::Cartesian(AxisSide::Left)).title("price"),
            );
            PlotComposition::new(&comp())
                // The angular scale censors: rotate a point past the
                // domain edge and it disappears — in the disk instead
                // of wrapping, in the twin instead of clipping.
                .add_scale(
                    "time",
                    scale::continuous(X_RANGE.0..=X_RANGE.1).with_oob(OobPolicy::Censor),
                )
                .add_scale("price", scale::continuous(Y_RANGE.0..=Y_RANGE.1))
                .with_plot(polar_plot)
                .with_plot(twin)
        } else {
            let comp = || Composition::empty(1, 1).place(1, 1, Span::cell(), Patch::new("panel"));
            let mut plot = Plot::new(&comp(), "panel")
                .bind("x", "time")
                .bind("y", "price")
                .interact(PanZoom::new());
            plot.set_title("Scroll or pinch to zoom, drag to pan, double-click to reset");
            plot.add_axis(Axis::rail(
                "time",
                AxisPlacement::Cartesian(AxisSide::Bottom),
            ));
            plot.add_axis(Axis::rail(
                "price",
                AxisPlacement::Cartesian(AxisSide::Left),
            ));
            PlotComposition::new(&comp())
                .add_scale("time", scale::continuous(X_RANGE.0..=X_RANGE.1))
                .add_scale("price", scale::continuous(Y_RANGE.0..=Y_RANGE.1))
                .with_plot(plot)
        };

        let mut demo = Self {
            view,
            xs,
            ys,
            hovered: None,
        };
        demo.rebuild_geom();
        demo
    }

    /// Rebuild the point geom so the hovered row draws larger and in the
    /// highlight color.
    fn rebuild_geom(&mut self) {
        // Ids start at 1: `pick_id` 0 means "occlude but report no hit".
        let ids: Vec<f64> = (1..=self.xs.len()).map(|i| i as f64).collect();
        let sizes: Vec<f64> = ids
            .iter()
            .map(|id| {
                if Some(*id as u32) == self.hovered {
                    HOVER_SIZE
                } else {
                    BASE_SIZE
                }
            })
            .collect();
        let fills: Vec<Color> = ids
            .iter()
            .map(|id| {
                if Some(*id as u32) == self.hovered {
                    rgb8(220, 90, 70)
                } else {
                    rgb8(70, 120, 220)
                }
            })
            .collect();

        // Every plot shows the same rows, so a hover in one panel
        // highlights the row in all of them.
        let patch_ids: Vec<String> = self.view.plots().map(|(id, _)| id.to_string()).collect();
        for patch_id in &patch_ids {
            let (xs, ys) = (self.xs.clone(), self.ys.clone());
            let (ids, sizes, fills) = (ids.clone(), sizes.clone(), fills.clone());
            self.view.update_plot(patch_id, |plot| {
                let existing: Vec<_> = plot.geom_ids().collect();
                for id in existing {
                    plot.remove_geom(id);
                }
                plot.add_geom(
                    PointGeom::builder()
                        .set("x", xs)
                        .set("y", ys)
                        .set("fill", fills)
                        .set("size", sizes)
                        .set("pick_id", ids)
                        .build(),
                );
            });
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let polar = args.iter().any(|arg| arg == "polar");
    let points = match args.iter().find(|arg| arg.parse::<usize>().is_ok()) {
        Some(arg) => arg.parse().expect("point count must be a positive integer"),
        None => DEFAULT_POINTS,
    };
    let backend =
        pick_backend(args.iter().find_map(|arg| {
            (arg != "polar" && arg.parse::<usize>().is_err()).then_some(arg.as_str())
        }));
    println!(
        "drawing {points} points on {backend:?}; \
         the compute-shader cap is {MAX_DRAW_INFO_WORDS} draws per scene"
    );

    let config = WindowConfig::new("hephaestus — live plot")
        .size(900, 560)
        .background(rgb8(248, 248, 252))
        .picking(true)
        .backend(backend);

    if let Err(err) = run(config, Demo::new(points, polar)) {
        eprintln!("window: {err}");
        std::process::exit(1);
    }
}

/// Resolve the backend named on the command line.
///
/// `hybrid` only selects in a build that compiled it in, so an unavailable
/// name is reported rather than silently falling back to the other backend.
fn pick_backend(arg: Option<&str>) -> Backend {
    match arg {
        #[cfg(feature = "vello-hybrid")]
        Some("hybrid") => Backend::Hybrid,
        Some(other) if other != "vello" => {
            panic!("unknown backend {other:?}; expected `vello` or `hybrid`")
        }
        _ => Backend::default(),
    }
}
