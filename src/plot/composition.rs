//! `PlotComposition` — the orchestrator that owns the layout composition,
//! the scale registry, and the attached plots. The canonical user-facing
//! surface above the per-plot primitives in [`crate::plot::plot`].
//!
//! Lifecycle:
//!
//! 1. User builds a `Composition` (the layout shape — named, empty
//!    patches) and hands it to `PlotComposition::new(&comp)`.
//!    The orchestrator captures a clone-friendly description of the
//!    composition shape (placements + ids + tracks + the composition's
//!    own aspect / margin / padding), leaving the caller's value intact.
//! 2. User registers scales by name (`add_scale` / `insert_scale`) and
//!    attaches `Plot`s (`with_plot` / `attach_plot`). Each plot is
//!    bound to a patch id from the composition.
//! 3. User calls `render(scene, size, dpi)`. The orchestrator rebuilds
//!    the composition with each plot's chrome wired in, solves, and
//!    drives each plot's draw passes in layering order. Layout is
//!    cached and reused across renders when nothing layout-affecting
//!    has changed.
//!
//! Dirty tracking is classified by reach. Mutations through
//! `update_scale` / `attach_plot` / `detach_plot` — and `update_plot`
//! closures that touch chrome — flip `layout_dirty` so the next render
//! re-solves; a paint-only `update_plot` (geom channels, filters)
//! leaves the solved layout valid. Size / dpi changes implicitly
//! invalidate too. Per-plot and per-scale dirty stamps are generation
//! values compared against the generation the last render observed;
//! the materialized scale registry is cached against them, and the
//! wired (unsolved) composition is cached against a wire generation
//! that paint-only mutations and size changes leave alone — a resize
//! re-solves a clone instead of re-measuring chrome. Draw passes are
//! not yet gated: every render re-draws every plot.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use crate::composition::{spacer, Composition, CompositionLayout, Element, Patch, Span};
use crate::geometry::Size;
use crate::layout::{Inset, Track};
use crate::scene::SceneBuilder;

use super::plot::with_mutated;

/// Run one plot's draw pass, routing through the plot's scene mutator
/// when it has one. The orchestrator interleaves passes across plots,
/// so the whole-plot wrap happens per call site rather than around a
/// contiguous span.
fn draw_plot_phase(
    plot: &Plot,
    scene: &mut dyn SceneBuilder,
    dpi: f64,
    f: impl FnOnce(&Plot, &mut dyn SceneBuilder),
) {
    match plot.mutator_handle() {
        Some(m) => with_mutated(&m, scene, dpi, |s| f(plot, s)),
        _ => f(plot, scene),
    }
}

/// [`draw_plot_phase`] for the passes that need `&mut Plot`.
fn draw_plot_phase_mut(
    plot: &mut Plot,
    scene: &mut dyn SceneBuilder,
    dpi: f64,
    f: impl FnOnce(&mut Plot, &mut dyn SceneBuilder),
) {
    match plot.mutator_handle() {
        Some(m) => with_mutated(&m, scene, dpi, |s| f(plot, s)),
        _ => f(plot, scene),
    }
}
use crate::shape::ShapeRegistry;

use super::plot::Plot;
use super::plot::PlotDirty;
use super::scale::{Scale, ScaleRegistry};
use super::theme::Theme;

use super::scale::AxisSide;

/// Id given to the root composition when the caller didn't name it with
/// [`Composition::id`]. Composition-level chrome rects resolve as
/// `(composition_id, region)`, so the root needs an id before any of its
/// chrome can be looked up in the solved layout.
const ROOT_COMPOSITION_ID: &str = "__hephaestus_root__";

// ─── Template ────────────────────────────────────────────────────────────────

/// Clone-friendly description of a [`Composition`]'s shape — captured at
/// `PlotComposition::new` so a composition (which may contain non-Clone
/// `Cell` values) can be rebuilt fresh on every render with each plot's
/// chrome wired in.
///
/// Captures placement metadata, ids, and the composition's own geometry
/// fields (aspect / margin / padding). Chrome *cells* attached directly
/// to a patch or a composition before passing it to
/// `PlotComposition::new` are **dropped** — the orchestrator expects
/// empty patches and re-attaches chrome from each plot (and from its own
/// composition-level chrome state) on every render. A raw `Cell` can
/// reserve space but carries nothing the orchestrator could draw, so
/// preserving it would produce reserved-but-blank chrome bands.
#[derive(Debug, Clone)]
pub(crate) struct CompositionTemplate {
    /// The composition's id. Composition-level chrome rects resolve as
    /// `(id, region)`, so the root is always given one — see
    /// [`ROOT_COMPOSITION_ID`].
    pub(crate) id: Option<String>,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) widths: Vec<Track>,
    pub(crate) heights: Vec<Track>,
    pub(crate) aspect: Option<(f64, f64)>,
    pub(crate) margin: Inset,
    pub(crate) padding: Inset,
    pub(crate) placements: Vec<PlacementTemplate>,
}

#[derive(Debug, Clone)]
pub(crate) struct PlacementTemplate {
    pub(crate) row: u16,
    pub(crate) col: u16,
    pub(crate) span: Span,
    pub(crate) element: ElementTemplate,
}

#[derive(Debug, Clone)]
pub(crate) enum ElementTemplate {
    /// Named patch (rebuilt as `Patch::new(id)`). Any pre-attached chrome
    /// is ignored.
    NamedPatch(String),
    /// Anonymous spacer.
    Spacer,
    /// Nested composition (placed via `Composition::place`). Boxed —
    /// a nested template dwarfs the other variants.
    Composition(Box<CompositionTemplate>),
}

/// One entry in [`PlotComposition::scope_tree`]: a patch or a nested
/// composition, in template walk order.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ScopeEntry {
    /// Patch or composition id.
    pub id: String,
    /// What the entry addresses.
    pub kind: ScopeKind,
    /// Nesting depth below the root composition (0 = top level).
    pub depth: usize,
    /// Display label: the first attached plot's title when it has one,
    /// the id otherwise.
    pub label: String,
    /// How many plots are attached (always 0 for compositions).
    pub plot_count: usize,
    /// Whether the patch holds a table (always false for compositions).
    /// A patch holds at most one, and its labels read as the table's.
    pub has_table: bool,
}

/// What a [`ScopeEntry`] addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ScopeKind {
    /// A named patch — an editable scope (theme override, labels).
    Patch,
    /// A nested composition — grouping only; it owns chrome but no
    /// theme of its own.
    Composition,
}

impl CompositionTemplate {
    /// Capture the shape of a `Composition` into a clone-friendly
    /// description. The walker visits every placement; nested
    /// compositions recurse.
    fn capture(c: &Composition) -> Self {
        Self {
            id: c.composition_id().map(str::to_string),
            rows: c.rows(),
            cols: c.cols(),
            widths: c.widths_slice().to_vec(),
            heights: c.heights_slice().to_vec(),
            aspect: c.aspect_ratio(),
            margin: c.margin_inset().clone(),
            padding: c.padding_inset().clone(),
            placements: c
                .placements()
                .map(|(row, col, span, element)| PlacementTemplate {
                    row,
                    col,
                    span,
                    element: ElementTemplate::capture(element),
                })
                .collect(),
        }
    }

    /// Collect the ids of every named composition in the tree, this
    /// one included. Only named compositions are addressable by
    /// composition chrome.
    pub(crate) fn collect_composition_ids(&self, out: &mut Vec<String>) {
        if let Some(id) = &self.id {
            out.push(id.clone());
        }
        for placement in &self.placements {
            if let ElementTemplate::Composition(nested) = &placement.element {
                nested.collect_composition_ids(out);
            }
        }
    }

    /// Rebuild a `Composition` from this template, wiring each known
    /// patch's chrome via the attached plots and each named
    /// composition's chrome from `ctx`. Per-patch aspect locks
    /// are propagated into the outer grid's Fr weights by
    /// `emit_patch_into` at solve time — depending on whether each
    /// patch is alone in its row or column, the aspect is encoded
    /// into either the row Fr or the column Fr so siblings on the
    /// other axis don't conflict.
    fn rebuild(&self, ctx: &RebuildCtx<'_>) -> Composition {
        let mut c = Composition::empty(self.rows, self.cols);
        if let Some(id) = &self.id {
            c = c.id(id.clone());
        }
        if !self.widths.is_empty() {
            c = c.widths(self.widths.clone());
        }
        if !self.heights.is_empty() {
            c = c.heights(self.heights.clone());
        }
        if let Some((w, h)) = self.aspect {
            c = c.aspect(w, h);
        }
        c = c.margin(self.margin.clone()).padding(self.padding.clone());
        for p in &self.placements {
            let element = p.element.rebuild(ctx);
            c = c.place(p.row, p.col, p.span, element);
        }
        // Composition-level chrome, keyed on this composition's id.
        // Wired after the placements so the chrome slots land on the
        // canonical wrapping block around the finished facet grid.
        if let Some(chrome) = self.id.as_deref().and_then(|id| ctx.chrome.get(id)) {
            let effective = chrome.effective_theme(ctx.theme);
            let theme = effective.as_ref().unwrap_or(ctx.theme);
            c = chrome.wire(c, &RebuildCtx { theme, ..*ctx });
        }
        c
    }
}

/// The per-render inputs `CompositionTemplate::rebuild` needs: the
/// attached plots, the scales they resolve through, and the
/// composition-level chrome keyed by composition id.
struct RebuildCtx<'a> {
    plots: &'a HashMap<String, Vec<Plot>>,
    tables: &'a HashMap<String, crate::plot::table::Table>,
    registry: &'a ScaleRegistry,
    dpi: f64,
    theme: &'a Theme,
    chrome: &'a HashMap<String, CompositionChrome>,
    /// Registry the composition's own legend keys size their markers
    /// against — the same one their draw step resolves shapes through.
    shapes: &'a ShapeRegistry,
    /// Register the composition's own markdown chrome resolves image
    /// names against.
    images: &'a std::sync::Arc<crate::image_registry::ImageRegistry>,
    /// Shape the composition's markdown labels for in-place editing,
    /// as [`PlotComposition::set_label_editing`] describes.
    label_editing: bool,
}

impl CompositionTemplate {
    /// Rebuild the composition's *shape* only — every patch present and
    /// empty, no chrome wired.
    ///
    /// Enough to answer `contains_patch_id`, which is what a `Plot` has
    /// to be checked against before it can be constructed. A plot can't
    /// be attached until the composition exists, and the composition
    /// isn't fully wired until the plots are attached, so the bare form
    /// breaks the cycle.
    #[cfg(feature = "document-read")]
    pub(crate) fn bare(&self) -> Composition {
        let plots = HashMap::new();
        let tables = HashMap::new();
        let chrome = HashMap::new();
        let registry = ScaleRegistry::new();
        let theme = Theme::default();
        let shapes = ShapeRegistry::new();
        let images = std::sync::Arc::new(crate::image_registry::ImageRegistry::new());
        self.rebuild(&RebuildCtx {
            plots: &plots,
            tables: &tables,
            registry: &registry,
            // The bare form is never measured, so any dpi does.
            dpi: 96.0,
            theme: &theme,
            chrome: &chrome,
            shapes: &shapes,
            images: &images,
            label_editing: false,
        })
    }
}

impl ElementTemplate {
    fn capture(e: &Element) -> Self {
        match e {
            Element::Patch(p) => match p.patch_id() {
                Some(id) => ElementTemplate::NamedPatch(id.to_string()),
                None => ElementTemplate::Spacer,
            },
            Element::Composition(c) => {
                ElementTemplate::Composition(Box::new(CompositionTemplate::capture(c)))
            }
        }
    }

    fn rebuild(&self, ctx: &RebuildCtx<'_>) -> Element {
        match self {
            ElementTemplate::NamedPatch(id) => {
                let patch = wire_into_patch(id, ctx);
                Element::Patch(patch)
            }
            ElementTemplate::Spacer => Element::Patch(spacer()),
            ElementTemplate::Composition(inner) => Element::Composition(inner.rebuild(ctx)),
        }
    }
}

/// Build a `Patch` for `id` by wiring every attached plot's chrome,
/// merging slot contributions across plots. Each plot's `wire()`
/// builds a single-plot patch independently; the orchestrator then
/// harvests their [`PatchPlacement`]s, groups by region, and
/// re-emits one cell per region — wrapping multiple contributions
/// in [`MaxMergeMeasure`](crate::layout::MaxMergeMeasure) so a
/// region's track sizes to fit *every* contributing plot's
/// requirement, not just the last one.
fn wire_into_patch(id: &str, ctx: &RebuildCtx<'_>) -> Patch {
    let comp_theme = ctx.theme;
    if let Some(list) = ctx.plots.get(id).filter(|list| !list.is_empty()) {
        return wire_merged_patch(id, list, ctx.registry, ctx.dpi, comp_theme);
    }
    if let Some(table) = ctx.tables.get(id) {
        // A table's theme override merges over the composition theme
        // the same way a plot's does, so its measured space matches
        // what the draw pass styles.
        let effective = match table.theme_override_ref() {
            Some(part) => comp_theme.merge(part),
            None => comp_theme.clone(),
        };
        let patch = apply_plot_chrome(Patch::new(id), &effective);
        return table.wire_panel(patch, &effective, ctx.registry, ctx.dpi, ctx.images);
    }
    // A patch with nothing attached still gets a Panel slot, so the
    // layout places a rect for it, and an outer margin band sized
    // from `theme.margin`, so it sits within the same chrome rhythm
    // as a populated one.
    pl_wire_panel_fallback(apply_plot_chrome(Patch::new(id), comp_theme))
}

/// Stitch the outer-chrome fields onto the patch, read from the
/// patch's merged theme (the composition theme plus any per-plot or
/// per-table override, so an override of one of these fields resizes
/// its patch's bands):
///
/// - `theme.margin` → `Patch::margin` (outermost ring tracks).
/// - `theme.padding` → `Patch::padding` (second-ring tracks).
/// - `theme.background` → if `Set`, drop an empty cell into
///   `Slot::Background` so the solver emits a rect for it (the cell
///   has no size opinion of its own; the slot's anatomical span
///   takes whatever the surrounding tracks allow). When `Blank`,
///   the slot is left out — `draw_patch_background_into` then
///   no-ops via the `as_set()` short-circuit.
fn apply_plot_chrome(patch: Patch, theme: &Theme) -> Patch {
    use crate::composition::Slot;
    use crate::layout::{Cell, Extent, Inset};
    let root_pt = crate::plot::chrome::root_text_pt(theme);
    let anchors = crate::plot::theme::LengthAnchors::from_theme(theme);
    let margin_inset = {
        let (mt, mr, mb, ml) = theme.margin.resolve(root_pt, anchors);
        (mt != 0.0 || mr != 0.0 || mb != 0.0 || ml != 0.0).then(|| {
            Inset::default()
                .top(Extent::pt(mt))
                .right(Extent::pt(mr))
                .bottom(Extent::pt(mb))
                .left(Extent::pt(ml))
        })
    };
    let padding_inset = {
        let (pt, pr, pb, pl) = theme.padding.resolve(root_pt, anchors);
        (pt != 0.0 || pr != 0.0 || pb != 0.0 || pl != 0.0).then(|| {
            Inset::default()
                .top(Extent::pt(pt))
                .right(Extent::pt(pr))
                .bottom(Extent::pt(pb))
                .left(Extent::pt(pl))
        })
    };
    let mut patch = patch;
    if let Some(inset) = margin_inset {
        patch = patch.margin(inset);
    }
    if let Some(inset) = padding_inset {
        patch = patch.padding(inset);
    }
    if theme.background.as_set().is_some() {
        patch = patch.slot(Slot::Background, Cell::empty());
    }
    patch
}

/// Per-plot harvest + max-merge. Each plot wires into its own
/// fresh patch; we then group the resulting placements by region
/// across plots, max-merging the underlying [`Measure`]s.
fn wire_merged_patch(
    id: &str,
    plots: &[Plot],
    registry: &ScaleRegistry,
    dpi: f64,
    comp_theme: &Theme,
) -> Patch {
    use crate::composition::PatchPlacement;
    use crate::layout::{Cell, MaxMergeMeasure, Placement};

    // Collect (region → Vec of (placement, measure)). Insertion order
    // captures the first plot's placement geometry, which all other
    // plots' contributions to the same region must match (they
    // resolve through the same `Slot::name()` →
    // `Slot::placement()` mapping).
    type RegionEntry = (
        String,
        Placement,
        Vec<std::rc::Rc<dyn crate::layout::Measure>>,
    );
    let mut by_region: Vec<RegionEntry> = Vec::new();
    for plot in plots {
        let effective_theme = match plot.theme_override_ref() {
            Some(part) => comp_theme.merge(part),
            None => comp_theme.clone(),
        };
        let per_plot = plot.wire(Patch::new(id), registry, dpi, &effective_theme);
        for PatchPlacement {
            placement,
            region,
            cell,
        } in per_plot.into_placements()
        {
            if let Some((_, _, measures)) = by_region.iter_mut().find(|(r, _, _)| *r == region) {
                measures.push(cell.into_measure());
            } else {
                by_region.push((region, placement, vec![cell.into_measure()]));
            }
        }
    }

    // Emit one cell per region with a max-merged measure. One patch
    // has one margin / padding / background band, taken from the
    // first plot's merged theme — the same plot whose geometry sets
    // each shared region's placement.
    let patch_theme = match plots[0].theme_override_ref() {
        Some(part) => comp_theme.merge(part),
        None => comp_theme.clone(),
    };
    let mut patch = apply_plot_chrome(Patch::new(id), &patch_theme);
    // Cross-plot aspect agreement: every plot that has an opinion
    // on the panel aspect (polar projections, today) contributes
    // its `desired_panel_aspect`. If all opinions agree on the
    // same ratio, lock the patch to that aspect. If any pair
    // disagrees, skip the lock — the user is in an advanced
    // multi-projection layout and the orchestrator can't pick a
    // winner.
    let aspects: Vec<(f64, f64)> = plots
        .iter()
        .filter_map(|p| p.desired_panel_aspect(registry))
        .collect();
    if let Some(agreed) = unify_aspect(&aspects) {
        patch = patch.aspect(agreed.0, agreed.1);
    }
    for (region, placement, mut measures) in by_region {
        let cell = if measures.len() == 1 {
            // Single contribution — no need to wrap.
            Cell::measured_shared(measures.pop().unwrap())
        } else {
            Cell::measured(MaxMergeMeasure::new(measures))
        };
        patch = patch.place_at(
            region,
            placement.row,
            placement.col,
            crate::composition::Span::rc(placement.row_span, placement.col_span),
            cell,
        );
    }
    patch
}

/// Reduce a list of `(width, height)` aspect demands to one, if
/// every demand has the same `w/h` ratio (within a small epsilon).
/// Returns the first demand if they all agree, `None` if any
/// disagrees or the list is empty.
fn unify_aspect(aspects: &[(f64, f64)]) -> Option<(f64, f64)> {
    let first = *aspects.first()?;
    let ratio0 = first.0 / first.1;
    const EPS: f64 = 1e-3;
    for &(w, h) in &aspects[1..] {
        let r = w / h;
        if (r - ratio0).abs() > EPS {
            return None;
        }
    }
    Some(first)
}

/// Same as `Plot::wire_panel` but for unattached patches (no Plot
/// instance to dispatch through).
fn pl_wire_panel_fallback(p: Patch) -> Patch {
    use crate::composition::Slot;
    use crate::layout::Cell;
    p.slot(Slot::Panel, Cell::empty())
}

// ─── Composition-level chrome ────────────────────────────────────────────────

/// The four cartesian sides, in `axis_side_index` order.
const AXIS_TITLE_SIDES: [AxisSide; 4] = [
    AxisSide::Top,
    AxisSide::Right,
    AxisSide::Bottom,
    AxisSide::Left,
];

/// Composition legends sit in the composition's anatomical legend ring;
/// there is no composition-owned panel rect to anchor against.
/// A composition's panel cell is filled by its facets, so there is no
/// panel rect for an in-panel legend to anchor to.
fn reject_in_panel_legend(
    legend: &crate::plot::chrome::legend::Legend,
) -> Result<(), crate::plot::plot::PlotError> {
    use crate::scales::chrome::LegendSide;
    if matches!(legend.side, LegendSide::InPanel { .. }) {
        return Err(crate::plot::plot::PlotError::InPanelLegendUnsupported);
    }
    Ok(())
}

/// Chrome owned by a composition rather than by one of its patches: a
/// title / subtitle / caption spanning every facet, axis titles shared
/// across a facet row or column, and legends placed in the
/// composition's own legend ring.
///
/// [`PlotComposition`] holds one of these per composition id and
/// addresses the root through [`ROOT_COMPOSITION_ID`], so the same
/// wiring path serves the root and any named nested composition.
#[derive(Default)]
pub(crate) struct CompositionChrome {
    pub(crate) title: Option<String>,
    pub(crate) subtitle: Option<String>,
    pub(crate) caption: Option<String>,
    /// Stand-in text shown (greyed, italic, underlined) while the matching
    /// label slot is unset — viewer chrome, never document state.
    pub(crate) title_placeholder: Option<String>,
    pub(crate) subtitle_placeholder: Option<String>,
    pub(crate) caption_placeholder: Option<String>,
    /// Axis titles by side, indexed as by
    /// [`axis_side_index`](crate::plot::plot::axis_side_index).
    pub(crate) axis_titles: [Option<String>; 4],
    /// Placeholder stand-ins for the axis-title slots, same indexing.
    pub(crate) axis_title_placeholders: [Option<String>; 4],
    /// Legends attached to the composition. Same opt-in model as
    /// [`Plot`]: nothing is inferred from the plots' bindings.
    pub(crate) legends: Vec<crate::plot::chrome::legend::Legend>,
    pub(crate) next_legend_id: u32,
    /// Whether to paint the composition's own [`Slot::Background`]
    /// band from the theme's `background`. Opt-in per
    /// composition: the element is `Set` in the default theme, and
    /// every nesting level painting it unprompted would stack
    /// backgrounds across the whole tree.
    pub(crate) background: bool,
    /// Theme override merged over the composition theme before this
    /// chrome's bands are measured and drawn — the composition-level
    /// counterpart to a plot's own override. Applies to this
    /// composition's chrome only; it does not cascade to nested
    /// compositions or to the plots inside the facets.
    pub(crate) theme_override: Option<super::theme::ThemePart>,
}

impl CompositionChrome {
    /// Merge this chrome's theme override over `base`, if any. Wire
    /// and draw must agree on the result — a band measured against the
    /// base theme but drawn with a larger override font would overflow.
    fn effective_theme(&self, base: &Theme) -> Option<Theme> {
        self.theme_override.as_ref().map(|part| base.merge(part))
    }
}

impl CompositionChrome {
    /// Drop this chrome's cells into `c`'s composition-level slots.
    /// Populating any slot wraps the facets in a canonical 13×16 block,
    /// so the chrome spans the whole facet grid.
    fn wire(&self, mut c: Composition, ctx: &RebuildCtx<'_>) -> Composition {
        use super::plot::{
            cartesian_axis_title_slot, legends_grouped_by_side, title_band_placement,
        };
        use crate::composition::Slot;
        use crate::layout::Cell;
        use crate::plot::chrome::text::{axis_title_cell, effective_text, text_cell_for_element};

        let theme = ctx.theme;
        let root_pt = crate::plot::chrome::root_text_pt(theme);

        // Background — opt-in via `background_at`. An empty cell so
        // the solver emits a rect for the band, painted in the draw
        // phase from the effective theme. Mirrors the per-patch path
        // in `wire_into_patch`, including the theme's `Blank` veto.
        if self.background && theme.background.as_set().is_some() {
            c = c.slot(Slot::Background, Cell::empty());
        }

        // Title / subtitle / caption — `theme.text_align_to`
        // chooses between spanning the whole composition interior and
        // spanning just the facet band, exactly as it does per plot.
        for (slot, text_opt, theme_slot) in [
            (
                Slot::Title,
                Plot::slot_text(&self.title, &self.title_placeholder),
                &theme.title,
            ),
            (
                Slot::Subtitle,
                Plot::slot_text(&self.subtitle, &self.subtitle_placeholder),
                &theme.subtitle,
            ),
            (
                Slot::Caption,
                Plot::slot_text(&self.caption, &self.caption_placeholder),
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
                let (r, col, rs, cs) = title_band_placement(slot, theme.text_align_to);
                c = c.place_at(
                    slot.name(),
                    r,
                    col,
                    Span::rc(rs, cs),
                    text_cell_for_element(
                        t,
                        &el,
                        root_pt,
                        ctx.dpi,
                        theme,
                        ctx.images,
                        ctx.label_editing,
                    ),
                );
            }
        }

        // Axis titles. A composition has no panel of its own, so
        // `TitleLocation::Inside` has nothing to sit against — the
        // title always takes the outer slot.
        for side in AXIS_TITLE_SIDES {
            if let Some((title, is_placeholder)) = self.axis_title_or_placeholder(side) {
                c = c.slot(
                    cartesian_axis_title_slot(side),
                    axis_title_cell(
                        title,
                        side,
                        theme,
                        ctx.dpi,
                        ctx.images,
                        is_placeholder,
                        ctx.label_editing,
                    ),
                );
            }
        }

        // Legends — one stack per populated side, sized through the
        // same measure the per-plot ring uses.
        let collapsed = crate::plot::chrome::legend::collapse_legends(&self.legends, ctx.registry);
        for (side, slot, group) in legends_grouped_by_side(&collapsed) {
            if group.is_empty() {
                continue;
            }
            c = c.slot(
                slot,
                Cell::measured_boxed(crate::plot::chrome::legend::legend_stack_measure(
                    &group,
                    side,
                    ctx.registry,
                    ctx.shapes,
                    ctx.images,
                    ctx.dpi,
                    theme,
                )),
            );
        }
        c
    }

    /// Read the axis title installed for `side`, if any.
    fn axis_title_at(&self, side: AxisSide) -> Option<&str> {
        self.axis_titles[super::plot::axis_side_index(side)].as_deref()
    }

    /// The axis-title text to render for `side`, and whether it is the
    /// placeholder stand-in rather than a real title.
    fn axis_title_or_placeholder(&self, side: AxisSide) -> Option<(&str, bool)> {
        Plot::slot_text(
            &self.axis_titles[super::plot::axis_side_index(side)],
            &self.axis_title_placeholders[super::plot::axis_side_index(side)],
        )
    }

    /// Paint the composition's own background band from the theme's
    /// `background`, behind the facets — the same painter a patch
    /// background uses. The caller has already pushed the
    /// composition's pick scope.
    fn draw_background_into(
        &self,
        comp_id: &str,
        scene: &mut dyn SceneBuilder,
        layout: &CompositionLayout,
        theme: &Theme,
        dpi: f64,
    ) {
        super::plot::paint_background_slot(comp_id, scene, layout, theme, dpi);
    }

    /// Render this chrome into the rects solved for `comp_id`.
    #[allow(clippy::too_many_arguments)]
    fn draw_into(
        &self,
        comp_id: &str,
        scene: &mut dyn SceneBuilder,
        layout: &CompositionLayout,
        registry: &ScaleRegistry,
        shapes: &ShapeRegistry,
        images: &std::sync::Arc<crate::image_registry::ImageRegistry>,
        dpi: f64,
        theme: &Theme,
        label_editing: bool,
    ) {
        use super::plot::{cartesian_axis_title_slot, legends_grouped_by_side};
        use crate::brush::Brush;
        use crate::composition::Slot;
        use crate::plot::chrome::text::{
            draw_axis_title, draw_label_element_in_rect, effective_text,
        };
        use crate::plot::theme::text_concrete_defaults;
        use crate::text::TextRun;

        let root_pt = crate::plot::chrome::root_text_pt(theme);

        for (slot, text_opt, theme_slot) in [
            (
                Slot::Title,
                Plot::slot_text(&self.title, &self.title_placeholder),
                &theme.title,
            ),
            (
                Slot::Subtitle,
                Plot::slot_text(&self.subtitle, &self.subtitle_placeholder),
                &theme.subtitle,
            ),
            (
                Slot::Caption,
                Plot::slot_text(&self.caption, &self.caption_placeholder),
                &theme.caption,
            ),
        ] {
            let (Some((text, is_placeholder)), Some(rect), Some(el)) = (
                text_opt,
                layout.get(comp_id, slot),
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
                images,
                label_editing,
            );
            scene.pop_pick_scope();
            scene.pop_pick_scope();
        }

        let text_defaults = text_concrete_defaults();
        for side in AXIS_TITLE_SIDES {
            let Some((title, is_placeholder)) = self.axis_title_or_placeholder(side) else {
                continue;
            };
            let (ch, side_idx) = crate::plot::chrome::axis::axis_side_to_channel_side(side);
            let resolved_axis = theme.resolved_axis(ch, side_idx);
            let Some(el) = resolved_axis.title else {
                continue;
            };
            let el = if is_placeholder {
                crate::plot::chrome::text::placeholder_text_el(&el)
            } else {
                el
            };
            let Some(rect) = layout.get(comp_id, cartesian_axis_title_slot(side)) else {
                continue;
            };
            // The same title gap the plot-level path and the slot
            // reservation apply.
            let title_gap_px = crate::plot::chrome::linear_axis::pt_to_px(
                resolved_axis.title_gap.resolve(
                    crate::plot::chrome::linear_axis::TITLE_GAP_PT,
                    crate::plot::theme::LengthAnchors::from_theme(theme),
                ),
                dpi,
            );
            let rect = crate::plot::chrome::text::inset_title_rect(rect, side, title_gap_px);
            // The element margin insets the drawn block the same
            // amount `axis_title_cell` reserves.
            let (mt, mr, mb, ml) = el
                .margin
                .or(text_defaults.margin)
                .expect("text_concrete_defaults sets margin")
                .resolve(
                    root_pt,
                    crate::plot::theme::LengthAnchors::from_theme(theme),
                );
            let px = dpi / 72.0;
            let rect = crate::geometry::Rect::new(
                rect.x0 + ml * px,
                rect.y0 + mt * px,
                (rect.x1 - mr * px).max(rect.x0 + ml * px),
                (rect.y1 - mb * px).max(rect.y0 + mt * px),
            );
            let color = el
                .color
                .clone()
                .or_else(|| text_defaults.color.clone())
                .expect("text_concrete_defaults sets color");
            let angle = el
                .angle
                .or(text_defaults.angle)
                .expect("text_concrete_defaults sets angle");
            let style = crate::plot::chrome::text::text_style_from(
                &el,
                root_pt,
                crate::plot::theme::LengthAnchors::from_theme(theme),
            );
            scene.push_pick_scope(&crate::plot::pick::region_scope(cartesian_axis_title_slot(
                side,
            )));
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
                    if matches!(el.markdown, Some(true)) {
                        crate::plot::chrome::text::draw_axis_title_markdown(
                            scene,
                            title,
                            &style,
                            color.resolve(&theme.palette),
                            &theme.palette,
                            &theme.rich_text,
                            images,
                            dpi,
                            rect,
                            side,
                            angle,
                            label_editing,
                        );
                    } else {
                        let run = TextRun::new(title, &style, dpi);
                        let outline = crate::plot::chrome::text::text_outline_from(
                            &el,
                            &theme.palette,
                            dpi,
                            crate::plot::theme::LengthAnchors::from_theme(theme),
                        );
                        draw_axis_title(
                            scene,
                            &run,
                            rect,
                            side,
                            &Brush::Solid(color.resolve(&theme.palette)),
                            outline.as_ref(),
                            angle,
                        );
                    }
                },
            );
            scene.pop_pick_scope();
            scene.pop_pick_scope();
        }

        // Must collapse identically to `wire` for the measured space
        // to match what gets drawn.
        let collapsed = crate::plot::chrome::legend::collapse_legends(&self.legends, registry);
        for (side, slot, group) in legends_grouped_by_side(&collapsed) {
            if group.is_empty() {
                continue;
            }
            if let Some(rect) = layout.get(comp_id, slot) {
                scene.push_pick_scope(&crate::plot::pick::region_scope(slot));
                crate::plot::chrome::legend::render_legend_stack(
                    &group, side, rect, registry, shapes, images, scene, dpi, theme,
                );
                scene.pop_pick_scope();
            }
        }
    }
}

// ─── ValidationIssue ─────────────────────────────────────────────────────────

/// A configuration problem in one plot, table, patch or composition,
/// surfaced by [`PlotComposition::validate`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ValidationIssue {
    /// A plot binds a channel to a scale name that isn't in the registry.
    MissingScale {
        plot_id: String,
        channel: String,
        scale_name: String,
    },
    /// A plot binds a channel whose geom expects one output type, but
    /// the bound scale produces a different one (e.g. a `"fill"` channel
    /// expecting `Colors` routed to a scale with `Numbers` output).
    OutputTypeMismatch {
        plot_id: String,
        channel: String,
        scale_name: String,
        expected: super::geom::ExpectedOutput,
        found: &'static str,
    },
    /// A table cell's scaled aesthetic names a scale that isn't in the
    /// registry.
    TableMissingScale {
        patch_id: String,
        scale_name: String,
    },
    /// A patch holds both plots and a table. Wiring keeps the plots
    /// and the table still draws into the panel they sized, so the
    /// two overpaint — one or the other has to move.
    TableOverPlot { patch_id: String },
    /// Chrome was attached to a composition id that no named
    /// composition in the tree carries, so it can never resolve a rect
    /// — an id-targeted chrome call naming a mistyped or detached
    /// composition.
    UnknownChromeComposition { composition_id: String },
    /// A plot binds a visual channel to a scale with no output range
    /// that the composition theme's scale defaults cannot serve — the
    /// next render would panic with the carried
    /// [`ScaleDefaultsError`](crate::plot::scale::ScaleDefaultsError).
    ScaleDefaults {
        plot_id: String,
        channel: String,
        scale_name: String,
        /// Why the theme default cannot serve the scale.
        error: super::scale::ScaleDefaultsError,
    },
}

// ─── PlotComposition ─────────────────────────────────────────────────────────

/// Long-lived stateful container that owns the layout composition,
/// scale registry, and attached plots. See module docs for the
/// lifecycle.
pub struct PlotComposition {
    pub(crate) template: CompositionTemplate,
    pub(crate) scales: ScaleRegistry,
    /// Shared theme applied to every attached plot at render time.
    /// Each plot can override with its own [`ThemePart`]; the
    /// orchestrator merges per plot before drawing.
    pub(crate) theme: Arc<Theme>,
    /// Plots attached to each patch id, in attach order. Multiple
    /// plots per patch are supported — each draws its own chrome
    /// into the same patch slots, with later plots overlaying
    /// earlier ones (the user controls draw order via attach
    /// order).
    pub(crate) plots: HashMap<String, Vec<Plot>>,
    /// Patch ids in first-attach order. Every render phase walks this
    /// rather than `plots`, so draw order — and therefore z-order where
    /// patches overlap or an unclipped plot spills — is what the caller
    /// set up rather than whatever the hash seed produced this run.
    pub(crate) plot_order: Vec<String>,
    /// Tables attached to each patch id. A patch holds at most one
    /// table — a table fills its panel, so two would overpaint.
    pub(crate) tables: HashMap<String, crate::plot::table::Table>,
    /// Patch ids of attached tables in first-attach order, for the
    /// same reason as [`Self::plot_order`].
    pub(crate) table_order: Vec<String>,
    /// Composition-level chrome by composition id. The unprefixed
    /// builder / mutator methods target the root's entry, keyed on
    /// `root_id`; the `_at` / `_for` variants address any named
    /// composition in the tree.
    pub(crate) chrome: HashMap<String, CompositionChrome>,
    /// Composition ids in first-use order, for the same reason as
    /// [`Self::plot_order`].
    pub(crate) chrome_order: Vec<String>,
    /// Id of the root composition — the caller's [`Composition::id`] if
    /// they set one, otherwise [`ROOT_COMPOSITION_ID`].
    pub(crate) root_id: String,
    /// Registry backing the glyphs drawn in composition-level legend
    /// keys. Per-plot legends use their own plot's registry.
    pub(crate) shapes: ShapeRegistry,
    /// Register the composition's own chrome resolves image names
    /// against — a title or caption that names one in markdown. Each
    /// plot's chrome reads its own plot's register.
    pub(crate) images: std::sync::Arc<crate::image_registry::ImageRegistry>,
    /// Per-plot dirty stamps: the `dirty_generation` at which each plot
    /// last changed. An entry newer than `rendered_generation` marks a
    /// plot that changed since the last completed render — plumbed for
    /// partial-repaint heuristics, not yet consumed beyond that.
    plot_dirty: HashMap<String, u64>,
    /// Per-scale dirty stamps (same role as `plot_dirty`).
    scale_dirty: HashMap<String, u64>,
    /// Monotonic counter stamping dirty entries, so a cache can tell
    /// "changed since I was built" rather than "changed at some point".
    dirty_generation: u64,
    /// The `dirty_generation` the last completed render observed.
    rendered_generation: u64,
    /// The `wire_generation` the last completed render observed.
    rendered_wire_generation: u64,
    /// `true` if the next render must re-solve the composition.
    layout_dirty: bool,
    /// Generation bumped by every mutation that can change what
    /// `template.rebuild` produces — chrome, scales, theme, registries,
    /// plot wiring. Paint-only plot mutations and size changes leave it
    /// alone, which is what lets the wire cache below hit.
    wire_generation: u64,
    /// The last rebuilt (wired, unsolved) composition, keyed on
    /// `wire_generation` and dpi. Reused across renders whose changes
    /// don't reach wiring — a resize re-solves from the clone.
    wire_cache: Option<(u64, f64, Composition)>,
    /// Materialized effective registry plus the `dirty_generation` it
    /// was built at; rebuilt when a scale, binding or theme change has
    /// landed since. Always owned — a cache that borrows `scales`
    /// could not live next to it.
    registry_cache: Option<(u64, ScaleRegistry)>,
    /// Cached solved layout — reused when nothing layout-affecting has
    /// changed AND size/dpi match.
    last_layout: Option<CompositionLayout>,
    last_size: Option<Size>,
    last_dpi: Option<f64>,
    /// Filter effect over the whole figure, applied as one layer around
    /// the entire draw. Set with [`Self::filter`].
    filter: Option<agalma::filter::Filter>,
    /// Scene mutator wrapping the whole figure's draw — every phase of
    /// every plot, table and piece of composition chrome. Set with
    /// [`Self::mutator`].
    mutator: Option<super::plot::SharedMutator>,
    /// Whether every label is shaped for in-place editing. Set with
    /// [`Self::set_label_editing`]; the composition's own chrome reads
    /// it at every rebuild, and plots and tables attached while it is
    /// on inherit it.
    label_editing: bool,
}

impl PlotComposition {
    /// Construct from a layout-level [`Composition`]. Captures the
    /// shape (placements / ids / tracks) plus the composition's own
    /// aspect / margin / padding for the per-render rebuild walk. The
    /// root is given an id when it doesn't have one, so its
    /// composition-level chrome is addressable in the solved layout.
    pub fn new(composition: &Composition) -> Self {
        let mut template = CompositionTemplate::capture(composition);
        let root_id = template
            .id
            .get_or_insert_with(|| ROOT_COMPOSITION_ID.to_string())
            .clone();
        Self {
            template,
            scales: ScaleRegistry::new(),
            theme: Arc::new(Theme::default()),
            plots: HashMap::new(),
            plot_order: Vec::new(),
            tables: HashMap::new(),
            table_order: Vec::new(),
            chrome: HashMap::new(),
            chrome_order: Vec::new(),
            root_id,
            shapes: ShapeRegistry::with_builtins(),
            images: std::sync::Arc::new(crate::image_registry::ImageRegistry::new()),
            plot_dirty: HashMap::new(),
            scale_dirty: HashMap::new(),
            dirty_generation: 0,
            rendered_generation: 0,
            rendered_wire_generation: 0,
            layout_dirty: true,
            wire_generation: 0,
            wire_cache: None,
            registry_cache: None,
            last_layout: None,
            last_size: None,
            last_dpi: None,
            filter: None,
            mutator: None,
            label_editing: false,
        }
    }

    /// Assemble a composition from parts that have already been
    /// validated — plots checked against the template's patch ids,
    /// scales and theme fully built.
    ///
    /// Every derived field starts empty and `layout_dirty` starts set,
    /// so the first render solves from scratch rather than trusting a
    /// cached layout that was never computed here.
    #[cfg(feature = "document-read")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_document(
        template: CompositionTemplate,
        root_id: String,
        scales: ScaleRegistry,
        theme: Arc<Theme>,
        plots: HashMap<String, Vec<Plot>>,
        plot_order: Vec<String>,
        tables: HashMap<String, crate::plot::table::Table>,
        table_order: Vec<String>,
        chrome: HashMap<String, CompositionChrome>,
        chrome_order: Vec<String>,
    ) -> Self {
        // Seeded to match what `attach_plot` / `insert_scale` would
        // have left behind, so a rebuilt composition is in the same
        // state as one assembled call by call. Generation 1 predates
        // any mutation the caller makes from here.
        let plot_dirty = plot_order.iter().map(|id| (id.clone(), 1)).collect();
        let scale_dirty = scales.names().map(|n| (n.to_string(), 1)).collect();
        Self {
            template,
            scales,
            theme,
            plots,
            plot_order,
            tables,
            table_order,
            chrome,
            chrome_order,
            root_id,
            shapes: ShapeRegistry::with_builtins(),
            images: std::sync::Arc::new(crate::image_registry::ImageRegistry::new()),
            plot_dirty,
            scale_dirty,
            dirty_generation: 1,
            rendered_generation: 0,
            rendered_wire_generation: 0,
            layout_dirty: true,
            wire_generation: 0,
            wire_cache: None,
            registry_cache: None,
            last_layout: None,
            last_size: None,
            last_dpi: None,
            filter: None,
            mutator: None,
            label_editing: false,
        }
    }

    // ── Theme ─────────────────────────────────────────────────────────

    /// Install a [`Theme`] on this composition. Chainable builder form
    /// of [`Self::set_theme`]. Replaces any installed
    /// theme; flags the layout dirty.
    pub fn theme(mut self, theme: Theme) -> Self {
        self.set_theme(theme);
        self
    }

    /// Install a [`Theme`] on this composition. Flags the layout
    /// dirty so the next render re-solves with the new chrome
    /// styling.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = Arc::new(theme);
        self.bump_dirty();
        self.mark_layout_dirty();
    }

    /// Mutate the active theme through a closure. Flags the layout
    /// dirty. Clones the theme if it's currently shared elsewhere
    /// (Arc-on-write).
    pub fn update_theme(&mut self, f: impl FnOnce(&mut Theme)) {
        let theme = Arc::make_mut(&mut self.theme);
        f(theme);
        self.bump_dirty();
        self.mark_layout_dirty();
    }

    /// Borrow the active theme. Cheap — `Arc` deref.
    pub fn theme_ref(&self) -> &Theme {
        &self.theme
    }

    /// Compute the effective theme for a specific plot — the
    /// composition's theme with the plot's `ThemePart` override
    /// (if any) applied on top. A plot without an override shares the
    /// composition's `Arc` rather than deep-copying it.
    fn effective_theme_for(&self, plot: &Plot) -> Arc<Theme> {
        match plot.theme_override_ref() {
            Some(part) => Arc::new(self.theme.merge(part)),
            None => Arc::clone(&self.theme),
        }
    }

    /// Every attached plot, in patch attach order and then per-patch
    /// attach order. Every render phase walks this, so the phases agree
    /// on order and the caller's attach order decides z-order.
    fn plots_in_order(&self) -> impl Iterator<Item = &Plot> {
        self.plot_order
            .iter()
            .filter_map(|id| self.plots.get(id))
            .flat_map(|list| list.iter())
    }

    // ── Composition-level chrome ──────────────────────────────────────

    /// Borrow the root composition's chrome, creating it on first use.
    fn root_chrome_mut(&mut self) -> &mut CompositionChrome {
        let id = self.root_id.clone();
        self.chrome_mut(&id)
    }

    /// Borrow the chrome of the composition named `id`, creating the
    /// entry on first use. Flags the layout dirty.
    fn chrome_mut(&mut self, id: &str) -> &mut CompositionChrome {
        self.mark_layout_dirty();
        if !self.chrome.contains_key(id) {
            self.chrome_order.push(id.to_string());
        }
        self.chrome.entry(id.to_string()).or_default()
    }

    /// Shape every markdown label in the figure — plot and composition
    /// titles, subtitles, captions, axis titles, and markdown table
    /// cells — for in-place editing while `on`: a trailing blank line
    /// keeps the empty paragraph a caret lands on, so a slot reserves
    /// the line the typist just opened. A host editing labels turns it
    /// on for the length of the session and off when it ends; every
    /// other consumer leaves it off and measures exactly as before.
    /// A mode for the whole figure rather than a per-label flag, and
    /// never written to a document. Flags the layout dirty.
    pub fn set_label_editing(&mut self, on: bool) {
        if self.label_editing == on {
            return;
        }
        self.label_editing = on;
        for plot in self.plots.values_mut().flatten() {
            plot.set_label_editing(on);
        }
        for table in self.tables.values_mut() {
            table.set_label_editing(on);
        }
        self.mark_layout_dirty();
    }

    /// True while the figure's labels are shaped for in-place editing.
    pub fn label_editing(&self) -> bool {
        self.label_editing
    }

    /// Set the composition's title, rendered in the [`Slot::Title`]
    /// slot of the canonical block that wraps every facet. Chainable
    /// builder form of [`Self::set_title`].
    ///
    /// [`Slot::Title`]: crate::composition::Slot::Title
    pub fn title(mut self, s: impl Into<String>) -> Self {
        self.set_title(s);
        self
    }

    /// Set the composition's subtitle, rendered in the
    /// [`Slot::Subtitle`] slot spanning every facet.
    ///
    /// [`Slot::Subtitle`]: crate::composition::Slot::Subtitle
    pub fn subtitle(mut self, s: impl Into<String>) -> Self {
        self.root_chrome_mut().subtitle = Some(s.into());
        self
    }

    /// Set the composition's caption, rendered in the [`Slot::Caption`]
    /// slot spanning every facet.
    ///
    /// [`Slot::Caption`]: crate::composition::Slot::Caption
    pub fn caption(mut self, s: impl Into<String>) -> Self {
        self.root_chrome_mut().caption = Some(s.into());
        self
    }

    /// Replace the composition's title. Flags the layout dirty.
    pub fn set_title(&mut self, s: impl Into<String>) {
        self.root_chrome_mut().title = Some(s.into());
    }

    /// Clear the composition's title, releasing its chrome row. Flags
    /// the layout dirty.
    pub fn clear_title(&mut self) {
        self.root_chrome_mut().title = None;
    }

    /// The composition's title, if any.
    pub fn title_ref(&self) -> Option<&str> {
        self.title_for(self.root_id.as_str())
    }

    /// The composition's subtitle, if any.
    pub fn subtitle_ref(&self) -> Option<&str> {
        self.subtitle_for(self.root_id.as_str())
    }

    /// The composition's caption, if any.
    pub fn caption_ref(&self) -> Option<&str> {
        self.caption_for(self.root_id.as_str())
    }

    /// Read the title of the composition named `id`, if any.
    pub fn title_for(&self, id: &str) -> Option<&str> {
        self.chrome.get(id).and_then(|c| c.title.as_deref())
    }

    /// Read the subtitle of the composition named `id`, if any.
    pub fn subtitle_for(&self, id: &str) -> Option<&str> {
        self.chrome.get(id).and_then(|c| c.subtitle.as_deref())
    }

    /// Read the caption of the composition named `id`, if any.
    pub fn caption_for(&self, id: &str) -> Option<&str> {
        self.chrome.get(id).and_then(|c| c.caption.as_deref())
    }

    /// Replace the composition's subtitle. Flags the layout dirty.
    pub fn set_subtitle(&mut self, s: impl Into<String>) {
        self.root_chrome_mut().subtitle = Some(s.into());
    }

    /// Clear the composition's subtitle, releasing its chrome row.
    /// Flags the layout dirty.
    pub fn clear_subtitle(&mut self) {
        self.root_chrome_mut().subtitle = None;
    }

    /// Replace the composition's caption. Flags the layout dirty.
    pub fn set_caption(&mut self, s: impl Into<String>) {
        self.root_chrome_mut().caption = Some(s.into());
    }

    /// Clear the composition's caption, releasing its chrome row. Flags
    /// the layout dirty.
    pub fn clear_caption(&mut self) {
        self.root_chrome_mut().caption = None;
    }

    /// Borrow the composition's only plot, when there is exactly one
    /// across every patch. `None` for an empty or multi-plot
    /// composition — callers routing an edit to "the plot" have no
    /// single target then.
    pub fn single_plot(&self) -> Option<&Plot> {
        let mut plots = self.plots_in_order();
        match (plots.next(), plots.next()) {
            (Some(plot), None) => Some(plot),
            _ => None,
        }
    }

    /// Borrow the composition's only plot mutably, flagging the layout
    /// and the plot dirty. `None` exactly when [`Self::single_plot`] is.
    ///
    /// The borrow outlives the call, so the mutation can't be
    /// classified the way an [`Self::update_plot`] closure can — this
    /// always flags the layout dirty, the conservative choice.
    pub fn single_plot_mut(&mut self) -> Option<&mut Plot> {
        let mut target: Option<(String, usize)> = None;
        for id in &self.plot_order {
            let Some(list) = self.plots.get(id) else {
                continue;
            };
            for (index, _) in list.iter().enumerate() {
                if target.is_some() {
                    return None;
                }
                target = Some((id.clone(), index));
            }
        }
        let (id, index) = target?;
        let generation = self.bump_dirty();
        self.mark_layout_dirty();
        self.plot_dirty.insert(id.clone(), generation);
        self.plots.get_mut(&id)?.get_mut(index)
    }

    /// Set the title of the composition named `id`, rendered in the
    /// [`Slot::Title`] slot of the canonical block wrapping that
    /// composition's facets. Chainable builder form of
    /// [`Self::set_title_at`].
    ///
    /// [`Slot::Title`]: crate::composition::Slot::Title
    pub fn title_at(mut self, id: &str, s: impl Into<String>) -> Self {
        self.set_title_at(id, s);
        self
    }

    /// Set the subtitle of the composition named `id`, rendered in the
    /// [`Slot::Subtitle`] slot spanning that composition's facets.
    ///
    /// [`Slot::Subtitle`]: crate::composition::Slot::Subtitle
    pub fn subtitle_at(mut self, id: &str, s: impl Into<String>) -> Self {
        self.chrome_mut(id).subtitle = Some(s.into());
        self
    }

    /// Set the caption of the composition named `id`, rendered in the
    /// [`Slot::Caption`] slot spanning that composition's facets.
    ///
    /// [`Slot::Caption`]: crate::composition::Slot::Caption
    pub fn caption_at(mut self, id: &str, s: impl Into<String>) -> Self {
        self.chrome_mut(id).caption = Some(s.into());
        self
    }

    /// Replace the title of the composition named `id`. Flags the
    /// layout dirty.
    pub fn set_title_at(&mut self, id: &str, s: impl Into<String>) {
        self.chrome_mut(id).title = Some(s.into());
    }

    /// Clear the title of the composition named `id`, releasing its
    /// chrome row. Flags the layout dirty.
    pub fn clear_title_at(&mut self, id: &str) {
        self.chrome_mut(id).title = None;
    }

    /// Replace the subtitle of the composition named `id`. Flags the
    /// layout dirty.
    pub fn set_subtitle_at(&mut self, id: &str, s: impl Into<String>) {
        self.chrome_mut(id).subtitle = Some(s.into());
    }

    /// Clear the subtitle of the composition named `id`, releasing its
    /// chrome row. Flags the layout dirty.
    pub fn clear_subtitle_at(&mut self, id: &str) {
        self.chrome_mut(id).subtitle = None;
    }

    /// Replace the caption of the composition named `id`. Flags the
    /// layout dirty.
    pub fn set_caption_at(&mut self, id: &str, s: impl Into<String>) {
        self.chrome_mut(id).caption = Some(s.into());
    }

    /// Clear the caption of the composition named `id`, releasing its
    /// chrome row. Flags the layout dirty.
    pub fn clear_caption_at(&mut self, id: &str) {
        self.chrome_mut(id).caption = None;
    }

    /// Set a shared axis title on `side` — one label for the whole
    /// facet grid rather than one per plot. Each side holds at most one
    /// title; calling again with the same side replaces it.
    ///
    /// The title always takes the outer chrome slot: a composition has
    /// no panel of its own, so `TitleLocation::Inside` has nothing to
    /// sit against.
    pub fn axis_title(mut self, side: AxisSide, text: impl Into<String>) -> Self {
        self.set_axis_title(side, Some(text.into()));
        self
    }

    /// Install or clear the shared axis title for `side`. `None`
    /// removes it, releasing the slot. Flags the layout dirty.
    pub fn set_axis_title(&mut self, side: AxisSide, text: Option<String>) {
        let idx = super::plot::axis_side_index(side);
        self.root_chrome_mut().axis_titles[idx] = text;
    }

    /// Read the root composition's shared axis title for `side`, if
    /// any.
    pub fn axis_title_of(&self, side: AxisSide) -> Option<&str> {
        self.axis_title_for(&self.root_id, side)
    }

    /// Give the composition named `id` a shared axis title on `side` —
    /// one label for that composition's whole facet grid rather than
    /// one per plot. Chainable builder form of
    /// [`Self::set_axis_title_at`].
    pub fn axis_title_at(mut self, id: &str, side: AxisSide, text: impl Into<String>) -> Self {
        self.set_axis_title_at(id, side, Some(text.into()));
        self
    }

    /// Install or clear the shared axis title for `side` on the
    /// composition named `id`. `None` removes it, releasing the slot.
    /// Flags the layout dirty.
    pub fn set_axis_title_at(&mut self, id: &str, side: AxisSide, text: Option<String>) {
        let idx = super::plot::axis_side_index(side);
        self.chrome_mut(id).axis_titles[idx] = text;
    }

    /// Read the shared axis title for `side` on the composition named
    /// `id`, if any.
    pub fn axis_title_for(&self, id: &str, side: AxisSide) -> Option<&str> {
        self.chrome.get(id).and_then(|c| c.axis_title_at(side))
    }

    /// Read the root composition's shared axis title for `side`, if any.
    pub fn axis_title_ref(&self, side: AxisSide) -> Option<&str> {
        self.chrome
            .get(&self.root_id)
            .and_then(|c| c.axis_title_at(side))
    }

    /// Attach a legend to the composition, placed in the composition's
    /// own legend ring so one legend serves every facet, and return its
    /// id.
    ///
    /// The legend is stored as given. Merging with a compatible sibling
    /// happens at render time, once the scales it names can be resolved
    /// — see
    /// [`collapse_legends`](crate::plot::chrome::legend::collapse_legends).
    ///
    /// Panics on [`LegendSide::InPanel`] — an in-panel legend anchors
    /// to a panel rect, and the composition's panel cell is filled by
    /// its facets.
    ///
    /// [`LegendSide::InPanel`]: crate::scales::chrome::LegendSide::InPanel
    pub fn add_legend(
        &mut self,
        legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        let id = self.root_id.clone();
        self.add_legend_at(&id, legend)
    }

    /// Attach a legend to the composition named `id`, placed in that
    /// composition's own legend ring so one legend serves every facet
    /// of it, and return its id.
    ///
    /// Panics on [`LegendSide::InPanel`], as [`Self::add_legend`] does.
    ///
    /// [`LegendSide::InPanel`]: crate::scales::chrome::LegendSide::InPanel
    pub fn add_legend_at(
        &mut self,
        id: &str,
        legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        match self.try_add_legend_at(id, legend) {
            Ok(legend_id) => legend_id,
            Err(e) => panic!("{e}"),
        }
    }

    /// Attach a composition legend that renders as its own block even
    /// when a compatible legend precedes it. Use when two legends over
    /// the same domain should sit side-by-side instead of sharing rows.
    ///
    /// Panics on [`LegendSide::InPanel`], as [`Self::add_legend`] does.
    ///
    /// [`LegendSide::InPanel`]: crate::scales::chrome::LegendSide::InPanel
    pub fn add_legend_separate(
        &mut self,
        mut legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        legend.merge = false;
        let id = self.root_id.clone();
        self.add_legend_at(&id, legend)
    }

    /// Attach a legend to the composition named `id` that renders as
    /// its own block even when a compatible legend precedes it, as
    /// [`Self::add_legend_separate`] does for the root. Panics on
    /// [`LegendSide::InPanel`].
    ///
    /// [`LegendSide::InPanel`]: crate::scales::chrome::LegendSide::InPanel
    pub fn add_legend_separate_at(
        &mut self,
        id: &str,
        mut legend: crate::plot::chrome::legend::Legend,
    ) -> crate::plot::chrome::legend::LegendId {
        legend.merge = false;
        self.add_legend_at(id, legend)
    }

    /// [`Self::add_legend`] / [`Self::add_legend_separate`] without the
    /// panic: reports [`PlotError::InPanelLegendUnsupported`] rather
    /// than aborting when a legend asks for an in-panel anchor.
    ///
    /// [`PlotError::InPanelLegendUnsupported`]: crate::plot::plot::PlotError::InPanelLegendUnsupported
    pub fn try_add_legend(
        &mut self,
        legend: crate::plot::chrome::legend::Legend,
    ) -> Result<crate::plot::chrome::legend::LegendId, crate::plot::plot::PlotError> {
        let id = self.root_id.clone();
        self.try_add_legend_at(&id, legend)
    }

    /// [`Self::add_legend_at`] / [`Self::add_legend_separate_at`]
    /// without the panic: reports
    /// [`PlotError::InPanelLegendUnsupported`] rather than aborting
    /// when a legend asks for an in-panel anchor.
    ///
    /// [`PlotError::InPanelLegendUnsupported`]: crate::plot::plot::PlotError::InPanelLegendUnsupported
    pub fn try_add_legend_at(
        &mut self,
        id: &str,
        legend: crate::plot::chrome::legend::Legend,
    ) -> Result<crate::plot::chrome::legend::LegendId, crate::plot::plot::PlotError> {
        reject_in_panel_legend(&legend)?;
        let chrome = self.chrome_mut(id);
        let legend_id = crate::plot::chrome::legend::LegendId::new(chrome.next_legend_id);
        chrome.next_legend_id += 1;
        chrome.legends.push(legend);
        Ok(legend_id)
    }

    /// Borrow the composition's legends in insertion order.
    pub fn legends(&self) -> &[crate::plot::chrome::legend::Legend] {
        self.legends_at(&self.root_id)
    }

    /// Borrow the legends attached to the composition named `id`, in
    /// insertion order.
    pub fn legends_at(&self, id: &str) -> &[crate::plot::chrome::legend::Legend] {
        self.chrome
            .get(id)
            .map(|c| c.legends.as_slice())
            .unwrap_or(&[])
    }

    /// Remove every legend attached to the composition. Flags the
    /// layout dirty.
    pub fn clear_legends(&mut self) {
        self.root_chrome_mut().legends.clear();
    }

    /// The composition's legends as `(index, domain scale, title)`
    /// triples in attach order — enough to name each legend and its
    /// title without reaching into the legend specs. The index addresses
    /// [`Self::set_legend_title`].
    pub fn legend_labels(&self) -> Vec<(usize, &str, Option<&str>)> {
        self.legends()
            .iter()
            .enumerate()
            .map(|(index, legend)| (index, legend.domain_scale.as_str(), legend.title.as_deref()))
            .collect()
    }

    /// Set or clear the title of the composition's `index`-th legend, in
    /// attach order as [`Self::legend_labels`] reports. Flags the layout
    /// dirty; an out-of-range index is a no-op.
    pub fn set_legend_title(&mut self, index: usize, title: Option<String>) {
        let chrome = self.root_chrome_mut();
        if let Some(legend) = chrome.legends.get_mut(index) {
            legend.title = title;
        }
    }

    /// Set or clear the stand-in text shown while the composition's title
    /// is unset. A placeholder participates in layout exactly like the
    /// real label but renders greyed, italic and underlined; it is viewer
    /// chrome, never written to a document. Flags the layout dirty.
    pub fn set_title_placeholder(&mut self, text: Option<String>) {
        let id = self.root_id.clone();
        self.set_title_placeholder_at(&id, text);
    }

    /// Set or clear the subtitle's placeholder stand-in. Flags the layout
    /// dirty.
    pub fn set_subtitle_placeholder(&mut self, text: Option<String>) {
        let id = self.root_id.clone();
        self.set_subtitle_placeholder_at(&id, text);
    }

    /// Set or clear the caption's placeholder stand-in. Flags the layout
    /// dirty.
    pub fn set_caption_placeholder(&mut self, text: Option<String>) {
        let id = self.root_id.clone();
        self.set_caption_placeholder_at(&id, text);
    }

    /// Set or clear the placeholder stand-in for the shared axis title on
    /// `side`. Flags the layout dirty.
    pub fn set_axis_title_placeholder(&mut self, side: AxisSide, text: Option<String>) {
        let id = self.root_id.clone();
        self.set_axis_title_placeholder_at(&id, side, text);
    }

    /// Set or clear the title placeholder stand-in of the composition
    /// named `id`. Flags the layout dirty.
    pub fn set_title_placeholder_at(&mut self, id: &str, text: Option<String>) {
        self.chrome_mut(id).title_placeholder = text;
    }

    /// Set or clear the subtitle placeholder stand-in of the composition
    /// named `id`. Flags the layout dirty.
    pub fn set_subtitle_placeholder_at(&mut self, id: &str, text: Option<String>) {
        self.chrome_mut(id).subtitle_placeholder = text;
    }

    /// Set or clear the caption placeholder stand-in of the composition
    /// named `id`. Flags the layout dirty.
    pub fn set_caption_placeholder_at(&mut self, id: &str, text: Option<String>) {
        self.chrome_mut(id).caption_placeholder = text;
    }

    /// Set or clear the placeholder stand-in for the shared axis title
    /// on `side` of the composition named `id`. Flags the layout dirty.
    pub fn set_axis_title_placeholder_at(
        &mut self,
        id: &str,
        side: AxisSide,
        text: Option<String>,
    ) {
        let idx = super::plot::axis_side_index(side);
        self.chrome_mut(id).axis_title_placeholders[idx] = text;
    }

    /// Set or clear the placeholder stand-in for the composition's
    /// `index`-th legend title, in attach order as [`Self::legend_labels`]
    /// reports. Flags the layout dirty; an out-of-range index is a no-op.
    pub fn set_legend_title_placeholder(&mut self, index: usize, text: Option<String>) {
        let chrome = self.root_chrome_mut();
        if let Some(legend) = chrome.legends.get_mut(index) {
            legend.title_placeholder = text;
        }
    }

    /// Remove every legend attached to the composition named `id`.
    /// Flags the layout dirty.
    pub fn clear_legends_at(&mut self, id: &str) {
        self.chrome_mut(id).legends.clear();
    }

    /// Merge `part` on top of the composition's theme before measuring
    /// and drawing the chrome of the composition named `id` — the
    /// composition-level counterpart to [`Plot::theme_override`].
    /// Applies to that composition's chrome only; it does not cascade
    /// to nested compositions or to the plots inside the facets.
    /// Chainable builder form of [`Self::set_theme_override_at`].
    pub fn theme_override_at(mut self, id: &str, part: crate::plot::theme::ThemePart) -> Self {
        self.set_theme_override_at(id, Some(part));
        self
    }

    /// Install or clear the theme override for the chrome of the
    /// composition named `id`. Flags the layout dirty, since an
    /// override can change a chrome band's measure.
    pub fn set_theme_override_at(&mut self, id: &str, part: Option<crate::plot::theme::ThemePart>) {
        self.chrome_mut(id).theme_override = part;
    }

    /// Borrow the theme override for the chrome of the composition
    /// named `id`, if any.
    pub fn theme_override_for(&self, id: &str) -> Option<&crate::plot::theme::ThemePart> {
        self.chrome.get(id).and_then(|c| c.theme_override.as_ref())
    }

    /// Paint the root composition's own background band, filled and
    /// bordered from the theme's `background` and spanning every
    /// facet. Chainable builder form of [`Self::background_at`].
    pub fn background(mut self) -> Self {
        self.root_chrome_mut().background = true;
        self
    }

    /// Paint the background band of the composition named `id`, filled
    /// and bordered from the effective theme's `background` and
    /// spanning that composition's facets. Opt-in per composition:
    /// the element is `Set` in the default theme, so every nesting
    /// level painting it unprompted would stack backgrounds across
    /// the whole tree. `Element::Blank` in the theme still suppresses
    /// the band. Flags the layout dirty.
    pub fn background_at(mut self, id: &str) -> Self {
        self.chrome_mut(id).background = true;
        self
    }

    /// Stop painting the root composition's background band, releasing
    /// it. Flags the layout dirty.
    pub fn clear_background(&mut self) {
        self.root_chrome_mut().background = false;
    }

    /// Stop painting the background band of the composition named
    /// `id`, releasing it. Flags the layout dirty.
    pub fn clear_background_at(&mut self, id: &str) {
        self.chrome_mut(id).background = false;
    }

    /// Replace the registry backing composition-level legend key
    /// glyphs. Per-plot legends resolve through their own plot's
    /// registry. Chainable builder form of
    /// [`Self::set_shape_registry`].
    pub fn shape_registry(mut self, r: ShapeRegistry) -> Self {
        self.set_shape_registry(r);
        self
    }

    /// Replace the composition-level shape registry in place. Flags the
    /// layout dirty, since a legend key's glyph can change its measure.
    pub fn set_shape_registry(&mut self, r: ShapeRegistry) {
        self.shapes = r;
        self.mark_layout_dirty();
    }

    /// Mutably borrow the composition-level shape registry, to add or
    /// replace entries without discarding the built-ins. Flags the
    /// layout dirty.
    pub fn shape_registry_mut(&mut self) -> &mut ShapeRegistry {
        self.mark_layout_dirty();
        &mut self.shapes
    }

    /// Borrow the composition-level shape registry.
    pub fn shape_registry_ref(&self) -> &ShapeRegistry {
        &self.shapes
    }

    // ── Image register ────────────────────────────────────────────────

    /// Replace the register the composition's own chrome resolves
    /// image names against. Each plot's chrome and geoms read their
    /// own plot's register instead. Chainable builder form of
    /// [`Self::set_image_registry`].
    pub fn image_registry(mut self, r: crate::image_registry::ImageRegistry) -> Self {
        self.set_image_registry(r);
        self
    }

    /// Replace the composition-level image register in place. Flags
    /// the layout dirty, since an image in a title changes its
    /// measure.
    pub fn set_image_registry(&mut self, r: crate::image_registry::ImageRegistry) {
        self.images = std::sync::Arc::new(r);
        self.mark_layout_dirty();
    }

    /// Mutably borrow the composition-level image register, to add
    /// entries without replacing the whole table. Flags the layout
    /// dirty.
    pub fn image_registry_mut(&mut self) -> &mut crate::image_registry::ImageRegistry {
        self.mark_layout_dirty();
        std::sync::Arc::make_mut(&mut self.images)
    }

    /// Borrow the composition-level image register.
    pub fn image_registry_ref(&self) -> &crate::image_registry::ImageRegistry {
        &self.images
    }

    /// Set the directory relative image locations resolve against, on
    /// this register and every plot's — the document's own directory
    /// makes a markdown `![](logo.png)` mean "next to the file" rather
    /// than "next to the process". Images already resolved, shaped text
    /// included, resolve again under the new base (see
    /// [`Plot::set_image_base_dir`](crate::plot::Plot::set_image_base_dir)).
    pub fn set_image_base_dir(&mut self, dir: Option<std::path::PathBuf>) {
        let mut images = (*self.images).clone();
        images.set_base_dir(dir.clone());
        // A fresh allocation, made while the old one is alive, gives the
        // register a new address: the identity shaped-text caches key on.
        self.images = std::sync::Arc::new(images);
        self.mark_layout_dirty();
        let targets: Vec<(String, usize)> = self
            .plots
            .iter()
            .flat_map(|(id, list)| (0..list.len()).map(move |index| (id.clone(), index)))
            .collect();
        for (id, index) in targets {
            self.update_plot_at(&id, index, |p| {
                p.set_image_base_dir(dir.clone());
            });
        }
    }

    // ── Scale registry ────────────────────────────────────────────────

    /// Insert a scale under `name`, replacing any previous entry.
    /// Chainable builder form of [`Self::insert_scale`].
    pub fn add_scale(mut self, name: impl Into<String>, scale: Scale) -> Self {
        self.insert_scale(name, scale);
        self
    }

    /// Insert a scale under `name`, replacing any previous entry. Flags
    /// the scale dirty, every plot that binds to it, and the layout.
    pub fn insert_scale(&mut self, name: impl Into<String>, scale: Scale) {
        let name = name.into();
        let generation = self.bump_dirty();
        self.scale_dirty.insert(name.clone(), generation);
        self.flag_plots_referencing(&name, generation);
        self.scales.insert(name, scale);
        self.mark_layout_dirty();
    }

    /// Remove the scale registered under `name`. Returns the removed
    /// scale. Flags dependent plots and the layout dirty.
    pub fn remove_scale(&mut self, name: &str) -> Option<Scale> {
        let removed = self.scales.remove(name);
        if removed.is_some() {
            let generation = self.bump_dirty();
            self.scale_dirty.insert(name.to_string(), generation);
            self.flag_plots_referencing(name, generation);
            self.mark_layout_dirty();
        }
        removed
    }

    /// Borrow the scale registered under `name`, if any.
    pub fn scale(&self, name: &str) -> Option<&Scale> {
        self.scales.get(name)
    }

    /// Borrow the underlying scale registry.
    pub fn scales(&self) -> &ScaleRegistry {
        &self.scales
    }

    /// The registry the render phases see: `scales` with the
    /// composition theme's default sequences materialized onto bound,
    /// range-less scales. An associated function over the fields so
    /// the returned borrow ties to `scales` alone — [`Self::render`]
    /// keeps mutating its plots while holding it. Panics on a
    /// [`ScaleDefaultsError`](crate::plot::scale::ScaleDefaultsError),
    /// which is how a bound scale the theme cannot serve fails the
    /// render.
    fn effective_registry<'a>(
        scales: &'a ScaleRegistry,
        theme: &Theme,
        bindings: Vec<(String, String)>,
    ) -> Cow<'a, ScaleRegistry> {
        super::scale::effective_scales(
            scales,
            bindings.iter().map(|(c, s)| (c.as_str(), s.as_str())),
            theme,
        )
        .unwrap_or_else(|e| panic!("PlotComposition cannot render: {e}"))
    }

    /// Owned `(channel, scale_name)` pairs across every attached plot —
    /// owned, so collecting them ends the borrow of the plots before
    /// the effective registry's borrow of the scales begins.
    fn union_bindings(&self) -> Vec<(String, String)> {
        self.plots()
            .flat_map(|(_, plot)| plot.bindings())
            .map(|(c, s)| (c.to_string(), s.to_string()))
            .collect()
    }

    /// Mutate a scale through a closure. Flags both the scale's dirty
    /// bit and every plot that binds to it, plus the global layout
    /// dirty bit.
    pub fn update_scale(&mut self, name: &str, f: impl FnOnce(&mut Scale)) {
        if let Some(s) = self.scales.get_mut(name) {
            f(s);
            let generation = self.bump_dirty();
            self.scale_dirty.insert(name.to_string(), generation);
            self.flag_plots_referencing(name, generation);
            self.mark_layout_dirty();
        }
    }

    // ── Plot management ───────────────────────────────────────────────

    /// Attach a plot. Chainable builder form of [`Self::attach_plot`].
    pub fn with_plot(mut self, plot: Plot) -> Self {
        self.attach_plot(plot);
        self
    }

    /// Attach a plot bound to its patch id. **Appends** to the patch's
    /// plot list — multiple plots per patch are supported; later
    /// plots draw on top of earlier ones. Flips the layout's dirty
    /// flag.
    pub fn attach_plot(&mut self, mut plot: Plot) {
        let id = plot.patch_id().to_string();
        let generation = self.bump_dirty();
        self.plot_dirty.insert(id.clone(), generation);
        if !self.plots.contains_key(&id) {
            self.plot_order.push(id.clone());
        }
        if self.label_editing {
            plot.set_label_editing(true);
        }
        let list = self.plots.entry(id).or_default();
        plot.set_index_in_patch(list.len() as u32);
        list.push(plot);
        self.mark_layout_dirty();
    }

    /// Detach every plot attached to `patch_id`, returning the full
    /// list in attach order. Flips the layout's dirty flag.
    pub fn detach_plot(&mut self, patch_id: &str) -> Vec<Plot> {
        let removed = self.plots.remove(patch_id).unwrap_or_default();
        self.plot_order.retain(|id| id != patch_id);
        if !removed.is_empty() {
            let generation = self.bump_dirty();
            self.plot_dirty.insert(patch_id.to_string(), generation);
            self.mark_layout_dirty();
        }
        removed
    }

    /// Borrow the **first** plot attached to `patch_id`, if any.
    /// Use [`Self::plots_in`] when the patch may hold multiple
    /// plots.
    pub fn plot(&self, patch_id: &str) -> Option<&Plot> {
        self.plots.get(patch_id).and_then(|v| v.first())
    }

    /// Borrow every plot attached to `patch_id`, in attach order.
    pub fn plots_in(&self, patch_id: &str) -> &[Plot] {
        self.plots
            .get(patch_id)
            .map(|v| v.as_slice())
            .unwrap_or(&[])
    }

    /// Iterate over `(patch_id, plot)` pairs across every plot in
    /// every patch, in attach order — the same order the render phases
    /// draw in.
    pub fn plots(&self) -> impl Iterator<Item = (&str, &Plot)> + '_ {
        self.plot_order.iter().flat_map(|id| {
            self.plots
                .get(id)
                .into_iter()
                .flat_map(move |list| list.iter().map(move |p| (id.as_str(), p)))
        })
    }

    /// Mutate the **first** plot at `patch_id` through a closure.
    /// Stamps the plot's dirty entry; whether the layout is flagged
    /// too follows the mutation's severity — a paint-only change (a
    /// geom's channels, say) leaves the solved layout valid. Use
    /// [`Self::update_plot_at`] to target a specific plot when the
    /// patch holds multiple.
    pub fn update_plot(&mut self, patch_id: &str, f: impl FnOnce(&mut Plot)) {
        let level = self
            .plots
            .get_mut(patch_id)
            .and_then(|v| v.first_mut())
            .map(|p| {
                f(p);
                p.dirty_level()
            });
        if let Some(level) = level {
            // A closure that left no mark went through an accessor
            // that doesn't classify itself (a registry's `&mut`, say)
            // — the conservative read is a layout-affecting change.
            self.flag_plot_dirty(patch_id, level.unwrap_or(PlotDirty::Layout));
        }
    }

    /// Mutate the plot at `(patch_id, index)` (zero-based, in
    /// attach order). No-op if the index is out of range. Severity is
    /// classified exactly as [`Self::update_plot`] does.
    pub fn update_plot_at(&mut self, patch_id: &str, index: usize, f: impl FnOnce(&mut Plot)) {
        let level = self
            .plots
            .get_mut(patch_id)
            .and_then(|v| v.get_mut(index))
            .map(|p| {
                f(p);
                p.dirty_level()
            });
        if let Some(level) = level {
            self.flag_plot_dirty(patch_id, level.unwrap_or(PlotDirty::Layout));
        }
    }

    /// The id the root composition's chrome is keyed under — the scope
    /// the document-level accessors (`title_ref`, `set_title`, …) read
    /// and write.
    pub fn root_id(&self) -> &str {
        &self.root_id
    }

    /// Every addressable scope — patches and nested compositions — in
    /// placement order, with nesting depth; spacers are omitted. This is
    /// the structural view the template's privacy otherwise denies
    /// outside the crate.
    pub fn scope_tree(&self) -> Vec<ScopeEntry> {
        fn walk(
            template: &CompositionTemplate,
            depth: usize,
            plots: &HashMap<String, Vec<Plot>>,
            tables: &HashMap<String, crate::plot::table::Table>,
            out: &mut Vec<ScopeEntry>,
        ) {
            for placement in &template.placements {
                match &placement.element {
                    ElementTemplate::NamedPatch(id) => {
                        let list = plots.get(id.as_str());
                        let label = list
                            .and_then(|v| v.first())
                            .and_then(|p| p.title_ref())
                            .unwrap_or(id.as_str())
                            .to_string();
                        out.push(ScopeEntry {
                            id: id.clone(),
                            kind: ScopeKind::Patch,
                            depth,
                            label,
                            plot_count: list.map_or(0, Vec::len),
                            has_table: tables.contains_key(id.as_str()),
                        });
                    }
                    ElementTemplate::Spacer => {}
                    ElementTemplate::Composition(nested) => {
                        let id = nested.id.clone().unwrap_or_default();
                        out.push(ScopeEntry {
                            label: if id.is_empty() {
                                "(composition)".into()
                            } else {
                                id.clone()
                            },
                            id,
                            kind: ScopeKind::Composition,
                            depth,
                            plot_count: 0,
                            has_table: false,
                        });
                        walk(nested, depth + 1, plots, tables, out);
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.template, 0, &self.plots, &self.tables, &mut out);
        out
    }

    /// The most recently solved layout, if a render has happened.
    /// Query it for region rects — e.g. a patch's bounds via
    /// [`CompositionLayout::bounds_of`].
    pub fn last_layout(&self) -> Option<&CompositionLayout> {
        self.last_layout.as_ref()
    }

    /// `true` when a mutation since the last completed render would
    /// change the output — any scale, plot, chrome, theme, registry or
    /// table change, or a forced invalidation. A host driving an
    /// event loop can skip `render` entirely on frames where this is
    /// `false`. Size and dpi are the host's own inputs, so a resize is
    /// not reported here: the host knows it happened.
    pub fn needs_repaint(&self) -> bool {
        self.layout_dirty
            || self.dirty_generation != self.rendered_generation
            || self.wire_generation != self.rendered_wire_generation
    }

    // ── Tables ────────────────────────────────────────────────────────

    /// Attach a table bound to its patch id. Chainable builder form of
    /// [`Self::attach_table`].
    pub fn with_table(mut self, table: crate::plot::table::Table) -> Self {
        self.attach_table(table);
        self
    }

    /// Attach a table bound to its patch id. A patch holds at most one
    /// table — a second attach replaces the first. Flips the layout's
    /// dirty flag.
    pub fn attach_table(&mut self, mut table: crate::plot::table::Table) {
        if self.label_editing {
            table.set_label_editing(true);
        }
        let id = table.patch_id().to_string();
        if !self.tables.contains_key(&id) {
            self.table_order.push(id.clone());
        }
        self.tables.insert(id, table);
        self.mark_layout_dirty();
    }

    /// Detach the table attached to `patch_id`, if any. Flips the
    /// layout's dirty flag.
    pub fn detach_table(&mut self, patch_id: &str) -> Option<crate::plot::table::Table> {
        let removed = self.tables.remove(patch_id);
        self.table_order.retain(|id| id != patch_id);
        if removed.is_some() {
            self.mark_layout_dirty();
        }
        removed
    }

    /// Borrow the table attached to `patch_id`, if any.
    pub fn table(&self, patch_id: &str) -> Option<&crate::plot::table::Table> {
        self.tables.get(patch_id)
    }

    /// Iterate over `(patch_id, table)` pairs in attach order.
    pub fn tables(&self) -> impl Iterator<Item = (&str, &crate::plot::table::Table)> + '_ {
        self.table_order
            .iter()
            .filter_map(|id| self.tables.get(id).map(|t| (id.as_str(), t)))
    }

    /// Mutate the table at `patch_id` through a closure. Flags the
    /// global layout dirty bit. No-op when no table is attached there.
    pub fn update_table(&mut self, patch_id: &str, f: impl FnOnce(&mut crate::plot::table::Table)) {
        if let Some(t) = self.tables.get_mut(patch_id) {
            f(t);
            self.mark_layout_dirty();
        }
    }

    // ── Render ────────────────────────────────────────────────────────

    /// The composition's intrinsic minimum size at `dpi` — what the
    /// content asks for, rebuilt through the same wiring a render uses.
    /// Per track kind:
    ///
    /// - `Auto` tracks → measured content (a table's full natural size;
    ///   chrome's measured bands).
    /// - `Fr` tracks → `Σf × max(minᵢ/fᵢ)` over their cells' content
    ///   minimums: the smallest allotment in which no `Fr` track falls
    ///   below its minimum. Rendering at the returned size squeezes
    ///   nothing; the slack lands in the least-demanding tracks. For
    ///   table-only compositions the minimum *is* the natural size, so
    ///   the stock `grid()` / `beside()` / `stack()` constructors work
    ///   unchanged for shrink-wrapping.
    /// - `Fixed` tracks → their absolute extent; percent terms
    ///   contribute 0 to the floor.
    /// - Plot panels → 0. A plot panel expands from nothing, so for
    ///   plot-containing compositions the answer is a floor (chrome,
    ///   axes, titles), not a useful render size. For table
    ///   compositions the minimum is exact — and for a table with
    ///   [`Table::anatomy_chrome`](crate::plot::Table::anatomy_chrome)
    ///   it is exact even beside a plot: the table's body spans the
    ///   rows the plot's chrome occupies, so the row's floor is the
    ///   table's stack height rather than the stack plus the chrome.
    ///
    /// The writer recipe: `view.natural_size(dpi)` → render at the
    /// returned size and the same dpi → no slack, no clipping.
    ///
    /// # Panics
    ///
    /// On any [`CompositionError`](crate::composition::CompositionError), like
    /// [`Composition::solve`]. Also
    /// panics on a [`ScaleDefaultsError`](crate::plot::scale::ScaleDefaultsError), like
    /// [`Self::render`].
    pub fn natural_size(&self, dpi: f64) -> Size {
        let bindings = self.union_bindings();
        let registry = Self::effective_registry(&self.scales, &self.theme, bindings);
        let comp = self.template.rebuild(&RebuildCtx {
            plots: &self.plots,
            tables: &self.tables,
            registry: &registry,
            dpi,
            theme: &self.theme,
            chrome: &self.chrome,
            shapes: &self.shapes,
            images: &self.images,
            label_editing: self.label_editing,
        });
        comp.natural_size(dpi)
    }

    /// Force a re-solve on the next render regardless of dirty state.
    /// Useful after mutating a plot via lower-level primitives that
    /// bypass `update_plot`. Wiring is reused: the mutation this
    /// compensates for is invisible to the wire cache by construction,
    /// so only the solve is repeated.
    pub fn invalidate_layout(&mut self) {
        self.layout_dirty = true;
        self.last_layout = None;
    }

    /// Apply a filter to the whole figure — every patch, table and
    /// piece of chrome as one image. "Blur / dim the entire figure" is
    /// the use; for a single subplot prefer [`Plot::filter`], and for
    /// an element or geom the theme element's or
    /// [`GeomBuilder::filter`](crate::plot::GeomBuilder::filter)'s hook.
    pub fn filter(mut self, filter: agalma::filter::Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    /// The filter set with [`Self::filter`], if any.
    pub fn filter_ref(&self) -> Option<&agalma::filter::Filter> {
        self.filter.as_ref()
    }

    /// Route the whole figure's draw — every phase of every plot, table
    /// and piece of composition chrome — through `mutator`, which may
    /// rewrite any draw call on its way to the backend. The
    /// composition level of the attachment ladder
    /// [`Plot::mutator`](crate::plot::Plot::mutator) describes; the two
    /// nest, a plot's mutator seeing only its own passes.
    pub fn mutator<M: crate::scene::mutate::SceneMutator + 'static>(mut self, mutator: M) -> Self {
        self.mutator = Some(std::rc::Rc::new(std::cell::RefCell::new(Box::new(mutator))));
        self
    }

    /// Remove the mutator set with [`Self::mutator`].
    pub fn clear_mutator(&mut self) {
        self.mutator = None;
    }

    /// Render every attached plot into `scene` at the given `size` / dpi.
    /// Re-solves the layout when needed; reuses the cached solve
    /// otherwise.
    ///
    /// Render order: composition backgrounds, patch backgrounds, panel
    /// backgrounds + grids, the frames of unclipped plots, geoms, the
    /// frames of clipped plots, then every plot's labels and the
    /// composition's own chrome.
    ///
    /// Legends and titles always sit over the data — they are there to
    /// be read. A plot's frame (panel outline, axes, strips) takes its
    /// side from [`Plot::is_clipped`]: over the geoms when they are
    /// clipped, since a mark cut against the outline would otherwise
    /// show its cut edge lying half across that outline, and under them
    /// when they are not, since a mark meant to cross the boundary
    /// should read as continuous rather than sliced.
    ///
    /// Scale defaults come from the composition theme alone: a per-plot
    /// [`theme_override`](Self::theme_override_at) restyles that plot's
    /// chrome, but never re-defaults a shared scale, since a legend may
    /// merge it across plots.
    ///
    /// # Panics
    ///
    /// On a [`ScaleDefaultsError`](crate::plot::scale::ScaleDefaultsError): a scale bound to a visual
    /// channel with no output range and no usable default sequence in
    /// the theme fails the render rather than silently dropping rows.
    pub fn render(&mut self, scene: &mut dyn SceneBuilder, size: Size, dpi: f64) {
        // A composition-level mutator wraps the whole render, so it
        // sees every op the figure issues — including the layer
        // boundaries a figure filter pushes, which it forwards like
        // any other op.
        let mutator = self.mutator.clone();
        match mutator {
            Some(m) => with_mutated(&m, scene, dpi, |s| self.render_inner(s, size, dpi)),
            None => self.render_inner(scene, size, dpi),
        }
    }

    fn render_inner(&mut self, scene: &mut dyn SceneBuilder, size: Size, dpi: f64) {
        // The registry every phase sees: theme defaults materialized
        // onto bound, range-less scales. Cached across renders; a
        // scale, binding or theme change bumps `dirty_generation` and
        // forces a rebuild, so geoms, legends and tables still agree.
        if self
            .registry_cache
            .as_ref()
            .is_none_or(|(generation, _)| *generation != self.dirty_generation)
        {
            let bindings = self.union_bindings();
            let effective = Self::effective_registry(&self.scales, &self.theme, bindings);
            self.registry_cache = Some((self.dirty_generation, effective.into_owned()));
        }
        let registry = &self
            .registry_cache
            .as_ref()
            .expect("registry cache just built")
            .1;

        // Detect size/dpi change → layout invalidates implicitly.
        let size_or_dpi_changed = match (self.last_size, self.last_dpi) {
            (Some(s), Some(d)) => s.width != size.width || s.height != size.height || d != dpi,
            _ => true,
        };
        // A size change re-solves but does not re-wire: the rebuilt
        // composition is size-independent, so the wire cache key is
        // untouched and a pure resize hits the cache.
        if size_or_dpi_changed {
            self.layout_dirty = true;
        }

        // Re-solve when needed. The wired composition is cached
        // against the wire generation and dpi, so a render whose
        // changes don't reach wiring — a resize, say — re-solves a
        // clone instead of re-measuring every plot's chrome.
        if self.layout_dirty || self.last_layout.is_none() {
            let wired = match &self.wire_cache {
                Some((generation, cached_dpi, comp))
                    if *generation == self.wire_generation && *cached_dpi == dpi =>
                {
                    comp.clone()
                }
                _ => {
                    let comp = self.template.rebuild(&RebuildCtx {
                        plots: &self.plots,
                        tables: &self.tables,
                        registry,
                        dpi,
                        theme: &self.theme,
                        chrome: &self.chrome,
                        shapes: &self.shapes,
                        images: &self.images,
                        label_editing: self.label_editing,
                    });
                    self.wire_cache = Some((self.wire_generation, dpi, comp));
                    self.wire_cache
                        .as_ref()
                        .expect("wire cache just built")
                        .2
                        .clone()
                }
            };
            self.last_layout = Some(wired.solve(size, dpi));
            self.last_size = Some(size);
            self.last_dpi = Some(dpi);
            self.layout_dirty = false;
        }

        let layout = self
            .last_layout
            .as_ref()
            .expect("layout must be cached by this point");

        // A composition-level filter wraps the whole figure as one
        // layer: resolve against the shared theme and push it around
        // every draw phase. The clip is the frame inflated by the
        // filter's reach, since the clip bounds the filtered result.
        let figure_filter = self.filter.as_ref().map(|f| {
            crate::filter::resolve_filter(
                f,
                &self.theme.palette,
                crate::plot::theme::LengthAnchors::from_theme(&self.theme),
                dpi,
            )
        });
        match figure_filter {
            Some(Ok(filter)) => {
                let frame = crate::geometry::Rect::new(0.0, 0.0, size.width, size.height);
                let clip = crate::geometry::Shape::to_path(
                    &crate::filter::filter_clip(&filter, frame),
                    0.0,
                );
                scene.push_filter_layer(filter, crate::geometry::Affine::IDENTITY, &clip);
            }
            Some(Err(unsupported)) => {
                scene.warn(crate::scene::SceneWarning::UnsupportedFilter {
                    name: unsupported.kind,
                });
            }
            None => {}
        }

        // Phase 0: composition backgrounds. Behind everything else,
        // painted outer-first — the template walk is depth-first — so
        // a nested grid's background lands over the root's but under
        // every patch background, geom, and label.
        let mut comp_ids = Vec::new();
        self.template.collect_composition_ids(&mut comp_ids);
        for id in &comp_ids {
            let Some(chrome) = self.chrome.get(id) else {
                continue;
            };
            if !chrome.background {
                continue;
            }
            let effective = chrome.effective_theme(&self.theme);
            let theme = effective.as_ref().unwrap_or(&self.theme);
            scene.push_pick_scope(&crate::plot::pick::composition_scope(id));
            chrome.draw_background_into(id, scene, layout, theme, dpi);
            scene.pop_pick_scope();
        }

        // Phase 1: plot patch backgrounds. Every plot lays down its
        // `Slot::Background` fill from `theme.background`; a table
        // paints its own, with the same painter, in phase 5b.
        // Slot::Background's rect already excludes the margin band
        // sized via `theme.margin` — the patch anatomy
        // automatically gives the margin space without any manual
        // translation.
        // Each plot's effective theme is resolved once here and shared
        // by all four plot phases — a `Theme` is a deep, allocation-heavy
        // clone, and re-deriving it per phase paid for it four times.
        let plot_themes: Vec<Arc<Theme>> = self
            .plots_in_order()
            .map(|plot| self.effective_theme_for(plot))
            .collect();

        // Phases 1-6 all sit under the root composition. A plot's drawing is
        // not contiguous — each phase walks every plot before the next
        // starts — but the scope stack is a logical path, not a bracket
        // around a run of ops, so each phase simply re-establishes
        // `composition → plot`. The scope tree interns paths, so the
        // repeated prefixes cost nothing.
        scene.push_pick_scope(&crate::plot::pick::composition_scope(&self.root_id));

        for (plot, effective) in self.plots_in_order().zip(&plot_themes) {
            if plot.filter_ref().is_some() {
                continue;
            }
            draw_plot_phase(plot, scene, dpi, |p, s| {
                p.draw_patch_background_into(s, layout, effective, dpi)
            });
        }

        // Phase 2: panel chromes. Every plot paints its projection
        // bg + grid + outline. Doing this across ALL plots before
        // any geoms means a `clip = false` plot's geoms that spill
        // into a neighbouring panel don't get overpainted by that
        // neighbour's panel chrome in a later step.
        for (plot, effective) in self.plots_in_order().zip(&plot_themes) {
            if plot.filter_ref().is_some() {
                continue;
            }
            draw_plot_phase(plot, scene, dpi, |p, s| {
                p.draw_panel_chrome_into(s, layout, registry, dpi, effective)
            });
        }

        // Phase 3: the frames of plots that don't clip. Their geoms
        // are meant to cross the panel boundary, so the outline, axes
        // and strips go underneath and the mark stays continuous.
        for (plot, effective) in self.plots_in_order().zip(&plot_themes) {
            if plot.filter_ref().is_some() {
                continue;
            }
            if !plot.is_clipped() {
                draw_plot_phase(plot, scene, dpi, |p, s| {
                    p.draw_frame_into(s, layout, registry, dpi, effective)
                });
            }
        }

        // Phase 4: geoms. Each plot installs its own clip (if
        // enabled) and paints its geoms; cross-plot overlays layer
        // in attach order. Picking is opt-in per geom via the
        // `"pick_id"` channel; the orchestrator does no ticket
        // allocation.
        //
        // Geoms need `&mut plot`, so this phase walks `plot_order`
        // directly rather than through `plots_in_order`. Both visit the
        // same plots in the same order, which is what keeps the index
        // into `plot_themes` aligned.
        let mut theme_idx = 0usize;
        for id in &self.plot_order {
            let Some(list) = self.plots.get_mut(id) else {
                continue;
            };
            for plot in list.iter_mut() {
                let effective = &plot_themes[theme_idx];
                theme_idx += 1;
                if plot.filter_ref().is_some() {
                    continue;
                }
                draw_plot_phase_mut(plot, scene, dpi, |p, s| {
                    p.draw_geoms_into(s, layout, registry, dpi, effective)
                });
            }
        }

        // Phase 5: the frames of plots that do clip. A clipped mark on
        // the boundary is cut against the panel outline, so the outline
        // is stroked over it — otherwise the cut edge sits half across
        // the line that produced it.
        for (plot, effective) in self.plots_in_order().zip(&plot_themes) {
            if plot.filter_ref().is_some() {
                continue;
            }
            if plot.is_clipped() {
                draw_plot_phase(plot, scene, dpi, |p, s| {
                    p.draw_frame_into(s, layout, registry, dpi, effective)
                });
            }
        }

        // Phase 5b: tables. A table fills its own patch's panel, so it
        // never contends with another patch's geoms; drawing after the
        // frames keeps a spilling unclipped geom from a neighbouring
        // plot under the table's text.
        for id in &self.table_order {
            let Some(table) = self.tables.get(id) else {
                continue;
            };
            let effective = match table.theme_override_ref() {
                Some(part) => Arc::new(self.theme.merge(part)),
                None => Arc::clone(&self.theme),
            };
            table.draw_into(scene, layout, &effective, registry, dpi, &self.images);
        }

        // Phase 6: every plot's labels — legends, title / subtitle /
        // caption, axis titles. Over the data, always.
        for (plot, effective) in self.plots_in_order().zip(&plot_themes) {
            if plot.filter_ref().is_some() {
                continue;
            }
            draw_plot_phase(plot, scene, dpi, |p, s| {
                p.draw_labels_into(s, layout, registry, dpi, effective)
            });
        }

        // Phase 6f: filtered plots, drawn as units. Every earlier phase
        // skipped them (a plot filter post-processes the plot as one
        // image, which the interleaved phases cannot express), so each
        // one now runs its whole `draw_into` inside its filter layer.
        // The clip is the patch's background rect inflated by the
        // filter's reach, since the clip bounds the filtered result.
        let mut theme_idx = 0usize;
        for id in &self.plot_order {
            let Some(list) = self.plots.get_mut(id) else {
                continue;
            };
            for plot in list.iter_mut() {
                let effective = &plot_themes[theme_idx];
                theme_idx += 1;
                let Some(style_filter) = plot.filter_ref().cloned() else {
                    continue;
                };
                let anchors = crate::plot::theme::LengthAnchors::from_theme(effective);
                let resolved =
                    crate::filter::resolve_filter(&style_filter, &effective.palette, anchors, dpi);
                let Some(patch_rect) =
                    layout.get(plot.patch_id(), crate::composition::Slot::Background)
                else {
                    continue;
                };
                match resolved {
                    Ok(filter) => {
                        let clip = crate::filter::filter_clip(&filter, patch_rect);
                        let clip = crate::geometry::Shape::to_path(&clip, 0.0);
                        scene.push_filter_layer(filter, crate::geometry::Affine::IDENTITY, &clip);
                        plot.draw_into(scene, layout, registry, dpi, effective);
                        scene.pop_layer();
                    }
                    Err(unsupported) => {
                        scene.warn(crate::scene::SceneWarning::UnsupportedFilter {
                            name: unsupported.kind,
                        });
                        plot.draw_into(scene, layout, registry, dpi, effective);
                    }
                }
            }
        }
        scene.pop_pick_scope();

        // Phase 7: composition-level chrome, which is labels too — a
        // shared title, shared axis titles, legends serving every
        // facet. Drawn after the per-plot labels so a shared title
        // paints over the canonical chrome band it shares with the
        // border facets' own (see `build_wrapped_composition`: both
        // resolve to the same anatomical row, the composition's
        // spanning the full width).
        for (comp_id, chrome) in self
            .chrome_order
            .iter()
            .filter_map(|id| self.chrome.get(id).map(|c| (id, c)))
        {
            // Composition chrome has no owning plot, so its path is one
            // frame shorter and `PlotPath::plot` reports `None` for it.
            scene.push_pick_scope(&crate::plot::pick::composition_scope(comp_id));
            let effective = chrome.effective_theme(&self.theme);
            chrome.draw_into(
                comp_id,
                scene,
                layout,
                registry,
                &self.shapes,
                &self.images,
                dpi,
                effective.as_ref().unwrap_or(&self.theme),
                self.label_editing,
            );
            scene.pop_pick_scope();
        }

        if matches!(figure_filter, Some(Ok(_))) {
            scene.pop_layer();
        }

        // A completed render has observed every dirty stamp so far.
        self.rendered_generation = self.dirty_generation;
        self.rendered_wire_generation = self.wire_generation;
    }

    // ── Validation ────────────────────────────────────────────────────

    /// List binding issues across all attached plots:
    /// - Channels bound to scale names that don't exist in the registry.
    /// - Channels with `Colors` / `Numbers` / `Strings` expectations
    ///   bound to scales whose output range doesn't match.
    /// - Bound scales with no output range that the theme's scale
    ///   defaults cannot serve — the non-panicking preview of what
    ///   [`Self::render`] would fail with.
    pub fn validate(&self) -> Vec<ValidationIssue> {
        let mut out = Vec::new();
        for (plot_id, plot) in self.plots() {
            // Cross-check every binding against the registry.
            for (channel, scale_name) in plot.bindings() {
                let scale = self.scales.get(scale_name);
                if scale.is_none() {
                    out.push(ValidationIssue::MissingScale {
                        plot_id: plot_id.to_string(),
                        channel: channel.to_string(),
                        scale_name: scale_name.to_string(),
                    });
                    continue;
                }
                // Output-type cross-check happens when a geom expects a
                // specific output kind for that channel. Canonical
                // channel→output map:
                //   x, y, size, *_offset, *_band, *_opacity → Numbers
                //   fill                                    → Fills
                //   stroke                                  → Colors
                //   shape                                   → Strings
                // The static map avoids exposing the geom itself in this
                // path.
                let expected = expected_output_for_channel(channel);
                if let (Some(expected), Some(s)) = (expected, scale) {
                    if let Some(found) = output_type_name(s) {
                        if !matches_expected(expected, found) {
                            out.push(ValidationIssue::OutputTypeMismatch {
                                plot_id: plot_id.to_string(),
                                channel: channel.to_string(),
                                scale_name: scale_name.to_string(),
                                expected,
                                found,
                            });
                        }
                    }
                }
            }
            // The per-plot scale-defaults pass: what the render's
            // effective registry would materialize for this plot, or
            // the first reason it cannot. One error per plot at most —
            // the pass stops at the first unservable scale, as the
            // render does.
            if let Err(error) =
                super::scale::effective_scales(&self.scales, plot.bindings(), &self.theme)
            {
                out.push(ValidationIssue::ScaleDefaults {
                    plot_id: plot_id.to_string(),
                    channel: error.channel().to_string(),
                    scale_name: error.scale().to_string(),
                    error,
                });
            }
        }
        // The one cross-plot case: two plots binding the same
        // range-less scale to channels of different kinds. Per-plot
        // passes can't see it; the union pass can. Reported against
        // the plot that bound the conflicting channel.
        let union = self.union_bindings();
        if let Err(error) = super::scale::effective_scales(
            &self.scales,
            union.iter().map(|(c, s)| (c.as_str(), s.as_str())),
            &self.theme,
        ) {
            let already = out.iter().any(|issue| {
                matches!(issue, ValidationIssue::ScaleDefaults { scale_name, .. } if *scale_name == error.scale())
            });
            if !already {
                let plot_id = self
                    .plots()
                    .find(|(_, plot)| plot.binding(error.channel()) == Some(error.scale()))
                    .map(|(id, _)| id.to_string())
                    .unwrap_or_default();
                out.push(ValidationIssue::ScaleDefaults {
                    plot_id,
                    channel: error.channel().to_string(),
                    scale_name: error.scale().to_string(),
                    error,
                });
            }
        }
        // A patch holding both plots and a table wires the plots and
        // still draws the table into their panel — the two overpaint.
        for id in self.tables.keys() {
            if self.plots.get(id).is_some_and(|list| !list.is_empty()) {
                out.push(ValidationIssue::TableOverPlot {
                    patch_id: id.clone(),
                });
            }
        }
        // Table cells' scaled aesthetics name scales directly.
        for table in self.tables.values() {
            for cell in table.cells_ref() {
                for (_, aesthetic) in &cell.aesthetics {
                    if let crate::plot::table::CellAesthetic::Scaled(_, name) = aesthetic {
                        if !self.scales.contains(name) {
                            out.push(ValidationIssue::TableMissingScale {
                                patch_id: table.patch_id().to_string(),
                                scale_name: name.clone(),
                            });
                        }
                    }
                }
            }
        }
        // Chrome keyed to an id no named composition carries can never
        // resolve a rect and silently draws nothing.
        let mut known_ids = Vec::new();
        self.template.collect_composition_ids(&mut known_ids);
        for id in self
            .chrome_order
            .iter()
            .filter(|id| self.chrome.contains_key(*id))
        {
            if !known_ids.contains(id) {
                out.push(ValidationIssue::UnknownChromeComposition {
                    composition_id: id.clone(),
                });
            }
        }
        out
    }

    /// Advance the dirty generation and return the new value. One bump
    /// per logical mutation, so every entry a mutation stamps shares a
    /// generation.
    fn bump_dirty(&mut self) -> u64 {
        self.dirty_generation += 1;
        self.dirty_generation
    }

    /// Stamp a plot's dirty entry after an update closure, flagging
    /// the layout only when the mutation reaches chrome measure.
    fn flag_plot_dirty(&mut self, patch_id: &str, level: PlotDirty) {
        let generation = self.bump_dirty();
        self.plot_dirty.insert(patch_id.to_string(), generation);
        if level == PlotDirty::Layout {
            self.mark_layout_dirty();
        }
    }

    /// Flag the layout dirty and bump the wire generation, so the next
    /// render re-wires the composition instead of cloning the cache.
    fn mark_layout_dirty(&mut self) {
        self.wire_generation += 1;
        self.layout_dirty = true;
    }

    /// Stamp every plot that binds `scale_name` (any channel) with
    /// `generation`. Called from scale insert/remove/update so partial
    /// repaint can target only affected plots once partial-repaint
    /// heuristics consume the dirty stamps.
    fn flag_plots_referencing(&mut self, scale_name: &str, generation: u64) {
        for (pid, list) in &self.plots {
            let referenced = list
                .iter()
                .any(|plot| plot.bindings().any(|(_, sn)| sn == scale_name));
            if referenced {
                self.plot_dirty.insert(pid.clone(), generation);
            }
        }
    }
}

// ─── Validation helpers ──────────────────────────────────────────────────────

fn expected_output_for_channel(channel: &str) -> Option<super::geom::ExpectedOutput> {
    use super::geom::ExpectedOutput::*;
    Some(match channel {
        "x" | "y" | "size" | "linewidth" | "fill_opacity" | "stroke_opacity" | "x_offset"
        | "y_offset" | "x_band" | "y_band" | "dash_offset" | "width" | "height" | "opacity"
        | "anchor_x" | "anchor_y" => Numbers,
        "fill" => Fills,
        "stroke" => Colors,
        "shape" | "cap" | "join" | "image" | "fit" | "sampling" => Strings,
        "linetype" => Linetypes,
        _ => return None,
    })
}

/// Coarse name of the scale's output type, for diagnostics. Returns
/// `None` if the scale has no output range set (in which case it
/// returns normalised `[0, 1]` fractions, compatible with `Numbers`
/// expectations).
fn output_type_name(scale: &Scale) -> Option<&'static str> {
    use super::scale::OutputRange;
    Some(match scale.output_range()? {
        OutputRange::Numbers(_) => "Numbers",
        OutputRange::Colors(_) => "Colors",
        OutputRange::Strings(_) => "Strings",
        OutputRange::Linetypes(_) => "Linetypes",
    })
}

fn matches_expected(expected: super::geom::ExpectedOutput, found: &'static str) -> bool {
    use super::geom::ExpectedOutput::*;
    match expected {
        Numbers => found == "Numbers",
        // A brush scale does not exist yet; until one does, a color
        // scale is the only binding a fill channel can carry.
        Colors | Fills => found == "Colors",
        Strings => found == "Strings",
        Linetypes => found == "Linetypes",
        Any => true,
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::{beside, Patch as CompPatch, Slot};
    use crate::plot::geom::PointGeom;
    use crate::plot::scale;

    fn comp_two() -> Composition {
        beside(CompPatch::new("a"), CompPatch::new("b"))
    }

    #[test]
    fn new_captures_template() {
        let view = PlotComposition::new(&comp_two());
        // Template captures the two patches.
        assert_eq!(view.template.cols, 2);
        assert_eq!(view.template.rows, 1);
        assert_eq!(view.template.placements.len(), 2);
    }

    #[test]
    fn subtitle_and_caption_mutators_round_trip() {
        let mut view = PlotComposition::new(&comp_two());
        assert_eq!(view.title_ref(), None);
        assert_eq!(view.subtitle_ref(), None);
        assert_eq!(view.caption_ref(), None);

        view.set_title("title");
        view.set_subtitle("sub");
        view.set_caption("cap");
        assert_eq!(view.title_ref(), Some("title"));
        assert_eq!(view.subtitle_ref(), Some("sub"));
        assert_eq!(view.caption_ref(), Some("cap"));

        view.clear_title();
        view.clear_subtitle();
        view.clear_caption();
        assert_eq!(view.title_ref(), None);
        assert_eq!(view.subtitle_ref(), None);
        assert_eq!(view.caption_ref(), None);
    }

    #[test]
    fn single_plot_is_some_exactly_when_one_plot_is_attached() {
        let mut view = PlotComposition::new(&comp_two());
        assert!(view.single_plot().is_none());
        assert!(view.single_plot_mut().is_none());

        view.attach_plot(Plot::new(&comp_two(), "a"));
        assert!(view.single_plot().is_some());

        view.attach_plot(Plot::new(&comp_two(), "b"));
        assert!(view.single_plot().is_none());
        assert!(view.single_plot_mut().is_none());
    }

    #[test]
    fn a_plot_axis_title_edits_through_single_plot_mut() {
        let mut view = PlotComposition::new(&comp_two());
        let mut plot = Plot::new(&comp_two(), "a");
        plot.add_axis(crate::plot::chrome::axis::Axis::rail(
            "x",
            crate::plot::chrome::axis::AxisPlacement::Cartesian(AxisSide::Bottom),
        ));
        view.attach_plot(plot);

        let plot = view.single_plot_mut().expect("one plot attached");
        assert_eq!(plot.axis_title_at(AxisSide::Bottom), None);
        plot.set_axis_title(AxisSide::Bottom, Some("shared x".to_string()));
        assert_eq!(plot.axis_title_at(AxisSide::Bottom), Some("shared x"));
        // No axis on Top: the title grows a rail-less axis to hold it —
        // the annotation path — and clearing removes it again.
        plot.set_axis_title(AxisSide::Top, Some("annotated".to_string()));
        assert_eq!(plot.axis_title_at(AxisSide::Top), Some("annotated"));
        plot.set_axis_title(AxisSide::Top, None);
        assert_eq!(plot.axis_title_at(AxisSide::Top), None);
        plot.set_axis_title(AxisSide::Bottom, None);
        assert_eq!(plot.axis_title_at(AxisSide::Bottom), None);
    }

    #[test]
    fn legend_titles_edit_in_place_by_index() {
        let mut view = PlotComposition::new(&comp_two());
        view.add_legend(crate::plot::chrome::legend::Legend::new("color").title("old"));
        view.add_legend(crate::plot::chrome::legend::Legend::colorbar("size"));

        let labels = view.legend_labels();
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0], (0, "color", Some("old")));
        assert_eq!(labels[1], (1, "size", None));

        view.set_legend_title(1, Some("Sized".to_string()));
        view.set_legend_title(0, None);
        // Out of range is a no-op, not a panic.
        view.set_legend_title(9, Some("ignored".to_string()));

        let labels = view.legend_labels();
        assert_eq!(labels[0], (0, "color", None));
        assert_eq!(labels[1], (1, "size", Some("Sized")));
    }

    #[test]
    fn attach_numbers_plots_within_their_patch() {
        let mut view = PlotComposition::new(&comp_two());
        view.attach_plot(Plot::new(&comp_two(), "a"));
        view.attach_plot(Plot::new(&comp_two(), "a"));
        view.attach_plot(Plot::new(&comp_two(), "b"));

        let a = view.plots_in("a");
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].index_in_patch(), 0);
        assert_eq!(a[1].index_in_patch(), 1);
        // Numbering is per patch, not global.
        assert_eq!(view.plots_in("b")[0].index_in_patch(), 0);
    }

    #[test]
    fn detaching_a_patch_leaves_other_patches_numbered() {
        let mut view = PlotComposition::new(&comp_two());
        view.attach_plot(Plot::new(&comp_two(), "a"));
        view.attach_plot(Plot::new(&comp_two(), "b"));
        view.attach_plot(Plot::new(&comp_two(), "b"));

        // `detach_plot` removes a whole patch's list, so no surviving plot's
        // index shifts — which is what makes `(patch_id, index)` a stable key.
        view.detach_plot("a");
        let b = view.plots_in("b");
        assert_eq!(b[0].index_in_patch(), 0);
        assert_eq!(b[1].index_in_patch(), 1);
    }

    #[test]
    fn add_scale_flips_layout_dirty() {
        let mut view = PlotComposition::new(&comp_two());
        view.layout_dirty = false; // pretend a render just happened
        view.insert_scale("x", scale::continuous(0.0..=1.0));
        assert!(view.layout_dirty);
        assert!(view.scale_dirty.contains_key("x"));
    }

    #[test]
    fn update_scale_flips_plot_dirty_for_referencing_plots() {
        let mut view = PlotComposition::new(&comp_two())
            .add_scale("time", scale::continuous(0.0..=100.0))
            .with_plot(crate::plot::Plot::new(&comp_two(), "a").bind("x", "time"))
            .with_plot(crate::plot::Plot::new(&comp_two(), "b").bind("x", "time"));
        // Clear simulated dirty state.
        view.layout_dirty = false;
        view.plot_dirty.clear();
        view.scale_dirty.clear();

        view.update_scale("time", |s| s.set_domain_continuous(0.0, 50.0));

        assert!(view.layout_dirty);
        assert!(view.scale_dirty.contains_key("time"));
        // Both plots reference "time" → both flagged.
        assert!(view.plot_dirty.contains_key("a"));
        assert!(view.plot_dirty.contains_key("b"));
    }

    #[test]
    fn registry_builders_flip_layout_dirty() {
        // The consuming builder forms delegate to their `set_*`
        // counterparts, so a registry swapped in after a render still
        // re-solves — a legend key's glyph or an image in a title can
        // change its measure.
        let mut view = PlotComposition::new(&comp_two());
        view.layout_dirty = false;
        let view = view.shape_registry(ShapeRegistry::with_builtins());
        assert!(view.layout_dirty);

        let mut view = view;
        view.layout_dirty = false;
        let view = view.image_registry(crate::image_registry::ImageRegistry::new());
        assert!(view.layout_dirty);
    }

    #[test]
    fn update_plot_flips_dirty() {
        let mut view =
            PlotComposition::new(&comp_two()).with_plot(crate::plot::Plot::new(&comp_two(), "a"));
        view.layout_dirty = false;
        view.plot_dirty.clear();
        view.update_plot("a", |p| p.set_title("hello"));
        // Should have re-flagged.
        assert!(view.layout_dirty);
        assert!(view.plot_dirty.contains_key("a"));
    }

    #[test]
    fn a_placeholder_reserves_its_slot_without_claiming_the_label() {
        let mut view =
            PlotComposition::new(&comp_two()).with_plot(crate::plot::Plot::new(&comp_two(), "a"));
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(
            view.last_layout
                .as_ref()
                .unwrap()
                .get(ROOT_COMPOSITION_ID, Slot::Title)
                .is_none(),
            "no title, no title band"
        );

        view.set_title_placeholder(Some("Title".to_string()));
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(
            view.last_layout
                .as_ref()
                .unwrap()
                .get(ROOT_COMPOSITION_ID, Slot::Title)
                .is_some(),
            "the placeholder reserves the band"
        );
        // …while the label itself stays unset: a placeholder is never
        // document content.
        assert_eq!(view.title_ref(), None);

        view.set_title_placeholder(None);
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(
            view.last_layout
                .as_ref()
                .unwrap()
                .get(ROOT_COMPOSITION_ID, Slot::Title)
                .is_none(),
            "clearing the placeholder releases the band"
        );
    }

    #[test]
    fn render_resolves_cached_layout() {
        let mut view =
            PlotComposition::new(&comp_two()).with_plot(crate::plot::Plot::new(&comp_two(), "a"));
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(!view.layout_dirty);
        assert!(view.last_layout.is_some());

        // Second render at the same size/dpi → layout reused.
        let first_ops = scene.ops.len();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let _ = first_ops;
        // (We can't easily assert "no re-solve" from ops alone; the
        // important thing is that we didn't panic and the layout
        // remained cached. layout_dirty stays false because nothing
        // changed.)
        assert!(!view.layout_dirty);
    }

    #[test]
    fn effective_registry_is_cached_until_a_mutation_lands() {
        let mut view = PlotComposition::new(&comp_two())
            .add_scale("x", scale::continuous(0.0..=1.0))
            .with_plot(crate::plot::Plot::new(&comp_two(), "a").bind("x", "x"));
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let built_at = view.registry_cache.as_ref().unwrap().0;
        assert_eq!(built_at, view.dirty_generation);

        // A mutation-free render reuses the cached registry.
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert_eq!(view.registry_cache.as_ref().unwrap().0, built_at);

        // A scale change bumps the dirty generation, so the next
        // render rebuilds the registry.
        view.update_scale("x", |s| s.set_domain_continuous(0.0, 10.0));
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let rebuilt_at = view.registry_cache.as_ref().unwrap().0;
        assert_eq!(rebuilt_at, view.dirty_generation);
        assert!(rebuilt_at > built_at);
    }

    #[test]
    fn paint_only_plot_mutation_keeps_the_solved_layout() {
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 2.0])
            .build();
        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        let gid = plot.add_geom(g);
        let mut view = PlotComposition::new(&comp_two()).with_plot(plot);
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(!view.layout_dirty);

        // A geom channel change redraws the plot but leaves the
        // solved layout valid.
        view.update_plot("a", move |p| {
            p.update_geom(gid, |g: &mut PointGeom| {
                g.set("fill", crate::color::Color::new([0.0, 0.0, 1.0, 1.0]))
            })
        });
        assert!(view.plot_dirty.contains_key("a"));
        assert!(!view.layout_dirty, "paint-only change must not re-solve");

        // A chrome-text change reaches the measure, so it re-solves.
        view.update_plot("a", |p| p.set_title("hello"));
        assert!(view.layout_dirty);
    }

    #[test]
    fn resize_reuses_the_wired_composition() {
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 2.0])
            .build();
        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        let gid = plot.add_geom(g);
        let mut view = PlotComposition::new(&comp_two()).with_plot(plot);
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let wired_at = view.wire_cache.as_ref().unwrap().0;

        // A pure resize re-solves but does not re-wire.
        view.render(&mut scene, Size::new(600.0, 300.0), 96.0);
        assert_eq!(view.wire_cache.as_ref().unwrap().0, wired_at);

        // A chrome mutation re-wires; a paint-only one leaves the
        // wire cache untouched.
        view.set_title("hello");
        view.render(&mut scene, Size::new(600.0, 300.0), 96.0);
        let rewired_at = view.wire_cache.as_ref().unwrap().0;
        assert!(rewired_at > wired_at);

        view.update_plot("a", move |p| {
            p.update_geom(gid, |g: &mut PointGeom| {
                g.set("fill", crate::color::Color::new([0.0, 1.0, 0.0, 1.0]))
            })
        });
        view.render(&mut scene, Size::new(700.0, 300.0), 96.0);
        assert_eq!(view.wire_cache.as_ref().unwrap().0, rewired_at);
    }

    #[test]
    fn needs_repaint_tracks_mutations_against_renders() {
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 2.0])
            .build();
        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        let gid = plot.add_geom(g);
        let mut view = PlotComposition::new(&comp_two()).with_plot(plot);
        let mut scene = crate::scene::recording::RecordingScene::default();

        // Never rendered → repaint needed; a render settles it.
        assert!(view.needs_repaint());
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(!view.needs_repaint());

        // A paint-only mutation still needs a repaint.
        view.update_plot("a", move |p| {
            p.update_geom(gid, |g: &mut PointGeom| {
                g.set("fill", crate::color::Color::new([1.0, 0.0, 0.0, 1.0]))
            })
        });
        assert!(view.needs_repaint());
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(!view.needs_repaint());

        // So does a chrome mutation (which only bumps the wire
        // generation) and a forced invalidation.
        view.set_title("hello");
        assert!(view.needs_repaint());
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        assert!(!view.needs_repaint());
        view.invalidate_layout();
        assert!(view.needs_repaint());
    }

    #[test]
    fn render_with_size_change_re_solves() {
        use crate::composition::Slot;
        let mut view =
            PlotComposition::new(&comp_two()).with_plot(crate::plot::Plot::new(&comp_two(), "a"));
        let mut scene = crate::scene::recording::RecordingScene::default();

        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
        let r1 = view
            .last_layout
            .as_ref()
            .unwrap()
            .get("a", Slot::Panel)
            .expect("panel rect 1");

        view.render(&mut scene, Size::new(800.0, 300.0), 96.0);
        let r2 = view
            .last_layout
            .as_ref()
            .unwrap()
            .get("a", Slot::Panel)
            .expect("panel rect 2");
        assert!(r1.x1 < r2.x1, "panel should be wider after size change");
    }

    #[test]
    fn render_passes_user_pick_ids_through() {
        let g = PointGeom::builder()
            .set("x", vec![0.0_f64, 1.0, 2.0])
            .set("y", vec![0.0_f64, 1.0, 2.0])
            .set("fill", crate::color::Color::new([1.0, 0.0, 0.0, 1.0]))
            .set("pick_id", vec![100_i64, 200, 300])
            .build();
        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        let _gid = plot.add_geom(g);
        let mut view = PlotComposition::new(&comp_two()).with_plot(plot);
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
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

    #[test]
    fn unattached_patch_renders_silently() {
        // Only "a" has a plot; "b" is bare. render() should not panic.
        let mut view =
            PlotComposition::new(&comp_two()).with_plot(crate::plot::Plot::new(&comp_two(), "a"));
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
    }

    // ── Theme scale defaults ──

    /// A two-category point plot whose `fill` channel is bound to the
    /// range-less `"cat"` scale.
    fn categorical_points() -> crate::plot::Plot {
        let g = PointGeom::builder()
            .set("x", vec![0.25_f64, 0.75])
            .set("y", vec![0.5_f64, 0.5])
            .set("fill", vec!["a", "b"])
            .build();
        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        let _ = plot.add_geom(g);
        plot.bind("fill", "cat")
    }

    /// The solid brush colors of every `Fill` op, in draw order.
    fn fill_colors(scene: &crate::scene::recording::RecordingScene) -> Vec<crate::color::Color> {
        scene
            .ops
            .iter()
            .filter_map(|op| match op {
                crate::scene::recording::Op::Fill {
                    brush: crate::brush::Brush::Solid(c),
                    ..
                } => Some(*c),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn render_applies_theme_scale_defaults_to_a_range_less_scale() {
        use crate::color::rgb;
        use crate::plot::theme::ThemeColor;
        use crate::scales::value::Value;

        let mut theme = Theme::default();
        theme.scales.color.discrete = Some(vec![
            ThemeColor::Fixed(rgb(1.0, 0.0, 0.0)),
            ThemeColor::Fixed(rgb(0.0, 0.0, 1.0)),
        ]);
        let mut view = PlotComposition::new(&comp_two())
            .add_scale("cat", scale::discrete([Value::from("a"), Value::from("b")]))
            .with_plot(categorical_points())
            .theme(theme);
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);

        let colors = fill_colors(&scene);
        assert!(
            colors.contains(&rgb(1.0, 0.0, 0.0)) && colors.contains(&rgb(0.0, 0.0, 1.0)),
            "the theme's default colors should reach the scene: {colors:?}"
        );
        // The authored registry keeps having no range.
        assert!(view.scales().get("cat").unwrap().output_range().is_none());
    }

    #[test]
    #[should_panic(expected = "no output range")]
    fn render_panics_when_no_default_serves_a_range_less_scale() {
        use crate::scales::value::Value;

        let mut view = PlotComposition::new(&comp_two())
            .add_scale("cat", scale::discrete([Value::from("a"), Value::from("b")]))
            .with_plot(categorical_points());
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
    }

    // ── Draw order ──

    /// Ops recorded by a one-plot view, plus the index of the geom's
    /// own fill. Every draw-order test asks what sits on which side of
    /// that index.
    fn ops_around_geom(
        plot: crate::plot::Plot,
        theme: Option<crate::plot::theme::Theme>,
    ) -> (Vec<crate::scene::recording::Op>, usize) {
        use crate::scene::recording::Op;
        let mut view = PlotComposition::new(&comp_two())
            .add_scale("x", scale::continuous(0.0..=1.0))
            .add_scale("y", scale::continuous(0.0..=1.0))
            .add_scale(
                "cat",
                scale::discrete([crate::scales::value::Value::String(std::sync::Arc::from(
                    "a",
                ))])
                .range_colors([crate::color::Color::new([1.0, 0.0, 0.0, 1.0])]),
            )
            .with_plot(plot);
        if let Some(theme) = theme {
            view.set_theme(theme);
        }
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
        let at = scene
            .ops
            .iter()
            .position(|op| {
                matches!(
                    op,
                    Op::Fill {
                        pick_id: crate::pick::PickId::Id(7),
                        ..
                    }
                )
            })
            .expect("the geom draws a picked fill");
        (scene.ops, at)
    }

    /// A point geom that reports itself through pick id 7.
    fn picked_point() -> Box<dyn crate::plot::geom::Geom> {
        Box::new(
            PointGeom::builder()
                .set("x", vec![0.5_f64])
                .set("y", vec![0.5_f64])
                .set("fill", crate::color::Color::new([0.0, 0.0, 1.0, 1.0]))
                .set("pick_id", vec![7_i64])
                .build(),
        )
    }

    fn plot_with_labels(clip: bool) -> crate::plot::Plot {
        use crate::plot::chrome::legend::{Legend, LegendKeySpec};
        let mut plot = crate::plot::Plot::new(&comp_two(), "a")
            .bind("x", "x")
            .bind("y", "y")
            .clip(clip);
        plot.set_title("Title");
        plot.add_axis(
            crate::plot::chrome::axis::Axis::rail(
                "x",
                crate::plot::chrome::axis::AxisPlacement::Cartesian(AxisSide::Bottom),
            )
            .title("X"),
        );
        plot.add_legend(Legend::new("cat").key(LegendKeySpec::rect().scaled("fill", "cat")));
        plot.add_boxed_geom(picked_point());
        plot
    }

    /// Legends and titles are there to be read, so they sit over the
    /// data whether or not the geoms are clipped.
    #[test]
    fn labels_draw_over_geoms_however_the_plot_clips() {
        use crate::scene::recording::Op;
        for clip in [true, false] {
            let (ops, geom) = ops_around_geom(plot_with_labels(clip), None);
            let labels = ops[geom..]
                .iter()
                .filter(|op| matches!(op, Op::DrawGlyphs(_)))
                .count();
            assert!(
                labels > 0,
                "clip = {clip}: the title, axis title and legend text draw over the geom"
            );
        }
    }

    /// The panel outline is the same line a clipped mark is cut
    /// against, so it goes over the geoms when they clip and under
    /// them when they don't.
    #[test]
    fn the_panel_frame_follows_the_clip_flag() {
        use crate::plot::theme::{Element, Length, PlotTheme, RectElement, Theme, ThemeColor};
        use crate::scene::recording::Op;

        // A panel border at a width nothing else in the plot uses, so
        // the outline stroke is identifiable among the ops.
        const BORDER_PT: f64 = 3.5;
        let bordered = || Theme {
            plot: PlotTheme {
                panel_border: Element::Set(RectElement {
                    color: Some(ThemeColor::Ink),
                    linewidth_pt: Some(Length::Abs(BORDER_PT)),
                    ..Default::default()
                }),
                ..PlotTheme::default()
            },
            ..Theme::default()
        };
        // (outlines before the geom, outlines after it)
        let outlines = |clip: bool| {
            let (ops, geom) = ops_around_geom(plot_with_labels(clip), Some(bordered()));
            let want = BORDER_PT * 96.0 / 72.0;
            let count = |slice: &[Op]| {
                slice
                    .iter()
                    .filter(|op| {
                        matches!(op, Op::Stroke { stroke, .. } if (stroke.width - want).abs() < 1e-4)
                    })
                    .count()
            };
            (count(&ops[..geom]), count(&ops[geom..]))
        };

        assert_eq!(
            outlines(true),
            (0, 1),
            "a clipped plot strokes its panel outline over the geoms"
        );
        assert_eq!(
            outlines(false),
            (1, 0),
            "an unclipped plot strokes its panel outline under the geoms"
        );
    }

    /// Axes and strips take the frame's side, not the labels'.
    #[test]
    fn axes_and_strips_follow_the_clip_flag() {
        use crate::scene::recording::Op;

        // (glyph runs before the geom, glyph runs after it)
        let axis_text = |clip: bool| {
            let mut plot = crate::plot::Plot::new(&comp_two(), "a")
                .bind("x", "x")
                .bind("y", "y")
                .clip(clip);
            plot.add_axis(crate::plot::chrome::axis::Axis::rail(
                "x",
                crate::plot::chrome::axis::AxisPlacement::Cartesian(AxisSide::Bottom),
            ));
            plot.set_strip(AxisSide::Top, Some("facet".to_string()));
            plot.add_boxed_geom(picked_point());
            let (ops, geom) = ops_around_geom(plot, None);
            let count = |slice: &[Op]| {
                slice
                    .iter()
                    .filter(|op| matches!(op, Op::DrawGlyphs(_)))
                    .count()
            };
            (count(&ops[..geom]), count(&ops[geom..]))
        };

        let (before_clipped, after_clipped) = axis_text(true);
        assert_eq!(
            before_clipped, 0,
            "a clipped plot draws no axis text under the geoms"
        );
        assert!(
            after_clipped > 0,
            "a clipped plot draws its tick labels and strip over the geoms"
        );

        let (before_unclipped, after_unclipped) = axis_text(false);
        assert_eq!(
            after_unclipped, 0,
            "an unclipped plot draws no axis text over the geoms"
        );
        assert_eq!(
            before_unclipped, after_clipped,
            "the same runs, on the other side of the geoms"
        );
    }

    // ── Composition-level chrome ──

    /// Two plots side by side, each with a panel, so composition chrome
    /// has facets to span.
    fn view_two_plots() -> PlotComposition {
        PlotComposition::new(&comp_two())
            .with_plot(crate::plot::Plot::new(&comp_two(), "a"))
            .with_plot(crate::plot::Plot::new(&comp_two(), "b"))
    }

    #[test]
    fn capture_preserves_composition_geometry() {
        use crate::layout::{Extent, Inset};
        let comp = comp_two()
            .id("outer")
            .aspect(1.0, 1.0)
            .margin(Inset::default().left(Extent::pt(7.0)));
        let view = PlotComposition::new(&comp);
        assert_eq!(view.template.id.as_deref(), Some("outer"));
        assert_eq!(view.template.aspect, Some((1.0, 1.0)));
        assert!(view.template.margin.left.is_some());
        assert_eq!(view.root_id, "outer");
    }

    /// A patch's margin / padding bands read from the patch's merged
    /// theme, so a per-plot `ThemePart` override resizes them: a 30pt
    /// left margin moves the panel 40px right at 96 dpi.
    #[test]
    fn a_plots_margin_override_sizes_its_patch_band() {
        use crate::plot::theme::{Length, MarginPart, ThemePart};

        let panel_x0 = |margin: Option<f64>| -> f64 {
            let plot = crate::plot::Plot::new(&comp_two(), "a");
            let plot = match margin {
                Some(m) => plot.theme_override(ThemePart {
                    margin: Some(MarginPart::all(Length::Abs(m))),
                    ..Default::default()
                }),
                None => plot,
            };
            let mut view = PlotComposition::new(&comp_two())
                .with_plot(plot)
                .with_plot(crate::plot::Plot::new(&comp_two(), "b"));
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            view.last_layout
                .as_ref()
                .unwrap()
                .get("a", crate::composition::Slot::Panel)
                .unwrap()
                .x0
        };

        let shift = panel_x0(Some(30.0)) - panel_x0(None);
        assert!(
            (shift - 40.0).abs() < 0.5,
            "a 30pt margin override moves the panel 40px, got {shift}"
        );
    }

    #[test]
    fn unnamed_composition_gets_a_root_id() {
        let view = PlotComposition::new(&comp_two());
        assert_eq!(view.root_id, ROOT_COMPOSITION_ID);
    }

    #[test]
    fn composition_title_spans_every_facet() {
        let mut view = view_two_plots().title("Fuel economy");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);

        let layout = view.last_layout.as_ref().unwrap();
        let title = layout
            .get(ROOT_COMPOSITION_ID, crate::composition::Slot::Title)
            .expect("composition title rect");
        let a = layout.get("a", crate::composition::Slot::Panel).unwrap();
        let b = layout.get("b", crate::composition::Slot::Panel).unwrap();
        assert!(title.y1 > title.y0, "title row has height");
        assert!(
            title.x0 <= a.x0 && title.x1 >= b.x1,
            "title {title:?} should span both facet panels {a:?} / {b:?}"
        );
        assert!(
            a.y0 >= title.y1,
            "both panels sit below the title band, got panel y0 {} vs title y1 {}",
            a.y0,
            title.y1
        );
    }

    /// An axis whose labels and title flip inside frees its chrome
    /// band, and the freed space accrues to the panel.
    #[test]
    fn inside_axis_chrome_grows_the_panel() {
        use crate::plot::chrome::axis::{Axis, AxisPlacement};
        use crate::plot::theme::{Length, TitleLocation};

        let build = |inside: bool| {
            let mut view = PlotComposition::new(&comp_two())
                .with_plot(crate::plot::Plot::new(&comp_two(), "a"));
            view.insert_scale("x", scale::continuous(0.0..=1.0));
            view.update_plot("a", |p| {
                p.set_binding("x", "x");
                p.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("X"));
            });
            if inside {
                let mut theme = Theme::default();
                let ax = &mut theme.plot.axis.by_channel_side[0][0];
                ax.label_location = Some(TitleLocation::Inside);
                ax.title_location = Some(TitleLocation::Inside);
                ax.tick_length = Some(Length::Abs(-2.75));
                // Minors draw at their own signed length — pin them
                // inward too, or their outward extent reserves a band.
                ax.tick_length_minor = Some(Length::Abs(-1.375));
                view.set_theme(theme);
            }
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            (view, scene)
        };

        let (out_view, _) = build(false);
        let (in_view, in_scene) = build(true);
        let panel = |v: &PlotComposition| {
            v.last_layout
                .as_ref()
                .unwrap()
                .get("a", crate::composition::Slot::Panel)
                .unwrap()
        };
        let (out_p, in_p) = (panel(&out_view), panel(&in_view));
        assert!(
            in_p.y1 > out_p.y1 + 10.0,
            "the panel grows into the freed chrome ({} → {})",
            out_p.y1,
            in_p.y1
        );

        // The freed band shows in the layout: neither the rail nor the
        // title slot carries height any more.
        let l = in_view.last_layout.as_ref().unwrap();
        for slot in [
            crate::composition::Slot::AxisBottom,
            crate::composition::Slot::AxisBottomTitle,
        ] {
            let thin = l.get("a", slot).is_none_or(|r| r.y1 - r.y0 < 0.5);
            assert!(thin, "{slot:?} still reserves a band");
        }

        // Chrome glyphs draw just within the panel's bottom edge.
        let glyph_near_bottom = in_scene.ops.iter().any(|op| {
            matches!(op, crate::scene::recording::Op::DrawGlyphs(run) if run.glyphs.iter().any(|g| {
                let y = (run.transform * crate::geometry::Point::new(g.x as f64, g.y as f64)).y;
                y < in_p.y1 && y > in_p.y1 - 40.0
            }))
        });
        assert!(
            glyph_near_bottom,
            "inside labels and title draw just within the panel (bottom edge {})",
            in_p.y1
        );
    }

    /// A `Degrees(0)` title on a vertical side draws flat text, so the
    /// slot must reserve the wrapped text width rather than one
    /// rotated line height.
    #[test]
    fn axis_title_angle_drives_the_slot_reservation() {
        use crate::plot::chrome::axis::{Axis, AxisPlacement};
        use crate::plot::theme::{Element, Rotation, TextElement};

        let build = |angle: Option<Rotation>| {
            let mut view = PlotComposition::new(&comp_two())
                .with_plot(crate::plot::Plot::new(&comp_two(), "a"));
            view.insert_scale("x", scale::continuous(0.0..=1.0));
            view.update_plot("a", |p| {
                p.set_binding("x", "x");
                p.add_axis(
                    Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Left))
                        .title("Supercalifragilistic"),
                );
            });
            if let Some(angle) = angle {
                let mut theme = Theme::default();
                theme.plot.axis.by_channel_side[1][0].title = Element::Set(TextElement {
                    angle: Some(angle),
                    ..TextElement::default()
                });
                view.set_theme(theme);
            }
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            let l = view.last_layout.as_ref().unwrap();
            l.get("a", crate::composition::Slot::AxisLeftTitle)
                .map(|r| r.x1 - r.x0)
                .unwrap_or(0.0)
        };

        let rotated_w = build(None);
        let flat_w = build(Some(Rotation::Degrees(0.0)));
        assert!(
            flat_w > rotated_w * 2.0,
            "flat left title reserves the text width ({flat_w}), not a line height ({rotated_w})"
        );
    }

    /// A `Degrees(90)` composition title draws rotated inside its
    /// band, so the band reserves the rotated block's height — the
    /// text's width — rather than one flat line.
    #[test]
    fn rotated_title_band_reserves_the_rotated_extent() {
        use crate::plot::theme::{Element, Rotation, TextElement};

        let build = |angle: Option<Rotation>| {
            let mut view = PlotComposition::new(&comp_two())
                .with_plot(crate::plot::Plot::new(&comp_two(), "a"));
            view.insert_scale("x", scale::continuous(0.0..=1.0));
            view.update_plot("a", |p| {
                p.set_binding("x", "x");
            });
            view.set_title("Supercalifragilistic");
            if let Some(angle) = angle {
                view.set_theme(Theme {
                    title: Element::Set(TextElement {
                        angle: Some(angle),
                        ..TextElement::default()
                    }),
                    ..Theme::default()
                });
            }
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            let l = view.last_layout.as_ref().unwrap();
            l.get(ROOT_COMPOSITION_ID, crate::composition::Slot::Title)
                .map(|r| r.y1 - r.y0)
                .unwrap_or(0.0)
        };

        let flat_h = build(None);
        let rotated_h = build(Some(Rotation::Degrees(90.0)));
        assert!(
            rotated_h > flat_h * 3.0,
            "a quarter-turned title reserves the text's width ({rotated_h}), not a line height ({flat_h})"
        );
    }

    /// An outside axis title's element margin reserves space in the
    /// slot band and insets the drawn block by the same amount.
    /// (Built-in themes leave it zero — the title gap owns spacing.)
    #[test]
    fn outside_axis_title_margin_reserves_and_insets() {
        use crate::plot::chrome::axis::{Axis, AxisPlacement};
        use crate::plot::theme::{Element, Length, MarginPart, TextElement};

        let build = |margin: Option<MarginPart>| {
            let mut view = PlotComposition::new(&comp_two())
                .with_plot(crate::plot::Plot::new(&comp_two(), "a"));
            view.insert_scale("x", scale::continuous(0.0..=1.0));
            view.update_plot("a", |p| {
                p.set_binding("x", "x");
                p.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("X"));
            });
            if let Some(margin) = margin {
                let mut theme = Theme::default();
                theme.plot.axis.by_channel_side[0][0].title = Element::Set(TextElement {
                    margin: Some(margin),
                    ..TextElement::default()
                });
                view.set_theme(theme);
            }
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
            let l = view.last_layout.as_ref().unwrap();
            let band = l
                .get("a", crate::composition::Slot::AxisBottomTitle)
                .unwrap();
            // The title's own glyphs, identified via the scope stack.
            let min_glyph_x = scene
                .ops
                .iter()
                .enumerate()
                .filter(|(i, op)| {
                    matches!(op, crate::scene::recording::Op::DrawGlyphs(_))
                        && scene
                            .scope_at(*i)
                            .iter()
                            .any(|s| s.kind() == "part" && s.name() == Some("axis_title"))
                })
                .filter_map(|(_, op)| match op {
                    crate::scene::recording::Op::DrawGlyphs(run) => Some(
                        run.glyphs
                            .iter()
                            .map(|g| g.x as f64)
                            .fold(f64::INFINITY, f64::min),
                    ),
                    _ => None,
                })
                .fold(f64::INFINITY, f64::min);
            (band, min_glyph_x)
        };

        let six_px = 6.0 * 96.0 / 72.0;
        let (band_zero, glyphs_zero) = build(None);
        // Asymmetric: the centred title shifts by half the left
        // margin, which is what the inset assertion reads.
        let (band_margined, glyphs_margined) = build(Some(MarginPart::new(
            Length::Abs(6.0),
            Length::Abs(0.0),
            Length::Abs(6.0),
            Length::Abs(12.0),
        )));
        let reserve = (band_margined.y1 - band_margined.y0) - (band_zero.y1 - band_zero.y0);
        assert!(
            (reserve - 2.0 * six_px).abs() < 0.5,
            "top + bottom margins grow the band ({reserve} vs {})",
            2.0 * six_px
        );
        assert!(
            glyphs_margined >= glyphs_zero + six_px - 0.5,
            "the left margin insets the drawn title ({glyphs_zero} → {glyphs_margined})"
        );
    }

    /// A composition with axes, strips, a legend and text in every slot, so
    /// the whole chrome vocabulary is exercised at once.
    fn richly_dressed() -> PlotComposition {
        use crate::plot::chrome::axis::{Axis, AxisPlacement};
        use crate::plot::geom::PointGeom;
        use crate::scales::chrome::AxisSide;

        let mut view = PlotComposition::new(&comp_two().id("outer")).title("Figure");
        view.insert_scale("x", scale::continuous(0.0..=1.0));
        view.insert_scale("y", scale::continuous(0.0..=1.0));

        let mut plot = crate::plot::Plot::new(&comp_two(), "a");
        plot.set_binding("x", "x");
        plot.set_binding("y", "y");
        plot.add_axis(Axis::rail("x", AxisPlacement::Cartesian(AxisSide::Bottom)).title("X"));
        plot.add_axis(Axis::rail("y", AxisPlacement::Cartesian(AxisSide::Left)).title("Y"));
        plot.set_strip(AxisSide::Top, Some("facet".to_string()));
        plot.set_title("Plot");
        plot.add_geom(
            PointGeom::builder()
                .set("x", vec![0.2_f64, 0.8])
                .set("y", vec![0.3_f64, 0.7])
                .set("fill", crate::color::Color::new([1.0, 0.0, 0.0, 1.0]))
                .set("pick_id", vec![1.0_f64, 2.0])
                .build(),
        );
        view.attach_plot(plot);
        view
    }

    #[test]
    fn every_chrome_part_reports_a_well_formed_path() {
        use crate::plot::pick::{PlotPart, PlotPath};
        use std::collections::BTreeSet;

        let mut view = richly_dressed();
        let mut sc =
            crate::pick::PickIndexScene::new(crate::scene::recording::RecordingScene::new(), true);
        view.render(&mut sc, Size::new(800.0, 600.0), 96.0);

        let hits = sc
            .index()
            .hits_in(crate::geometry::Rect::new(0.0, 0.0, 800.0, 600.0));
        let mut parts: BTreeSet<&str> = BTreeSet::new();
        for h in &hits {
            let p = PlotPath::new(h.path);
            // Every indexed primitive sits in a composition and a region.
            assert!(p.composition().is_some(), "no composition frame");
            let Some(part) = p.part() else {
                // The only unpartitioned hits are geom marks, which carry an
                // authoring id instead.
                assert!(p.geom().is_some() && h.id().is_some(), "orphan hit");
                continue;
            };
            assert!(p.region().is_some(), "{} has no region", part.name());
            parts.insert(part.name());

            // Anything reporting an ordinal must name the scale it indexes.
            if p.item().is_some() && matches!(part, PlotPart::AxisTick | PlotPart::AxisTickLabel) {
                assert!(p.scale().is_some(), "{} names no scale", part.name());
            }
            // Axis chrome carries the axis handle it belongs to.
            if matches!(
                part,
                PlotPart::AxisLine | PlotPart::AxisTick | PlotPart::AxisTickLabel
            ) {
                assert!(p.axis().is_some(), "{} has no axis frame", part.name());
            }
        }

        // `AxisLine` is absent by design: the default theme sets
        // `axis.line = Element::Blank`, so no rail is drawn to index.
        assert!(!parts.contains(PlotPart::AxisLine.name()));

        // The vocabulary this fixture should light up.
        for want in [
            PlotPart::Background,
            PlotPart::PanelBackground,
            PlotPart::GridMajor,
            PlotPart::AxisTick,
            PlotPart::AxisTickLabel,
            PlotPart::AxisTitle,
            PlotPart::StripBackground,
            PlotPart::StripLabel,
            PlotPart::Title,
        ] {
            assert!(
                parts.contains(want.name()),
                "{} never appeared; got {parts:?}",
                want.name()
            );
        }
    }

    #[test]
    fn a_figure_title_has_no_owning_plot() {
        use crate::plot::pick::{PlotPart, PlotPath};
        let mut view = richly_dressed();
        let mut sc =
            crate::pick::PickIndexScene::new(crate::scene::recording::RecordingScene::new(), true);
        view.render(&mut sc, Size::new(800.0, 600.0), 96.0);

        let hits = sc
            .index()
            .hits_in(crate::geometry::Rect::new(0.0, 0.0, 800.0, 600.0));
        let titles: Vec<PlotPath<'_>> = hits
            .iter()
            .map(|h| PlotPath::new(h.path))
            .filter(|p| p.part() == Some(PlotPart::Title))
            .collect();
        assert!(!titles.is_empty(), "no title was drawn");

        // Composition chrome is one frame shorter than plot chrome: the
        // figure title belongs to the figure, not to either plot.
        assert!(
            titles.iter().any(|p| p.plot().is_none()),
            "the composition title should report no plot"
        );
        assert!(
            titles.iter().any(|p| p.plot() == Some(("a", 0))),
            "the plot title should report its plot"
        );
    }

    #[test]
    fn every_drawn_op_sits_in_a_balanced_scope() {
        use crate::scene::recording::{Op, RecordingScene};
        let mut view = view_two_plots();
        let mut scene = RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);

        // Balance: the stack returns to empty, and never goes negative.
        let mut depth = 0i32;
        for op in &scene.ops {
            match op {
                Op::PushPickScope { .. } => depth += 1,
                Op::PopPickScope => depth -= 1,
                _ => {}
            }
            assert!(depth >= 0, "pick scopes went negative");
        }
        assert_eq!(depth, 0, "pick scopes left unbalanced");
    }

    #[test]
    fn a_gridline_reports_its_plot_region_part_and_break() {
        use crate::plot::pick::{PlotPart, PlotPath};
        use crate::scene::recording::{Op, RecordingScene};
        let mut view = view_two_plots();
        view.insert_scale("x", scale::continuous(0.0..=1.0));
        view.update_plot("a", |p| {
            p.set_binding("x", "x");
        });
        let mut scene = RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);

        // Find a stroke drawn under the major-grid part.
        let found = scene.ops.iter().enumerate().find_map(|(i, op)| {
            if !matches!(op, Op::Stroke { .. }) {
                return None;
            }
            let frames = scene.scope_at(i);
            frames
                .iter()
                .any(|f| f.name() == Some(PlotPart::GridMajor.name()))
                .then_some((i, frames))
        });
        let (_, frames) = found.expect("a major gridline should be drawn");

        let kinds: Vec<&str> = frames.iter().map(|f| f.kind()).collect();
        assert_eq!(
            kinds,
            vec!["composition", "plot", "region", "part", "item"],
            "unexpected grammar: {kinds:?}"
        );
        // The names line up with the anatomy and the theme's own addressing.
        assert_eq!(frames[1].name(), Some("a"));
        assert_eq!(frames[1].index(), Some(0));
        assert_eq!(frames[2].name(), Some(Slot::Panel.name()));
        assert_eq!(frames[3].index(), Some(0), "channel 0 gridlines");
        assert!(frames[4].index().is_some(), "a break ordinal");

        // And the typed view decodes the same path.
        let mut tree = crate::pick::PickIndexScene::new(RecordingScene::new(), true);
        view.render(&mut tree, Size::new(600.0, 400.0), 96.0);
        let hits = tree
            .index()
            .hits_in(crate::geometry::Rect::new(0.0, 0.0, 600.0, 400.0));
        let p = hits
            .iter()
            .map(|h| PlotPath::new(h.path))
            .find(|p| p.part() == Some(PlotPart::GridMajor))
            .expect("the index should hold a major gridline");
        assert_eq!(p.plot(), Some(("a", 0)));
        assert_eq!(p.region(), Some(Slot::Panel));
        assert_eq!(p.part_channel(), Some(0));
        assert!(p.item().is_some());
        assert_eq!(p.composition(), Some(super::ROOT_COMPOSITION_ID));
    }

    #[test]
    fn composition_title_is_drawn() {
        let mut bare = view_two_plots();
        let mut scene_bare = crate::scene::recording::RecordingScene::default();
        bare.render(&mut scene_bare, Size::new(600.0, 400.0), 96.0);

        let mut titled = view_two_plots().title("Fuel economy");
        let mut scene_titled = crate::scene::recording::RecordingScene::default();
        titled.render(&mut scene_titled, Size::new(600.0, 400.0), 96.0);

        let glyphs = |s: &crate::scene::recording::RecordingScene| {
            s.ops
                .iter()
                .filter(|op| matches!(op, crate::scene::recording::Op::DrawGlyphs(_)))
                .count()
        };
        assert!(
            glyphs(&scene_titled) > glyphs(&scene_bare),
            "the composition title should emit glyphs"
        );
    }

    #[test]
    fn composition_chrome_uses_the_caller_id() {
        let mut view = PlotComposition::new(&comp_two().id("outer"))
            .with_plot(crate::plot::Plot::new(&comp_two(), "a"))
            .title("Shared");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
        let layout = view.last_layout.as_ref().unwrap();
        assert!(layout
            .get("outer", crate::composition::Slot::Title)
            .is_some());
        assert!(layout
            .get(ROOT_COMPOSITION_ID, crate::composition::Slot::Title)
            .is_none());
    }

    #[test]
    fn composition_axis_title_spans_every_facet() {
        let mut view = view_two_plots().axis_title(AxisSide::Bottom, "Displacement (l)");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);

        let layout = view.last_layout.as_ref().unwrap();
        let rect = layout
            .get(
                ROOT_COMPOSITION_ID,
                crate::composition::Slot::AxisBottomTitle,
            )
            .expect("composition axis title rect");
        let a = layout.get("a", crate::composition::Slot::Panel).unwrap();
        let b = layout.get("b", crate::composition::Slot::Panel).unwrap();
        assert!(rect.y1 > rect.y0, "axis title row has height");
        assert!(rect.x0 <= a.x0 && rect.x1 >= b.x1, "spans both panels");
        assert_eq!(
            view.axis_title_of(AxisSide::Bottom),
            Some("Displacement (l)")
        );
    }

    #[test]
    fn composition_legend_reserves_the_ring_once() {
        use crate::plot::chrome::legend::{Legend, LegendKeySpec};
        use crate::scales::chrome::LegendSide;

        let scale = scale::discrete(vec![
            crate::scales::value::Value::from("a"),
            crate::scales::value::Value::from("b"),
        ])
        .range_colors([
            crate::color::Color::new([1.0, 0.0, 0.0, 1.0]),
            crate::color::Color::new([0.0, 0.0, 1.0, 1.0]),
        ]);
        let mut view = view_two_plots().add_scale("cat", scale);
        view.add_legend(
            Legend::new("cat")
                .side(LegendSide::Right)
                .title("Category")
                .key(LegendKeySpec::point().scaled("fill", "cat")),
        );
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);

        let layout = view.last_layout.as_ref().unwrap();
        let legend = layout
            .get(ROOT_COMPOSITION_ID, crate::composition::Slot::LegendRight)
            .expect("composition legend rect");
        let b = layout.get("b", crate::composition::Slot::Panel).unwrap();
        assert!(legend.x1 > legend.x0, "legend column has width");
        assert!(
            legend.x0 >= b.x1 - 0.5,
            "the composition legend sits outside the rightmost panel, got legend x0 {} vs panel x1 {}",
            legend.x0,
            b.x1
        );
        // No per-plot legend was attached, so neither patch reserves one.
        assert!(layout
            .get("a", crate::composition::Slot::LegendRight)
            .is_none());
        assert_eq!(view.legends().len(), 1);
    }

    #[test]
    fn composition_collapses_compatible_keys_at_render_time() {
        use crate::plot::chrome::legend::{collapse_legends, Legend, LegendBody, LegendKeySpec};
        use crate::scales::chrome::LegendSide;
        let mut view = view_two_plots();
        let one = view.add_legend(
            Legend::new("cat")
                .side(LegendSide::Right)
                .title("Category")
                .key(LegendKeySpec::line().scaled("stroke", "cat")),
        );
        let two = view.add_legend(
            Legend::new("cat")
                .side(LegendSide::Right)
                .title("Category")
                .key(LegendKeySpec::point().scaled("fill", "cat")),
        );
        assert_ne!(one, two, "each attach gets its own id");
        assert_eq!(view.legends().len(), 2, "storage keeps both as attached");

        let collapsed = collapse_legends(view.legends(), view.scales());
        assert_eq!(collapsed.len(), 1, "compatible legends render as one");
        let LegendBody::Stack(stack) = &collapsed[0].body else {
            panic!("stack body");
        };
        assert_eq!(stack.keys.len(), 2);
    }

    #[test]
    fn composition_collapses_scales_trained_alike_after_attach() {
        use crate::plot::chrome::legend::{collapse_legends, Legend, LegendKeySpec};
        use crate::plot::scale;
        use crate::scales::chrome::LegendSide;
        use crate::scales::value::Value;
        let cats: Vec<Value> = ["A", "B"]
            .iter()
            .map(|s| Value::String(std::sync::Arc::from(*s)))
            .collect();
        let mut view = view_two_plots()
            .add_scale("cat_color", scale::discrete(cats.clone()))
            .add_scale("cat_shape", scale::discrete(cats));
        view.add_legend(
            Legend::new("cat_color")
                .side(LegendSide::Right)
                .title("Category")
                .key(LegendKeySpec::rect().scaled("fill", "cat_color")),
        );
        view.add_legend(
            Legend::new("cat_shape")
                .side(LegendSide::Right)
                .title("Category")
                .key(LegendKeySpec::point().scaled("shape", "cat_shape")),
        );
        assert_eq!(
            collapse_legends(view.legends(), view.scales()).len(),
            1,
            "distinct scales over the same domain share one legend"
        );

        // Retrain one of them and the legends must part ways again.
        view.update_scale("cat_shape", |s| {
            *s = scale::discrete([Value::String(std::sync::Arc::from("A"))]);
        });
        assert_eq!(
            collapse_legends(view.legends(), view.scales()).len(),
            2,
            "collapse re-evaluates against the current scale state"
        );
    }

    #[test]
    fn composition_rejects_in_panel_legends() {
        use crate::plot::chrome::legend::Legend;
        use crate::plot::plot::PlotError;
        use crate::scales::chrome::{Anchor, LegendSide};
        let in_panel = || {
            Legend::new("cat").side(LegendSide::InPanel {
                anchor: Anchor::TopRight,
                inset_pt: 6.0,
            })
        };
        let mut view = view_two_plots();
        assert_eq!(
            view.try_add_legend(in_panel()),
            Err(PlotError::InPanelLegendUnsupported)
        );
        assert!(
            view.legends().is_empty(),
            "a rejected legend must not be stored"
        );

        let mut view = view_two_plots();
        let panicked =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| view.add_legend(in_panel())));
        assert!(panicked.is_err(), "the convenience form still panics");
    }

    #[test]
    fn clearing_composition_chrome_releases_its_band() {
        let mut view = view_two_plots().title("Fuel economy");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
        let titled_panel = view
            .last_layout
            .as_ref()
            .unwrap()
            .get("a", crate::composition::Slot::Panel)
            .unwrap();

        view.clear_title();
        view.render(&mut scene, Size::new(600.0, 400.0), 96.0);
        let bare_panel = view
            .last_layout
            .as_ref()
            .unwrap()
            .get("a", crate::composition::Slot::Panel)
            .unwrap();
        assert!(
            bare_panel.y0 < titled_panel.y0,
            "clearing the title should give the row back to the panel"
        );
    }

    #[test]
    fn composition_aspect_survives_alongside_chrome() {
        // A chrome-bearing composition still cascades its aspect lock to
        // leaf patches: `build_composition_grid` propagates aspect to the
        // children before dispatching to the wrapped-chrome path.
        let shape = || {
            Composition::empty(1, 1)
                .place(1, 1, Span::cell(), CompPatch::new("a"))
                .aspect(1.0, 1.0)
        };
        let mut view = PlotComposition::new(&shape())
            .with_plot(crate::plot::Plot::new(&shape(), "a"))
            .title("Wide canvas");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(900.0, 400.0), 96.0);
        let layout = view.last_layout.as_ref().unwrap();
        let panel = layout.get("a", crate::composition::Slot::Panel).unwrap();
        let (pw, ph) = (panel.x1 - panel.x0, panel.y1 - panel.y0);
        assert!(
            (pw - ph).abs() < 2.0,
            "panel should stay square under a 900x400 canvas, got {pw} x {ph}"
        );
        assert!(layout
            .get(ROOT_COMPOSITION_ID, crate::composition::Slot::Title)
            .is_some());
    }

    // ── scope_tree / last_layout ──

    #[test]
    fn scope_tree_walks_patches_and_nested_compositions_in_order() {
        let inner = || {
            Composition::empty(1, 2)
                .id("inner")
                .place(1, 1, Span::cell(), CompPatch::new("b"))
                .place(1, 2, Span::cell(), CompPatch::new("c"))
        };
        let root = || {
            Composition::empty(1, 2)
                .place(1, 1, Span::cell(), CompPatch::new("a"))
                .place(1, 2, Span::cell(), inner())
        };
        let mut view = PlotComposition::new(&root());
        view.attach_plot(Plot::new(&root(), "a"));
        let mut titled = Plot::new(&root(), "b");
        titled.set_title("Minard");
        view.attach_plot(titled);

        let tree = view.scope_tree();
        let summary: Vec<_> = tree
            .iter()
            .map(|e| {
                (
                    e.id.as_str(),
                    e.kind,
                    e.depth,
                    e.label.as_str(),
                    e.plot_count,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("a", ScopeKind::Patch, 0, "a", 1),
                ("inner", ScopeKind::Composition, 0, "inner", 0),
                ("b", ScopeKind::Patch, 1, "Minard", 1),
                ("c", ScopeKind::Patch, 1, "c", 0),
            ]
        );
    }

    #[test]
    fn bounds_of_unions_a_patchs_regions() {
        let mut view = PlotComposition::new(&comp_two())
            .with_plot(Plot::new(&comp_two(), "a").title("Titled"));
        assert!(view.last_layout().is_none());

        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(400.0, 300.0), 96.0);

        let layout = view.last_layout().expect("render caches the layout");
        let panel = layout.get("a", Slot::Panel).unwrap();
        let bounds = layout.bounds_of("a").unwrap();
        // The union covers the panel and reaches past it (the title
        // sits above), while staying inside the canvas.
        assert!(bounds.x0 <= panel.x0 && bounds.y0 <= panel.y0);
        assert!(bounds.x1 >= panel.x1 && bounds.y1 >= panel.y1);
        assert!(bounds.y0 < panel.y0, "the title row is above the panel");
        assert!(bounds_of_contains(layout));
        assert!(layout.bounds_of("nope").is_none());
    }

    fn bounds_of_contains(layout: &CompositionLayout) -> bool {
        let b = layout.bounds_of("a").unwrap();
        (0.0..=400.0).contains(&b.x0) && b.x1 <= 400.0 && b.y1 <= 300.0
    }

    #[test]
    fn a_plots_theme_override_sizes_its_patchs_chrome() {
        use crate::plot::theme::{Length, ThemePart};

        // A single patch in a 1×1 grid: no shared row/column tracks, so
        // the override's insets land entirely on this patch's panel.
        let comp = || Composition::empty(1, 1).place(1, 1, Span::cell(), CompPatch::new("a"));
        let panel_width = |override_part: Option<ThemePart>| {
            let plot = Plot::new(&comp(), "a");
            let plot = match override_part {
                Some(part) => plot.theme_override(part),
                None => plot,
            };
            let mut view = PlotComposition::new(&comp()).with_plot(plot);
            let mut scene = crate::scene::recording::RecordingScene::default();
            view.render(&mut scene, Size::new(400.0, 300.0), 96.0);
            let layout = view.last_layout().expect("render caches the layout");
            layout.get("a", Slot::Panel).unwrap().width()
        };

        let baseline = panel_width(None);
        let inset = panel_width(Some(ThemePart {
            margin: Some(crate::plot::theme::MarginPart::all(Length::Abs(40.0))),
            padding: Some(crate::plot::theme::MarginPart::all(Length::Abs(40.0))),
            ..ThemePart::default()
        }));
        // 80pt of extra insets per side at 96dpi ≈ 213px total, less the
        // default 5.5pt padding the baseline already carried (≈15px).
        assert!(
            baseline - inset > 150.0,
            "override should shrink the panel: baseline={baseline} inset={inset}"
        );
    }

    // ── validate() ──

    #[test]
    fn validate_flags_missing_scale() {
        let view = PlotComposition::new(&comp_two())
            .with_plot(crate::plot::Plot::new(&comp_two(), "a").bind("x", "nope"));
        let issues = view.validate();
        assert_eq!(issues.len(), 1);
        match &issues[0] {
            ValidationIssue::MissingScale {
                plot_id,
                channel,
                scale_name,
            } => {
                assert_eq!(plot_id, "a");
                assert_eq!(channel, "x");
                assert_eq!(scale_name, "nope");
            }
            other => panic!("unexpected issue: {other:?}"),
        }
    }

    #[test]
    fn validate_flags_an_unservable_scale_default() {
        use crate::scales::value::Value;

        // The panicking render case, reported instead: a range-less
        // categorical scale, a default-less theme.
        let view = PlotComposition::new(&comp_two())
            .add_scale("cat", scale::discrete([Value::from("a"), Value::from("b")]))
            .with_plot(categorical_points());
        let issues = view.validate();
        let scale_issues: Vec<_> = issues
            .iter()
            .filter(|i| matches!(i, ValidationIssue::ScaleDefaults { .. }))
            .collect();
        assert_eq!(scale_issues.len(), 1);
        match scale_issues[0] {
            ValidationIssue::ScaleDefaults {
                plot_id,
                channel,
                scale_name,
                error,
            } => {
                assert_eq!(plot_id, "a");
                assert_eq!(channel, "fill");
                assert_eq!(scale_name, "cat");
                assert!(matches!(
                    error,
                    crate::plot::scale::ScaleDefaultsError::MissingDefault { .. }
                ));
            }
            other => panic!("unexpected issue: {other:?}"),
        }
    }

    #[test]
    fn validate_is_quiet_when_the_theme_serves_the_default() {
        use crate::color::rgb;
        use crate::plot::theme::ThemeColor;
        use crate::scales::value::Value;

        let mut theme = Theme::default();
        theme.scales.color.discrete = Some(vec![
            ThemeColor::Fixed(rgb(1.0, 0.0, 0.0)),
            ThemeColor::Fixed(rgb(0.0, 0.0, 1.0)),
        ]);
        let view = PlotComposition::new(&comp_two())
            .add_scale("cat", scale::discrete([Value::from("a"), Value::from("b")]))
            .with_plot(categorical_points())
            .theme(theme);
        assert!(view.validate().is_empty());
    }

    #[test]
    fn validate_flags_a_cross_plot_channel_conflict_once() {
        use crate::scales::value::Value;

        // Plot "a" binds the scale to fill, plot "b" to shape — a
        // conflict no per-plot pass can see. The theme serves both
        // kinds, so only the conflict itself can fail.
        let shape_points = {
            let g = PointGeom::builder()
                .set("x", vec![0.5_f64])
                .set("y", vec![0.5_f64])
                .set("shape", vec!["a"])
                .build();
            let mut plot = crate::plot::Plot::new(&comp_two(), "b");
            let _ = plot.add_geom(g);
            plot.bind("shape", "cat")
        };
        let mut theme = Theme::default();
        theme.scales.color.discrete = Some(vec![
            crate::plot::theme::ThemeColor::Accent,
            crate::plot::theme::ThemeColor::Ink,
        ]);
        theme.scales.shape.discrete = Some(vec!["circle".into(), "square".into()]);
        let view = PlotComposition::new(&comp_two())
            .add_scale("cat", scale::discrete([Value::from("a"), Value::from("b")]))
            .with_plot(categorical_points())
            .with_plot(shape_points)
            .theme(theme);
        let issues = view.validate();
        let conflicts: Vec<_> = issues
            .iter()
            .filter(|i| {
                matches!(
                    i,
                    ValidationIssue::ScaleDefaults {
                        error: crate::plot::scale::ScaleDefaultsError::ConflictingChannels { .. },
                        ..
                    }
                )
            })
            .collect();
        assert_eq!(conflicts.len(), 1, "{issues:?}");
        match conflicts[0] {
            ValidationIssue::ScaleDefaults {
                plot_id,
                scale_name,
                ..
            } => {
                assert_eq!(plot_id, "b");
                assert_eq!(scale_name, "cat");
            }
            other => panic!("unexpected issue: {other:?}"),
        }
    }

    #[test]
    fn validate_flags_output_type_mismatch() {
        // A "fill" binding (expects Colors) routed to a scale with
        // Numbers output should be flagged.
        let numeric = scale::continuous(0.0..=10.0).range_numbers([0.0, 1.0]);
        let view = PlotComposition::new(&comp_two())
            .add_scale("size_scale", numeric)
            .with_plot(crate::plot::Plot::new(&comp_two(), "a").bind("fill", "size_scale"));
        let issues = view.validate();
        assert!(
            issues.iter().any(|i| matches!(
                i,
                ValidationIssue::OutputTypeMismatch { channel, found, .. }
                    if channel == "fill" && *found == "Numbers"
            )),
            "expected OutputTypeMismatch; got {issues:?}"
        );
    }

    #[test]
    fn validate_flags_linetype_bound_to_non_linetype_scale() {
        // "linetype" expects Linetypes; routing it to a Strings scale
        // should be flagged.
        let s = scale::ordinal(["a", "b"]).range_strings([
            std::sync::Arc::from("solid"),
            std::sync::Arc::from("dashed"),
        ]);
        let view = PlotComposition::new(&comp_two())
            .add_scale("dash_scale", s)
            .with_plot(crate::plot::Plot::new(&comp_two(), "a").bind("linetype", "dash_scale"));
        let issues = view.validate();
        assert!(
            issues.iter().any(|i| matches!(
                i,
                ValidationIssue::OutputTypeMismatch { channel, found, .. }
                    if channel == "linetype" && *found == "Strings"
            )),
            "expected OutputTypeMismatch for linetype; got {issues:?}"
        );
    }

    #[test]
    fn validate_empty_when_everything_resolves() {
        let view = PlotComposition::new(&comp_two())
            .add_scale("time", scale::continuous(0.0..=100.0))
            .add_scale(
                "cat",
                scale::ordinal(["a", "b"]).range_colors([
                    crate::color::Color::new([1.0, 0.0, 0.0, 1.0]),
                    crate::color::Color::new([0.0, 1.0, 0.0, 1.0]),
                ]),
            )
            .with_plot(
                crate::plot::Plot::new(&comp_two(), "a")
                    .bind("x", "time")
                    .bind("fill", "cat"),
            );
        assert_eq!(view.validate(), vec![]);
    }

    fn comp_nested() -> Composition {
        let inner = crate::composition::grid(
            1,
            2,
            vec![CompPatch::new("c").into(), CompPatch::new("d").into()],
        )
        .id("inner");
        beside(inner, CompPatch::new("a"))
    }

    fn view_nested() -> PlotComposition {
        let comp = comp_nested();
        PlotComposition::new(&comp)
            .with_plot(crate::plot::Plot::new(&comp, "c"))
            .with_plot(crate::plot::Plot::new(&comp, "d"))
            .with_plot(crate::plot::Plot::new(&comp, "a"))
    }

    #[test]
    fn nested_composition_title_resolves_its_own_band() {
        let mut view = view_nested().title_at("inner", "Facets");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(800.0, 400.0), 96.0);

        let layout = view.last_layout.as_ref().unwrap();
        let title = layout
            .get("inner", crate::composition::Slot::Title)
            .expect("nested composition title rect");
        let c = layout.get("c", crate::composition::Slot::Panel).unwrap();
        let d = layout.get("d", crate::composition::Slot::Panel).unwrap();
        let a = layout.get("a", crate::composition::Slot::Panel).unwrap();
        assert!(title.y1 > title.y0, "title row has height");
        assert!(
            title.x0 <= c.x0 && title.x1 >= d.x1,
            "spans the nested grid's panels"
        );
        assert!(
            title.x1 < a.x1,
            "does not span the sibling patch outside the nested grid"
        );
    }

    #[test]
    fn nested_composition_axis_title_and_legend_wire_by_id() {
        use crate::plot::chrome::legend::{Legend, LegendKeySpec};
        use crate::scales::chrome::LegendSide;

        let scale = scale::discrete(vec![
            crate::scales::value::Value::from("a"),
            crate::scales::value::Value::from("b"),
        ])
        .range_colors([
            crate::color::Color::new([1.0, 0.0, 0.0, 1.0]),
            crate::color::Color::new([0.0, 0.0, 1.0, 1.0]),
        ]);
        let mut view = view_nested().add_scale("cat", scale).axis_title_at(
            "inner",
            AxisSide::Bottom,
            "Shared facets",
        );
        view.add_legend_at(
            "inner",
            Legend::new("cat")
                .side(LegendSide::Right)
                .key(LegendKeySpec::point().scaled("fill", "cat")),
        );
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(800.0, 400.0), 96.0);

        let layout = view.last_layout.as_ref().unwrap();
        assert!(layout
            .get("inner", crate::composition::Slot::AxisBottomTitle)
            .is_some());
        assert!(layout
            .get("inner", crate::composition::Slot::LegendRight)
            .is_some());
        assert_eq!(
            view.axis_title_for("inner", AxisSide::Bottom),
            Some("Shared facets")
        );
        assert_eq!(view.legends_at("inner").len(), 1);
        // The root's chrome was never touched.
        assert_eq!(view.axis_title_of(AxisSide::Bottom), None);
        assert!(view.legends().is_empty());
    }

    #[test]
    fn chrome_targeting_an_unknown_composition_is_flagged() {
        let view = view_nested().title_at("nope", "Lost");
        let issues = view.validate();
        assert!(
            issues.iter().any(|i| matches!(
                i,
                ValidationIssue::UnknownChromeComposition { composition_id }
                    if composition_id == "nope"
            )),
            "expected UnknownChromeComposition for `nope`; got {issues:?}"
        );
    }

    #[test]
    fn nested_composition_theme_override_sizes_its_chrome() {
        use crate::plot::theme::{Element, Length, TextElement, ThemePart};

        let mut plain = view_nested().title_at("inner", "Facets");
        let mut scene = crate::scene::recording::RecordingScene::default();
        plain.render(&mut scene, Size::new(800.0, 400.0), 96.0);
        let plain_band = plain
            .last_layout
            .as_ref()
            .unwrap()
            .get("inner", crate::composition::Slot::Title)
            .unwrap();

        let mut styled = view_nested().title_at("inner", "Facets").theme_override_at(
            "inner",
            ThemePart {
                title: Some(Element::Set(crate::plot::theme::TextElementPart {
                    value: TextElement {
                        size_pt: Some(Length::Abs(48.0)),
                        ..TextElement::default()
                    },
                    clears: Vec::new(),
                })),
                ..ThemePart::default()
            },
        );
        let mut scene = crate::scene::recording::RecordingScene::default();
        styled.render(&mut scene, Size::new(800.0, 400.0), 96.0);
        let styled_band = styled
            .last_layout
            .as_ref()
            .unwrap()
            .get("inner", crate::composition::Slot::Title)
            .unwrap();

        assert!(
            styled_band.y1 - styled_band.y0 > plain_band.y1 - plain_band.y0 + 20.0,
            "the override's 48pt title should reserve a much taller band: plain {:?} vs styled {:?}",
            plain_band,
            styled_band,
        );
        // The root's chrome is untouched: it holds no override and no title.
        assert!(styled.theme_override_for(ROOT_COMPOSITION_ID).is_none());
        assert!(styled.theme_override_for("inner").is_some());
    }

    #[test]
    fn composition_background_reserves_and_paints_its_band() {
        let mut bare = view_nested();
        let mut scene_bare = crate::scene::recording::RecordingScene::default();
        bare.render(&mut scene_bare, Size::new(800.0, 400.0), 96.0);

        let mut backed = view_nested().background_at("inner");
        let mut scene = crate::scene::recording::RecordingScene::default();
        backed.render(&mut scene, Size::new(800.0, 400.0), 96.0);

        let layout = backed.last_layout.as_ref().unwrap();
        let bg = layout
            .get("inner", crate::composition::Slot::Background)
            .expect("composition background rect");
        let c = layout.get("c", crate::composition::Slot::Panel).unwrap();
        let d = layout.get("d", crate::composition::Slot::Panel).unwrap();
        assert!(
            bg.x0 <= c.x0 && bg.x1 >= d.x1 && bg.y0 <= c.y0 && bg.y1 >= c.y1,
            "the band encloses the nested grid's panels"
        );

        let fills = |s: &crate::scene::recording::RecordingScene| {
            s.ops
                .iter()
                .filter(|op| matches!(op, crate::scene::recording::Op::Fill { .. }))
                .count()
        };
        assert!(
            fills(&scene) > fills(&scene_bare),
            "the composition background should add a fill"
        );

        // Clearing releases the band again.
        let mut cleared = view_nested().background_at("inner");
        cleared.clear_background_at("inner");
        let mut scene = crate::scene::recording::RecordingScene::default();
        cleared.render(&mut scene, Size::new(800.0, 400.0), 96.0);
        assert!(cleared
            .last_layout
            .as_ref()
            .unwrap()
            .get("inner", crate::composition::Slot::Background)
            .is_none());
    }

    #[test]
    fn nested_background_paints_over_the_roots() {
        use crate::pick::PickScope;
        use crate::scene::recording::Op;

        let mut view = view_nested().background().background_at("inner");
        let mut scene = crate::scene::recording::RecordingScene::default();
        view.render(&mut scene, Size::new(800.0, 400.0), 96.0);

        // First background-region fill under each composition's scope.
        // Patch backgrounds also sit under the root's frame (phases
        // 1-6 share it), so only the first hit per composition
        // identifies the composition's own band.
        let mut stack: Vec<&PickScope> = Vec::new();
        let mut first_fill: HashMap<&str, usize> = HashMap::new();
        for (i, op) in scene.ops.iter().enumerate() {
            match op {
                Op::PushPickScope { scope } => stack.push(scope),
                Op::PopPickScope => {
                    stack.pop();
                }
                Op::Fill { .. } => {
                    let in_background = stack
                        .iter()
                        .any(|s| s.kind() == "region" && s.name() == Some("background"));
                    let comp = stack
                        .iter()
                        .rev()
                        .find(|s| s.kind() == "composition")
                        .and_then(|s| s.name());
                    if in_background {
                        if let Some(comp) = comp {
                            first_fill.entry(comp).or_insert(i);
                        }
                    }
                }
                _ => {}
            }
        }
        let root = *first_fill
            .get(ROOT_COMPOSITION_ID)
            .expect("root background fill");
        let inner = *first_fill.get("inner").expect("inner background fill");
        assert!(
            root < inner,
            "the root's background paints before the nested grid's: root op {root}, inner op {inner}"
        );
    }

    /// Label-editing mode: on, a markdown label ending in a blank line
    /// reserves the empty paragraph a caret lands on; off — every
    /// consumer but an in-place editor — it measures as displayed text.
    mod label_editing {
        use super::*;
        use crate::pick::PickIndexScene;
        use crate::scene::recording::RecordingScene;

        const SIZE: Size = Size::new(700.0, 400.0);
        const DPI: f64 = 96.0;

        fn markdown_theme() -> Theme {
            let mut theme = Theme::default();
            theme.text.markdown = Some(true);
            theme
        }

        /// A composition whose plot carries `title` and a bottom axis
        /// title `axis`, every label parsed as markdown.
        fn view(title: &str, axis: &str) -> PlotComposition {
            let layout = comp_two();
            let mut plot = Plot::new(&layout, "a");
            plot.set_title(title);
            plot.set_axis_title(AxisSide::Bottom, Some(axis.to_string()));
            let mut view = PlotComposition::new(&layout).theme(markdown_theme());
            view.attach_plot(plot);
            view
        }

        /// Solve `view` and report the height of patch `a`'s `slot`.
        fn slot_height(view: &mut PlotComposition, slot: Slot) -> f64 {
            view.render(&mut RecordingScene::new(), SIZE, DPI);
            view.last_layout()
                .and_then(|l| l.get("a", slot))
                .map(|r| r.height())
                .expect("the slot was solved")
        }

        #[test]
        fn a_plot_title_reserves_its_trailing_blank_line_only_while_editing() {
            let base = slot_height(&mut view("Title", "x"), Slot::Title);
            let mut open = view("Title\n\n", "x");
            // Off, the trailing blank line is measured away.
            assert_eq!(slot_height(&mut open, Slot::Title), base);

            open.set_label_editing(true);
            let editing = slot_height(&mut open, Slot::Title);
            assert!(
                editing > base * 1.5,
                "the empty paragraph reserves a line: {editing} vs {base}"
            );

            open.set_label_editing(false);
            assert_eq!(slot_height(&mut open, Slot::Title), base);
        }

        #[test]
        fn a_plot_attached_while_editing_inherits_the_mode() {
            let layout = comp_two();
            let mut view = PlotComposition::new(&layout).theme(markdown_theme());
            view.set_label_editing(true);
            let mut plot = Plot::new(&layout, "a");
            plot.set_axis_title(AxisSide::Bottom, Some("x\n\n".to_string()));
            view.attach_plot(plot);
            assert!(view.plot("a").expect("plot").label_editing());
            let editing = slot_height(&mut view, Slot::AxisBottomTitle);
            let base = slot_height(&mut self::view("t", "x\n\n"), Slot::AxisBottomTitle);
            assert!(
                editing > base,
                "the axis title reserves its open line: {editing} vs {base}"
            );
        }

        #[test]
        fn a_composition_title_reserves_its_trailing_blank_line_while_editing() {
            let height = |on: bool| {
                let mut view = PlotComposition::new(&comp_two()).theme(markdown_theme());
                view.set_title("Shared\n\n");
                view.set_label_editing(on);
                view.render(&mut RecordingScene::new(), SIZE, DPI);
                let root = view.root_id.clone();
                view.last_layout()
                    .and_then(|l| l.get(&root, Slot::Title))
                    .map(|r| r.height())
                    .expect("the composition title was solved")
            };
            assert!(height(true) > height(false) * 1.5);
        }

        #[test]
        fn the_retained_run_holds_the_empty_paragraph_only_while_editing() {
            let blocks = |on: bool| {
                let mut v = view("Title\n\n", "x");
                v.set_label_editing(on);
                let mut scene = PickIndexScene::new(RecordingScene::new(), true);
                v.render(&mut scene, SIZE, DPI);
                let count = scene
                    .rich_labels()
                    .find(|(_, run, _)| run.edit_source() == "Title\n\n")
                    .map(|(_, run, _)| run.edit_block_count())
                    .expect("the title's run is retained");
                count
            };
            assert_eq!(blocks(false), 1);
            assert_eq!(blocks(true), 2);
        }
    }
}
