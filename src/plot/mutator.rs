//! Scene mutation at the plot layer: per-plot, per-geom and
//! per-composition switches over the low-level [`SceneMutator`] hook.
//!
//! The attachment levels mirror the filter API's
//! ([`Plot::filter`](crate::plot::Plot::filter) and friends): a plot
//! attaches a mutator with [`Plot::mutator`](crate::plot::Plot::mutator)
//! — or a geom with
//! [`Plot::geom_mutator`](crate::plot::Plot::geom_mutator), a whole
//! figure with
//! [`PlotComposition::mutator`](crate::plot::PlotComposition::mutator) —
//! and every draw pass routes that part of the scene through it.
//! Composition-level chrome and other plots are unaffected by a plot's
//! mutator. Where a mutator and a filter attach at the same level, the
//! mutator wraps inside the filter layer, so the filter post-processes
//! the mutated geometry.

pub use crate::scene::mutate::{MutatedScene, SceneMutator};
pub use crate::scene::sketch::{Sketch, SketchFill};
