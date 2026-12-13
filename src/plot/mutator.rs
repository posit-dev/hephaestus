//! Scene mutation at the plot layer: per-plot and per-geom switches over
//! the low-level [`SceneMutator`] hook.
//!
//! A plot attaches a mutator with [`Plot::set_scene_mutator`] — or a geom
//! with [`Plot::set_geom_mutator`] — and every draw pass routes that part
//! of the scene through it. Composition-level chrome (figure titles,
//! shared legends) and other plots in the composition are unaffected.
//!
//! [`Plot::set_scene_mutator`]: crate::plot::Plot::set_scene_mutator
//! [`Plot::set_geom_mutator`]: crate::plot::Plot::set_geom_mutator

pub use crate::scene::mutate::{MutatedScene, SceneMutator};
pub use crate::scene::sketch::{Sketch, SketchFill};

/// How much of a plot's drawing its scene mutator sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MutatorScope {
    /// Geom marks only; axes, grids, panel and labels stay untouched.
    /// Text inside geoms still passes through unchanged — that is the
    /// mutator's choice, not the scope's.
    #[default]
    Geoms,
    /// Everything the plot draws: patch background, panel chrome, frame,
    /// geoms and labels. Composition-level chrome is not the plot's and
    /// is never affected.
    Everything,
}
