//! `Plot` — a per-patch unit of plotting state.
//!
//! A `Plot` is bound to a named patch in a user-supplied
//! [`Composition`] and stores:
//!
//! - Channel → scale-name bindings (the orchestrator's scale registry
//!   carries the actual scales).
//! - The geom list (heterogeneous `Box<dyn Geom>`).
//! - Title / subtitle / caption / axis-title text.
//! - The shape registry.
//!
//! Plot is the lower-level surface; the canonical user-facing surface
//! is the `PlotComposition` orchestrator that owns a
//! [`ScaleRegistry`] and a `HashMap<String, Plot>` and drives the full
//! `wire → solve → draw_chrome → draw_panel` flow with dirty tracking.
//! Stand-alone Plot use is supported for tests and one-off renders.
//!

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::composition::{Composition, Slot};
use crate::geometry::Rect;
use crate::scene::SceneBuilder;

use crate::plot::chrome::text::{
    axis_title_cell, draw_axis_title, draw_axis_title_markdown, draw_label_element_in_rect,
    effective_text, text_cell_for_element, text_outline_from, text_style_from, BoxMeasure,
};
use crate::shape::ShapeRegistry;

use super::geom::{Geom, GeomContext, ScaleResolver};
use super::image_registry::ImageRegistry;
use super::scale::{Scale, ScaleRegistry};
use crate::scales::input::InputRange;

use super::scale::AxisSide;
use crate::composition::Patch;
use crate::layout::Cell;

// ─── Identifiers ─────────────────────────────────────────────────────────────

/// Ways a [`Plot`] can be misconfigured. Each has a panicking
/// convenience form (`new`, `add_axis`, …) and a `try_` form that
/// returns this instead — reach for the latter when the input comes
/// from configuration rather than a literal in the calling code.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlotError {
    /// No patch with this id exists in the composition.
    UnknownPatch(String),
    /// An axis placement doesn't match the plot's projection.
    AxisProjectionMismatch {
        placement: String,
        projection: String,
    },
    /// A legend asked for [`LegendSide::InPanel`] where the anchoring
    /// panel rect isn't available.
    ///
    /// [`LegendSide::InPanel`]: crate::scales::chrome::LegendSide::InPanel
    InPanelLegendUnsupported,
    /// Two table cells claim the same grid position.
    TableCellOverlap {
        /// The patch the table is bound to.
        patch: String,
        /// The contested grid row.
        row: u16,
        /// The contested grid column.
        col: u16,
    },
    /// A table cell spans zero rows or columns.
    TableCellSpan {
        /// The patch the table is bound to.
        patch: String,
        /// The offending cell's grid row.
        row: u16,
        /// The offending cell's grid column.
        col: u16,
    },
    /// A table describes grid tracks its cells don't reach: column or
    /// row metadata past the last occupied column or row, or a cell
    /// span running past the largest grid coordinate.
    TableSpecOutOfRange {
        /// The patch the table is bound to.
        patch: String,
    },
    /// A table column's `fr` weight is zero, negative, or non-finite.
    TableColumnWeight {
        /// The patch the table is bound to.
        patch: String,
        /// The offending grid column.
        col: usize,
    },
    /// Two cells in one grid row name different body-row ordinals.
    TableRowOrdinal {
        /// The patch the table is bound to.
        patch: String,
        /// The grid row in disagreement.
        row: u16,
    },
    /// With [`Table::anatomy_chrome`] on, a title/subtitle cell sits
    /// below a body row, a caption cell above one, or a row span
    /// crosses one of those boundaries.
    ///
    /// [`Table::anatomy_chrome`]: crate::plot::table::Table::anatomy_chrome
    TableChromePlacement {
        /// The patch the table is bound to.
        patch: String,
        /// The offending cell's grid row.
        row: u16,
    },
}

impl std::fmt::Display for PlotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlotError::UnknownPatch(id) => {
                write!(f, "no patch with id {id:?} in the composition")
            }
            PlotError::AxisProjectionMismatch {
                placement,
                projection,
            } => write!(
                f,
                "axis placement {placement} is incompatible with projection {projection}"
            ),
            PlotError::InPanelLegendUnsupported => write!(
                f,
                "an in-panel legend anchors to a panel rect, which this target doesn't have"
            ),
            PlotError::TableCellOverlap { patch, row, col } => write!(
                f,
                "two cells in the table at {patch:?} claim grid position ({row}, {col})"
            ),
            PlotError::TableCellSpan { patch, row, col } => write!(
                f,
                "a cell in the table at {patch:?} spans zero rows or columns (at ({row}, {col}))"
            ),
            PlotError::TableSpecOutOfRange { patch } => write!(
                f,
                "the table at {patch:?} describes columns or rows outside the grid its cells occupy"
            ),
            PlotError::TableColumnWeight { patch, col } => write!(
                f,
                "the table at {patch:?} gives grid column {col} a non-positive or non-finite fr weight"
            ),
            PlotError::TableRowOrdinal { patch, row } => write!(
                f,
                "two cells in the table at {patch:?} share grid row {row} but name different row ordinals"
            ),
            PlotError::TableChromePlacement { patch, row } => write!(
                f,
                "the table at {patch:?} reserves anatomy chrome, so title/subtitle cells must lead and caption cells trail its rows (cell at row {row} breaks that)"
            ),
        }
    }
}

impl std::error::Error for PlotError {}

/// Stable identifier returned by [`Plot::add_geom`]. Use it with
/// [`Plot::update_geom`] / [`Plot::remove_geom`] to address a specific
/// geom later. Internal; the value isn't user-meaningful.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GeomId(u32);

impl GeomId {
    pub(crate) fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// The raw handle value. Opaque — useful only as a key, and not
    /// comparable across plots.
    pub fn raw(self) -> u32 {
        self.0
    }
}

/// How the plot's fixed-aspect constraint is enforced. Applies to
/// every projection family, with per-family interpretation:
///
/// - **Cartesian / Custom** — the constraint is the data-space ratio
///   set via [`Plot::aspect_ratio`].
/// - **Polar** — the constraint is the projection's bbox aspect (e.g.
///   `2:1` for a half-disk gauge, `1:1` for a full circle). No
///   [`Plot::aspect_ratio`] is needed; the bbox supplies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AspectMode {
    /// Lock the panel rect to match the constraint. For Cartesian /
    /// Custom that's `(x_extent * ratio, y_extent)`; for Polar that's
    /// the projection's bbox aspect. The layout solver shrinks the
    /// panel to honor it; surrounding tracks absorb the slack. This
    /// is the default and matches ggplot's `coord_fixed` /
    /// `coord_polar`.
    #[default]
    Panel,
    /// Leave the panel free to fill its layout cell; honor the
    /// constraint inside the panel instead. For Cartesian / Custom
    /// the bound x or y scale's input range is symmetrically expanded
    /// so one x-unit takes `ratio` times the screen space of one
    /// y-unit at the actual panel aspect. For Polar the inscribed
    /// disk is centred in the panel — empty space appears on the
    /// sides that don't match the bbox aspect.
    Range,
}

impl Plot {
    /// Add just the `Slot::Panel` cell to `patch`, leaving every
    /// chrome slot empty. [`Self::wire`] calls this internally; a
    /// caller that lays out its own chrome can call it directly to get
    /// the panel rect into the solved layout for
    /// [`Self::draw_panel_into`] to find.
    pub fn wire_panel(&self, patch: crate::composition::Patch) -> crate::composition::Patch {
        patch.slot(Slot::Panel, crate::layout::Cell::empty())
    }
}

// ─── Plot ────────────────────────────────────────────────────────────────────

/// How far a plot mutation's effect reaches. Ordered, so escalating a
/// dirty mark keeps the stronger of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PlotDirty {
    /// Only the plot's drawn output changes — geoms, their channels,
    /// and post-processing. Chrome measure is unaffected, so the
    /// composition's layout still holds.
    Paint,
    /// Chrome measure or scale bindings may change — titles, strips,
    /// axes, bindings. The next render re-measures and re-solves.
    Layout,
}

/// A view spec bound to a named patch. Carries channel→scale-name
/// bindings and a list of geoms; the scales themselves live in a
/// [`ScaleRegistry`] (owned by the orchestrator in the canonical flow).
pub struct Plot {
    patch_id: Arc<str>,
    /// Position of this plot within its patch's attach list. Assigned by
    /// [`PlotComposition::attach_plot`](crate::plot::PlotComposition::attach_plot);
    /// `0` for a plot driven directly, without the orchestrator. Together
    /// with `patch_id` this is the pair
    /// [`PlotComposition::update_plot_at`](crate::plot::PlotComposition::update_plot_at)
    /// addresses plots by, and the pair a pick hit reports.
    index_in_patch: u32,
    bindings: HashMap<String, String>,
    geoms: Vec<(GeomId, Box<dyn Geom>)>,
    next_geom_id: u32,

    // Chrome text.
    title: Option<String>,
    subtitle: Option<String>,
    caption: Option<String>,
    /// Stand-in text shown (greyed, italic, underlined) while the matching
    /// label slot is unset — viewer chrome, never document state.
    title_placeholder: Option<String>,
    subtitle_placeholder: Option<String>,
    caption_placeholder: Option<String>,
    /// Shape the markdown label slots for an in-place editor — viewer
    /// state, never document state. See [`Self::set_label_editing`].
    label_editing: bool,

    shapes: ShapeRegistry,
    /// Behind an `Arc` so the chrome layer can carry it into every
    /// markdown slot without a borrow that outlives the draw call.
    images: std::sync::Arc<ImageRegistry>,

    /// Axes attached to this plot. Composed explicitly via
    /// [`Self::add_axis`]; no axis is rendered unless the caller
    /// adds one. Same opt-in model as legends.
    axes: Vec<crate::plot::chrome::axis::Axis>,
    next_axis_id: u32,
    /// Axes the side-addressed setters ([`Self::set_axis_title`],
    /// [`Self::set_axis_title_placeholder`]) grew to hold a title on a
    /// side that had none. These, and only these, are removed again once
    /// they hold neither a title nor a placeholder; an axis the caller
    /// added keeps its [`AxisId`](crate::plot::chrome::axis::AxisId)
    /// however empty it is.
    grown_axes: Vec<crate::plot::chrome::axis::AxisId>,

    /// Legends attached to this plot. Composed explicitly by the
    /// caller via [`Self::add_legend`] / [`Self::add_legend_separate`].
    /// Nothing is inferred from `bindings`.
    legends: Vec<crate::plot::chrome::legend::Legend>,
    /// Next [`LegendId`] to hand out from `add_legend*`.
    next_legend_id: u32,

    /// Coordinate projection.
    projection: crate::plot::projection::Projection,

    /// Whether geoms are clipped to the projection's outline when
    /// drawn. `true` by default. When `false`, geoms can spill
    /// beyond the panel (occasionally useful for debug renders or
    /// when the outline is itself decorative). Always uses the
    /// projection's outline (rect for cartesian, circle / arc /
    /// polygon for polar) so clipping behaves consistently across
    /// projections.
    clip: bool,

    /// Filter effect over the plot's whole draw — chrome and geoms as
    /// one unit. Set with [`Self::filter`]; travels in plot documents.
    filter: Option<agalma::filter::Filter>,

    /// Whether every draw rebuilds each geom's enter / update / exit
    /// sets. Off by default: the triples describe how a frame's rows
    /// relate to the previous frame's, which nothing consumes yet, and
    /// building them costs a hash index plus a key-column snapshot per
    /// geom per frame.
    track_identity: bool,

    /// Set on mutation at the severity the mutation reaches, cleared
    /// after a draw. The orchestrator reads it after an `update_plot`
    /// closure to decide whether the plot needs redrawing only or the
    /// composition's chrome must be re-measured and re-solved.
    dirty: Option<PlotDirty>,

    /// Data-space aspect ratio for cartesian plots — how much screen
    /// space one x-axis unit takes compared to one y-axis unit. A
    /// ratio of `2.0` makes one x-unit twice as wide on screen as one
    /// y-unit is tall (matching `coord_fixed(ratio = 0.5)` in ggplot:
    /// the convention here is x:y, where ggplot's `ratio` is y/x).
    /// `None` (the default) lets the panel flex.
    ///
    /// Ignored when the projection is non-cartesian — polar
    /// projections compute their own aspect from their bounding box.
    cartesian_aspect_ratio: Option<f64>,

    /// Which strategy enforces [`Self::cartesian_aspect_ratio`].
    /// [`AspectMode::Panel`] (the default) locks the patch's panel
    /// rect; [`AspectMode::Range`] keeps the panel flexible and
    /// expands the bound x or y scale's input range at draw time.
    aspect_mode: AspectMode,

    /// Optional per-plot theme override. When set, the orchestrator
    /// merges this on top of the composition's theme before
    /// rendering this plot. `None` (the default) means the plot
    /// uses the composition's theme unchanged.
    theme_override: Option<crate::plot::theme::ThemePart>,

    /// Facet-strip labels, one per [`AxisSide`]. Indexed by
    /// [`axis_side_index`]; `None` = no strip on that side. Each
    /// `Some(text)` reserves the matching `StripTop` / `StripRight` /
    /// `StripBottom` / `StripLeft` slot and renders against the
    /// theme's `strip_background` / `strip_text` / `strip_padding`.
    strips: [Option<String>; 4],

    /// Scene mutator applied to everything this plot draws. Behind
    /// `Rc<RefCell<_>>` because most draw passes take
    /// `&self` — the mutator's per-frame state still needs `&mut`, and
    /// cloning the `Rc` lets a pass wrap the scene without holding a
    /// borrow on `self` across the call. `Plot` is deliberately not
    /// `Send` / `Sync`, so this matches the geom memo caches.
    mutator: Option<SharedMutator>,

    /// Per-geom mutators, keyed by the [`GeomId`] `add_geom` returns.
    /// Applied inside the plot-level one when both are set.
    geom_mutators: HashMap<GeomId, Box<dyn crate::scene::mutate::SceneMutator>>,
}

/// A plot-level scene mutator behind its shared handle. The `Rc` clone
/// is what lets a `&mut self` draw pass borrow the mutator without
/// holding a borrow on `self` across the call.
pub(crate) type SharedMutator = Rc<RefCell<Box<dyn crate::scene::mutate::SceneMutator>>>;

/// Wrap `scene` in a [`MutatedScene`](crate::scene::mutate::MutatedScene)
/// over `handle`'s mutator for the duration of `f`. The px-per-point
/// scale handed to the mutator is `dpi / 72.0`, the crate-wide pt → px
/// convention.
pub(crate) fn with_mutated<R>(
    handle: &SharedMutator,
    scene: &mut dyn SceneBuilder,
    dpi: f64,
    f: impl FnOnce(&mut dyn SceneBuilder) -> R,
) -> R {
    let mut guard = handle.borrow_mut();
    let mut wrapped = crate::scene::mutate::MutatedScene::new(scene, &mut **guard, dpi / 72.0);
    f(&mut wrapped)
}

/// Index into [`Plot::strips`] for the given [`AxisSide`]. Order is
/// Top / Right / Bottom / Left so iteration follows the same
/// clockwise convention used for wire / draw passes.
pub(crate) fn axis_side_index(side: AxisSide) -> usize {
    match side {
        AxisSide::Top => 0,
        AxisSide::Right => 1,
        AxisSide::Bottom => 2,
        AxisSide::Left => 3,
    }
}

/// Iteration order over all four `AxisSide` variants — used by the
/// strip wire / draw passes so the per-side loops match
/// [`axis_side_index`].
pub(crate) const STRIP_SIDES: [AxisSide; 4] = [
    AxisSide::Top,
    AxisSide::Right,
    AxisSide::Bottom,
    AxisSide::Left,
];

impl Plot {
    /// Bind a plot to the named patch in `composition`. Panics if no
    /// patch with `patch_id` exists in the composition tree. The
    /// composition reference is borrowed only for id validation; nothing
    /// about it is captured on the Plot.
    ///
    /// # Panics
    ///
    /// If `composition` has no patch with `patch_id`. Use
    /// [`Self::try_new`] to handle a caller-supplied id.
    pub fn new(composition: &Composition, patch_id: impl Into<String>) -> Self {
        match Self::try_new(composition, patch_id) {
            Ok(plot) => plot,
            Err(e) => panic!("{e}"),
        }
    }

    /// [`Self::new`] but reports an unknown patch id instead of
    /// panicking — for ids that come from configuration or user input
    /// rather than a literal in the calling code.
    pub fn try_new(
        composition: &Composition,
        patch_id: impl Into<String>,
    ) -> Result<Self, PlotError> {
        let patch_id: String = patch_id.into();
        if !composition.contains_patch_id(&patch_id) {
            return Err(PlotError::UnknownPatch(patch_id));
        }
        Ok(Self {
            patch_id: Arc::from(patch_id),
            index_in_patch: 0,
            bindings: HashMap::new(),
            geoms: Vec::new(),
            next_geom_id: 0,
            title: None,
            subtitle: None,
            caption: None,
            title_placeholder: None,
            subtitle_placeholder: None,
            caption_placeholder: None,
            label_editing: false,
            shapes: ShapeRegistry::with_builtins(),
            images: std::sync::Arc::new(ImageRegistry::new()),
            axes: Vec::new(),
            next_axis_id: 0,
            grown_axes: Vec::new(),
            legends: Vec::new(),
            next_legend_id: 0,
            projection: crate::plot::projection::Projection::Cartesian,
            clip: true,
            filter: None,
            track_identity: false,
            dirty: Some(PlotDirty::Layout),
            cartesian_aspect_ratio: None,
            aspect_mode: AspectMode::default(),
            theme_override: None,
            strips: [None, None, None, None],
            mutator: None,
            geom_mutators: HashMap::new(),
        })
    }

    /// Install a per-plot theme override. The orchestrator merges
    /// this on top of the composition's theme before rendering this
    /// plot. Chainable builder form of [`Self::set_theme_override`].
    pub fn theme_override(mut self, part: crate::plot::theme::ThemePart) -> Self {
        self.theme_override = Some(part);
        self
    }

    /// Install or clear the per-plot theme override. Flips the plot's
    /// dirty flag, since an override can change a chrome band's measure.
    pub fn set_theme_override(&mut self, part: Option<crate::plot::theme::ThemePart>) {
        self.theme_override = part;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Borrow the per-plot theme override, if any.
    pub fn theme_override_ref(&self) -> Option<&crate::plot::theme::ThemePart> {
        self.theme_override.as_ref()
    }

    /// Lock the panel's data-space aspect ratio to `ratio` (x-unit to
    /// y-unit). With `ratio = 2.0`, one x-axis unit takes up twice
    /// the screen space as one y-axis unit — equivalent to
    /// ggplot's `coord_fixed(ratio = 0.5)`. Computed against each
    /// scale's input-range extent at wire time; the patch's panel
    /// is then aspect-locked to `(x_extent * ratio, y_extent)`.
    ///
    /// Applies to [`Projection::Cartesian`](crate::plot::projection::Projection::Cartesian)
    /// and [`Projection::Custom`](crate::plot::projection::Projection::Custom),
    /// which share the same scale-extent math. Polar projections
    /// supply their own ratio from the bbox and ignore this setting —
    /// use [`Self::aspect_mode`] to control whether that bbox aspect
    /// locks the panel or merely centres the disk.
    pub fn aspect_ratio(mut self, ratio: f64) -> Self {
        self.cartesian_aspect_ratio = if ratio.is_finite() && ratio > 0.0 {
            Some(ratio)
        } else {
            None
        };
        self
    }

    /// Pick which strategy enforces the plot's fixed-aspect
    /// constraint. [`AspectMode::Panel`] (the default) locks the
    /// panel rect; [`AspectMode::Range`] keeps the panel filling its
    /// layout cell and honors the constraint inside the panel
    /// instead — for Cartesian / Custom by expanding the bound x / y
    /// scale's input range, for Polar by centring the inscribed disk
    /// in the available rect. Has no effect under Cartesian / Custom
    /// when [`Self::aspect_ratio`] is unset (no constraint to enforce
    /// either way).
    pub fn aspect_mode(mut self, mode: AspectMode) -> Self {
        self.aspect_mode = mode;
        self
    }

    /// Read the current aspect-ratio enforcement strategy.
    pub fn aspect_mode_ref(&self) -> AspectMode {
        self.aspect_mode
    }

    /// The `(width / height)` ratio this plot's panel is locked to, or
    /// `None` when it takes whatever the layout gives it.
    pub fn aspect_ratio_ref(&self) -> Option<f64> {
        self.cartesian_aspect_ratio
    }

    /// Override whether geoms are clipped to the projection's
    /// outline (default `true`). Set to `false` to let geoms spill
    /// past the panel boundary.
    pub fn clip(mut self, clip: bool) -> Self {
        self.clip = clip;
        self
    }

    /// Apply a filter to the plot as a unit — panel, chrome and geoms
    /// filtered together, as one image. "Blur / dim this whole subplot"
    /// is the use; for per-element or per-geom effects prefer the theme
    /// element's or [`GeomBuilder::filter`](crate::plot::GeomBuilder::filter)'s
    /// hook, which does not reorder anything.
    ///
    /// Note on ordering: a filtered plot draws as a unit *after* every
    /// unfiltered plot's phases, rather than interleaved with them —
    /// the same group semantics ggfx's `as_group` has. Overlapping
    /// plots should therefore not carry one.
    pub fn filter(mut self, filter: agalma::filter::Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// The filter set with [`Self::filter`], if any.
    pub fn filter_ref(&self) -> Option<&agalma::filter::Filter> {
        self.filter.as_ref()
    }

    /// Whether geoms are clipped to the projection's outline.
    pub fn is_clipped(&self) -> bool {
        self.clip
    }

    /// Rebuild each geom's key-based enter / update / exit sets on
    /// every draw (default `false`).
    ///
    /// The diff answers "which rows are the same mark as last frame",
    /// which is what identity-preserving animation interpolates along.
    /// Nothing in the draw path reads it yet — geoms snap to the
    /// current state — so it's opt-in rather than a per-frame tax on
    /// every plot.
    pub fn track_identity(mut self, track: bool) -> Self {
        self.track_identity = track;
        self
    }

    /// Whether per-geom enter / update / exit diffs are rebuilt each draw.
    pub fn tracks_identity(&self) -> bool {
        self.track_identity
    }

    /// This plot's frame in the pick-scope tree.
    ///
    /// Pushed by each `draw_*_into` rather than by the orchestrator, because
    /// those are public and documented as drivable by hand: a stand-alone
    /// caller should still get a plot frame, just a shorter path.
    fn pick_scope(&self) -> crate::pick::PickScope {
        crate::plot::pick::plot_scope(&self.patch_id, self.index_in_patch)
    }

    /// Read accessor for the bound patch id.
    pub fn patch_id(&self) -> &str {
        &self.patch_id
    }

    /// Escalate the dirty mark to at least `level` — a paint mark
    /// upgrades to layout, never the reverse.
    pub(crate) fn mark_dirty(&mut self, level: PlotDirty) {
        self.dirty = Some(self.dirty.map_or(level, |cur| cur.max(level)));
    }

    /// The strongest un-rendered mutation's reach, if any. Read by the
    /// orchestrator after an update closure to classify the change.
    pub(crate) fn dirty_level(&self) -> Option<PlotDirty> {
        self.dirty
    }

    /// Position of this plot within its patch's attach list.
    ///
    /// `(patch_id, index_in_patch)` is the pair that identifies a plot
    /// uniquely: a patch can hold several overlaid plots.
    pub fn index_in_patch(&self) -> u32 {
        self.index_in_patch
    }

    /// Set the attach-list position. Called by the orchestrator as the plot
    /// is pushed onto its patch's list.
    pub(crate) fn set_index_in_patch(&mut self, index: u32) {
        self.index_in_patch = index;
    }

    /// Borrow the coordinate projection. Defaults to
    /// [`Projection::Cartesian`](crate::plot::projection::Projection);
    /// override via [`Self::projection`].
    pub fn projection_ref(&self) -> &crate::plot::projection::Projection {
        &self.projection
    }

    /// Aspect ratio this plot wants its panel cell locked to, as a
    /// `(width, height)` ratio. `None` means "I don't care; let the
    /// layout flex".
    ///
    /// - **Cartesian without `aspect_ratio`**: `None` — flex.
    /// - **Cartesian with `aspect_ratio = r`**: `(x_extent * r,
    ///   y_extent)` so one x-unit takes `r` times the screen space
    ///   of one y-unit. Requires both `"x"` and `"y"` bindings to
    ///   resolve to continuous scales with finite extents; returns
    ///   `None` otherwise.
    /// - **Polar with `fit_to_bbox(true)`** (the default): the
    ///   projection's bbox aspect (e.g. `2:1` for a half-disk
    ///   gauge, `1:1` for a full circle), so the inscribed
    ///   projection geometry fills the panel without slack.
    /// - **Polar with `fit_to_bbox(false)`**: `1:1` (a square
    ///   panel; the largest inscribed disk fills it).
    /// - **Any projection with `aspect_mode = Range`**: `None` —
    ///   the panel flexes and the constraint is honoured inside
    ///   the panel rect at draw time.
    ///
    /// The orchestrator collects each attached plot's aspect on a
    /// patch and locks the patch to it when every plot agrees; if
    /// they disagree it leaves the patch unlocked.
    pub fn desired_panel_aspect(&self, registry: &ScaleRegistry) -> Option<(f64, f64)> {
        match &self.projection {
            crate::plot::projection::Projection::Cartesian
            | crate::plot::projection::Projection::Custom(_) => {
                // Custom shares Cartesian's aspect math — its polygon
                // outline shapes the drawing surface but does not drive
                // aspect; the bound x/y scale extents do.
                let ratio = self.cartesian_aspect_ratio?;
                // Range mode honors the ratio by expanding scale ranges
                // at draw time instead of locking the panel.
                if self.aspect_mode == AspectMode::Range {
                    return None;
                }
                let x_binding = match &self.projection {
                    crate::plot::projection::Projection::Custom(c) => c.x_channel.as_str(),
                    _ => "x",
                };
                let y_binding = match &self.projection {
                    crate::plot::projection::Projection::Custom(c) => c.y_channel.as_str(),
                    _ => "y",
                };
                // Extent in transformed (visual) space — the panel maps
                // transformed values linearly, so a non-identity transform
                // makes the data-space extent the wrong aspect driver.
                let transformed_extent = |binding: &str| -> Option<f64> {
                    let scale = self.bindings.get(binding).and_then(|n| registry.get(n))?;
                    let InputRange::Continuous { min, max } = scale.input_range()? else {
                        return None;
                    };
                    let tf = scale.transform();
                    Some(tf.forward(*max) - tf.forward(*min))
                };
                let x_extent = transformed_extent(x_binding)?;
                let y_extent = transformed_extent(y_binding)?;
                if !(x_extent > 0.0 && y_extent > 0.0) {
                    return None;
                }
                let w = x_extent * ratio;
                let h = y_extent;
                if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                    Some((w, h))
                } else {
                    None
                }
            }
            crate::plot::projection::Projection::Ternary(t) => {
                // Range mode centres the inscribed triangle in whatever
                // panel rect the layout produces — no patch lock.
                if self.aspect_mode == AspectMode::Range {
                    return None;
                }
                Some(t.natural_aspect())
            }
            crate::plot::projection::Projection::Polar(p) => {
                // Range mode centres the inscribed disk in whatever
                // panel rect the layout produces — no patch lock.
                if self.aspect_mode == AspectMode::Range {
                    return None;
                }
                if p.is_fit_to_bbox() {
                    let (min_x, min_y, max_x, max_y) = p.bounding_box_units();
                    let bbox_w = max_x - min_x;
                    let bbox_h = max_y - min_y;
                    if bbox_w.is_finite() && bbox_h.is_finite() && bbox_w > 0.0 && bbox_h > 0.0 {
                        Some((bbox_w, bbox_h))
                    } else {
                        None
                    }
                } else {
                    Some((1.0, 1.0))
                }
            }
        }
    }

    /// Set the coordinate projection (consumes self; builder-style).
    pub fn projection(mut self, p: crate::plot::projection::Projection) -> Self {
        self.projection = p;
        self
    }

    // ── Chaining (config) ──

    /// Set the plot's title, rendered in the [`Slot::Title`] chrome slot.
    pub fn title(mut self, s: impl Into<String>) -> Self {
        self.title = Some(s.into());
        self
    }

    /// Set the plot's subtitle, rendered in the [`Slot::Subtitle`] slot.
    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.subtitle = Some(s.into());
        self
    }

    /// Set the plot's caption, rendered in the [`Slot::Caption`] slot.
    pub fn caption(mut self, s: impl Into<String>) -> Self {
        self.caption = Some(s.into());
        self
    }

    /// The plot title, or `None` when unset.
    pub fn title_ref(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The plot subtitle, or `None` when unset.
    pub fn subtitle_ref(&self) -> Option<&str> {
        self.subtitle.as_deref()
    }

    /// The plot caption, or `None` when unset.
    pub fn caption_ref(&self) -> Option<&str> {
        self.caption.as_deref()
    }

    /// Set the facet-strip label on `side`. Each side has at most one
    /// strip; calling again with the same side replaces the previous
    /// label. Rendered in the matching `StripTop` / `StripRight` /
    /// `StripBottom` / `StripLeft` slot against the theme's
    /// `strip_background` / `strip_text` / `strip_padding`.
    pub fn strip(mut self, side: AxisSide, text: impl Into<String>) -> Self {
        self.strips[axis_side_index(side)] = Some(text.into());
        self
    }

    /// Install or clear the facet-strip label for `side`. `None`
    /// removes the strip (no slot reserved); `Some` installs the
    /// label. Flips the plot's dirty flag.
    pub fn set_strip(&mut self, side: AxisSide, text: Option<String>) {
        let idx = axis_side_index(side);
        if self.strips[idx] != text {
            self.strips[idx] = text;
            self.mark_dirty(PlotDirty::Layout);
        }
    }

    /// Read the facet-strip label for `side`, if any.
    pub fn strip_at(&self, side: AxisSide) -> Option<&str> {
        self.strips[axis_side_index(side)].as_deref()
    }

    /// Install a channel → scale-name binding. `channel` is an arbitrary
    /// string the geom understands; `scale_name` resolves through the
    /// orchestrator's [`ScaleRegistry`] at draw time. Replaces any
    /// previous binding for the same channel.
    pub fn bind(mut self, channel: impl Into<String>, scale_name: impl Into<String>) -> Self {
        self.bindings.insert(channel.into(), scale_name.into());
        self
    }

    /// Replace this plot's [`ShapeRegistry`]. Geoms use the registry to
    /// look up marker / terminator shapes by name at draw time.
    pub fn shape_registry(mut self, r: ShapeRegistry) -> Self {
        self.shapes = r;
        self
    }

    /// Borrow the shape registry geoms resolve marker names against.
    pub fn shape_registry_ref(&self) -> &ShapeRegistry {
        &self.shapes
    }

    /// Replace this plot's [`ShapeRegistry`] in place, for use inside a
    /// [`PlotComposition::update_plot`](crate::plot::PlotComposition::update_plot)
    /// closure.
    pub fn set_shape_registry(&mut self, r: ShapeRegistry) {
        self.shapes = r;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Mutably borrow the shape registry, to add or replace entries
    /// without discarding the built-ins already in it. Flags the layout
    /// dirty, since a replacement glyph can change a marker's extent.
    pub fn shape_registry_mut(&mut self) -> &mut ShapeRegistry {
        self.mark_dirty(PlotDirty::Layout);
        &mut self.shapes
    }

    /// Mutably borrow the image registry, to add entries without
    /// replacing the whole table. Flags the layout dirty, since an
    /// image in a label changes its measure.
    pub fn image_registry_mut(&mut self) -> &mut ImageRegistry {
        self.mark_dirty(PlotDirty::Layout);
        std::sync::Arc::make_mut(&mut self.images)
    }

    /// Replace this plot's [`ImageRegistry`].
    /// [`ImageGeom`](crate::plot::ImageGeom) uses the registry to look
    /// up raster images by name at draw time. Empty by default, so a
    /// plot that draws no images carries no pixels.
    pub fn image_registry(mut self, r: ImageRegistry) -> Self {
        self.images = std::sync::Arc::new(r);
        self
    }

    /// Borrow the image registry geoms resolve image names against.
    pub fn image_registry_ref(&self) -> &ImageRegistry {
        &self.images
    }

    /// Set the directory relative image locations resolve against (see
    /// [`ImageRegistry::set_base_dir`]), and make every image already
    /// resolved through the register — in shaped markdown as much as in
    /// an image geom — resolve again under the new base. Flips the
    /// plot's dirty flag.
    pub fn set_image_base_dir(&mut self, dir: Option<std::path::PathBuf>) {
        let mut images = (*self.images).clone();
        images.set_base_dir(dir);
        // Shaped-text caches key a run on its register's address, so the
        // register moves to a fresh allocation — made while the old one is
        // still alive, so the two cannot share an address.
        self.images = std::sync::Arc::new(images);
        for (_, geom) in &mut self.geoms {
            geom.invalidate_caches();
        }
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Replace this plot's [`ImageRegistry`] in place, for use inside a
    /// [`PlotComposition::update_plot`](crate::plot::PlotComposition::update_plot)
    /// closure.
    pub fn set_image_registry(&mut self, r: ImageRegistry) {
        self.images = std::sync::Arc::new(r);
        self.mark_dirty(PlotDirty::Layout);
    }

    // ── Mutators ──

    /// Replace the title text. Flips the plot's dirty flag.
    pub fn set_title(&mut self, s: impl Into<String>) {
        self.title = Some(s.into());
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Clear the title. Flips the plot's dirty flag.
    pub fn clear_title(&mut self) {
        self.title = None;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Replace the subtitle text. Flips the plot's dirty flag.
    pub fn set_subtitle(&mut self, s: impl Into<String>) {
        self.subtitle = Some(s.into());
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Clear the subtitle. Flips the plot's dirty flag.
    pub fn clear_subtitle(&mut self) {
        self.subtitle = None;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Replace the caption text. Flips the plot's dirty flag.
    pub fn set_caption(&mut self, s: impl Into<String>) {
        self.caption = Some(s.into());
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Clear the caption. Flips the plot's dirty flag.
    pub fn clear_caption(&mut self) {
        self.caption = None;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Set or clear the stand-in text shown while the title is unset. A
    /// placeholder participates in layout exactly like the real label but
    /// renders greyed, italic and underlined; it is viewer chrome, never
    /// written to a document. Flips the plot's dirty flag.
    pub fn set_title_placeholder(&mut self, text: Option<String>) {
        self.title_placeholder = text;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Set or clear the subtitle's placeholder stand-in. Flips the plot's
    /// dirty flag.
    pub fn set_subtitle_placeholder(&mut self, text: Option<String>) {
        self.subtitle_placeholder = text;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Set or clear the caption's placeholder stand-in. Flips the plot's
    /// dirty flag.
    pub fn set_caption_placeholder(&mut self, text: Option<String>) {
        self.caption_placeholder = text;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Shape the plot's markdown labels — title, subtitle, caption and
    /// axis titles — for in-place editing while `on`: a trailing blank
    /// line keeps the empty paragraph a caret lands on, so the slot
    /// reserves the line the typist just opened. A host turns it on for
    /// the length of an editing session; off, the labels measure as
    /// every other consumer sees them. Never written to a document.
    /// Flips the plot's dirty flag.
    pub fn set_label_editing(&mut self, on: bool) {
        self.label_editing = on;
        self.mark_dirty(PlotDirty::Layout);
    }

    /// True while the plot's labels are shaped for in-place editing.
    pub fn label_editing(&self) -> bool {
        self.label_editing
    }

    /// Set or clear the placeholder stand-in for the title of the
    /// cartesian axis on `side` — [`Self::set_axis_title`]'s ghost.
    /// Flips the dirty flag when such an axis exists.
    pub fn set_axis_title_placeholder(&mut self, side: AxisSide, text: Option<String>) {
        if let Some(axis) = self.axes.iter_mut().find(|axis| {
            matches!(
                axis.placement(),
                crate::plot::chrome::axis::AxisPlacement::Cartesian(s) if s == side
            )
        }) {
            axis.set_title_placeholder(text);
        } else if text.is_some() {
            // No axis on the side: a title-only axis holds the stand-in,
            // the same annotation path a title typed into it would take.
            // A projection mismatch (cartesian side on a polar plot)
            // simply draws nothing.
            let mut axis = crate::plot::chrome::axis::Axis::title_only(
                "",
                crate::plot::chrome::axis::AxisPlacement::Cartesian(side),
            );
            axis.set_title(None);
            axis.set_title_placeholder(text);
            if let Ok(id) = self.try_add_axis(axis) {
                self.grown_axes.push(id);
            }
        }
        self.drop_empty_title_only_axes();
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Remove the grown axes (see `grown_axes`) that carry neither a
    /// title nor a placeholder — the husk a cleared placeholder or title
    /// leaves behind would still occupy its slot.
    fn drop_empty_title_only_axes(&mut self) {
        let grown = &self.grown_axes;
        self.axes.retain(|axis| {
            axis.scale_name().is_some()
                || axis.title_or_placeholder().is_some()
                || !axis.id().is_some_and(|id| grown.contains(&id))
        });
        let axes = &self.axes;
        self.grown_axes
            .retain(|id| axes.iter().any(|axis| axis.id() == Some(*id)));
    }

    /// True when `axis` exists only to show a placeholder: grown by
    /// [`Self::set_axis_title_placeholder`] and holding no title or
    /// rail. Placeholders are editing chrome rather than content, so a
    /// saved document leaves such an axis out.
    #[cfg(feature = "document-write")]
    pub(crate) fn is_placeholder_only_axis(&self, axis: &crate::plot::chrome::axis::Axis) -> bool {
        axis.scale_name().is_none()
            && axis.title_ref().is_none()
            && axis.id().is_some_and(|id| self.grown_axes.contains(&id))
    }

    /// The text a label slot renders, and whether it is the placeholder
    /// stand-in rather than the real label.
    pub(crate) fn slot_text<'a>(
        real: &'a Option<String>,
        placeholder: &'a Option<String>,
    ) -> Option<(&'a str, bool)> {
        real.as_deref()
            .map(|t| (t, false))
            .or_else(|| placeholder.as_deref().map(|t| (t, true)))
    }

    /// Install (or replace) a channel → scale-name binding. Flips the
    /// plot's dirty flag.
    pub fn set_binding(&mut self, channel: impl Into<String>, scale_name: impl Into<String>) {
        self.bindings.insert(channel.into(), scale_name.into());
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Remove the binding for `channel`. Returns the previous scale name
    /// if any. Flips the plot's dirty flag on removal.
    pub fn unbind(&mut self, channel: &str) -> Option<String> {
        let removed = self.bindings.remove(channel);
        if removed.is_some() {
            self.mark_dirty(PlotDirty::Layout);
        }
        removed
    }

    /// Iterate over `(channel, scale_name)` pairs. Order is unspecified.
    pub fn bindings(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.bindings.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Look up the scale name bound to `channel`, if any.
    pub fn binding(&self, channel: &str) -> Option<&str> {
        self.bindings.get(channel).map(|s| s.as_str())
    }

    // ── Geom management ──

    /// Append a geom to the plot's draw order. Returns a stable
    /// [`GeomId`] for later [`Self::update_geom`] / [`Self::remove_geom`]
    /// calls.
    pub fn add_geom<G: Geom>(&mut self, geom: G) -> GeomId {
        self.add_boxed_geom(Box::new(geom))
    }

    /// Append an already-boxed geom to the plot's draw order.
    ///
    /// The counterpart to [`Self::remove_geom`], which hands back a
    /// `Box<dyn Geom>`: this is how one goes back in, whether it was
    /// taken out of another plot or built from a kind tag rather than a
    /// concrete type. The returned id is fresh — a geom does not carry
    /// its previous handle.
    pub fn add_boxed_geom(&mut self, geom: Box<dyn Geom>) -> GeomId {
        let id = GeomId::new(self.next_geom_id);
        self.next_geom_id = self.next_geom_id.wrapping_add(1);
        self.geoms.push((id, geom));
        self.mark_dirty(PlotDirty::Paint);
        id
    }

    /// Remove and return the geom with the given id, if any.
    pub fn remove_geom(&mut self, id: GeomId) -> Option<Box<dyn Geom>> {
        let idx = self.geoms.iter().position(|(g, _)| *g == id)?;
        self.mark_dirty(PlotDirty::Paint);
        Some(self.geoms.remove(idx).1)
    }

    /// Update a geom by id. Downcasts to the concrete geom type `G`;
    /// panics if the geom at `id` isn't a `G`.
    pub fn update_geom<G: Geom + 'static>(&mut self, id: GeomId, f: impl FnOnce(&mut G)) {
        for (gid, g) in self.geoms.iter_mut() {
            if *gid == id {
                let concrete = g.as_any_mut().downcast_mut::<G>().expect(
                    "Plot::update_geom: type mismatch — geom at this id is not the requested type",
                );
                f(concrete);
                self.mark_dirty(PlotDirty::Paint);
                return;
            }
        }
    }

    /// Iterate over the stable ids of every geom on this plot, in
    /// draw order.
    pub fn geom_ids(&self) -> impl Iterator<Item = GeomId> + '_ {
        self.geoms.iter().map(|(id, _)| *id)
    }

    /// Iterate over every geom on this plot with its id, in draw order.
    ///
    /// The borrow is enough to inspect a geom's channels and
    /// [`Geom::kind`]; mutation goes through [`Self::update_geom`],
    /// which keeps the diff snapshot and per-geom caches consistent.
    pub fn geoms(&self) -> impl Iterator<Item = (GeomId, &dyn Geom)> + '_ {
        self.geoms.iter().map(|(id, g)| (*id, g.as_ref()))
    }
}

// ─── ScaleResolver bridge ────────────────────────────────────────────────────

/// Resolves a geom's channel name to a scale by chaining
/// `channel → bindings → scale_name → registry → &Scale`. Built once per
/// `draw_panel_into` call and passed to each geom's [`GeomContext`].
struct PlotScaleResolver<'a> {
    bindings: &'a HashMap<String, String>,
    registry: &'a ScaleRegistry,
    /// Per-plot scale overrides keyed by scale name. Used by Range-mode
    /// aspect adjustment to inject scales with expanded input ranges
    /// without mutating the shared registry. Empty in the common case.
    overrides: &'a HashMap<String, Scale>,
}

impl<'a> ScaleResolver for PlotScaleResolver<'a> {
    fn scale_for(&self, channel: &str) -> Option<&Scale> {
        let scale_name = self.bindings.get(channel)?;
        if let Some(scale) = self.overrides.get(scale_name.as_str()) {
            return Some(scale);
        }
        self.registry.get(scale_name)
    }
}

impl Plot {
    /// Build the per-plot scale-override map for [`AspectMode::Range`].
    /// Returns an empty map when the mode is `Panel`, the projection is
    /// Polar, no aspect ratio is set, the bound x/y scales aren't
    /// continuous, or the natural extents already match the panel's
    /// visual ratio. Otherwise contains a single cloned [`Scale`] keyed
    /// by scale name with its domain expanded.
    ///
    /// Aspect is measured and the domain expanded in **transformed**
    /// (visual) space, since the panel maps transformed values linearly
    /// to pixels — a non-identity transform makes data-space extents
    /// nonlinear across the panel. The expansion is symmetric where
    /// possible; if it would cross the transform's allowed domain it
    /// degrades to a one-sided expansion that stays inside the domain
    /// (see [`expand_within_domain`]).
    fn build_aspect_overlay(
        &self,
        panel: Rect,
        registry: &ScaleRegistry,
    ) -> HashMap<String, Scale> {
        let mut overlay: HashMap<String, Scale> = HashMap::new();
        if self.aspect_mode != AspectMode::Range {
            return overlay;
        }
        let Some(ratio) = self.cartesian_aspect_ratio else {
            return overlay;
        };
        let (x_channel, y_channel) = match &self.projection {
            crate::plot::projection::Projection::Cartesian => ("x", "y"),
            crate::plot::projection::Projection::Custom(c) => {
                (c.x_channel.as_str(), c.y_channel.as_str())
            }
            crate::plot::projection::Projection::Polar(_)
            | crate::plot::projection::Projection::Ternary(_) => return overlay,
        };
        let Some(x_scale_name) = self.bindings.get(x_channel) else {
            return overlay;
        };
        let Some(y_scale_name) = self.bindings.get(y_channel) else {
            return overlay;
        };
        let Some(x_scale) = registry.get(x_scale_name) else {
            return overlay;
        };
        let Some(y_scale) = registry.get(y_scale_name) else {
            return overlay;
        };
        let Some(InputRange::Continuous {
            min: x_min,
            max: x_max,
        }) = x_scale.input_range().cloned()
        else {
            return overlay;
        };
        let Some(InputRange::Continuous {
            min: y_min,
            max: y_max,
        }) = y_scale.input_range().cloned()
        else {
            return overlay;
        };
        // Measure in transformed space — the endpoints the panel actually
        // maps linearly. NaN here (e.g. a domain endpoint outside the
        // transform's domain) fails the finite guard and skips correction.
        let x_tf = x_scale.transform();
        let y_tf = y_scale.transform();
        let x_lo_t = x_tf.forward(x_min);
        let x_hi_t = x_tf.forward(x_max);
        let y_lo_t = y_tf.forward(y_min);
        let y_hi_t = y_tf.forward(y_max);
        let x_extent = x_hi_t - x_lo_t;
        let y_extent = y_hi_t - y_lo_t;
        let panel_w = panel.x1 - panel.x0;
        let panel_h = panel.y1 - panel.y0;
        if !(x_extent.is_finite()
            && y_extent.is_finite()
            && x_extent > 0.0
            && y_extent > 0.0
            && panel_w > 0.0
            && panel_h > 0.0
            && ratio > 0.0)
        {
            return overlay;
        }
        // Honor the ratio at the actual panel aspect by matching the
        // transformed-space `x_extent / y_extent` to `panel_w / (panel_h *
        // ratio)`.
        let target = panel_w / (panel_h * ratio);
        let current = x_extent / y_extent;
        // Tight tolerance — anything beyond a few ulps is worth a
        // correction, and a zero-pad clone is harmless.
        if (current - target).abs() <= target * 1e-12 {
            return overlay;
        }
        if current < target {
            let (lo, hi) = expand_within_domain(x_lo_t, x_hi_t, y_extent * target, x_tf);
            let mut clone = x_scale.clone();
            clone.set_domain_continuous(x_tf.inverse(lo), x_tf.inverse(hi));
            overlay.insert(x_scale_name.clone(), clone);
        } else {
            let (lo, hi) = expand_within_domain(y_lo_t, y_hi_t, x_extent / target, y_tf);
            let mut clone = y_scale.clone();
            clone.set_domain_continuous(y_tf.inverse(lo), y_tf.inverse(hi));
            overlay.insert(y_scale_name.clone(), clone);
        }
        overlay
    }
}

/// Expand the transformed-space interval `[lo, hi]` to span `new_extent`,
/// keeping it centered on the original where possible. When a symmetric
/// expansion would push an endpoint past the transform's allowed domain,
/// the overshoot is redistributed onto the opposite side so the interval
/// stays inside the domain; if `new_extent` exceeds the whole allowed
/// window the result degrades to that window. Operates on transformed
/// values — callers invert back to data space.
fn expand_within_domain(
    lo: f64,
    hi: f64,
    new_extent: f64,
    transform: &crate::scales::Transform,
) -> (f64, f64) {
    let (d_lo, d_hi) = transform.allowed_domain();
    // Allowed bounds in transformed space. Every transform here is
    // monotonically increasing on its domain, so `forward` preserves order
    // (an unbounded data side maps to an infinite transformed bound, which
    // disables that clamp).
    let bound_lo = transform.forward(d_lo);
    let bound_hi = transform.forward(d_hi);
    let pad = (new_extent - (hi - lo)) * 0.5;
    let mut lo = lo - pad;
    let mut hi = hi + pad;
    if lo < bound_lo {
        hi += bound_lo - lo;
        lo = bound_lo;
    }
    if hi > bound_hi {
        lo = (lo - (hi - bound_hi)).max(bound_lo);
        hi = bound_hi;
    }
    (lo, hi)
}

// ─── Wire / draw ─────────────────────────────────────────────────────────────

/// Paint a patch's [`Slot::Background`] from `theme.background` —
/// the patch-wide band covering panel + axes + titles + padding, but not
/// the outer margin sized by `theme.margin`. `Element::Blank` skips
/// both fill and border. A table's patch background goes through the
/// same painter, so it is identical to a plot's.
pub(crate) fn paint_patch_background(
    patch_id: &str,
    scene: &mut dyn SceneBuilder,
    layout: &crate::composition::CompositionLayout,
    theme: &crate::plot::theme::Theme,
    dpi: f64,
) {
    paint_background_slot(patch_id, scene, layout, theme, dpi);
}

/// Paint the [`Slot::Background`] band solved for `owner_id` — a patch
/// or a named composition — from `theme.background`: the fill, then
/// the border under the full per-side model (widths, colors, dashes,
/// single / double style), with fill and border rounding by the same
/// corner radius. A side draws only where the background sets both a
/// width and a color. `Element::Blank`, or no solved band, paints
/// nothing.
pub(crate) fn paint_background_slot(
    owner_id: &str,
    scene: &mut dyn SceneBuilder,
    layout: &crate::composition::CompositionLayout,
    theme: &crate::plot::theme::Theme,
    dpi: f64,
) {
    let Some(bg_slot) = theme.background.as_set() else {
        return;
    };
    // Cascade background through the rect root so partial
    // overrides pick up theme.rect's dash / style / radius fields.
    let bg = bg_slot.cascade(&theme.rect);
    let Some(rect) = layout.get(owner_id, Slot::Background) else {
        return;
    };
    if rect.x1 <= rect.x0 || rect.y1 <= rect.y0 {
        return;
    }
    use crate::geometry::Shape as _;
    let radius_px = crate::plot::chrome::panel::rect_element_corner_radius_px(
        &bg,
        dpi,
        crate::plot::theme::LengthAnchors::from_theme(theme),
    );
    // Fill and border are siblings under one part: "the plot background"
    // is one target, and a hover does not care which of the two
    // primitives it landed on.
    scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Background));
    scene.push_pick_scope(&crate::plot::pick::part_scope(
        crate::plot::pick::PlotPart::Background,
    ));
    let path: crate::path::Path = if radius_px > 0.0 {
        crate::primitives::rounded_rect(rect, radius_px)
    } else {
        rect.to_path(0.0)
    };
    // Fill and border share the background's filter as one unit.
    crate::plot::chrome::panel::paint_rect_element_with_sides(
        scene,
        &crate::plot::chrome::panel::specified_border(&bg),
        &theme.rect,
        &theme.palette,
        &path,
        rect,
        radius_px,
        dpi,
        crate::plot::theme::LengthAnchors::from_theme(theme),
    );
    scene.pop_pick_scope();
    scene.pop_pick_scope();
}

impl Plot {
    /// Paint this plot's [`Slot::Background`] from
    /// `theme.background` — the patch-wide background covering
    /// panel + axes + titles + padding, but not the outer margin
    /// sized by `theme.margin`. `Element::Blank` skips both
    /// fill and border. Called by the orchestrator in a first pass
    /// across all plots so backgrounds settle before any panel
    /// chrome / geom draws on top.
    pub fn draw_patch_background_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        theme: &crate::plot::theme::Theme,
        dpi: f64,
    ) {
        scene.push_pick_scope(&self.pick_scope());
        paint_patch_background(&self.patch_id, scene, layout, theme, dpi);
        scene.pop_pick_scope();
    }

    /// Paint the panel chrome that always sits under the geoms —
    /// background fill and grid lines. The outline is
    /// [`Self::draw_frame_into`], which layers with the axes. Called
    /// across every plot before any geom is drawn, so all panel
    /// backgrounds settle first — otherwise a later plot's panel
    /// background would overpaint an earlier plot's geoms when the
    /// earlier plot has `clip = false` and its geoms spill into the
    /// later panel.
    pub fn draw_panel_chrome_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        let Some(panel) = self.drawable_panel(layout) else {
            return;
        };
        scene.push_pick_scope(&self.pick_scope());
        scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
        self.with_panel_scales(panel, registry, |scales| {
            crate::plot::chrome::panel::draw_panel_chrome(
                scene,
                &self.projection,
                panel,
                scales,
                dpi,
                theme,
            );
        });
        scene.pop_pick_scope();
        scene.pop_pick_scope();
    }

    /// The panel rect, when the layout resolved one with area.
    fn drawable_panel(&self, layout: &crate::composition::CompositionLayout) -> Option<Rect> {
        let panel = layout.get(&self.patch_id, Slot::Panel)?;
        (panel.x1 > panel.x0 && panel.y1 > panel.y0).then_some(panel)
    }

    // The scales the projection consumes, resolved against any
    // range-mode aspect expansion. Takes a closure because the overlay
    // the scales may borrow from is built here.
    fn with_panel_scales<R>(
        &self,
        panel: Rect,
        registry: &ScaleRegistry,
        f: impl FnOnce(crate::plot::chrome::panel::PanelScales<'_>) -> R,
    ) -> R {
        let overlay = self.build_aspect_overlay(panel, registry);
        let lookup = |name: &str| -> Option<&Scale> {
            let scale_name = self.bindings.get(name)?;
            overlay
                .get(scale_name.as_str())
                .or_else(|| registry.get(scale_name))
        };
        let channels = self.projection.consume_channels();
        let channel_0 = channels.first().and_then(|n| lookup(n));
        let channel_1 = channels.get(1).and_then(|n| lookup(n));
        let channel_2 = channels.get(2).and_then(|n| lookup(n));
        f(crate::plot::chrome::panel::PanelScales {
            channel_0,
            channel_1,
            channel_2,
        })
    }

    /// Draw geoms into the panel slot. Installs a clip layer using
    /// the projection's outline path when [`Plot::clip`] is `true`
    /// (the default). The orchestrator runs this after every plot's
    /// panel chrome and outer chrome, so an unclipped geom spilling
    /// past its panel paints over the chrome around it instead of
    /// being erased by chrome drawn later.
    ///
    /// Picking is opt-in per geom via the `"pick_id"` channel;
    /// geoms without one emit `PickId::Skip` for every primitive.
    pub fn draw_geoms_into(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        // A plot-level mutator wraps at the caller — the orchestrator
        // interleaves passes across plots, so it wraps each call
        // site, and `draw_into` / `draw_panel_into` wrap their
        // whole run. Per-geom mutators wrap inside, at the geom.
        self.draw_geoms_scoped(scene, layout, registry, dpi, theme)
    }

    fn draw_geoms_scoped(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        scene.push_pick_scope(&self.pick_scope());
        scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
        self.draw_geoms_into_inner(scene, layout, registry, dpi, theme);
        scene.pop_pick_scope();
        scene.pop_pick_scope();
    }

    fn draw_geoms_into_inner(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        let panel = match layout.get(&self.patch_id, Slot::Panel) {
            Some(r) => r,
            None => return,
        };
        if panel.x1 <= panel.x0 || panel.y1 <= panel.y0 {
            return;
        }

        if self.track_identity {
            for (_, geom) in self.geoms.iter_mut() {
                geom.rebuild_diff_against_previous();
            }
        }

        let overrides = self.build_aspect_overlay(panel, registry);
        let resolver = PlotScaleResolver {
            bindings: &self.bindings,
            registry,
            overrides: &overrides,
        };
        let ctx =
            GeomContext::with_projection(panel, dpi, &self.shapes, &resolver, &self.projection)
                .with_theme(theme)
                .with_images(&self.images);

        let clip_path: Option<crate::path::Path> = if self.clip {
            {
                let radius_px = crate::plot::chrome::panel::panel_corner_radius_px(theme, dpi);
                // For Custom, the panel outline is resolved through the
                // projection's bound scales. For Cartesian / Polar the
                // pair is unused.
                let channels = self.projection.consume_channels();
                let x_scale = channels.first().and_then(|n| ctx.scale_for(n));
                let y_scale = channels.get(1).and_then(|n| ctx.scale_for(n));
                Some(crate::plot::chrome::panel::panel_outline_path(
                    &self.projection,
                    panel,
                    radius_px,
                    x_scale,
                    y_scale,
                ))
            }
        } else {
            None
        };

        if let Some(path) = &clip_path {
            scene.push_layer(
                crate::blend::BlendMode::default(),
                1.0,
                crate::geometry::Affine::IDENTITY,
                path,
            );
        }
        let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
        for (id, geom) in self.geoms.iter() {
            scene.push_pick_scope(&crate::plot::pick::geom_scope(*id));
            // A geom-level mutator rewrites the geom's ops; it nests
            // inside the geom's filter layer when both are set, so the
            // filter post-processes the mutated geometry.
            let mut draw_geom = |scene: &mut dyn SceneBuilder| match self.geom_mutators.get_mut(id)
            {
                Some(mutator) => {
                    let mut wrapped = crate::scene::mutate::MutatedScene::new(
                        &mut *scene,
                        &mut **mutator,
                        dpi / 72.0,
                    );
                    geom.draw(&mut wrapped, &ctx);
                }
                None => geom.draw(scene, &ctx),
            };
            // A geom-level filter wraps the geom's whole draw in one
            // filter layer — group semantics, so overlapping marks blend
            // before the filter runs. The clip is the panel inflated by
            // the filter's reach, since it bounds the filtered result.
            let style_filter = geom.state().filter.clone();
            // An inner glow is not a scene filter — it is composed from
            // the geom's own recorded silhouette, one layer per geom.
            if let Some(agalma::filter::Filter::Single(
                agalma::filter::FilterPrimitive::InnerGlow {
                    width,
                    std_dev,
                    color,
                },
            )) = &style_filter
            {
                crate::plot::chrome::draw_geom_inner_glow(
                    scene,
                    geom.as_ref(),
                    &ctx,
                    *width,
                    *std_dev,
                    color,
                    &theme.palette,
                    anchors,
                    dpi,
                );
                scene.pop_pick_scope();
                continue;
            }
            crate::plot::chrome::with_element_filter(
                scene,
                style_filter.as_ref(),
                panel,
                &theme.palette,
                anchors,
                dpi,
                |scene| draw_geom(scene),
            );
            scene.pop_pick_scope();
        }
        if clip_path.is_some() {
            scene.pop_layer();
        }
        self.dirty = None;
    }

    /// Route everything this plot draws — patch, chrome, geoms and
    /// labels — through `mutator`, which may rewrite any draw call on
    /// its way to the backend. Composition-level chrome is never the
    /// plot's. The geom-level counterpart is [`Self::geom_mutator`];
    /// see [`crate::plot::mutator`] for the built-in sketch look.
    ///
    /// Mirrors [`Self::filter`]: the two are the plot level of one
    /// post-processing family, the mutator rewriting ops before
    /// rasterisation and the filter post-processing the rasterised
    /// result. A plot carrying both runs its mutator *inside* its
    /// filter layer, so the filter post-processes the mutated geometry.
    pub fn mutator<M: crate::scene::mutate::SceneMutator + 'static>(mut self, mutator: M) -> Self {
        self.mutator = Some(Rc::new(RefCell::new(Box::new(mutator))));
        self
    }

    /// Remove the mutator set with [`Self::mutator`].
    pub fn clear_mutator(&mut self) {
        self.mutator = None;
        self.mark_dirty(PlotDirty::Paint);
    }

    /// This plot's mutator behind its shared handle, for the draw
    /// passes that wrap the scene with it. Cloning the `Rc` is what
    /// lets a `&mut self` pass borrow the mutator without holding a
    /// borrow on `self` across the call.
    pub(crate) fn mutator_handle(&self) -> Option<SharedMutator> {
        self.mutator.clone()
    }

    /// Route one geom's draw calls through `mutator`, nested inside any
    /// plot-level mutator — the geom level of the attachment ladder,
    /// where per-geom effects plug in. Returns `false` when `id` names
    /// no geom on this plot.
    pub fn geom_mutator<M: crate::scene::mutate::SceneMutator + 'static>(
        &mut self,
        id: GeomId,
        mutator: M,
    ) -> bool {
        if !self.geoms.iter().any(|(gid, _)| *gid == id) {
            return false;
        }
        self.geom_mutators.insert(id, Box::new(mutator));
        self.mark_dirty(PlotDirty::Paint);
        true
    }

    /// Remove the mutator set on `id` by [`Self::geom_mutator`].
    /// Returns `false` when the geom had none.
    pub fn clear_geom_mutator(&mut self, id: GeomId) -> bool {
        let removed = self.geom_mutators.remove(&id).is_some();
        if removed {
            self.mark_dirty(PlotDirty::Paint);
        }
        removed
    }

    /// One-call panel draw: panel background + grid, then geoms.
    /// Convenience for stand-alone (non-orchestrator) callers that
    /// only have one plot per patch. The orchestrator's render flow
    /// splits these so multi-plot patches phase correctly. Draws no
    /// panel outline — that belongs to [`Self::draw_frame_into`], on
    /// whichever side of the geoms this plot's clip flag puts it.
    pub fn draw_panel_into(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        match self.mutator_handle() {
            Some(m) => with_mutated(&m, scene, dpi, |s| {
                self.draw_panel_chrome_into(s, layout, registry, dpi, theme);
                self.draw_geoms_into(s, layout, registry, dpi, theme);
            }),
            _ => {
                self.draw_panel_chrome_into(scene, layout, registry, dpi, theme);
                self.draw_geoms_into(scene, layout, registry, dpi, theme);
            }
        }
    }

    /// Draw the whole plot into `layout` in the right order, frame
    /// included. Convenience for stand-alone (non-orchestrator)
    /// callers: it holds the one rule a caller assembling the passes
    /// by hand has to get right, which is that the frame follows
    /// [`Self::is_clipped`].
    ///
    /// `PlotComposition::render` doesn't use this — it interleaves the
    /// passes across every attached plot so that one plot's background
    /// can't overpaint another's spilled geoms.
    pub fn draw_into(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        match self.mutator_handle() {
            Some(m) => with_mutated(&m, scene, dpi, |s| {
                self.draw_phases(s, layout, registry, dpi, theme)
            }),
            _ => self.draw_phases(scene, layout, registry, dpi, theme),
        }
    }

    fn draw_phases(
        &mut self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        self.draw_patch_background_into(scene, layout, theme, dpi);
        self.draw_panel_chrome_into(scene, layout, registry, dpi, theme);
        if !self.clip {
            self.draw_frame_into(scene, layout, registry, dpi, theme);
        }
        self.draw_geoms_into(scene, layout, registry, dpi, theme);
        if self.clip {
            self.draw_frame_into(scene, layout, registry, dpi, theme);
        }
        self.draw_labels_into(scene, layout, registry, dpi, theme);
    }
}

// ── Chrome wiring + draw (text-feature only) ─────────────────────────────────

impl Plot {
    /// Attach an axis to this plot.
    ///
    /// # Panics
    ///
    /// If the placement doesn't match the active projection —
    /// cartesian axes need a Cartesian projection, polar axes a Polar
    /// one. Use [`Self::try_add_axis`] to handle that instead.
    pub fn add_axis(
        &mut self,
        axis: crate::plot::chrome::axis::Axis,
    ) -> crate::plot::chrome::axis::AxisId {
        match self.try_add_axis(axis) {
            Ok(id) => id,
            Err(e) => panic!("{e}"),
        }
    }

    /// [`Self::add_axis`] but reports a projection mismatch instead of
    /// panicking.
    pub fn try_add_axis(
        &mut self,
        axis: crate::plot::chrome::axis::Axis,
    ) -> Result<crate::plot::chrome::axis::AxisId, PlotError> {
        use crate::plot::chrome::axis::AxisPlacement;
        use crate::plot::projection::Projection;
        match (axis.placement(), &self.projection) {
            (AxisPlacement::Cartesian(_), Projection::Cartesian) => {}
            (
                AxisPlacement::PolarRadius { .. } | AxisPlacement::PolarAngular(_),
                Projection::Polar(_),
            ) => {}
            (AxisPlacement::Ternary(_), Projection::Ternary(_)) => {}
            (placement, projection) => {
                return Err(PlotError::AxisProjectionMismatch {
                    placement: format!("{placement:?}"),
                    projection: format!("{projection:?}"),
                })
            }
        }
        let id = crate::plot::chrome::axis::AxisId::new(self.next_axis_id);
        self.next_axis_id += 1;
        let mut axis = axis;
        axis.set_id(id);
        self.axes.push(axis);
        self.mark_dirty(PlotDirty::Layout);
        Ok(id)
    }

    /// Borrow the attached axes in insertion order.
    pub fn axes(&self) -> &[crate::plot::chrome::axis::Axis] {
        &self.axes
    }

    /// The title of the cartesian axis placed on `side`, if the plot has
    /// one.
    pub fn axis_title_at(&self, side: AxisSide) -> Option<&str> {
        self.axes
            .iter()
            .find(|axis| {
                matches!(
                    axis.placement(),
                    crate::plot::chrome::axis::AxisPlacement::Cartesian(s) if s == side
                )
            })
            .and_then(|axis| axis.title_ref())
    }

    /// Set or clear the title of the cartesian axis placed on `side`. A
    /// side with no axis grows a rail-less axis to hold the title — the
    /// bare title band [`Axis::title_only`] draws, usable for
    /// annotations. Clearing such a title removes the axis again. Flips
    /// the plot's dirty flag.
    ///
    /// [`Axis::title_only`]: crate::plot::chrome::axis::Axis::title_only
    pub fn set_axis_title(&mut self, side: AxisSide, text: Option<String>) {
        if let Some(axis) = self.axes.iter_mut().find(|axis| {
            matches!(
                axis.placement(),
                crate::plot::chrome::axis::AxisPlacement::Cartesian(s) if s == side
            )
        }) {
            axis.set_title(text);
        } else if let Some(text) = text {
            if let Ok(id) = self.try_add_axis(crate::plot::chrome::axis::Axis::title_only(
                text,
                crate::plot::chrome::axis::AxisPlacement::Cartesian(side),
            )) {
                self.grown_axes.push(id);
            }
        }
        self.drop_empty_title_only_axes();
        self.mark_dirty(PlotDirty::Layout);
    }

    /// The title of the axis attached under `id`, whatever its
    /// placement — [`Self::axis_title_at`]'s counterpart for
    /// projections whose axes have no side (polar spokes and rings,
    /// ternary rails).
    pub fn axis_title_for(&self, id: crate::plot::chrome::axis::AxisId) -> Option<&str> {
        self.axes
            .iter()
            .find(|axis| axis.id() == Some(id))
            .and_then(|axis| axis.title_ref())
    }

    /// Replace the title of the axis attached under `id`, whatever its
    /// placement — [`Self::set_axis_title`]'s counterpart for
    /// projections whose axes have no side. No-op when `id` names no
    /// axis on this plot; flips the plot's dirty flag otherwise.
    pub fn set_axis_title_by_id(
        &mut self,
        id: crate::plot::chrome::axis::AxisId,
        text: Option<String>,
    ) {
        if let Some(axis) = self.axes.iter_mut().find(|axis| axis.id() == Some(id)) {
            axis.set_title(text);
            self.mark_dirty(PlotDirty::Layout);
        }
    }

    /// Set or clear the placeholder stand-in for the title of the axis
    /// attached under `id` — [`Self::set_axis_title_placeholder`]'s
    /// counterpart for sideless placements. Flips the plot's dirty
    /// flag when an axis matches.
    pub fn set_axis_title_placeholder_by_id(
        &mut self,
        id: crate::plot::chrome::axis::AxisId,
        text: Option<String>,
    ) {
        if let Some(axis) = self.axes.iter_mut().find(|axis| axis.id() == Some(id)) {
            axis.set_title_placeholder(text);
            self.mark_dirty(PlotDirty::Layout);
        }
    }

    /// Remove all attached axes. Flips the plot's dirty flag.
    pub fn clear_axes(&mut self) {
        self.axes.clear();
        self.grown_axes.clear();
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Attach a legend to this plot and return its id.
    ///
    /// The legend is stored as given. Merging with a compatible
    /// sibling happens at render time, once the scales it names can be
    /// resolved — see
    /// [`collapse_legends`](crate::plot::chrome::legend::collapse_legends).
    pub fn add_legend(
        &mut self,
        legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        self.push_legend(legend)
    }

    /// Attach a legend that renders as its own block even when a
    /// compatible legend precedes it. Use when two legends over the
    /// same domain should sit side-by-side instead of sharing rows.
    pub fn add_legend_separate(
        &mut self,
        mut legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        legend.merge = false;
        self.push_legend(legend)
    }

    fn push_legend(
        &mut self,
        legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        let id = crate::plot::chrome::legend::LegendId::new(self.next_legend_id);
        self.next_legend_id += 1;
        self.legends.push(legend);
        id
    }

    /// Borrow the attached legends in insertion order.
    pub fn legends(&self) -> &[crate::plot::chrome::legend::Legend] {
        &self.legends
    }

    /// Remove all attached legends. Flips the plot's dirty flag.
    pub fn clear_legends(&mut self) {
        self.legends.clear();
        self.mark_dirty(PlotDirty::Layout);
    }

    /// Wire chrome cells into `patch` based on this plot's current
    /// state. The returned `Patch` is ready to drop into a
    /// [`Composition`] for solving.
    ///
    /// Default slot assignments:
    /// - `Slot::AxisBottom` ← `bindings["x"]` → `axis::measure(scale, Bottom)`
    /// - `Slot::AxisLeft` ← `bindings["y"]` → `axis::measure(scale, Left)`
    /// - `Slot::Title` / `Subtitle` / `Caption` ← matching text fields
    /// - `Slot::AxisLeftTitle` / `AxisBottomTitle` ← matching text
    /// - `Slot::Panel` ← `Cell::empty()`
    ///
    /// Unbound channels (e.g. no `"x"` binding) skip their slot.
    /// Unknown scale names also skip — `wire` is lenient by design;
    /// `PlotComposition::validate()` surfaces such mismatches.
    pub fn wire(
        &self,
        mut patch: Patch,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) -> Patch {
        // Aspect lock from the projection's natural geometry — see
        // `Self::desired_panel_aspect`. Cartesian plots return
        // `None`; polar plots return either the projection bbox
        // aspect (fit_to_bbox on) or 1:1 (fit_to_bbox off).
        // When the orchestrator merges multiple plots into one
        // patch it cross-checks every plot's desired aspect for
        // agreement before applying it to the final patch; this
        // single-plot path sets it unconditionally.
        if let Some((w, h)) = self.desired_panel_aspect(registry) {
            patch = patch.aspect(w, h);
        }

        // Title row + variants — styles come from the theme.
        // `theme.text_align_to` picks the column span: `Edge`
        // uses the full `Slot::Title` anatomical span
        // (rows 3 / 4 / 14, cols PLOT_LEFT..=PLOT_RIGHT) so chrome
        // text spans the whole plot interior; `Panel` narrows the
        // span to just the panel column (`PANEL_COL`) so the title
        // sits directly above / below the panel, regardless of how
        // wide the side chrome (axes, legends, strips) grew. Same
        // semantic as ggplot2's `plot.title.position`.
        let root_pt = crate::plot::chrome::root_text_pt(theme);
        for (slot, text_opt, theme_slot) in [
            (
                Slot::Title,
                Self::slot_text(&self.title, &self.title_placeholder),
                &theme.title,
            ),
            (
                Slot::Subtitle,
                Self::slot_text(&self.subtitle, &self.subtitle_placeholder),
                &theme.subtitle,
            ),
            (
                Slot::Caption,
                Self::slot_text(&self.caption, &self.caption_placeholder),
                &theme.caption,
            ),
        ] {
            if let (Some((t, is_placeholder)), Some(el)) =
                (text_opt, effective_text(theme_slot, &theme.text))
            {
                let el = if is_placeholder {
                    crate::plot::chrome::text::placeholder_text_el(&el)
                } else {
                    el
                };
                let (r, c, rs, cs) = title_band_placement(slot, theme.text_align_to);
                patch = patch.place_at(
                    slot.name(),
                    r,
                    c,
                    crate::composition::Span::rc(rs, cs),
                    text_cell_for_element(
                        t,
                        &el,
                        root_pt,
                        dpi,
                        theme,
                        &self.images,
                        self.label_editing,
                    ),
                );
            }
        }
        // Axes — explicitly composed by the caller via
        // `Plot::add_axis`. Each cartesian axis contributes a rail
        // cell (when its `scale_name` is set) and / or a title cell
        // (when its `title` is set) to the matching anatomical
        // slots. Polar axes wire nothing here; they render in-panel
        // from `draw_labels_into`.
        patch = self.wire_axes(patch, registry, dpi, theme);

        // Legends — explicitly composed by the caller via
        // `Plot::add_legend{,_separate}`, collapsed against the
        // current scales, then aggregated per side into one
        // `LegendStackMeasure` cell through `legend_stack_measure`.
        // In-panel legends reserve zero chrome space and render
        // against the resolved panel rect from `draw_labels_into`.
        patch = self.wire_legends(patch, registry, dpi, theme);

        // Strips — facet labels populated via `Plot::strip(side, _)`.
        // Each side that has a label reserves a `StripTop` / `StripRight`
        // / `StripBottom` / `StripLeft` slot sized to the rotated text
        // dim plus `theme.plot.strip_padding`.
        patch = self.wire_strips(patch, theme, dpi);

        // Panel is always present (the geom panel lives here).
        self.wire_panel(patch)
    }

    fn wire_strips(&self, mut patch: Patch, theme: &crate::plot::theme::Theme, dpi: f64) -> Patch {
        use crate::plot::chrome::strip::{strip_slot, StripMeasure};
        for side in STRIP_SIDES {
            let Some(text) = self.strip_at(side) else {
                continue;
            };
            let Some(measure) = StripMeasure::new(text, side, theme, dpi, &self.images) else {
                continue;
            };
            patch = patch.slot(strip_slot(side), Cell::measured(measure));
        }
        patch
    }

    fn wire_axes(
        &self,
        mut patch: Patch,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) -> Patch {
        use crate::plot::chrome::axis::AxisPlacement;
        for axis in &self.axes {
            match axis.placement() {
                AxisPlacement::Cartesian(side) => {
                    // Rail cell → matching AxisBottom/Top/Left/Right slot.
                    // `axis_measure` resolves the chrome style from the
                    // theme internally, so the measure (which reserves
                    // the slot) and the draw call (which renders into
                    // it) shape labels at the same size.
                    if let Some(scale_name) = axis.scale_name() {
                        if let Some(scale) = registry.get(scale_name) {
                            let slot = cartesian_axis_slot(side);
                            patch = patch.slot(
                                slot,
                                Cell::measured(BoxMeasure::new(
                                    crate::plot::chrome::axis::measure(
                                        scale,
                                        side,
                                        dpi,
                                        theme,
                                        &self.images,
                                    ),
                                )),
                            );
                        }
                    }
                    // Title cell → matching AxisBottomTitle/etc. slot.
                    // Vertical sides rotate the text 90°, so the slot's
                    // chrome contribution becomes the text's font height
                    // (not its natural width); horizontal sides keep the
                    // unrotated TextRun measure. Skip the slot when the
                    // theme places the title `Inside` the panel — that
                    // path draws the title against the panel rect at
                    // draw time and reserves no outer chrome space.
                    if let Some((title, is_placeholder)) = axis.title_or_placeholder() {
                        let (ch, side_idx) =
                            crate::plot::chrome::axis::axis_side_to_channel_side(side);
                        let resolved = theme.resolved_axis(ch, side_idx);
                        if matches!(
                            resolved.title_location,
                            crate::plot::theme::TitleLocation::Outside
                        ) {
                            let slot = cartesian_axis_title_slot(side);
                            patch = patch.slot(
                                slot,
                                axis_title_cell(
                                    title,
                                    side,
                                    theme,
                                    dpi,
                                    &self.images,
                                    is_placeholder,
                                    self.label_editing,
                                ),
                            );
                        }
                    }
                }
                AxisPlacement::PolarRadius { .. }
                | AxisPlacement::PolarAngular(_)
                | AxisPlacement::Ternary(_) => {
                    // In-panel axes draw during chrome rendering and
                    // reserve no patch slot. Polar's only contribution
                    // is a bleed reservation handled below across all
                    // polar axes at once; ternary chrome draws inside
                    // the triangle and bleeds nothing.
                }
            }
        }
        // InsidePanel chrome bleed reservation: axes that draw
        // inside the panel rect (polar, ternary) need their labels
        // to bleed past the panel boundary. Collect every such
        // axis's label set, compute conservative per-side bleed,
        // and drop the resulting measure into the four axis slots
        // so the layout reserves room outside the inscribed shape.
        // The per-projection bleed arithmetic lives inside the
        // helpers.
        if matches!(
            self.projection.chrome_strategy(),
            crate::plot::projection::ChromeStrategy::InsidePanel
        ) {
            patch = self.wire_chrome_bleed(patch, registry, dpi, theme);
        }
        patch
    }

    fn wire_chrome_bleed(
        &self,
        mut patch: Patch,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) -> Patch {
        use crate::plot::chrome::axis::{AxisPlacement, PolarRing};
        use crate::plot::chrome::polar::{
            BleedAxis, BleedLabel, BleedLabelKind, BleedTitle, BleedTitleKind, PolarBleedMeasure,
        };
        use crate::scales::breaks::DEFAULT_BREAK_COUNT;
        use crate::scales::value::Value;

        // Ternary reserves its outward chrome through its own bleed
        // computation — same slots, same effect, different geometry.
        if self.projection.as_ternary().is_some() {
            return self.wire_ternary_bleed(patch, registry, dpi, theme);
        }

        // Polar projection's angle/sweep — needed to convert a
        // scale's break (as a `theta_frac`) into the math angle the
        // label projects from.
        let polar = match self.projection.as_polar() {
            Some(p) => p,
            None => return patch,
        };

        // sign convention mirrors `radius_axis_tick_direction` in
        // chrome::polar — +1 for CCW sweep, -1 for CW. Used to
        // compute the perpendicular "outside the sweep" direction
        // that radius axis ticks (and labels) follow.
        let sign = if polar.theta_end() > polar.theta_start() {
            1.0_f64
        } else {
            -1.0_f64
        };

        // Bleed reserves the space the polar labels will paint into, so
        // it has to measure them through the styles the draw pass uses.
        // Same channel / side convention as `compute_polar_bleed`:
        // angular labels resolve on channel 0, radius labels on 1.
        let root_pt = crate::plot::chrome::root_text_pt(theme);
        let axis_label_style = |ch: u8| {
            crate::plot::chrome::linear_axis::AxisChromeStyle::from_resolved(
                &theme.resolved_axis(ch, 0),
                theme,
                dpi,
                root_pt,
                &self.images,
            )
        };
        let angular_label_style = axis_label_style(0);
        let radius_label_style = axis_label_style(1);

        let mut axes: Vec<BleedAxis> = Vec::new();
        for axis in &self.axes {
            let kind = match axis.placement() {
                AxisPlacement::PolarAngular(PolarRing::Outer) => BleedLabelKind::OuterAngular,
                AxisPlacement::PolarAngular(PolarRing::Inner) => BleedLabelKind::InnerAngular,
                AxisPlacement::PolarRadius { .. } => BleedLabelKind::Radius,
                // Ternary axes are routed to `wire_ternary_bleed`
                // before this loop runs.
                AxisPlacement::Cartesian(_) | AxisPlacement::Ternary(_) => continue,
            };
            let Some(scale_name) = axis.scale_name() else {
                continue;
            };
            let Some(scale) = registry.get(scale_name) else {
                continue;
            };
            let label_style = match kind {
                BleedLabelKind::Radius => &radius_label_style,
                _ => &angular_label_style,
            };
            let mut labels = Vec::new();
            // Track the largest label dimension for use in title
            // placement. Mirrors `draw_angular_axis`'s `label_max`.
            let mut max_label_w = 0.0_f64;
            let mut max_label_h = 0.0_f64;
            match axis.placement() {
                AxisPlacement::PolarRadius { theta_frac } => {
                    // Every radius break sits along the same spoke,
                    // so the tick direction is shared. Same formula
                    // as `radius_axis_tick_direction`.
                    let theta = polar.theta_for_frac(theta_frac);
                    let direction = (sign * theta.sin(), sign * theta.cos());
                    for v in scale.breaks(DEFAULT_BREAK_COUNT) {
                        if matches!(v, Value::Null) {
                            continue;
                        }
                        let text = scale.format(&v);
                        // Shaped through the draw's pipeline — a
                        // markdown label measures differently than a
                        // plain run.
                        let run = crate::plot::chrome::text::ChromeRun::shape(
                            &text,
                            &label_style.text_style,
                            dpi,
                            label_style.rich.as_ref(),
                        );
                        let h = run.line_box_height();
                        let w = run.width();
                        max_label_w = max_label_w.max(w);
                        max_label_h = max_label_h.max(h);
                        labels.push(BleedLabel {
                            text,
                            kind,
                            direction,
                        });
                    }
                }
                AxisPlacement::PolarAngular(_) => {
                    // Each angular break has its own theta from the
                    // scale's mapping. The tick direction radiates
                    // outward along the (cos θ, -sin θ) screen-space
                    // vector.
                    for v in scale.breaks(DEFAULT_BREAK_COUNT) {
                        if matches!(v, Value::Null) {
                            continue;
                        }
                        let Some(frac) = scale.map_break(&v).as_number() else {
                            continue;
                        };
                        if !frac.is_finite() || !(0.0..=1.0).contains(&frac) {
                            continue;
                        }
                        let theta = polar.theta_for_frac(frac);
                        let text = scale.format(&v);
                        let run = crate::plot::chrome::text::ChromeRun::shape(
                            &text,
                            &label_style.text_style,
                            dpi,
                            label_style.rich.as_ref(),
                        );
                        let h = run.line_box_height();
                        let w = run.width();
                        max_label_w = max_label_w.max(w);
                        max_label_h = max_label_h.max(h);
                        labels.push(BleedLabel {
                            text,
                            kind,
                            direction: (theta.cos(), -theta.sin()),
                        });
                    }
                }
                _ => unreachable!(),
            }
            // Title contribution. Outer-angular titles curve past the
            // label rail; radius titles offset perpendicular to the
            // spoke and bleed past the panel when that perpendicular
            // points outward. Inner angular titles point inward and
            // are unimplemented (see `draw_angular_axis`).
            let title = axis
                .title_ref()
                .and_then(|title_text| match axis.placement() {
                    AxisPlacement::PolarAngular(PolarRing::Outer) => {
                        let span = polar.theta_end() - polar.theta_start();
                        let is_full_circle = (span.abs() - std::f64::consts::TAU).abs() < 1e-6;
                        let theta_mid_math = if is_full_circle {
                            std::f64::consts::FRAC_PI_2
                        } else {
                            (polar.theta_start() + polar.theta_end()) * 0.5
                        };
                        let label_max_px = max_label_w.max(max_label_h);
                        Some(BleedTitle {
                            text: title_text.to_string(),
                            kind: BleedTitleKind::OuterAngular {
                                direction: (theta_mid_math.cos(), -theta_mid_math.sin()),
                                label_max_px,
                            },
                        })
                    }
                    AxisPlacement::PolarRadius { theta_frac } => {
                        let theta = polar.theta_for_frac(theta_frac);
                        Some(BleedTitle {
                            text: title_text.to_string(),
                            kind: BleedTitleKind::Radius {
                                outward: (sign * theta.sin(), sign * theta.cos()),
                                along: (theta.cos(), -theta.sin()),
                            },
                        })
                    }
                    _ => None,
                });
            if !labels.is_empty() || title.is_some() {
                axes.push(BleedAxis { labels, title });
            }
        }
        if axes.is_empty() {
            return patch;
        }
        let bleed =
            crate::plot::chrome::polar::compute_polar_bleed(&axes, dpi, theme, &self.images);
        for side in [
            AxisSide::Top,
            AxisSide::Right,
            AxisSide::Bottom,
            AxisSide::Left,
        ] {
            let slot = cartesian_axis_slot(side);
            patch = patch.slot(
                slot,
                Cell::measured(PolarBleedMeasure {
                    side,
                    bleed: bleed.clone(),
                }),
            );
        }
        patch
    }

    /// Ternary counterpart of [`Self::wire_chrome_bleed`]: the rails
    /// draw ticks, labels and titles **outside** the triangle, so the
    /// layout reserves that space in the four axis slots (shrinking
    /// the panel, and with it the inscribed triangle). The per-side
    /// arithmetic lives in
    /// [`crate::plot::chrome::ternary::compute_ternary_bleed`]; the
    /// reservation mechanism is polar's, reused unchanged.
    fn wire_ternary_bleed(
        &self,
        mut patch: Patch,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) -> Patch {
        use crate::plot::chrome::axis::AxisPlacement;
        use crate::plot::chrome::polar::PolarBleedMeasure;
        use crate::plot::chrome::ternary::TernaryBleedAxis;
        use crate::scales::breaks::DEFAULT_BREAK_COUNT;
        use crate::scales::value::Value;

        let mut axes: Vec<TernaryBleedAxis> = Vec::new();
        for axis in &self.axes {
            let AxisPlacement::Ternary(channel) = axis.placement() else {
                continue;
            };
            let labels = axis
                .scale_name()
                .and_then(|name| registry.get(name))
                .map(|scale| {
                    scale
                        .breaks(DEFAULT_BREAK_COUNT)
                        .iter()
                        .filter(|v| !matches!(v, Value::Null))
                        .map(|v| scale.format(v))
                        .collect()
                })
                .unwrap_or_default();
            axes.push(TernaryBleedAxis {
                channel,
                labels,
                title: axis
                    .title_or_placeholder()
                    .map(|(title, _)| title.to_string()),
            });
        }
        if axes.is_empty() {
            return patch;
        }
        let bleed =
            crate::plot::chrome::ternary::compute_ternary_bleed(&axes, dpi, theme, &self.images);
        if bleed.top_px <= 0.0
            && bleed.right_px <= 0.0
            && bleed.bottom_px <= 0.0
            && bleed.left_px <= 0.0
        {
            return patch;
        }
        for side in [
            AxisSide::Top,
            AxisSide::Right,
            AxisSide::Bottom,
            AxisSide::Left,
        ] {
            let slot = cartesian_axis_slot(side);
            patch = patch.slot(
                slot,
                Cell::measured(PolarBleedMeasure {
                    side,
                    bleed: bleed.clone(),
                }),
            );
        }
        patch
    }

    // Cartesian axes only — they draw into the outer axis slots.
    // Polar axes have no outer slot and go through
    // `draw_polar_axes_into`, in the same phase.
    fn draw_cartesian_axes_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        panel: Option<Rect>,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        use crate::plot::chrome::axis::AxisPlacement;
        // Range-mode aspect adjustment expands one of the bound x / y
        // scales — axes whose `scale_name` matches that scale must
        // render against the expanded range so ticks line up with the
        // panel gridlines.
        let overlay = match panel {
            Some(p) => self.build_aspect_overlay(p, registry),
            None => HashMap::new(),
        };
        let resolve_scale =
            |name: &str| -> Option<&Scale> { overlay.get(name).or_else(|| registry.get(name)) };
        for axis in &self.axes {
            let AxisPlacement::Cartesian(side) = axis.placement() else {
                continue;
            };
            if let Some(scale_name) = axis.scale_name() {
                if let (Some(panel_rect), Some(scale)) = (panel, resolve_scale(scale_name)) {
                    let slot = cartesian_axis_slot(side);
                    // An axis whose chrome is entirely inside the panel
                    // (inside labels + inward ticks) reserves a
                    // zero-thickness slot the solver may drop; the
                    // baseline then lies on the panel edge itself.
                    let slot_rect = layout.get(&self.patch_id, slot).unwrap_or(match side {
                        AxisSide::Bottom => {
                            Rect::new(panel_rect.x0, panel_rect.y1, panel_rect.x1, panel_rect.y1)
                        }
                        AxisSide::Top => {
                            Rect::new(panel_rect.x0, panel_rect.y0, panel_rect.x1, panel_rect.y0)
                        }
                        AxisSide::Left => {
                            Rect::new(panel_rect.x0, panel_rect.y0, panel_rect.x0, panel_rect.y1)
                        }
                        AxisSide::Right => {
                            Rect::new(panel_rect.x1, panel_rect.y0, panel_rect.x1, panel_rect.y1)
                        }
                    });
                    {
                        // A cartesian axis sits in its anatomical slot, so the
                        // region frame names that slot; the axis frame carries
                        // the handle it was attached under.
                        scene.push_pick_scope(&crate::plot::pick::region_scope(slot));
                        scene.push_pick_scope(&crate::plot::pick::axis_scope(
                            axis.id(),
                            axis.scale_name(),
                        ));
                        crate::plot::chrome::axis::draw(
                            scale,
                            scene,
                            slot_rect,
                            panel_rect,
                            side,
                            dpi,
                            theme,
                            &self.images,
                        );
                        scene.pop_pick_scope();
                        scene.pop_pick_scope();
                    }
                }
            }
            // Cartesian titles render through the title-slot path the
            // same way `Plot::title` does — handled by
            // `draw_axis_titles_into`.
        }
    }

    // Polar axes — drawn inside the panel rect, without the panel clip,
    // so labels bleed past the inscribed disk. A disk has no outside to
    // put them in, which is the only thing separating these from the
    // cartesian pass: both are scaffolding and both go under the geoms.
    fn draw_polar_axes_into(
        &self,
        scene: &mut dyn SceneBuilder,
        panel: Option<Rect>,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        use crate::plot::chrome::axis::{AxisPlacement, PolarRing};
        for axis in &self.axes {
            if matches!(axis.placement(), AxisPlacement::Cartesian(_)) {
                continue;
            }
            // A polar axis is drawn inside the panel and reserves no
            // anatomical slot, so its region frame is the panel; the axis
            // frame is what tells it from the cartesian pass.
            scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
            scene.push_pick_scope(&crate::plot::pick::axis_scope(axis.id(), axis.scale_name()));
            match axis.placement() {
                AxisPlacement::Cartesian(_) => {}
                AxisPlacement::PolarRadius { theta_frac } => {
                    if let Some(scale_name) = axis.scale_name() {
                        if let (Some(panel_rect), Some(polar), Some(scale)) =
                            (panel, self.projection.as_polar(), registry.get(scale_name))
                        {
                            crate::plot::chrome::polar::draw_radius_axis(
                                scene,
                                panel_rect,
                                polar,
                                scale,
                                theta_frac,
                                dpi,
                                axis.title_ref(),
                                theme,
                                &self.images,
                            );
                        }
                    }
                }
                AxisPlacement::PolarAngular(ring) => {
                    if let Some(scale_name) = axis.scale_name() {
                        if let (Some(panel_rect), Some(polar), Some(scale)) =
                            (panel, self.projection.as_polar(), registry.get(scale_name))
                        {
                            let ring = match ring {
                                PolarRing::Outer => crate::plot::chrome::polar::AngularRing::Outer,
                                PolarRing::Inner => crate::plot::chrome::polar::AngularRing::Inner,
                            };
                            crate::plot::chrome::polar::draw_angular_axis(
                                scene,
                                panel_rect,
                                polar,
                                scale,
                                ring,
                                dpi,
                                axis.title_ref(),
                                theme,
                                &self.images,
                            );
                        }
                    }
                }
                AxisPlacement::Ternary(channel) => {
                    if let (Some(panel_rect), Some(ternary)) = (panel, self.projection.as_ternary())
                    {
                        crate::plot::chrome::ternary::draw_edge_axis(
                            scene,
                            panel_rect,
                            ternary,
                            axis.scale_name().and_then(|n| registry.get(n)),
                            channel,
                            dpi,
                            axis.title_or_placeholder().map(|(title, _)| title),
                            theme,
                            &self.images,
                        );
                    }
                }
            }
            scene.pop_pick_scope();
            scene.pop_pick_scope();
        }
    }

    fn draw_strips_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        use crate::plot::chrome::strip::{draw_strip, strip_slot};
        for side in STRIP_SIDES {
            let Some(text) = self.strip_at(side) else {
                continue;
            };
            let Some(rect) = layout.get(&self.patch_id, strip_slot(side)) else {
                continue;
            };
            scene.push_pick_scope(&crate::plot::pick::region_scope(strip_slot(side)));
            draw_strip(scene, text, rect, side, theme, dpi, &self.images);
            scene.pop_pick_scope();
        }
    }

    fn wire_legends(
        &self,
        mut patch: Patch,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) -> Patch {
        let collapsed = crate::plot::chrome::legend::collapse_legends(&self.legends, registry);
        for (side, slot, group) in legends_grouped_by_side(&collapsed) {
            if group.is_empty() {
                continue;
            }
            patch = patch.slot(
                slot,
                Cell::measured(BoxMeasure::new(
                    crate::plot::chrome::legend::legend_stack_measure(
                        &group,
                        side,
                        registry,
                        &self.shapes,
                        &self.images,
                        dpi,
                        theme,
                    ),
                )),
            );
        }
        patch
    }

    /// Render the chrome that frames the plotting area — the panel
    /// outline, the axes (Cartesian and polar), and the facet strips.
    ///
    /// Which side of the geoms this belongs on depends on
    /// [`Plot::is_clipped`], and the orchestrator calls it in whichever
    /// pass matches. Clipped geoms are cut against the panel outline,
    /// so the frame goes *over* them: a mark sitting on the boundary
    /// otherwise shows its cut edge lying half across the outline it
    /// was cut by. Unclipped geoms are meant to cross the boundary, so
    /// the frame goes *under* them and the mark reads as continuous
    /// rather than sliced.
    ///
    /// Legends and titles are [`Self::draw_labels_into`] and sit above
    /// the geoms either way.
    pub fn draw_frame_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        scene.push_pick_scope(&self.pick_scope());

        // Panel outline — the boundary the geoms are clipped against.
        if let Some(panel) = self.drawable_panel(layout) {
            scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
            self.with_panel_scales(panel, registry, |scales| {
                crate::plot::chrome::panel::draw_panel_outline(
                    scene,
                    &self.projection,
                    panel,
                    scales,
                    dpi,
                    theme,
                );
            });
            scene.pop_pick_scope();
        }

        // Axes — explicit, no defaults. A polar axis carries its own
        // title inline, since placing it needs the label extents the
        // axis pass measures; that puts a polar axis title in this
        // layer rather than with the other titles. It sits beyond the
        // label rail, out past anything a clipped geom can reach.
        let panel = layout.get(&self.patch_id, Slot::Panel);
        self.draw_cartesian_axes_into(scene, layout, panel, registry, dpi, theme);
        self.draw_polar_axes_into(scene, panel, registry, dpi, theme);

        // Facet strips — one per side with a label installed via
        // `Plot::strip`. The chrome helper paints the background +
        // shaped text into the matching slot rect. A strip labels the
        // panel it borders, so it layers with the frame around it.
        self.draw_strips_into(scene, layout, dpi, theme);

        scene.pop_pick_scope();
    }

    /// Render the legends and the text that names the plot — side and
    /// in-panel legends, the title / subtitle / caption, and the axis
    /// titles. Always drawn over the geoms: a label is there to be
    /// read, and a legend anchored into the panel carries an opaque
    /// background precisely so it can sit on the data.
    ///
    /// Slots not populated by [`Self::wire`] are skipped (lookup
    /// returns `None`).
    pub fn draw_labels_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
    ) {
        use crate::plot::theme::TitleLocation;

        scene.push_pick_scope(&self.pick_scope());

        // Legends — render each side's stack of attached legends
        // into the matching slot. Mirrors the wiring loop, and must
        // collapse identically to it for the measured space to match.
        let collapsed = crate::plot::chrome::legend::collapse_legends(&self.legends, registry);
        for (side, slot, group) in legends_grouped_by_side(&collapsed) {
            if group.is_empty() {
                continue;
            }
            if let Some(rect) = layout.get(&self.patch_id, slot) {
                scene.push_pick_scope(&crate::plot::pick::region_scope(slot));
                crate::plot::chrome::legend::render_legend_stack(
                    &group,
                    side,
                    rect,
                    registry,
                    &self.shapes,
                    &self.images,
                    scene,
                    dpi,
                    theme,
                );
                scene.pop_pick_scope();
            }
        }

        // In-panel legends — overlay on the panel rect at their anchor
        // / inset. They reserve no chrome space; the panel rect they
        // paint into comes from the solved layout.
        if let Some(panel) = layout.get(&self.patch_id, Slot::Panel) {
            for (anchor, inset_pt, group) in legends_grouped_in_panel(&collapsed) {
                if group.is_empty() {
                    continue;
                }
                let inset_px = inset_pt * dpi / 72.0;
                let (w, h) = crate::plot::chrome::legend::legend_stack_natural_size(
                    &group,
                    registry,
                    &self.shapes,
                    &self.images,
                    dpi,
                    theme,
                );
                if w <= 0.0 || h <= 0.0 {
                    continue;
                }
                let slot_rect =
                    crate::plot::chrome::legend::resolve_anchor(panel, anchor, inset_px, (w, h));
                // An in-panel legend reserves no chrome band, so its region
                // is the panel it overlays rather than a legend slot.
                scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
                crate::plot::chrome::legend::render_legend_stack(
                    &group,
                    crate::scales::chrome::LegendSide::Right,
                    slot_rect,
                    registry,
                    &self.shapes,
                    &self.images,
                    scene,
                    dpi,
                    theme,
                );
                scene.pop_pick_scope();
            }
        }

        // Plot-level text slots — title / subtitle / caption. Style
        // and ink come from the theme.
        let root_pt = crate::plot::chrome::root_text_pt(theme);
        #[allow(clippy::type_complexity)]
        let entries: [(
            Slot,
            Option<(&str, bool)>,
            &crate::plot::theme::Element<crate::plot::theme::TextElement>,
        ); 3] = [
            (
                Slot::Title,
                Self::slot_text(&self.title, &self.title_placeholder),
                &theme.title,
            ),
            (
                Slot::Subtitle,
                Self::slot_text(&self.subtitle, &self.subtitle_placeholder),
                &theme.subtitle,
            ),
            (
                Slot::Caption,
                Self::slot_text(&self.caption, &self.caption_placeholder),
                &theme.caption,
            ),
        ];
        for (slot, text, theme_slot) in entries {
            let (Some((text, is_placeholder)), Some(rect), Some(el)) = (
                text,
                layout.get(&self.patch_id, slot),
                effective_text(theme_slot, &theme.text),
            ) else {
                continue;
            };
            let el = if is_placeholder {
                crate::plot::chrome::text::placeholder_text_el(&el)
            } else {
                el
            };
            scene.push_pick_scope(&crate::plot::pick::region_scope(slot));
            scene.push_pick_scope(&crate::plot::pick::part_scope(
                crate::plot::pick::text_slot_part(slot),
            ));
            draw_label_element_in_rect(
                scene,
                text,
                &el,
                rect,
                &theme.palette,
                root_pt,
                crate::plot::theme::LengthAnchors::from_theme(theme),
                dpi,
                crate::pick::PickId::Skip,
                Some(&theme.rich_text),
                &self.images,
                self.label_editing,
            );
            scene.pop_pick_scope();
            scene.pop_pick_scope();
        }

        // Axis title slots — sourced from `Axis::title` on each
        // attached cartesian axis. `TitleLocation::Outside` (the
        // default) draws into the matching outer slot reserved at wire
        // time; `Inside` draws a strip flush against the panel edge
        // instead, reserving no outer chrome.
        for location in [TitleLocation::Outside, TitleLocation::Inside] {
            self.draw_axis_titles_into(scene, layout, registry, dpi, theme, location);
        }

        scene.pop_pick_scope();
    }

    // Axis titles for every attached cartesian axis whose resolved
    // title location is `want`. The two locations paint in different
    // phases — outer slots under the geoms, inside strips over them —
    // so each pass takes only the axes belonging to it.
    fn draw_axis_titles_into(
        &self,
        scene: &mut dyn SceneBuilder,
        layout: &crate::composition::CompositionLayout,
        registry: &ScaleRegistry,
        dpi: f64,
        theme: &crate::plot::theme::Theme,
        want: crate::plot::theme::TitleLocation,
    ) {
        use crate::brush::Brush;
        use crate::plot::chrome::axis::{axis_side_to_channel_side, AxisPlacement};
        use crate::plot::theme::{text_concrete_defaults, Rotation, TitleLocation};
        use crate::text::TextRun;

        let root_pt = crate::plot::chrome::root_text_pt(theme);
        let text_defaults = text_concrete_defaults();
        for axis in &self.axes {
            let Some((title, is_placeholder)) = axis.title_or_placeholder() else {
                continue;
            };
            let AxisPlacement::Cartesian(side) = axis.placement() else {
                continue;
            };
            let (ch, side_idx) = axis_side_to_channel_side(side);
            let resolved = theme.resolved_axis(ch, side_idx);
            if resolved.title_location != want {
                continue;
            }
            let Some(el) = resolved.title else { continue };
            let el = if is_placeholder {
                crate::plot::chrome::text::placeholder_text_el(&el)
            } else {
                el
            };
            let style = text_style_from(
                &el,
                root_pt,
                crate::plot::theme::LengthAnchors::from_theme(theme),
            );
            let color = el
                .color
                .clone()
                .or_else(|| text_defaults.color.clone())
                .expect("text_concrete_defaults sets color");
            let brush = Brush::Solid(color.resolve(&theme.palette));
            let outline = text_outline_from(
                &el,
                &theme.palette,
                dpi,
                crate::plot::theme::LengthAnchors::from_theme(theme),
            );
            let angle = el
                .angle
                .or(text_defaults.angle)
                .expect("text_concrete_defaults sets angle");
            let margin = el
                .margin
                .or(text_defaults.margin)
                .expect("text_concrete_defaults sets margin");
            let markdown = matches!(el.markdown, Some(true));
            match resolved.title_location {
                TitleLocation::Outside => {
                    let slot = cartesian_axis_title_slot(side);
                    if let Some(rect) = layout.get(&self.patch_id, slot) {
                        // Stand the title off the chrome toward the
                        // panel by the title gap — the same margin
                        // `axis_title_cell` reserves.
                        let title_gap_px = crate::plot::chrome::linear_axis::pt_to_px(
                            resolved.title_gap.resolve(
                                crate::plot::chrome::linear_axis::TITLE_GAP_PT,
                                crate::plot::theme::LengthAnchors::from_theme(theme),
                            ),
                            dpi,
                        );
                        let rect =
                            crate::plot::chrome::text::inset_title_rect(rect, side, title_gap_px);
                        // The element margin insets the drawn block the
                        // same amount `axis_title_cell` reserves.
                        let (mt, mr, mb, ml) = margin.resolve(
                            root_pt,
                            crate::plot::theme::LengthAnchors::from_theme(theme),
                        );
                        let px = dpi / 72.0;
                        let rect = Rect::new(
                            rect.x0 + ml * px,
                            rect.y0 + mt * px,
                            (rect.x1 - mr * px).max(rect.x0 + ml * px),
                            (rect.y1 - mb * px).max(rect.y0 + mt * px),
                        );
                        scene.push_pick_scope(&crate::plot::pick::region_scope(slot));
                        scene.push_pick_scope(&crate::plot::pick::axis_scope(
                            axis.id(),
                            axis.scale_name(),
                        ));
                        scene.push_pick_scope(&crate::plot::pick::part_scope(
                            crate::plot::pick::PlotPart::AxisTitle,
                        ));
                        crate::plot::chrome::with_element_filter(
                            scene,
                            el.filter.as_ref(),
                            rect,
                            &theme.palette,
                            crate::plot::theme::LengthAnchors::from_theme(theme),
                            dpi,
                            |scene| {
                                if markdown {
                                    let fill_col = color.resolve(&theme.palette);
                                    draw_axis_title_markdown(
                                        scene,
                                        title,
                                        &style,
                                        fill_col,
                                        &theme.palette,
                                        &theme.rich_text,
                                        &self.images,
                                        dpi,
                                        rect,
                                        side,
                                        angle,
                                        self.label_editing,
                                    );
                                } else {
                                    draw_axis_title(
                                        scene,
                                        &TextRun::new(title, &style, dpi),
                                        rect,
                                        side,
                                        &brush,
                                        outline.as_ref(),
                                        angle,
                                    );
                                }
                            },
                        );
                        scene.pop_pick_scope();
                        scene.pop_pick_scope();
                        scene.pop_pick_scope();
                    }
                }
                TitleLocation::Inside => {
                    let Some(panel) = layout.get(&self.patch_id, Slot::Panel) else {
                        continue;
                    };
                    // An inside title reserves no chrome band, so its region
                    // is the panel it sits against rather than a title slot.
                    scene.push_pick_scope(&crate::plot::pick::region_scope(Slot::Panel));
                    scene.push_pick_scope(&crate::plot::pick::axis_scope(
                        axis.id(),
                        axis.scale_name(),
                    ));
                    scene.push_pick_scope(&crate::plot::pick::part_scope(
                        crate::plot::pick::PlotPart::AxisTitle,
                    ));
                    // Resolve the angle so the strip dims and the
                    // draw helper see a concrete rotation.
                    let baseline_deg: f32 = match side {
                        AxisSide::Top | AxisSide::Bottom => 0.0,
                        AxisSide::Left => -90.0,
                        AxisSide::Right => 90.0,
                    };
                    let resolved_deg = angle.resolve(baseline_deg);
                    let theta = (resolved_deg as f64).to_radians();
                    // Rotated text bbox dims (axis-aligned bounding
                    // box of the rotated string). Cross-axis sides
                    // use the bbox height for strip thickness;
                    // length-axis sides use the bbox width.
                    // Size the inside strip from the same shaper the
                    // draw pass will use — image registry included, so
                    // a `![](…)` tag reserves the room its image takes —
                    // wrapped at the panel-edge extent the draw wraps
                    // against, so an over-long title reserves its lines.
                    let (mt, mr, mb, ml) = margin.resolve(
                        root_pt,
                        crate::plot::theme::LengthAnchors::from_theme(theme),
                    );
                    let pt_to_px = dpi / 72.0;
                    let along_px = match side {
                        AxisSide::Left | AxisSide::Right => {
                            (panel.y1 - panel.y0 - (mt + mb) * pt_to_px).max(0.0)
                        }
                        AxisSide::Top | AxisSide::Bottom => {
                            (panel.x1 - panel.x0 - (ml + mr) * pt_to_px).max(0.0)
                        }
                    };
                    let wrap_px =
                        crate::plot::chrome::text::rotated_wrap_width(along_px, 0.0, theta);
                    let (text_w, text_h) = if markdown {
                        let r = crate::text::rich::RichTextRun::new_with_images(
                            title,
                            &style,
                            color.resolve(&theme.palette),
                            &theme.rich_text,
                            &theme.palette,
                            dpi,
                            &self.images,
                        );
                        r.set_max_width(wrap_px as f32, agalma::style::HAlign::Start);
                        (r.content_width(), r.current_height())
                    } else {
                        let r = TextRun::new(title, &style, dpi);
                        r.set_max_width(wrap_px as f32, agalma::style::HAlign::Start);
                        (r.content_width(), r.current_height())
                    };
                    let (rotated_w, rotated_h) = crate::plot::chrome::text::rotated_bbox(
                        text_w,
                        text_h,
                        theta.to_degrees() as f32,
                    );
                    // An inside title sits beyond the axis's own inside
                    // label rail — flush against the panel edge only when
                    // the rail draws outside or is blank.
                    let rail_inset = axis
                        .scale_name()
                        .and_then(|name| registry.get(name))
                        .map(|scale| {
                            crate::plot::chrome::axis::inside_title_inset(
                                scale,
                                side,
                                dpi,
                                theme,
                                &self.images,
                            )
                        })
                        .unwrap_or(0.0);
                    let strip_rect = match side {
                        AxisSide::Bottom => {
                            let h = rotated_h + (mt + mb) * pt_to_px;
                            Rect::new(
                                panel.x0,
                                panel.y1 - rail_inset - h,
                                panel.x1,
                                panel.y1 - rail_inset,
                            )
                        }
                        AxisSide::Top => {
                            let h = rotated_h + (mt + mb) * pt_to_px;
                            Rect::new(
                                panel.x0,
                                panel.y0 + rail_inset,
                                panel.x1,
                                panel.y0 + rail_inset + h,
                            )
                        }
                        AxisSide::Left => {
                            let w = rotated_w + (ml + mr) * pt_to_px;
                            Rect::new(
                                panel.x0 + rail_inset,
                                panel.y0,
                                panel.x0 + rail_inset + w,
                                panel.y1,
                            )
                        }
                        AxisSide::Right => {
                            let w = rotated_w + (ml + mr) * pt_to_px;
                            Rect::new(
                                panel.x1 - rail_inset - w,
                                panel.y0,
                                panel.x1 - rail_inset,
                                panel.y1,
                            )
                        }
                    };
                    // Use the layout-aware draw helper so the title
                    // element's align / valign / margin all flow
                    // through. `angle` is already baked into
                    // `concrete_angle_el` below — drop the original
                    // Along/Across into Degrees so the helper
                    // doesn't try to resolve against a baseline it
                    // doesn't know.
                    let concrete_angle_el = crate::plot::theme::TextElement {
                        angle: Some(Rotation::Degrees(resolved_deg)),
                        ..el.clone()
                    };
                    draw_label_element_in_rect(
                        scene,
                        title,
                        &concrete_angle_el,
                        strip_rect,
                        &theme.palette,
                        root_pt,
                        crate::plot::theme::LengthAnchors::from_theme(theme),
                        dpi,
                        crate::pick::PickId::Skip,
                        Some(&theme.rich_text),
                        &self.images,
                        self.label_editing,
                    );
                    scene.pop_pick_scope();
                    scene.pop_pick_scope();
                    scene.pop_pick_scope();
                }
            }
        }
    }
}

/// Pick the `(row, col, row_span, col_span)` placement for a plot-
/// level text slot (Title / Subtitle / Caption) based on the
/// theme's [`crate::plot::theme::AlignTo`] setting. `Edge` uses the
/// canonical anatomical span (PLOT_LEFT..=PLOT_RIGHT); `Panel`
/// narrows the column span to just the panel column so chrome text
/// aligns against the panel rather than the full plot interior.
pub(crate) fn title_band_placement(
    slot: Slot,
    align_to: crate::plot::theme::AlignTo,
) -> (u16, u16, u16, u16) {
    let (row, col, rs, cs) = slot.placement();
    match align_to {
        crate::plot::theme::AlignTo::Edge => (row, col, rs, cs),
        crate::plot::theme::AlignTo::Panel => (row, crate::composition::PANEL_COL, rs, 1),
    }
}

fn cartesian_axis_slot(side: AxisSide) -> Slot {
    match side {
        AxisSide::Left => Slot::AxisLeft,
        AxisSide::Right => Slot::AxisRight,
        AxisSide::Bottom => Slot::AxisBottom,
        AxisSide::Top => Slot::AxisTop,
    }
}

pub(crate) fn cartesian_axis_title_slot(side: AxisSide) -> Slot {
    match side {
        AxisSide::Left => Slot::AxisLeftTitle,
        AxisSide::Right => Slot::AxisRightTitle,
        AxisSide::Bottom => Slot::AxisBottomTitle,
        AxisSide::Top => Slot::AxisTopTitle,
    }
}

/// Bucket the plot's attached legends by `LegendSide`. Returns one
/// `(side, slot, members)` triple per side in a stable order (Right,
/// Left, Top, Bottom) so the layout solver and the draw loop iterate
/// in lockstep. Empty sides are still yielded — the caller checks
/// `members.is_empty()` to skip.
pub(crate) fn legends_grouped_by_side(
    legends: &[crate::plot::chrome::legend::Legend],
) -> Vec<(
    crate::scales::chrome::LegendSide,
    Slot,
    Vec<&crate::plot::chrome::legend::Legend>,
)> {
    use crate::scales::chrome::LegendSide;
    let mut out: Vec<(LegendSide, Slot, Vec<&crate::plot::chrome::legend::Legend>)> = vec![
        (LegendSide::Right, Slot::LegendRight, Vec::new()),
        (LegendSide::Left, Slot::LegendLeft, Vec::new()),
        (LegendSide::Top, Slot::LegendTop, Vec::new()),
        (LegendSide::Bottom, Slot::LegendBottom, Vec::new()),
    ];
    for legend in legends {
        if matches!(legend.side, LegendSide::InPanel { .. }) {
            continue;
        }
        for (side, _, group) in out.iter_mut() {
            if *side == legend.side {
                group.push(legend);
                break;
            }
        }
    }
    out
}

/// Partition the plot's legends by their [`crate::scales::chrome::Anchor`]
/// and `inset_pt` so each anchor's group is rendered as a single
/// in-panel stack. Only in-panel legends appear; the four
/// anatomical-side variants are skipped (see [`legends_grouped_by_side`]).
fn legends_grouped_in_panel(
    legends: &[crate::plot::chrome::legend::Legend],
) -> Vec<(
    crate::scales::chrome::Anchor,
    f64,
    Vec<&crate::plot::chrome::legend::Legend>,
)> {
    use crate::scales::chrome::LegendSide;
    let mut groups: Vec<(
        crate::scales::chrome::Anchor,
        f64,
        Vec<&crate::plot::chrome::legend::Legend>,
    )> = Vec::new();
    for legend in legends {
        let LegendSide::InPanel { anchor, inset_pt } = legend.side else {
            continue;
        };
        if let Some((_, _, group)) = groups
            .iter_mut()
            .find(|(a, inset, _)| *a == anchor && (inset - inset_pt).abs() < f64::EPSILON)
        {
            group.push(legend);
        } else {
            groups.push((anchor, inset_pt, vec![legend]));
        }
    }
    groups
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::{beside, Patch as CompPatch};
    use crate::plot::chrome::text::draw_text_element_in_rect;
    use crate::plot::geom::PointGeom;
    use crate::plot::scale;
    use crate::plot::theme::Theme;

    fn default_theme() -> Theme {
        Theme::default()
    }

    fn comp_with_two() -> Composition {
        beside(CompPatch::new("a"), CompPatch::new("b"))
    }

    #[test]
    fn text_style_from_propagates_full_font_spec() {
        use crate::plot::theme::{
            FontFeature, FontSpec, FontStyle, FontVariation, FontWeight, FontWidth, Length,
            TextElement,
        };
        use crate::text::{FontFamilyEntry, GenericFamilyKind};

        let element = TextElement {
            size_pt: Some(Length::Abs(12.0)),
            font: FontSpec {
                family: Some(vec![
                    FontFamilyEntry::Named("Helvetica".into()),
                    FontFamilyEntry::Named("Arial".into()),
                ]),
                weight: Some(FontWeight::BOLD),
                width: Some(FontWidth::Condensed),
                style: Some(FontStyle::Oblique(12.0)),
                features: vec![FontFeature::new(*b"tnum", 1), FontFeature::new(*b"ss01", 1)],
                variations: vec![FontVariation::new(*b"wght", 650.0)],
            },
            ..TextElement::default()
        };
        let style = text_style_from(&element, 10.0, crate::plot::theme::LengthAnchors::DEFAULT);
        assert!((style.size_pt - 12.0).abs() < 1e-3);
        assert_eq!(style.weight, 700);
        assert!((style.width - 0.75).abs() < 1e-6);
        assert_eq!(style.style, FontStyle::Oblique(12.0));
        assert_eq!(
            style.families,
            vec![
                FontFamilyEntry::Named("Helvetica".into()),
                FontFamilyEntry::Named("Arial".into()),
            ]
        );
        assert_eq!(style.features.len(), 2);
        assert_eq!(style.features[0].tag, *b"tnum");
        assert_eq!(style.features[0].value, 1);
        assert_eq!(style.features[1].tag, *b"ss01");
        assert_eq!(style.variations.len(), 1);
        assert_eq!(style.variations[0].tag, *b"wght");
        assert!((style.variations[0].value - 650.0).abs() < 1e-6);

        let serif = TextElement {
            size_pt: Some(Length::Abs(11.0)),
            font: FontSpec {
                family: Some(vec![FontFamilyEntry::Generic(GenericFamilyKind::Serif)]),
                ..FontSpec::default()
            },
            ..TextElement::default()
        };
        let s2 = text_style_from(&serif, 10.0, crate::plot::theme::LengthAnchors::DEFAULT);
        assert_eq!(
            s2.families,
            vec![FontFamilyEntry::Generic(GenericFamilyKind::Serif)]
        );
        assert_eq!(s2.style, FontStyle::Normal);
    }

    #[test]
    fn text_style_from_propagates_lineheight() {
        use crate::plot::theme::{Length, TextElement};
        use crate::text::LineHeight;
        let rel = TextElement {
            lineheight: Some(Length::Rel(1.4)),
            ..TextElement::default()
        };
        assert_eq!(
            text_style_from(&rel, 10.0, crate::plot::theme::LengthAnchors::DEFAULT).line_height,
            LineHeight::Mult(1.4)
        );
        let abs = TextElement {
            lineheight: Some(Length::Abs(14.0)),
            ..TextElement::default()
        };
        assert_eq!(
            text_style_from(&abs, 10.0, crate::plot::theme::LengthAnchors::DEFAULT).line_height,
            LineHeight::Absolute(14.0)
        );
    }

    // ─── Chrome text outlines ────────────────────────────────────────

    #[test]
    fn text_outline_from_is_none_without_a_stroke_color() {
        use crate::plot::theme::{Length, Palette, TextElement};
        let el = TextElement {
            text_linewidth_pt: Some(Length::Abs(2.0)),
            ..TextElement::default()
        };
        assert!(text_outline_from(
            &el,
            &Palette::default(),
            96.0,
            crate::plot::theme::LengthAnchors::DEFAULT
        )
        .is_none());
    }

    #[test]
    fn text_outline_from_resolves_palette_and_dpi() {
        use crate::plot::theme::{Length, Palette, TextElement, ThemeColor};
        let el = TextElement {
            text_stroke: Some(ThemeColor::Accent),
            text_linewidth_pt: Some(Length::Abs(2.0)),
            ..TextElement::default()
        };
        let palette = Palette::default();
        let o = text_outline_from(
            &el,
            &palette,
            144.0,
            crate::plot::theme::LengthAnchors::DEFAULT,
        )
        .expect("outline");
        // 2 pt at 144 dpi = 4 px.
        assert!((o.stroke.width - 4.0).abs() < 1e-9, "{}", o.stroke.width);
        assert!(o.brush.key_eq(&crate::brush::Brush::Solid(palette.accent)));
    }

    #[test]
    fn text_outline_from_is_none_for_zero_width() {
        use crate::plot::theme::{Length, Palette, TextElement, ThemeColor};
        // The documented way for a child layer to clear an outline a
        // parent set, since `text_stroke: None` cannot express it.
        let el = TextElement {
            text_stroke: Some(ThemeColor::Ink),
            text_linewidth_pt: Some(Length::Abs(0.0)),
            ..TextElement::default()
        };
        assert!(text_outline_from(
            &el,
            &Palette::default(),
            96.0,
            crate::plot::theme::LengthAnchors::DEFAULT
        )
        .is_none());
    }

    /// Every recorded glyph run, split into (stroked, filled) passes in
    /// emission order.
    fn glyph_passes(
        scene: &crate::scene::recording::RecordingScene,
    ) -> (
        Vec<crate::scene::recording::OwnedGlyphRun>,
        Vec<crate::scene::recording::OwnedGlyphRun>,
    ) {
        use crate::scene::recording::Op;
        let runs: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(g) => Some(g.clone()),
                _ => None,
            })
            .collect();
        let stroked = runs.iter().filter(|g| g.style.is_some()).cloned().collect();
        let filled = runs.iter().filter(|g| g.style.is_none()).cloned().collect();
        (stroked, filled)
    }

    fn outlined_text_element(
        angle: Option<crate::plot::theme::Rotation>,
    ) -> crate::plot::theme::TextElement {
        use crate::plot::theme::{Length, TextElement, ThemeColor};
        TextElement {
            text_stroke: Some(ThemeColor::Fixed(crate::color::rgb(0.0, 0.0, 1.0))),
            text_linewidth_pt: Some(Length::Abs(1.5)),
            angle,
            ..TextElement::default()
        }
    }

    fn record_text_element(
        el: &crate::plot::theme::TextElement,
    ) -> crate::scene::recording::RecordingScene {
        use crate::plot::theme::Palette;
        let mut scene = crate::scene::recording::RecordingScene::default();
        draw_text_element_in_rect(
            &mut scene,
            "Outlined",
            el,
            Rect::new(0.0, 0.0, 200.0, 40.0),
            &Palette::default(),
            11.0,
            crate::plot::theme::LengthAnchors::DEFAULT,
            96.0,
            crate::pick::PickId::Id(7),
            None,
            &crate::image_registry::no_images(),
        );
        scene
    }

    #[test]
    fn chrome_text_emits_the_outline_pass_before_the_fill() {
        use crate::scene::recording::Op;
        let scene = record_text_element(&outlined_text_element(None));
        let (stroked, filled) = glyph_passes(&scene);
        assert!(!stroked.is_empty(), "expected a stroked pass");
        assert!(!filled.is_empty(), "expected a filled pass");

        // The stroke pass must come first so it sits behind the fill.
        let first_stroked = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::DrawGlyphs(g) if g.style.is_some()))
            .expect("stroked op");
        let first_filled = scene
            .ops
            .iter()
            .position(|op| matches!(op, Op::DrawGlyphs(g) if g.style.is_none()))
            .expect("filled op");
        assert!(
            first_stroked < first_filled,
            "outline pass must precede the fill: {first_stroked} vs {first_filled}"
        );

        // The fill owns picking; the outline is not indexed.
        assert_eq!(stroked[0].pick_id, crate::pick::PickId::Skip);
        assert_eq!(filled[0].pick_id, crate::pick::PickId::Id(7));
        // Same glyphs, so the outline traces the visible text.
        assert_eq!(stroked[0].glyphs.len(), filled[0].glyphs.len());
    }

    #[test]
    fn chrome_text_without_a_stroke_color_emits_no_outline_pass() {
        use crate::plot::theme::TextElement;
        let scene = record_text_element(&TextElement::default());
        let (stroked, filled) = glyph_passes(&scene);
        assert!(
            stroked.is_empty(),
            "unset text_stroke must not halo chrome text"
        );
        assert!(!filled.is_empty(), "expected a filled pass");
    }

    #[test]
    fn chrome_text_markdown_bold_produces_extra_glyph_weight_variance() {
        // A chrome slot with `markdown = Some(true)` and a `**bold**`
        // fragment should shape via the rich pipeline — parley splits
        // the run at the weight boundary, producing more than one
        // glyph run (each with its own font size). Plain path would
        // render `**bold**` as literal glyphs in one run.
        use crate::plot::theme::TextElement;
        let el = TextElement {
            markdown: Some(true),
            ..TextElement::default()
        };
        let sheet = std::sync::Arc::new(crate::text::rich::RichTextStyleSheet::new());
        let mut scene = crate::scene::recording::RecordingScene::default();
        draw_text_element_in_rect(
            &mut scene,
            "plain **bold** back",
            &el,
            Rect::new(0.0, 0.0, 400.0, 40.0),
            &crate::plot::theme::Palette::default(),
            11.0,
            crate::plot::theme::LengthAnchors::DEFAULT,
            96.0,
            crate::pick::PickId::Skip,
            Some(&sheet),
            &crate::image_registry::no_images(),
        );
        use crate::scene::recording::Op;
        let runs: Vec<_> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(gr) => Some(gr),
                _ => None,
            })
            .collect();
        assert!(
            runs.len() >= 2,
            "markdown chrome should split at the strong boundary; got {} runs",
            runs.len()
        );
    }

    #[test]
    fn chrome_text_markdown_false_uses_plain_path() {
        // When `markdown = Some(false)`, `**` markers are rendered as
        // literal characters (plain path). A single glyph run typical
        // of plain text.
        use crate::plot::theme::TextElement;
        let el = TextElement {
            markdown: Some(false),
            ..TextElement::default()
        };
        let sheet = std::sync::Arc::new(crate::text::rich::RichTextStyleSheet::new());
        let mut scene = crate::scene::recording::RecordingScene::default();
        draw_text_element_in_rect(
            &mut scene,
            "**not markdown**",
            &el,
            Rect::new(0.0, 0.0, 400.0, 40.0),
            &crate::plot::theme::Palette::default(),
            11.0,
            crate::plot::theme::LengthAnchors::DEFAULT,
            96.0,
            crate::pick::PickId::Skip,
            Some(&sheet),
            &crate::image_registry::no_images(),
        );
        use crate::scene::recording::Op;
        // Every glyph run has the same font_size on the plain path.
        let sizes: std::collections::HashSet<u32> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::DrawGlyphs(gr) => Some(gr.font_size.to_bits()),
                _ => None,
            })
            .collect();
        assert_eq!(sizes.len(), 1, "plain path should use one font size");
    }

    #[test]
    fn rotated_chrome_text_outlines_under_the_same_transform() {
        use crate::plot::theme::Rotation;
        let scene = record_text_element(&outlined_text_element(Some(Rotation::Degrees(45.0))));
        let (stroked, filled) = glyph_passes(&scene);
        assert!(!stroked.is_empty() && !filled.is_empty());
        // A mismatched transform would slide the halo off the glyphs.
        assert_eq!(stroked[0].transform, filled[0].transform);
        assert_eq!(stroked[0].glyphs.len(), filled[0].glyphs.len());
        for (s, f) in stroked[0].glyphs.iter().zip(filled[0].glyphs.iter()) {
            assert_eq!((s.x, s.y), (f.x, f.y));
        }
    }

    #[test]
    #[should_panic(expected = "no patch with id")]
    fn new_panics_on_unknown_patch() {
        let c = comp_with_two();
        let _ = Plot::new(&c, "nope");
    }

    #[test]
    fn new_accepts_known_patch() {
        let c = comp_with_two();
        let p = Plot::new(&c, "a");
        assert_eq!(p.patch_id(), "a");
    }

    #[test]
    fn chaining_sets_fields() {
        let c = comp_with_two();
        let p = Plot::new(&c, "a")
            .title("T")
            .subtitle("S")
            .bind("x", "time")
            .bind("y", "price");
        assert_eq!(p.title.as_deref(), Some("T"));
        assert_eq!(p.subtitle.as_deref(), Some("S"));
        assert_eq!(p.binding("x"), Some("time"));
        assert_eq!(p.binding("y"), Some("price"));
    }

    #[test]
    fn cartesian_aspect_ratio_propagates_extents() {
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=5.0));
        // ratio = 2 means x-step is 2x y-step. Panel demand:
        // (x_extent * ratio, y_extent) = (10 * 2, 5) = (20, 5).
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(2.0);
        let (w, h) = p.desired_panel_aspect(&reg).expect("aspect set");
        assert!((w - 20.0).abs() < 1e-4, "w = {w}");
        assert!((h - 5.0).abs() < 1e-4, "h = {h}");
    }

    #[test]
    fn cartesian_aspect_ratio_default_is_none() {
        let c = comp_with_two();
        let reg = ScaleRegistry::new();
        let p = Plot::new(&c, "a");
        assert!(p.desired_panel_aspect(&reg).is_none());
    }

    #[test]
    fn cartesian_aspect_ratio_needs_continuous_extents() {
        // Discrete scales have no `extent()` — should fall back to
        // None even with aspect_ratio set.
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert(
            "x",
            scale::discrete(Vec::<crate::scales::value::Value>::new()),
        );
        reg.insert("y", scale::continuous(0.0..=1.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(1.0);
        assert!(p.desired_panel_aspect(&reg).is_none());
    }

    #[test]
    fn range_mode_skips_panel_lock() {
        // Range mode honors the ratio at draw time by expanding scale
        // ranges, so the patch should not be aspect-locked.
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=5.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(2.0)
            .aspect_mode(AspectMode::Range);
        assert!(p.desired_panel_aspect(&reg).is_none());
    }

    #[test]
    fn range_mode_expands_x_when_panel_is_wide() {
        // ratio=1, x=[0,10], y=[0,10], panel 200×100.
        // target x_extent/y_extent = 200 / (100 * 1) = 2.
        // current = 1 < 2 → expand x to extent 20, padding ±5.
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=10.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(1.0)
            .aspect_mode(AspectMode::Range);
        let panel = Rect::new(0.0, 0.0, 200.0, 100.0);
        let overlay = p.build_aspect_overlay(panel, &reg);
        let adjusted = overlay.get("x").expect("x scale overridden");
        match adjusted.input_range() {
            Some(crate::scales::input::InputRange::Continuous { min, max }) => {
                assert!((min - (-5.0)).abs() < 1e-9, "x min = {min}");
                assert!((max - 15.0).abs() < 1e-9, "x max = {max}");
            }
            other => panic!("expected continuous range, got {other:?}"),
        }
        assert!(!overlay.contains_key("y"), "y should be untouched");
    }

    #[test]
    fn range_mode_expands_y_when_panel_is_tall() {
        // ratio=1, x=[0,10], y=[0,10], panel 100×200.
        // target = 100 / 200 = 0.5. current = 1 > 0.5 → expand y.
        // new_y_extent = 10 / 0.5 = 20, padding ±5.
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=10.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(1.0)
            .aspect_mode(AspectMode::Range);
        let panel = Rect::new(0.0, 0.0, 100.0, 200.0);
        let overlay = p.build_aspect_overlay(panel, &reg);
        let adjusted = overlay.get("y").expect("y scale overridden");
        match adjusted.input_range() {
            Some(crate::scales::input::InputRange::Continuous { min, max }) => {
                assert!((min - (-5.0)).abs() < 1e-9, "y min = {min}");
                assert!((max - 15.0).abs() < 1e-9, "y max = {max}");
            }
            other => panic!("expected continuous range, got {other:?}"),
        }
        assert!(!overlay.contains_key("x"), "x should be untouched");
    }

    #[test]
    fn range_mode_expands_in_transformed_space() {
        // Sqrt x over [0, 100] has transformed extent sqrt(100) = 10;
        // identity y over [0, 10] has extent 10. ratio=1, panel 200×100
        // → target = 2, so the transformed x extent must double to 20.
        // Symmetric in transformed space: [-5, 15] → inverse keeps the
        // non-negative branch, so the data domain is NOT a naive [±].
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert(
            "x",
            scale::continuous(0.0..=100.0).with_transform(crate::scales::TransformKind::Sqrt),
        );
        reg.insert("y", scale::continuous(0.0..=10.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(1.0)
            .aspect_mode(AspectMode::Range);
        let panel = Rect::new(0.0, 0.0, 200.0, 100.0);
        let overlay = p.build_aspect_overlay(panel, &reg);
        let adjusted = overlay.get("x").expect("x scale overridden");
        match adjusted.input_range() {
            Some(crate::scales::input::InputRange::Continuous { min, max }) => {
                // Symmetric expansion in transformed space [-5, 15] would
                // dip below the sqrt domain; the low side clamps to 0 and
                // the slack moves to the high side → transformed [0, 20],
                // i.e. data [0, 400].
                assert!(*min >= 0.0, "x min must stay in the sqrt domain, got {min}");
                assert!((min - 0.0).abs() < 1e-9, "x min = {min}");
                assert!((max - 400.0).abs() < 1e-6, "x max = {max}");
            }
            other => panic!("expected continuous range, got {other:?}"),
        }
        assert!(!overlay.contains_key("y"), "y should be untouched");
    }

    #[test]
    fn range_mode_panel_mode_skips_overlay() {
        // Default Panel mode → overlay is always empty even with a
        // ratio set; the patch-aspect path handles it instead.
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=10.0));
        let p = Plot::new(&c, "a")
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(1.0);
        let panel = Rect::new(0.0, 0.0, 200.0, 100.0);
        let overlay = p.build_aspect_overlay(panel, &reg);
        assert!(overlay.is_empty());
    }

    #[test]
    fn range_mode_polar_drops_bbox_lock() {
        // Default-polar Panel mode locks the patch to the bbox aspect
        // (1:1 for a full circle); Range mode releases that lock so
        // the panel can flex and the disk centres inside.
        use crate::plot::projection::Projection;
        let c = comp_with_two();
        let reg = ScaleRegistry::new();
        let panel_mode = Plot::new(&c, "a").projection(Projection::polar());
        let (w, h) = panel_mode
            .desired_panel_aspect(&reg)
            .expect("polar reports bbox aspect");
        assert!(
            (w - h).abs() < 1e-4,
            "expected 1:1 full-circle, got {w}:{h}"
        );
        let range_mode = Plot::new(&c, "a")
            .projection(Projection::polar())
            .aspect_mode(AspectMode::Range);
        assert!(range_mode.desired_panel_aspect(&reg).is_none());
    }

    #[test]
    fn range_mode_polar_skips_overlay() {
        // Polar projections never produce a scale overlay — Range mode
        // just affects the patch lock; the disk geometry is handled by
        // the projection's own panel-inscription code.
        use crate::plot::projection::Projection;
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("x", scale::continuous(0.0..=10.0));
        reg.insert("y", scale::continuous(0.0..=10.0));
        let p = Plot::new(&c, "a")
            .projection(Projection::polar())
            .bind("x", "x")
            .bind("y", "y")
            .aspect_ratio(2.0)
            .aspect_mode(AspectMode::Range);
        let panel = Rect::new(0.0, 0.0, 200.0, 100.0);
        assert!(p.build_aspect_overlay(panel, &reg).is_empty());
    }

    #[test]
    fn range_mode_custom_projection_uses_custom_bindings() {
        use crate::plot::projection::{CustomProjection, Projection};
        use crate::scales::geometry::Polygon as GeoPolygon;
        // Custom projection with non-default channel names — overlay
        // must pick up "lon" / "lat", not "x" / "y".
        let c = comp_with_two();
        let mut reg = ScaleRegistry::new();
        reg.insert("lon_scale", scale::continuous(0.0..=10.0));
        reg.insert("lat_scale", scale::continuous(0.0..=10.0));
        let outline = GeoPolygon::new(vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]);
        let proj = Projection::Custom(CustomProjection::new([outline]).channels("lon", "lat"));
        let p = Plot::new(&c, "a")
            .projection(proj)
            .bind("lon", "lon_scale")
            .bind("lat", "lat_scale")
            .aspect_ratio(1.0)
            .aspect_mode(AspectMode::Range);
        let panel = Rect::new(0.0, 0.0, 200.0, 100.0);
        let overlay = p.build_aspect_overlay(panel, &reg);
        assert!(
            overlay.contains_key("lon_scale"),
            "should overlay lon_scale"
        );
        assert!(
            !overlay.contains_key("lat_scale"),
            "lat_scale should be untouched"
        );
        match overlay.get("lon_scale").unwrap().input_range() {
            Some(crate::scales::input::InputRange::Continuous { min, max }) => {
                assert!((min - (-5.0)).abs() < 1e-9, "lon min = {min}");
                assert!((max - 15.0).abs() < 1e-9, "lon max = {max}");
            }
            other => panic!("expected continuous range, got {other:?}"),
        }
    }

    #[test]
    fn unbind_removes_binding() {
        let c = comp_with_two();
        let mut p = Plot::new(&c, "a").bind("x", "time");
        assert_eq!(p.binding("x"), Some("time"));
        assert_eq!(p.unbind("x").as_deref(), Some("time"));
        assert!(p.binding("x").is_none());
    }

    #[test]
    fn add_remove_geom_round_trip() {
        let c = comp_with_two();
        let mut p = Plot::new(&c, "a");
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64])
            .set("y", vec![0.0_f64])
            .build();
        let id = p.add_geom(g);
        assert!(p.geom_ids().any(|gid| gid == id));
        assert!(p.remove_geom(id).is_some());
        assert!(!p.geom_ids().any(|gid| gid == id));
    }

    #[test]
    fn update_geom_runs_closure() {
        let c = comp_with_two();
        let mut p = Plot::new(&c, "a");
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0])
            .set("y", vec![0.0_f64, 1.0])
            .build();
        let id = p.add_geom(g);
        p.update_geom::<PointGeom>(id, |g| {
            g.set("y", vec![5.0_f64, 6.0]);
        });
        // No assertion on internal channel state — just verify the
        // closure ran without panicking and the geom is still there.
        assert!(p.geom_ids().any(|gid| gid == id));
    }

    #[test]
    fn draw_panel_into_skips_when_panel_missing() {
        // A composition where patch "a" exists but has no Panel slot in
        // the solved layout. draw_panel_into should silently no-op.
        let c = comp_with_two();
        let mut p = Plot::new(&c, "a");
        let g = PointGeom::builder()
            .set("x", vec![0.5_f64])
            .set("y", vec![0.5_f64])
            .set("fill", crate::color::Color::new([1.0, 0.0, 0.0, 1.0]))
            .build();
        p.add_geom(g);
        let layout = c.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
        let mut scene = crate::scene::recording::RecordingScene::default();
        let registry = ScaleRegistry::new();
        p.draw_panel_into(&mut scene, &layout, &registry, 96.0, &default_theme());
        // The composition itself emits no ops; only checking that we
        // didn't panic.
        let _ = scene.ops.len();
    }

    #[test]
    fn draw_panel_into_emits_user_pick_ids() {
        // End-to-end: a plot with a user-supplied pick_id channel emits
        // those ids directly through the SceneBuilder. No table, no
        // translation.
        let c = comp_with_two();
        let mut p = Plot::new(&c, "a");
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 2.0])
            .set("fill", crate::color::Color::new([1.0, 0.0, 0.0, 1.0]))
            .set("pick_id", vec![100_i64, 200, 300])
            .build();
        p.add_geom(g);
        use crate::composition::Patch as CompPatch;
        use crate::layout::Cell;
        let comp = beside(
            CompPatch::new("a").slot(Slot::Panel, Cell::empty()),
            CompPatch::new("b"),
        );
        let layout = comp.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
        let mut scene = crate::scene::recording::RecordingScene::default();
        let registry = ScaleRegistry::new();
        p.draw_panel_into(&mut scene, &layout, &registry, 96.0, &default_theme());
        let ids: Vec<u32> = scene
            .ops
            .iter()
            .filter_map(|op| match op {
                crate::scene::recording::Op::Fill {
                    pick_id: crate::pick::PickId::Id(n),
                    ..
                } => Some(*n),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec![100, 200, 300]);
    }

    // Text-feature-only tests below.
    mod text {
        use super::*;
        use crate::composition::Patch as CompPatch;

        fn make_with_x() -> (Composition, ScaleRegistry, Plot) {
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let registry = ScaleRegistry::new().with("x", scale::continuous(0.0..=10.0));
            let plot = Plot::new(&c, "a").bind("x", "x");
            (c, registry, plot)
        }

        #[test]
        fn wire_drops_axis_bottom_when_explicit_axis_added() {
            // Explicit `add_axis` populates the matching slot;
            // without it the slot stays empty.
            use crate::plot::chrome::axis::{Axis, AxisPlacement};
            let (_c, registry, mut plot) = make_with_x();
            plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)));
            let patch = plot.wire(CompPatch::new("a"), &registry, 96.0, &default_theme());
            let comp = beside(patch, CompPatch::new("b"));
            let layout = comp.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
            assert!(layout.get("a", Slot::AxisBottom).is_some());
            assert!(layout.get("a", Slot::Panel).is_some());
            assert!(layout.get("a", Slot::AxisLeft).is_none());
        }

        /// A theme whose plot title opts into markdown.
        fn markdown_title_theme() -> crate::plot::theme::Theme {
            use crate::plot::theme::{Element, TextElement};
            let mut theme = default_theme();
            theme.title = Element::Set(TextElement {
                markdown: Some(true),
                ..TextElement::default()
            });
            theme
        }

        fn title_slot_height(theme: &crate::plot::theme::Theme, title: &str) -> f64 {
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let plot = Plot::new(&c, "a").title(title);
            let registry = ScaleRegistry::new();
            let patch = plot.wire(CompPatch::new("a"), &registry, 96.0, theme);
            let comp = beside(patch, CompPatch::new("b"));
            let layout = comp.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
            let r = layout.get("a", Slot::Title).expect("title slot");
            r.y1 - r.y0
        }

        #[test]
        fn markdown_title_slot_is_measured_through_the_rich_shaper() {
            // A multi-block markdown title has to reserve room for
            // every block, not for one line of its raw source.
            let theme = markdown_title_theme();
            let one_line = title_slot_height(&theme, "Just a title");
            let two_blocks = title_slot_height(&theme, "# Heading\n\nAnd a paragraph");
            assert!(
                two_blocks > one_line * 1.5,
                "markdown title measured flat ({one_line} vs {two_blocks})"
            );
        }

        #[test]
        fn plain_title_slot_ignores_markdown_syntax() {
            // Without the opt-in the same source measures as one line
            // of literal text.
            let theme = default_theme();
            let one_line = title_slot_height(&theme, "Just a title");
            let markdown_source = title_slot_height(&theme, "# Heading");
            assert!(
                (markdown_source - one_line).abs() < 1.0,
                "plain title should stay one line ({one_line} vs {markdown_source})"
            );
        }

        #[test]
        fn wire_includes_title_slot() {
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let plot = Plot::new(&c, "a").title("Hello");
            let registry = ScaleRegistry::new();
            let patch = plot.wire(CompPatch::new("a"), &registry, 96.0, &default_theme());
            let comp = beside(patch, CompPatch::new("b"));
            let layout = comp.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
            assert!(layout.get("a", Slot::Title).is_some());
        }

        #[test]
        fn wire_skips_unbound_axis() {
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let plot = Plot::new(&c, "a"); // no bindings
            let registry = ScaleRegistry::new();
            let patch = plot.wire(CompPatch::new("a"), &registry, 96.0, &default_theme());
            let comp = beside(patch, CompPatch::new("b"));
            let layout = comp.solve(crate::geometry::Size::new(400.0, 300.0), 96.0);
            // Only Panel; no axes / titles.
            assert!(layout.get("a", Slot::AxisBottom).is_none());
            assert!(layout.get("a", Slot::AxisLeft).is_none());
            assert!(layout.get("a", Slot::Panel).is_some());
        }

        #[test]
        fn shared_x_scale_drives_two_plots() {
            // Two plots sharing the same scale name, each with an
            // explicit bottom axis → both get AxisBottom chrome
            // cells that report the same dimensions.
            use crate::plot::chrome::axis::{Axis, AxisPlacement};
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let registry = ScaleRegistry::new().with("time", scale::continuous(0.0..=100.0));
            let mut plot_a = Plot::new(&c, "a").bind("x", "time");
            plot_a.add_axis(Axis::rail(
                "time",
                AxisPlacement::Cartesian(AxisSide::Bottom),
            ));
            let mut plot_b = Plot::new(&c, "b").bind("x", "time");
            plot_b.add_axis(Axis::rail(
                "time",
                AxisPlacement::Cartesian(AxisSide::Bottom),
            ));
            let theme = default_theme();
            let comp = beside(
                plot_a.wire(CompPatch::new("a"), &registry, 96.0, &theme),
                plot_b.wire(CompPatch::new("b"), &registry, 96.0, &theme),
            );
            let layout = comp.solve(crate::geometry::Size::new(1000.0, 300.0), 96.0);
            let axis_a = layout.get("a", Slot::AxisBottom).unwrap();
            let axis_b = layout.get("b", Slot::AxisBottom).unwrap();
            assert!((axis_a.y1 - axis_a.y0 - (axis_b.y1 - axis_b.y0)).abs() < 0.5);
        }

        // Legend ring width for a plot carrying `legends`, wired and
        // solved against `registry`.
        fn legend_ring_width(
            registry: &ScaleRegistry,
            legends: Vec<crate::plot::chrome::legend::Legend>,
        ) -> f64 {
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let mut plot = Plot::new(&c, "a");
            for l in legends {
                plot.add_legend(l);
            }
            let patch = plot.wire(CompPatch::new("a"), registry, 96.0, &default_theme());
            let comp = beside(patch, CompPatch::new("b"));
            let layout = comp.solve(crate::geometry::Size::new(800.0, 400.0), 96.0);
            let r = layout.get("a", Slot::LegendRight).expect("legend ring");
            r.x1 - r.x0
        }

        #[test]
        fn wire_reserves_one_ring_for_equivalent_domain_scales() {
            use crate::plot::chrome::legend::{Legend, LegendKeySpec};
            use crate::scales::value::Value;
            let cats: Vec<Value> = ["Alpha", "Beta"]
                .iter()
                .map(|s| Value::String(std::sync::Arc::from(*s)))
                .collect();
            let registry = ScaleRegistry::new()
                .with("cat_fill", scale::discrete(cats.clone()))
                .with("cat_shape", scale::discrete(cats.clone()))
                .with(
                    "other",
                    scale::discrete([Value::String(std::sync::Arc::from("Gamma"))]),
                );

            let fill = || {
                Legend::new("cat_fill")
                    .title("Category")
                    .key(LegendKeySpec::rect().scaled("fill", "cat_fill"))
            };
            let shape = || {
                Legend::new("cat_shape")
                    .title("Category")
                    .key(LegendKeySpec::point().scaled("shape", "cat_shape"))
            };

            // Two legends over separately configured but identically
            // trained scales occupy exactly the ring one of them does.
            let one = legend_ring_width(&registry, vec![fill()]);
            let merged = legend_ring_width(&registry, vec![fill(), shape()]);
            assert!(
                (merged - one).abs() < 0.5,
                "equivalent domains collapse: {merged} vs {one}"
            );

            // A scale trained to different values keeps its own block,
            // which widens the ring.
            let separate = legend_ring_width(
                &registry,
                vec![
                    fill(),
                    Legend::new("other")
                        .title("Category")
                        .key(LegendKeySpec::point().scaled("shape", "other")),
                ],
            );
            assert!(
                separate > one + 0.5,
                "incompatible domains stay apart: {separate} vs {one}"
            );
        }

        #[test]
        fn add_legend_separate_opts_out_of_collapse() {
            use crate::plot::chrome::legend::{Legend, LegendKeySpec};
            use crate::scales::value::Value;
            let cats: Vec<Value> = ["Alpha", "Beta"]
                .iter()
                .map(|s| Value::String(std::sync::Arc::from(*s)))
                .collect();
            let registry = ScaleRegistry::new().with("cat_fill", scale::discrete(cats));
            let c = beside(CompPatch::new("a"), CompPatch::new("b"));
            let mut plot = Plot::new(&c, "a");
            let key = || {
                Legend::new("cat_fill")
                    .title("Category")
                    .key(LegendKeySpec::rect().scaled("fill", "cat_fill"))
            };
            plot.add_legend(key());
            plot.add_legend_separate(key());
            let collapsed =
                crate::plot::chrome::legend::collapse_legends(plot.legends(), &registry);
            assert_eq!(collapsed.len(), 2);
        }
    }
}
