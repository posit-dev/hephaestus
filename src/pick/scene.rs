//! [`PickIndexScene`] — the scene wrapper that builds a [`PickIndex`] as a
//! drawing goes past.
//!
//! It is a [`SceneBuilder`] wrapping a [`SceneBuilder`], and each renderer's
//! `Renderer::Scene` is one of these, so picking is something a scene has
//! rather than something a backend implements. That is what lets a vector
//! backend, or a build with no renderer at all, hit-test the same way a GPU
//! one does.

use std::cell::Cell;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::rc::Rc;

use crate::geometry::Affine;

use crate::blend::BlendMode;
use crate::brush::{Brush, Image, Sampling};
use crate::geometry::{Point, Rect};
use crate::mesh::Mesh;
use crate::path::{FillRule, Path};
use crate::pick::{Hit, PickId, PickIndex, PickScope};
use crate::scene::{GlyphRun, SceneBuilder};
use crate::stroke::Stroke;
use crate::text::rich::RichTextRun;

/// A scene that records a hit index alongside whatever it draws.
///
/// Every call is forwarded to the wrapped scene unchanged, so the picture is
/// identical whether or not indexing is on. When `enabled` is false the
/// wrapper costs one predictable branch per draw call and records nothing.
#[derive(Debug)]
pub struct PickIndexScene<S> {
    inner: S,
    index: PickIndex,
    enabled: bool,
    /// Rich-text labels drawn this frame, retained for in-place
    /// editing. A run is shared behind an `Rc` with the cache that
    /// shaped it, so the list is pinned to the thread that recorded it
    /// and the scene stays `Send`.
    rich_labels: ThreadBound<Vec<RichLabel>>,
}

/// A drawn rich-text label whose layout is retained for in-place
/// editing.
struct RichLabel {
    /// Scope node the label was drawn inside — the same identity a
    /// [`Hit`](crate::pick::Hit) carries.
    scope: crate::pick::scope::ScopeNode,
    /// The shaped run, retained.
    run: Rc<RichTextRun>,
    /// Run-local → device-px transform (anchor and caller transform
    /// folded in).
    to_device: Affine,
}

// `Debug` by hand: `RichTextRun` has none.
impl std::fmt::Debug for RichLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RichLabel")
            .field("scope", &self.scope)
            .field("to_device", &self.to_device)
            .finish_non_exhaustive()
    }
}

/// A value only ever touched on the thread that created it, so the
/// value may hold thread-confined handles (`Rc`, `RefCell`) without
/// making its owner `!Send`.
///
/// Moving it to another thread is allowed; using it there is not. Off
/// the owning thread it reads as absent, the first mutable access
/// abandons the stale value and starts a fresh one bound to the new
/// thread, and dropping it leaks rather than drops. The stale value is
/// therefore never cloned, dereferenced or dropped anywhere but its own
/// thread. It is never `Sync`, so a shared borrow cannot cross threads
/// either.
struct ThreadBound<T> {
    owner: std::thread::ThreadId,
    value: ManuallyDrop<T>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: every access to `value` — read, write or drop — first checks
// that the current thread is `owner`, and a value found on any other
// thread is leaked, never touched. `ThreadId`s are never reused, so a
// match means the value is on the thread that created it. The type is
// `!Sync`, so no `&ThreadBound` exists on a thread it was not moved to.
unsafe impl<T> Send for ThreadBound<T> {}

impl<T: Default> ThreadBound<T> {
    /// A default value bound to the current thread.
    fn new() -> Self {
        Self {
            owner: std::thread::current().id(),
            value: ManuallyDrop::new(T::default()),
            _not_sync: PhantomData,
        }
    }

    /// True when the current thread owns the value.
    fn on_owner(&self) -> bool {
        self.owner == std::thread::current().id()
    }

    /// The value, or `None` off its owning thread.
    fn get(&self) -> Option<&T> {
        self.on_owner().then_some(&*self.value)
    }

    /// The value, rebinding to a fresh default on the current thread
    /// when another thread owns it — the stale value is leaked, since it
    /// may only be dropped where it was made.
    fn get_mut(&mut self) -> &mut T {
        if !self.on_owner() {
            self.owner = std::thread::current().id();
            // Overwriting a `ManuallyDrop` does not drop the old value.
            self.value = ManuallyDrop::new(T::default());
        }
        &mut self.value
    }
}

impl<T> Drop for ThreadBound<T> {
    fn drop(&mut self) {
        if self.owner == std::thread::current().id() {
            // SAFETY: `value` is dropped once, here, and never read again.
            unsafe { ManuallyDrop::drop(&mut self.value) }
        }
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for ThreadBound<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.owner == std::thread::current().id() {
            self.value.fmt(f)
        } else {
            f.write_str("<owned by another thread>")
        }
    }
}

impl<S: SceneBuilder> PickIndexScene<S> {
    /// Wrap `inner`. `enabled` decides whether anything is indexed —
    /// filling the index is not free, so a host that never queries should
    /// pass `false`.
    pub fn new(inner: S, enabled: bool) -> Self {
        Self {
            inner,
            index: PickIndex::new(),
            enabled,
            rich_labels: ThreadBound::new(),
        }
    }

    /// The rich-text labels drawn this frame, in draw order: scope
    /// path, retained layout, and run-local → device-px transform.
    /// Empty on scenes created with `enabled: false`, and on a thread
    /// other than the one that drew the frame.
    pub fn rich_labels(
        &self,
    ) -> impl Iterator<Item = (crate::pick::PickPath<'_>, &Rc<RichTextRun>, Affine)> + '_ {
        self.rich_labels
            .get()
            .into_iter()
            .flatten()
            .map(|l| (self.index.scope_path(l.scope), &l.run, l.to_device))
    }

    /// The index built by the most recent drawing.
    pub fn index(&self) -> &PickIndex {
        &self.index
    }

    /// Whether draws are being indexed.
    pub fn indexes(&self) -> bool {
        self.enabled
    }

    /// Borrow the wrapped scene.
    pub fn inner(&self) -> &S {
        &self.inner
    }

    /// Borrow the wrapped scene mutably.
    pub fn inner_mut(&mut self) -> &mut S {
        &mut self.inner
    }

    /// Unwrap, discarding the index.
    pub fn into_inner(self) -> S {
        self.inner
    }

    /// Split into the wrapped scene and the recorded index, for a caller
    /// that answers queries against the frame after the scene is spent.
    pub fn into_parts(self) -> (S, crate::pick::PickIndex) {
        (self.inner, self.index)
    }

    /// Every hit at `p`, topmost first. See [`PickIndex::hits_at`].
    pub fn hits_at(&self, p: Point) -> Vec<Hit<'_>> {
        self.index.hits_at(p)
    }

    /// The topmost authoring id at `p`. See [`PickIndex::pick_at`].
    pub fn pick_at(&self, p: Point) -> Option<u32> {
        self.index.pick_at(p)
    }

    /// Every hit whose bounds intersect `rect`. See [`PickIndex::hits_in`].
    pub fn hits_in(&self, rect: Rect) -> Vec<Hit<'_>> {
        self.index.hits_in(rect)
    }

    /// Every hit entirely inside `rect`. See [`PickIndex::hits_within`].
    pub fn hits_within(&self, rect: Rect) -> Vec<Hit<'_>> {
        self.index.hits_within(rect)
    }

    /// Lasso selection. See [`PickIndex::hits_in_path`].
    pub fn hits_in_path(&self, path: &Path, rule: FillRule) -> Vec<Hit<'_>> {
        self.index.hits_in_path(path, rule)
    }
}

impl<S: SceneBuilder> SceneBuilder for PickIndexScene<S> {
    fn clear(&mut self) {
        self.inner.clear();
        self.index.clear();
        self.rich_labels.get_mut().clear();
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
        if self.enabled {
            self.index.record_fill(rule, transform, path, pick_id);
        }
        self.inner
            .fill(rule, transform, brush, brush_transform, path, pick_id);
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
        if self.enabled {
            self.index.record_stroke(stroke, transform, path, pick_id);
        }
        self.inner
            .stroke(stroke, transform, brush, brush_transform, path, pick_id);
    }

    fn draw_image(
        &mut self,
        image: &Image,
        transform: Affine,
        sampling: Sampling,
        alpha: f32,
        pick_id: PickId,
    ) {
        if self.enabled {
            self.index.record_image(image, transform, pick_id);
        }
        self.inner
            .draw_image(image, transform, sampling, alpha, pick_id);
    }

    fn draw_glyphs(&mut self, run: &GlyphRun<'_>, pick_id: PickId) {
        if self.enabled {
            self.index.record_glyphs(run, pick_id);
        }
        self.inner.draw_glyphs(run, pick_id);
    }

    fn draw_mesh(&mut self, mesh: &Mesh, transform: Affine, pick_id: PickId) {
        if self.enabled {
            self.index.record_mesh(mesh, transform, pick_id);
        }
        self.inner.draw_mesh(mesh, transform, pick_id);
    }

    fn push_layer(&mut self, blend: BlendMode, alpha: f32, transform: Affine, clip: &Path) {
        if self.enabled {
            self.index.push_clip(transform, clip);
        }
        self.inner.push_layer(blend, alpha, transform, clip);
    }

    fn push_filter_layer(&mut self, filter: crate::filter::Filter, transform: Affine, clip: &Path) {
        // The index answers about geometry, so a filter's blur or shadow
        // does not widen a hit target: the clip is what clips, as with an
        // unfiltered layer.
        if self.enabled {
            self.index.push_clip(transform, clip);
        }
        self.inner.push_filter_layer(filter, transform, clip);
    }

    fn pop_layer(&mut self) {
        if self.enabled {
            self.index.pop_clip();
        }
        self.inner.pop_layer();
    }

    fn warn(&mut self, warning: crate::scene::SceneWarning) {
        self.inner.warn(warning);
    }

    fn push_pick_scope(&mut self, scope: &PickScope) {
        if self.enabled {
            self.index.push_scope(scope);
        }
        self.inner.push_pick_scope(scope);
    }

    fn pop_pick_scope(&mut self) {
        if self.enabled {
            self.index.pop_scope();
        }
        self.inner.pop_pick_scope();
    }

    fn record_rich_label(&mut self, run: &Rc<RichTextRun>, to_device: Affine) {
        if self.enabled {
            self.rich_labels.get_mut().push(RichLabel {
                scope: self.index.current_scope(),
                run: run.clone(),
                to_device,
            });
        }
    }
}

/// Every renderer's scene is a `PickIndexScene`, so a renderer is `Send`
/// only while this holds — retained rich labels included. The helper is
/// nested in the constant: a module-level `fn` called only from a `const _`
/// trips the dead-code lint on older rustc.
const _: () = {
    const fn assert_send<T: Send>() {}
    assert_send::<PickIndexScene<crate::scene::recording::RecordingScene>>();
};

#[cfg(test)]
mod tests {
    use super::*;

    /// A pinned value reads as absent on a thread that did not make it,
    /// and a mutable access there starts afresh rather than touching it.
    #[test]
    fn a_thread_bound_value_is_invisible_off_its_thread() {
        let mut bound: ThreadBound<Vec<Rc<u32>>> = ThreadBound::new();
        let shared = Rc::new(7);
        bound.get_mut().push(Rc::clone(&shared));
        assert_eq!(bound.get().map(Vec::len), Some(1));

        let mut bound = std::thread::spawn(move || {
            assert!(bound.get().is_none());
            assert!(bound.get_mut().is_empty());
            bound
        })
        .join()
        .unwrap();

        // The clone was leaked on the other thread, never dropped there.
        assert_eq!(Rc::strong_count(&shared), 2);
        assert!(bound.get().is_none());
        assert!(bound.get_mut().is_empty());
    }
}
