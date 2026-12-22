//! Scene mutation: an official hook for rewriting draw calls on their way
//! to a backend.
//!
//! [`SceneMutator`] is the hook — one method per [`SceneBuilder`] op, each
//! forwarding to the sink unchanged by default. [`MutatedScene`] is the
//! adapter: a [`SceneBuilder`] that routes every op through a mutator
//! before it reaches the wrapped scene. A mutator may rewrite arguments,
//! drop an op, or emit more ops than it received — the sketch mutator in
//! [`crate::scene::sketch`] duplicates every stroke, which is where the
//! hand-drawn look comes from. The same slot serves recolouring,
//! path effects, or instrumentation.
//!
//! Post-processing happens at two points, and the two APIs are one
//! family: a mutator rewrites what gets drawn *before* rasterisation
//! (geometry and paint, identical on every backend, vector output
//! included); a filter layer ([`SceneBuilder::push_filter_layer`])
//! post-processes what was drawn *after* rasterisation, which needs a
//! backend that can execute it. A mutator cannot blur; a filter cannot
//! jitter a path. Where both attach at the same level — a plot, say —
//! the mutator wraps *inside* the filter layer, so the filter
//! post-processes the mutated geometry.
//!
//! The wrapped scene is usually a [`PickIndexScene`](crate::pick::PickIndexScene),
//! so a mutator's rewritten geometry is what the hit index records —
//! hover targets track the mutated picture, not the original.

use crate::blend::BlendMode;
use crate::brush::{Brush, Image, Sampling};
use crate::geometry::Affine;
use crate::mesh::Mesh;
use crate::path::{FillRule, Path};
use crate::pick::{PickId, PickScope};
use crate::scene::{GlyphRun, SceneBuilder};
use crate::stroke::Stroke;

/// A hook that rewrites [`SceneBuilder`] calls before they reach the scene
/// beneath.
///
/// Every method mirrors a [`SceneBuilder`] method, receives the sink the
/// call was headed for, and forwards unchanged by default — an
/// implementation overrides only the ops it cares about. An op may be
/// rewritten, dropped, or expanded into several sink calls.
///
/// The contract a mutator must keep: layer and pick-scope pairs stay
/// balanced (a forwarded `push_layer` needs its forwarded `pop_layer`),
/// and anything emitted must respect the same ordering rules the authoring
/// layer does. Mutators are per-drawing state: a plot holds onto one
/// across frames, so state that should not leak between frames belongs
/// behind [`Self::begin_frame`].
// The signatures mirror `SceneBuilder`'s, plus the sink the call was
// headed for — the arity is the trait surface's, not a design smell.
#[allow(clippy::too_many_arguments)]
pub trait SceneMutator {
    /// Start a new frame. `pt_to_px` is the scene's px-per-point scale
    /// (`dpi / 72.0`), so a mutator whose configuration is in points can
    /// resolve it once per frame and look identical at any dpi. Called by
    /// [`MutatedScene::new`] and again on [`SceneBuilder::clear`]. Default
    /// does nothing.
    fn begin_frame(&mut self, pt_to_px: f64) {
        let _ = pt_to_px;
    }

    /// Rewrite or forward a [`SceneBuilder::fill`] call.
    fn fill(
        &mut self,
        sink: &mut dyn SceneBuilder,
        rule: FillRule,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        sink.fill(rule, transform, brush, brush_transform, path, pick_id);
    }

    /// Rewrite or forward a [`SceneBuilder::stroke`] call.
    fn stroke(
        &mut self,
        sink: &mut dyn SceneBuilder,
        stroke: &Stroke,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        sink.stroke(stroke, transform, brush, brush_transform, path, pick_id);
    }

    /// Rewrite or forward a [`SceneBuilder::draw_image`] call.
    fn draw_image(
        &mut self,
        sink: &mut dyn SceneBuilder,
        image: &Image,
        transform: Affine,
        sampling: Sampling,
        alpha: f32,
        pick_id: PickId,
    ) {
        sink.draw_image(image, transform, sampling, alpha, pick_id);
    }

    /// Rewrite or forward a [`SceneBuilder::draw_glyphs`] call.
    fn draw_glyphs(&mut self, sink: &mut dyn SceneBuilder, run: &GlyphRun<'_>, pick_id: PickId) {
        sink.draw_glyphs(run, pick_id);
    }

    /// Rewrite or forward a [`SceneBuilder::draw_mesh`] call.
    fn draw_mesh(
        &mut self,
        sink: &mut dyn SceneBuilder,
        mesh: &Mesh,
        transform: Affine,
        pick_id: PickId,
    ) {
        sink.draw_mesh(mesh, transform, pick_id);
    }

    /// Rewrite or forward a [`SceneBuilder::push_filter_layer`] call.
    /// The filter is raster post-processing a mutator cannot reproduce,
    /// so the useful rewrites are swapping in a different filter or
    /// degrading deliberately — forwarding the contents as a plain
    /// [`Self::push_layer`] — rather than imitating the effect. A
    /// mutator that forwards this must forward the matching
    /// [`Self::pop_layer`].
    fn push_filter_layer(
        &mut self,
        sink: &mut dyn SceneBuilder,
        filter: crate::filter::Filter,
        transform: Affine,
        clip: &Path,
    ) {
        sink.push_filter_layer(filter, transform, clip);
    }

    /// Rewrite or forward a [`SceneBuilder::push_layer`] call. A mutator
    /// that forwards this must forward the matching [`Self::pop_layer`].
    fn push_layer(
        &mut self,
        sink: &mut dyn SceneBuilder,
        blend: BlendMode,
        alpha: f32,
        transform: Affine,
        clip: &Path,
    ) {
        sink.push_layer(blend, alpha, transform, clip);
    }

    /// Rewrite or forward a [`SceneBuilder::pop_layer`] call.
    fn pop_layer(&mut self, sink: &mut dyn SceneBuilder) {
        sink.pop_layer();
    }

    /// Rewrite or forward a [`SceneBuilder::push_pick_scope`] call.
    fn push_pick_scope(&mut self, sink: &mut dyn SceneBuilder, scope: &PickScope) {
        sink.push_pick_scope(scope);
    }

    /// Rewrite or forward a [`SceneBuilder::pop_pick_scope`] call.
    fn pop_pick_scope(&mut self, sink: &mut dyn SceneBuilder) {
        sink.pop_pick_scope();
    }
}

/// A [`SceneBuilder`] that routes every op through a [`SceneMutator`]
/// before it reaches the wrapped scene.
///
/// Borrow-based: the sink stays owned by its renderer (or its caller), and
/// the mutator by whoever configured it — typically a
/// [`Plot`](crate::plot::Plot), which is what makes the mutation a
/// per-plot switch rather than a global one.
pub struct MutatedScene<'a> {
    sink: &'a mut dyn SceneBuilder,
    mutator: &'a mut dyn SceneMutator,
    pt_to_px: f64,
}

impl<'a> MutatedScene<'a> {
    /// Wrap `sink` so its ops pass through `mutator`. `pt_to_px` is the
    /// scene's px-per-point scale (`dpi / 72.0`); it is handed to the
    /// mutator's [`SceneMutator::begin_frame`], which runs now.
    pub fn new(
        sink: &'a mut dyn SceneBuilder,
        mutator: &'a mut dyn SceneMutator,
        pt_to_px: f64,
    ) -> Self {
        mutator.begin_frame(pt_to_px);
        Self {
            sink,
            mutator,
            pt_to_px,
        }
    }
}

impl SceneBuilder for MutatedScene<'_> {
    fn clear(&mut self) {
        self.sink.clear();
        self.mutator.begin_frame(self.pt_to_px);
    }

    fn fill(
        &mut self,
        rule: FillRule,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        self.mutator.fill(
            self.sink,
            rule,
            transform,
            brush,
            brush_transform,
            path,
            pick_id,
        );
    }

    fn stroke(
        &mut self,
        stroke: &Stroke,
        transform: Affine,
        brush: &Brush,
        brush_transform: Option<Affine>,
        path: &Path,
        pick_id: PickId,
    ) {
        self.mutator.stroke(
            self.sink,
            stroke,
            transform,
            brush,
            brush_transform,
            path,
            pick_id,
        );
    }

    fn draw_image(
        &mut self,
        image: &Image,
        transform: Affine,
        sampling: Sampling,
        alpha: f32,
        pick_id: PickId,
    ) {
        self.mutator
            .draw_image(self.sink, image, transform, sampling, alpha, pick_id);
    }

    fn draw_glyphs(&mut self, run: &GlyphRun<'_>, pick_id: PickId) {
        self.mutator.draw_glyphs(self.sink, run, pick_id);
    }

    fn draw_mesh(&mut self, mesh: &Mesh, transform: Affine, pick_id: PickId) {
        self.mutator.draw_mesh(self.sink, mesh, transform, pick_id);
    }

    fn push_layer(&mut self, blend: BlendMode, alpha: f32, transform: Affine, clip: &Path) {
        self.mutator
            .push_layer(self.sink, blend, alpha, transform, clip);
    }

    fn push_filter_layer(&mut self, filter: crate::filter::Filter, transform: Affine, clip: &Path) {
        self.mutator
            .push_filter_layer(self.sink, filter, transform, clip);
    }

    fn pop_layer(&mut self) {
        self.mutator.pop_layer(self.sink);
    }

    fn push_pick_scope(&mut self, scope: &PickScope) {
        self.mutator.push_pick_scope(self.sink, scope);
    }

    fn pop_pick_scope(&mut self) {
        self.mutator.pop_pick_scope(self.sink);
    }

    fn warn(&mut self, warning: crate::scene::SceneWarning) {
        // A mutator rewrites draw calls, not the backend's capability
        // reports — a degradation the sink announces belongs to the
        // caller's warning channel exactly as if no mutator sat between.
        self.sink.warn(warning);
    }

    fn record_rich_label(
        &mut self,
        run: &std::rc::Rc<crate::text::rich::RichTextRun>,
        to_device: Affine,
    ) {
        // Bookkeeping rather than a draw: the label's placement is the
        // layout's, whatever the mutator does to the marks it paints.
        self.sink.record_rich_label(run, to_device);
    }
}
