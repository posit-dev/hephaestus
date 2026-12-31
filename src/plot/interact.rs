//! Declarative, cookie-cutter interactions.
//!
//! An [`Interaction`] is pure configuration attached to a [`Plot`] or a
//! [`Legend`](crate::plot::Legend): it declares that a surface accepts a
//! gesture, and [`PlotComposition::handle_event`] is the interpreter that
//! turns an [`Event`] plus the frame's [`PickIndex`] into scale
//! mutations. The host's part stays one call per event:
//!
//! ```ignore
//! let outcome = view.handle_event(&event, index);
//! for effect in outcome.effects() {
//!     // attach own logic: sync another view, persist, log…
//! }
//! if outcome.needs_redraw() {
//!     ctx.request_redraw();
//! }
//! ```
//!
//! Nothing is consumed: the event is borrowed, so a host can run its own
//! logic before, after, or instead of the interpreter, and the outcome
//! reports everything the interpreter changed.
//!
//! The surface a gesture starts on decides what it steers: a panel
//! steers the plot's position scales, an axis rail steers the rail's
//! scale alone, a colorbar steers its material scale, and anywhere else
//! steers nothing. A panel whose plot projects polar decomposes
//! gestures around the inscribed disk rather than along the screen
//! axes: a tangential drag rotates the theta scale and a radial one
//! pans the radius scale. The domain arithmetic itself lives in the
//! scales crate ([`zoom_domain`] / [`pan_domain`]); this module
//! resolves surfaces, fractions and specs.

use std::collections::HashMap;

use crate::event::{DragPhase, Event, Key, KeyPhase, MouseButton, ScrollDelta};
use crate::geometry::{Point, Rect};
use crate::pick::PickIndex;
use crate::plot::composition::PlotComposition;
use crate::plot::pick::{PlotPart, PlotPath};
use crate::plot::projection::Projection;
use crate::scales::{pan_domain, zoom_domain, InputRange};

// ─── Spec ─────────────────────────────────────────────────────────────

/// A behavior a [`Plot`] or [`Legend`](crate::plot::Legend) declares for
/// its surfaces.
///
/// The enum, not the behavior, is the attachment point, so the
/// vocabulary can grow (`BrushSelect`, `Tooltip`, …) without new
/// plumbing.
#[derive(Clone, Debug, PartialEq)]
pub enum Interaction {
    /// Pan and zoom the scales behind a surface.
    PanZoom(PanZoom),
}

impl From<PanZoom> for Interaction {
    fn from(spec: PanZoom) -> Self {
        Interaction::PanZoom(spec)
    }
}

/// Pan and zoom the scales behind a plot's panel and axis rails, or a
/// legend's colorbar.
///
/// `PanZoom::new()` is the cookie-cutter case: drag pans, scroll and
/// pinch zoom around the cursor, double-click resets to the domain the
/// scale had before the first gesture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanZoom {
    /// Which position dims a panel gesture steers. Rails and colorbars
    /// are one-dimensional surfaces and steer their own scale regardless.
    pub dims: Dims,
    /// Which surfaces accept the gesture. `RailsOnly` leaves the panel
    /// inert, freeing it for an interaction of another kind (brushing).
    pub surfaces: Surfaces,
    /// Whether drag pans. Independent of `zoom`.
    pub pan: bool,
    /// Whether scroll and pinch zoom. Independent of `pan`.
    pub zoom: bool,
    /// Smallest domain span a zoom may reach, in domain units. `None`
    /// leaves zooming-in unbounded.
    pub min_span: Option<f64>,
    /// Largest domain span a zoom may reach, in domain units. `None`
    /// leaves zooming-out unbounded. Should exceed `min_span` when both
    /// are set; if it does not, the zoom clamps to `max_span`.
    pub max_span: Option<f64>,
    /// Domain window the horizontal dim's scale must stay inside, as
    /// `(low, high)` domain values — a drag stalls at the edge and a
    /// zoom-out never exceeds it. Per-dim because one spec steers two
    /// scales whose domains differ; on a polar plot the horizontal dim
    /// is theta. `None` leaves the dim unbounded.
    pub x_bounds: Option<(f64, f64)>,
    /// Domain window the vertical dim's scale must stay inside; on a
    /// polar plot the vertical dim is the radius. `None` leaves the
    /// dim unbounded.
    pub y_bounds: Option<(f64, f64)>,
    /// What a scroll-wheel or trackpad scroll gesture does. Pinch always
    /// zooms regardless.
    pub scroll: ScrollBehavior,
    /// What restores the home domain.
    pub reset: Reset,
}

impl PanZoom {
    /// The default spec: both dims, panel and rails, pan and zoom,
    /// double-click reset.
    pub fn new() -> Self {
        Self {
            dims: Dims::Both,
            surfaces: Surfaces::PanelAndRails,
            pan: true,
            zoom: true,
            min_span: None,
            max_span: None,
            x_bounds: None,
            y_bounds: None,
            scroll: ScrollBehavior::Zoom,
            reset: Reset::DoubleClick,
        }
    }

    /// Which position dims a panel gesture steers.
    pub fn dims(mut self, dims: Dims) -> Self {
        self.dims = dims;
        self
    }

    /// Which surfaces accept the gesture.
    pub fn surfaces(mut self, surfaces: Surfaces) -> Self {
        self.surfaces = surfaces;
        self
    }

    /// Whether drag pans.
    pub fn pan(mut self, pan: bool) -> Self {
        self.pan = pan;
        self
    }

    /// Whether scroll and pinch zoom.
    pub fn zoom(mut self, zoom: bool) -> Self {
        self.zoom = zoom;
        self
    }

    /// Smallest domain span a zoom may reach, in domain units.
    pub fn min_span(mut self, min_span: f64) -> Self {
        self.min_span = Some(min_span);
        self
    }

    /// Largest domain span a zoom may reach, in domain units.
    pub fn max_span(mut self, max_span: f64) -> Self {
        self.max_span = Some(max_span);
        self
    }

    /// Domain window the horizontal dim's scale must stay inside, in
    /// domain values. The window keeps its span at the edge: a drag
    /// stalls, a zoom-out clamps. On a polar plot this bounds theta.
    pub fn x_bounds(mut self, low: f64, high: f64) -> Self {
        self.x_bounds = Some((low, high));
        self
    }

    /// Domain window the vertical dim's scale must stay inside. On a
    /// polar plot this bounds the radius.
    pub fn y_bounds(mut self, low: f64, high: f64) -> Self {
        self.y_bounds = Some((low, high));
        self
    }

    /// The bounds for one gesture axis, if set.
    fn bounds_for(&self, axis: Axis2) -> Option<(f64, f64)> {
        match axis {
            Axis2::H => self.x_bounds,
            Axis2::V => self.y_bounds,
        }
    }

    /// What a scroll-wheel or trackpad scroll gesture does.
    pub fn scroll(mut self, scroll: ScrollBehavior) -> Self {
        self.scroll = scroll;
        self
    }

    /// What restores the home domain.
    pub fn reset(mut self, reset: Reset) -> Self {
        self.reset = reset;
        self
    }
}

/// Which position dims a panel gesture steers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dims {
    /// Both x and y.
    #[default]
    Both,
    /// Only x.
    X,
    /// Only y.
    Y,
}

/// Which of a plot's surfaces accept a [`PanZoom`] gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surfaces {
    /// The panel and every axis rail.
    #[default]
    PanelAndRails,
    /// Only the panel.
    PanelOnly,
    /// Only the axis rails, leaving the panel inert so another
    /// interaction can claim it.
    RailsOnly,
}

/// What a scroll gesture steers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollBehavior {
    /// Scroll zooms around the cursor — a notched wheel's natural reading.
    #[default]
    Zoom,
    /// Scroll pans, content following the fingers — a trackpad's
    /// two-finger drag. Both axes of the delta are used.
    Pan,
}

/// What restores a steered scale's home domain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reset {
    /// A double-click over a steered surface.
    #[default]
    DoubleClick,
    /// Nothing; the home domain is only reachable through the API.
    Never,
}

// ─── Outcome ──────────────────────────────────────────────────────────

/// What the interpreter did with one event.
#[derive(Clone, Debug, Default)]
pub struct InteractionOutcome {
    redraw: bool,
    /// The event engaged an interaction even though nothing visible
    /// changed yet — a drag beginning. Hosts use this to claim the
    /// gesture (capture the pointer, suppress native drags) before the
    /// first change arrives.
    consumed: bool,
    effects: Vec<InteractionEffect>,
}

impl InteractionOutcome {
    /// Whether the event changed anything the frame shows.
    pub fn needs_redraw(&self) -> bool {
        self.redraw
    }

    /// Whether the event engaged an interaction, visibly or not.
    pub fn was_consumed(&self) -> bool {
        self.consumed
    }

    /// Everything the interpreter changed, for hosts attaching their own
    /// logic to a fired interaction.
    pub fn effects(&self) -> &[InteractionEffect] {
        &self.effects
    }
}

/// One fired interaction, with the domains it moved.
#[derive(Clone, Debug, PartialEq)]
pub enum InteractionEffect {
    /// A drag panned these scales.
    Panned(Vec<DomainChange>),
    /// A scroll or pinch zoomed these scales.
    Zoomed(Vec<DomainChange>),
    /// A reset returned these scales to their home domains.
    Reset(Vec<DomainChange>),
}

/// One scale's domain movement.
#[derive(Clone, Debug, PartialEq)]
pub struct DomainChange {
    /// The scale's registered name.
    pub scale: String,
    /// Domain before the gesture.
    pub previous: (f64, f64),
    /// Domain after the gesture.
    pub current: (f64, f64),
}

// ─── Interpreter state ────────────────────────────────────────────────

/// A gesture-steered axis: horizontal surfaces take their delta from
/// `dx`, vertical ones from `-dy`, and their anchor fraction likewise.
#[derive(Clone, Copy, PartialEq)]
enum Axis2 {
    H,
    V,
}

/// How a target's pixels turn into fractions: axis-aligned against
/// the surface rect, or decomposed around the inscribed disk for a
/// polar panel.
#[derive(Clone)]
enum TargetSpace {
    /// Horizontal or vertical fractions of the surface rect.
    Linear,
    /// Angle and radius fractions around the panel's polar geometry —
    /// a tangential drag rotates the theta scale, a radial one pans
    /// the radius scale. Carries the projection so gesture math can
    /// invert it at any cursor position.
    Polar(Projection),
}

/// One scale a surface gesture steers, with the geometry that turns
/// pixels into fractions.
#[derive(Clone)]
struct SurfaceTarget {
    /// Registered scale name.
    scale: String,
    axis: Axis2,
    /// The channel slot this scale feeds in the projection's fraction
    /// tuple — 0 for `"x"`, 1 for `"y"`. Only a polar space reads it.
    slot: usize,
    /// The surface rect fractions and deltas resolve against: the panel
    /// for a panel hit, the rail band for a rail hit, the bar for a
    /// colorbar hit.
    rect: Rect,
    space: TargetSpace,
}

/// A pan drag in progress: the grab point, and per-scale grab domains so
/// the shift is computed from a fixed reference.
struct ActiveDrag {
    origin: Point,
    /// Cursor position the last event was resolved against: a polar
    /// drag accumulates per-event deltas from here, since a delta
    /// taken all the way from the grab point wraps at half a turn.
    last: Point,
    /// The spec that accepted the drag, kept for its per-dim bounds.
    spec: PanZoom,
    /// Each steered scale, its grab-time domain, and the delta a polar
    /// drag has accumulated so far (linear drags compute theirs from
    /// `origin` instead).
    targets: Vec<(SurfaceTarget, (f64, f64), f64)>,
}

/// Runtime state the interpreter keeps between events.
#[derive(Default)]
pub(crate) struct InteractionState {
    drag: Option<ActiveDrag>,
    /// Each steered scale's domain from before its first gesture — the
    /// home a reset returns to. In-session only; a document always opens
    /// at its authored view.
    home: HashMap<String, (f64, f64)>,
    /// Last cursor position seen, the anchor keyboard gestures steer.
    /// Falls back to the first steered panel's centre when the cursor
    /// is nowhere steering.
    last_cursor: Option<Point>,
}

/// Span multiplier per wheel notch; scroll up zooms in.
const ZOOM_PER_LINE: f64 = 0.8;
/// Span multiplier per trackpad pixel.
const ZOOM_PER_PIXEL: f64 = 0.995;
/// Fraction of a surface's span one notched line pans in
/// [`ScrollBehavior::Pan`].
const PAN_PER_LINE: f64 = 0.125;
/// Fraction of a surface's span one arrow-key press pans.
const KEY_PAN_STEP: f64 = 0.25;
/// Span multiplier per `+` / `-` key press.
const KEY_ZOOM_IN: f64 = 0.8;

impl PlotComposition {
    /// Run one event through the interactions the attached plots and
    /// legends declare, against the frame's pick index.
    ///
    /// The event is borrowed, not consumed — the host is free to act on
    /// it as well — and the outcome reports every domain the interpreter
    /// moved.
    pub fn handle_event(&mut self, event: &Event, index: &PickIndex) -> InteractionOutcome {
        match *event {
            Event::CursorMoved { position } => {
                self.interaction_state.last_cursor = Some(position);
                InteractionOutcome::default()
            }
            Event::CursorLeft => {
                self.interaction_state.last_cursor = None;
                InteractionOutcome::default()
            }
            Event::Scroll { delta, position } if self.interaction_state.drag.is_none() => {
                let Some((spec, targets)) = self.resolve_surface(index, position) else {
                    return InteractionOutcome::default();
                };
                match spec.scroll {
                    ScrollBehavior::Zoom => {
                        if !spec.zoom {
                            return InteractionOutcome::default();
                        }
                        let factor = match delta {
                            ScrollDelta::Lines(v) => ZOOM_PER_LINE.powf(v.y),
                            ScrollDelta::Pixels(v) => ZOOM_PER_PIXEL.powf(v.y),
                        };
                        self.zoom_targets(&spec, &targets, position, factor)
                    }
                    ScrollBehavior::Pan => {
                        if !spec.pan {
                            return InteractionOutcome::default();
                        }
                        self.scroll_pan(&spec, &targets, delta, position)
                    }
                }
            }
            Event::Pinch { delta, position } if self.interaction_state.drag.is_none() => {
                self.zoom_at(index, position, 1.0 / (1.0 + delta))
            }
            Event::Drag {
                phase: DragPhase::Started,
                button: MouseButton::Left,
                origin,
                ..
            } => self.begin_drag(index, origin),
            Event::Drag {
                phase: DragPhase::Moved,
                position,
                ..
            } => self.drag_to(position),
            Event::Drag {
                phase: DragPhase::Ended,
                ..
            } => {
                self.interaction_state.drag = None;
                InteractionOutcome::default()
            }
            Event::DoubleClick {
                button: MouseButton::Left,
                position,
            } => self.reset_at(index, position),
            Event::Key {
                phase: KeyPhase::Down,
                key,
                ..
            } => self.key_down(index, key),
            _ => InteractionOutcome::default(),
        }
    }

    /// A key press: arrows pan, `+` / `-` zoom, `0` or Home reset, and
    /// Escape cancels a drag in flight. Pointer gestures anchor at the
    /// cursor; a key has no cursor, so it anchors at the last cursor
    /// position when that steers something and at the first steered
    /// panel's centre otherwise.
    fn key_down(&mut self, index: &PickIndex, key: Key) -> InteractionOutcome {
        if key == Key::Escape {
            // Cancelling a drag is invisible until the next gesture, but
            // the key did engage the interaction.
            return InteractionOutcome {
                consumed: self.interaction_state.drag.take().is_some(),
                ..InteractionOutcome::default()
            };
        }
        let pan_step = match key {
            Key::ArrowRight => Some((Axis2::H, -KEY_PAN_STEP)),
            Key::ArrowLeft => Some((Axis2::H, KEY_PAN_STEP)),
            Key::ArrowUp => Some((Axis2::V, -KEY_PAN_STEP)),
            Key::ArrowDown => Some((Axis2::V, KEY_PAN_STEP)),
            _ => None,
        };
        let zoom_factor = match key {
            Key::Character('+') | Key::Character('=') => Some(KEY_ZOOM_IN),
            Key::Character('-') | Key::Character('_') => Some(1.0 / KEY_ZOOM_IN),
            _ => None,
        };
        let is_reset = matches!(key, Key::Character('0') | Key::Home);
        if pan_step.is_none() && zoom_factor.is_none() && !is_reset {
            return InteractionOutcome::default();
        }
        let Some(anchor) = self.keyboard_anchor(index) else {
            return InteractionOutcome::default();
        };
        let Some((spec, targets)) = self.resolve_surface(index, anchor) else {
            return InteractionOutcome::default();
        };
        if let Some((axis, step)) = pan_step {
            if !spec.pan {
                return InteractionOutcome::default();
            }
            let mut changes = Vec::new();
            for target in &targets {
                if target.axis != axis {
                    continue;
                }
                let Some(from) = self.domain_of(&target.scale) else {
                    continue;
                };
                if let Some(change) =
                    self.pan_scale(&target.scale, from, step, spec.bounds_for(target.axis))
                {
                    changes.push(change);
                }
            }
            return outcome(InteractionEffect::Panned, changes);
        }
        if let Some(factor) = zoom_factor {
            if !spec.zoom {
                return InteractionOutcome::default();
            }
            return self.zoom_targets(&spec, &targets, anchor, factor);
        }
        if spec.reset != Reset::DoubleClick {
            return InteractionOutcome::default();
        }
        self.reset_targets(&targets)
    }

    /// Where a keyboard gesture steers: the last cursor position when it
    /// lies over a steered surface, else the centre of the first panel
    /// whose plot declares [`PanZoom`].
    fn keyboard_anchor(&self, index: &PickIndex) -> Option<Point> {
        if let Some(position) = self.interaction_state.last_cursor {
            if self.resolve_surface(index, position).is_some() {
                return Some(position);
            }
        }
        for (path, rect) in index.scan() {
            let path = PlotPath::new(path);
            if path.part() != Some(PlotPart::PanelBackground) {
                continue;
            }
            let Some((patch, ordinal)) = path.plot() else {
                continue;
            };
            let Some(spec) = self.pan_zoom_of(patch, ordinal) else {
                continue;
            };
            if spec.surfaces == Surfaces::RailsOnly {
                continue;
            }
            return Some(rect.center());
        }
        None
    }

    /// Zoom every scale the surface at `position` steers, anchored at
    /// the cursor's fraction of that scale's surface.
    fn zoom_at(&mut self, index: &PickIndex, position: Point, factor: f64) -> InteractionOutcome {
        let Some((spec, targets)) = self.resolve_surface(index, position) else {
            return InteractionOutcome::default();
        };
        if !spec.zoom {
            return InteractionOutcome::default();
        }
        self.zoom_targets(&spec, &targets, position, factor)
    }

    /// Zoom already-resolved targets, anchored at `position`'s fraction
    /// of each target's surface.
    fn zoom_targets(
        &mut self,
        spec: &PanZoom,
        targets: &[SurfaceTarget],
        position: Point,
        factor: f64,
    ) -> InteractionOutcome {
        let mut changes = Vec::new();
        for target in targets {
            let frac = surface_fraction(target, position);
            if let Some(change) = self.zoom_scale(
                &target.scale,
                frac,
                factor,
                spec.min_span,
                spec.max_span,
                spec.bounds_for(target.axis),
            ) {
                changes.push(change);
            }
        }
        outcome(InteractionEffect::Zoomed, changes)
    }

    /// Pan already-resolved targets by a scroll delta, content following
    /// the fingers: pixels resolve against the surface's extent, a
    /// notched line against [`PAN_PER_LINE`]. A polar surface reads a
    /// pixel scroll as a tiny drag from the cursor, so a trackpad's
    /// two-axis scroll rotates and dilates like the equivalent drag.
    fn scroll_pan(
        &mut self,
        spec: &PanZoom,
        targets: &[SurfaceTarget],
        delta: ScrollDelta,
        position: Point,
    ) -> InteractionOutcome {
        let mut changes = Vec::new();
        for target in targets {
            let delta_frac = match (&target.space, target.axis, delta) {
                (TargetSpace::Polar(p), _, ScrollDelta::Pixels(v)) => polar_delta(
                    p,
                    target.slot,
                    target.rect,
                    position,
                    Point::new(position.x + v.x, position.y + v.y),
                ),
                (_, Axis2::H, ScrollDelta::Lines(v)) => v.x * PAN_PER_LINE,
                (_, Axis2::V, ScrollDelta::Lines(v)) => v.y * PAN_PER_LINE,
                (_, Axis2::H, ScrollDelta::Pixels(v)) => v.x / target.rect.width(),
                (_, Axis2::V, ScrollDelta::Pixels(v)) => v.y / target.rect.height(),
            };
            if !delta_frac.is_finite() || delta_frac == 0.0 {
                continue;
            }
            let Some(from) = self.domain_of(&target.scale) else {
                continue;
            };
            if let Some(change) = self.pan_scale(
                &target.scale,
                from,
                delta_frac,
                spec.bounds_for(target.axis),
            ) {
                changes.push(change);
            }
        }
        outcome(InteractionEffect::Panned, changes)
    }

    /// Begin a pan drag, remembering the domains at the grab.
    fn begin_drag(&mut self, index: &PickIndex, origin: Point) -> InteractionOutcome {
        let Some((spec, targets)) = self.resolve_surface(index, origin) else {
            return InteractionOutcome::default();
        };
        if !spec.pan {
            return InteractionOutcome::default();
        }
        let targets = targets
            .into_iter()
            .filter_map(|target| {
                let domain = self.domain_of(&target.scale)?;
                Some((target, domain, 0.0))
            })
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return InteractionOutcome::default();
        }
        self.interaction_state.drag = Some(ActiveDrag {
            origin,
            last: origin,
            spec,
            targets,
        });
        InteractionOutcome {
            consumed: true,
            ..InteractionOutcome::default()
        }
    }

    /// Pan the drag's scales so the content follows the cursor. A
    /// linear drag resolves against the grab point; a polar drag
    /// accumulates per-event deltas, which stay small enough that the
    /// seam wrap never misreads a long drag as a short one the other
    /// way — a full turn of drag rotates a full turn.
    fn drag_to(&mut self, position: Point) -> InteractionOutcome {
        let Some(mut drag) = self.interaction_state.drag.take() else {
            return InteractionOutcome::default();
        };
        let (x_bounds, y_bounds) = (drag.spec.x_bounds, drag.spec.y_bounds);
        let mut changes = Vec::new();
        for (target, from, accumulated) in &mut drag.targets {
            let delta = match &target.space {
                TargetSpace::Linear => match target.axis {
                    Axis2::H => (position.x - drag.origin.x) / target.rect.width(),
                    Axis2::V => -(position.y - drag.origin.y) / target.rect.height(),
                },
                TargetSpace::Polar(p) => {
                    let inc = polar_delta(p, target.slot, target.rect, drag.last, position);
                    if inc.is_finite() {
                        *accumulated += inc;
                    }
                    *accumulated
                }
            };
            if !delta.is_finite() {
                continue;
            }
            let bounds = match target.axis {
                Axis2::H => x_bounds,
                Axis2::V => y_bounds,
            };
            if let Some(change) = self.pan_scale(&target.scale, *from, delta, bounds) {
                changes.push(change);
            }
        }
        drag.last = position;
        self.interaction_state.drag = Some(drag);
        outcome(InteractionEffect::Panned, changes)
    }

    /// Reset the scales the surface at `position` steers to their home
    /// domains.
    fn reset_at(&mut self, index: &PickIndex, position: Point) -> InteractionOutcome {
        let Some((spec, targets)) = self.resolve_surface(index, position) else {
            return InteractionOutcome::default();
        };
        if spec.reset != Reset::DoubleClick {
            return InteractionOutcome::default();
        }
        let mut outcome = self.reset_targets(&targets);
        // The click claims the gesture even with every scale already
        // home: a press the tracker read as a double-click starts no
        // drag, so without the claim the host never suppresses the
        // platform's native drag of whatever sits under the cursor.
        outcome.consumed = true;
        outcome
    }

    /// Return already-resolved targets to their home domains. Scales
    /// never gestured have no home and are left alone.
    fn reset_targets(&mut self, targets: &[SurfaceTarget]) -> InteractionOutcome {
        let mut changes = Vec::new();
        for target in targets {
            let Some(home) = self.interaction_state.home.get(&target.scale).copied() else {
                continue;
            };
            let previous = self.domain_of(&target.scale);
            self.update_scale(&target.scale, |s| {
                s.set_domain_continuous(home.0, home.1);
            });
            if let Some(previous) = previous {
                changes.push(DomainChange {
                    scale: target.scale.clone(),
                    previous,
                    current: home,
                });
            }
        }
        outcome(InteractionEffect::Reset, changes)
    }

    /// Current continuous domain of a registered scale.
    fn domain_of(&self, name: &str) -> Option<(f64, f64)> {
        match self.scale(name).and_then(|s| s.input_range()) {
            Some(InputRange::Continuous { min, max }) => Some((*min, *max)),
            _ => None,
        }
    }

    /// Zoom one scale's domain around a fraction of its surface,
    /// snapshotting its home domain on the first gesture.
    fn zoom_scale(
        &mut self,
        name: &str,
        anchor_frac: f64,
        factor: f64,
        min_span: Option<f64>,
        max_span: Option<f64>,
        bounds: Option<(f64, f64)>,
    ) -> Option<DomainChange> {
        let previous = self.domain_of(name)?;
        self.interaction_state
            .home
            .entry(name.to_string())
            .or_insert(previous);
        let mut current = previous;
        self.update_scale(name, |s| {
            let (mut lo, mut hi) = zoom_domain(
                previous.0,
                previous.1,
                *s.transform(),
                s.direction(),
                anchor_frac,
                factor,
            );
            // A clamped span grows or shrinks around the anchor rather
            // than snapping to the limit, so the zoom stalls smoothly.
            if let Some(min_span) = min_span {
                if hi - lo < min_span {
                    let anchor = lo + anchor_frac * (hi - lo);
                    lo = anchor - anchor_frac * min_span;
                    hi = lo + min_span;
                }
            }
            if let Some(max_span) = max_span {
                if hi - lo > max_span {
                    let anchor = lo + anchor_frac * (hi - lo);
                    lo = anchor - anchor_frac * max_span;
                    hi = lo + max_span;
                }
            }
            if let Some(bounds) = bounds {
                (lo, hi) = clamp_domain_to_bounds((lo, hi), bounds);
            }
            s.set_domain_continuous(lo, hi);
            current = (lo, hi);
        });
        (current != previous).then(|| DomainChange {
            scale: name.to_string(),
            previous,
            current,
        })
    }

    /// Pan one scale's domain from the grab-time domain given, then
    /// clamp the window into `bounds` when the spec sets them.
    fn pan_scale(
        &mut self,
        name: &str,
        from: (f64, f64),
        delta_frac: f64,
        bounds: Option<(f64, f64)>,
    ) -> Option<DomainChange> {
        let previous = self.domain_of(name)?;
        self.interaction_state
            .home
            .entry(name.to_string())
            .or_insert(previous);
        let mut current = previous;
        self.update_scale(name, |s| {
            let (mut lo, mut hi) =
                pan_domain(from.0, from.1, *s.transform(), s.direction(), delta_frac);
            if let Some(bounds) = bounds {
                (lo, hi) = clamp_domain_to_bounds((lo, hi), bounds);
            }
            s.set_domain_continuous(lo, hi);
            current = (lo, hi);
        });
        (current != previous).then(|| DomainChange {
            scale: name.to_string(),
            previous,
            current,
        })
    }

    /// The target a polar axis steers: its own scale through the
    /// projection — a radius axis along its spoke, an angular axis
    /// around its ring. Fractions resolve against the plot's panel
    /// rect, not the axis part's bounds. `None` when the hit axis is
    /// cartesian or its plot doesn't project polar.
    fn polar_axis_target(
        &self,
        index: &PickIndex,
        path: &PlotPath,
        patch: &str,
        ordinal: u32,
        scale: &str,
    ) -> Option<SurfaceTarget> {
        let plot = self.plot_at_ref(patch, ordinal)?;
        let Projection::Polar(polar) = plot.projection_ref() else {
            return None;
        };
        let axis_id = path.axis()?;
        let placement = plot
            .axes()
            .iter()
            .find(|axis| axis.id() == Some(axis_id))?
            .placement();
        // Mirror theta_r_from_xy's routing: theta feeds slot 0 and
        // radius slot 1 unless the channels are swapped.
        let swapped = polar.angle_channel() == "y" || polar.radius_channel() == "x";
        use crate::plot::chrome::axis::AxisPlacement;
        let (slot, axis) = match placement {
            AxisPlacement::PolarRadius { .. } => (usize::from(!swapped), Axis2::V),
            AxisPlacement::PolarAngular(_) => (usize::from(swapped), Axis2::H),
            AxisPlacement::Cartesian(_) => return None,
        };
        Some(SurfaceTarget {
            scale: scale.to_string(),
            axis,
            slot,
            rect: panel_rect(index, patch, ordinal)?,
            space: TargetSpace::Polar(plot.projection_ref().clone()),
        })
    }

    /// What a gesture at `position` steers: the spec that owns the
    /// surface, and the scales behind it with the geometry fractions and
    /// deltas resolve against. The topmost decisive hit wins.
    fn resolve_surface(
        &self,
        index: &PickIndex,
        position: Point,
    ) -> Option<(PanZoom, Vec<SurfaceTarget>)> {
        for hit in index.hits_at(position) {
            let path = PlotPath::new(hit.path);
            match path.part() {
                Some(
                    PlotPart::AxisRail
                    | PlotPart::AxisLine
                    | PlotPart::AxisTick
                    | PlotPart::AxisMinorTick
                    | PlotPart::AxisTickLabel,
                ) => {
                    // Axis parts inside a legend belong to the legend's
                    // tick rail, which the colorbar case handles.
                    if path.legend_block().is_some() {
                        continue;
                    }
                    let scale = path.scale()?;
                    let (patch, ordinal) = path.plot()?;
                    let spec = self.pan_zoom_of(patch, ordinal)?;
                    if spec.surfaces == Surfaces::PanelOnly {
                        continue;
                    }
                    // A polar axis runs inside the panel — a spoke or
                    // a ring — and steers its own scale through the
                    // projection rather than along a screen axis.
                    if let Some(target) =
                        self.polar_axis_target(index, &path, patch, ordinal, scale)
                    {
                        return Some((spec, vec![target]));
                    }
                    let axis = match path.region_name() {
                        Some("axis_bottom") | Some("axis_top") => Axis2::H,
                        _ => Axis2::V,
                    };
                    return Some((
                        spec,
                        vec![SurfaceTarget {
                            scale: scale.to_string(),
                            axis,
                            slot: 0,
                            rect: hit.bounds,
                            space: TargetSpace::Linear,
                        }],
                    ));
                }
                Some(PlotPart::ColorbarBar) => {
                    let scale = path.scale()?;
                    let spec = self.pan_zoom_of_legend(path.plot(), scale)?;
                    let axis = if hit.bounds.height() >= hit.bounds.width() {
                        Axis2::V
                    } else {
                        Axis2::H
                    };
                    return Some((
                        spec,
                        vec![SurfaceTarget {
                            scale: scale.to_string(),
                            axis,
                            slot: 0,
                            rect: hit.bounds,
                            space: TargetSpace::Linear,
                        }],
                    ));
                }
                Some(PlotPart::PanelBackground) => {
                    let (patch, ordinal) = path.plot()?;
                    let spec = self.pan_zoom_of(patch, ordinal)?;
                    if spec.surfaces == Surfaces::RailsOnly {
                        continue;
                    }
                    let plot = self.plot_at_ref(patch, ordinal)?;
                    // A polar panel steers the same two scales, but
                    // gestures decompose around the disk rather than
                    // along the screen axes.
                    let space = match plot.projection_ref() {
                        Projection::Polar(_) => TargetSpace::Polar(plot.projection_ref().clone()),
                        _ => TargetSpace::Linear,
                    };
                    let mut targets = Vec::new();
                    for (channel, scale) in plot.bindings() {
                        let (axis, slot) = match channel {
                            "x" if spec.dims != Dims::Y => (Axis2::H, 0),
                            "y" if spec.dims != Dims::X => (Axis2::V, 1),
                            _ => continue,
                        };
                        targets.push(SurfaceTarget {
                            scale: scale.to_string(),
                            axis,
                            slot,
                            rect: hit.bounds,
                            space: space.clone(),
                        });
                    }
                    if targets.is_empty() {
                        continue;
                    }
                    return Some((spec, targets));
                }
                _ => {}
            }
        }
        None
    }
}

/// Clamp a domain window inside `bounds`, preserving its span so a
/// gesture stalls at the edge — or pinning it to the bounds when the
/// span exceeds them.
fn clamp_domain_to_bounds((lo, hi): (f64, f64), (blo, bhi): (f64, f64)) -> (f64, f64) {
    let span = hi - lo;
    if span >= bhi - blo {
        return (blo, bhi);
    }
    if lo < blo {
        (blo, blo + span)
    } else if hi > bhi {
        (bhi - span, bhi)
    } else {
        (lo, hi)
    }
}

/// The gesture's fraction along a target's axis, in output-span terms
/// (0 at the low end as drawn; device y runs down).
fn surface_fraction(target: &SurfaceTarget, position: Point) -> f64 {
    match &target.space {
        TargetSpace::Linear => match target.axis {
            Axis2::H => (position.x - target.rect.x0) / target.rect.width(),
            Axis2::V => 1.0 - (position.y - target.rect.y0) / target.rect.height(),
        },
        TargetSpace::Polar(p) => {
            // The panel rect extends past the inscribed disk, so a
            // cursor in a corner unprojects past the rim; clamping
            // keeps the anchor on the surface.
            target_slot_fraction(p, target.slot, target.rect, position).clamp(0.0, 1.0)
        }
    }
}

/// The panel rect of one plot in the frame — the geometry a polar
/// axis's fractions resolve against.
fn panel_rect(index: &PickIndex, patch: &str, ordinal: u32) -> Option<Rect> {
    index.scan().find_map(|(raw, rect)| {
        let path = PlotPath::new(raw);
        (path.part() == Some(PlotPart::PanelBackground) && path.plot() == Some((patch, ordinal)))
            .then_some(rect)
    })
}

/// One channel slot's fraction under a polar unprojection at
/// `position`.
fn target_slot_fraction(p: &Projection, slot: usize, rect: Rect, position: Point) -> f64 {
    let fracs = p.unproject(rect, position.x, position.y);
    if slot == 0 {
        fracs.0
    } else {
        fracs.1
    }
}

/// A polar pan's delta for one channel slot between two cursor
/// positions — an angular difference for the theta channel (content
/// rotates with the cursor), a radial one for the radius channel.
/// The angular difference wraps across a full circle's seam, which is
/// only sound for deltas under half a turn: callers feed it
/// consecutive event positions, never a whole drag's travel, so a
/// long drag accumulates past the wrap instead of flipping sides.
/// Non-finite when the geometry degenerates.
fn polar_delta(p: &Projection, slot: usize, rect: Rect, origin: Point, position: Point) -> f64 {
    let mut delta =
        target_slot_fraction(p, slot, rect, position) - target_slot_fraction(p, slot, rect, origin);
    if let Projection::Polar(polar) = p {
        // Mirror theta_r_from_xy's routing to find the theta slot.
        let theta_slot = if polar.angle_channel() == "y" || polar.radius_channel() == "x" {
            1
        } else {
            0
        };
        if slot == theta_slot && polar.is_full_circle() {
            delta -= delta.round();
        }
    }
    delta
}

/// An outcome from one effect's worth of domain changes; empty changes
/// mean the event did nothing.
fn outcome(
    effect: impl FnOnce(Vec<DomainChange>) -> InteractionEffect,
    changes: Vec<DomainChange>,
) -> InteractionOutcome {
    if changes.is_empty() {
        InteractionOutcome::default()
    } else {
        InteractionOutcome {
            redraw: true,
            consumed: true,
            effects: vec![effect(changes)],
        }
    }
}
